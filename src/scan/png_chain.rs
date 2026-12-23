#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! Chained chunk-CRC search for PNG files in three or more fragments
//! (`--max-fragments`, D-131).
//!
//! The two-fragment oracle of H-30 closes one broken chunk with one tail that
//! runs to the footer. A file in three or more pieces has a second break
//! inside that tail. This module applies the same oracle to the tail's own
//! chunk sequence, hop by hop:
//!
//! 1. Walk the chunks of the current fragment. Every chunk whose CRC-32
//!    verifies is genuine.
//! 2. The first chunk that fails, or whose header is unreadable, marks the end
//!    of the fragment.
//! 3. A broken chunk is closed by trying every cluster-aligned cut inside it
//!    and every forward gap of up to `--max-gap` clusters; the candidate is
//!    accepted only when the CRC-32 over prefix and tail equals the stored one.
//!    A cut exactly on a chunk boundary is closed by a following chunk that
//!    verifies on its own.
//! 4. Continue from the new fragment until `IEND` verifies.
//!
//! The search is exhaustive inside its bounds and answers only when exactly
//! one complete chain exists. Two chains (for example a duplicated fragment)
//! give no answer rather than a guess. The caller still deep-validates the
//! assembled bytes; a CRC chain is an oracle, not the verdict.
//!
//! Not handled, by design: a chunk that is interrupted twice, a cut inside a
//! chunk header, fragments that follow each other backwards, and chunks above
//! 1 MiB. Each of these leaves the head as the ordinary carve.

use super::{
    analyze_with_limits_meter, base_validity_checks, effective_max_work, join_none,
    join_skipped_budget, join_work_limit, range_covered, validate_deep_detail_meter, Analysis,
    BudgetGuard, BudgetWaitError, CarvedData, Fragment, FragmentJoinCtx, FragmentScanState,
    InternalError, JoinAttempt, JoinEvidence, Need, PayloadSpec, Stop, ValidationLimits, Validity,
    Warning, WorkCounter,
};
use crate::io::{read_exact_at, ImageSource};
use crate::signatures::{FileType, ValidationMode};
use crate::util::{sha256_hex, Extent};
use anyhow::{Context, Result};
use crc32fast::Hasher;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Instant;

/// Largest chunk the search verifies, data bytes.
const MAX_CHUNK: u64 = 1024 * 1024;
/// Cluster-aligned cut positions tried inside one broken chunk.
const MAX_CUTS: usize = 64;
/// Junction solutions followed from one break before the head is ambiguous.
const MAX_SOLUTIONS: usize = 4;
/// Complete chains kept before the search stops: one is an answer, two are not.
const MAX_CHAINS: usize = 2;

/// Inputs of one search.
pub(super) struct ChainSearch<'a> {
    pub(super) source: &'a dyn ImageSource,
    pub(super) extents: &'a [Extent],
    /// Physical offset of the PNG signature.
    pub(super) head: u64,
    pub(super) cluster: u64,
    /// Most clusters between two consecutive fragments.
    pub(super) max_gap: u64,
    /// Most fragments in one chain, the head included.
    pub(super) max_fragments: usize,
    /// Largest assembled file in bytes.
    pub(super) max_size: u64,
    /// Junction checks allowed before the search gives up.
    pub(super) check_budget: usize,
    pub(super) stop: &'a Stop,
    pub(super) deadline: Instant,
}

/// How a search ended.
#[derive(Debug)]
pub(super) enum ChainOutcome {
    /// Exactly one complete chain, in physical order.
    Found(Vec<Fragment>),
    /// Two or more complete chains, or too many junction solutions.
    Ambiguous,
    /// No complete chain exists within the limits.
    NotFound,
    /// A limit or a stop request ended the search before it was exhaustive.
    Stopped,
}

#[derive(Clone, Copy)]
struct Piece {
    /// Offset of the piece in the assembled file.
    vstart: u64,
    /// Physical offset of its first byte.
    pstart: u64,
}

enum Walk {
    /// `IEND` verified; the value is the end of the assembled file.
    Complete(u64),
    /// A chunk whose CRC fails or that runs past the readable bytes.
    Broken { pos: u64, len: u64, ctype: [u8; 4] },
    /// No plausible chunk header at this offset.
    Boundary(u64),
    /// A limit or a stop request.
    Stopped,
}

struct Junction {
    /// Assembled-file offset where the fragment ends.
    cut: u64,
    /// Physical offset of the next fragment.
    tail_start: u64,
    /// Assembled-file offset where the chunk walk resumes.
    resume: u64,
}

struct Search<'a, 'b> {
    cfg: &'b ChainSearch<'a>,
    checks: usize,
    stopped: bool,
    ambiguous: bool,
    chains: Vec<(Vec<Piece>, u64)>,
    scratch: Vec<u8>,
}

fn be32(bytes: &[u8]) -> Option<u32> {
    <[u8; 4]>::try_from(bytes.get(..4)?)
        .ok()
        .map(u32::from_be_bytes)
}

impl ChainSearch<'_> {
    /// Run the search.
    pub(super) fn run(&self) -> ChainOutcome {
        if self.cluster == 0 || self.max_fragments < 3 {
            return ChainOutcome::NotFound;
        }
        let mut search = Search {
            cfg: self,
            checks: 0,
            stopped: false,
            ambiguous: false,
            chains: Vec::new(),
            scratch: Vec::new(),
        };
        let mut pieces = vec![Piece {
            vstart: 0,
            pstart: self.head,
        }];
        search.extend(&mut pieces, 8);
        if search.stopped {
            return ChainOutcome::Stopped;
        }
        if search.ambiguous || search.chains.len() > 1 {
            return ChainOutcome::Ambiguous;
        }
        match search.chains.pop() {
            Some((pieces, end)) => ChainOutcome::Found(fragments_of(&pieces, end)),
            None => ChainOutcome::NotFound,
        }
    }
}

/// The physical fragments of a chain whose assembled file ends at `end`.
fn fragments_of(pieces: &[Piece], end: u64) -> Vec<Fragment> {
    pieces
        .iter()
        .enumerate()
        .map(|(index, piece)| {
            let next = pieces.get(index + 1).map_or(end, |next| next.vstart);
            Fragment {
                offset: piece.pstart,
                len: next.saturating_sub(piece.vstart),
            }
        })
        .collect()
}

impl Search<'_, '_> {
    fn must_stop(&mut self) -> bool {
        if self.stopped || self.cfg.stop.check() || Instant::now() >= self.cfg.deadline {
            self.stopped = true;
        }
        self.stopped
    }

    fn charge(&mut self) -> bool {
        self.checks += 1;
        if self.checks > self.cfg.check_budget {
            self.stopped = true;
        }
        !self.stopped
    }

    /// Read `buf.len()` bytes at `phys` if they lie inside one scanned extent.
    fn read(&self, phys: u64, buf: &mut [u8]) -> bool {
        let Some(end) = phys.checked_add(buf.len() as u64) else {
            return false;
        };
        range_covered(self.cfg.extents, phys, end)
            && read_exact_at(self.cfg.source, buf, phys).is_ok()
    }

    /// Bytes readable without a break from `phys` to the end of its extent.
    fn run_len(&self, phys: u64) -> u64 {
        self.cfg
            .extents
            .iter()
            .find(|extent| extent.contains(phys))
            .map_or(0, |extent| extent.end().saturating_sub(phys))
    }

    fn extend(&mut self, pieces: &mut Vec<Piece>, from: u64) {
        if self.stopped || self.ambiguous {
            return;
        }
        match self.walk(pieces, from) {
            Walk::Stopped => self.stopped = true,
            Walk::Complete(end) => {
                // A head that is whole on its own is not a chain.
                if pieces.len() > 1 {
                    self.chains.push((pieces.clone(), end));
                    if self.chains.len() >= MAX_CHAINS {
                        self.ambiguous = true;
                    }
                }
            }
            Walk::Broken { pos, len, ctype } => {
                if pieces.len() < self.cfg.max_fragments {
                    let found = self.broken_junctions(pieces, pos, len, ctype);
                    self.follow(pieces, found);
                }
            }
            Walk::Boundary(pos) => {
                if pieces.len() < self.cfg.max_fragments {
                    let found = self.boundary_junctions(pieces, pos);
                    self.follow(pieces, found);
                }
            }
        }
    }

    fn follow(&mut self, pieces: &mut Vec<Piece>, found: Vec<Junction>) {
        if found.len() > MAX_SOLUTIONS {
            self.ambiguous = true;
            return;
        }
        for junction in found {
            pieces.push(Piece {
                vstart: junction.cut,
                pstart: junction.tail_start,
            });
            self.extend(pieces, junction.resume);
            pieces.pop();
            if self.stopped || self.ambiguous {
                return;
            }
        }
    }

    /// Walk the chunks of the last fragment from assembled offset `from`.
    fn walk(&mut self, pieces: &[Piece], from: u64) -> Walk {
        let Some(last) = pieces.last().copied() else {
            return Walk::Stopped;
        };
        let mut pos = from;
        loop {
            if self.must_stop() || pos > self.cfg.max_size {
                return Walk::Stopped;
            }
            let phys = last.pstart.saturating_add(pos.saturating_sub(last.vstart));
            let mut header = [0u8; 8];
            if !self.read(phys, &mut header) {
                return Walk::Boundary(pos);
            }
            let len = u64::from(be32(&header).unwrap_or(u32::MAX));
            let ctype = [header[4], header[5], header[6], header[7]];
            if !ctype.iter().all(u8::is_ascii_alphabetic) || len > MAX_CHUNK {
                return Walk::Boundary(pos);
            }
            let Ok(body_len) = usize::try_from(len + 4) else {
                return Walk::Stopped;
            };
            self.scratch.clear();
            self.scratch.resize(body_len, 0);
            let mut body = std::mem::take(&mut self.scratch);
            let readable = self.read(phys + 8, &mut body);
            let verified = readable && chunk_crc_ok(&ctype, &body);
            self.scratch = body;
            if !verified {
                return Walk::Broken { pos, len, ctype };
            }
            pos += 12 + len;
            if ctype == *b"IEND" {
                return Walk::Complete(pos);
            }
        }
    }

    /// Closing a chunk with a bad CRC: every aligned cut inside it, every
    /// forward gap, accepted only when the CRC-32 matches.
    fn broken_junctions(
        &mut self,
        pieces: &[Piece],
        pos: u64,
        len: u64,
        ctype: [u8; 4],
    ) -> Vec<Junction> {
        let mut found = Vec::new();
        let Some(last) = pieces.last().copied() else {
            return found;
        };
        let cluster = self.cfg.cluster;
        let data_start = pos + 8;
        let data_end = data_start + len;
        let chunk_end = data_end + 4;
        let readable_end = last.vstart.saturating_add(self.run_len(last.pstart));
        let lowest = data_start.max(last.vstart + 1);
        let first_cut = lowest.div_ceil(cluster) * cluster;
        let cuts: Vec<u64> = (0..MAX_CUTS as u64)
            .map(|index| first_cut + index * cluster)
            .take_while(|&cut| cut < chunk_end && cut <= readable_end)
            .collect();
        let (Some(&last_cut), Some(&top)) = (cuts.last(), cuts.first()) else {
            return found;
        };
        // Everything the fragment holds of the chunk, up to the last cut.
        let have = last_cut.min(chunk_end) - data_start;
        let Ok(have_len) = usize::try_from(have) else {
            return found;
        };
        let mut chunk_head = vec![0u8; have_len];
        let head_phys = last.pstart + (data_start - last.vstart);
        if !self.read(head_phys, &mut chunk_head) {
            return found;
        }
        // CRC state after the chunk type and the data before each cut.
        let mut states: Vec<Hasher> = Vec::with_capacity(cuts.len());
        let mut hasher = Hasher::new();
        hasher.update(&ctype);
        let mut fed = 0usize;
        for &cut in &cuts {
            let upto = usize::try_from(cut.min(data_end) - data_start).unwrap_or(0);
            if let Some(bytes) = chunk_head.get(fed..upto) {
                hasher.update(bytes);
                fed = upto;
            }
            states.push(hasher.clone());
        }
        let need_top = chunk_end - top;
        let Ok(need_top_len) = usize::try_from(need_top) else {
            return found;
        };
        let pcut_top = last.pstart + (top - last.vstart);
        let mut window = vec![0u8; need_top_len];
        for gap in 1..=self.cfg.max_gap {
            if self.must_stop() {
                break;
            }
            let Some(tail_top) = gap
                .checked_mul(cluster)
                .and_then(|skip| pcut_top.checked_add(skip))
            else {
                break;
            };
            // The window of cut `i` is the suffix of the window of the first
            // cut that starts `i` clusters later, so one read serves them all.
            if !self.read(tail_top, &mut window) {
                continue;
            }
            for (index, (&cut, state)) in cuts.iter().zip(&states).enumerate() {
                if !self.charge() {
                    return found;
                }
                let skip = usize::try_from(cut - top).unwrap_or(usize::MAX);
                let Some(tail) = window.get(skip..) else {
                    continue;
                };
                let suffix_len = usize::try_from(data_end.saturating_sub(cut)).unwrap_or(0);
                let (Some(suffix), Some(rest)) = (tail.get(..suffix_len), tail.get(suffix_len..))
                else {
                    continue;
                };
                // The stored CRC: its bytes already in the fragment (a cut
                // inside the CRC field) followed by those in the tail.
                let mut stored = Vec::with_capacity(4);
                if cut > data_end {
                    let from = usize::try_from(data_end - data_start).unwrap_or(0);
                    let to = usize::try_from(cut - data_start).unwrap_or(0);
                    if let Some(bytes) = chunk_head.get(from..to) {
                        stored.extend_from_slice(bytes);
                    }
                }
                stored.extend_from_slice(rest);
                let mut candidate = state.clone();
                candidate.update(suffix);
                if be32(&stored) == Some(candidate.finalize()) && stored.len() == 4 {
                    let tail_start = tail_top.saturating_add((index as u64) * cluster);
                    found.push(Junction {
                        cut,
                        tail_start,
                        resume: chunk_end,
                    });
                    if found.len() > MAX_SOLUTIONS {
                        return found;
                    }
                }
            }
        }
        found
    }

    /// Closing a cut exactly on a chunk boundary: the next fragment starts
    /// with a chunk that verifies on its own.
    fn boundary_junctions(&mut self, pieces: &[Piece], pos: u64) -> Vec<Junction> {
        let mut found = Vec::new();
        let Some(last) = pieces.last().copied() else {
            return found;
        };
        let cluster = self.cfg.cluster;
        if !pos.is_multiple_of(cluster) || pos <= last.vstart {
            return found;
        }
        let pcut = last.pstart + (pos - last.vstart);
        for gap in 1..=self.cfg.max_gap {
            if self.must_stop() || !self.charge() {
                break;
            }
            let Some(tail_start) = gap
                .checked_mul(cluster)
                .and_then(|skip| pcut.checked_add(skip))
            else {
                break;
            };
            let mut header = [0u8; 8];
            if !self.read(tail_start, &mut header) {
                continue;
            }
            let len = u64::from(be32(&header).unwrap_or(u32::MAX));
            let ctype = [header[4], header[5], header[6], header[7]];
            if !ctype.iter().all(u8::is_ascii_alphabetic) || len > MAX_CHUNK {
                continue;
            }
            let Ok(body_len) = usize::try_from(len + 4) else {
                continue;
            };
            let mut body = vec![0u8; body_len];
            if self.read(tail_start + 8, &mut body) && chunk_crc_ok(&ctype, &body) {
                found.push(Junction {
                    cut: pos,
                    tail_start,
                    resume: pos,
                });
                if found.len() > MAX_SOLUTIONS {
                    break;
                }
            }
        }
        found
    }
}

/// Whether `body` (chunk data followed by its CRC) matches `ctype`.
fn chunk_crc_ok(ctype: &[u8; 4], body: &[u8]) -> bool {
    let Some(split) = body.len().checked_sub(4) else {
        return false;
    };
    let (Some(data), Some(stored)) = (body.get(..split), be32(body.get(split..).unwrap_or(&[])))
    else {
        return false;
    };
    let mut hasher = Hasher::new();
    hasher.update(ctype);
    hasher.update(data);
    hasher.finalize() == stored
}

/// Deep-validate the assembled bytes of one chain.
///
/// This mirrors `try_fragment_join` for any number of fragments: the bytes
/// are analysed and decoded, and the result is kept only when its honesty
/// label is `verified`.
fn try_fragment_chain(
    source: &dyn ImageSource,
    cand: &super::Candidate,
    pieces: &[Fragment],
    opts: &super::ScanOptions,
    budget: &super::MemoryBudget,
    stop: &Stop,
) -> Result<JoinAttempt> {
    let total = pieces
        .iter()
        .try_fold(0u64, |sum, piece| sum.checked_add(piece.len));
    let Some(total) = total.filter(|&total| total > 0 && total <= opts.max_size) else {
        return Ok(join_none());
    };
    let _guard = match BudgetGuard::reserve_interruptible(
        budget,
        total,
        "allocating a PNG chain buffer",
        stop,
    ) {
        Ok(guard) => guard,
        Err(BudgetWaitError::Interrupted) => return Ok(join_none()),
        Err(BudgetWaitError::TooLarge(_)) => return Ok(join_skipped_budget(cand.offset, total)),
        Err(error) => return Err(error.into()),
    };
    let work_limit = effective_max_work(opts);
    let mut work = WorkCounter::new(work_limit);
    let limits = ValidationLimits::new(opts.max_validator_memory.min(budget.limit()));
    if !work.add(total) {
        return Ok(join_work_limit(
            cand,
            work.used().saturating_add(total),
            work_limit,
            false,
        ));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(usize::try_from(total).unwrap_or(usize::MAX))
        .map_err(|_| {
            super::budget::AllocationFailed("cannot reserve the PNG chain buffer".into())
        })?;
    for piece in pieces {
        let start = bytes.len();
        bytes.resize(
            start + usize::try_from(piece.len).context("fragment length")?,
            0,
        );
        let Some(buf) = bytes.get_mut(start..) else {
            return Ok(join_none());
        };
        read_exact_at(source, buf, piece.offset)
            .with_context(|| format!("cannot read the PNG chain fragment at {}", piece.offset))?;
    }
    let meter = work.meter();
    let need =
        analyze_with_limits_meter(cand.kind, &bytes, true, opts.pdf_eof, limits, Some(&meter));
    work.absorb(&meter);
    let analysis = match need {
        Need::Analyzed(analysis) => analysis,
        Need::WorkLimit => return Ok(join_work_limit(cand, work.used(), work_limit, false)),
        _ => return Ok(join_none()),
    };
    // The chain ends at IEND, so a sound analysis ends exactly there.
    if !analysis.complete || analysis.score < opts.min_score || analysis.end != bytes.len() {
        return Ok(join_none());
    }
    let validated = analysis.end as u64;
    if !work.add(validated) {
        return Ok(join_work_limit(
            cand,
            work.used().saturating_add(validated),
            work_limit,
            true,
        ));
    }
    let limits = ValidationLimits::new(opts.max_validator_memory.min(budget.limit()));
    let meter = work.meter();
    let detail = validate_deep_detail_meter(cand.kind, &bytes, &analysis, limits, Some(&meter));
    work.absorb(&meter);
    let Ok(detail) = detail else {
        return Ok(join_work_limit(cand, work.used(), work_limit, true));
    };
    let status = analysis.status(false);
    let validation = detail.validation;
    let validity = Validity::from_legacy(validation, status);
    if validity != Validity::Verified {
        return Ok(JoinAttempt {
            data: None,
            deep_checked: true,
            skipped_budget: None,
            work_limit: None,
        });
    }
    let data = chain_carved_data(cand, pieces, analysis, &bytes, detail, status, validity);
    Ok(JoinAttempt {
        data: Some(data),
        deep_checked: true,
        skipped_budget: None,
        work_limit: None,
    })
}

/// The report record of a validated chain.
fn chain_carved_data(
    cand: &super::Candidate,
    pieces: &[Fragment],
    mut analysis: Analysis,
    bytes: &[u8],
    detail: super::ValidationDetail,
    status: super::Status,
    validity: Validity,
) -> CarvedData {
    analysis.notes.push(format!(
        "fragment recovery deep-validated {} fragments joined by a PNG chunk-CRC chain",
        pieces.len()
    ));
    let confidence = analysis.score;
    let super::ValidationDetail {
        notes: validation_notes,
        checks: detail_checks,
        validated_bytes,
        validation,
        ..
    } = detail;
    let mut validation_checks =
        base_validity_checks(cand.kind, validation, status, &validation_notes);
    validation_checks.extend(detail_checks);
    CarvedData {
        candidate: cand.clone(),
        tail_trimmed_bytes: 0,
        payload: PayloadSpec::Join {
            fragments: pieces.to_vec(),
        },
        output_len: analysis.end as u64,
        analysis,
        sha256: sha256_hex(bytes),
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
        fragments: pieces.to_vec(),
        checks: None,
        confidence: Some(confidence),
        alternatives: None,
        join: None,
        join_alternatives: None,
        custom: None,
    }
}

/// Try to assemble a PNG head that the two-fragment joins could not close.
///
/// One work unit of `--max-frag-candidates` is charged for the search and one
/// for the deep validation, so the budget stays authoritative.
pub(super) fn attempt_png_chain(
    ctx: &FragmentJoinCtx<'_>,
    state: &mut FragmentScanState,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> Result<Option<CarvedData>> {
    let FragmentJoinCtx {
        source,
        cand,
        fs,
        extents,
        opts,
        budget,
        stop,
        frag_deadline,
        ..
    } = *ctx;
    // D-723 (review P10): the time check comes first, so that a head of
    // another kind that reaches this fallback past the deadline still marks
    // the stage timed out (it was skipped by the kind check before).
    if state.time_exhausted(opts)
        || cand.kind != FileType::Png
        || opts.max_fragments < 3
        || opts.validate != ValidationMode::Decode
        // Fragment starts are cluster-aligned; a head at an odd offset is not
        // the start of a file the filesystem allocated.
        || !super::is_cluster_boundary(cand.offset, fs)
        || stop.check()
        || state.work_exhausted(state.work_budget(opts))
    {
        return Ok(None);
    }
    state.work_units += 1;
    let search = ChainSearch {
        source,
        extents,
        head: cand.offset,
        cluster: fs.cluster_size,
        max_gap: opts.max_gap,
        max_fragments: opts.max_fragments,
        max_size: opts.max_size,
        check_budget: opts.max_frag_candidates.saturating_mul(64).max(4096),
        stop,
        deadline: frag_deadline,
    };
    let outcome = match catch_unwind(AssertUnwindSafe(|| search.run())) {
        Ok(outcome) => outcome,
        Err(payload) => {
            internal_errors.push(InternalError {
                offset: cand.offset,
                file_type: cand.kind,
                message: super::panic_message(payload.as_ref()),
            });
            return Ok(None);
        }
    };
    let ChainOutcome::Found(pieces) = outcome else {
        return Ok(None);
    };
    state.work_units += 1;
    let attempt = match catch_unwind(AssertUnwindSafe(|| {
        try_fragment_chain(source, cand, &pieces, opts, budget, stop)
    })) {
        Ok(Ok(attempt)) => attempt,
        Ok(Err(error)) => {
            if super::budget::is_fatal(&error) {
                return Err(error);
            }
            return Ok(None);
        }
        Err(payload) => {
            internal_errors.push(InternalError {
                offset: cand.offset,
                file_type: cand.kind,
                message: super::panic_message(payload.as_ref()),
            });
            return Ok(None);
        }
    };
    if let Some(limit) = attempt.work_limit {
        state.work_limits.push(limit);
    }
    if let Some((offset, needed)) = attempt.skipped_budget {
        warnings.push(Warning::new(
            "CANDIDATE_SKIPPED_BUDGET",
            format!(
                "fragment recovery: PNG chain at byte {offset} needs {} which exceeds --max-memory {}",
                super::human_size(needed),
                super::human_size(budget.limit())
            ),
        ));
    }
    let Some(mut data) = attempt.data else {
        return Ok(None);
    };
    if !state.seen_hashes.insert(data.sha256.clone()) {
        return Ok(None);
    }
    let first_cut = pieces
        .first()
        .map_or(cand.offset, |piece| piece.offset.saturating_add(piece.len));
    let second = pieces.get(1).map_or(first_cut, |piece| piece.offset);
    data.join = Some(JoinEvidence {
        method: "png_chunk_crc".to_string(),
        cut: first_cut,
        tail_start: second,
        gap_clusters: second.saturating_sub(first_cut) / fs.cluster_size.max(1),
        unique: true,
    });
    data.checks = Some(1);
    data.alternatives = Some(1);
    Ok(Some(data))
}
