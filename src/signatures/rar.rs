//! RAR archives, format 4 (RAR 1.5 to 4.x) and format 5 — D-142.
//!
//! A candidate starts at the RAR marker (`Rar!\x1a\x07\x00` or
//! `Rar!\x1a\x07\x01\x00`). The analyzer walks the archive's blocks by their
//! sizes and checks every block header against its header CRC (for the
//! RAR 2.x comment layouts, the part of the header that CRC covers), so the
//! walk stops at the first damaged or foreign byte. The archive is complete when
//! the walk reaches the end-of-archive block.
//!
//! Lazare does not decompress RAR data. Decode validation therefore checks
//! the CRC32 of every file stored without compression; an archive whose
//! files are all stored and match is `verified`, one with compressed,
//! encrypted or split files stays `structural`. Archives whose headers are
//! encrypted cannot be walked and are not carved.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{
    Analysis, Need, Validation, ValidationCheck, ValidationDetail, ValidationLimits, WorkExhausted,
    WorkMeter,
};

const MARK4: &[u8] = b"Rar!\x1a\x07\x00";
const MARK5: &[u8] = b"Rar!\x1a\x07\x01\x00";

/// Largest block header Lazare accepts (RAR 5 caps headers at 2 MiB).
const MAX_HEADER: usize = 2 << 20;
const MAX_BLOCKS: usize = 1 << 20;
const MAX_NAME: usize = 4096;

// RAR 4 block types and flags.
const B4_MAIN: u8 = 0x73;
const B4_FILE: u8 = 0x74;
const B4_SUB: u8 = 0x7a;
const B4_END: u8 = 0x7b;
const B4_COMMENT: u8 = 0x75;
const F4_LONG: u16 = 0x8000;
const MAIN4_VOLUME: u16 = 0x0001;
const MAIN4_SOLID: u16 = 0x0008;
const MAIN4_PASSWORD: u16 = 0x0080;
const MAIN4_ENCRYPTVER: u16 = 0x0200;
const FILE4_SPLIT: u16 = 0x0003;
const FILE4_PASSWORD: u16 = 0x0004;
const FILE4_COMMENT: u16 = 0x0008;
const FILE4_LARGE: u16 = 0x0100;
const FILE4_SALT: u16 = 0x0400;
const FILE4_DIR: u16 = 0x00e0;
const END4_NEXT_VOLUME: u16 = 0x0001;

// RAR 5 header types and flags.
const B5_MAIN: u64 = 1;
const B5_FILE: u64 = 2;
const B5_CRYPT: u64 = 4;
const B5_END: u64 = 5;
const H5_EXTRA: u64 = 0x01;
const H5_DATA: u64 = 0x02;
const H5_SPLIT: u64 = 0x18;
const MAIN5_VOLUME: u64 = 0x01;
const MAIN5_SOLID: u64 = 0x04;
const FILE5_DIR: u64 = 0x01;
const FILE5_MTIME: u64 = 0x02;
const FILE5_CRC: u64 = 0x04;
const END5_NEXT_VOLUME: u64 = 0x01;

fn le16(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(<[u8; 2]>::try_from(bytes).ok()?))
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(<[u8; 4]>::try_from(bytes).ok()?))
}

/// A RAR 5 variable-length integer: `(value, bytes used)`.
fn vint(data: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..10 {
        let byte = *data.get(at.checked_add(i)?)?;
        // D-764 (review N7): the tenth byte holds only bit 63. Anything more,
        // or a continuation bit, overflows 64 bits and is refused rather
        // than truncated to a smaller value.
        if i == 9 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

fn charge(work: Option<&WorkMeter>, bytes: usize) -> Result<(), WorkExhausted> {
    match work {
        Some(meter) => meter.charge_len(bytes),
        None => Ok(()),
    }
}

fn crc(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

/// D-152: the marker bytes of a plain end-of-archive block, which B-06
/// searches for to find where a split archive ends: RAR 4 `7B 00 40 07 00`
/// after a CRC-16, RAR 5 `03 05 <header flags> 00` after a CRC-32. Blocks
/// with a volume number, an archive CRC or other extras have other sizes and
/// are not searched for.
pub(crate) const END_NEEDLES: [&[u8]; 3] = [
    &[B4_END, 0x00, 0x40, 0x07, 0x00],
    &[0x03, 0x05, 0x00, 0x00],
    &[0x03, 0x05, 0x04, 0x00],
];

/// D-152: how many header CRC bytes precede an end marker: two in RAR 4,
/// four in RAR 5.
pub(crate) fn end_lead(needle: &[u8]) -> usize {
    if needle.first() == Some(&B4_END) {
        2
    } else {
        4
    }
}

/// D-152: whether `block`, header CRC included, is a plain end-of-archive
/// block (seven bytes in RAR 4, eight in RAR 5) whose header CRC is right. A
/// match is a 16 or 32 bit checksum on top of the marker, so random data
/// almost never passes; the stitched archive is checked again by the
/// analyzer.
pub(crate) fn is_end_block(block: &[u8]) -> bool {
    match block.len() {
        7 => block
            .get(2..)
            .is_some_and(|rest| le16(block, 0) == Some((crc(rest) & 0xffff) as u16)),
        8 => block
            .get(4..)
            .is_some_and(|rest| le32(block, 0) == Some(crc(rest))),
        _ => false,
    }
}

/// One archived file.
#[derive(Debug, Clone)]
struct Entry {
    name: String,
    /// The RAR version needed to extract the file (RAR 4 headers only).
    version: Option<u8>,
    data_start: usize,
    data_len: u64,
    crc: Option<u32>,
    stored: bool,
    encrypted: bool,
    split: bool,
    dir: bool,
}

impl Entry {
    /// Whether Lazare can check this entry's content (stored, plain,
    /// whole, with a CRC32).
    fn checkable(&self) -> bool {
        self.stored && !self.encrypted && !self.split && self.crc.is_some()
    }
}

/// Why the block walk stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stop {
    /// The end-of-archive block was reached.
    End,
    /// A RAR 2.x archive (which has no end-of-archive block) ends where its
    /// blocks stop.
    Implied,
    /// A block runs past the end of the read limit.
    Cut,
    /// The bytes after the last good block are not a valid block.
    Damaged(String),
}

#[derive(Debug)]
struct Walk {
    format: u8,
    entries: Vec<Entry>,
    end: usize,
    stop: Stop,
    solid: bool,
    volume: bool,
    next_volume: bool,
}

enum Outcome {
    Walk(Walk),
    More,
    Reject(String),
}

/// One step of the block walk.
enum Step {
    Block {
        end: usize,
        entry: Option<Entry>,
        last: bool,
    },
    /// The header or its data continues past the buffer.
    Short,
    Bad(String),
    /// D-765: the next bytes are not a block at all (an unknown block type),
    /// as when other data follows an archive that has no end block.
    Foreign(String),
}

/// The archive's format from the marker at the candidate start: `Some(None)`
/// while the buffer is too short to tell.
fn format_of(data: &[u8]) -> Option<Option<u8>> {
    if data.starts_with(MARK4) {
        Some(Some(4))
    } else if data.starts_with(MARK5) {
        Some(Some(5))
    } else if MARK4.starts_with(data) || MARK5.starts_with(data) {
        Some(None)
    } else {
        None
    }
}

fn header4_crc_ok(header: &[u8], kind: u8, flags: u16) -> bool {
    let stored = le16(header, 0).unwrap_or(0);
    let check = |end: usize| {
        header
            .get(2..end)
            .is_some_and(|bytes| (crc(bytes) & 0xffff) as u16 == stored)
    };
    match kind {
        // Old archives keep comments inside the main header, outside its CRC.
        B4_MAIN => {
            let base = if flags & MAIN4_ENCRYPTVER != 0 {
                14
            } else {
                13
            };
            check(header.len()) || check(base)
        }
        // D-232: a RAR 2.x file comment follows the parsed fields and is
        // outside the CRC, which then covers the header up to the name (and
        // the salt, when there is one). The covered prefix is still checked.
        B4_FILE if flags & FILE4_COMMENT != 0 => {
            check(header.len())
                || file4_name_end(header, flags).is_some_and(|end| {
                    check(end) || (flags & FILE4_SALT != 0 && check(end.saturating_add(8)))
                })
        }
        B4_FILE | B4_SUB | B4_END => check(header.len()),
        // D-232: an old comment block's CRC may cover only its 13-byte fixed
        // part; every other auxiliary block (authenticity, old subblock,
        // recovery, signature) is checked over its whole header.
        B4_COMMENT => check(header.len()) || check(13),
        _ => check(header.len()),
    }
}

/// Where the name of a RAR 4 file header ends.
fn file4_name_end(header: &[u8], flags: u16) -> Option<usize> {
    let name_len = usize::from(le16(header, 26)?);
    let name_at: usize = if flags & FILE4_LARGE != 0 { 40 } else { 32 };
    let end = name_at.checked_add(name_len)?;
    (end <= header.len()).then_some(end)
}

fn file4(header: &[u8], flags: u16, data_start: usize) -> Option<Entry> {
    let low_pack = le32(header, 7)?;
    let crc_value = le32(header, 16)?;
    let version = *header.get(24)?;
    let method = *header.get(25)?;
    let name_len = usize::from(le16(header, 26)?);
    let (high_pack, name_at): (u32, usize) = if flags & FILE4_LARGE != 0 {
        (le32(header, 32)?, 40)
    } else {
        (0, 32)
    };
    let name = header.get(name_at..name_at.checked_add(name_len)?)?;
    let name_end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    Some(Entry {
        name: String::from_utf8_lossy(name.get(..name_end).unwrap_or(name)).into_owned(),
        version: Some(version),
        data_start,
        data_len: (u64::from(high_pack) << 32) | u64::from(low_pack),
        crc: Some(crc_value),
        stored: method == 0x30,
        encrypted: flags & FILE4_PASSWORD != 0,
        split: flags & FILE4_SPLIT != 0,
        dir: flags & FILE4_DIR == FILE4_DIR,
    })
}

/// A RAR 4 block type Lazare walks (the marker type 0x72 is not a block).
fn known4_kind(kind: u8) -> bool {
    (0x73..=0x7b).contains(&kind)
}

/// D-765: whether the bytes left after a block, too few for a header, can
/// not be the start of one: none at all, zero fill, or a RAR 4 type byte
/// that names no block.
fn short_tail_is_foreign(format: u8, rest: &[u8]) -> bool {
    rest.iter().all(|&b| b == 0)
        || (format == 4 && rest.get(2).is_some_and(|&kind| !known4_kind(kind)))
}

fn step4(data: &[u8], pos: usize, walk: &mut Walk) -> Step {
    let Some(base) = data.get(pos..pos.saturating_add(7)) else {
        return Step::Short;
    };
    let kind = base.get(2).copied().unwrap_or(0);
    let flags = le16(base, 3).unwrap_or(0);
    let size = usize::from(le16(base, 5).unwrap_or(0));
    if !known4_kind(kind) {
        return Step::Foreign(format!("unknown RAR block type {kind:#04x}"));
    }
    let need_add = flags & F4_LONG != 0 || kind == B4_FILE || kind == B4_SUB;
    if size < if need_add { 11 } else { 7 } {
        return Step::Bad(format!("RAR block header size {size} is too small"));
    }
    if kind == B4_FILE && size < 32 {
        return Step::Bad("RAR file header is too small".into());
    }
    let Some(header) = data.get(pos..pos + size) else {
        return Step::Short;
    };
    if !header4_crc_ok(header, kind, flags) {
        return Step::Bad(format!("RAR block header CRC fails at byte {pos}"));
    }
    let mut add = if need_add {
        u64::from(le32(header, 7).unwrap_or(0))
    } else {
        0
    };
    let data_start = pos + size;
    let mut entry = None;
    match kind {
        B4_MAIN => {
            walk.volume = flags & MAIN4_VOLUME != 0;
            walk.solid = flags & MAIN4_SOLID != 0;
        }
        B4_FILE => match file4(header, flags, data_start) {
            Some(found) if found.name.len() <= MAX_NAME => {
                add = found.data_len;
                entry = Some(found);
            }
            _ => return Step::Bad("RAR file header is malformed".into()),
        },
        B4_END => walk.next_volume = flags & END4_NEXT_VOLUME != 0,
        _ => {}
    }
    let Some(end) = usize::try_from(add)
        .ok()
        .and_then(|add| data_start.checked_add(add))
    else {
        return Step::Short;
    };
    if end > data.len() {
        return Step::Short;
    }
    Step::Block {
        end,
        entry,
        last: kind == B4_END,
    }
}

/// The fields of a RAR 5 block header.
struct Header5 {
    kind: u64,
    flags: u64,
    /// Where the type-specific fields start.
    body: usize,
    /// Where the header's extra area starts and ends.
    extra: (usize, usize),
    data_len: u64,
    end: usize,
}

fn header5(data: &[u8], pos: usize) -> Result<Option<Header5>, String> {
    let Some(stored) = le32(data, pos) else {
        return Ok(None);
    };
    let Some((size, size_len)) = vint(data, pos + 4) else {
        return if data.len() < pos + 14 {
            Ok(None)
        } else {
            Err("RAR 5 header size is malformed".into())
        };
    };
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    if !(2..=MAX_HEADER).contains(&size) {
        return Err(format!("RAR 5 header size {size} is implausible"));
    }
    let start = pos + 4 + size_len;
    let end = start + size;
    let Some(header) = data.get(pos + 4..end) else {
        return Ok(None);
    };
    if crc(header) != stored {
        return Err(format!("RAR block header CRC fails at byte {pos}"));
    }
    let field = |at: usize| vint(data, at).filter(|&(_, len)| at + len <= end);
    let malformed = || "RAR 5 header fields are malformed".to_string();
    let (kind, n) = field(start).ok_or_else(malformed)?;
    let (flags, m) = field(start + n).ok_or_else(malformed)?;
    let mut at = start + n + m;
    let mut extra_len = 0;
    if flags & H5_EXTRA != 0 {
        let (value, len) = field(at).ok_or_else(malformed)?;
        extra_len = usize::try_from(value).unwrap_or(usize::MAX);
        at += len;
    }
    let mut data_len = 0;
    if flags & H5_DATA != 0 {
        let (value, len) = field(at).ok_or_else(malformed)?;
        data_len = value;
        at += len;
    }
    if extra_len > end - at {
        return Err(malformed());
    }
    Ok(Some(Header5 {
        kind,
        flags,
        body: at,
        extra: (end - extra_len, end),
        data_len,
        end,
    }))
}

/// Whether a RAR 5 extra area holds a file encryption record.
fn encrypted5(data: &[u8], (mut at, end): (usize, usize)) -> bool {
    while at < end {
        let Some((size, n)) = vint(data, at) else {
            return false;
        };
        let Some((kind, _)) = vint(data, at + n) else {
            return false;
        };
        if kind == 1 {
            return true;
        }
        let Some(next) = usize::try_from(size)
            .ok()
            .and_then(|size| (at + n).checked_add(size))
        else {
            return false;
        };
        if next <= at {
            return false;
        }
        at = next;
    }
    false
}

fn file5(data: &[u8], h: &Header5, data_start: usize) -> Option<Entry> {
    let field = |at: usize| vint(data, at).filter(|&(_, len)| at + len <= h.extra.0);
    let (file_flags, a) = field(h.body)?;
    let (_unpacked, b) = field(h.body + a)?;
    let (_attributes, c) = field(h.body + a + b)?;
    let mut at = h.body + a + b + c;
    if file_flags & FILE5_MTIME != 0 {
        at += 4;
    }
    let crc_value = if file_flags & FILE5_CRC != 0 {
        let value = le32(data, at)?;
        at += 4;
        Some(value)
    } else {
        None
    };
    let (compression, d) = field(at)?;
    let (_host, e) = field(at + d)?;
    let (name_len, f) = field(at + d + e)?;
    let name_at = at + d + e + f;
    let name_len = usize::try_from(name_len).ok().filter(|&n| n <= MAX_NAME)?;
    let name = data.get(name_at..name_at + name_len)?;
    if name_at + name_len > h.extra.0 {
        return None;
    }
    Some(Entry {
        name: String::from_utf8_lossy(name).into_owned(),
        version: None,
        data_start,
        data_len: h.data_len,
        crc: crc_value,
        stored: (compression >> 7) & 7 == 0,
        encrypted: encrypted5(data, h.extra),
        split: h.flags & H5_SPLIT != 0,
        dir: file_flags & FILE5_DIR != 0,
    })
}

fn step5(data: &[u8], pos: usize, walk: &mut Walk) -> Step {
    let h = match header5(data, pos) {
        Ok(Some(h)) => h,
        Ok(None) => return Step::Short,
        Err(reason) => return Step::Bad(reason),
    };
    if !(B5_MAIN..=B5_END).contains(&h.kind) {
        return Step::Bad(format!("unknown RAR 5 header type {}", h.kind));
    }
    let mut entry = None;
    match h.kind {
        B5_MAIN => {
            let flags = vint(data, h.body).map_or(0, |(v, _)| v);
            walk.volume = flags & MAIN5_VOLUME != 0;
            walk.solid = flags & MAIN5_SOLID != 0;
        }
        B5_FILE => match file5(data, &h, h.end) {
            Some(found) => entry = Some(found),
            None => return Step::Bad("RAR 5 file header is malformed".into()),
        },
        B5_END => {
            let flags = vint(data, h.body).map_or(0, |(v, _)| v);
            walk.next_volume = flags & END5_NEXT_VOLUME != 0;
        }
        B5_CRYPT => return Step::Bad("RAR 5 encryption header after the main header".into()),
        _ => {}
    }
    let Some(end) = usize::try_from(h.data_len)
        .ok()
        .and_then(|len| h.end.checked_add(len))
    else {
        return Step::Short;
    };
    if end > data.len() {
        return Step::Short;
    }
    Step::Block {
        end,
        entry,
        last: h.kind == B5_END,
    }
}

/// The first block after the marker must be the main header.
fn first_block(data: &[u8], format: u8, pos: usize) -> Result<bool, String> {
    if format == 4 {
        let Some(base) = data.get(pos..pos + 7) else {
            return Ok(false);
        };
        if base.get(2) != Some(&B4_MAIN) {
            return Err("RAR marker is not followed by a main header".into());
        }
        if le16(base, 3).unwrap_or(0) & MAIN4_PASSWORD != 0 {
            return Err("RAR archive headers are encrypted; it cannot be walked".into());
        }
        return Ok(true);
    }
    match header5(data, pos) {
        Ok(Some(h)) if h.kind == B5_CRYPT => {
            Err("RAR 5 archive headers are encrypted; it cannot be walked".into())
        }
        Ok(Some(h)) if h.kind == B5_MAIN => Ok(true),
        Ok(Some(_)) => Err("RAR marker is not followed by a main header".into()),
        Ok(None) => Ok(false),
        Err(reason) => Err(reason),
    }
}

fn walk(data: &[u8], at_limit: bool, work: Option<&WorkMeter>) -> Result<Outcome, WorkExhausted> {
    let format = match format_of(data) {
        Some(Some(format)) => format,
        Some(None) if !at_limit => return Ok(Outcome::More),
        Some(None) | None => return Ok(Outcome::Reject("no RAR marker".into())),
    };
    let mut pos = if format == 4 {
        MARK4.len()
    } else {
        MARK5.len()
    };
    match first_block(data, format, pos) {
        Ok(true) => {}
        Ok(false) if !at_limit => return Ok(Outcome::More),
        Ok(false) => return Ok(Outcome::Reject("RAR main header is cut".into())),
        Err(reason) => return Ok(Outcome::Reject(reason)),
    }
    let mut walk = Walk {
        format,
        entries: Vec::new(),
        end: pos,
        stop: Stop::Cut,
        solid: false,
        volume: false,
        next_volume: false,
    };
    // D-765: whether the walk stopped where the next bytes cannot be a block.
    let mut clean_stop = false;
    for _ in 0..MAX_BLOCKS {
        charge(work, 32)?;
        let step = if format == 4 {
            step4(data, pos, &mut walk)
        } else {
            step5(data, pos, &mut walk)
        };
        match step {
            Step::Block { end, entry, last } => {
                if let Some(entry) = entry {
                    walk.entries.push(entry);
                }
                pos = end;
                if last {
                    walk.stop = Stop::End;
                    break;
                }
            }
            // Only a longer read can tell a cut block from what follows
            // (H-47).
            Step::Short if !at_limit => return Ok(Outcome::More),
            Step::Short => {
                // Fewer bytes than a block header left: nothing to keep.
                let header = if format == 4 { 7 } else { 6 };
                let rest = data.get(pos..).unwrap_or_default();
                walk.stop = if rest.len() < header {
                    clean_stop = short_tail_is_foreign(format, rest);
                    Stop::Damaged("the archive stops before its end-of-archive block".into())
                } else {
                    Stop::Cut
                };
                break;
            }
            Step::Bad(reason) => {
                walk.stop = Stop::Damaged(reason);
                break;
            }
            Step::Foreign(reason) => {
                clean_stop = true;
                walk.stop = Stop::Damaged(reason);
                break;
            }
        }
    }
    // RAR before 2.9 writes no end-of-archive block (D-142): when every file
    // needs at most RAR 2.0 to extract, a clean stop at a block boundary is
    // the end of the archive. D-765 (review N9): clean means nothing follows
    // or the next bytes are not a block; a header that fails its CRC or a
    // cut inside the next header is damage, not an end.
    let old = walk
        .entries
        .iter()
        .all(|e| e.version.is_some_and(|v| v < 29));
    if old && clean_stop && matches!(walk.stop, Stop::Damaged(_)) {
        walk.stop = Stop::Implied;
    }
    walk.end = if walk.stop == Stop::Cut {
        data.len()
    } else {
        pos
    };
    if walk.entries.is_empty() {
        return Ok(Outcome::Reject(match walk.stop {
            Stop::End | Stop::Implied => "RAR archive holds no files".into(),
            Stop::Cut => "RAR archive is cut before its first file".into(),
            Stop::Damaged(reason) => reason,
        }));
    }
    Ok(Outcome::Walk(walk))
}

fn summary(walk: &Walk) -> Vec<String> {
    let files = walk.entries.iter().filter(|e| !e.dir).count();
    let stored = walk.entries.iter().filter(|e| !e.dir && e.stored).count();
    let mut head = format!(
        "RAR {} archive, {files} file{} ({stored} stored)",
        walk.format,
        if files == 1 { "" } else { "s" }
    );
    if walk.solid {
        head.push_str(", solid");
    }
    if walk.volume {
        head.push_str(", one volume of a multi-volume set");
    }
    let mut notes = vec![head];
    if let Some(first) = walk.entries.first() {
        notes.push(format!("first entry {}", first.name));
    }
    let encrypted = walk.entries.iter().filter(|e| e.encrypted).count();
    if encrypted > 0 {
        notes.push(format!(
            "{encrypted} encrypted entr{}: content not checked",
            if encrypted == 1 { "y" } else { "ies" }
        ));
    }
    notes
}

/// Structural analysis of a RAR candidate.
pub(crate) fn analyze(data: &[u8], at_limit: bool, work: Option<&WorkMeter>) -> Need {
    let walk = match walk(data, at_limit, work) {
        Ok(Outcome::Walk(walk)) => walk,
        Ok(Outcome::More) => return Need::More,
        Ok(Outcome::Reject(reason)) => return Need::Reject(reason),
        Err(WorkExhausted) => return Need::WorkLimit,
    };
    let mut notes = summary(&walk);
    let mut checks = Vec::new();
    let (complete, score) = match &walk.stop {
        Stop::End => (true, 100),
        Stop::Implied => {
            notes.push(
                "RAR 2.x archive: no end-of-archive block; it ends after its last block".into(),
            );
            (true, 100)
        }
        Stop::Cut => {
            notes.push("the last block runs past the end of the carve".into());
            (false, 50)
        }
        Stop::Damaged(reason) => {
            notes.push(format!("no end-of-archive block: {reason}"));
            checks.push(ValidationCheck::new(
                "rar_blocks",
                Some(false),
                reason.clone(),
            ));
            (false, 50)
        }
    };
    if walk.next_volume {
        notes.push("the archive continues in a next volume".into());
    }
    Need::Analyzed(Analysis {
        end: walk.end,
        complete,
        score,
        width: None,
        height: None,
        notes,
        repair_suffix: &[],
        integrity_checks: checks,
        validated_prefix: 0,
    })
}

fn partial(note: String) -> ValidationDetail {
    ValidationDetail {
        validation: Validation::Partial,
        notes: vec![note.clone()],
        checks: vec![ValidationCheck::new("rar_entry_crc", Some(false), note)],
        validated_bytes: 0,
    }
}

/// Decode validation: CRC32 of every stored, unencrypted, whole file.
pub(crate) fn validate_meter(
    data: &[u8],
    analysis: &Analysis,
    _limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    let walk = match walk(data, true, work)? {
        Outcome::Walk(walk)
            if analysis.complete && matches!(walk.stop, Stop::End | Stop::Implied) =>
        {
            walk
        }
        _ => {
            return Ok(partial(
                "incomplete RAR archive: entries not checked".into(),
            ))
        }
    };
    let mut checked = 0usize;
    let mut opaque = 0usize;
    for entry in walk.entries.iter().filter(|e| !e.dir) {
        if !entry.checkable() {
            opaque += 1;
            continue;
        }
        let Some(bytes) = usize::try_from(entry.data_len)
            .ok()
            .and_then(|len| data.get(entry.data_start..entry.data_start.checked_add(len)?))
        else {
            return Ok(partial(format!("{} lies outside the archive", entry.name)));
        };
        charge(work, bytes.len())?;
        if Some(crc(bytes)) != entry.crc {
            return Ok(partial(format!("CRC32 of {} does not match", entry.name)));
        }
        checked += 1;
    }
    let mut checks = Vec::new();
    if checked > 0 {
        checks.push(ValidationCheck::new(
            "rar_entry_crc",
            Some(true),
            format!("CRC32 of {checked} stored files matches"),
        ));
    }
    if opaque > 0 {
        let note = format!(
            "{opaque} compressed, encrypted or split file{}: content not checked",
            if opaque == 1 { "" } else { "s" }
        );
        checks.push(ValidationCheck::new(
            "rar_entry_content",
            None,
            note.clone(),
        ));
        return Ok(ValidationDetail {
            validation: Validation::Unverified,
            notes: vec![note],
            checks,
            validated_bytes: 0,
        });
    }
    Ok(ValidationDetail {
        validation: Validation::Decoded,
        notes: vec![format!("CRC32 of all {checked} stored files matches")],
        checks,
        validated_bytes: data.len() as u64,
    })
}

/// Cheap header filter: the byte after `Rar!\x1a\x07` names a known format.
pub(crate) fn plausible_header(buf: &[u8], rel: usize) -> bool {
    matches!(
        (buf.get(rel + 6), buf.get(rel + 7)),
        (Some(0) | None, _) | (Some(1), Some(0) | None)
    )
}

#[cfg(test)]
// Test fixtures build archives with fixed layouts.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const FILES: [(&str, &[u8]); 2] = [
        ("docs/a.txt", b"first file, stored without compression"),
        ("b.bin", b"\x00\x01\x02 second file \xff\xfe"),
    ];

    fn crc16(bytes: &[u8]) -> [u8; 2] {
        ((crc(bytes) & 0xffff) as u16).to_le_bytes()
    }

    fn rar4(main_flags: u16, method: u8) -> Vec<u8> {
        let mut out = MARK4.to_vec();
        let mut main = vec![B4_MAIN];
        main.extend_from_slice(&main_flags.to_le_bytes());
        main.extend_from_slice(&13u16.to_le_bytes());
        main.extend_from_slice(&[0; 6]);
        out.extend_from_slice(&crc16(&main));
        out.extend_from_slice(&main);
        for (name, data) in FILES {
            let mut body = Vec::new();
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.push(3);
            body.extend_from_slice(&crc(data).to_le_bytes());
            body.extend_from_slice(&[0; 4]);
            body.extend_from_slice(&[29, method]);
            body.extend_from_slice(&(name.len() as u16).to_le_bytes());
            body.extend_from_slice(&[0; 4]);
            body.extend_from_slice(name.as_bytes());
            let mut head = vec![B4_FILE];
            head.extend_from_slice(&F4_LONG.to_le_bytes());
            head.extend_from_slice(&((7 + body.len()) as u16).to_le_bytes());
            head.extend_from_slice(&body);
            out.extend_from_slice(&crc16(&head));
            out.extend_from_slice(&head);
            out.extend_from_slice(data);
        }
        let end = [B4_END, 0x00, 0x40, 7, 0];
        out.extend_from_slice(&crc16(&end));
        out.extend_from_slice(&end);
        out
    }

    fn v(n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        let mut n = n;
        loop {
            let byte = (n & 0x7f) as u8;
            n >>= 7;
            out.push(byte | if n > 0 { 0x80 } else { 0 });
            if n == 0 {
                return out;
            }
        }
    }

    fn block5(body: &[u8]) -> Vec<u8> {
        let mut sized = v(body.len() as u64);
        sized.extend_from_slice(body);
        let mut out = crc(&sized).to_le_bytes().to_vec();
        out.extend_from_slice(&sized);
        out
    }

    fn rar5(first_method: u64) -> Vec<u8> {
        let mut out = MARK5.to_vec();
        out.extend_from_slice(&block5(&[v(B5_MAIN), v(0), v(0)].concat()));
        for (i, (name, data)) in FILES.iter().enumerate() {
            let method = if i == 0 { first_method } else { 0 };
            let body = [
                v(B5_FILE),
                v(H5_DATA),
                v(data.len() as u64),
                v(FILE5_CRC),
                v(data.len() as u64),
                v(0x20),
                crc(data).to_le_bytes().to_vec(),
                v(method << 7),
                v(1),
                v(name.len() as u64),
                name.as_bytes().to_vec(),
            ]
            .concat();
            out.extend_from_slice(&block5(&body));
            out.extend_from_slice(data);
        }
        out.extend_from_slice(&block5(&[v(B5_END), v(0), v(0)].concat()));
        out
    }

    fn analysis(need: Need) -> Analysis {
        match need {
            Need::Analyzed(a) => a,
            Need::More => panic!("more"),
            Need::Reject(r) => panic!("reject: {r}"),
            Need::WorkLimit => panic!("work"),
        }
    }

    fn validate(data: &[u8]) -> ValidationDetail {
        let a = analysis(analyze(data, true, None));
        validate_meter(data, &a, ValidationLimits::default(), None).unwrap()
    }

    #[test]
    fn d142_stored_archives_are_complete_and_verified() {
        for data in [rar4(0, 0x30), rar5(0)] {
            let mut tailed = data.clone();
            tailed.extend_from_slice(&[0x5a; 100]);
            let a = analysis(analyze(&tailed, false, None));
            assert!(a.complete, "{:?}", a.notes);
            assert_eq!(a.end, data.len());
            assert_eq!(a.score, 100);
            assert!(a.notes[0].contains("2 files (2 stored)"), "{:?}", a.notes);
            assert_eq!(validate(&data).validation, Validation::Decoded);
        }
    }

    #[test]
    fn d142_compressed_entries_stay_structural() {
        for data in [rar4(0, 0x33), rar5(3)] {
            let d = validate(&data);
            assert_eq!(d.validation, Validation::Unverified, "{:?}", d.notes);
        }
    }

    #[test]
    fn d142_damaged_data_is_partial_and_damaged_headers_stop_the_walk() {
        for data in [rar4(0, 0x30), rar5(0)] {
            let mut bad = data.clone();
            let at = memchr::memmem::find(&bad, b"stored without").unwrap();
            bad[at] ^= 1;
            assert_eq!(validate(&bad).validation, Validation::Partial);

            let mut header = data;
            let at = memchr::memmem::find(&header, b"b.bin").unwrap();
            header[at] ^= 1;
            let a = analysis(analyze(&header, true, None));
            assert!(!a.complete);
            assert!(a.notes.iter().any(|n| n.contains("CRC")), "{:?}", a.notes);
        }
    }

    #[test]
    fn d142_encrypted_headers_are_rejected() {
        assert!(matches!(
            analyze(&rar4(MAIN4_PASSWORD, 0x30), true, None),
            Need::Reject(r) if r.contains("encrypted")
        ));
        let mut data = MARK5.to_vec();
        data.extend_from_slice(&block5(&[v(B5_CRYPT), v(0), v(0), v(0)].concat()));
        data.extend_from_slice(&[0x33; 64]);
        assert!(matches!(analyze(&data, true, None), Need::Reject(r) if r.contains("encrypted")));
    }

    #[test]
    fn d142_prefix_needs_more_then_truncates() {
        for data in [rar4(0, 0x30), rar5(0)] {
            let cut = data.len() - 30;
            assert!(matches!(analyze(&data[..cut], false, None), Need::More));
            let a = analysis(analyze(&data[..cut], true, None));
            assert!(!a.complete);
            assert_eq!(a.end, cut);
            assert_eq!(validate(&data[..cut]).validation, Validation::Partial);
        }
    }

    #[test]
    fn d142_plausible_header_and_vint() {
        assert!(plausible_header(MARK4, 0));
        assert!(plausible_header(MARK5, 0));
        assert!(!plausible_header(b"Rar!\x1a\x07\x02\x00", 0));
        assert_eq!(vint(&[0x85, 0x01], 0), Some((133, 2)));
        assert_eq!(vint(&[0xff; 12], 0), None);
    }

    #[test]
    fn d142_garbage_never_panics() {
        for data in [rar4(0, 0x30), rar5(0)] {
            for cut in 0..data.len() {
                let _ = analyze(&data[..cut], true, None);
            }
            let mut noisy = data;
            for i in (0..noisy.len()).step_by(3) {
                noisy[i] = noisy[i].wrapping_mul(29).wrapping_add(3);
                if let Need::Analyzed(a) = analyze(&noisy, true, None) {
                    let _ = validate_meter(&noisy, &a, ValidationLimits::default(), None);
                }
            }
        }
    }

    /// D-764 (review N7): a tenth vint byte can only carry bit 63. A larger
    /// value, or a continuation bit, is an overflow and is refused instead of
    /// being truncated to its low 64 bits.
    #[test]
    fn d764_overflowing_vint_is_refused() {
        let mut max = vec![0xffu8; 9];
        max.push(0x01);
        assert_eq!(vint(&max, 0), Some((u64::MAX, 10)));
        // 2^64 + 5: the low bits read 5 and the tenth byte carries bit 64.
        let mut wrapped = vec![0x85u8];
        wrapped.extend_from_slice(&[0x80; 8]);
        wrapped.push(0x02);
        assert_eq!(vint(&wrapped, 0), None);
        let mut continued = vec![0x80u8; 9];
        continued.push(0x81);
        continued.push(0x00);
        assert_eq!(vint(&continued, 0), None);
    }

    /// A RAR 2.x archive (version 20, no end-of-archive block).
    fn rar2() -> Vec<u8> {
        let mut data = rar4(0, 0x30);
        // Every file needs version 2.0 to extract; drop the end block.
        data.truncate(data.len() - end_block4().len());
        let mut at = MARK4.len() + 13;
        while at < data.len() {
            let size = usize::from(le16(&data, at + 5).unwrap());
            let add = le32(&data, at + 7).unwrap() as usize;
            data[at + 7 + 17] = 20;
            let header = data[at + 2..at + size].to_vec();
            data[at..at + 2].copy_from_slice(&crc16(&header));
            at += size + add;
        }
        data
    }

    /// D-765 (review N9): a RAR 2.x archive ends where its blocks stop only
    /// when nothing follows or the next bytes are not a block. A damaged
    /// block header or a cut inside one stays incomplete.
    #[test]
    fn d765_rar2_implied_end_needs_a_clean_stop() {
        let clean = rar2();
        for tail in [
            &[][..],
            &[0u8; 3][..],
            &[0xffu8; 40][..],
            &b"\x89PNG\r\n\x1a\n"[..],
        ] {
            let mut data = clean.clone();
            data.extend_from_slice(tail);
            let a = analysis(analyze(&data, true, None));
            assert!(a.complete, "tail {tail:02x?}: {:?}", a.notes);
            assert_eq!(a.score, 100);
            assert_eq!(a.end, clean.len());
        }
        // The second file header's CRC fails: the walk stops after the first.
        let mut bad = clean.clone();
        let at = memchr::memmem::find(&bad, b"b.bin").unwrap();
        bad[at] ^= 1;
        let a = analysis(analyze(&bad, true, None));
        assert!(!a.complete, "{:?}", a.notes);
        assert_eq!(a.score, 50);
        assert!(
            a.integrity_checks.iter().any(|c| c.name == "rar_blocks"),
            "{:?}",
            a.integrity_checks
        );
        // The archive is cut inside the next block header.
        let first = memchr::memmem::find(&clean, b"b.bin").unwrap() - 32;
        for cut in [first + 2, first + 5] {
            let a = analysis(analyze(&clean[..cut], true, None));
            assert!(!a.complete, "cut {cut}: {:?}", a.notes);
        }
    }

    /// The end-of-archive block of RAR 4 and RAR 5, header CRC included.
    fn end_block4() -> Vec<u8> {
        let rest = [B4_END, 0x00, 0x40, 0x07, 0x00];
        [&crc16(&rest)[..], &rest].concat()
    }

    fn end_block5() -> Vec<u8> {
        let rest = [0x03, 0x05, 0x00, 0x00];
        [&crc(&rest).to_le_bytes()[..], &rest].concat()
    }

    #[test]
    fn d152_end_blocks_are_told_by_their_header_crc() {
        assert!(is_end_block(&end_block4()));
        assert!(is_end_block(&end_block5()));
        // The search needles are the bytes after the CRC; `end_lead` is the CRC.
        assert!(end_block4().ends_with(END_NEEDLES[0]));
        assert!(end_block5().ends_with(END_NEEDLES[1]));
        assert_eq!(end_lead(END_NEEDLES[0]), 2);
        assert_eq!(end_lead(END_NEEDLES[1]), 4);
        assert_eq!(end_lead(END_NEEDLES[2]), 4);
        for block in [end_block4(), end_block5()] {
            for i in 0..block.len() {
                let mut wrong = block.clone();
                wrong[i] ^= 0x01;
                assert!(!is_end_block(&wrong), "byte {i} of {block:02x?}");
            }
        }
    }

    #[test]
    fn d152_end_block_lengths_are_exact() {
        assert!(!is_end_block(&[]));
        assert!(!is_end_block(&end_block4()[..6]));
        assert!(!is_end_block(&end_block5()[..7]));
        let mut longer = end_block4();
        longer.push(0);
        assert!(!is_end_block(&longer));
        assert!(!is_end_block(&[0u8; 7]));
        assert!(!is_end_block(&[0u8; 8]));
    }
}
