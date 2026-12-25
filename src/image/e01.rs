//! Expert Witness Compression Format (EWF-E01) reader.
//!
//! This implements the classic EWF-E01 layout used by FTK Imager and `EnCase`:
//! 13-byte segment headers, 76-byte section descriptors, a volume section,
//! `sectors` data and one or more `table` sections per segment.  Both zlib
//! compressed and Adler-32 protected uncompressed chunks are supported.  EWF2
//! (`.Ex01`), encrypted images and Logical Evidence Files (`.L01`) are not.

// H-11: hostile container fields must be handled with checked access.
#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{
    adler32, le_u16, le_u32, le_u64, record_unreadable_detail, ContainerLimits, OnReadError,
    OpenStopped, RegionLog,
};
use crate::io::{read_exact_at, read_vec_at, ImageSource, RawFile};
use crate::util::human_size;
use anyhow::{anyhow, bail, Context, Result};
use flate2::{Decompress, FlushDecompress, Status};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

const EWF_MAGIC: &[u8] = b"EVF\x09\x0d\x0a\xff\x00";
const LVF_MAGIC: &[u8] = b"LVF\x09\x0d\x0a\xff\x00";
const CACHE_CHUNKS: usize = 8;
/// D-280: unreadable chunk starts remembered to log each range once.
const MAX_REPORTED_CHUNKS: usize = 1 << 16;
/// H-49: compressed chunks are inflated through a fixed read window; a chunk
/// larger than this stays bounded instead of allocating its stored size.
const INFLATE_WINDOW: usize = 64 * 1024;
/// P12/H-44: the chunk cache is also capped by retained bytes, so a large
/// declared chunk cannot pin 8 × 64 MiB outside `--max-memory` accounting.
/// 256 KiB keeps the historical 8 × 32 KiB working set unchanged.
const CACHE_BYTES: usize = 256 * 1024;
/// Hard cap on a declared EWF chunk (H-11).  Real images use 32 KiB or 64 KiB.
const MAX_EWF_CHUNK: u64 = 64 * 1024 * 1024;
/// H-55: absolute chunk cap for a caller that supplies no byte budget (the
/// library default, `ContainerLimits::max_bytes == 0`). 2^26 chunks x 32 KiB is
/// a 2 TiB logical acquisition. With a byte budget the budget is the limit
/// (D-118, L4): the CLI always passes `--max-memory`, so a larger acquisition
/// opens once the user allows 4 bytes per chunk (D-803).
const MAX_EWF_CHUNKS: u64 = 1 << 26;
/// The bit of a table entry that says its chunk is compressed.
const COMPRESSED: u32 = 0x8000_0000;

/// H-55/D-118: the memory of the chunk index, charged before each part of it
/// is allocated. A table's entries must physically exist in the segment (the
/// caller checks the range), so a table can never claim more chunks than the
/// file can hold and the byte budget bounds the index exactly; the absolute
/// cap only guards a caller with no budget.
struct IndexBudget<'a> {
    limits: &'a ContainerLimits,
    /// Bytes charged so far.
    held: u64,
    /// Chunks in the tables charged so far.
    chunks: u64,
    /// Chunks the image declares, once its geometry is known.
    declared: u64,
}

impl<'a> IndexBudget<'a> {
    fn new(limits: &'a ContainerLimits) -> Self {
        Self {
            limits,
            held: 0,
            chunks: 0,
            declared: 0,
        }
    }

    fn add_table(&mut self, count: usize) -> Result<()> {
        self.chunks = self.chunks.saturating_add(count as u64);
        if self.limits.max_bytes == 0 && self.chunks > MAX_EWF_CHUNKS {
            bail!(
                "E01 declares {} chunks (limit {MAX_EWF_CHUNKS} when no byte budget is set)",
                self.chunks
            );
        }
        let entries = (count as u64).saturating_mul(size_of::<u32>() as u64);
        self.add(entries.saturating_add(size_of::<ChunkTable>() as u64))
    }

    fn add(&mut self, bytes: u64) -> Result<()> {
        self.held = self.held.saturating_add(bytes);
        if self.limits.max_bytes != 0 && self.held > self.limits.max_bytes {
            // Name what the whole image needs, not what was read so far.
            let whole = self.declared.saturating_mul(size_of::<u32>() as u64);
            bail!(
                "E01 chunk table needs {} (> --max-memory {})",
                human_size(self.held.max(whole)),
                human_size(self.limits.max_bytes)
            );
        }
        Ok(())
    }
}

fn open_stopped(limits: &ContainerLimits) -> bool {
    limits.stop.as_ref().is_some_and(|stop| stop())
}

/// Where one chunk is stored, as [`ChunkIndex::get`] finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChunkRef {
    segment: usize,
    offset: u64,
    compressed: bool,
    /// Logical chunk index, used to size the final (partial) chunk.
    index: usize,
    /// H-49: stored bytes from `offset` to the next chunk (or the end of the
    /// section data). Compressed chunks are inflated inside this bound; stored
    /// chunks read payload + Adler-32 trailer without touching the next chunk.
    stored_len: u64,
}

/// D-803: the chunk tables of the set, kept as the files store them: 4 bytes
/// per chunk, each table in a buffer of its own that is never copied. What an
/// entry does not say (its segment, the base offset, where the stored bytes
/// end) is looked up when the chunk is read.
#[derive(Default)]
struct ChunkIndex {
    tables: Vec<ChunkTable>,
    /// One for each segment file, in the order of the set.
    segments: Vec<SegmentMap>,
    /// Chunks in all tables.
    chunks: usize,
    /// Bytes held, as charged by [`IndexBudget`].
    bytes: u64,
}

struct ChunkTable {
    /// Logical index of the first chunk.
    first: usize,
    segment: usize,
    /// What the offset of every entry is relative to.
    base: u64,
    /// Little-endian `u32` entries: an offset, and the [`COMPRESSED`] bit.
    entries: Vec<u8>,
    /// The first chunk start behind this table's last one, in a segment that
    /// lists its chunks in ascending order.
    next_start: Option<u64>,
}

struct SegmentMap {
    /// Where the section descriptors start, ascending.
    boundaries: Vec<u64>,
    /// Every chunk start, ascending, when the tables have another order.
    starts: Option<Vec<u64>>,
    file_len: u64,
}

impl ChunkTable {
    fn entries(&self) -> &[[u8; 4]] {
        self.entries.as_chunks().0
    }

    /// The offset of an entry; [`SegmentTables::push`] checked that it lies
    /// inside the file.
    fn offset(&self, entry: [u8; 4]) -> u64 {
        let relative = u32::from_le_bytes(entry) & !COMPRESSED;
        self.base.saturating_add(u64::from(relative))
    }

    /// The first chunk start behind `offset`, from entry `from` on, in a table
    /// in ascending order.
    fn first_behind(&self, offset: u64, from: usize) -> Option<u64> {
        let rest = self.entries().get(from..)?;
        let at = rest.partition_point(|entry| self.offset(*entry) <= offset);
        rest.get(at).map(|entry| self.offset(*entry))
    }
}

impl ChunkIndex {
    /// Append the tables of the next segment file.
    fn push_segment(&mut self, (tables, map): (Vec<ChunkTable>, SegmentMap)) {
        for mut table in tables {
            table.first = self.chunks;
            table.segment = self.segments.len();
            self.chunks = self.chunks.saturating_add(table.entries().len());
            self.tables.push(table);
        }
        self.segments.push(map);
    }

    fn get(&self, index: usize) -> Option<ChunkRef> {
        let at = self.tables.partition_point(|table| table.first <= index);
        let table = self.tables.get(at.checked_sub(1)?)?;
        let within = index.checked_sub(table.first)?;
        let entry = *table.entries().get(within)?;
        let offset = table.offset(entry);
        let segment = self.segments.get(table.segment)?;
        let behind = |sorted: &[u64]| {
            let at = sorted.partition_point(|start| *start <= offset);
            sorted.get(at).copied()
        };
        let next_chunk = match &segment.starts {
            Some(starts) => behind(starts),
            None => table
                .first_behind(offset, within.saturating_add(1))
                .or(table.next_start),
        };
        // H-49: the next chunk start (or, for the final chunk, the next
        // section descriptor) bounds the stored extent. This is `e01raw.py`'s
        // `entries[i + 1]` / `sectors_end` rule and also works for segment
        // layouts without a `sectors` section, where the chunk blob is
        // followed directly by the table descriptor.
        let end = next_chunk
            .into_iter()
            .chain(behind(&segment.boundaries))
            .min()
            .unwrap_or(segment.file_len);
        Some(ChunkRef {
            segment: table.segment,
            offset,
            compressed: u32::from_le_bytes(entry) & COMPRESSED != 0,
            index,
            stored_len: end.saturating_sub(offset),
        })
    }
}

/// The tables of one segment while its sections are read.
#[derive(Default)]
struct SegmentTables {
    tables: Vec<ChunkTable>,
    /// The start of the last chunk added.
    last_start: u64,
    /// Some chunk starts before the one listed in front of it.
    unordered: bool,
}

impl SegmentTables {
    /// Add one table, whose `entries` are relative to `base`.
    fn push(
        &mut self,
        base: u64,
        entries: Vec<u8>,
        file_len: u64,
        limits: &ContainerLimits,
    ) -> Result<()> {
        let table = ChunkTable {
            first: 0, // set, with the segment, when the set is put together
            segment: 0,
            base,
            entries,
            next_start: None,
        };
        for (i, entry) in table.entries().iter().enumerate() {
            if i % 4096 == 0 && open_stopped(limits) {
                return Err(OpenStopped.into());
            }
            let relative = u32::from_le_bytes(*entry) & !COMPRESSED;
            let offset = base
                .checked_add(u64::from(relative))
                .context("EWF chunk offset overflow")?;
            if offset >= file_len {
                bail!("EWF chunk offset {offset} lies past the segment end");
            }
            self.unordered |= offset < self.last_start;
            self.last_start = offset;
        }
        self.tables.push(table);
        Ok(())
    }

    /// Work out where the last chunk of each table can end at the latest.
    fn finish(
        mut self,
        mut boundaries: Vec<u64>,
        file_len: u64,
        budget: &mut IndexBudget<'_>,
    ) -> Result<(Vec<ChunkTable>, SegmentMap)> {
        budget.add((boundaries.len() as u64).saturating_mul(size_of::<u64>() as u64))?;
        boundaries.sort_unstable();
        let mut starts = None;
        if self.unordered {
            let chunks: usize = self.tables.iter().map(|table| table.entries().len()).sum();
            budget.add((chunks as u64).saturating_mul(size_of::<u64>() as u64))?;
            let mut sorted = Vec::new();
            sorted
                .try_reserve_exact(chunks)
                .map_err(|_| anyhow!("cannot reserve E01 chunk table"))?;
            for table in &self.tables {
                sorted.extend(table.entries().iter().map(|entry| table.offset(*entry)));
            }
            sorted.sort_unstable();
            sorted.dedup();
            starts = Some(sorted);
        } else {
            for at in (1..self.tables.len()).rev() {
                let last = self.tables.get(at - 1).and_then(|table| {
                    let entry = table.entries().last()?;
                    Some(table.offset(*entry))
                });
                let next = self
                    .tables
                    .get(at)
                    .and_then(|table| table.first_behind(last?, 0).or(table.next_start));
                if let Some(table) = self.tables.get_mut(at - 1) {
                    table.next_start = next;
                }
            }
        }
        let map = SegmentMap {
            boundaries,
            starts,
            file_len,
        };
        Ok((self.tables, map))
    }
}

struct Cache {
    order: VecDeque<usize>,
    data: HashMap<usize, Arc<Vec<u8>>>,
    /// Sum of `data` value lengths, so eviction can enforce a byte cap.
    bytes: usize,
    bytes_cap: usize,
    max_chunks: usize,
    /// D-241: chunks one reader is loading now; the others wait for it
    /// instead of decoding the same chunk into a buffer of their own.
    loading: HashSet<usize>,
    /// D-241: chunk starts already in the unreadable-region log, at most
    /// [`MAX_REPORTED_CHUNKS`] of them (D-280).
    reported: HashSet<u64>,
}

impl Default for Cache {
    fn default() -> Self {
        Self::new(CACHE_BYTES, CACHE_CHUNKS)
    }
}

impl Cache {
    fn new(bytes_cap: usize, max_chunks: usize) -> Self {
        Self {
            order: VecDeque::new(),
            data: HashMap::new(),
            bytes: 0,
            bytes_cap,
            max_chunks: max_chunks.max(1),
            loading: HashSet::new(),
            reported: HashSet::new(),
        }
    }

    /// D-241/D-280: whether an unreadable chunk at `offset` is not yet in the
    /// region log, whose last range is `last`. The set of reported chunk
    /// starts is bounded; past the bound, a chunk is a repeat only when the
    /// last range covers it, so the log may at worst name a range twice.
    fn first_report(&mut self, offset: u64, len: u64, last: Option<(u64, u64)>) -> bool {
        if self.reported.contains(&offset) {
            return false;
        }
        if self.reported.len() < MAX_REPORTED_CHUNKS {
            return self.reported.insert(offset);
        }
        !last.is_some_and(|(start, end)| start <= offset && offset.saturating_add(len) <= end)
    }

    /// P12/H-44: evict while the cache would exceed either the chunk count or
    /// the byte cap, then always retain the new chunk. A chunk larger than the
    /// byte cap is therefore held alone instead of evicting itself in a loop.
    fn insert(&mut self, index: usize, data: Arc<Vec<u8>>) {
        let len = data.len();
        while !self.order.is_empty() {
            let incoming = if self.data.contains_key(&index) {
                0
            } else {
                len
            };
            let fits = self.order.len() < self.max_chunks
                && self.bytes.saturating_add(incoming) <= self.bytes_cap;
            if fits {
                break;
            }
            if let Some(old) = self.order.pop_front() {
                if let Some(removed) = self.data.remove(&old) {
                    self.bytes = self.bytes.saturating_sub(removed.len());
                }
            }
        }
        match self.data.insert(index, data) {
            None => {
                self.bytes = self.bytes.saturating_add(len);
                self.order.push_back(index);
            }
            // D-190 (B7): a racing duplicate load replaces the live chunk; it
            // keeps its place in `order` instead of adding a second entry that
            // would later evict it early.
            Some(previous) => {
                self.bytes = self
                    .bytes
                    .saturating_sub(previous.len())
                    .saturating_add(len);
            }
        }
    }

    /// H-49/Q21: apply a cache size derived from `--max-memory`. Evict
    /// immediately so a scan that lowers the budget does not retain more than
    /// the new cap.
    fn set_limits(&mut self, bytes_cap: usize, max_chunks: usize) {
        self.bytes_cap = bytes_cap;
        self.max_chunks = max_chunks.max(1);
        while !self.order.is_empty()
            && (self.order.len() > self.max_chunks || self.bytes > self.bytes_cap)
        {
            if let Some(old) = self.order.pop_front() {
                if let Some(removed) = self.data.remove(&old) {
                    self.bytes = self.bytes.saturating_sub(removed.len());
                }
            }
        }
    }
}

/// A read-only, multi-segment EWF-E01 image.
pub struct E01Image {
    /// D-140: opened on demand; see [`SegmentFiles`].
    files: SegmentFiles,
    paths: Vec<PathBuf>,
    index: ChunkIndex,
    chunk_size: usize,
    len: u64,
    cache: Mutex<Cache>,
    /// D-241: signalled when a chunk load ends.
    loaded: Condvar,
    /// H-49: bytes the reader asked the container files for, before any
    /// decompression. Exposed for the exact-read counting test.
    container_read_bytes: AtomicU64,
    on_read_error: OnReadError,
    unreadable: RegionLog,
    warnings: Vec<String>,
    /// D-447: the MD5 and SHA-1 the acquisition stored.
    stored: StoredHashes,
}

/// D-447: the hashes an E01 stores for its media, from its `hash` (MD5)
/// and `digest` (MD5 and SHA-1) sections. A section whose own Adler-32 does
/// not match leaves its value out and says so in `problem`; the image still
/// opens, because the media itself is checked chunk by chunk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredHashes {
    /// MD5 of the media, when one is stored.
    pub md5: Option<[u8; 16]>,
    /// SHA-1 of the media, when one is stored.
    pub sha1: Option<[u8; 20]>,
    /// Why a stored hash could not be used.
    pub problem: Option<String>,
    /// D-788: two different MD5 values were found, so none is kept, even
    /// when a later section repeats one of them.
    md5_conflict: bool,
    /// D-788: the same for SHA-1.
    sha1_conflict: bool,
}

impl StoredHashes {
    /// True when at least one hash is stored.
    pub fn any(&self) -> bool {
        self.md5.is_some() || self.sha1.is_some()
    }

    fn note_problem(&mut self, problem: String) {
        if self.problem.is_none() {
            self.problem = Some(problem);
        }
    }

    /// Keep `value` unless an earlier, different value was found.
    ///
    /// D-788: a conflict is remembered in `conflict`, so a third section
    /// that repeats one of the two values does not bring it back.
    fn merge<const N: usize>(
        slot: &mut Option<[u8; N]>,
        conflict: &mut bool,
        value: Option<[u8; N]>,
        problem: &mut Option<String>,
        what: &str,
    ) {
        if *conflict {
            return;
        }
        match (*slot, value) {
            (_, None) => {}
            (None, Some(value)) => *slot = Some(value),
            (Some(known), Some(value)) if known == value => {}
            (Some(_), Some(_)) => {
                *slot = None;
                *conflict = true;
                problem
                    .get_or_insert_with(|| format!("the E01 stores two different {what} values"));
            }
        }
    }

    fn merge_md5(&mut self, value: Option<[u8; 16]>) {
        Self::merge(
            &mut self.md5,
            &mut self.md5_conflict,
            value,
            &mut self.problem,
            "MD5",
        );
    }

    fn merge_sha1(&mut self, value: Option<[u8; 20]>) {
        Self::merge(
            &mut self.sha1,
            &mut self.sha1_conflict,
            value,
            &mut self.problem,
            "SHA-1",
        );
    }

    fn absorb(&mut self, other: Self) {
        // D-788: a segment that found a conflict passes it on.
        if other.md5_conflict {
            self.md5 = None;
            self.md5_conflict = true;
        }
        if other.sha1_conflict {
            self.sha1 = None;
            self.sha1_conflict = true;
        }
        self.merge_md5(other.md5);
        self.merge_sha1(other.sha1);
        if let Some(problem) = other.problem {
            self.note_problem(problem);
        }
    }

    /// D-447: the `hash` section: MD5[16], 16 unused bytes, Adler-32.
    fn read_hash(&mut self, file: &RawFile, data_offset: u64, section_end: u64) -> Result<()> {
        let Some(bytes) = section_payload(file, data_offset, section_end, 36)? else {
            return Ok(());
        };
        if stored_checksum_ok(&bytes, 32) {
            let md5 = fixed::<16>(&bytes, 0)?;
            self.merge_md5(md5);
        } else {
            self.note_problem(format!(
                "the E01 hash section at byte {data_offset} fails its checksum"
            ));
        }
        Ok(())
    }

    /// D-447: the `digest` section: MD5[16], SHA-1[20], 40 padding bytes,
    /// Adler-32.
    fn read_digest(&mut self, file: &RawFile, data_offset: u64, section_end: u64) -> Result<()> {
        let Some(bytes) = section_payload(file, data_offset, section_end, 80)? else {
            return Ok(());
        };
        if stored_checksum_ok(&bytes, 76) {
            let md5 = fixed::<16>(&bytes, 0)?;
            let sha1 = fixed::<20>(&bytes, 16)?;
            self.merge_md5(md5);
            self.merge_sha1(sha1);
        } else {
            self.note_problem(format!(
                "the E01 digest section at byte {data_offset} fails its checksum"
            ));
        }
        Ok(())
    }
}

/// The first `len` payload bytes of a section, or `None` when the section
/// or the file is too short to hold them (a writer that left it short).
fn section_payload(
    file: &RawFile,
    data_offset: u64,
    section_end: u64,
    len: usize,
) -> Result<Option<Vec<u8>>> {
    let end = data_offset.saturating_add(len as u64);
    if end > section_end || end > file.len() {
        return Ok(None);
    }
    read_vec_at(file, data_offset, len).map(Some)
}

/// A stored zero is no checksum (D-182); otherwise it must match.
fn stored_checksum_ok(bytes: &[u8], at: usize) -> bool {
    let stored = le_u32(bytes, at, "EWF checksum").unwrap_or(1);
    stored == 0
        || bytes
            .get(..at)
            .is_some_and(|covered| adler32(covered) == stored)
}

/// `N` bytes at `at`; all zeroes means the writer stored no value.
fn fixed<const N: usize>(bytes: &[u8], at: usize) -> Result<Option<[u8; N]>> {
    let slice = bytes.get(at..at + N).context("short EWF hash section")?;
    let value = <[u8; N]>::try_from(slice)?;
    Ok(value.iter().any(|&b| b != 0).then_some(value))
}

impl E01Image {
    /// Open the segment set that starts at (or contains) `path`.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(
            path,
            OnReadError::ZeroFill,
            Arc::new(Mutex::new(Vec::new())),
        )
    }

    /// Open with control over unreadable-chunk handling (H-22).
    pub fn open_with(
        path: &Path,
        on_read_error: OnReadError,
        unreadable: RegionLog,
    ) -> Result<Self> {
        Self::open_with_limits(path, on_read_error, unreadable, &ContainerLimits::default())
    }

    /// Open with container metadata limits (H-55).
    pub fn open_with_limits(
        path: &Path,
        on_read_error: OnReadError,
        unreadable: RegionLog,
        limits: &ContainerLimits,
    ) -> Result<Self> {
        let mut set = segment_paths(path)?;
        let mut opened = Vec::with_capacity(set.paths.len());
        let mut budget = IndexBudget::new(limits);

        // D-140: each segment is opened, parsed and closed again; reads open
        // segments on demand through `SegmentFiles`, so a set of thousands of
        // segments never needs thousands of descriptors at once.
        for (index, p) in set.paths.iter().enumerate() {
            if open_stopped(limits) {
                return Err(OpenStopped.into());
            }
            let file = RawFile::open(p)?;
            let header = read_vec_at(&file, 0, 13)?;
            if header.starts_with(LVF_MAGIC) {
                bail!("logical evidence files (.L01) are not supported");
            }
            if !header.starts_with(EWF_MAGIC) {
                bail!("'{}' is not an EWF-E01 segment", p.display());
            }
            if header.get(8).copied() != Some(1)
                || le_u16(&header, 11, "EWF header terminator")? != 0
            {
                bail!("'{}' has an unsupported EWF header", p.display());
            }
            let number = u32::from(le_u16(&header, 9, "EWF segment number")?);
            let info = parse_sections(&file, &mut budget)?;
            opened.push(OpenedSegment {
                number,
                index,
                path: p.clone(),
                len: file.len(),
                info,
            });
        }

        check_segment_set(&mut set, &mut opened)?;

        let mut paths = Vec::with_capacity(opened.len());
        let mut lens = Vec::with_capacity(opened.len());
        let mut index = ChunkIndex {
            bytes: budget.held,
            ..ChunkIndex::default()
        };
        let mut chunk_size = 0usize;
        let mut len = 0u64;
        let mut stored = StoredHashes::default();
        for item in opened {
            let OpenedSegment {
                path,
                len: file_len,
                info,
                ..
            } = item;
            if info.chunk_size != 0 {
                if chunk_size != 0 && chunk_size != info.chunk_size {
                    bail!("EWF segments disagree on chunk size");
                }
                chunk_size = info.chunk_size;
            }
            if info.media_len != 0 {
                if len != 0 && len != info.media_len {
                    bail!("EWF segments disagree on media size");
                }
                len = info.media_len;
            }
            stored.absorb(info.stored);
            paths.push(path);
            lens.push(file_len);
            index.push_segment(info.tables);
        }

        if chunk_size == 0 {
            bail!("EWF image does not declare a chunk size");
        }
        if (chunk_size as u64) > MAX_EWF_CHUNK {
            bail!("EWF chunk size {chunk_size} exceeds the {MAX_EWF_CHUNK}-byte limit");
        }
        if len == 0 {
            bail!("EWF image does not declare a media size");
        }
        let expected = len.div_ceil(chunk_size as u64) as usize;
        if index.chunks < expected {
            bail!(
                "EWF image declares {} chunks but only {} table entries were found",
                expected,
                index.chunks
            );
        }
        if index.chunks > expected {
            bail!(
                "EWF image declares {expected} chunks but its tables contain {} entries",
                index.chunks
            );
        }

        let mut warnings = Vec::new();
        if set.base.is_none() {
            warnings.push(format!(
                "'{}' is not named like an EWF segment (.E01, .E02 ... .EAA); it was opened \
                 as a one-segment image",
                path.display()
            ));
        }

        Ok(Self {
            files: SegmentFiles::new(paths.clone(), lens),
            paths,
            index,
            chunk_size,
            len,
            cache: Mutex::new(Cache::default()),
            loaded: Condvar::new(),
            container_read_bytes: AtomicU64::new(0),
            on_read_error,
            unreadable,
            warnings,
            stored,
        })
    }

    /// D-447: the MD5 and SHA-1 the acquisition stored, if any.
    pub fn stored_hashes(&self) -> &StoredHashes {
        &self.stored
    }

    /// D-140: notes about how the set was opened (a file not named like an
    /// EWF segment, opened alone).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// D-140: segment files currently held open by the reader. At most
    /// [`MAX_OPEN_SEGMENTS`] plus one per in-flight read.
    #[doc(hidden)]
    pub fn open_segment_handles(&self) -> usize {
        self.files.open_count()
    }

    /// H-49: bytes the reader requested from the segment files so far.
    pub fn container_read_bytes(&self) -> u64 {
        self.container_read_bytes.load(Ordering::Relaxed)
    }

    /// H-49/Q21: resize the decoded-chunk cache. The scanner charges the
    /// returned [`ImageSource::cache_bytes`] value to `--max-memory`.
    fn apply_cache_bytes(&self, bytes: u64) {
        let cap = usize::try_from(bytes)
            .unwrap_or(usize::MAX)
            .max(CACHE_BYTES);
        let chunk_size = self.chunk_size.max(1);
        let chunks = cap.saturating_div(chunk_size).saturating_add(1);
        let max_chunks = chunks.max(CACHE_CHUNKS);
        if let Ok(mut cache) = self.cache.lock() {
            cache.set_limits(cap, max_chunks);
        }
    }

    /// Backing files tracked for source-change detection.
    pub(crate) fn source_paths(&self) -> Vec<PathBuf> {
        self.paths.clone()
    }

    fn chunk(&self, index: usize) -> Result<Arc<Vec<u8>>> {
        let poisoned = || anyhow::anyhow!("EWF chunk cache is poisoned");
        let mut cache = self.cache.lock().map_err(|_| poisoned())?;
        loop {
            if let Some(data) = cache.data.get(&index) {
                return Ok(Arc::clone(data));
            }
            // D-241: one reader loads a chunk; the others wait for its
            // result, so racing readers neither decode it twice nor each
            // allocate a chunk outside the cache's byte cap.
            if cache.loading.insert(index) {
                break;
            }
            cache = self.loaded.wait(cache).map_err(|_| poisoned())?;
        }
        drop(cache);
        let _loading = LoadingChunk { image: self, index };

        let reference = self
            .index
            .get(index)
            .with_context(|| format!("EWF chunk {index} is missing"))?;
        let bytes = self.load_chunk(&reference)?;
        let data = Arc::new(bytes);

        let mut cache = self.cache.lock().map_err(|_| poisoned())?;
        cache.insert(index, Arc::clone(&data));
        Ok(data)
    }

    /// Logical byte length of `reference`, accounting for a short final chunk.
    fn chunk_len(&self, reference: &ChunkRef) -> usize {
        let full = self.chunk_size as u64;
        let start = reference.index as u64 * full;
        (self.len.saturating_sub(start)).min(full) as usize
    }

    fn load_chunk(&self, reference: &ChunkRef) -> Result<Vec<u8>> {
        let file = self.files.get(reference.segment)?;
        let expected = self.chunk_len(reference);
        if reference.compressed {
            self.inflate_chunk(&file, reference, expected)
        } else {
            self.read_stored_chunk(&file, reference, expected)
        }
    }

    /// H-49: inflate only `stored_len` bytes through one reused inflater per
    /// worker. The old path built a `ZlibDecoder` over a 32 KiB reader for
    /// every chunk and therefore -- with an unbounded `end` -- asked the
    /// container for 32 KiB regardless of the compressed length.
    fn inflate_chunk(
        &self,
        file: &RawFile,
        reference: &ChunkRef,
        expected: usize,
    ) -> Result<Vec<u8>> {
        let chunk_start = reference.index as u64 * self.chunk_size as u64;
        if reference.stored_len < 2 {
            return self.unreadable_or_bail(
                chunk_start,
                expected as u64,
                "EWF compressed chunk is truncated",
                format!(
                    "EWF compressed chunk at byte {} is truncated",
                    reference.offset
                ),
            );
        }
        let mut out = allocate_chunk(expected)?;
        let filled = INFLATE_STATE.with(|state| {
            INFLATE_INPUT.with(|input| {
                let mut state = state.borrow_mut();
                let mut input = input.borrow_mut();
                state.reset(true);
                inflate_windows(
                    file,
                    reference,
                    &mut input,
                    &mut state,
                    &mut out,
                    &self.container_read_bytes,
                )
            })
        });
        let filled = match filled {
            Ok(filled) => filled,
            Err(error) => {
                return self.unreadable_or_bail(
                    chunk_start,
                    expected as u64,
                    "cannot decompress EWF chunk",
                    format!(
                        "cannot decompress EWF chunk at byte {}: {error}",
                        reference.offset
                    ),
                );
            }
        };
        if filled < expected {
            self.record_short_tail(chunk_start, filled, expected, reference)?;
        }
        Ok(out)
    }

    /// H-49: one bounded read for a stored chunk. `stored_len` comes from the
    /// next chunk offset (or the section end), so the reader never consumes
    /// the next chunk or the table that follows it.
    fn read_stored_chunk(
        &self,
        file: &RawFile,
        reference: &ChunkRef,
        expected: usize,
    ) -> Result<Vec<u8>> {
        let chunk_start = reference.index as u64 * self.chunk_size as u64;
        // A final chunk may be stored short (its checksum then covers only the
        // real bytes) or padded to the full chunk size (some writers, and our
        // fixtures, checksum the full chunk).  Accept either.
        let mut candidates = vec![expected];
        if self.chunk_size != expected {
            candidates.push(self.chunk_size);
        }
        let payload = candidates.iter().copied().max().unwrap_or(expected);
        let want = (payload as u64).saturating_add(4);
        let read_len = reference.stored_len.min(want);
        if read_len >= 4 {
            let len = usize::try_from(read_len).context("EWF chunk read length")?;
            let mut raw = allocate_chunk(len)?;
            read_exact_at(file, &mut raw, reference.offset)
                .with_context(|| format!("short EWF chunk at byte {}", reference.offset))?;
            self.container_read_bytes
                .fetch_add(read_len, Ordering::Relaxed);
            for stored_len in candidates {
                let candidate = stored_len as u64 + 4;
                if read_len < candidate {
                    continue;
                }
                let stored_bytes = raw
                    .get(..stored_len)
                    .with_context(|| format!("short EWF chunk at byte {}", reference.offset))?;
                let stored = adler32(stored_bytes);
                let checksum = le_u32(&raw, stored_len, "EWF chunk checksum")?;
                if stored == checksum {
                    let mut out = allocate_chunk(expected)?;
                    let copy = expected.min(stored_len);
                    let destination = out.get_mut(..copy).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "EWF decode buffer")
                    })?;
                    let source = raw.get(..copy).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "short EWF chunk")
                    })?;
                    destination.copy_from_slice(source);
                    return Ok(out);
                }
            }
        }
        self.unreadable_or_bail(
            chunk_start,
            expected as u64,
            "checksum mismatch in EWF chunk",
            format!(
                "checksum mismatch in EWF chunk at byte {}",
                reference.offset
            ),
        )
    }

    /// Record the zero-filled tail of a compressed chunk that ended early.
    ///
    /// The decoded prefix is kept; the policy decides whether the run aborts
    /// or the tail is recorded and zero-filled (H-36).
    fn record_short_tail(
        &self,
        chunk_start: u64,
        filled: usize,
        expected: usize,
        reference: &ChunkRef,
    ) -> Result<()> {
        let tail_offset = chunk_start
            .checked_add(filled as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "EWF chunk range"))?;
        let tail_len = (expected - filled) as u64;
        let key = "EWF compressed chunk ended early";
        let detail = format!(
            "EWF compressed chunk at byte {} produced {filled} of {expected} bytes",
            reference.offset
        );
        record_unreadable_detail(&self.unreadable, tail_offset, tail_len, key, Some(&detail));
        if self.on_read_error == OnReadError::Abort {
            bail!(detail);
        }
        Ok(())
    }

    /// Apply the configured `--on-read-error` policy for an unreadable chunk.
    fn unreadable_or_bail(
        &self,
        offset: u64,
        len: u64,
        key: &str,
        detail: String,
    ) -> Result<Vec<u8>> {
        // D-241: a chunk zero-filled, evicted and loaded again is one range.
        // D-280: the set is bounded; past the bound, a chunk is a repeat only
        // when the last logged range already covers it, so memory stays
        // bounded and the log may at worst name a range twice.
        let last = self.unreadable.lock().ok().and_then(|regions| {
            regions
                .last()
                .map(|r| (r.offset, r.offset.saturating_add(r.len)))
        });
        let first = self
            .cache
            .lock()
            .map_or(true, |mut cache| cache.first_report(offset, len, last));
        if first {
            record_unreadable_detail(&self.unreadable, offset, len, key, Some(&detail));
        }
        match self.on_read_error {
            OnReadError::Abort => bail!(detail),
            OnReadError::ZeroFill | OnReadError::Skip => {
                let mut out = Vec::new();
                out.try_reserve_exact(len as usize)
                    .context("EWF zero-fill allocation failed")?;
                out.resize(len as usize, 0);
                Ok(out)
            }
        }
    }
}

/// D-241: ends a chunk load, loaded or failed, and wakes the readers that
/// wait for it; a failed or panicking load leaves the chunk to the next one.
struct LoadingChunk<'a> {
    image: &'a E01Image,
    index: usize,
}

impl Drop for LoadingChunk<'_> {
    fn drop(&mut self) {
        if let Ok(mut cache) = self.image.cache.lock() {
            cache.loading.remove(&self.index);
        }
        self.image.loaded.notify_all();
    }
}

impl ImageSource for E01Image {
    fn len(&self) -> u64 {
        self.len
    }

    fn set_cache_bytes(&self, bytes: u64) {
        self.apply_cache_bytes(bytes);
    }

    /// D-307: the chunk table, and for each concurrent reader the chunk it
    /// decodes before the cache takes it, the inflater and its input.
    fn retained_bytes(&self, readers: usize) -> u64 {
        let per_reader = (self.chunk_size as u64)
            .saturating_add(INFLATE_INPUT_CAP as u64)
            .saturating_add(INFLATE_STATE_BYTES);
        self.index
            .bytes
            .saturating_add(per_reader.saturating_mul(readers as u64))
    }

    fn cache_bytes(&self) -> u64 {
        // D-280: the cache always keeps the chunk it just loaded, so it holds
        // at least one chunk however low the cap is set.
        let cap = self
            .cache
            .lock()
            .map_or(CACHE_BYTES, |cache| cache.bytes_cap);
        cap.max(self.chunk_size) as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let chunk_size = self.chunk_size as u64;
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            if pos >= self.len {
                break;
            }
            let index = (pos / chunk_size) as usize;
            let within = (pos % chunk_size) as usize;
            let chunk = self
                .chunk(index)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            let n = (chunk.len() - within).min(buf.len() - done);
            let end = done
                .checked_add(n)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "EWF read range"))?;
            let destination = buf.get_mut(done..end).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "EWF read destination")
            })?;
            let chunk_end = within
                .checked_add(n)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "EWF chunk range"))?;
            let source = chunk
                .get(within..chunk_end)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "EWF chunk slice"))?;
            destination.copy_from_slice(source);
            done += n;
        }
        Ok(done)
    }
}

// H-49: one inflater and one read window per worker thread, reused across
// chunks. `Decompress` keeps its window allocation between calls; `reset`
// starts a fresh zlib stream for the next chunk.
thread_local! {
    static INFLATE_STATE: RefCell<Decompress> = RefCell::new(Decompress::new(true));
    static INFLATE_INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Upper bound for retained inflate input when a stream makes no progress.
/// Valid zlib streams need at most a 32 KiB window of lookahead. D-307: four
/// read windows, not 1 MiB, since every reader thread may hold this much and
/// the scan charges it to `--max-memory` per thread.
const INFLATE_INPUT_CAP: usize = 4 * INFLATE_WINDOW;

/// D-307: a generous figure for one thread's inflater (a 32 KiB window and
/// its decode tables).
const INFLATE_STATE_BYTES: u64 = 64 * 1024;

/// Allocate a zeroed output buffer without aborting on a hostile size.
fn allocate_chunk(bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(bytes)
        .context("EWF chunk allocation failed")?;
    out.resize(bytes, 0);
    Ok(out)
}

/// D-640: the most compressed input one chunk may consume to produce
/// `output` bytes.
///
/// Deflate's worst expansion is the encoder's choice: stored blocks add 5
/// bytes per 65 535 (about 0.01 %), fixed Huffman codes at most 9 bits per
/// literal (12.5 %), and a dynamic block's literals at most 15 bits (under
/// 88 %) plus a header of under 300 bytes. Twice the output plus 4 KiB (zlib
/// header, Adler-32 and the block headers) covers any of them, and EWF writers
/// store a chunk raw once compression stops shrinking it. A stream that needs
/// more is hostile (for instance a run of empty stored blocks) and ends as a
/// short chunk.
fn max_inflate_input(output: usize) -> u64 {
    (output as u64).saturating_mul(2).saturating_add(4096)
}

/// Inflate one chunk from at most `reference.stored_len` bytes.
///
/// Returns the number of decoded bytes (the caller records a short tail when
/// it is below the logical chunk length). Input is fetched in bounded windows;
/// unconsumed bytes are retained when the inflater needs more lookahead, so a
/// large or hostile stored extent cannot force a matching allocation.
fn inflate_windows(
    file: &RawFile,
    reference: &ChunkRef,
    input: &mut Vec<u8>,
    state: &mut Decompress,
    out: &mut [u8],
    counter: &AtomicU64,
) -> Result<usize> {
    // D-640: never consume more input than a real encoder needs for this
    // chunk's output, whatever distance to the next distinct chunk start the
    // table implies; duplicate table entries otherwise each re-read a whole
    // crafted extent of empty blocks.
    let stored_len = reference.stored_len.min(max_inflate_input(out.len()));
    let mut read_total = 0u64;
    let mut filled = 0usize;
    let mut produced = 0usize;
    input.clear();
    loop {
        if produced >= out.len() {
            return Ok(produced);
        }
        if filled == 0 {
            let remaining = stored_len.saturating_sub(read_total);
            if remaining == 0 {
                return Ok(produced);
            }
            let want = remaining.min(INFLATE_WINDOW as u64) as usize;
            input.clear();
            input.resize(want, 0);
            let n = file
                .read_at(reference.offset + read_total, input)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            counter.fetch_add(n as u64, Ordering::Relaxed);
            if n == 0 {
                return Ok(produced);
            }
            read_total += n as u64;
            filled = n;
        }
        let before_in = state.total_in();
        let before_out = state.total_out();
        let status = state
            .decompress(
                input.get(..filled).unwrap_or_default(),
                out.get_mut(produced..).unwrap_or_default(),
                FlushDecompress::None,
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let used = (state.total_in() - before_in) as usize;
        let made = (state.total_out() - before_out) as usize;
        produced = produced.saturating_add(made);
        if used > 0 {
            input.copy_within(used..filled, 0);
            filled -= used;
        }
        if matches!(status, Status::StreamEnd) {
            return Ok(produced);
        }
        if used == 0 && made == 0 {
            // The inflater needs more input to progress; keep the pending
            // bytes and append the next window. Refuse an unbounded lookahead
            // even on a hostile chunk.
            let remaining = stored_len.saturating_sub(read_total);
            if remaining == 0 || filled >= INFLATE_INPUT_CAP {
                return Ok(produced);
            }
            let want =
                (remaining.min(INFLATE_WINDOW as u64) as usize).min(INFLATE_INPUT_CAP - filled);
            let start = filled;
            input.resize(start + want, 0);
            let target = input.get_mut(start..).unwrap_or_default();
            let n = file
                .read_at(reference.offset + read_total, target)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            counter.fetch_add(n as u64, Ordering::Relaxed);
            if n == 0 {
                return Ok(produced);
            }
            read_total += n as u64;
            filled += n;
        }
    }
}

/// What one segment file contributes to the set.
struct SegmentInfo {
    tables: (Vec<ChunkTable>, SegmentMap),
    chunk_size: usize,
    media_len: u64,
    /// D-140: the set identifier (GUID) of the `volume`/`data` section, when
    /// the section is long enough to hold one and it is not all zeroes.
    set_id: Option<[u8; 16]>,
    /// D-140: how the section chain ended: `done` closes the set, `next`
    /// says another segment follows.
    end: SegmentEnd,
    /// D-447: the `hash` and `digest` sections of this segment.
    stored: StoredHashes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentEnd {
    Done,
    Next,
    /// The chain ran off the file or looped; no claim about the set.
    Unknown,
}

/// D-140: offset of the set identifier inside an `EnCase` `volume`/`data`
/// section (libewf `ewf_volume.set_identifier`).
const SET_ID_OFFSET: usize = 64;
/// D-786: bytes of a section descriptor, which a section's size includes.
const SECTION_DESCRIPTOR_LEN: u64 = 76;
/// D-786: payload of the `EnCase` `volume`/`data`/`disk` layout.
const ENCASE_VOLUME_LEN: u64 = 1052;
/// D-786: the geometry fields every layout starts with: chunk count, sectors
/// per chunk, bytes per sector and a 32-bit sector count.
const SMART_GEOMETRY_LEN: u64 = 20;

/// Geometry declared by a segment's `volume`, `data` or `disk` sections.
#[derive(Default)]
struct Geometry {
    chunk_size: usize,
    media_len: u64,
    /// D-140: see [`SegmentInfo::set_id`].
    set_id: Option<[u8; 16]>,
}

impl Geometry {
    /// Merge one `volume`/`data`/`disk` section whose payload starts at
    /// `data_offset`; `size` is the descriptor's section size.
    fn absorb(
        &mut self,
        file: &RawFile,
        data_offset: u64,
        size: u64,
        seen: &mut Checksums,
    ) -> Result<()> {
        // D-786: the section size counts the 76-byte descriptor, so the
        // payload is what follows it, and only that is read. Its length
        // chooses the layout, once, for every field below: the 1052-byte
        // EnCase layout (64-bit sector count, set identifier, Adler-32) or
        // the shorter SMART one (94 bytes, 32-bit sector count). A payload
        // too short for the geometry is refused instead of read past.
        let payload = size.saturating_sub(SECTION_DESCRIPTOR_LEN);
        if payload < SMART_GEOMETRY_LEN {
            bail!(
                "EWF volume section at byte {data_offset} holds {payload} bytes, too few for \
                 the media geometry"
            );
        }
        let encase_layout = payload >= ENCASE_VOLUME_LEN;
        let want =
            usize::try_from(payload.min(ENCASE_VOLUME_LEN)).context("EWF volume section size")?;
        let data = read_vec_at(file, data_offset, want)?;
        // D-240: the 1052-byte EnCase payload ends in the Adler-32 of its
        // first 1048 bytes.
        if encase_layout {
            check_adler(&data, 1048, seen, || {
                format!("EWF volume payload at byte {data_offset}")
            })?;
        }
        let sectors_per_chunk = le_u32(&data, 8, "EWF sectors per chunk")?;
        let bytes_per_sector = le_u32(&data, 12, "EWF bytes per sector")?;
        if bytes_per_sector != 0
            && (!bytes_per_sector.is_power_of_two() || !(128..=65_536).contains(&bytes_per_sector))
        {
            bail!("implausible EWF bytes per sector {bytes_per_sector}");
        }
        if sectors_per_chunk != 0 && bytes_per_sector != 0 {
            let bytes = u64::from(sectors_per_chunk)
                .checked_mul(u64::from(bytes_per_sector))
                .context("EWF chunk size overflow")?;
            let bytes = usize::try_from(bytes).context("EWF chunk size exceeds address space")?;
            if self.chunk_size != 0 && self.chunk_size != bytes {
                bail!("EWF sections disagree on chunk size");
            }
            self.chunk_size = bytes;
        }
        let sectors = if encase_layout {
            le_u64(&data, 16, "EWF sector count")?
        } else {
            u64::from(le_u32(&data, 16, "EWF sector count")?)
        };
        if sectors != 0 {
            let bytes = sectors
                .checked_mul(u64::from(bytes_per_sector))
                .context("EWF media size overflow")?;
            if self.media_len != 0 && self.media_len != bytes {
                bail!("EWF sections disagree on media size");
            }
            self.media_len = bytes;
        }
        // Only the 1052-byte `EnCase` layout carries a set identifier;
        // the 94-byte SMART `volume` keeps other fields there.
        if let Some(id) = encase_layout
            .then(|| data.get(SET_ID_OFFSET..SET_ID_OFFSET + 16))
            .flatten()
            .and_then(|id| <[u8; 16]>::try_from(id).ok())
            .filter(|id| id.iter().any(|b| *b != 0))
        {
            if self.set_id.is_some_and(|known| known != id) {
                bail!("EWF sections of one segment disagree on the set identifier");
            }
            self.set_id = Some(id);
        }
        Ok(())
    }
}

/// D-239: which checksums of one segment were stored and which were left
/// empty. A writer that leaves the fields empty leaves all of them empty; a
/// zero next to stored values is a cleared checksum, not a writer's habit.
#[derive(Default)]
struct Checksums {
    /// The first field found empty.
    empty: Option<String>,
    /// The first field found with a value.
    stored: Option<String>,
}

impl Checksums {
    fn note(&mut self, stored: u32, what: impl Fn() -> String) {
        let slot = if stored == 0 {
            &mut self.empty
        } else {
            &mut self.stored
        };
        if slot.is_none() {
            *slot = Some(what());
        }
    }

    fn finish(self) -> Result<()> {
        if let (Some(empty), Some(stored)) = (self.empty, self.stored) {
            bail!(
                "{empty}: the Adler-32 is empty although {stored} stores one; a segment either stores its checksums or leaves all of them empty"
            );
        }
        Ok(())
    }
}

/// D-182 (M9): the Adler-32 that `bytes[at..at + 4]` stores for
/// `bytes[..at]`.  A stored zero is no checksum (Adler-32 is never zero), so
/// writers that leave the field empty still open, as long as the whole
/// segment leaves its fields empty (D-239); a mismatch is refused, because a
/// damaged descriptor or table header points every later read at the wrong
/// bytes.
fn check_adler(
    bytes: &[u8],
    at: usize,
    seen: &mut Checksums,
    what: impl Fn() -> String,
) -> Result<()> {
    let stored = le_u32(bytes, at, "EWF checksum")?;
    let covered = bytes.get(..at).context("EWF checksum range")?;
    let actual = adler32(covered);
    seen.note(stored, &what);
    if stored != 0 && stored != actual {
        bail!(
            "{}: Adler-32 is {actual:#010x}, the stored value is {stored:#010x}",
            what()
        );
    }
    Ok(())
}

/// D-182 (M9): the table's entry array is followed by its own Adler-32 when
/// the section has room for it.  Permuted entries keep valid chunk
/// checksums, so only this one shows that the chunk order is wrong.
fn check_entries_adler(
    file: &RawFile,
    entries: &[u8],
    entries_offset: u64,
    section_end: u64,
    seen: &mut Checksums,
) -> Result<()> {
    let footer = entries_offset.saturating_add(entries.len() as u64);
    if footer.saturating_add(4) > section_end || footer.saturating_add(4) > file.len() {
        return Ok(());
    }
    let stored = read_vec_at(file, footer, 4)?;
    let stored = le_u32(&stored, 0, "EWF table entries checksum")?;
    let actual = adler32(entries);
    seen.note(stored, || {
        format!("EWF table entries at byte {entries_offset}")
    });
    if stored != 0 && stored != actual {
        bail!(
            "EWF table entries at byte {entries_offset}: Adler-32 is {actual:#010x}, the stored value is {stored:#010x}"
        );
    }
    Ok(())
}

/// D-793: the check above for a table whose entries are relative to `base`.
/// The original EWF layout and the SMART one (`ewfacquire -f ewf`, `-f smart`)
/// keep the chunks inside the table section and store no checksum after the
/// entries: the first chunk starts right there, and its first bytes are not
/// an Adler-32. Every other layout keeps all chunks before the table.
fn check_entries(
    file: &RawFile,
    entries: &[u8],
    (entries_offset, base): (u64, u64),
    section_end: u64,
    seen: &mut Checksums,
) -> Result<()> {
    let (offsets, _) = entries.as_chunks::<4>();
    let first_chunk = offsets
        .iter()
        .map(|raw| u64::from(u32::from_le_bytes(*raw) & !COMPRESSED))
        .min()
        .and_then(|relative| base.checked_add(relative));
    if first_chunk == entries_offset.checked_add(entries.len() as u64) {
        return Ok(());
    }
    check_entries_adler(file, entries, entries_offset, section_end, seen)
}

/// D-240: the `error2` section's header and run array carry their own
/// Adler-32 checksums, like the table's.
fn check_error2(
    file: &RawFile,
    data_offset: u64,
    section_end: u64,
    seen: &mut Checksums,
) -> Result<()> {
    if data_offset.saturating_add(520) > section_end.min(file.len()) {
        return Ok(());
    }
    let header = read_vec_at(file, data_offset, 520)?;
    check_adler(&header, 516, seen, || {
        format!("EWF error2 header at byte {data_offset}")
    })?;
    let count = u64::from(le_u32(&header, 0, "EWF error2 entry count")?);
    let runs = data_offset + 520;
    let Some(len) = count.checked_mul(8) else {
        bail!("EWF error2 section at byte {data_offset} declares too many entries");
    };
    if runs.saturating_add(len).saturating_add(4) > section_end.min(file.len()) {
        if count == 0 {
            return Ok(());
        }
        bail!("EWF error2 section at byte {data_offset} is shorter than its entries");
    }
    let len = usize::try_from(len).context("EWF error2 size exceeds address space")?;
    let array = read_vec_at(file, runs, len)?;
    check_entries_adler(file, &array, runs, section_end, seen)
}

fn parse_sections(file: &RawFile, budget: &mut IndexBudget<'_>) -> Result<SegmentInfo> {
    let limits = budget.limits;
    let file_len = file.len();
    let mut pos = 13u64;
    let mut tables = SegmentTables::default();
    let mut geometry = Geometry::default();
    let mut boundaries = Vec::new();
    let mut end = SegmentEnd::Unknown;
    let mut seen = Checksums::default();
    let mut stored = StoredHashes::default();

    while let Some(descriptor_end) = pos.checked_add(76) {
        if descriptor_end > file_len {
            break;
        }
        if limits.max_sections != 0 && boundaries.len() >= limits.max_sections {
            bail!("E01 declares more than {} sections", limits.max_sections);
        }
        if open_stopped(limits) {
            return Err(OpenStopped.into());
        }
        boundaries.push(pos);
        let descriptor = read_vec_at(file, pos, 76)?;
        check_adler(&descriptor, 72, &mut seen, || {
            format!("EWF section descriptor at byte {pos}")
        })?;
        let name = descriptor
            .get(..16)
            .with_context(|| format!("short EWF section descriptor at byte {pos}"))?;
        let kind = section_name(name);
        let next = le_u64(&descriptor, 16, "EWF section link")?;
        let size = le_u64(&descriptor, 24, "EWF section size")?;
        let data_offset = descriptor_end;
        let section_end = pos.saturating_add(size);

        if matches!(kind.as_str(), "volume" | "data" | "disk") {
            geometry.absorb(file, data_offset, size, &mut seen)?;
            let declared = geometry.media_len.checked_div(geometry.chunk_size as u64);
            budget.declared = budget.declared.max(declared.unwrap_or(0));
        }
        if kind == "error2" {
            check_error2(file, data_offset, section_end, &mut seen)?;
        }
        if kind == "hash" {
            stored.read_hash(file, data_offset, section_end)?;
        }
        if kind == "digest" {
            stored.read_digest(file, data_offset, section_end)?;
        }

        if kind == "table" {
            let header = read_vec_at(file, data_offset, 24)?;
            check_adler(&header, 20, &mut seen, || {
                format!("EWF table header at byte {data_offset}")
            })?;
            let count = le_u32(&header, 0, "EWF table entry count")? as usize;
            let base = le_u64(&header, 8, "EWF table base offset")?;
            if count != 0 {
                let entries_at = data_offset
                    .checked_add(24)
                    .context("EWF table offset overflow")?;
                let entries_len = count.checked_mul(4).context("EWF table size overflow")?;
                budget.add_table(count)?;
                if entries_at
                    .checked_add(entries_len as u64)
                    .context("EWF table range overflow")?
                    > file_len
                {
                    bail!("EWF table lies past the end of the segment");
                }
                let entries = read_vec_at(file, entries_at, entries_len)?;
                check_entries(file, &entries, (entries_at, base), section_end, &mut seen)?;
                tables.push(base, entries, file_len, limits)?;
            }
        }

        let Some(next_end) = next.checked_add(76) else {
            break;
        };
        if kind == "done" {
            end = SegmentEnd::Done;
            break;
        }
        if kind == "next" {
            end = SegmentEnd::Next;
            break;
        }
        if next <= pos || next_end > file_len {
            break;
        }
        pos = next;
    }

    if tables.tables.is_empty() {
        bail!("EWF segment contains no data table");
    }
    seen.finish()?;
    Ok(SegmentInfo {
        tables: tables.finish(boundaries, file_len, budget)?,
        chunk_size: geometry.chunk_size,
        media_len: geometry.media_len,
        set_id: geometry.set_id,
        end,
        stored,
    })
}

fn section_name(raw: &[u8]) -> String {
    let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
    let name = raw.get(..end).unwrap_or(raw);
    String::from_utf8_lossy(name).trim().to_ascii_lowercase()
}

/// One parsed segment, before the set is assembled.
struct OpenedSegment {
    /// Segment number from the file's own header.
    number: u32,
    /// Position of the file in name order.
    index: usize,
    path: PathBuf,
    len: u64,
    info: SegmentInfo,
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |f| f.to_string_lossy().into_owned(),
    )
}

/// D-140: the segments must form one complete set before any chunk is
/// trusted. The pre-D-140 reader only compared the total chunk count, so a
/// segment of another acquisition with the same geometry was read silently
/// and a missing segment was reported as a bare count mismatch.
///
/// Checks, in order: every header number matches its file name; the numbers
/// run from 1 without a gap; `done` ends the set and `next` does not; every
/// segment that records a set identifier records the same one. Sorts
/// `opened` by header number.
fn check_segment_set(set: &mut SegmentSet, opened: &mut [OpenedSegment]) -> Result<()> {
    // A lone file whose three letters only look like a segment name (`.bin`)
    // and whose header disagrees is an EWF image under another name: open it
    // alone, as the caller then warns.
    if let [only] = &mut *opened {
        // Some writers leave the header number of a one-segment image at
        // zero; the pre-D-140 reader accepted it and so does this one.
        if only.number == 0 {
            only.number = set.numbers.first().copied().unwrap_or(1);
        }
        let named = set.numbers.first().copied();
        if !set.confirmed && named.is_some_and(|n| n != only.number) {
            set.base = None;
            set.numbers.clear();
        }
    }
    for item in opened.iter() {
        if let Some(named) = set.numbers.get(item.index) {
            if *named != item.number {
                bail!(
                    "'{}' holds EWF segment {} by its header but its name is segment {named}; \
                     the files were renamed or mixed with another set",
                    item.path.display(),
                    item.number
                );
            }
        }
    }
    opened.sort_by_key(|item| item.number);
    for pair in opened.windows(2) {
        if let [first, second] = pair {
            if first.number == second.number {
                bail!(
                    "'{}' and '{}' both hold EWF segment {}",
                    first.path.display(),
                    second.path.display(),
                    first.number
                );
            }
        }
    }

    let first = opened.first().context("E01 set has no segment")?;
    // Opened from a segment after a gap: segment 1 is there, the one just
    // below the named range is not.
    if first.number > 1 && set.path_of(1).is_some_and(|p| p.is_file()) {
        bail!(
            "E01 set is missing segment {} ('{}') before '{}'",
            first.number - 1,
            set.name_of(first.number - 1),
            file_name(&first.path)
        );
    }
    if first.number != 1 {
        let missing: Vec<String> = (1..first.number.min(4)).map(|n| set.name_of(n)).collect();
        bail!(
            "E01 set is missing its first segment{}: {}{} (found '{}' onward)",
            if first.number > 2 { "s" } else { "" },
            missing.join(", "),
            if first.number > 4 { ", ..." } else { "" },
            file_name(&first.path)
        );
    }
    for pair in opened.windows(2) {
        if let [before, after] = pair {
            if after.number != before.number + 1 {
                bail!(
                    "E01 set is missing segment {} ('{}') between '{}' and '{}'",
                    before.number + 1,
                    set.name_of(before.number + 1),
                    file_name(&before.path),
                    file_name(&after.path)
                );
            }
        }
    }

    let last_index = opened.len() - 1;
    for (position, item) in opened.iter().enumerate() {
        let is_last = position == last_index;
        match item.info.end {
            SegmentEnd::Done if !is_last => {
                let extra = opened
                    .get(position + 1)
                    .map_or_else(String::new, |next| file_name(&next.path));
                bail!(
                    "'{}' ends the E01 set (done section) but '{extra}' follows it; \
                     move away segments left over from another acquisition",
                    item.path.display()
                );
            }
            SegmentEnd::Next if is_last => {
                bail!(
                    "E01 set is missing segment {} ('{}'): '{}' says another segment follows",
                    item.number + 1,
                    set.name_of(item.number + 1),
                    file_name(&item.path)
                );
            }
            _ => {}
        }
    }

    let mut known: Option<(&[u8; 16], &Path)> = None;
    for item in opened.iter() {
        let Some(id) = item.info.set_id.as_ref() else {
            continue;
        };
        match known {
            Some((first_id, first_path)) if first_id != id => bail!(
                "'{}' belongs to another acquisition than '{}' (EWF set identifiers differ)",
                item.path.display(),
                first_path.display()
            ),
            Some(_) => {}
            None => known = Some((id, &item.path)),
        }
    }
    Ok(())
}

/// D-140: most segment files kept open at once. A 2 TB disk in FTK Imager's
/// 1.5 GB segments is about 1400 files, above the usual 1024-descriptor
/// limit on Linux and the 256 on macOS; libewf bounds its pool the same way.
pub const MAX_OPEN_SEGMENTS: usize = 64;

/// D-140: segment files opened on demand, least recently used closed first.
struct SegmentFiles {
    paths: Vec<PathBuf>,
    /// Length of each file when the set was parsed; a reopened file must
    /// still have it, or the chunk table no longer describes it.
    lens: Vec<u64>,
    open: Mutex<OpenFiles>,
}

#[derive(Default)]
struct OpenFiles {
    files: HashMap<usize, Arc<RawFile>>,
    order: VecDeque<usize>,
}

impl OpenFiles {
    fn touch(&mut self, segment: usize) {
        if let Some(at) = self.order.iter().position(|s| *s == segment) {
            self.order.remove(at);
        }
        self.order.push_back(segment);
    }
}

impl SegmentFiles {
    fn new(paths: Vec<PathBuf>, lens: Vec<u64>) -> Self {
        Self {
            paths,
            lens,
            open: Mutex::new(OpenFiles::default()),
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, OpenFiles>> {
        self.open
            .lock()
            .map_err(|_| anyhow!("EWF segment handle pool is poisoned"))
    }

    fn open_count(&self) -> usize {
        self.open.lock().map_or(0, |open| open.files.len())
    }

    /// The open file of `segment`. The returned `Arc` keeps the descriptor
    /// alive for one read even if the pool closes it meanwhile.
    fn get(&self, segment: usize) -> Result<Arc<RawFile>> {
        {
            let mut open = self.lock()?;
            if let Some(file) = open.files.get(&segment).map(Arc::clone) {
                open.touch(segment);
                return Ok(file);
            }
        }
        let path = self
            .paths
            .get(segment)
            .with_context(|| format!("EWF segment {segment} is missing from the loaded image"))?;
        let file = RawFile::open(path)?;
        let parsed_len = self.lens.get(segment).copied().unwrap_or_default();
        if file.len() != parsed_len {
            bail!(
                "E01 segment '{}' changed size since the image was opened ({parsed_len} -> {} bytes)",
                path.display(),
                file.len()
            );
        }
        let file = Arc::new(file);
        let mut open = self.lock()?;
        if let Some(existing) = open.files.get(&segment).map(Arc::clone) {
            open.touch(segment);
            return Ok(existing);
        }
        while open.files.len() >= MAX_OPEN_SEGMENTS {
            let Some(oldest) = open.order.pop_front() else {
                break;
            };
            open.files.remove(&oldest);
        }
        open.files.insert(segment, Arc::clone(&file));
        open.order.push_back(segment);
        Ok(file)
    }
}

/// D-139/D-140: the segment files of the set that `path` belongs to.
///
/// EWF names its segments `.E01` to `.E99`, then `.EAA`, `.EAB` ... `.EZZ`,
/// `.FAA` ... up to `.ZZZ` (libewf, `EnCase`, FTK Imager); a lower-case set
/// (`.e01`, `.s01`) keeps its case. Before D-139 the two characters were read
/// as a base-36 number, so `.E10` stood for segment 36 and a set of ten or
/// more segments lost everything after `.E09`.
#[derive(Debug)]
struct SegmentSet {
    /// The segment files found, in name order.
    paths: Vec<PathBuf>,
    /// The number each name stands for, parallel to `paths`; empty when the
    /// named file does not follow the EWF naming (D-140) and is opened alone.
    numbers: Vec<u32>,
    /// The set's first letter, when the name follows the EWF naming.
    base: Option<u8>,
    /// D-140: the name is certainly an EWF segment name: two digits
    /// (`.E07`), or three letters with the set's `?01` beside it. A lone
    /// `.bin` also parses as three letters, so it is not certain.
    confirmed: bool,
}

impl SegmentSet {
    /// D-140: the path segment `n` of this set would have.
    fn path_of(&self, n: u32) -> Option<PathBuf> {
        let ext = segment_extension(self.base?, n)?;
        Some(self.paths.first()?.with_extension(ext))
    }

    /// D-140: the file name segment `n` of this set would have, for messages.
    fn name_of(&self, n: u32) -> String {
        self.path_of(n).map_or_else(
            || format!("segment {n}"),
            |p| {
                p.file_name().map_or_else(
                    || p.display().to_string(),
                    |f| f.to_string_lossy().into_owned(),
                )
            },
        )
    }
}

fn segment_paths(path: &Path) -> Result<SegmentSet> {
    // D-140: a missing or non-regular named file is reported as such instead
    // of an empty set that later fails on "no chunk size".
    if !path.is_file() {
        bail!(
            "E01 segment '{}' does not exist or is not a regular file",
            path.display()
        );
    }
    let parsed = path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|ext| ext.len() == 3 && ext.is_ascii())
        .and_then(|ext| segment_number(path, ext))
        .filter(|(_, number, _)| *number != 0);
    let Some((base, number, confirmed)) = parsed else {
        // D-140: an EWF file whose name is not an EWF segment name (a copy
        // renamed to `.001`, `.bin` ...) is opened on its own, as the
        // pre-D-139 reader did for most such names; the caller warns.
        return Ok(SegmentSet {
            paths: vec![path.to_path_buf()],
            numbers: Vec::new(),
            base: None,
            confirmed: false,
        });
    };

    let mut found = Vec::new();
    let mut n = number;
    loop {
        let candidate = segment_extension(base, n).map(|e| path.with_extension(e));
        let Some(candidate) = candidate.filter(|c| c.is_file()) else {
            break;
        };
        found.push((n, candidate));
        if n == 1 {
            break;
        }
        n -= 1;
    }
    found.reverse();

    let mut n = number + 1;
    while let Some(candidate) = segment_extension(base, n).map(|e| path.with_extension(e)) {
        if !candidate.is_file() {
            break;
        }
        found.push((n, candidate));
        n += 1;
    }
    let (numbers, paths) = found.into_iter().unzip();
    Ok(SegmentSet {
        paths,
        numbers,
        base: Some(base),
        confirmed,
    })
}

/// D-140: the file that segment 2 of the set starting at `first` would have,
/// in either case, if one exists. E01 readers (lazare, libewf) take any such
/// file as part of the set, so the writer refuses to put a new `.E01` beside
/// it. Readers stop at the first missing name, so segment 2 is enough.
pub(crate) fn existing_second_segment(first: &Path) -> Option<PathBuf> {
    ["E02", "e02"]
        .into_iter()
        .map(|ext| first.with_extension(ext))
        .find(|p| p.is_file())
}

/// D-293: the extension the reader would try after the segment `last`, the
/// last one of an opened set, or `None` when `last` has no segment name.
pub(crate) fn next_segment_extension(last: &Path) -> Option<String> {
    let ext = last
        .extension()
        .and_then(|e| e.to_str())
        .filter(|ext| ext.len() == 3 && ext.is_ascii())?;
    let (base, number, _) = segment_number(last, ext)?;
    segment_extension(base, number.checked_add(1)?)
}

/// D-139: the set's first letter and the segment number of extension `ext`.
///
/// `E01`..`E99` are segments 1 to 99. A three-letter extension counts on from
/// 100 at `?AA`, where `?` is the set's first letter; `FAA` follows `EZZ`, so
/// the first letter is found as the nearest letter at or below the
/// extension's first letter whose `?01` segment exists beside `path`.
fn segment_number(path: &Path, ext: &str) -> Option<(u8, u32, bool)> {
    let [first, second, third] = <[u8; 3]>::try_from(ext.as_bytes()).ok()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if second.is_ascii_digit() && third.is_ascii_digit() {
        return Some((
            first,
            u32::from(second - b'0') * 10 + u32::from(third - b'0'),
            true,
        ));
    }
    let letters = [first, second, third];
    let upper = first.is_ascii_uppercase();
    if !letters
        .iter()
        .all(|b| b.is_ascii_alphabetic() && b.is_ascii_uppercase() == upper)
    {
        return None;
    }
    let a = if upper { b'A' } else { b'a' };
    let found = (a..=first)
        .rev()
        .find(|b| segment_extension(*b, 1).is_some_and(|e| path.with_extension(e).is_file()));
    let base = found.unwrap_or(first);
    let value =
        100 + u32::from(first - base) * 26 * 26 + u32::from(second - a) * 26 + u32::from(third - a);
    Some((base, value, found.is_some()))
}

/// D-139: extension of segment `n` in a set whose first letter is `base`, or
/// `None` past `ZZZ` (`zzz`).
fn segment_extension(base: u8, n: u32) -> Option<String> {
    if n == 0 || !base.is_ascii_alphabetic() {
        return None;
    }
    if n < 100 {
        return Some(format!("{}{n:02}", base as char));
    }
    let a = if base.is_ascii_uppercase() {
        b'A'
    } else {
        b'a'
    };
    let z = a + 25;
    let rest = n - 100;
    let third = a + u8::try_from(rest % 26).ok()?;
    let second = a + u8::try_from((rest / 26) % 26).ok()?;
    let first = base.checked_add(u8::try_from(rest / (26 * 26)).ok()?)?;
    if first > z {
        return None;
    }
    String::from_utf8(vec![first, second, third]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(len: usize) -> Arc<Vec<u8>> {
        Arc::new(vec![0u8; len])
    }

    /// D-788: once two sections stored different hashes, a third section
    /// that repeats one of them does not make it the stored hash again, in
    /// one segment or across segments.
    #[test]
    fn d788_a_hash_repeated_after_a_conflict_is_not_kept() {
        let (a, b) = ([1u8; 16], [2u8; 16]);
        let mut one = StoredHashes::default();
        one.merge_md5(Some(a));
        one.merge_md5(Some(b));
        one.merge_md5(Some(a));
        one.merge_sha1(Some([3u8; 20]));
        assert_eq!(one.md5, None);
        assert_eq!(one.sha1, Some([3u8; 20]));
        assert!(one
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("two different MD5")));

        let mut set = StoredHashes::default();
        set.absorb(one.clone());
        let mut later = StoredHashes::default();
        later.merge_md5(Some(a));
        set.absorb(later);
        assert_eq!(set.md5, None, "a later segment brought the value back");
        assert_eq!(set.sha1, Some([3u8; 20]));

        let mut first = StoredHashes::default();
        first.merge_md5(Some(a));
        first.absorb(one);
        assert_eq!(
            first.md5, None,
            "a conflicting segment kept the earlier value"
        );
    }

    /// D-190 (B7): a duplicate insert of a cached chunk (two readers that
    /// loaded it at once) keeps one order entry, so it cannot later evict the
    /// live chunk early.
    #[test]
    fn d190_duplicate_insert_keeps_one_order_entry() {
        let mut cache = Cache::new(4 * 1024, 2);
        cache.insert(0, chunk(1024));
        cache.insert(0, chunk(1024));
        assert_eq!(cache.order.len(), 1);
        assert_eq!(cache.bytes, 1024);
        cache.insert(1, chunk(1024));
        assert_eq!(cache.order.len(), 2);
        assert!(cache.data.contains_key(&0) && cache.data.contains_key(&1));
        cache.insert(2, chunk(1024));
        assert!(!cache.data.contains_key(&0), "the oldest chunk goes first");
        assert!(cache.data.contains_key(&1) && cache.data.contains_key(&2));
        assert_eq!(cache.bytes, 2048);
    }

    #[test]
    fn cache_keeps_eight_32k_chunks() {
        // P12/H-44: real E01 chunks are 32 KiB, so the historical working set
        // (8 chunks, 256 KiB) must be unchanged by the byte cap.
        let mut cache = Cache::default();
        for index in 0..CACHE_CHUNKS {
            cache.insert(index, chunk(32 * 1024));
        }
        assert_eq!(cache.order.len(), CACHE_CHUNKS);
        assert_eq!(cache.data.len(), CACHE_CHUNKS);
        assert_eq!(cache.bytes, CACHE_BYTES);
        cache.insert(CACHE_CHUNKS, chunk(32 * 1024));
        assert_eq!(cache.order.len(), CACHE_CHUNKS);
        assert_eq!(cache.data.len(), CACHE_CHUNKS);
        assert!(!cache.data.contains_key(&0), "oldest chunk must be evicted");
        assert_eq!(cache.bytes, CACHE_BYTES);
    }

    #[test]
    fn cache_retains_one_oversized_chunk() {
        // P12/H-44: 8 x 64 MiB was the review's worst case. A chunk larger
        // than the byte cap is retained alone, never in an eviction loop.
        let mut cache = Cache::default();
        cache.insert(0, chunk(4 * 1024 * 1024));
        assert_eq!(cache.order.len(), 1);
        assert!(cache.data.contains_key(&0));
        assert_eq!(cache.bytes, 4 * 1024 * 1024);
        cache.insert(1, chunk(4 * 1024 * 1024));
        assert_eq!(cache.order.len(), 1);
        assert!(cache.data.contains_key(&1));
        assert_eq!(cache.bytes, 4 * 1024 * 1024);
    }

    #[test]
    fn cache_evicts_a_large_chunk_before_a_small_one() {
        let mut cache = Cache::default();
        cache.insert(0, chunk(4 * 1024 * 1024));
        cache.insert(1, chunk(32 * 1024));
        assert!(!cache.data.contains_key(&0));
        assert!(cache.data.contains_key(&1));
        assert_eq!(cache.bytes, 32 * 1024);
    }

    fn limits_with(max_bytes: u64) -> ContainerLimits {
        ContainerLimits {
            max_bytes,
            ..ContainerLimits::default()
        }
    }

    /// Charge one table of `chunks` entries under `limits`.
    fn charge(chunks: u64, limits: &ContainerLimits) -> Result<u64> {
        let mut budget = IndexBudget::new(limits);
        budget.declared = chunks;
        budget.add_table(usize::try_from(chunks)?)?;
        Ok(budget.held)
    }

    #[test]
    fn d118_without_a_byte_budget_the_absolute_chunk_cap_applies() {
        let limits = limits_with(0);
        assert!(charge(MAX_EWF_CHUNKS, &limits).is_ok());
        let Err(error) = charge(MAX_EWF_CHUNKS + 1, &limits) else {
            panic!("the absolute cap must reject {} chunks", MAX_EWF_CHUNKS + 1);
        };
        assert!(error.to_string().contains("no byte budget"), "{error}");
    }

    #[test]
    fn d118_a_byte_budget_not_the_absolute_cap_limits_a_large_acquisition() {
        // 300M chunks (a 9 TiB acquisition at 32 KiB) are rejected by the
        // default 1 GiB budget, naming the need and the limit...
        let chunks = 300_000_000;
        let default_budget = limits_with(1 << 30);
        let Err(error) = charge(chunks, &default_budget) else {
            panic!("the default 1 GiB budget must reject {chunks} chunks");
        };
        let message = error.to_string();
        assert!(
            message.contains("chunk table needs 1.12 GiB") && message.contains("--max-memory"),
            "{message}"
        );
        // ...and open once the operator grants the metadata they need.
        let needed = charge(chunks, &limits_with(u64::MAX)).unwrap_or_default();
        assert!(charge(chunks, &limits_with(needed)).is_ok());
        assert!(charge(chunks, &limits_with(needed - 1)).is_err());
        // D-803: a 4 TB acquisition (122M chunks at 32 KiB) fits the default.
        let four_tb = 4_000_000_000_000u64 / (32 * 1024);
        assert!(charge(four_tb, &default_budget).is_ok());
    }

    /// D-803: the error names what the whole image needs, also when it comes
    /// at the first of many tables.
    #[test]
    fn d803_the_budget_error_counts_the_tables_not_read_yet() {
        let limits = limits_with(1 << 20);
        let mut budget = IndexBudget::new(&limits);
        budget.declared = 30_517_579;
        let mut tables = 0u32;
        let error = loop {
            match budget.add_table(16_375) {
                Ok(()) => tables += 1,
                Err(error) => break error.to_string(),
            }
        };
        assert_eq!(tables, 15);
        assert!(error.contains("needs 116 MiB"), "{error}");
    }

    /// D-803: a chunk ends at the next chunk start or section descriptor of
    /// its segment, however the tables split and order the chunks. Compared
    /// with that definition on seeded segments.
    #[test]
    #[allow(clippy::unwrap_used, clippy::indexing_slicing)] // fixture values
    fn d803_chunk_extents_match_their_definition() {
        const FILE_LEN: u64 = 50_000;
        let limits = limits_with(0);
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut unordered = 0;
        for case in 0..600 {
            let mut index = ChunkIndex::default();
            let mut want = Vec::new();
            for segment in 0..1 + next(3) {
                // Small ranges make equal starts common.
                let span = [30, 500, FILE_LEN - 200][next(3) as usize];
                let boundaries: Vec<u64> = (0..1 + next(12)).map(|_| next(span + 100)).collect();
                let mut starts: Vec<u64> = (0..1 + next(60)).map(|_| next(span)).collect();
                if case % 3 != 0 {
                    starts.sort_unstable();
                }
                if case % 3 == 1 {
                    let last = starts.len() - 1;
                    starts.swap(0, last);
                }
                let mut tables = SegmentTables::default();
                let mut left = starts.as_slice();
                while !left.is_empty() {
                    let (table, rest) = left.split_at(1 + next(left.len() as u64) as usize);
                    left = rest;
                    let base = next(1 + table.iter().min().unwrap());
                    let mut entries = Vec::new();
                    for start in table {
                        let flag = next(2) == 1;
                        let end = starts.iter().chain(&boundaries).filter(|at| *at > start);
                        want.push(ChunkRef {
                            segment: segment as usize,
                            offset: *start,
                            compressed: flag,
                            index: want.len(),
                            stored_len: end.min().unwrap_or(&FILE_LEN) - start,
                        });
                        let entry = (start - base) as u32 | if flag { COMPRESSED } else { 0 };
                        entries.extend_from_slice(&entry.to_le_bytes());
                    }
                    tables.push(base, entries, FILE_LEN, &limits).unwrap();
                }
                unordered += u32::from(tables.unordered);
                let mut budget = IndexBudget::new(&limits);
                index.push_segment(tables.finish(boundaries, FILE_LEN, &mut budget).unwrap());
            }
            for (at, chunk) in want.iter().enumerate() {
                assert_eq!(index.get(at).as_ref(), Some(chunk), "case {case}");
            }
            assert_eq!(index.get(want.len()), None);
        }
        assert!((400..1100).contains(&unordered), "{unordered}");
    }

    #[test]
    fn d139_segment_extensions_follow_the_ewf_naming() {
        assert_eq!(segment_extension(b'E', 1).as_deref(), Some("E01"));
        assert_eq!(segment_extension(b'E', 9).as_deref(), Some("E09"));
        assert_eq!(segment_extension(b'E', 10).as_deref(), Some("E10"));
        assert_eq!(segment_extension(b'E', 99).as_deref(), Some("E99"));
        assert_eq!(segment_extension(b'E', 100).as_deref(), Some("EAA"));
        assert_eq!(segment_extension(b'E', 101).as_deref(), Some("EAB"));
        assert_eq!(segment_extension(b'E', 126).as_deref(), Some("EBA"));
        assert_eq!(segment_extension(b'E', 775).as_deref(), Some("EZZ"));
        assert_eq!(segment_extension(b'E', 776).as_deref(), Some("FAA"));
        assert_eq!(segment_extension(b'E', 14_971).as_deref(), Some("ZZZ"));
        assert_eq!(segment_extension(b'E', 14_972), None);
        assert_eq!(segment_extension(b'e', 100).as_deref(), Some("eaa"));
        assert_eq!(segment_extension(b's', 12).as_deref(), Some("s12"));
        assert_eq!(segment_extension(b'E', 0), None);
    }

    #[test]
    #[allow(clippy::unwrap_used)] // fixture setup in a test
    fn d139_segment_numbers_round_trip_beside_a_first_segment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("case.E01");
        std::fs::write(&path, b"x").unwrap();
        for n in [1u32, 9, 10, 36, 99, 100, 101, 775, 776, 14_971] {
            let ext = segment_extension(b'E', n).unwrap();
            assert_eq!(
                segment_number(&dir.path().join(format!("case.{ext}")), &ext),
                Some((b'E', n, true)),
                "{ext}"
            );
        }
        assert_eq!(segment_number(&path, "E0A"), None);
        assert_eq!(segment_number(&path, "EaA"), None);
        assert_eq!(segment_number(&path, "101"), None);
        // No `.?01` beside it: the extension's own letter starts the set,
        // and the name is not certainly a segment name (D-140).
        let lone = dir.path().join("other.GAB");
        assert_eq!(segment_number(&lone, "GAB"), Some((b'G', 101, false)));
    }

    #[test]
    fn h55_partition_point_matches_linear_boundary_search() {
        // H-55 replaced a linear `find` per chunk with `partition_point` on
        // the sorted section boundaries. Keep the two results identical on
        // seeded boundary/offset sets, including duplicate boundaries.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for case in 0..500 {
            let sections = 1 + usize::try_from(next() % 64).unwrap_or(0);
            let mut boundaries: Vec<u64> = (0..sections).map(|_| next() % 4096).collect();
            boundaries.sort_unstable();
            for _ in 0..128 {
                let offset = next() % 4096;
                let linear = boundaries
                    .iter()
                    .copied()
                    .find(|boundary| *boundary > offset);
                let binary = boundaries
                    .get(boundaries.partition_point(|boundary| *boundary <= offset))
                    .copied();
                assert_eq!(binary, linear, "case {case} offset {offset}");
            }
        }
    }

    /// D-280: the set of reported unreadable chunks is bounded.
    #[test]
    fn d280_reported_chunks_are_bounded() {
        let mut cache = Cache::default();
        let n = MAX_REPORTED_CHUNKS as u64;
        for i in 0..n {
            assert!(cache.first_report(i * 2, 1, None));
        }
        assert!(!cache.first_report(0, 1, None), "a known chunk is a repeat");
        // Past the bound, nothing more is remembered.
        assert!(cache.first_report(n * 4, 1, Some((0, 8))));
        assert!(cache.first_report(n * 4, 1, None));
        assert!(!cache.first_report(n * 4, 1, Some((n * 4, n * 4 + 1))));
        assert_eq!(cache.reported.len(), MAX_REPORTED_CHUNKS);
    }
}
