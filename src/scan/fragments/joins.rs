//! B-06 join candidates: ranking, the PNG chunk-CRC oracle and the gap and
//! filler joins.

use super::*;

pub(in crate::scan) fn join_rank(
    join: &FragmentJoin,
) -> (u8, u64, std::cmp::Reverse<u64>, u64, u64, u64, u64) {
    (
        // H-30: the PNG CRC/chunk-header oracle explains a gap directly, so it
        // is tried before filler-only candidates even though the gap bytes may
        // be high entropy. Existing joins keep their relative ordering.
        u8::from(!join.png_oracle),
        join.unexplained_gap(),
        // Among fully explained gaps, more filler evidence is stronger than a
        // merely smaller gap; a three-cluster zero run is a better split than
        // one zero cluster cut out of a contiguous file.
        std::cmp::Reverse(join.gap_matches),
        join.gap_clusters,
        join.tail_start,
        join.footer_end,
        join.cut,
    )
}

pub(in crate::scan) type JoinRank = (u8, u64, std::cmp::Reverse<u64>, u64, u64, u64, u64);

/// H-39: heap entry ordered by [`join_rank`] only. Two joins with the same rank
/// are the same geometry, so dropping one is not observable. The heap keeps the
/// best `max_frag_candidates` filler joins while they are enumerated and its
/// root supplies the worst retained rank, which lets the monotone gap scan stop
/// early without changing the sort-then-truncate result.
#[derive(Clone, Copy)]
pub(in crate::scan) struct RankedJoin {
    rank: JoinRank,
    pub(in crate::scan) join: FragmentJoin,
}

impl PartialEq for RankedJoin {
    fn eq(&self, other: &Self) -> bool {
        self.rank == other.rank
    }
}

impl Eq for RankedJoin {}

impl PartialOrd for RankedJoin {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedJoin {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank.cmp(&other.rank)
    }
}

/// H-30: derive PNG bifragment candidates from the chunk CRC-32 oracle.
///
/// The oracle is only a candidate generator. Every join returned here still
/// goes through the unchanged structural analysis and deep decode validator in
/// [`try_fragment_join`]. All reads are checked against scanned extents, so an
/// allocated island cannot be sampled unless `--mode raw` selected it.
pub(super) const PNG_ORACLE_HEAD_CAP: u64 = 8 * 1024 * 1024;

/// D-314: the PNG oracle head is charged to `--max-memory`, and a small pool
/// reads less of it: at most a quarter of the largest request it accepts.
pub(in crate::scan) fn png_oracle_cap(budget: &MemoryBudget) -> u64 {
    PNG_ORACLE_HEAD_CAP.min(budget.limit() / 4).max(16)
}
const PNG_ORACLE_CHUNK_CAP: usize = 1024 * 1024;
const PNG_ORACLE_CUT_CAP: usize = 64;
const PNG_ORACLE_FOOTERS: usize = 8;

pub(in crate::scan) struct CandidateJoinsCtx<'a> {
    pub(in crate::scan) source: &'a dyn ImageSource,
    pub(in crate::scan) cand: &'a Candidate,
    pub(in crate::scan) fs: &'a FsInfo,
    pub(in crate::scan) extents: &'a [Extent],
    pub(in crate::scan) opts: &'a ScanOptions,
    pub(in crate::scan) budget: &'a MemoryBudget,
    pub(in crate::scan) stop: &'a Stop,
    /// H-39: B-06's fragment-stage wall-clock safety net. Work units remain
    /// authoritative; this only bounds a single head's expensive enumeration.
    pub(in crate::scan) frag_deadline: Instant,
    /// What is known about the clusters behind the head.
    pub(in crate::scan) gap_flags: &'a RefCell<GapFlagWindow>,
    /// D-152: the length of the file as its head declares it, for the types
    /// that do (SQLite, MP4 with its index first).
    pub(in crate::scan) declared: Option<u64>,
}

impl CandidateJoinsCtx<'_> {
    /// D-622 (review R16): whether a stop or the fragment stage's deadline
    /// ends the enumeration. Every loop that enumerates joins asks it once per
    /// step: `Stop::check` already reads the clock as often.
    fn out_of_time(&self) -> bool {
        self.stop.check() || Instant::now() >= self.frag_deadline
    }
}

/// Compute a CRC-32 over `ctype` and a byte range split across two sources.
/// `prefix` is the head slice, `tail` the first bytes at the candidate tail
/// offset. Each hasher carries an explicit byte count so `Hasher::combine`
/// reproduces a contiguous CRC without concatenating the bytes.
fn png_split_crc(ctype: &[u8; 4], prefix: &[u8], tail: &[u8]) -> u32 {
    let mut head_crc = Hasher::new();
    head_crc.update(ctype);
    head_crc.update(prefix);
    let mut tail_crc = Hasher::new();
    tail_crc.update(tail);
    head_crc.combine(&tail_crc);
    head_crc.finalize()
}

fn push_png_join(
    ctx: &CandidateJoinsCtx<'_>,
    out: &mut Vec<FragmentJoin>,
    seen: &mut HashSet<(u64, u64, u64)>,
    cut_rel: usize,
    tail_start: u64,
    footer_end: u64,
    gap_clusters: u64,
) {
    let Some(cut_abs) = ctx.cand.offset.checked_add(cut_rel as u64) else {
        return;
    };
    if tail_start <= cut_abs || !seen.insert((cut_abs, tail_start, footer_end)) {
        return;
    }
    out.push(FragmentJoin {
        cut: cut_abs,
        tail_start,
        footer_end,
        gap_clusters,
        gap_matches: gap_clusters,
        png_oracle: true,
    });
}

/// Read the bounded head once and locate its first chunk-level CRC gap.
///
/// D-314: the head is charged to the pool for as long as the joins use it;
/// when the pool cannot hold it now, the CRC oracle is not tried for this head.
///
/// D-507 (review R4): the head is charged before it is allocated, so an
/// allocator that still refuses it ends the scan (D-346) instead of
/// passing the oracle over without a word.
fn png_crc_head<'a>(
    ctx: &CandidateJoinsCtx<'a>,
) -> Result<Option<(PngCrcGap, Vec<u8>, BudgetGuard<'a>)>> {
    let Ok(cluster) = usize::try_from(ctx.fs.cluster_size) else {
        return Ok(None);
    };
    if cluster == 0 {
        return Ok(None);
    }
    let full_span = ctx.cand.extent_end.saturating_sub(ctx.cand.offset);
    let head_span = ctx.opts.max_size.min(full_span);
    let cap = png_oracle_cap(ctx.budget).min(head_span).max(16);
    let Ok(head_len) = usize::try_from(cap) else {
        return Ok(None);
    };
    if head_len < 16 || !range_covered(ctx.extents, ctx.cand.offset, ctx.cand.offset + cap) {
        return Ok(None);
    }
    if !ctx
        .budget
        .try_reserve(cap, "reading a PNG head for CRC joins")
        .unwrap_or(false)
    {
        return Ok(None);
    }
    let guard = BudgetGuard::assume(ctx.budget, cap);
    let mut head = Vec::new();
    if head.try_reserve_exact(head_len).is_err() {
        return Err(AllocationFailed("cannot allocate a PNG head for CRC joins".into()).into());
    }
    head.resize(head_len, 0u8);
    if read_exact_at(ctx.source, &mut head, ctx.cand.offset).is_err() {
        return Ok(None);
    }
    Ok(png_first_crc_gap(&head, head.len()).map(|gap| (gap, head, guard)))
}

struct PngBrokenSpec<'a> {
    head: &'a [u8],
    data_start: usize,
    chunk_len: usize,
    ctype: [u8; 4],
    stored_crc: Option<u32>,
}

fn png_broken_joins(
    ctx: &CandidateJoinsCtx<'_>,
    spec: &PngBrokenSpec<'_>,
    footers: &[u64],
    out: &mut Vec<FragmentJoin>,
    seen: &mut HashSet<(u64, u64, u64)>,
    limit: usize,
) -> Result<()> {
    if spec.chunk_len > PNG_ORACLE_CHUNK_CAP {
        return Ok(());
    }
    let Ok(cluster) = usize::try_from(ctx.fs.cluster_size) else {
        return Ok(());
    };
    let chunk_data_end = spec.data_start.saturating_add(spec.chunk_len);
    // The split may fall inside the chunk data *or* inside its four trailing
    // CRC bytes. In the latter case the head holds the whole payload and the
    // first bytes of the stored CRC, and the tail the rest of the CRC.
    let chunk_end = chunk_data_end.saturating_add(4);
    let first_rel = spec.data_start.div_ceil(cluster).saturating_mul(cluster);
    let last_rel = chunk_end.min(spec.head.len()) / cluster * cluster;
    // D-504 (review N-S3): one tail buffer, charged to `--max-memory`, serves
    // every cut and gap. The longest tail is the first cut's; when the pool
    // cannot hold it now, the CRC oracle is not tried for this head (D-314).
    let longest = chunk_end
        .saturating_sub(first_rel.max(spec.data_start))
        .min(PNG_ORACLE_CHUNK_CAP.saturating_add(4));
    let Ok(longest_u64) = u64::try_from(longest) else {
        return Ok(());
    };
    if !ctx
        .budget
        .try_reserve(longest_u64, "reading PNG tails for CRC joins")
        .unwrap_or(false)
    {
        return Ok(());
    }
    let _tail_guard = BudgetGuard::assume(ctx.budget, longest_u64);
    let mut tail_buf: Vec<u8> = Vec::new();
    if tail_buf.try_reserve_exact(longest).is_err() {
        return Err(AllocationFailed("cannot allocate PNG tails for CRC joins".into()).into());
    }
    tail_buf.resize(longest, 0u8);
    let mut cut_rel = first_rel;
    let mut cuts = 0usize;
    while cut_rel <= last_rel && cuts < PNG_ORACLE_CUT_CAP {
        cuts += 1;
        if cut_rel >= spec.data_start && cut_rel < chunk_end {
            // D-623 (review R17): the payload ends at the CRC, so a cut
            // inside the CRC bytes leaves those first CRC bytes in the head,
            // not in the payload.
            let data_cut = cut_rel.min(chunk_data_end);
            let prefix = spec.head.get(spec.data_start..data_cut).unwrap_or(&[]);
            let head_crc = spec.head.get(data_cut..cut_rel).unwrap_or(&[]);
            let suffix_len = chunk_data_end.saturating_sub(cut_rel);
            let crc_rel = chunk_end.saturating_sub(cut_rel);
            for gap in 1..=ctx.opts.max_gap {
                // D-504: the fragment stage's deadline also ends this loop.
                if out.len() >= limit || ctx.out_of_time() {
                    return Ok(());
                }
                let Some(gap_bytes) = ctx.fs.cluster_size.checked_mul(gap) else {
                    break;
                };
                let Some(cut_abs) = ctx.cand.offset.checked_add(cut_rel as u64) else {
                    break;
                };
                let Some(tail_start) = cut_abs.checked_add(gap_bytes) else {
                    break;
                };
                let Some(footer_end) = footers
                    .iter()
                    .copied()
                    .filter(|&end| end > tail_start)
                    .take(PNG_ORACLE_FOOTERS)
                    .find(|&end| end.saturating_sub(tail_start) <= ctx.opts.max_size)
                else {
                    continue;
                };
                let need = crc_rel;
                let need_u64 = u64::try_from(need).unwrap_or(u64::MAX);
                let tail_end = tail_start.saturating_add(need_u64);
                if need == 0
                    || need > PNG_ORACLE_CHUNK_CAP.saturating_add(4)
                    || tail_end.saturating_sub(tail_start) != need_u64
                    || !range_covered(ctx.extents, ctx.cand.offset, cut_abs)
                    || !range_covered(ctx.extents, tail_start, tail_end)
                {
                    continue;
                }
                let Some(tail) = tail_buf.get_mut(..need) else {
                    continue;
                };
                if read_exact_at(ctx.source, tail, tail_start).is_err() {
                    continue;
                }
                let tail: &[u8] = tail;
                let Some(stored) = spec.stored_crc.or_else(|| {
                    let mut crc = [0u8; 4];
                    let tail_crc = tail.get(suffix_len..crc_rel)?;
                    let (from_head, from_tail) = crc.split_at_mut(head_crc.len().min(4));
                    from_head.copy_from_slice(head_crc.get(..from_head.len())?);
                    if from_tail.len() != tail_crc.len() {
                        return None;
                    }
                    from_tail.copy_from_slice(tail_crc);
                    Some(u32::from_be_bytes(crc))
                }) else {
                    continue;
                };
                let suffix = tail.get(..suffix_len).unwrap_or(&[]);
                // D-258: the whole tail, up to the footer, must lie in the
                // region being searched, as for the other joins.
                if png_split_crc(&spec.ctype, prefix, suffix) == stored
                    && range_covered(ctx.extents, tail_start, footer_end)
                {
                    push_png_join(ctx, out, seen, cut_rel, tail_start, footer_end, gap);
                }
            }
        }
        let Some(next) = cut_rel.checked_add(cluster) else {
            break;
        };
        cut_rel = next;
    }
    Ok(())
}

fn png_boundary_joins(
    ctx: &CandidateJoinsCtx<'_>,
    footers: &[u64],
    last_chunk_end: usize,
    out: &mut Vec<FragmentJoin>,
    seen: &mut HashSet<(u64, u64, u64)>,
    limit: usize,
) {
    let Ok(cluster) = usize::try_from(ctx.fs.cluster_size) else {
        return;
    };
    let full_span = ctx.cand.extent_end.saturating_sub(ctx.cand.offset);
    let head_span = ctx.opts.max_size.min(full_span);
    // A cut exactly on a chunk boundary leaves no failing chunk. The next
    // header must parse, be plausibly sized and fit before IEND.
    let mut cut_rel = last_chunk_end / cluster * cluster;
    for _ in 0..2usize {
        for gap in 1..=ctx.opts.max_gap {
            // D-622 (review R16): the fragment deadline ends this loop too.
            if out.len() >= limit || ctx.out_of_time() {
                return;
            }
            let Some(gap_bytes) = ctx.fs.cluster_size.checked_mul(gap) else {
                break;
            };
            let Some(cut_abs) = ctx.cand.offset.checked_add(cut_rel as u64) else {
                break;
            };
            let Some(tail_start) = cut_abs.checked_add(gap_bytes) else {
                break;
            };
            if tail_start.saturating_sub(ctx.cand.offset) > head_span {
                continue;
            }
            let Some(footer_end) = footers
                .iter()
                .copied()
                .filter(|&end| end > tail_start)
                .take(PNG_ORACLE_FOOTERS)
                .find(|&end| end.saturating_sub(tail_start) <= ctx.opts.max_size)
            else {
                continue;
            };
            let mut header = [0u8; 12];
            if !range_covered(ctx.extents, ctx.cand.offset, cut_abs)
                || !range_covered(ctx.extents, tail_start, tail_start.saturating_add(12))
                || read_exact_at(ctx.source, &mut header, tail_start).is_err()
                || !png_chunk_header_plausible(&header)
            {
                continue;
            }
            let len = u64::from(u32::from_be_bytes(
                header
                    .get(0..4)
                    .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
                    .unwrap_or([0; 4]),
            ));
            if footer_end.saturating_sub(tail_start) < len.saturating_add(12)
                || !range_covered(ctx.extents, tail_start, footer_end)
            {
                continue;
            }
            push_png_join(ctx, out, seen, cut_rel, tail_start, footer_end, gap);
        }
        if cut_rel < cluster {
            break;
        }
        cut_rel -= cluster;
    }
}

pub(super) fn png_crc_joins(
    ctx: &CandidateJoinsCtx<'_>,
    footers: &[u64],
) -> Result<Vec<FragmentJoin>> {
    let mut out = Vec::new();
    if ctx.cand.kind != FileType::Png
        || footers.is_empty()
        || ctx.opts.validate != ValidationMode::Decode
        || ctx.out_of_time()
    {
        return Ok(out);
    }
    let Some((gap_kind, head, _head_guard)) = png_crc_head(ctx)? else {
        return Ok(out);
    };
    let limit = ctx.opts.max_frag_candidates.saturating_mul(2).max(64);
    let mut seen: HashSet<(u64, u64, u64)> = HashSet::new();
    match gap_kind {
        PngCrcGap::Broken {
            data_start,
            chunk_len,
            ctype,
            stored_crc,
        } => png_broken_joins(
            ctx,
            &PngBrokenSpec {
                head: &head,
                data_start,
                chunk_len,
                ctype,
                stored_crc,
            },
            footers,
            &mut out,
            &mut seen,
            limit,
        )?,
        PngCrcGap::Boundary { last_chunk_end } => {
            png_boundary_joins(ctx, footers, last_chunk_end, &mut out, &mut seen, limit);
        }
    }
    Ok(out)
}

/// H-39: keep only the best `limit` filler joins by [`join_rank`]. This is
/// exactly equivalent to enumerating every join, sorting and truncating: a
/// candidate ranked after the current worst retained one can never enter the
/// final prefix. Returns whether the join was kept.
pub(in crate::scan) fn offer_join(
    pool: &mut BinaryHeap<RankedJoin>,
    limit: usize,
    join: FragmentJoin,
) -> bool {
    let ranked = RankedJoin {
        rank: join_rank(&join),
        join,
    };
    if pool.len() >= limit {
        if pool.peek().is_none_or(|worst| ranked.rank >= worst.rank) {
            return false;
        }
        pool.pop();
    }
    pool.push(ranked);
    true
}

/// The gap joins of one head. Clusters are counted from the head, whose own is
/// number 0: a cut in front of cluster `cut` leaves the clusters before it in
/// the head fragment.
struct GapJoins<'a, 'b> {
    ctx: &'a CandidateJoinsCtx<'b>,
    flags: &'a GapFlags,
    /// Joins kept: the best ones, and no more than a head may try.
    limit: usize,
    pool: BinaryHeap<RankedJoin>,
}

impl GapJoins<'_, '_> {
    fn cluster(&self) -> u64 {
        self.ctx.fs.cluster_size
    }

    /// The image offset of a cluster.
    fn offset(&self, cluster: u64) -> u64 {
        let rel = cluster.saturating_mul(self.cluster());
        self.ctx.cand.offset.saturating_add(rel)
    }

    /// Whether a tail may start at `cluster`; `None` when time is up. A
    /// cluster that `--max-memory` left without flags is read.
    fn tail_plausible(&self, cluster: u64) -> Option<bool> {
        self.flags.tail_plausible(cluster).or_else(|| {
            let offset = self.offset(cluster);
            (!self.ctx.out_of_time()).then(|| tail_window_plausible(self.ctx.source, offset))
        })
    }

    /// A real split has file data on both sides of the gap, so a cut right
    /// behind filler only extends the head into it. The head's own first
    /// cluster is exempt: compact fixtures use repeated-byte markers.
    fn cut_behind_filler(&self, cut: u64) -> bool {
        cut >= 2 && self.flags.filler(cut - 1)
    }

    /// Every tail that ends at one of `footers` ([`usable_footers`]), with
    /// every cut before it. Returns `false` when time is up.
    ///
    /// D-810: between the same cut and tail, joins rank in the order of their
    /// footers, so all but the first few behind a tail are of no use. Each
    /// tail is therefore visited once, not once per footer that follows it.
    fn footer_joins(&mut self, footers: &[u64], span: u64) -> bool {
        let mut ends = footers;
        for tail in 2..=span {
            if tail % 1024 == 2 && self.ctx.out_of_time() {
                return false;
            }
            let start = self.offset(tail);
            let passed = ends.partition_point(|&end| end <= start);
            ends = ends.get(passed..).unwrap_or(&[]);
            if ends.is_empty() {
                break;
            }
            // A tail that begins with filler is not a file remainder. A short
            // one is exempt for the zeros behind its end.
            let mut allowed = ends;
            if self.flags.filler(tail) {
                let short = ends.partition_point(|&end| end - start < self.cluster());
                allowed = ends.get(..short).unwrap_or(&[]);
            }
            if allowed.is_empty() {
                continue;
            }
            match self.tail_plausible(tail) {
                None => return false,
                Some(false) => continue,
                Some(true) => {}
            }
            if !self.cuts_before(tail, allowed) {
                return false;
            }
        }
        true
    }

    /// The joins of one tail with every cut before it. Returns `false` when
    /// time is up.
    fn cuts_before(&mut self, tail: u64, ends: &[u64]) -> bool {
        let mut gap_matches = 0;
        for gap in 1..=self.ctx.opts.max_gap.min(tail - 1) {
            if gap.is_multiple_of(1024) && self.ctx.out_of_time() {
                return false;
            }
            let cut = tail - gap;
            gap_matches += u64::from(self.flags.explains_gap(cut));
            // H-39: one more cluster in the gap adds at most one match, so
            // the unexplained part never shrinks. Once it exceeds that of the
            // worst join kept, no longer gap can be kept.
            let unexplained = gap - gap_matches;
            let worst = self.pool.peek().filter(|_| self.pool.len() >= self.limit);
            if worst.is_some_and(|worst| unexplained > worst.join.unexplained_gap()) {
                break;
            }
            if self.cut_behind_filler(cut) {
                continue;
            }
            for &footer_end in ends {
                let join = FragmentJoin {
                    cut: self.offset(cut),
                    tail_start: self.offset(tail),
                    footer_end,
                    gap_clusters: gap,
                    gap_matches,
                    png_oracle: false,
                };
                if !offer_join(&mut self.pool, self.limit, join) {
                    break;
                }
            }
        }
        true
    }

    /// D-152: the joins of a head that declares the length of its file. The
    /// tail has to be the rest of that file, so it ends where the file would
    /// end plus the gap; nothing is searched for. The gap clusters must all be
    /// filler or another file's header, which keeps the candidates few.
    fn declared_joins(&mut self, file: &DeclaredFile) {
        for cut in 1..file.clusters {
            // D-622 (review R16): the deadline ends this loop, and the one
            // over the gaps, which a run of filler makes as long as
            // `--max-gap`.
            if cut % 1024 == 1 && self.ctx.out_of_time() {
                return;
            }
            if self.cut_behind_filler(cut) {
                continue;
            }
            for gap in 1..=file.max_gap {
                if gap.is_multiple_of(1024) && self.ctx.out_of_time() {
                    return;
                }
                let tail = cut + gap;
                // A cluster that is neither filler nor a header ends every
                // longer gap as well.
                if !self.flags.explains_gap(tail - 1) {
                    break;
                }
                let footer_end = file.end.saturating_add(gap.saturating_mul(self.cluster()));
                let tail_start = self.offset(tail);
                let spans_cluster = footer_end.saturating_sub(tail_start) >= self.cluster();
                if spans_cluster && self.flags.filler(tail) {
                    continue;
                }
                match self.tail_plausible(tail) {
                    None => return,
                    Some(false) => continue,
                    Some(true) => {}
                }
                let join = FragmentJoin {
                    cut: self.offset(cut),
                    tail_start,
                    footer_end,
                    gap_clusters: gap,
                    gap_matches: gap,
                    png_oracle: false,
                };
                offer_join(&mut self.pool, self.limit, join);
            }
        }
    }
}

/// D-152: the file of a head that declares its length.
struct DeclaredFile {
    /// Where it would end if it were in one piece.
    end: u64,
    /// Clusters from the head to that end, the last one being partial.
    clusters: u64,
    /// The largest gap that leaves the tail inside the head's extent.
    max_gap: u64,
}

impl DeclaredFile {
    fn new(ctx: &CandidateJoinsCtx<'_>, length: u64) -> Option<Self> {
        let cluster = ctx.fs.cluster_size;
        let end = ctx.cand.offset.checked_add(length)?;
        let room = ctx.cand.extent_end.checked_sub(end)? / cluster;
        let max_gap = ctx.opts.max_gap.min(room);
        (max_gap > 0).then_some(Self {
            end,
            clusters: length.div_ceil(cluster),
            max_gap,
        })
    }
}

/// D-810: the part of `footers` (sorted) that a tail of this head can end at:
/// behind the cluster of the head, inside its extent, and not so far away that
/// the joined file is longer than `--max-size`. `span` is the last cluster in
/// which a tail may start; a footer behind it ends no tail at all, also none
/// that starts earlier, because the search has always begun at the footer.
fn usable_footers<'f>(ctx: &CandidateJoinsCtx<'_>, footers: &'f [u64], span: u64) -> &'f [u64] {
    let (head, cluster) = (ctx.cand.offset, ctx.fs.cluster_size);
    let first = head.saturating_add(cluster);
    let reach = head.saturating_add(cluster.saturating_mul(span.saturating_add(1)));
    let last = reach.min(ctx.cand.extent_end);
    let from = footers.partition_point(|&end| end <= first);
    let to = footers.partition_point(|&end| end <= last);
    footers.get(from..to).unwrap_or(&[])
}

fn filler_candidate_joins(
    ctx: &CandidateJoinsCtx<'_>,
    footers: &[u64],
) -> Result<Vec<FragmentJoin>> {
    let (head, cluster_size) = (ctx.cand.offset, ctx.fs.cluster_size);
    if cluster_size == 0 || !is_cluster_boundary(head, ctx.fs) {
        return Ok(Vec::new());
    }
    let available = ctx.cand.extent_end.saturating_sub(head);
    let span = ctx.opts.max_size.min(available) / cluster_size;
    let footers = usable_footers(ctx, footers, span);
    let declared = ctx
        .declared
        .and_then(|length| DeclaredFile::new(ctx, length));
    // The clusters that the joins can look at: up to the last footer, or to
    // the last tail of a file that declares its length.
    let to_footer = footers
        .last()
        .map_or(0, |&end| (end - head).div_ceil(cluster_size).min(span + 1));
    let to_length = declared
        .as_ref()
        .map_or(0, |file| file.clusters.saturating_add(file.max_gap));
    let count = to_footer.max(to_length);
    if count == 0 || ctx.out_of_time() {
        return Ok(Vec::new());
    }
    let request = GapFlagRequest {
        cluster_size,
        head,
        count,
        deadline: ctx.frag_deadline,
    };
    let mut window = ctx.gap_flags.borrow_mut();
    let mut joins = GapJoins {
        ctx,
        flags: window.cover(ctx.source, ctx.budget, ctx.stop, &request)?,
        limit: ctx
            .opts
            .max_frag_candidates
            .clamp(1, MAX_JOIN_ATTEMPTS_PER_HEAD),
        pool: BinaryHeap::new(),
    };
    // D-622 (review R16): a stop or the deadline ends every loop, with the
    // joins found until then.
    if joins.footer_joins(footers, span) {
        if let Some(file) = &declared {
            joins.declared_joins(file);
        }
    }
    let mut joins: Vec<FragmentJoin> = joins.pool.into_iter().map(|ranked| ranked.join).collect();
    // The pool holds the best prefix in heap order; sort it back into the
    // deterministic rank order the join attempt pass consumes.
    joins.sort_by_key(join_rank);
    Ok(joins)
}

/// D-507 (review R4): an allocation refused after its charge is an error
/// that ends the scan, not an empty list of joins.
pub(super) fn candidate_joins(
    ctx: &CandidateJoinsCtx<'_>,
    footers: &[u64],
) -> Result<Vec<FragmentJoin>> {
    if ctx.fs.cluster_size == 0 || !is_cluster_boundary(ctx.cand.offset, ctx.fs) {
        return Ok(Vec::new());
    }
    let mut joins = filler_candidate_joins(ctx, footers)?;
    if ctx.opts.fragment_recovery {
        // H-30: high-entropy gaps are outside the original filler/header
        // classes but are explained by a PNG chunk CRC. These candidates are
        // ranked ahead of the weaker local signals above.
        joins.extend(png_crc_joins(ctx, footers)?);
    }
    // A real split leaves filler (or another file's header) in the gap, while
    // a footer-only splice cuts ordinary bytes out of one contiguous file.
    // Rank the explained gaps first, then prefer small gaps and early tails so
    // the deterministic work-unit budget reaches the real split.
    joins.sort_by_key(join_rank);
    joins.truncate(ctx.opts.max_frag_candidates);
    Ok(joins)
}

/// Cheap rejection before the expensive head probe: if no footer can possibly
/// follow a tail within the configured gap and size bounds, the candidate is
/// not a B-06 head.
pub(super) fn has_plausible_footer(
    cand: &Candidate,
    fs: &FsInfo,
    footers: &[u64],
    opts: &ScanOptions,
) -> bool {
    if footers.is_empty() || fs.cluster_size == 0 || !is_cluster_boundary(cand.offset, fs) {
        return false;
    }
    let Some(first_cut) = next_cluster_boundary(cand.offset.saturating_add(1), fs) else {
        return false;
    };
    let max_footer = cand
        .offset
        .saturating_add(opts.max_size)
        .saturating_add(opts.max_gap.saturating_mul(fs.cluster_size))
        .saturating_add(opts.max_size);
    footers
        .iter()
        .any(|&end| end > first_cut.saturating_add(fs.cluster_size) && end <= max_footer)
}
