//! D-155 (experimental): probabilistic reassembly of JPEG and PNG files in
//! any number of fragments (`--recover images`).
//!
//! B-06 joins two fragments when a footer, a filler gap or a chunk CRC says
//! where the second one is, and D-131 chains PNG chunk CRCs. Neither reaches
//! a JPEG in three or more pieces, or a PNG whose chunks are broken more than
//! once. This module follows the approach of Pal, Shanmugasundaram and Memon
//! (sequential hypothesis testing, `SmartCarving`): decode the file cluster
//! by cluster; while the next cluster continues the image well, keep it; when
//! it does not, score every cluster of the forward gap window by how well it
//! continues the image and take the best. A dead end backtracks to the last
//! few decisions. The choice is a likelihood, not a proof, so a JPEG built
//! this way is always `suspect`; a PNG is written only when every chunk CRC
//! and the decode verify it.
//!
//! Bounds: forward fragments only, at most `--max-gap` clusters apart; a work
//! budget of cluster decodes per head (`--max-frag-candidates` x 64), the
//! wall-clock `--frag-time-limit`, the memory budget for the decoder state,
//! and a bounded number of backtracks.

pub(super) mod jpeg;
pub(super) mod png;

use super::{
    analyze_with_limits_meter, base_validity_checks, effective_max_work, human_size,
    is_cluster_boundary, panic_message, validate_deep_detail_meter, volume_at, BudgetGuard,
    BudgetWaitError, Candidate, CarvedData, Extent, Fragment, FragmentScanState, FsInfo,
    ImageSource, InternalError, JoinEvidence, MemoryBudget, Need, PayloadSpec, ScanOptions, Stop,
    ValidationCheck, ValidationLimits, Validity, Warning, WorkCounter,
};
use crate::io::read_exact_at;
use crate::signatures::{FileType, Validation};
use crate::util::sha256_hex;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Instant;

/// Mean normalised cost under which the next cluster is kept without
/// looking at alternatives.
const ACCEPT: f64 = 1.2;
/// A cluster kept at a cost above this is worth reconsidering after a dead
/// end even when a later choice was made.
const CONFIDENT: f64 = 0.9;
/// How many clusters before a dead end such marginal clusters are retried.
const NEAR: usize = 3;
/// Candidates within this cost of the best are a tie, which the nearer
/// cluster wins: gaps are usually short, and a far cluster of the same file
/// decodes as smoothly as the right one but ends the file too early.
const TIE: f64 = 0.15;
/// A JPEG whose costliest jump (the first cluster of a later fragment) is
/// above this is not written: no checksum backs a JPEG join, and wrong
/// joins mostly show up as poor jumps.
const EMIT_MAX_JPEG: f64 = 1.2;
/// Highest cost a candidate may have and still be chosen.
const MAX_COST: f64 = 3.0;
/// A runner-up within this factor of the winner makes the decision ambiguous.
const AMBIGUOUS_RATIO: f64 = 1.25;
/// Pseudo-samples at cost 1 added to every score (few samples, little say).
const PRIOR_WEIGHT: f64 = 2.0;
/// Clusters a dead end may reconsider, counted back from the end.
const WINDOW: usize = 8;
/// Choices among several clusters keep their rollback point for this many
/// later choices, however many contiguous clusters follow them: a skip to
/// a later cluster of the same file decodes plausibly and is only refuted
/// at the end of the scan, far past the window.
const DEPTH: usize = 6;
/// Alternatives tried after dead ends, per head.
const MAX_BACKTRACKS: usize = 64;
/// Cluster decodes per head for each unit of `--max-frag-candidates`.
const FEEDS_PER_UNIT: usize = 64;

/// Evidence one cluster gave.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Score {
    /// Sum of normalised per-sample costs (1 = as smooth as the image so far).
    pub(super) sum: f64,
    /// Samples behind `sum`.
    pub(super) n: u32,
    /// A checksum over bytes from an earlier cluster matched in this one.
    pub(super) proof: bool,
}

impl Score {
    fn cost(&self) -> f64 {
        if self.proof {
            0.0
        } else {
            (self.sum + PRIOR_WEIGHT) / (f64::from(self.n) + PRIOR_WEIGHT)
        }
    }
}

/// What feeding one cluster showed.
#[derive(Clone, Copy, Debug)]
pub(super) enum Step {
    /// The cluster was consumed; the file goes on.
    More(Score),
    /// The file ends after `used` bytes of this cluster.
    End { used: usize, score: Score },
    /// These bytes cannot continue the file.
    Invalid,
}

/// A decoder that is fed one cluster at a time and can be rolled back.
pub(super) trait ClusterDecoder {
    type Snap;
    fn snapshot(&self) -> Self::Snap;
    fn restore(&mut self, snap: &Self::Snap);
    fn feed(&mut self, bytes: &[u8]) -> Step;
    /// Keep the cluster just fed: fold its statistics into the baseline.
    fn commit(&mut self);
    /// No snapshot older than `snap` will be restored again.
    fn forget_before(&mut self, _snap: &Self::Snap) {}
    /// Memory the decoder holds now, its own allocations included.
    fn held_bytes(&self) -> u64;
    /// D-306: memory one rollback point holds.
    fn snap_bytes(snap: &Self::Snap) -> u64;
}

/// Where clusters are read from.
pub(super) trait ClusterReader {
    /// Fill `buf` with the cluster at `pos`; false outside the readable data.
    fn read(&self, pos: u64, buf: &mut Vec<u8>) -> bool;
}

/// Bounds of one search.
pub(super) struct Limits {
    pub(super) cluster: u64,
    pub(super) max_gap: u64,
    pub(super) max_size: u64,
    pub(super) max_feeds: usize,
    pub(super) max_held: u64,
    pub(super) deadline: Instant,
}

/// A result, fragments in file order, with the search's own statistics.
#[derive(Debug, Default)]
pub(super) struct Found {
    pub(super) pieces: Vec<Fragment>,
    pub(super) decisions: u32,
    pub(super) ambiguous: u32,
    pub(super) backtracks: u32,
    pub(super) feeds: usize,
    /// At the first decision the contiguous cluster did not decode at all
    /// (rather than decoding poorly).
    pub(super) contiguous_invalid: bool,
    /// The costliest first cluster of a fragment after the first: where
    /// the final path jumps over other data.
    pub(super) worst_cost: f64,
}

#[derive(Debug)]
pub(super) enum Outcome {
    Found(Found),
    NotFound,
    Stopped,
}

#[derive(Clone, Copy, Debug)]
struct Cand {
    pos: u64,
    k: u64,
    cost: f64,
    end: Option<usize>,
}

struct Node<S> {
    snap: Option<S>,
    pos: u64,
    cost: f64,
    /// Alternatives left at this decision; `None` = never evaluated.
    alts: Option<Vec<Cand>>,
    barrier: bool,
    end: Option<usize>,
}

struct Run<'a, D: ClusterDecoder> {
    dec: &'a mut D,
    reader: &'a dyn ClusterReader,
    lim: &'a Limits,
    stop: &'a Stop,
    buf: Vec<u8>,
    found: Found,
    nodes: Vec<Node<D::Snap>>,
    /// Indices of the choice nodes that still hold a rollback point.
    choices: std::collections::VecDeque<usize>,
    /// D-306: bytes the nodes' rollback points and alternatives hold.
    heap: u64,
    stopped: bool,
}

/// D-306: what one node holds besides its own slot in `Run::nodes`.
fn node_bytes<D: ClusterDecoder>(node: &Node<D::Snap>) -> u64 {
    node.snap.as_ref().map_or(0, D::snap_bytes).saturating_add(
        node.alts.as_ref().map_or(0, |alts| {
            (alts.capacity() * std::mem::size_of::<Cand>()) as u64
        }),
    )
}

impl<D: ClusterDecoder> Run<'_, D> {
    /// D-306: everything the search holds: the decoder, every rollback
    /// point, the node list, the alternatives and the read buffer. The
    /// reservation in `attempt_one` bounds this, not the decoder alone.
    fn held(&self) -> u64 {
        self.dec
            .held_bytes()
            .saturating_add(self.heap)
            .saturating_add((self.nodes.capacity() * std::mem::size_of::<Node<D::Snap>>()) as u64)
            .saturating_add(self.buf.capacity() as u64)
            .saturating_add((self.choices.capacity() * std::mem::size_of::<usize>()) as u64)
    }

    fn push_node(&mut self, node: Node<D::Snap>) {
        self.heap = self.heap.saturating_add(node_bytes::<D>(&node));
        self.nodes.push(node);
    }

    fn pop_node(&mut self) -> Option<Node<D::Snap>> {
        let node = self.nodes.pop()?;
        self.heap = self.heap.saturating_sub(node_bytes::<D>(&node));
        Some(node)
    }

    /// Give up the oldest rollback points until the decoder fits its
    /// memory limit again; progressive JPEG refinement scans touch most
    /// blocks in every cluster, so their undo log outgrows the window.
    fn shrink(&mut self) {
        while self.held() > self.lim.max_held {
            let Some(oldest) = self.nodes.iter().position(|node| node.snap.is_some()) else {
                return;
            };
            if oldest + 1 >= self.nodes.len() {
                return;
            }
            self.drop_snap(oldest);
            self.choices.retain(|&index| index != oldest);
            let next = (oldest + 1..self.nodes.len()).find(|&index| {
                self.nodes
                    .get(index)
                    .is_some_and(|node| node.snap.is_some())
            });
            match next.and_then(|index| self.nodes.get(index)?.snap.as_ref()) {
                Some(next) => self.dec.forget_before(next),
                None => return,
            }
        }
    }

    fn exhausted(&mut self) -> bool {
        self.shrink();
        if self.found.feeds >= self.lim.max_feeds
            || Instant::now() >= self.lim.deadline
            || self.held() > self.lim.max_held
            || self.stop.check()
        {
            self.stopped = true;
        }
        self.stopped
    }

    fn feed_at(&mut self, pos: u64) -> Option<Step> {
        if self.exhausted() {
            return None;
        }
        let mut buf = std::mem::take(&mut self.buf);
        let readable = self.reader.read(pos, &mut buf);
        // A cluster of one repeated byte (zeroed or wiped space) is never the
        // inside of compressed image data, though it may decode: all-zero
        // bits are a run of the shortest Huffman codes.
        let uniform = buf.first().is_some_and(|&b| buf.iter().all(|&x| x == b));
        let step = readable.then(|| {
            if uniform {
                Step::Invalid
            } else {
                self.dec.feed(&buf)
            }
        });
        self.buf = buf;
        self.found.feeds += 1;
        step
    }

    /// Score every cluster of the window that starts at `from`.
    fn candidates(&mut self, snap: &D::Snap, from: u64, exclude: Option<u64>) -> Vec<Cand> {
        let mut out = Vec::new();
        for k in 0..=self.lim.max_gap {
            let pos = from.saturating_add(k.saturating_mul(self.lim.cluster));
            if Some(pos) == exclude {
                continue;
            }
            self.dec.restore(snap);
            let Some(step) = self.feed_at(pos) else {
                break;
            };
            let (score, end) = match step {
                Step::More(score) => (score, None),
                Step::End { used, score } => (score, Some(used)),
                Step::Invalid => continue,
            };
            let cost = score.cost();
            if cost <= MAX_COST {
                out.push(Cand { pos, k, cost, end });
            }
        }
        self.dec.restore(snap);
        out.sort_by(|a, b| a.cost.total_cmp(&b.cost).then(a.k.cmp(&b.k)));
        out
    }

    fn file_len(&self) -> u64 {
        (self.nodes.len() as u64).saturating_mul(self.lim.cluster)
    }

    fn push(&mut self, snap: D::Snap, cand: Cand, alts: Option<Vec<Cand>>, barrier: bool) {
        let is_choice = alts.is_some();
        self.push_node(Node {
            snap: Some(snap),
            pos: cand.pos,
            cost: cand.cost,
            alts,
            barrier,
            end: cand.end,
        });
        let len = self.nodes.len();
        if is_choice {
            self.choices.push_back(len - 1);
        }
        // The last WINDOW clusters and the last DEPTH choices can be
        // reconsidered; every other rollback point is given up.
        let window_start = len.saturating_sub(WINDOW + 1);
        if self.choices.len() > DEPTH {
            if let Some(index) = self.choices.pop_front() {
                if index < window_start {
                    self.drop_snap(index);
                }
            }
        }
        if let Some(index) = len.checked_sub(WINDOW + 2) {
            if !self.choices.contains(&index) {
                self.drop_snap(index);
            }
        }
        self.forget_old();
    }

    fn drop_snap(&mut self, index: usize) {
        if let Some(node) = self.nodes.get_mut(index) {
            if let Some(snap) = node.snap.take() {
                self.heap = self.heap.saturating_sub(D::snap_bytes(&snap));
            }
        }
    }

    /// Let the decoder discard history older than every rollback point left.
    fn forget_old(&mut self) {
        let window_start = self.nodes.len().saturating_sub(WINDOW + 1);
        let oldest = self
            .choices
            .front()
            .copied()
            .map_or(window_start, |index| index.min(window_start));
        let Some(index) = (oldest..self.nodes.len()).find(|&index| {
            self.nodes
                .get(index)
                .is_some_and(|node| node.snap.is_some())
        }) else {
            return;
        };
        if let Some(snap) = self.nodes.get(index).and_then(|node| node.snap.as_ref()) {
            self.dec.forget_before(snap);
        }
    }

    /// Take `cand` from the state in `snap`. Returns false if it no longer
    /// decodes (it always should: the decoder is deterministic).
    fn take(&mut self, snap: D::Snap, cand: Cand, alts: Option<Vec<Cand>>) -> bool {
        self.dec.restore(&snap);
        let proof = match self.feed_at(cand.pos) {
            Some(Step::More(score) | Step::End { score, .. }) => score.proof,
            _ => return false,
        };
        self.dec.commit();
        self.push(snap, cand, alts, proof);
        true
    }

    fn decide(&mut self, snap: D::Snap, from: u64, exclude: Option<u64>) -> Option<bool> {
        let mut cands = self.candidates(&snap, from, exclude);
        if self.stopped {
            return None;
        }
        if cands.is_empty() {
            return Some(false);
        }
        self.found.decisions += 1;
        let best = pick(&mut cands);
        if cands
            .first()
            .is_some_and(|second| second.cost <= best.cost * AMBIGUOUS_RATIO + 0.05)
        {
            self.found.ambiguous += 1;
        }
        Some(self.take(snap, best, Some(cands)))
    }

    /// Reconsider the latest decisions after a dead end.
    fn backtrack(&mut self) -> Option<bool> {
        let mut points = 0usize;
        let mut popped = 0usize;
        let mut past_choice = false;
        while let Some(mut node) = self.pop_node() {
            while self
                .choices
                .back()
                .is_some_and(|&index| index >= self.nodes.len())
            {
                self.choices.pop_back();
            }
            if node.barrier || points >= WINDOW + DEPTH || self.nodes.is_empty() {
                self.push_node(node);
                return Some(false);
            }
            // A kept contiguous cluster is reconsidered only right before
            // the dead end, and only if it was kept at a marginal cost.
            let choice = node.alts.is_some() || (node.cost > CONFIDENT && popped < NEAR);
            popped += 1;
            // A cluster without a rollback point is undone by an older one;
            // so is a contiguous cluster before the latest choice, which is
            // the likelier mistake.
            let Some(snap) = node.snap.take().filter(|_| choice || !past_choice) else {
                past_choice |= node.alts.is_some();
                continue;
            };
            past_choice |= node.alts.is_some();
            points += 1;
            let from = self.nodes.last()?.pos.saturating_add(self.lim.cluster);
            let mut alts = match node.alts.take() {
                Some(alts) => alts,
                None => {
                    let cands = self.candidates(&snap, from, Some(node.pos));
                    if self.stopped {
                        return None;
                    }
                    cands
                }
            };
            alts.retain(|cand| cand.pos != node.pos);
            if alts.is_empty() {
                self.dec.restore(&snap);
                continue;
            }
            if self.found.backtracks as usize >= MAX_BACKTRACKS {
                return Some(false);
            }
            self.found.backtracks += 1;
            let next = pick(&mut alts);
            return Some(self.take(snap, next, Some(alts)));
        }
        Some(false)
    }

    fn pieces(&self) -> Vec<Fragment> {
        let mut pieces: Vec<Fragment> = Vec::new();
        for node in &self.nodes {
            let len = node.end.map_or(self.lim.cluster, |used| used as u64);
            match pieces.last_mut() {
                Some(last) if last.offset + last.len == node.pos => last.len += len,
                _ => pieces.push(Fragment {
                    offset: node.pos,
                    len,
                }),
            }
        }
        pieces
    }
}

/// Take the candidate to try next from `cands` (sorted by cost, not empty):
/// the nearest of those tied with the cheapest.
fn pick(cands: &mut Vec<Cand>) -> Cand {
    let best = cands.first().map_or(f64::INFINITY, |cand| cand.cost);
    let index = cands
        .iter()
        .enumerate()
        .filter(|(_, cand)| cand.cost <= best + TIE)
        .min_by_key(|(_, cand)| cand.k)
        .map_or(0, |(index, _)| index);
    cands.remove(index)
}

/// Reassemble the file whose first cluster is at `head`.
pub(super) fn search<D: ClusterDecoder>(
    dec: &mut D,
    reader: &dyn ClusterReader,
    head: u64,
    lim: &Limits,
    stop: &Stop,
) -> Outcome {
    let mut run = Run {
        dec,
        reader,
        lim,
        stop,
        buf: Vec::new(),
        found: Found::default(),
        nodes: Vec::new(),
        choices: std::collections::VecDeque::new(),
        heap: 0,
        stopped: false,
    };
    let first = run.dec.snapshot();
    match run.feed_at(head) {
        Some(Step::More(_)) => run.dec.commit(),
        None if run.stopped => return Outcome::Stopped,
        _ => return Outcome::NotFound,
    }
    run.push_node(Node {
        snap: Some(first),
        pos: head,
        cost: 0.0,
        alts: Some(Vec::new()),
        barrier: true,
        end: None,
    });
    let mut first_refusal: Option<bool> = None;
    loop {
        if run.nodes.last().is_some_and(|node| node.end.is_some()) {
            let mut found = std::mem::take(&mut run.found);
            found.pieces = run.pieces();
            found.worst_cost = run
                .nodes
                .windows(2)
                .filter_map(|pair| match pair {
                    [before, after] if after.pos != before.pos.saturating_add(lim.cluster) => {
                        Some(after.cost)
                    }
                    _ => None,
                })
                .fold(0.0, f64::max);
            found.contiguous_invalid = first_refusal.unwrap_or(false);
            return Outcome::Found(found);
        }
        if run.exhausted() {
            return Outcome::Stopped;
        }
        if run.file_len() >= lim.max_size {
            return Outcome::NotFound;
        }
        let Some(last) = run.nodes.last().map(|node| node.pos) else {
            return Outcome::NotFound;
        };
        let next = last.saturating_add(lim.cluster);
        let snap = run.dec.snapshot();
        let step = run.feed_at(next);
        let keep = match step {
            Some(Step::More(score)) if score.cost() <= ACCEPT => Some((score, None)),
            Some(Step::End { used, score }) if score.cost() <= ACCEPT => Some((score, Some(used))),
            Some(Step::Invalid) => {
                first_refusal.get_or_insert(true);
                None
            }
            _ => {
                first_refusal.get_or_insert(false);
                None
            }
        };
        if let Some((score, end)) = keep {
            run.dec.commit();
            let cand = Cand {
                pos: next,
                k: 0,
                cost: score.cost(),
                end,
            };
            run.push(snap, cand, None, score.proof);
            continue;
        }
        if run.stopped {
            return Outcome::Stopped;
        }
        run.dec.restore(&snap);
        match run.decide(snap, next, None) {
            None => return Outcome::Stopped,
            Some(true) => continue,
            Some(false) => {}
        }
        match run.backtrack() {
            None => return Outcome::Stopped,
            Some(true) => {}
            Some(false) if run.stopped => return Outcome::Stopped,
            Some(false) => return Outcome::NotFound,
        }
    }
}

/// Reads clusters from the image, inside the scanned extents only.
struct SourceReader<'a> {
    source: &'a dyn ImageSource,
    extents: &'a [Extent],
    cluster: u64,
}

impl ClusterReader for SourceReader<'_> {
    fn read(&self, pos: u64, buf: &mut Vec<u8>) -> bool {
        let end = pos.saturating_add(self.cluster);
        let inside = self
            .extents
            .iter()
            .any(|e| e.offset <= pos && end <= e.offset.saturating_add(e.len));
        if !inside {
            return false;
        }
        buf.resize(usize::try_from(self.cluster).unwrap_or(0), 0);
        read_exact_at(self.source, buf, pos).is_ok()
    }
}

/// D-179 (M6): the most bytes read from a JPEG head to find its frame. A
/// segment is at most 64 KiB, so this covers some 250 segments of metadata.
const MAX_HEAD_READ: usize = 16 << 20;

/// What the head of one image says about its decoder (D-306).
struct HeadNeed {
    /// Bytes one decoder holds.
    need: u64,
    /// The PNG row length its `IHDR` declares (0 for a JPEG).
    row: usize,
}

/// Bytes held in memory for the decoder of the file at `cand`, and the
/// decoder's own limit. D-303: the head is read only up to the end of the
/// candidate's extent, so an unallocated scan never reads allocated bytes.
/// D-306: the head buffer (up to 16 MiB) is drawn from `--max-memory`.
fn decoder_bytes(
    ctx: &ReassemblyCtx<'_>,
    cand: &Candidate,
) -> std::result::Result<Option<HeadNeed>, BudgetWaitError> {
    let source = ctx.source;
    let end = source.len().min(cand.extent_end);
    let avail = usize::try_from(end.saturating_sub(cand.offset)).unwrap_or(usize::MAX);
    let mut size = 64 * 1024;
    loop {
        let len = size.min(avail);
        let _guard = match BudgetGuard::reserve_interruptible(
            ctx.budget,
            len as u64,
            "reading an image-reassembly head",
            ctx.stop,
        ) {
            Ok(guard) => guard,
            Err(BudgetWaitError::TooLarge(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut head = Vec::new();
        if head.try_reserve_exact(len).is_err() {
            return Ok(None);
        }
        head.resize(len, 0);
        if read_exact_at(source, &mut head, cand.offset).is_err() {
            return Ok(None);
        }
        match cand.kind {
            FileType::Png => {
                return Ok(png::head_row_bytes(&head).map(|row| HeadNeed {
                    need: png::decoder_bytes(row),
                    row,
                }))
            }
            FileType::Jpeg => match jpeg::store_bytes(&head) {
                jpeg::Store::Needs(need) => return Ok(Some(HeadNeed { need, row: 0 })),
                jpeg::Store::Unsupported => return Ok(None),
                // D-179: metadata before the frame ran past the bytes read.
                jpeg::Store::Truncated if head.len() < size || size >= MAX_HEAD_READ => {
                    return Ok(None)
                }
                jpeg::Store::Truncated => size = size.saturating_mul(4).min(MAX_HEAD_READ),
            },
            _ => return Ok(None),
        }
    }
}

/// D-306: rollback points one search keeps at most (the window, the
/// choices and the node being decided).
const MAX_SNAPSHOTS: u64 = (WINDOW + DEPTH + 3) as u64;

/// D-306: what to reserve for the search of a decoder that needs `need`:
/// the decoder and every rollback point it may keep. A JPEG snapshot is the
/// small state, and its undo log can grow to twice the store; a PNG
/// snapshot clones the whole decoder.
fn search_reservation(kind: FileType, need: u64) -> u64 {
    match kind {
        FileType::Jpeg => need
            .saturating_mul(3)
            .saturating_add(MAX_SNAPSHOTS.saturating_mul(jpeg::SNAP_MAX_BYTES)),
        _ => need.saturating_mul(MAX_SNAPSHOTS + 1),
    }
    .saturating_add(SEARCH_OVERHEAD)
}

/// D-306: the node list, the alternatives and the read buffer of one
/// search, beyond the decoder and its snapshots.
const SEARCH_OVERHEAD: u64 = 4 << 20;

/// Inputs of the D-155 stage.
pub(super) struct ReassemblyCtx<'a> {
    pub(super) source: &'a dyn ImageSource,
    pub(super) candidates: &'a [Candidate],
    pub(super) extents: &'a [Extent],
    pub(super) volumes: &'a [FsInfo],
    pub(super) opts: &'a ScanOptions,
    pub(super) budget: &'a Arc<MemoryBudget>,
    pub(super) stop: &'a Stop,
}

/// What became of one head.
enum Attempt {
    Joined(Box<CarvedData>),
    Nothing,
    Stopped,
}

/// Run D-155 over the JPEG and PNG heads B-06 did not join.
pub(super) fn reassemble_images(
    ctx: &ReassemblyCtx<'_>,
    kept: &[CarvedData],
    state: &mut FragmentScanState,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> Result<()> {
    let opts = ctx.opts;
    // D-724 (review N2): the stage shares the fragment stage's
    // `--fragment-time-limit`; it used to start a limit of its own, so the
    // two could take twice the limit and a join could be added after the
    // limit was reported.
    let deadline = state.deadline(opts);
    let mut stopped = false;
    let mut joined = 0u64;
    let mut failed = 0u64;
    let mut tried: HashSet<(u64, FileType)> = HashSet::new();
    for cand in ctx.candidates {
        if !matches!(cand.kind, FileType::Jpeg | FileType::Png) {
            continue;
        }
        let key = (cand.offset, cand.kind);
        if state.successful_keys.contains(&key) || !tried.insert(key) {
            continue;
        }
        let Some(fs) = volume_at(ctx.volumes, cand.offset) else {
            continue;
        };
        if !is_cluster_boundary(cand.offset, fs) {
            continue;
        }
        let carve = kept
            .iter()
            .find(|f| f.candidate.offset == cand.offset && f.candidate.kind == cand.kind);
        // A carve that B-06 joined, or a PNG whose chunk CRCs prove it
        // contiguous, is not reconsidered.
        if let Some(carve) = carve {
            if !carve.fragments.is_empty()
                || carve.repaired
                || (cand.kind == FileType::Png && carve.validity == Validity::Verified)
            {
                continue;
            }
        }
        if ctx.stop.check() || Instant::now() >= deadline {
            stopped = true;
            state.image_time_limit |= ctx.stop.expired() || Instant::now() >= deadline;
            // D-724: reaching the shared limit is the fragment time limit.
            state.time_exhausted(opts);
            break;
        }
        let attempt = match catch_unwind(AssertUnwindSafe(|| {
            attempt_one(ctx, cand, fs, carve, deadline, warnings)
        })) {
            Ok(Ok(attempt)) => attempt,
            Ok(Err(error)) => {
                if super::budget::is_fatal(&error) {
                    return Err(error);
                }
                failed = failed.saturating_add(1);
                Attempt::Nothing
            }
            Err(payload) => {
                internal_errors.push(InternalError {
                    offset: cand.offset,
                    file_type: cand.kind,
                    message: panic_message(payload.as_ref()),
                });
                Attempt::Nothing
            }
        };
        match attempt {
            Attempt::Joined(data) => {
                if state.seen_hashes.insert(data.sha256.clone()) {
                    state.successful_keys.insert(key);
                    state.successes.push(*data);
                    joined += 1;
                }
            }
            Attempt::Nothing => {}
            Attempt::Stopped => {
                stopped = true;
                // D-187 (B2): a stop or the stage deadline ends the stage
                // now; a head that ran out of its own feeds or memory does
                // not stop the others.
                if ctx.stop.check() || Instant::now() >= deadline {
                    state.image_time_limit |= ctx.stop.expired() || Instant::now() >= deadline;
                    state.time_exhausted(opts);
                    break;
                }
            }
        }
    }
    if stopped {
        warnings.push(Warning::new(
            "IMAGE_REASSEMBLY_LIMIT",
            "image reassembly stopped at a work, time or memory limit; some heads were not completed",
        ));
    }
    if failed > 0 {
        // D-267: an error in one head (a read error, say) is reported, not
        // just counted as a miss.
        warnings.push(Warning::new(
            "IMAGE_REASSEMBLY_FAILED",
            format!("{failed} image reassembly attempt(s) failed with an error and were skipped"),
        ));
    }
    if opts.verbose && joined > 0 {
        crate::ui::negative(format_args!("image reassembly joined {joined} image(s)"));
    }
    Ok(())
}

fn attempt_one(
    ctx: &ReassemblyCtx<'_>,
    cand: &Candidate,
    fs: &FsInfo,
    carve: Option<&CarvedData>,
    deadline: Instant,
    warnings: &mut Vec<Warning>,
) -> Result<Attempt> {
    let opts = ctx.opts;
    let head = match decoder_bytes(ctx, cand) {
        Ok(Some(head)) => head,
        Ok(None) => return Ok(Attempt::Nothing),
        Err(BudgetWaitError::Interrupted) => return Ok(Attempt::Stopped),
        Err(error) => return Err(error.into()),
    };
    let need = head.need;
    let limit = opts.max_validator_memory.min(ctx.budget.limit());
    if need > limit {
        warnings.push(Warning::new(
            "CANDIDATE_SKIPPED_BUDGET",
            format!(
                "image reassembly: head at byte {} needs {} which exceeds the validator memory {}",
                cand.offset,
                human_size(need),
                human_size(limit)
            ),
        ));
        return Ok(Attempt::Nothing);
    }
    // D-306: the decoder, every snapshot and the search's own state. The
    // search counts all of them against this reservation and gives up old
    // rollback points, then the head, when they do not fit.
    let held = search_reservation(cand.kind, need).min(limit);
    let decoder_guard = match BudgetGuard::reserve_interruptible(
        ctx.budget,
        held,
        "holding an image-reassembly decoder",
        ctx.stop,
    ) {
        Ok(guard) => guard,
        Err(BudgetWaitError::Interrupted) => return Ok(Attempt::Stopped),
        Err(BudgetWaitError::TooLarge(_)) => return Ok(Attempt::Nothing),
        Err(error) => return Err(error.into()),
    };
    let lim = Limits {
        cluster: fs.cluster_size,
        max_gap: opts.max_gap,
        max_size: opts.max_size,
        max_feeds: opts
            .max_frag_candidates
            .saturating_mul(FEEDS_PER_UNIT)
            .max(1024),
        max_held: held,
        deadline,
    };
    let reader = SourceReader {
        source: ctx.source,
        extents: ctx.extents,
        cluster: fs.cluster_size,
    };
    let outcome = match cand.kind {
        FileType::Jpeg => {
            let mut dec = jpeg::JpegDecoder::new(need);
            search(&mut dec, &reader, cand.offset, &lim, ctx.stop)
        }
        _ => {
            // D-306: the row the head's own IHDR declares; a decoder that
            // meets a longer one refuses it.
            let mut dec = png::PngDecoder::new(head.row);
            search(&mut dec, &reader, cand.offset, &lim, ctx.stop)
        }
    };
    // D-185 (B1): the decoder is gone once the search ends. Release its
    // reservation before `build` reserves the output buffer on this thread:
    // holding both could wait for memory that only this thread can free.
    drop(decoder_guard);
    let found = match outcome {
        Outcome::Found(found) => found,
        Outcome::NotFound => return Ok(Attempt::Nothing),
        Outcome::Stopped => return Ok(Attempt::Stopped),
    };
    // One fragment is the contiguous file the carve already has.
    if found.pieces.len() < 2 {
        return Ok(Attempt::Nothing);
    }
    if cand.kind == FileType::Jpeg && found.worst_cost > EMIT_MAX_JPEG {
        return Ok(Attempt::Nothing);
    }
    // A JPEG carve that decodes is replaced only when the cluster after it
    // does not decode at all: a poorer score alone does not overrule it.
    if let Some(carve) = carve {
        if cand.kind == FileType::Jpeg
            && carve.validity == Validity::Verified
            && !found.contiguous_invalid
        {
            return Ok(Attempt::Nothing);
        }
    }
    build(ctx, cand, &found)
}

/// The bytes of `pieces`, read in order into one buffer of `total` bytes.
fn read_pieces(
    source: &dyn ImageSource,
    pieces: &[Fragment],
    total: u64,
) -> Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(usize::try_from(total).unwrap_or(usize::MAX))
        .map_err(|_| {
            super::budget::AllocationFailed("cannot reserve the image-reassembly buffer".into())
        })?;
    for piece in pieces {
        let start = bytes.len();
        bytes.resize(
            start + usize::try_from(piece.len).context("fragment length")?,
            0,
        );
        let Some(buf) = bytes.get_mut(start..) else {
            return Ok(None);
        };
        read_exact_at(source, buf, piece.offset)
            .with_context(|| format!("cannot read the image fragment at {}", piece.offset))?;
    }
    Ok(Some(bytes))
}

/// The check that says what chose the fragments and what proves them.
fn join_check(pieces: usize, validity: Validity) -> ValidationCheck {
    ValidationCheck::new(
        "boundary_match_join",
        Some(validity == Validity::Verified),
        if validity == Validity::Verified {
            format!("{pieces} fragments chosen by row continuity; every chunk CRC-32 matches")
        } else {
            format!(
                "{pieces} fragments chosen by block-edge continuity; no checksum proves the order"
            )
        },
    )
}

/// Read, analyse and deep-validate the assembled bytes, and label them.
/// The note a reassembled image carries about how it was joined.
fn reassembly_note(pieces: usize, found: &Found) -> String {
    format!(
        "image reassembly joined {pieces} fragments by boundary continuity ({} decisions, {} ambiguous, {} backtracks, costliest jump {:.2})",
        found.decisions, found.ambiguous, found.backtracks, found.worst_cost
    )
}

fn build(ctx: &ReassemblyCtx<'_>, cand: &Candidate, found: &Found) -> Result<Attempt> {
    let opts = ctx.opts;
    let pieces = &found.pieces;
    let total = pieces
        .iter()
        .try_fold(0u64, |sum, piece| sum.checked_add(piece.len))
        .filter(|&total| total > 0 && total <= opts.max_size);
    let Some(total) = total else {
        return Ok(Attempt::Nothing);
    };
    let _guard = match BudgetGuard::reserve_interruptible(
        ctx.budget,
        total,
        "allocating an image-reassembly buffer",
        ctx.stop,
    ) {
        Ok(guard) => guard,
        Err(BudgetWaitError::Interrupted) => return Ok(Attempt::Stopped),
        Err(BudgetWaitError::TooLarge(_)) => return Ok(Attempt::Nothing),
        Err(error) => return Err(error.into()),
    };
    let Some(bytes) = read_pieces(ctx.source, pieces, total)? else {
        return Ok(Attempt::Nothing);
    };
    let work_limit = effective_max_work(opts);
    let mut work = WorkCounter::new(work_limit);
    let limits = ValidationLimits::new(opts.max_validator_memory.min(ctx.budget.limit()));
    if !work.add(total) {
        return Ok(Attempt::Nothing);
    }
    let meter = work.meter();
    let need =
        analyze_with_limits_meter(cand.kind, &bytes, true, opts.pdf_eof, limits, Some(&meter));
    work.absorb(&meter);
    let Need::Analyzed(mut analysis) = need else {
        return Ok(Attempt::Nothing);
    };
    if !analysis.complete || analysis.score < opts.min_score || analysis.end != bytes.len() {
        return Ok(Attempt::Nothing);
    }
    let meter = work.meter();
    let detail = validate_deep_detail_meter(cand.kind, &bytes, &analysis, limits, Some(&meter));
    work.absorb(&meter);
    let Ok(detail) = detail else {
        return Ok(Attempt::Nothing);
    };
    let status = analysis.status(false);
    let decoded = Validity::from_legacy(detail.validation, status);
    // Nothing that fails the deep decode is written. The deep validator
    // does not decode progressive JPEG (it stops at `structural`); the D-155
    // decoder itself decoded every scan of every MCU, so that is accepted.
    let progressive = cand.kind == FileType::Jpeg
        && crate::signatures::jpeg::frame_claim(&bytes).is_some_and(|claim| claim.progressive);
    let accepted =
        decoded == Validity::Verified || (progressive && decoded == Validity::Structural);
    if !accepted {
        return Ok(Attempt::Nothing);
    }
    let (method, validity, validation) = match cand.kind {
        // Every chunk CRC-32 matched: the bytes are proven, whatever chose them.
        FileType::Png => ("png_boundary_match", Validity::Verified, detail.validation),
        _ => (
            "jpeg_boundary_match",
            Validity::Suspect,
            Validation::Structure,
        ),
    };
    analysis.notes.push(reassembly_note(pieces.len(), found));
    let confidence = analysis.score;
    let super::ValidationDetail {
        notes: validation_notes,
        checks: detail_checks,
        validated_bytes,
        ..
    } = detail;
    let mut validation_checks =
        base_validity_checks(cand.kind, validation, status, &validation_notes);
    validation_checks.extend(detail_checks);
    validation_checks.push(join_check(pieces.len(), validity));
    let first_cut = pieces
        .first()
        .map_or(cand.offset, |piece| piece.offset.saturating_add(piece.len));
    let second = pieces.get(1).map_or(first_cut, |piece| piece.offset);
    let cluster = volume_at(ctx.volumes, cand.offset).map_or(1, |fs| fs.cluster_size.max(1));
    let data = CarvedData {
        candidate: cand.clone(),
        tail_trimmed_bytes: 0,
        payload: PayloadSpec::Join {
            fragments: pieces.clone(),
        },
        output_len: analysis.end as u64,
        analysis,
        sha256: sha256_hex(&bytes),
        sha256_original: None,
        repaired: false,
        repair_suffix: Vec::new(),
        crop_repair: false,
        recovered_rows: None,
        total_rows: None,
        validation,
        validity,
        validation_notes,
        validated_bytes,
        validation_checks,
        fragments: pieces.clone(),
        checks: Some(found.feeds as u64),
        confidence: Some(confidence),
        alternatives: Some(u64::from(found.ambiguous)),
        join: Some(JoinEvidence {
            method: method.to_string(),
            cut: first_cut,
            tail_start: second,
            gap_clusters: second.saturating_sub(first_cut) / cluster,
            unique: found.ambiguous == 0 && validity == Validity::Verified,
        }),
        join_alternatives: None,
        custom: None,
    };
    Ok(Attempt::Joined(Box::new(data)))
}

/// Hidden fuzz entry point for the D-155 decoders: the input is cut into
/// 512-byte clusters and searched as one JPEG and one PNG.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub fn fuzz_image_reassembly(data: &[u8]) {
    struct Mem<'a>(&'a [u8]);
    impl ClusterReader for Mem<'_> {
        fn read(&self, pos: u64, buf: &mut Vec<u8>) -> bool {
            let Ok(start) = usize::try_from(pos) else {
                return false;
            };
            match start
                .checked_add(512)
                .and_then(|end| self.0.get(start..end))
            {
                Some(bytes) => {
                    buf.clear();
                    buf.extend_from_slice(bytes);
                    true
                }
                None => false,
            }
        }
    }
    let data = data.get(..256 * 1024).unwrap_or(data);
    let lim = Limits {
        cluster: 512,
        max_gap: 4,
        max_size: data.len() as u64,
        max_feeds: 4096,
        max_held: 64 * 1024 * 1024,
        deadline: Instant::now() + std::time::Duration::from_secs(5),
    };
    let stop = Stop::new(Instant::now(), std::time::Duration::ZERO, None);
    let reader = Mem(data);
    let mut dec = jpeg::JpegDecoder::new(16 * 1024 * 1024);
    let _ = search(&mut dec, &reader, 0, &lim, &stop);
    let mut dec = png::PngDecoder::new(1024 * 1024);
    let _ = search(&mut dec, &reader, 0, &lim, &stop);
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::image::fuzz_support::MemSource;

    /// D-179 (M6): a JPEG with more than 64 KiB of `APPn` segments before its
    /// frame still gets a decoder size.
    #[test]
    fn d179_frame_past_64_kib_is_found() {
        let jpeg = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/d155_baseline.jpg"),
        )
        .unwrap();
        let mut file = jpeg[..2].to_vec();
        for _ in 0..3 {
            file.extend_from_slice(&[0xFF, 0xE1, 0xFF, 0xFF]);
            file.extend(std::iter::repeat_n(0u8, 0xFFFF - 2));
        }
        file.extend_from_slice(&jpeg[2..]);
        let cand = |kind| Candidate {
            offset: 0,
            extent_end: file.len() as u64,
            extent_id: 0,
            kind,
        };
        let plain = MemSource::new(jpeg.clone());
        let expected = need_of(&plain, &cand(FileType::Jpeg)).unwrap();
        let source = MemSource::new(file.clone());
        assert_eq!(need_of(&source, &cand(FileType::Jpeg)), Some(expected));
        assert_eq!(
            jpeg::store_bytes(&file[..64 * 1024]),
            jpeg::Store::Truncated
        );
        // D-303: a frame past the end of the candidate's extent is not read.
        let short = Candidate {
            extent_end: 128 * 1024,
            ..cand(FileType::Jpeg)
        };
        assert_eq!(need_of(&source, &short), None);
    }

    /// D-306: a decoder whose state is small but whose rollback points are
    /// large. Every cluster decodes; the tenth ends the file.
    struct FatSnapshots {
        fed: u32,
    }

    impl ClusterDecoder for FatSnapshots {
        type Snap = (u32, Vec<u8>);
        fn snapshot(&self) -> Self::Snap {
            (self.fed, vec![0u8; 1 << 20])
        }
        fn restore(&mut self, snap: &Self::Snap) {
            self.fed = snap.0;
        }
        fn feed(&mut self, _bytes: &[u8]) -> Step {
            self.fed += 1;
            let score = Score {
                sum: 1.0,
                n: 1,
                proof: false,
            };
            if self.fed >= 10 {
                Step::End { used: 1, score }
            } else {
                Step::More(score)
            }
        }
        fn commit(&mut self) {}
        fn held_bytes(&self) -> u64 {
            64
        }
        fn snap_bytes(snap: &Self::Snap) -> u64 {
            snap.1.capacity() as u64
        }
    }

    struct Varied;

    impl ClusterReader for Varied {
        fn read(&self, pos: u64, buf: &mut Vec<u8>) -> bool {
            buf.clear();
            buf.extend((0..16u8).map(|i| i.wrapping_add(pos as u8)));
            true
        }
    }

    /// D-306: the search counts its rollback points against `max_held`.
    /// Before, only the decoder's own bytes were counted, so a search whose
    /// snapshots alone outgrew the reservation ran on unaccounted.
    #[test]
    fn d306_rollback_points_count_against_the_reservation() {
        let stop = Stop::new(Instant::now(), std::time::Duration::from_secs(60), None);
        let lim = |max_held| Limits {
            cluster: 16,
            max_gap: 2,
            max_size: 1 << 20,
            max_feeds: 10_000,
            max_held,
            deadline: Instant::now() + std::time::Duration::from_secs(60),
        };
        // Room for every snapshot the window keeps: the file is found.
        let mut dec = FatSnapshots { fed: 0 };
        let found = search(&mut dec, &Varied, 0, &lim(64 << 20), &stop);
        assert!(matches!(found, Outcome::Found(_)), "{found:?}");
        // Room for three: older rollback points are given up, and the
        // contiguous file is still found.
        let mut dec = FatSnapshots { fed: 0 };
        let found = search(&mut dec, &Varied, 0, &lim(3 << 20 | 1 << 19), &stop);
        assert!(matches!(found, Outcome::Found(_)), "{found:?}");
        // Less than one rollback point: the search cannot hold even the
        // head's, so it stops instead of growing past the reservation.
        let mut dec = FatSnapshots { fed: 0 };
        let found = search(&mut dec, &Varied, 0, &lim(512 << 10), &stop);
        assert!(matches!(found, Outcome::Stopped), "{found:?}");
    }

    /// D-306: a PNG decoder counts its rows and its own state, so a
    /// snapshot (a clone) is charged at what it holds.
    #[test]
    fn d306_png_decoder_counts_its_rows() {
        let png = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/d155_photo.png"),
        )
        .unwrap();
        let row = png::head_row_bytes(&png).unwrap();
        let mut dec = png::PngDecoder::new(row);
        let _ = dec.feed(&png[..4096]);
        let held = ClusterDecoder::held_bytes(&dec);
        assert!(held >= 2 * row as u64, "{held} < two rows of {row}");
        assert_eq!(held, png::PngDecoder::snap_bytes(&dec.snapshot()));
        assert!(
            held <= png::decoder_bytes(row),
            "the estimate covers the decoder"
        );
        // A decoder limited below the declared row refuses the head.
        let mut small = png::PngDecoder::new(row - 1);
        assert!(matches!(small.feed(&png[..4096]), Step::Invalid));
    }

    /// [`decoder_bytes`] with a context of its own and a 64 MiB pool.
    fn need_of(source: &dyn ImageSource, cand: &Candidate) -> Option<u64> {
        let budget = Arc::new(MemoryBudget::new(64 << 20));
        let stop = Stop::new(Instant::now(), std::time::Duration::from_secs(60), None);
        let opts = ScanOptions::default();
        let ctx = ReassemblyCtx {
            source,
            candidates: &[],
            extents: &[],
            volumes: &[],
            opts: &opts,
            budget: &budget,
            stop: &stop,
        };
        let need = decoder_bytes(&ctx, cand).unwrap().map(|head| head.need);
        assert_eq!(
            *budget.used.lock().unwrap(),
            0,
            "the head read is given back"
        );
        need
    }

    /// D-261 (tested by D-304): a head left untried because the stage's
    /// deadline passed marks the run nondeterministic; a stage that tries
    /// every head does not.
    #[test]
    fn d261_a_stage_deadline_marks_the_run_nondeterministic() {
        let jpeg = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/d155_baseline.jpg"),
        )
        .unwrap();
        let cluster = 4096u64;
        let len = (jpeg.len() as u64).div_ceil(cluster) * cluster;
        let mut data = jpeg;
        data.resize(len as usize, 0);
        let source = MemSource::new(data);
        let fs = FsInfo {
            kind: crate::fs::FsKind::Fat32,
            offset: 0,
            length: len,
            bytes_per_sector: 512,
            sectors_per_cluster: 8,
            cluster_size: cluster,
            data_start: 0,
            total_clusters: len / cluster,
            free_clusters: len / cluster,
            free_extents: vec![Extent { offset: 0, len }],
            partition_index: None,
            partition_type: None,
            label: None,
            details: std::collections::BTreeMap::new(),
            fat_cache: None,
            boot_at: None,
        };
        let candidates = [Candidate {
            offset: 0,
            extent_end: len,
            extent_id: 0,
            kind: FileType::Jpeg,
        }];
        let extents = [Extent { offset: 0, len }];
        let budget = Arc::new(MemoryBudget::new(64 << 20));
        let stop = Stop::new(Instant::now(), std::time::Duration::from_secs(60), None);
        let run = |limit: std::time::Duration| {
            let opts = ScanOptions {
                types: vec![FileType::Jpeg],
                frag_time_limit: limit,
                ..ScanOptions::default()
            };
            let ctx = ReassemblyCtx {
                source: &source,
                candidates: &candidates,
                extents: &extents,
                volumes: std::slice::from_ref(&fs),
                opts: &opts,
                budget: &budget,
                stop: &stop,
            };
            let mut state = FragmentScanState::new(Instant::now(), &[], &opts, &[]);
            let mut warnings = Vec::new();
            let mut errors = Vec::new();
            reassemble_images(&ctx, &[], &mut state, &mut warnings, &mut errors).unwrap();
            state.image_time_limit
        };
        assert!(run(std::time::Duration::ZERO));
        assert!(!run(std::time::Duration::from_secs(60)));
    }

    /// D-724 (review N2): image reassembly shares the fragment stage's
    /// `--fragment-time-limit` instead of starting its own: a fragment stage
    /// that has already used the limit tries no image head, and the stop is
    /// the fragment time limit (`FRAGMENT_TIME_LIMIT`) as well as an image
    /// reassembly one. Before, the stage started a fresh limit and joined the
    /// head.
    #[test]
    fn d724_image_reassembly_shares_the_fragment_deadline() {
        let jpeg = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/d155_baseline.jpg"),
        )
        .unwrap();
        let cluster = 4096u64;
        let len = (jpeg.len() as u64).div_ceil(cluster) * cluster;
        let mut data = jpeg;
        data.resize(len as usize, 0);
        let source = MemSource::new(data);
        let fs = FsInfo {
            kind: crate::fs::FsKind::Fat32,
            offset: 0,
            length: len,
            bytes_per_sector: 512,
            sectors_per_cluster: 8,
            cluster_size: cluster,
            data_start: 0,
            total_clusters: len / cluster,
            free_clusters: len / cluster,
            free_extents: vec![Extent { offset: 0, len }],
            partition_index: None,
            partition_type: None,
            label: None,
            details: std::collections::BTreeMap::new(),
            fat_cache: None,
            boot_at: None,
        };
        let candidates = [Candidate {
            offset: 0,
            extent_end: len,
            extent_id: 0,
            kind: FileType::Jpeg,
        }];
        let extents = [Extent { offset: 0, len }];
        let budget = Arc::new(MemoryBudget::new(64 << 20));
        let stop = Stop::new(Instant::now(), std::time::Duration::from_secs(60), None);
        let limit = std::time::Duration::from_millis(20);
        let opts = ScanOptions {
            types: vec![FileType::Jpeg],
            frag_time_limit: limit,
            ..ScanOptions::default()
        };
        let ctx = ReassemblyCtx {
            source: &source,
            candidates: &candidates,
            extents: &extents,
            volumes: std::slice::from_ref(&fs),
            opts: &opts,
            budget: &budget,
            stop: &stop,
        };
        // The fragment stage started more than its limit ago.
        let mut state = FragmentScanState::new(Instant::now(), &[], &opts, &[]);
        std::thread::sleep(limit * 2);
        let mut warnings = Vec::new();
        let mut errors = Vec::new();
        reassemble_images(&ctx, &[], &mut state, &mut warnings, &mut errors).unwrap();
        assert!(state.image_time_limit);
        assert!(state.time_limit, "the fragment time limit was reached");
        assert!(
            state.successes.is_empty(),
            "no head is tried past the limit"
        );
    }

    /// The fuzz entry runs to the end on the committed seeds, on every
    /// truncation of them and on byte flips spread over them.
    #[test]
    fn d155_fuzz_entry_survives_seeds_truncations_and_flips() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fuzz/corpus/fuzz_image_reassembly");
        let mut seeds = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let data = std::fs::read(entry.unwrap().path()).unwrap();
            seeds += 1;
            for end in (0..=data.len()).step_by(97) {
                super::fuzz_image_reassembly(&data[..end]);
            }
            for (i, at) in (0..data.len()).step_by(53).enumerate() {
                let mut flipped = data.clone();
                flipped[at] ^= 1 << (i % 8);
                super::fuzz_image_reassembly(&flipped);
            }
        }
        assert!(seeds >= 3);
    }
}
