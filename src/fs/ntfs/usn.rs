//! `$UsnJrnl:$J` reader for `--metadata-history usn` (D-153).
//!
//! The change journal holds no runlists. It names files and dates their
//! creation and deletion, keyed by `$MFT` record number and sequence number,
//! so it is used to name and corroborate files found in the log or a shadow
//! copy, and to count the deletions no source could locate.
//!
//! The record layouts (`USN_RECORD_V2` and `USN_RECORD_V3`) follow the
//! libfsntfs documentation.

use std::collections::BTreeMap;

/// `USN_REASON_FILE_CREATE`.
#[cfg(test)]
pub(super) const REASON_CREATE: u32 = 0x0000_0100;
/// `USN_REASON_FILE_DELETE`.
pub(super) const REASON_DELETE: u32 = 0x0000_0200;

/// The smallest V2 record (header plus an empty name).
const MIN_V2: usize = 0x3C;
/// The smallest V3 record.
const MIN_V3: usize = 0x4C;
/// The journal writes records into blocks of this size and pads the rest.
const JOURNAL_BLOCK: usize = 4096;

/// What the journal says about one version of one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct UsnFile {
    /// The latest name recorded (raw UTF-16 decoded; the caller sanitizes).
    pub name: Option<String>,
    /// Parent directory record number of the latest name.
    pub parent: Option<u64>,
    /// FILETIME of the `FILE_DELETE` event, when one was seen.
    pub deleted_at: Option<u64>,
    /// FILETIME of the latest event of any kind.
    pub last_event: u64,
}

/// Counters of one journal parse.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct UsnStats {
    /// Records parsed.
    pub records: usize,
    /// Distinct file versions (record number, sequence) with a delete event.
    pub deletes: usize,
    /// True when the version bound stopped the index.
    pub limited: bool,
}

/// File versions keyed by (`$MFT` record number, sequence number).
pub(super) type UsnIndex = BTreeMap<(u64, u16), UsnFile>;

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

/// One parsed journal record.
struct UsnRecord {
    record: u64,
    seq: u16,
    parent: u64,
    time: u64,
    reason: u32,
    name: String,
}

fn parse_record(rec: &[u8]) -> Option<UsnRecord> {
    let major = le16(rec, 4)?;
    // V3 widens the references to 128 bits; the low 64 bits still hold the
    // NTFS record number and sequence number.
    let (refs, rest, min) = match major {
        2 => ((8usize, 16usize), 24usize, MIN_V2),
        3 => ((8, 24), 40, MIN_V3),
        _ => return None,
    };
    if rec.len() < min {
        return None;
    }
    let file_ref = le64(rec, refs.0)?;
    let parent_ref = le64(rec, refs.1)?;
    let time = le64(rec, rest + 8)?;
    let reason = le32(rec, rest + 16)?;
    let name_len = usize::from(le16(rec, rest + 32)?);
    let name_off = usize::from(le16(rec, rest + 34)?);
    if name_len % 2 != 0 {
        return None;
    }
    let raw = rec.get(name_off..name_off.checked_add(name_len)?)?;
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Some(UsnRecord {
        record: file_ref & 0x0000_FFFF_FFFF_FFFF,
        seq: (file_ref >> 48) as u16,
        parent: parent_ref & 0x0000_FFFF_FFFF_FFFF,
        time,
        reason,
        name: String::from_utf16_lossy(&units),
    })
}

/// D-311: bytes one indexed version holds besides its name: the key, the
/// entry and a share of the tree node that stores them.
pub(super) const VERSION_BYTES: usize =
    std::mem::size_of::<(u64, u16)>() + std::mem::size_of::<UsnFile>() + 32;

/// Index the records of a `$J` byte range. `max_bytes` bounds the index: each
/// version costs [`VERSION_BYTES`] plus the bytes of the name it keeps (D-311).
///
/// Zero padding is skipped 8 bytes at a time and a record that does not
/// parse moves the walk to the next journal block, so one damaged record
/// cannot hide the rest of the stream.
pub(super) fn index_journal(data: &[u8], max_bytes: usize) -> (UsnIndex, UsnStats) {
    let mut index = UsnIndex::new();
    let mut stats = UsnStats::default();
    let mut held = 0usize;
    let mut pos = 0usize;
    while pos.saturating_add(8) <= data.len() {
        let len = le32(data, pos).unwrap_or(0) as usize;
        if len == 0 {
            pos += 8;
            continue;
        }
        let parsed = (len.is_multiple_of(8) && (MIN_V2..=JOURNAL_BLOCK).contains(&len))
            .then(|| data.get(pos..pos.checked_add(len)?))
            .flatten()
            .and_then(parse_record);
        let Some(rec) = parsed else {
            pos = (pos / JOURNAL_BLOCK + 1) * JOURNAL_BLOCK;
            continue;
        };
        stats.records += 1;
        pos += len;
        let key = (rec.record, rec.seq);
        if !index.contains_key(&key) {
            if held.saturating_add(VERSION_BYTES) > max_bytes {
                stats.limited = true;
                continue;
            }
            held += VERSION_BYTES;
        }
        let entry = index.entry(key).or_default();
        if rec.time >= entry.last_event {
            entry.last_event = rec.time;
            if !rec.name.is_empty() {
                let old = entry.name.as_ref().map_or(0, String::capacity);
                let kept = held.saturating_sub(old).saturating_add(rec.name.capacity());
                if kept <= max_bytes {
                    held = kept;
                    entry.name = Some(rec.name);
                    entry.parent = Some(rec.parent);
                } else {
                    stats.limited = true;
                }
            }
        }
        if rec.reason & REASON_DELETE != 0 && entry.deleted_at.is_none() {
            entry.deleted_at = Some(rec.time);
        }
    }
    stats.deletes = index.values().filter(|f| f.deleted_at.is_some()).count();
    (index, stats)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn v2(record: u64, seq: u16, reason: u32, time: u64, name: &str) -> Vec<u8> {
        let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (0x3C + units.len()).div_ceil(8) * 8;
        let mut rec = vec![0u8; len];
        rec[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        rec[4..6].copy_from_slice(&2u16.to_le_bytes());
        rec[8..16].copy_from_slice(&(record | (u64::from(seq) << 48)).to_le_bytes());
        rec[16..24].copy_from_slice(&(5u64 | (5u64 << 48)).to_le_bytes());
        rec[32..40].copy_from_slice(&time.to_le_bytes());
        rec[40..44].copy_from_slice(&reason.to_le_bytes());
        rec[56..58].copy_from_slice(&(units.len() as u16).to_le_bytes());
        rec[58..60].copy_from_slice(&0x3Cu16.to_le_bytes());
        rec[0x3C..0x3C + units.len()].copy_from_slice(&units);
        rec
    }

    /// D-153: a delete event is keyed by record and sequence number and keeps
    /// the file's name; padding and a broken record do not stop the walk.
    #[test]
    fn delete_events_are_indexed_by_record_and_sequence() {
        let mut journal = Vec::new();
        journal.extend(v2(40, 3, REASON_CREATE, 10, "photo.jpg"));
        journal.extend(vec![0u8; 64]);
        journal.extend(v2(40, 3, REASON_DELETE | 0x8000_0000, 20, "photo.jpg"));
        journal.resize(JOURNAL_BLOCK, 0);
        // A damaged record: the walk skips to the next block.
        journal.extend([0x40, 0, 0, 0, 9, 0, 0, 0]);
        journal.resize(2 * JOURNAL_BLOCK, 0);
        journal.extend(v2(40, 4, REASON_CREATE, 30, "new.txt"));
        let (index, stats) = index_journal(&journal, 1 << 20);
        assert_eq!(stats.records, 3);
        assert_eq!(stats.deletes, 1);
        let old = &index[&(40, 3)];
        assert_eq!(old.name.as_deref(), Some("photo.jpg"));
        assert_eq!(old.deleted_at, Some(20));
        assert_eq!(index[&(40, 4)].deleted_at, None);
    }

    #[test]
    fn the_version_bound_is_reported() {
        let mut journal = Vec::new();
        for record in 0..10 {
            journal.extend(v2(100 + record, 1, REASON_CREATE, 1, "f"));
        }
        let (index, stats) = index_journal(&journal, 4 * (VERSION_BYTES + 8));
        assert_eq!(index.len(), 4);
        assert!(stats.limited);
    }

    /// D-311: long names count against the bound, so a journal of long
    /// names keeps fewer versions than one of short names.
    #[test]
    fn names_count_against_the_index_bound() {
        let long = "n".repeat(200);
        let mut journal = Vec::new();
        for record in 0..10 {
            journal.extend(v2(100 + record, 1, REASON_CREATE, 1, &long));
        }
        let (index, stats) = index_journal(&journal, 4 * (VERSION_BYTES + 8));
        assert!(stats.limited);
        assert!(index.len() < 4, "{}", index.len());
        let held: usize = index
            .values()
            .map(|file| VERSION_BYTES + file.name.as_ref().map_or(0, String::capacity))
            .sum();
        assert!(held <= 4 * (VERSION_BYTES + 8));
    }
}
