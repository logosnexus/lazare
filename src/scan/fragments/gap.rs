//! B-06 evidence: format footers, cluster boundaries, gap detection and the
//! budget-charged gap-flag cache.

use super::*;

/// How far past the scanned range of a chunk a footer marker may reach: the
/// overlap `TaskPlan` reads behind every chunk.
const FOOTER_LOOKAHEAD: usize = 16;

/// The limits of one chunk's footer search.
struct FooterLimits {
    /// Bytes of the chunk in which a footer may start.
    allowed: u64,
    /// Footers ending past this are of no use to any head.
    scan_end: u64,
}

/// Where a usable footer can lie, and when the search must stop (D-291).
pub(in crate::scan) struct FooterBounds<'a> {
    /// Sorted, non-overlapping `[start, end)` ranges: the union of the heads'
    /// usable windows. A footer outside all of them can join no head.
    pub(in crate::scan) windows: &'a [(u64, u64)],
    /// The fragment stage's wall-clock limit, when it has one.
    pub(in crate::scan) deadline: Option<Instant>,
}

impl<'a> FooterBounds<'a> {
    /// One window from the start of the image to `end`, with no deadline.
    #[cfg(test)]
    pub(in crate::scan) fn up_to(window: &'a [(u64, u64); 1]) -> Self {
        Self {
            windows: window,
            deadline: None,
        }
    }

    fn scan_end(&self) -> u64 {
        self.windows.last().map_or(0, |&(_, end)| end)
    }

    /// True when `[start, end)` meets one of the windows.
    fn touches(&self, start: u64, end: u64) -> bool {
        let first_after = self.windows.partition_point(|&(_, w_end)| w_end <= start);
        self.windows
            .get(first_after)
            .is_some_and(|&(w_start, _)| w_start < end)
    }
}

/// Merge `[start, end)` windows into sorted, non-overlapping ranges.
pub(in crate::scan) fn merge_windows(mut windows: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    windows.retain(|&(start, end)| start < end);
    windows.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(windows.len());
    for (start, end) in windows {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Collect the ends of the footers of `kind` that start in one chunk.
///
/// D-291: every footer is searched for in the chunk plus the overlap the plan
/// reads behind it, and is taken when it *starts* in the chunk, so a marker
/// that straddles two chunks is found once. JPEG, PNG and PDF footers end a
/// few bytes after they start; the others (D-152) may be longer, an `moov`
/// box being as long as the movie index.
fn collect_footers(
    chunk: &FooterScan<'_>,
    kind: FileType,
    limits: &FooterLimits,
    hits: &mut Vec<u64>,
    cap: usize,
) {
    let reach = limits.allowed.saturating_add(FOOTER_LOOKAHEAD as u64);
    let searchable = usize::try_from(reach)
        .ok()
        .and_then(|reach| chunk.buf.get(..reach))
        .unwrap_or(chunk.buf);
    // Take the markers of every needle in the order they appear, so that when
    // the bound is reached the footers kept are the first ones in the image,
    // whichever needle found them (RAR has three).
    let mut needles: Vec<_> = footer_needles(kind)
        .iter()
        .map(|&needle| {
            (
                needle,
                memchr::memmem::find_iter(searchable, needle).peekable(),
            )
        })
        .collect();
    while hits.len() < cap {
        let next = needles
            .iter_mut()
            .enumerate()
            .filter_map(|(index, (_, found))| found.peek().map(|&rel| (rel, index)))
            .min();
        let Some((rel, index)) = next else {
            break;
        };
        let Some((needle, found)) = needles.get_mut(index) else {
            break;
        };
        let needle: &[u8] = needle;
        found.next();
        if rel as u64 >= limits.allowed {
            break;
        }
        let Some(end) = footer_end(chunk, kind, needle, chunk.start + rel as u64) else {
            continue;
        };
        if end <= limits.scan_end && hits.last() != Some(&end) {
            hits.push(end);
        }
    }
}

pub(in crate::scan) fn find_footers(
    source: &dyn ImageSource,
    extents: &[Extent],
    kinds: &[FileType],
    opts: &ScanOptions,
    budget: &MemoryBudget,
    bounds: &FooterBounds<'_>,
    stop: Option<&Stop>,
) -> Result<HashMap<FileType, Vec<u64>>> {
    let scan_end = bounds.scan_end();
    // D-152: the ZIP family share one end record, found the same way, so it
    // is searched for once and its footers are given to every member.
    let mut families: Vec<FileType> = kinds
        .iter()
        .filter(|kind| kind.supports_fragment_join())
        .map(|&kind| footer_family(kind))
        .collect();
    families.sort_unstable_by_key(|&kind| kind as u8);
    families.dedup();
    let mut found: HashMap<FileType, Vec<u64>> =
        families.iter().map(|&k| (k, Vec::new())).collect();
    let cap = opts.max_frag_candidates.saturating_mul(4).min(8192);
    // H-39: the bounded hit lists are working memory, so charge them to the
    // shared permit pool. The estimate includes the per-entry map overhead and
    // the copies handed to the members of a footer family.
    // D-340: a stop while waiting ends the footer search with nothing found.
    let never = Stop::never();
    let Some(_footer_guard) = BudgetGuard::reserve_or_stop(
        budget,
        cap.saturating_mul(kinds.len()).saturating_mul(32) as u64,
        "bounded fragment footer lists",
        stop.unwrap_or(&never),
    )?
    else {
        return Ok(found);
    };
    // H-12b: fragment footer scanning also avoids a per-chunk task vector.
    // D-204: one chunk buffer for the whole scan, not a fresh 1 MiB per task.
    let mut buf: Vec<u8> = Vec::new();
    'chunks: for task in TaskPlan::new(extents, 1024 * 1024).iter() {
        // D-204: Ctrl-C and --time-budget end the footer scan at a chunk
        // boundary; the joins that follow see the same stop.
        if stop.is_some_and(Stop::check)
            || bounds
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            break 'chunks;
        }
        // H-39: a footer can only follow a head inside that head's
        // max-size/max-gap window; scanning past every such window cannot
        // produce a usable footer. This keeps sparse multi-GiB volumes flat.
        if task.start >= scan_end {
            break 'chunks;
        }
        // D-291: a footer starts after its head, so a chunk whose own range
        // meets no head's window holds no usable footer and is not read.
        if !bounds.touches(task.start, task.start.saturating_add(task.scan_len)) {
            continue 'chunks;
        }
        buf.clear();
        buf.resize(task.read_len as usize, 0);
        read_exact_at(source, &mut buf, task.start)
            .with_context(|| format!("cannot read fragment scan chunk at {}", task.start))?;
        let chunk = FooterScan {
            source,
            buf: &buf,
            start: task.start,
        };
        let limits = FooterLimits {
            allowed: (scan_end - task.start).min(task.scan_len),
            scan_end,
        };
        for &kind in &families {
            let Some(hits) = found.get_mut(&kind) else {
                continue;
            };
            if hits.len() < cap {
                collect_footers(&chunk, kind, &limits, hits, cap);
            }
        }
        if found.values().all(|hits| hits.len() >= cap) {
            break 'chunks;
        }
    }
    for hits in found.values_mut() {
        hits.sort_unstable();
        hits.dedup();
        hits.truncate(cap);
    }
    Ok(kinds
        .iter()
        .map(|&kind| {
            let hits = found.get(&footer_family(kind)).cloned().unwrap_or_default();
            (kind, hits)
        })
        .collect())
}

/// A complete contiguous carve that contains more than one footer for its own
/// type is likely an interleaved splice, not one intact file. This is the
/// second cheap B-06 signal: the first is filler inside a contiguous carve.
pub(super) fn contiguous_range_has_multiple_footers(
    source: &dyn ImageSource,
    kind: FileType,
    start: u64,
    len: u64,
    stop: &Stop,
) -> bool {
    let Some(&needle) = footer_needles(kind).first() else {
        return false;
    };
    let overlap = needle.len().saturating_sub(1);
    let mut buf = vec![0u8; 1024 * 1024];
    let mut carry = Vec::new();
    let mut offset = start;
    let end = start.saturating_add(len.min(16 * 1024 * 1024));
    let mut count = 0usize;
    while offset < end {
        if stop.check() {
            return false;
        }
        let want = buf.len().saturating_sub(carry.len()) as u64;
        let take = (end - offset).min(want) as usize;
        let filled = carry.len() + take;
        let Some(window) = buf.get_mut(..filled) else {
            return false;
        };
        let (head, tail) = window.split_at_mut(carry.len());
        head.copy_from_slice(&carry);
        if read_exact_at(source, tail, offset).is_err() {
            return false;
        }
        count += memchr::memmem::find_iter(&*window, needle).count();
        if count > 1 {
            return true;
        }
        carry.clear();
        if filled > overlap {
            if let Some(tail) = window.get(filled - overlap..) {
                carry.extend_from_slice(tail);
            }
        }
        offset += take as u64;
    }
    false
}

/// D-127: how far past the end of a PDF carve B-06 looks for another footer.
/// `smart` ends a carve at the first footer that no revision follows, so it no
/// longer reaches a later footer across unrelated bytes by itself; that is how
/// an interleaved splice used to show two footers. The reach is the initial
/// PDF carve window, the distance `smart` could see.
pub(in crate::scan) const TRAILING_FOOTER_REACH: u64 = 64 * 1024;

/// D-127: true when another `%%EOF` follows the carve before the next `%PDF-`
/// header, within [`TRAILING_FOOTER_REACH`] and the candidate's extent. The
/// carve then ends at a footer that another fragment may continue, the same
/// signal as a second footer inside the carve.
pub(in crate::scan) fn footer_follows_carve(
    source: &dyn ImageSource,
    cand: &Candidate,
    carve_end: u64,
    stop: &Stop,
) -> bool {
    let end = carve_end
        .saturating_add(TRAILING_FOOTER_REACH)
        .min(cand.extent_end)
        .min(source.len());
    let Some(len) = end.checked_sub(carve_end).filter(|len| *len > 0) else {
        return false;
    };
    let Ok(len) = usize::try_from(len) else {
        return false;
    };
    if stop.check() {
        return false;
    }
    let mut buf = vec![0u8; len];
    if read_exact_at(source, &mut buf, carve_end).is_err() {
        return false;
    }
    // The next document header ends the reach: what follows belongs to it.
    let reach = match memchr::memmem::find(&buf, b"%PDF-") {
        Some(header) => buf.get(..header).unwrap_or(&buf),
        None => &buf,
    };
    memchr::memmem::find(reach, b"%%EOF").is_some()
}

pub(in crate::scan) fn cluster_base(fs: &FsInfo) -> u64 {
    fs.data_start.max(fs.offset)
}

pub(in crate::scan) fn is_cluster_boundary(offset: u64, fs: &FsInfo) -> bool {
    fs.cluster_size != 0
        && offset
            .checked_sub(cluster_base(fs))
            .is_some_and(|rel| rel % fs.cluster_size == 0)
}

pub(super) fn next_cluster_boundary(offset: u64, fs: &FsInfo) -> Option<u64> {
    if fs.cluster_size == 0 {
        return None;
    }
    let base = cluster_base(fs);
    let floor = offset.checked_sub(offset.checked_sub(base)? % fs.cluster_size)?;
    if floor == offset {
        offset.checked_add(fs.cluster_size)
    } else {
        floor.checked_add(fs.cluster_size)
    }
}

pub(in crate::scan) fn range_covered(extents: &[Extent], start: u64, end: u64) -> bool {
    extents
        .iter()
        .any(|e| start >= e.offset && end <= e.end() && start < end)
}

/// Whether `window` begins another file of a type B-06 knows. The ZIP header
/// is left out on purpose: a tail may well begin at the local header of an
/// entry (D-152). See [`starts_gap_file`].
fn starts_with_file_header(window: &[u8]) -> bool {
    const HEADERS: [&[u8]; 5] = [
        &[0xFF, 0xD8, 0xFF],
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
        b"%PDF-",
        b"SQLite format 3\0",
        b"Rar!\x1a\x07",
    ];
    HEADERS.iter().any(|header| window.starts_with(header))
        || window.get(4..8).is_some_and(|brand| brand == b"ftyp")
}

/// D-152: whether a cluster inside a gap begins another file. That is
/// [`starts_with_file_header`] and a ZIP local header: a ZIP file that lies in
/// the gap explains it, although a tail may begin with one.
fn starts_gap_file(window: &[u8]) -> bool {
    starts_with_file_header(window) || window.starts_with(b"PK\x03\x04")
}

/// Cheap prefilter for a prospective tail fragment. A B-06 tail is the
/// remainder of a file, not another header and not an empty gap. Rejecting
/// those here keeps the expensive deep-validation work-unit budget focused on
/// joins that can plausibly be real fragments (H-29).
pub(in crate::scan) fn tail_window_plausible(source: &dyn ImageSource, tail_start: u64) -> bool {
    let mut window = [0u8; 32];
    if read_exact_at(source, &mut window, tail_start).is_err() {
        return false;
    }
    !window.iter().all(|&byte| byte == 0) && !starts_with_file_header(&window)
}

/// Cheaply recognise the cluster immediately before a tail start as filler
/// left by a split (all zero, a small repeated alphabet, or a short repeated
/// pattern). Real compressed file bytes are not low-entropy in this way, so
/// this rejects the many tail windows that merely sit inside one fragment.
fn window_is_gap_like(window: &[u8]) -> bool {
    if window.len() < 8 {
        return false;
    }
    if window.iter().all(|&byte| byte == 0) {
        return true;
    }
    let mut seen = [false; 256];
    let unique = window
        .iter()
        .filter(|&&byte| {
            let Some(slot) = seen.get_mut(usize::from(byte)) else {
                return false;
            };
            let was_seen = *slot;
            *slot = true;
            !was_seen
        })
        .count();
    if unique <= 8 {
        return true;
    }
    (1..=32).any(|period| {
        window.iter().enumerate().all(|(index, &byte)| {
            window
                .get(index % period)
                .is_some_and(|&sample| sample == byte)
        })
    })
}

/// What `contiguous_range_has_gap` takes as the sign of a splice (D-152).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::scan) enum GapSignal {
    /// A cluster that begins with filler.
    Filler,
    /// A cluster that begins with filler, or with another file. The analyzers
    /// of SQLite and MP4 call a carve complete from its header alone, so a
    /// foreign file spliced into one shows only as that file's first cluster.
    FillerOrHeader,
}

impl GapSignal {
    fn matches(self, sample: &[u8]) -> bool {
        window_is_gap_like(sample) || (self == GapSignal::FillerOrHeader && starts_gap_file(sample))
    }
}

/// Detect a filler run inside an otherwise complete contiguous carve. This is
/// the cheap signal that a structurally complete file may actually be two
/// fragments separated by a gap; such a candidate must be deep-validated even
/// when `--validate` is the default structural mode (H-29).
pub(super) fn contiguous_range_has_gap(
    source: &dyn ImageSource,
    cluster_size: u64,
    start: u64,
    len: u64,
    signal: GapSignal,
    stop: &Stop,
) -> bool {
    if cluster_size == 0 || len <= cluster_size.saturating_mul(2) {
        return false;
    }
    // H-39: bound the P5 re-read cost with a stop check and a small scan cap.
    let scan_limit = cluster_size.saturating_mul(4096).min(len);
    let sample_len = cluster_size.min(64) as usize;
    let clusters_per_block = (256 * 1024u64 / cluster_size).max(1);
    let span = cluster_size.saturating_mul(clusters_per_block);
    let mut buf = vec![0u8; span.saturating_add(sample_len as u64) as usize];
    let step = usize::try_from(cluster_size).unwrap_or(usize::MAX);
    let mut offset = start.saturating_add(cluster_size);
    let end = start
        .saturating_add(scan_limit)
        .saturating_sub(cluster_size);
    while offset < end {
        if stop.check() {
            return false;
        }
        let block_end = end.min(offset.saturating_add(span));
        let take = (block_end - offset) as usize;
        let read_len = take + sample_len;
        let Some(read_buf) = buf.get_mut(..read_len) else {
            return false;
        };
        if read_exact_at(source, read_buf, offset).is_err() {
            return false;
        }
        let mut rel = 0usize;
        while rel < take {
            let Some(sample) = read_buf.get(rel..rel.saturating_add(sample_len)) else {
                return false;
            };
            if signal.matches(sample) {
                return true;
            }
            rel = rel.saturating_add(step);
        }
        offset = block_end;
    }
    false
}

/// Precompute which clusters begin with filler (zeros, a repeated byte/pattern)
/// or another file's header. Footer-only joins can reassemble a contiguous
/// carve with a few bytes cut out of its tail; those gaps contain ordinary file
/// bytes and score worse than a real split. One pass per head keeps the cheap
/// signal cheap even when many tail/cut combinations are enumerated.
///
/// D-143 (LZ-04): `count` clusters from `start` are reserved fallibly; the
/// caller has already charged them to the scan budget. After an early stop
/// the vectors are shrunk so the charge can follow their real size.
///
/// D-507 (review R4): the bytes are charged, so an allocator that still
/// refuses them is the system running out of memory below `--max-memory`.
/// That ends the scan, as it does for a fragment head (D-346), instead of
/// passing the gap over as unexplained without a word.
pub(in crate::scan) fn gap_cluster_flags(
    source: &dyn ImageSource,
    start: u64,
    cluster_size: u64,
    count: u64,
    stop: &Stop,
    deadline: Instant,
) -> Result<GapFlags> {
    let sample_len = cluster_size.min(64) as usize;
    let mut window = vec![0u8; sample_len];
    let refused = || AllocationFailed("cannot allocate fragment-recovery gap flags".into());
    let capacity = usize::try_from(count).map_err(|_| refused())?;
    let mut filler: Vec<bool> = Vec::new();
    let mut header: Vec<bool> = Vec::new();
    let mut tail_plausible: Vec<bool> = Vec::new();
    for flags in [&mut filler, &mut header, &mut tail_plausible] {
        flags.try_reserve_exact(capacity).map_err(|_| refused())?;
    }
    for index in 0..count {
        if index % 4096 == 0 && (stop.check() || Instant::now() >= deadline) {
            break;
        }
        let Some(offset) = start.checked_add(index.saturating_mul(cluster_size)) else {
            filler.push(false);
            header.push(false);
            tail_plausible.push(false);
            continue;
        };
        let readable = read_exact_at(source, &mut window, offset).is_ok();
        let is_header = readable && starts_gap_file(&window);
        // H-39: `tail_window_plausible` samples exactly 32 bytes, so derive
        // the cached decision from the same prefix. If the 64-byte filler
        // sample crossed the extent end but 32 bytes are still readable, make
        // the one fallback read needed to keep the two paths identical.
        let mut probe = [0u8; 32];
        let (probe_ok, probe_bytes): (bool, &[u8]) = if readable {
            (
                true,
                window
                    .get(..window.len().min(probe.len()))
                    .map_or(&[], |slice| slice),
            )
        } else if read_exact_at(source, &mut probe, offset).is_ok() {
            (true, probe.as_slice())
        } else {
            (false, &[])
        };
        let probe_is_header = probe_ok && starts_with_file_header(probe_bytes);
        let probe_all_zero = probe_ok && probe_bytes.iter().all(|&byte| byte == 0);
        filler.push(readable && window_is_gap_like(&window));
        header.push(is_header);
        // H-39: same semantics as tail_window_plausible() but from the
        // already-read window, so the tail probe is O(1) per lookup.
        tail_plausible.push(probe_ok && !probe_all_zero && !probe_is_header);
    }
    if filler.len() < capacity {
        filler.shrink_to_fit();
        header.shrink_to_fit();
        tail_plausible.shrink_to_fit();
    }
    Ok(GapFlags {
        start,
        cluster_size,
        filler,
        header,
        tail_plausible,
    })
}

pub(super) fn gap_cluster_matches(flags: &GapFlags, cut: u64, tail_start: u64) -> u64 {
    if tail_start <= cut || flags.cluster_size == 0 {
        return 0;
    }
    // Clusters before the flags' first cluster are unknown and do not match.
    let first = cut.max(flags.start).saturating_sub(flags.start) / flags.cluster_size;
    let last = tail_start.saturating_sub(flags.start) / flags.cluster_size;
    (first..last)
        .filter(|&index| {
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            flags.filler.get(index).copied().unwrap_or(false)
                || flags.header.get(index).copied().unwrap_or(false)
        })
        .count() as u64
}

type GapFlagKey = (u64, u64, u64);

/// H-39/D-143: filler, header and tail-plausibility flags of consecutive
/// clusters, index 0 being the cluster at `start`. An offset outside the
/// flags is unknown: no filler, no header, and the tail probe falls back to a
/// direct read.
pub(in crate::scan) struct GapFlags {
    pub(in crate::scan) start: u64,
    cluster_size: u64,
    pub(in crate::scan) filler: Vec<bool>,
    header: Vec<bool>,
    pub(in crate::scan) tail_plausible: Vec<bool>,
}

impl GapFlags {
    fn empty(start: u64, cluster_size: u64) -> Self {
        Self {
            start,
            cluster_size,
            filler: Vec::new(),
            header: Vec::new(),
            tail_plausible: Vec::new(),
        }
    }

    fn index(&self, offset: u64) -> Option<usize> {
        if self.cluster_size == 0 {
            return None;
        }
        let delta = offset.checked_sub(self.start)?;
        usize::try_from(delta / self.cluster_size).ok()
    }

    pub(in crate::scan) fn filler(&self, offset: u64) -> bool {
        self.index(offset)
            .and_then(|index| self.filler.get(index))
            .copied()
            .unwrap_or(false)
    }

    pub(in crate::scan) fn tail_plausible(&self, offset: u64) -> Option<bool> {
        self.index(offset)
            .and_then(|index| self.tail_plausible.get(index))
            .copied()
    }

    /// Bytes held, counted from capacity (one byte per `bool`).
    pub(in crate::scan) fn bytes(&self) -> u64 {
        (self.filler.capacity() + self.header.capacity() + self.tail_plausible.capacity()) as u64
    }
}

/// One head's request for gap flags: the extent key, the head offset and the
/// span its joins can reach.
#[derive(Clone, Copy)]
pub(in crate::scan) struct GapFlagRequest {
    pub(in crate::scan) key: GapFlagKey,
    pub(in crate::scan) head: u64,
    pub(in crate::scan) span: u64,
    pub(in crate::scan) deadline: Instant,
}

/// Bytes charged for `count` clusters: three one-byte flags each.
pub(in crate::scan) fn gap_flag_bytes(count: u64) -> u64 {
    count.saturating_mul(3)
}

/// D-144 (LZ-16): head windows kept at once. Heads close together share a
/// window, so a few cover a run of candidates without holding much memory.
pub(in crate::scan) const GAP_FLAG_WINDOWS: usize = 4;

/// A cached head window: the extent key, its first cluster offset and its
/// cluster count.
type GapFlagWindowKey = (GapFlagKey, u64, u64);

#[derive(Default)]
pub(in crate::scan) struct GapFlagCache {
    pub(in crate::scan) entries: HashMap<GapFlagKey, Arc<GapFlags>>,
    /// D-144 (LZ-16): recently used head windows, oldest first. Their bytes
    /// are part of `bytes` and released when a window is evicted.
    pub(in crate::scan) windows: VecDeque<(GapFlagWindowKey, Arc<GapFlags>, u64)>,
    pub(in crate::scan) bytes: u64,
}

impl GapFlagCache {
    /// Return the flags for one volume extent, computing and caching them on
    /// first use; a hit shares the cached flags without copying them. The
    /// cache is released to the shared budget when the fragment pass ends.
    ///
    /// D-143 (LZ-04): the flags are charged to the budget before they are
    /// allocated. When the whole extent does not fit, a window around the
    /// head is used instead. D-144 (LZ-16): that window starts at a
    /// span-sized block boundary and covers two blocks, so every head in the
    /// same block reuses it; the last few windows stay cached. When the
    /// window does not fit either, only the clusters this head can join
    /// (`head` to `head + span`) are computed, held by the returned guard and
    /// not cached. When even those do not fit, the flags are empty: gaps
    /// count as unexplained and tails are probed directly.
    pub(in crate::scan) fn flags<'b>(
        &mut self,
        ctx: &CandidateJoinsCtx<'b>,
        base: u64,
        span: u64,
    ) -> Result<(Arc<GapFlags>, Option<BudgetGuard<'b>>)> {
        let request = GapFlagRequest {
            key: (base, ctx.fs.cluster_size, ctx.cand.extent_end),
            head: ctx.cand.offset,
            span,
            deadline: ctx.frag_deadline,
        };
        self.fetch(ctx.source, ctx.budget, ctx.stop, &request)
    }

    pub(in crate::scan) fn fetch<'b>(
        &mut self,
        source: &dyn ImageSource,
        budget: &'b MemoryBudget,
        stop: &Stop,
        request: &GapFlagRequest,
    ) -> Result<(Arc<GapFlags>, Option<BudgetGuard<'b>>)> {
        let GapFlagRequest {
            key,
            head,
            span,
            deadline,
        } = *request;
        if let Some(flags) = self.entries.get(&key) {
            return Ok((Arc::clone(flags), None));
        }
        let (base, cluster_size, extent_end) = key;
        if cluster_size == 0 {
            return Ok((Arc::new(GapFlags::empty(base, cluster_size)), None));
        }
        let count = (extent_end.saturating_sub(base) / cluster_size).saturating_add(1);
        let want = gap_flag_bytes(count);
        // H-53: a non-blocking probe cannot make the fragment stage wait
        // while it holds other buffers.
        if budget
            .try_reserve(want, "caching fragment-recovery gap flags")
            .unwrap_or(false)
        {
            // An error below returns the charge; success keeps it in the cache.
            let mut guard = BudgetGuard::assume(budget, want);
            let flags = gap_cluster_flags(source, base, cluster_size, count, stop, deadline)?;
            guard.disarm();
            let held = flags.bytes().min(want);
            budget.release(want - held);
            self.bytes = self.bytes.saturating_add(held);
            let flags = Arc::new(flags);
            self.entries.insert(key, Arc::clone(&flags));
            return Ok((flags, None));
        }
        if let Some(found) = self.window(source, budget, stop, request)? {
            return Ok(found);
        }
        let first = head.saturating_sub(base) / cluster_size;
        let start = base.saturating_add(first.saturating_mul(cluster_size));
        let last = head.saturating_add(span).min(extent_end);
        let count = (last.saturating_sub(start) / cluster_size).saturating_add(1);
        let want = gap_flag_bytes(count);
        if budget
            .try_reserve(want, "fragment-recovery gap flags for one head")
            .unwrap_or(false)
        {
            let guard = BudgetGuard::assume(budget, want);
            let flags = gap_cluster_flags(source, start, cluster_size, count, stop, deadline)?;
            return Ok((Arc::new(flags), Some(guard)));
        }
        Ok((Arc::new(GapFlags::empty(base, cluster_size)), None))
    }

    /// D-144 (LZ-16): the block-aligned window holding `head` and every
    /// cluster up to `head + span`, from the cache or newly computed. A
    /// complete window is cached, evicting the oldest past
    /// [`GAP_FLAG_WINDOWS`]; one cut short by the deadline is returned with
    /// its guard and not cached. `None` when it cannot be charged.
    fn window<'b>(
        &mut self,
        source: &dyn ImageSource,
        budget: &'b MemoryBudget,
        stop: &Stop,
        request: &GapFlagRequest,
    ) -> Result<Option<(Arc<GapFlags>, Option<BudgetGuard<'b>>)>> {
        let (base, cluster_size, extent_end) = request.key;
        let block = request.span.div_ceil(cluster_size).max(1);
        let last = extent_end.saturating_sub(base) / cluster_size;
        let first = request.head.saturating_sub(base) / cluster_size / block * block;
        if first > last {
            return Ok(None);
        }
        let count = block
            .saturating_mul(2)
            .min(last.saturating_sub(first).saturating_add(1));
        let Some(start) = first
            .checked_mul(cluster_size)
            .and_then(|rel| base.checked_add(rel))
        else {
            return Ok(None);
        };
        let window_key = (request.key, start, count);
        if let Some(index) = self.windows.iter().position(|(k, _, _)| *k == window_key) {
            if let Some(entry) = self.windows.remove(index) {
                let flags = Arc::clone(&entry.1);
                self.windows.push_back(entry);
                return Ok(Some((flags, None)));
            }
        }
        let want = gap_flag_bytes(count);
        let mut reserved = budget
            .try_reserve(want, "caching fragment-recovery gap flags for nearby heads")
            .unwrap_or(false);
        if !reserved && !self.windows.is_empty() {
            while let Some((_, _, held)) = self.windows.pop_front() {
                self.release_window(budget, held);
            }
            reserved = budget
                .try_reserve(want, "caching fragment-recovery gap flags for nearby heads")
                .unwrap_or(false);
        }
        if !reserved {
            return Ok(None);
        }
        let mut guard = BudgetGuard::assume(budget, want);
        let flags = Arc::new(gap_cluster_flags(
            source,
            start,
            cluster_size,
            count,
            stop,
            request.deadline,
        )?);
        if flags.filler.len() as u64 != count {
            // Cut short by the deadline: usable for this head only.
            return Ok(Some((flags, Some(guard))));
        }
        guard.disarm();
        let held = flags.bytes().min(want);
        budget.release(want - held);
        if self.windows.len() >= GAP_FLAG_WINDOWS {
            if let Some((_, _, old)) = self.windows.pop_front() {
                self.release_window(budget, old);
            }
        }
        self.bytes = self.bytes.saturating_add(held);
        self.windows
            .push_back((window_key, Arc::clone(&flags), held));
        Ok(Some((flags, None)))
    }

    fn release_window(&mut self, budget: &MemoryBudget, held: u64) {
        self.bytes = self.bytes.saturating_sub(held);
        budget.release(held);
    }
}
