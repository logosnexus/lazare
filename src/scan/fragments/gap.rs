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

/// Whether one of `extents` holds `[start, end)`. They are sorted and do not
/// overlap, as `plan_extents` leaves them.
pub(in crate::scan) fn range_covered(extents: &[Extent], start: u64, end: u64) -> bool {
    debug_assert!(extents.is_sorted_by(|a, b| a.end() <= b.offset));
    let behind = extents.partition_point(|e| e.offset <= start);
    let holder = behind.checked_sub(1).and_then(|index| extents.get(index));
    start < end && holder.is_some_and(|e| end <= e.end())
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

/// What the first bytes of a cluster say; the bits of a [`GapFlags`] entry.
/// Filler: zeros, a few distinct bytes or a short repeated pattern.
const FILLER: u8 = 1;
/// Another file starts there ([`starts_gap_file`]).
const FILE_START: u8 = 2;
/// The cluster may be the start of a tail ([`tail_window_plausible`]).
const TAIL: u8 = 4;

/// Read the first bytes of the cluster at `offset`. Joins that only cut a few
/// ordinary bytes out of a contiguous carve score worse than those whose gap
/// these signals explain.
fn sample_cluster(source: &dyn ImageSource, offset: u64, sample: &mut [u8]) -> u8 {
    let readable = read_exact_at(source, sample, offset).is_ok();
    // H-39: `tail_window_plausible` samples exactly 32 bytes, so its answer
    // comes from the same prefix. If the 64-byte sample crossed the end of the
    // image but 32 bytes are still readable, the one fallback read keeps the
    // two paths identical.
    let mut probe = [0u8; 32];
    let prefix: Option<&[u8]> = if readable {
        sample.get(..sample.len().min(probe.len()))
    } else if read_exact_at(source, &mut probe, offset).is_ok() {
        Some(&probe)
    } else {
        None
    };
    let mut flags = 0;
    if readable && window_is_gap_like(sample) {
        flags |= FILLER;
    }
    if readable && starts_gap_file(sample) {
        flags |= FILE_START;
    }
    if prefix.is_some_and(|bytes| {
        !bytes.iter().all(|&byte| byte == 0) && !starts_with_file_header(bytes)
    }) {
        flags |= TAIL;
    }
    flags
}

/// H-39/D-810: what the first bytes of the clusters behind a head say. The
/// first entry is the head's own cluster. A cluster without an entry is
/// unknown: no filler, no file start, and the tail probe reads it.
#[derive(Default)]
pub(in crate::scan) struct GapFlags {
    clusters: Vec<u8>,
}

impl GapFlags {
    fn get(&self, index: u64) -> Option<u8> {
        self.clusters.get(usize::try_from(index).ok()?).copied()
    }

    fn has(&self, index: u64, flags: u8) -> bool {
        self.get(index).is_some_and(|found| found & flags != 0)
    }

    pub(in crate::scan) fn filler(&self, index: u64) -> bool {
        self.has(index, FILLER)
    }

    /// Filler or the start of another file: what a real gap consists of.
    pub(in crate::scan) fn explains_gap(&self, index: u64) -> bool {
        self.has(index, FILLER | FILE_START)
    }

    /// `None` when the cluster is unknown.
    pub(in crate::scan) fn tail_plausible(&self, index: u64) -> Option<bool> {
        self.get(index).map(|flags| flags & TAIL != 0)
    }
}

/// The clusters that the joins of one head can look at.
#[derive(Clone, Copy)]
pub(in crate::scan) struct GapFlagRequest {
    pub(in crate::scan) cluster_size: u64,
    /// The head, on a cluster boundary.
    pub(in crate::scan) head: u64,
    /// Clusters from the head on.
    pub(in crate::scan) count: u64,
    pub(in crate::scan) deadline: Instant,
}

/// The flags of the clusters behind the current head.
///
/// D-810: heads come in image order, so one window moves along with them. It
/// drops the clusters in front of the new head and reads only those behind
/// its end: no cluster is read twice, and none that no head can reach. One
/// byte per cluster is charged to `--max-memory` (D-143) and given back when
/// the fragment pass ends.
#[derive(Default)]
pub(in crate::scan) struct GapFlagWindow {
    start: u64,
    cluster_size: u64,
    flags: GapFlags,
    /// Bytes charged for `flags`.
    pub(in crate::scan) charged: u64,
}

impl GapFlagWindow {
    /// The flags of the clusters that `request` names, or of as many as fit in
    /// the budget: none, if it has no room for them.
    ///
    /// D-507 (review R4): the bytes are charged, so an allocator that still
    /// refuses them is the system running out of memory below `--max-memory`.
    /// That ends the scan, as it does for a fragment head (D-346).
    pub(in crate::scan) fn cover(
        &mut self,
        source: &dyn ImageSource,
        budget: &MemoryBudget,
        stop: &Stop,
        request: &GapFlagRequest,
    ) -> Result<&GapFlags> {
        let GapFlagRequest {
            cluster_size,
            head,
            count,
            deadline,
        } = *request;
        self.move_to(head, cluster_size);
        let known = self.flags.clusters.len() as u64;
        if count <= known || cluster_size == 0 {
            return Ok(&self.flags);
        }
        // H-53: a probe that does not block cannot make the fragment stage
        // wait while it holds other buffers.
        let more = count.saturating_sub(self.charged);
        if !budget
            .try_reserve(more, "caching fragment-recovery gap flags")
            .unwrap_or(false)
        {
            self.clear(budget);
            return Ok(&self.flags);
        }
        self.charged = self.charged.saturating_add(more);
        let refused = || AllocationFailed("cannot allocate fragment-recovery gap flags".into());
        let missing = usize::try_from(count - known).map_err(|_| refused())?;
        let clusters = &mut self.flags.clusters;
        clusters.try_reserve_exact(missing).map_err(|_| refused())?;
        let mut sample = [0u8; 64];
        let sample_len = usize::try_from(cluster_size).map_or(sample.len(), |c| c.min(64));
        let Some(sample) = sample.get_mut(..sample_len) else {
            return Ok(&self.flags);
        };
        for index in known..count {
            let read = index - known;
            if read.is_multiple_of(4096) && (stop.check() || Instant::now() >= deadline) {
                break;
            }
            let offset = index
                .checked_mul(cluster_size)
                .and_then(|rel| head.checked_add(rel));
            clusters.push(offset.map_or(0, |offset| sample_cluster(source, offset, sample)));
        }
        Ok(&self.flags)
    }

    /// Make `head` the first cluster, keeping what is known behind it.
    fn move_to(&mut self, head: u64, cluster_size: u64) {
        let passed = head
            .checked_sub(self.start)
            .filter(|delta| {
                self.cluster_size == cluster_size
                    && cluster_size != 0
                    && delta.is_multiple_of(cluster_size)
            })
            .and_then(|delta| usize::try_from(delta / cluster_size).ok())
            .unwrap_or(usize::MAX);
        let clusters = &mut self.flags.clusters;
        clusters.drain(..passed.min(clusters.len()));
        self.start = head;
        self.cluster_size = cluster_size;
    }

    /// Free the flags, then their charge.
    pub(in crate::scan) fn clear(&mut self, budget: &MemoryBudget) {
        self.flags = GapFlags::default();
        budget.release(self.charged);
        self.charged = 0;
    }
}
