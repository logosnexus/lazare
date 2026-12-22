//! `$LogFile` reader for `--metadata-history logfile` (D-153).
//!
//! The NTFS log keeps redo and undo images of the `$MFT` changes of recent
//! transactions. Some of them hold a whole file record (creating a record and
//! freeing it) or a whole attribute (creating and deleting one), and the
//! mapping-pair updates hold the runlist bytes before and after a change. A
//! file whose record has since been reused can therefore still have its
//! runlist in the log.
//!
//! This module only parses bytes: [`parse_log`] walks the log pages and keeps
//! the client records that act on `$MFT` records, and [`replay`] rebuilds the
//! record images those operations describe. Every step is bounded; nothing
//! here decides whether a recovered image is believed. That is
//! [`super::history`]'s job, and a result never becomes `verified`.
//!
//! The layout follows ntfs-3g's `logfile.h` and `ntfsrecover` (the
//! `RCRD` page header, the 0x30-byte log record header and the operation
//! codes); the replay follows the byte operations `playlog.c` applies.

use std::collections::{BTreeMap, BTreeSet};

use crate::fs::MetadataStop;

/// Log page multi-sector protection stride (NTFS block size).
const LOG_BLOCK: usize = 512;
/// Size of the log record header that precedes the client data.
const RECORD_HEAD: usize = 0x30;
/// The largest client record accepted (ntfs-3g `MAXRECSIZE`).
const MAX_RECORD: usize = 65_536;
/// The default start of record data in a log page.
const DEFAULT_DATA_OFFSET: usize = 0x40;

/// Operation codes used here (ntfs-3g `enum ACTIONS`).
pub(super) mod op {
    pub const INIT_FILE_RECORD: u16 = 2;
    pub const DEALLOC_FILE_RECORD: u16 = 3;
    pub const CREATE_ATTRIBUTE: u16 = 5;
    pub const DELETE_ATTRIBUTE: u16 = 6;
    pub const UPDATE_RESIDENT: u16 = 7;
    pub const UPDATE_MAPPING_PAIRS: u16 = 9;
    pub const SET_NEW_ATTRIBUTE_SIZES: u16 = 11;
    /// The highest operation code a plausible record may carry.
    pub const LAST: u16 = 38;
}

/// Offset of `allocated_size` in a non-resident attribute header; the
/// `SetNewAttributeSizes` data starts there.
const ATTR_SIZES_OFFSET: usize = 0x28;

/// Geometry the log reader needs from the volume.
#[derive(Debug, Clone, Copy)]
pub(super) struct LogGeometry {
    /// Volume cluster size in bytes.
    pub cluster_size: u64,
    /// `$MFT` record size in bytes.
    pub record_size: u64,
    /// Records in `$MFT`; a computed target beyond it is ignored.
    pub mft_records: u64,
}

/// Bounds for one log parse.
#[derive(Debug, Clone, Copy)]
pub(super) struct LogLimits {
    /// Most `$MFT` operations kept.
    pub max_ops: usize,
    /// Most redo plus undo bytes kept over all operations.
    pub max_op_bytes: usize,
    /// Most record images tracked or emitted by the replay.
    pub max_images: usize,
    /// D-491: most distinct LSNs remembered for de-duplication.
    pub max_seen: usize,
}

/// D-491: memory one remembered LSN costs in the de-duplication set (the key
/// plus its share of a B-tree node), for sizing [`LogLimits::max_seen`].
pub(super) const SEEN_ENTRY_BYTES: usize = 32;

/// D-491: memory a kept operation costs beyond its redo and undo bytes.
const OP_OVERHEAD: usize = std::mem::size_of::<MftOp>() + SEEN_ENTRY_BYTES;

/// One client record that acts on an `$MFT` record.
#[derive(Debug, Clone)]
pub(super) struct MftOp {
    pub lsn: u64,
    pub redo_op: u16,
    pub undo_op: u16,
    pub redo: Vec<u8>,
    pub undo: Vec<u8>,
    pub target_attribute: u16,
    pub record_offset: usize,
    pub attribute_offset: usize,
    /// `$MFT` record number the operation names.
    pub record: u64,
}

/// Counters of one log parse.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct LogStats {
    /// Pages with an `RCRD` signature and valid fixups.
    pub pages: usize,
    /// Pages skipped for a bad signature or fixup.
    pub bad_pages: usize,
    /// Plausible client records read (after LSN de-duplication).
    pub records: usize,
    /// Records kept because they act on `$MFT` records.
    pub mft_ops: usize,
    /// True when an operation or byte bound stopped the collection.
    pub limited: bool,
}

/// The result of [`parse_log`].
#[derive(Debug, Default)]
pub(super) struct LogParse {
    pub ops: Vec<MftOp>,
    pub stats: LogStats,
}

fn le16(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off.checked_add(2)?)
        .and_then(|s| s.try_into().ok())
        .map(u16::from_le_bytes)
}

fn le32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off.checked_add(4)?)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
}

fn le64(b: &[u8], off: usize) -> Option<u64> {
    b.get(off..off.checked_add(8)?)
        .and_then(|s| s.try_into().ok())
        .map(u64::from_le_bytes)
}

fn align8(n: usize) -> Option<usize> {
    n.checked_add(7).map(|v| v & !7)
}

fn pair(b: &[u8], off: usize) -> Option<[u8; 2]> {
    b.get(off..off.checked_add(2)?)?.try_into().ok()
}

/// Apply the 512-byte multi-sector fixups of one log page in place.
fn fixup_page(page: &mut [u8]) -> bool {
    let (Some(usa_off), Some(usa_cnt)) = (le16(page, 4), le16(page, 6)) else {
        return false;
    };
    let (usa_off, usa_cnt) = (usize::from(usa_off), usize::from(usa_cnt));
    let sectors = page.len() / LOG_BLOCK;
    if sectors == 0 || usa_cnt != sectors + 1 {
        return false;
    }
    let Some(usn) = pair(page, usa_off) else {
        return false;
    };
    for i in 0..sectors {
        let end = (i + 1) * LOG_BLOCK;
        let src = usa_off + 2 + i * 2;
        let Some(fix) = pair(page, src) else {
            return false;
        };
        match page.get_mut(end - 2..end) {
            Some(dst) if dst == usn => dst.copy_from_slice(&fix),
            _ => return false,
        }
    }
    true
}

/// Log page size and record-data offset from the restart page at offset 0.
fn restart_geometry(log: &[u8]) -> Option<(usize, usize)> {
    let magic = log.get(0..4)?;
    if magic != b"RSTR" && magic != b"CHKD" {
        return None;
    }
    let page = usize::try_from(le32(log, 0x14)?).ok()?;
    if !(LOG_BLOCK..=65_536).contains(&page) || !page.is_power_of_two() {
        return None;
    }
    let mut first = log.get(..page)?.to_vec();
    let mut data_offset = DEFAULT_DATA_OFFSET;
    if fixup_page(&mut first) {
        let area = usize::from(le16(&first, 0x18)?);
        if let Some(offset) = le16(&first, area.checked_add(0x26)?) {
            let offset = usize::from(offset);
            if (0x28..page.saturating_sub(RECORD_HEAD)).contains(&offset) && offset % 8 == 0 {
                data_offset = offset;
            }
        }
    }
    Some((page, data_offset))
}

/// The ntfs-3g `likelyop` test for a log record header plus client data.
fn likely(head: &[u8]) -> bool {
    let (Some(lsn), Some(cdl), Some(kind), Some(tx)) = (
        le64(head, 0),
        le32(head, 0x18),
        le32(head, 0x20),
        le32(head, 0x24),
    ) else {
        return false;
    };
    let cdl = cdl as usize;
    if lsn == 0 || !cdl.is_multiple_of(8) || cdl >= MAX_RECORD {
        return false;
    }
    match kind {
        1 => {
            let (Some(redo_op), Some(undo_op), Some(ro), Some(rl), Some(uo), Some(ul)) = (
                le16(head, 0x30),
                le16(head, 0x32),
                le16(head, 0x34),
                le16(head, 0x36),
                le16(head, 0x38),
                le16(head, 0x3A),
            ) else {
                return false;
            };
            tx != 0
                && redo_op < op::LAST
                && undo_op < op::LAST
                && ro % 8 == 0
                && uo % 8 == 0
                && (rl == 0 || ro >= 0x28)
                && (ul == 0 || uo >= 0x28)
        }
        2 => tx == 0 && (cdl == 0x68 || cdl == 0x70),
        _ => false,
    }
}

/// One page of the log after its fixups: a view into the log buffer.
struct Page<'a> {
    data: &'a [u8],
    /// Offset of the last record that starts in this page.
    last_record: usize,
    /// The page's `last_lsn`/`file_offset` field.
    last_lsn: u64,
}

/// D-491: apply the fixups of every record page in place, in the log buffer
/// itself, and return a view per page. The pages used to be copied, which
/// held a second copy of the whole log beside the one read.
fn load_pages<'a>(
    log: &'a mut [u8],
    page_size: usize,
    stats: &mut LogStats,
) -> Vec<Option<Page<'a>>> {
    log.chunks_exact_mut(page_size)
        .skip(2)
        .map(|chunk| {
            if chunk.get(0..4) != Some(b"RCRD") {
                if chunk.iter().any(|&b| b != 0 && b != 0xFF) {
                    stats.bad_pages += 1;
                }
                return None;
            }
            if !fixup_page(chunk) {
                stats.bad_pages += 1;
                return None;
            }
            stats.pages += 1;
            let data: &'a [u8] = chunk;
            Some(Page {
                last_record: usize::from(le16(data, 0x18).unwrap_or(0)),
                last_lsn: le64(data, 8).unwrap_or(0),
                data,
            })
        })
        .collect()
}

/// Read the whole record that starts at `offset` of page `index`, following
/// it into the next pages when it spans them. Returns the record bytes.
fn gather(
    pages: &[Option<Page<'_>>],
    index: usize,
    offset: usize,
    data_offset: usize,
    page_size: usize,
) -> Option<Vec<u8>> {
    let page = pages.get(index)?.as_ref()?;
    let head = page
        .data
        .get(offset..offset.checked_add(RECORD_HEAD + 0x10)?)?;
    let lsn = le64(head, 0)?;
    let total = RECORD_HEAD.checked_add(le32(head, 0x18)? as usize)?;
    if let Some(whole) = page.data.get(offset..offset.checked_add(total)?) {
        return Some(whole.to_vec());
    }
    let mut out = page.data.get(offset..)?.to_vec();
    let per_page = page_size.checked_sub(data_offset)?;
    let mut next = index;
    let mut guard = 0usize;
    while out.len() < total {
        guard += 1;
        if guard > total / per_page.max(1) + 2 {
            return None;
        }
        next = (next + 1) % pages.len().max(1);
        let cont = pages.get(next)?.as_ref()?;
        // A page that ends before this record began belongs to an older pass
        // over the circular log: it cannot hold this record's tail.
        if cont.last_lsn < lsn {
            return None;
        }
        let want = (total - out.len()).min(per_page);
        out.extend_from_slice(cont.data.get(data_offset..data_offset + want)?);
    }
    Some(out)
}

/// `$MFT` record number an operation targets, as ntfs-3g's `inode_number`.
fn target_record(client: &[u8], geom: &LogGeometry) -> Option<u64> {
    let vcn = le64(client, 0x18)?;
    let cluster_index = u64::from(le16(client, 0x14)?);
    let byte = vcn
        .checked_mul(geom.cluster_size)?
        .checked_add(cluster_index.checked_mul(LOG_BLOCK as u64)?)?;
    let record = byte.checked_div(geom.record_size)?;
    (record < geom.mft_records).then_some(record)
}

fn mft_op(record: &[u8], geom: &LogGeometry) -> Option<MftOp> {
    if le32(record, 0x20)? != 1 {
        return None;
    }
    let client = record.get(RECORD_HEAD..)?;
    let redo_op = le16(client, 0)?;
    let undo_op = le16(client, 2)?;
    let wanted = |code: u16| {
        matches!(
            code,
            op::INIT_FILE_RECORD
                | op::DEALLOC_FILE_RECORD
                | op::CREATE_ATTRIBUTE
                | op::DELETE_ATTRIBUTE
                | op::UPDATE_RESIDENT
                | op::UPDATE_MAPPING_PAIRS
                | op::SET_NEW_ATTRIBUTE_SIZES
        )
    };
    if !wanted(redo_op) {
        return None;
    }
    // Operations on file records always carry the LCN of the record's
    // cluster; ntfs-3g reads the data relative to 0x30 then.
    if le16(client, 0x0E)? == 0 {
        return None;
    }
    let data_at = |off: u16, len: u16| -> Option<Vec<u8>> {
        if len == 0 {
            return Some(Vec::new());
        }
        let start = usize::from(off);
        client
            .get(start..start.checked_add(usize::from(len))?)
            .map(<[u8]>::to_vec)
    };
    Some(MftOp {
        lsn: le64(record, 0)?,
        redo_op,
        undo_op,
        redo: data_at(le16(client, 4)?, le16(client, 6)?)?,
        undo: data_at(le16(client, 8)?, le16(client, 0x0A)?)?,
        target_attribute: le16(client, 0x0C)?,
        record_offset: usize::from(le16(client, 0x10)?),
        attribute_offset: usize::from(le16(client, 0x12)?),
        record: target_record(client, geom)?,
    })
}

/// Walk the record pages of a `$LogFile` image and keep the client records
/// that act on `$MFT` records, de-duplicated by LSN and sorted by it.
///
/// The log is circular, so every page is walked from its first record (or
/// from where the previous page's spanning record ends), and a record whose
/// tail would come from an older pass is dropped. Tail-copy pages repeat
/// records; the LSN de-duplication folds them.
pub(super) fn parse_log(
    log: &mut [u8],
    geom: &LogGeometry,
    limits: &LogLimits,
    stop: &MetadataStop<'_>,
) -> LogParse {
    let mut stats = LogStats::default();
    let Some((page_size, data_offset)) = restart_geometry(log) else {
        return LogParse::default();
    };
    if geom.record_size == 0 || geom.cluster_size == 0 {
        return LogParse::default();
    }
    let pages = load_pages(log, page_size, &mut stats);
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    let mut ops: BTreeMap<u64, MftOp> = BTreeMap::new();
    let mut bytes = 0usize;
    // Where the walk resumes after a record that spans pages: the page index
    // and the offset in it at which the next record starts.
    let mut resume: Option<(usize, usize)> = None;
    'pages: for index in 0..pages.len() {
        // D-496: the walk polls the pass's deadline and interrupt per page.
        if stop.reached() {
            stats.limited = true;
            break;
        }
        let Some(page) = pages.get(index).and_then(Option::as_ref) else {
            resume = None;
            continue;
        };
        let mut offset = data_offset;
        if let Some((at, start)) = resume {
            if at > index {
                // This page only holds the middle of a spanning record.
                continue;
            }
            if at == index {
                offset = start;
            }
            resume = None;
        }
        let mut previous_lsn = 0u64;
        while offset.saturating_add(RECORD_HEAD) <= page_size {
            let Some(head) = page.data.get(offset..) else {
                break;
            };
            if !likely(head) {
                break;
            }
            let lsn = le64(head, 0).unwrap_or(0);
            if lsn <= previous_lsn {
                break;
            }
            previous_lsn = lsn;
            let Some(record) = gather(&pages, index, offset, data_offset, page_size) else {
                break;
            };
            // D-491: the de-duplication set is bounded too; once it is full
            // the walk stops and says so. D-602: only at a new LSN; one
            // already seen costs nothing more.
            if seen.len() >= limits.max_seen && !seen.contains(&lsn) {
                stats.limited = true;
                break 'pages;
            }
            if seen.insert(lsn) {
                stats.records += 1;
                if let Some(found) = mft_op(&record, geom) {
                    // D-491: each kept operation costs its bytes plus its own
                    // size and its map node.
                    let size = found
                        .redo
                        .len()
                        .saturating_add(found.undo.len())
                        .saturating_add(OP_OVERHEAD);
                    if ops.len() >= limits.max_ops
                        || bytes.saturating_add(size) > limits.max_op_bytes
                    {
                        stats.limited = true;
                    } else {
                        bytes += size;
                        ops.insert(lsn, found);
                    }
                }
            }
            let Some(end) = offset.checked_add(record.len()).and_then(align8) else {
                break;
            };
            if end > page_size {
                // The record ran into the following page(s): the next record
                // starts after its tail there.
                let per_page = page_size - data_offset;
                let tail = end - page_size;
                let skipped = tail.saturating_sub(1) / per_page;
                let within = tail - skipped * per_page;
                resume = Some((index + skipped + 1, data_offset + within));
                break;
            }
            if page.last_record != 0 && offset >= page.last_record {
                break;
            }
            offset = end;
        }
    }
    stats.mft_ops = ops.len();
    LogParse {
        ops: ops.into_values().collect(),
        stats,
    }
}

/// Where a recovered record image came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageOrigin {
    /// The undo image of a `DeallocateFileRecordSegment`.
    DeallocUndo,
    /// Rebuilt by applying logged changes to a logged image.
    Replayed,
    /// A deleted `$DATA` attribute alone, from a `DeleteAttribute` undo.
    AttributeOnly,
}

impl ImageOrigin {
    pub(super) fn note(self) -> &'static str {
        match self {
            Self::DeallocUndo => "logfile_dealloc_image",
            Self::Replayed => "logfile_replayed_image",
            Self::AttributeOnly => "logfile_attribute_only",
        }
    }
}

/// A file record image rebuilt from the log.
#[derive(Debug, Clone)]
pub(super) struct LoggedImage {
    pub record: u64,
    pub lsn: u64,
    pub origin: ImageOrigin,
    pub image: Vec<u8>,
}

fn put_u32(buf: &mut [u8], off: usize, value: u32) -> Option<()> {
    buf.get_mut(off..off.checked_add(4)?)?
        .copy_from_slice(&value.to_le_bytes());
    Some(())
}

fn write_at(buf: &mut [u8], at: usize, data: &[u8]) -> Option<()> {
    buf.get_mut(at..at.checked_add(data.len())?)?
        .copy_from_slice(data);
    Some(())
}

/// Insert `data` at `at`, shifting the rest of the record right, and grow the
/// record's bytes-in-use (ntfs-3g `insert_resident`).
fn insert_bytes(buf: &mut [u8], at: usize, data: &[u8]) -> Option<()> {
    let used = le32(buf, 0x18)? as usize;
    let new_used = used.checked_add(data.len())?;
    if at > used || new_used > buf.len() {
        return None;
    }
    buf.copy_within(at..used, at + data.len());
    write_at(buf, at, data)?;
    put_u32(buf, 0x18, u32::try_from(new_used).ok()?)
}

/// Remove `len` bytes at `at`, shifting the rest left (ntfs-3g
/// `remove_resident`).
fn remove_bytes(buf: &mut [u8], at: usize, len: usize) -> Option<()> {
    let used = le32(buf, 0x18)? as usize;
    let end = at.checked_add(len)?;
    if end > used || used > buf.len() {
        return None;
    }
    buf.copy_within(end..used, at);
    let new_used = used - len;
    buf.get_mut(new_used..used)?.fill(0);
    put_u32(buf, 0x18, u32::try_from(new_used).ok()?)
}

/// Replace `old_len` bytes at `record_offset + attribute_offset` with `data`,
/// resizing the attribute and the record (ntfs-3g `redo_update_mapping`).
fn replace_mapping(
    buf: &mut [u8],
    record_offset: usize,
    attribute_offset: usize,
    data: &[u8],
    old_len: usize,
) -> Option<()> {
    let used = le32(buf, 0x18)? as usize;
    // D-248: an earlier redo can rewrite the used size; `copy_within` below
    // needs it inside the buffer.
    if used > buf.len() {
        return None;
    }
    let attr_len = le32(buf, record_offset.checked_add(4)?)? as usize;
    if buf.get(record_offset.checked_add(8)?).copied()? == 0 {
        return None;
    }
    let target = record_offset.checked_add(attribute_offset)?;
    let old_end = target.checked_add(old_len)?;
    let resize = data.len() as isize - old_len as isize;
    if resize % 8 != 0 || old_end > used {
        return None;
    }
    let new_used = (used as isize).checked_add(resize)?;
    let new_attr = (attr_len as isize).checked_add(resize)?;
    if new_used < 0 || new_used as usize > buf.len() || new_attr < 0x40 {
        return None;
    }
    buf.copy_within(old_end..used, target + data.len());
    write_at(buf, target, data)?;
    if resize < 0 {
        buf.get_mut(new_used as usize..used)?.fill(0);
    }
    put_u32(buf, record_offset + 4, u32::try_from(new_attr).ok()?)?;
    put_u32(buf, 0x18, u32::try_from(new_used).ok()?)
}

/// Which way an operation is applied to an image.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// Forward in time: apply the redo data.
    Redo,
    /// Backward in time: apply the undo data.
    Undo,
}

/// Apply one attribute-level operation to a record image. Returns `None`
/// when the operation does not fit the image; the image is then no longer
/// trusted by the caller.
fn apply(image: &mut [u8], op_: &MftOp, direction: Direction) -> Option<()> {
    let target = op_.record_offset.checked_add(op_.attribute_offset)?;
    let (data, other) = match direction {
        Direction::Redo => (&op_.redo, &op_.undo),
        Direction::Undo => (&op_.undo, &op_.redo),
    };
    // Undoing a creation removes; undoing a deletion inserts.
    let effective = match (op_.redo_op, direction) {
        (op::CREATE_ATTRIBUTE, Direction::Undo) => op::DELETE_ATTRIBUTE,
        (op::DELETE_ATTRIBUTE, Direction::Undo) => op::CREATE_ATTRIBUTE,
        (code, _) => code,
    };
    match effective {
        op::CREATE_ATTRIBUTE => {
            let inserted = if direction == Direction::Redo {
                data
            } else {
                &op_.undo
            };
            insert_bytes(image, target, inserted)
        }
        op::DELETE_ATTRIBUTE => {
            let removed = if direction == Direction::Redo {
                op_.undo.len()
            } else {
                op_.redo.len()
            };
            let len = if removed == 0 {
                le32(image, target.checked_add(4)?)? as usize
            } else {
                removed
            };
            remove_bytes(image, target, len)
        }
        op::UPDATE_MAPPING_PAIRS => replace_mapping(
            image,
            op_.record_offset,
            op_.attribute_offset,
            data,
            other.len(),
        ),
        op::SET_NEW_ATTRIBUTE_SIZES => {
            write_at(image, target.checked_add(ATTR_SIZES_OFFSET)?, data)
        }
        op::UPDATE_RESIDENT if data.len() == other.len() => write_at(image, target, data),
        _ => Some(()),
    }
}

fn looks_like_record(image: &[u8], record: u64) -> bool {
    if image.get(0..4) != Some(b"FILE") {
        return false;
    }
    let Some(used) = le32(image, 0x18) else {
        return false;
    };
    let first = le16(image, 0x14).map_or(0, usize::from);
    // NTFS 3.1 records carry their own number at 0x2C; older ones do not.
    let numbered = le32(image, 0x2C).is_none_or(|n| u64::from(n) == record || n == 0);
    (used as usize) <= image.len() && first >= 0x30 && first < used as usize && numbered
}

/// How much of the unnamed `$DATA` of `image` its runlist covers, used to
/// keep the most complete version of a record over its lifetime. Zero when
/// there is no non-resident unnamed `$DATA`.
fn data_coverage(image: &[u8], cluster_size: u64) -> u64 {
    let Some(first) = le16(image, 0x14).map(usize::from) else {
        return 0;
    };
    let mut pos = first;
    let mut guard = 0;
    while let (Some(kind), Some(len)) = (le32(image, pos), le32(image, pos + 4)) {
        guard += 1;
        if kind == 0xFFFF_FFFF || len < 0x18 || guard > 64 {
            return 0;
        }
        let named = image.get(pos + 9).copied().unwrap_or(1) != 0;
        let non_resident = image.get(pos + 8).copied().unwrap_or(0) != 0;
        if kind == 0x80 && !named && non_resident {
            let size = le64(image, pos + 0x30).unwrap_or(0);
            let run_off = le16(image, pos + 0x20).map_or(0, usize::from);
            let end = pos + len as usize;
            let runs = image.get(pos + run_off..end).unwrap_or(&[]);
            let clusters = super::parse_runlist(runs).map_or(0, |runs| {
                runs.iter()
                    .fold(0u64, |acc, r| acc.saturating_add(r.clusters))
            });
            return size.min(clusters.saturating_mul(cluster_size));
        }
        pos += len as usize;
    }
    0
}

/// The life of one record version while replaying.
struct Tracked {
    image: Vec<u8>,
    best: Option<Vec<u8>>,
    best_coverage: u64,
    lsn: u64,
}

impl Tracked {
    fn consider(&mut self, cluster_size: u64) {
        let coverage = data_coverage(&self.image, cluster_size);
        if coverage > self.best_coverage {
            self.best_coverage = coverage;
            self.best = Some(self.image.clone());
        }
    }
}

fn fresh_image(record_size: usize, at: usize, data: &[u8]) -> Option<Vec<u8>> {
    let mut image = vec![0u8; record_size];
    write_at(&mut image, at, data)?;
    Some(image)
}

/// A deleted attribute alone, framed as a one-attribute record so the record
/// parser can read it. The sequence number is unknown (zero).
fn attribute_frame(attribute: &[u8], record_size: usize) -> Option<Vec<u8>> {
    const FIRST: usize = 0x38;
    let end = FIRST.checked_add(attribute.len())?;
    if end.checked_add(8)? > record_size {
        return None;
    }
    let mut image = vec![0u8; record_size];
    write_at(&mut image, 0, b"FILE")?;
    write_at(&mut image, 0x14, &(FIRST as u16).to_le_bytes())?;
    put_u32(&mut image, 0x18, u32::try_from(end + 8).ok()?)?;
    write_at(&mut image, FIRST, attribute)?;
    put_u32(&mut image, end, 0xFFFF_FFFF)?;
    Some(image)
}

fn is_unnamed_nonresident_data(attribute: &[u8]) -> bool {
    le32(attribute, 0) == Some(0x80)
        && attribute.get(8).copied() == Some(1)
        && attribute.get(9).copied() == Some(0)
}

/// A `DeallocateFileRecordSegment` whose undo (an
/// `InitializeFileRecordSegment`) carries the record as it was before it was
/// freed.
fn is_dealloc_image(o: &MftOp) -> bool {
    o.redo_op == op::DEALLOC_FILE_RECORD
        && o.undo_op == op::INIT_FILE_RECORD
        && looks_like_record(&o.undo, o.record)
}

/// Rebuild the record images the operations describe.
///
/// Forward: a logged `InitializeFileRecordSegment` image is followed through
/// the later operations on the same record. Backward: a logged
/// `DeallocateFileRecordSegment` undo image is taken back through the
/// earlier ones with their undo data, which restores mapping pairs that were
/// truncated before the record was freed. In both directions the version
/// whose runlist covers the most of `$DATA` is kept. A deleted unnamed
/// `$DATA` attribute with no record image around it is kept on its own.
pub(super) fn replay(ops: &[MftOp], geom: &LogGeometry, limits: &LogLimits) -> Vec<LoggedImage> {
    let Ok(record_size) = usize::try_from(geom.record_size) else {
        return Vec::new();
    };
    // Only operations whose target attribute is the one a full record image
    // was logged against are trusted to address `$MFT`.
    let mft_targets: BTreeSet<u16> = ops
        .iter()
        .filter(|o| {
            (o.redo_op == op::INIT_FILE_RECORD && looks_like_record(&o.redo, o.record))
                || is_dealloc_image(o)
        })
        .map(|o| o.target_attribute)
        .collect();
    let trusted: Vec<&MftOp> = ops
        .iter()
        .filter(|o| mft_targets.contains(&o.target_attribute))
        .collect();
    let mut out = Images {
        list: Vec::new(),
        max: limits.max_images,
    };
    replay_forward(&trusted, geom, record_size, &mut out);
    replay_backward(&trusted, geom, record_size, &mut out);
    out.list
}

/// Replay output, bounded by `LogLimits::max_images`.
struct Images {
    list: Vec<LoggedImage>,
    max: usize,
}

impl Images {
    fn emit(&mut self, image: LoggedImage) {
        if self.list.len() < self.max {
            self.list.push(image);
        }
    }

    /// Emit the most complete version a tracked image reached, if any.
    fn flush(&mut self, record: u64, tracked: Tracked) {
        if let Some(best) = tracked.best {
            self.emit(LoggedImage {
                record,
                lsn: tracked.lsn,
                origin: ImageOrigin::Replayed,
                image: best,
            });
        }
    }
}

/// Follow each logged record image forward through the later operations.
fn replay_forward(trusted: &[&MftOp], geom: &LogGeometry, record_size: usize, out: &mut Images) {
    let mut live: BTreeMap<u64, Tracked> = BTreeMap::new();
    for o in trusted {
        let target = o.record_offset.saturating_add(o.attribute_offset);
        match o.redo_op {
            op::INIT_FILE_RECORD => {
                if let Some(old) = live.remove(&o.record) {
                    out.flush(o.record, old);
                }
                if live.len() >= out.max {
                    continue;
                }
                if let Some(image) = fresh_image(record_size, target, &o.redo)
                    .filter(|image| looks_like_record(image, o.record))
                {
                    let mut tracked = Tracked {
                        image,
                        best: None,
                        best_coverage: 0,
                        lsn: o.lsn,
                    };
                    tracked.consider(geom.cluster_size);
                    live.insert(o.record, tracked);
                }
            }
            op::DEALLOC_FILE_RECORD => {
                if let Some(old) = live.remove(&o.record) {
                    out.flush(o.record, old);
                }
                if let Some(image) = fresh_image(record_size, target, &o.undo)
                    .filter(|image| looks_like_record(image, o.record))
                {
                    out.emit(LoggedImage {
                        record: o.record,
                        lsn: o.lsn,
                        origin: ImageOrigin::DeallocUndo,
                        image,
                    });
                }
            }
            _ => {
                if let Some(tracked) = live.get_mut(&o.record) {
                    if apply(&mut tracked.image, o, Direction::Redo).is_some() {
                        tracked.lsn = o.lsn;
                        tracked.consider(geom.cluster_size);
                    } else if let Some(old) = live.remove(&o.record) {
                        out.flush(o.record, old);
                    }
                } else if o.redo_op == op::DELETE_ATTRIBUTE && is_unnamed_nonresident_data(&o.undo)
                {
                    if let Some(image) = attribute_frame(&o.undo, record_size) {
                        out.emit(LoggedImage {
                            record: o.record,
                            lsn: o.lsn,
                            origin: ImageOrigin::AttributeOnly,
                            image,
                        });
                    }
                }
            }
        }
    }
    for (record, tracked) in live {
        out.flush(record, tracked);
    }
}

/// Take each deallocation image back through the earlier operations on its
/// record with their undo data.
fn replay_backward(trusted: &[&MftOp], geom: &LogGeometry, record_size: usize, out: &mut Images) {
    // D-286: each record's operations, by position, so a deallocation walks
    // back through its own record's history only, not through every
    // operation before it.
    let mut by_record: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for (at, o) in trusted.iter().enumerate() {
        by_record.entry(o.record).or_default().push(at);
    }
    for (at, start) in trusted.iter().enumerate() {
        if !is_dealloc_image(start) {
            continue;
        }
        let target = start.record_offset.saturating_add(start.attribute_offset);
        let Some(image) = fresh_image(record_size, target, &start.undo) else {
            continue;
        };
        let mut tracked = Tracked {
            image,
            best: None,
            best_coverage: 0,
            lsn: start.lsn,
        };
        tracked.consider(geom.cluster_size);
        let initial = tracked.best_coverage;
        let earlier = by_record
            .get(&start.record)
            .and_then(|list| list.get(..list.partition_point(|&i| i < at)))
            .unwrap_or(&[]);
        for o in earlier.iter().rev().filter_map(|&i| trusted.get(i)) {
            if matches!(o.redo_op, op::INIT_FILE_RECORD | op::DEALLOC_FILE_RECORD) {
                break;
            }
            if apply(&mut tracked.image, o, Direction::Undo).is_none() {
                break;
            }
            tracked.consider(geom.cluster_size);
        }
        if tracked.best_coverage > initial {
            out.flush(start.record, tracked);
        }
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "logfile_tests.rs"]
mod tests;
