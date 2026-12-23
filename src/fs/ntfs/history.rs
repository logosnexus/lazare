//! NTFS history sources for `--metadata --metadata-history` (D-153).
//!
//! A deleted file whose `$MFT` record has been reused is invisible to the
//! plain `$MFT` scan: the record now describes another file. Two places can
//! still hold the old record:
//!
//! - `$LogFile`, which logs record images and the changes made to them while
//!   the file was being written and deleted ([`super::logfile`]);
//! - a Volume Shadow Copy snapshot, whose `$MFT` is the volume's `$MFT` as it
//!   stood when the snapshot was taken ([`super::vss`]).
//!
//! `$UsnJrnl:$J` holds no runlists. It names and dates deletions, which are
//! used to name entries found by the two other sources and to count the
//! deletions neither could bring back ([`super::usn`]).
//!
//! Every entry built here goes through the same record parser and the same
//! checks as a plain `$MFT` entry, so the existing rules hold: names are
//! reported, never used as paths, no entry is ever `verified`, and every read
//! is bounded by [`MetadataLimits`](crate::fs::MetadataLimits).

use super::{
    logfile, open_mft_scan, parse_deleted_attrs, piece_units, previous_sequence, record_entry,
    scan_mft_record, usn, vss, MftScan, RecordOutcome, RecordSpec, Run, FIRST_USER_RECORD,
};
use crate::fs::{
    sanitize_name, DeletedEntry, HistoryStats, MetadataPiece, MetadataPieceKind, VolumeCtx,
};
use crate::io::{read_vec_at, ImageSource};
use anyhow::Result;
use std::collections::BTreeSet;

/// `metadata_source` of an entry rebuilt from `$LogFile`.
pub const LOGFILE_SOURCE: &str = "ntfs_logfile";
/// `metadata_source` of an entry read from a Volume Shadow Copy snapshot.
pub const VSS_SOURCE: &str = "ntfs_vss";

/// `$MFT` record numbers of the system files read here.
const LOGFILE_RECORD: u64 = 2;
const EXTEND_RECORD: u64 = 11;

/// Most Volume Shadow Copy stores read from one volume.
const MAX_STORES: usize = 16;
/// Most catalog blocks followed on one volume.
const MAX_CATALOG_BLOCKS: usize = 64;

/// The pieces of an entry, as compared to drop duplicates. D-251: a resident
/// piece has no place on disk, so its bytes tell two files of one length
/// apart. D-605: the key is a SHA-256 of the piece list, not a copy of it,
/// so the set of keys does not hold every entry's pieces a second time.
/// `None` for an entry with no pieces.
type PieceKey = Option<[u8; 32]>;

fn piece_key(entry: &DeletedEntry) -> PieceKey {
    use sha2::Digest as _;
    if entry.pieces.is_empty() {
        return None;
    }
    let mut hash = sha2::Sha256::new();
    for p in &entry.pieces {
        let kind: u8 = match p.kind {
            MetadataPieceKind::Physical => 0,
            MetadataPieceKind::Sparse => 1,
            MetadataPieceKind::Resident => 2,
        };
        hash.update([kind]);
        hash.update(p.physical_start.unwrap_or(u64::MAX).to_le_bytes());
        hash.update(p.volume_offset.to_le_bytes());
        hash.update(p.length.to_le_bytes());
        match &p.resident_bytes {
            Some(bytes) => {
                hash.update([1]);
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
            }
            None => hash.update([0]),
        }
    }
    Some(hash.finalize().into())
}

/// What the history pass has collected so far.
struct Found {
    entries: Vec<DeletedEntry>,
    /// Piece lists already reported, by the plain scan or here.
    seen: BTreeSet<[u8; 32]>,
    /// (record, sequence while the file was live) of every file reported.
    versions: Vec<(usize, (u64, u16))>,
    /// Deletions any source located, as (record, live sequence).
    located: BTreeSet<(u64, u16)>,
    room: usize,
}

impl Found {
    fn full(&self) -> bool {
        self.entries.len() >= self.room
    }

    /// Keep `entry` unless the same pieces were already reported.
    fn push(&mut self, entry: DeletedEntry, version: (u64, u16)) -> bool {
        if self.full() {
            return false;
        }
        let key = piece_key(&entry);
        if key.is_some_and(|key| !self.seen.insert(key)) {
            // Same file, already reported: the deletion is located all the same.
            self.located.insert(version);
            return false;
        }
        self.located.insert(version);
        self.versions.push((self.entries.len(), version));
        self.entries.push(entry);
        true
    }
}

/// Entries the selected history sources add to a plain `$MFT` scan.
///
/// `base` is what the plain scan found (its piece lists are not repeated) and
/// `room` how many more entries may be emitted. A source that cannot be found
/// or read is counted in `stats.unreadable`, never an error, except where
/// `--on-read-error abort` turns a read error into one.
pub(super) fn history_entries(
    scan: &MftScan<'_, '_>,
    base: &[DeletedEntry],
    room: usize,
    stats: &mut HistoryStats,
) -> Result<Vec<DeletedEntry>> {
    let sources = scan.limits.history;
    let mut found = Found {
        entries: Vec::new(),
        seen: base.iter().filter_map(piece_key).collect(),
        versions: Vec::new(),
        located: BTreeSet::new(),
        room,
    };
    for entry in base {
        let Some(record) = entry.record_number else {
            continue;
        };
        if let Some(current) = scan.record_sequence(record) {
            found
                .located
                .insert((record, previous_sequence(current.seq)));
        }
    }
    // D-290: each source is skipped once the pass's deadline or interrupt is
    // reached; the snapshot walks poll it per store and per record batch.
    let stop = scan.ctx.reads.stop;
    if sources.logfile && !stop.reached() {
        logfile_entries(scan, &mut found, stats)?;
    }
    if sources.vss && !stop.reached() {
        vss_entries(scan, &mut found, stats)?;
    }
    if sources.usn && !stop.reached() {
        usn_pass(scan, &mut found, stats);
    }
    stats.limited |= stop.reached();
    stats.logfile_entries = found
        .entries
        .iter()
        .filter(|e| e.metadata_source == LOGFILE_SOURCE)
        .count();
    stats.vss_entries = found
        .entries
        .iter()
        .filter(|e| e.metadata_source == VSS_SOURCE)
        .count();
    Ok(found.entries)
}

/// The unnamed (or `stream`-named) `$DATA` of system record `number`.
fn system_data(
    scan: &MftScan<'_, '_>,
    number: u64,
    stream: Option<&str>,
) -> Option<(Vec<Run>, u64)> {
    let rec = scan
        .ntfs
        .read_record(&scan.mft_runs, number, scan.geom.record_size)
        .ok()?;
    if rec.get(0..4) != Some(b"FILE") {
        return None;
    }
    let attrs = parse_deleted_attrs(&rec, scan.limits).ok()?;
    let data = attrs
        .into_iter()
        .find(|a| a.type_id == 0x80 && a.non_resident && a.name.as_deref() == stream)?;
    Some((data.runs, data.data_size))
}

fn logfile_entries(
    scan: &MftScan<'_, '_>,
    found: &mut Found,
    stats: &mut HistoryStats,
) -> Result<()> {
    let limits = scan.limits;
    let Some((runs, size)) = system_data(scan, LOGFILE_RECORD, None) else {
        stats.unreadable += 1;
        return Ok(());
    };
    // D-311: `max_work_bytes` bounds the whole reader. Half of it is the log
    // read; a quarter the operations kept while parsing (the log is still
    // held then); a quarter the replay, which holds up to three record copies
    // per image (the image being rebuilt, its best version and the output).
    // D-491: the page fixups are applied in the log buffer itself (no second
    // copy), each kept operation is charged with its own size, and the LSN
    // de-duplication set gets a sixteenth, so parse plus replay stay inside
    // the budget.
    let work = limits.max_work_bytes;
    let want = size.min(work / 2);
    stats.limited |= want < size;
    let Ok(mut log) = scan.ntfs.read_logical(&runs, 0, want) else {
        // D-601: a read cut short by the stop is a limit, not damage.
        if scan.ctx.reads.stop.reached() {
            stats.limited = true;
        } else {
            stats.unreadable += 1;
        }
        return Ok(());
    };
    let record_size = scan.geom.record_size;
    let geom = logfile::LogGeometry {
        cluster_size: scan.ntfs.cluster_size,
        record_size,
        mft_records: scan.total_records,
    };
    let log_limits = logfile::LogLimits {
        // The operations kept hold their redo and undo bytes; their total is
        // bounded by the work budget, and their count by one record each.
        max_ops: usize::try_from(work / 4 / record_size.max(1))
            .unwrap_or(usize::MAX)
            .clamp(1, 1 << 20),
        max_op_bytes: usize::try_from(work / 4).unwrap_or(usize::MAX),
        max_images: limits.max_entries.min(
            usize::try_from(work / 4 / record_size.max(1).saturating_mul(3))
                .unwrap_or(usize::MAX)
                .max(1),
        ),
        max_seen: usize::try_from(work / 16).unwrap_or(usize::MAX) / logfile::SEEN_ENTRY_BYTES,
    };
    let parsed = logfile::parse_log(&mut log, &geom, &log_limits, &scan.ctx.reads.stop);
    drop(log);
    stats.logfile_pages = parsed.stats.pages;
    stats.logfile_bad_pages = parsed.stats.bad_pages;
    stats.logfile_mft_ops = parsed.stats.mft_ops;
    stats.limited |= parsed.stats.limited;
    let mut images = logfile::replay(&parsed.ops, &geom, &log_limits);
    stats.logfile_images = images.len();
    // Newest first, so the entry budget keeps the latest versions.
    images.sort_by_key(|image| std::cmp::Reverse(image.lsn));
    for image in images {
        if found.full() {
            stats.limited = true;
            break;
        }
        let index = image.record;
        if index < FIRST_USER_RECORD || index >= scan.total_records {
            continue;
        }
        let seq = image
            .image
            .get(0x10..0x12)
            .and_then(|b| b.try_into().ok())
            .map_or(0, u16::from_le_bytes);
        let current = scan.record_sequence(index);
        // The same version of the record is still in use: the file exists.
        if current.is_some_and(|c| c.in_use && seq != 0 && c.seq == seq) {
            continue;
        }
        let spec = RecordSpec {
            index,
            seq,
            source: LOGFILE_SOURCE,
            detached: true,
        };
        let RecordOutcome::Entry(entry) = record_entry(scan, &image.image, &spec)? else {
            continue;
        };
        let mut entry = *entry;
        entry.notes.push(image.origin.note().to_string());
        if current.is_some_and(|c| c.in_use) {
            entry.notes.push("mft_record_reused".to_string());
        }
        found.push(entry, (index, seq));
    }
    Ok(())
}

/// Rewrite the snapshot-coordinate pieces of `entry` as image pieces.
///
/// D-703 (review 2026-12-23, P5): one snapshot piece becomes one image piece
/// per run the snapshot keeps elsewhere (up to one per 16 KiB block), so the
/// entry may hold at most `room` piece units ([`piece_units`]); the pieces
/// past that are cut and the entry is marked as truncated, as when the scan's
/// piece budget runs out in a live record (D-605).
fn snapshot_to_image(
    view: &vss::SnapshotView<'_>,
    volume_offset: u64,
    entry: &mut DeletedEntry,
    room: u64,
) -> Option<()> {
    let mut pieces = Vec::with_capacity(entry.pieces.len());
    let mut used = 0u64;
    let mut clipped = false;
    'pieces: for piece in &entry.pieces {
        let Some(start) = piece
            .physical_start
            .filter(|_| piece.kind == MetadataPieceKind::Physical)
        else {
            let cost = piece_units(std::slice::from_ref(piece));
            if used.saturating_add(cost) > room {
                clipped = true;
                break;
            }
            used = used.saturating_add(cost);
            pieces.push(piece.clone());
            continue;
        };
        let mut file_offset = piece.volume_offset;
        for (at, len) in view.map_range(start, piece.length)? {
            if used >= room {
                clipped = true;
                break 'pieces;
            }
            used = used.saturating_add(1);
            pieces.push(MetadataPiece {
                kind: MetadataPieceKind::Physical,
                physical_start: Some(volume_offset.checked_add(at)?),
                volume_offset: file_offset,
                length: len,
                resident_bytes: None,
            });
            file_offset = file_offset.checked_add(len)?;
        }
    }
    if clipped {
        let whole = entry.total_length();
        entry.clipped_from = entry.clipped_from.or(Some(whole));
        if !entry.notes.iter().any(|n| n == "truncated_by_limits") {
            entry.notes.push("truncated_by_limits".to_string());
        }
    }
    entry.pieces = pieces;
    entry.record_offset = match entry.record_offset {
        Some(at) => view
            .map_range(at, 1)
            .and_then(|r| r.first().map(|(off, _)| volume_offset.saturating_add(*off))),
        None => None,
    };
    Some(())
}

fn vss_entries(scan: &MftScan<'_, '_>, found: &mut Found, stats: &mut HistoryStats) -> Result<()> {
    let limits = scan.limits;
    let volume = vss::VolumeAt {
        source: scan.ctx.source,
        offset: scan.ctx.offset,
        len: scan.ctx.max_len,
    };
    let vss_limits = vss::VssLimits {
        max_catalog_blocks: MAX_CATALOG_BLOCKS,
        max_stores: MAX_STORES,
        // One descriptor is held as a map entry of about 64 bytes. D-311:
        // half the work bytes, since each snapshot's `$MFT` walk runs while
        // the maps are held.
        max_descriptors: usize::try_from(limits.max_work_bytes / 2 / 64).unwrap_or(usize::MAX),
    };
    let (stores, vss_stats) = vss::read_stores(&volume, &vss_limits);
    stats.vss_stores = vss_stats.stores;
    stats.limited |= vss_stats.limited;
    // Newest snapshot first: it is the likeliest to hold a recent deletion.
    for index in (0..stores.len()).rev() {
        if found.full() || scan.ctx.reads.stop.reached() {
            stats.limited = true;
            break;
        }
        let view = vss::SnapshotView::new(&stores, index, scan.ctx.max_len);
        let source = vss::SnapshotSource {
            view: vss::SnapshotView::new(&stores, index, scan.ctx.max_len),
            base: scan.ctx.source,
            volume_offset: scan.ctx.offset,
        };
        let snapshot_ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: source.len(),
            partition_index: scan.ctx.partition_index,
            partition_type: scan.ctx.partition_type.clone(),
            reads: scan.ctx.reads,
            fat: None,
        };
        let Ok(boot) = read_vec_at(&source, 0, 512) else {
            stats.unreadable += 1;
            continue;
        };
        let Ok((mut snap, records)) =
            open_mft_scan(&snapshot_ctx, &boot, limits, VSS_SOURCE, false)
        else {
            stats.unreadable += 1;
            continue;
        };
        // Records in use in the snapshot are files that may be gone now; its
        // `$Bitmap` says nothing about today's clusters (so it is not read,
        // D-606), and the bytes are read as the snapshot kept them, so no
        // overwrite check applies.
        snap.include_in_use = true;
        // D-605: the snapshots draw on the live scan's piece budget.
        snap.pieces_left.set(scan.pieces_left.get());
        stats.limited |= records < snap.total_records;
        for record in FIRST_USER_RECORD..records {
            if found.full()
                || snap.pieces_left.get() == 0
                // D-601: every record, as the live walk does (D-496).
                || scan.ctx.reads.stop.reached()
            {
                stats.limited = true;
                break;
            }
            let RecordOutcome::Entry(entry) = scan_mft_record(&snap, record)? else {
                continue;
            };
            let Some(then) = snap.record_sequence(record) else {
                continue;
            };
            let now = scan.record_sequence(record);
            if then.in_use && now.is_some_and(|n| n.in_use && n.seq == then.seq) {
                continue;
            }
            let mut entry = *entry;
            // D-703: `record_entry` charged the snapshot's pieces; the image
            // pieces they map to are charged on top, within what is left.
            let charged = piece_units(&entry.pieces);
            let room = charged.saturating_add(snap.pieces_left.get());
            if snapshot_to_image(&view, scan.ctx.offset, &mut entry, room).is_none() {
                continue;
            }
            let extra = piece_units(&entry.pieces).saturating_sub(charged);
            snap.pieces_left
                .set(snap.pieces_left.get().saturating_sub(extra));
            entry.allocation_unknown = false;
            entry.notes.retain(|n| n != "allocation_state_unknown");
            entry.notes.push("vss_snapshot_copy".to_string());
            if now.is_some_and(|n| n.in_use) {
                entry.notes.push("mft_record_reused".to_string());
            }
            let live = if then.in_use {
                then.seq
            } else {
                previous_sequence(then.seq)
            };
            found.push(entry, (record, live));
        }
        scan.pieces_left.set(snap.pieces_left.get());
    }
    Ok(())
}

/// Record number of `$Extend\$UsnJrnl`: from the index root of `$Extend`,
/// or, when `$Extend` keeps its index outside the record, by looking for a
/// record in use named `$UsnJrnl` whose parent is `$Extend` among the first
/// records of `$MFT`.
fn usn_journal_record(scan: &MftScan<'_, '_>) -> Option<u64> {
    usn_from_extend_root(scan).or_else(|| usn_by_name(scan))
}

/// Records searched for `$UsnJrnl` when the `$Extend` index root does not
/// name it; Windows creates it early, among the first few hundred records.
const USN_SEARCH_RECORDS: u64 = 4096;

fn usn_by_name(scan: &MftScan<'_, '_>) -> Option<u64> {
    let last = scan.total_records.min(USN_SEARCH_RECORDS);
    (FIRST_SEARCH_RECORD..last).find(|&number| {
        let Ok(rec) = scan
            .ntfs
            .read_record(&scan.mft_runs, number, scan.geom.record_size)
        else {
            return false;
        };
        if rec.get(0..4) != Some(b"FILE") || rec.get(0x16).is_none_or(|flags| flags & 1 == 0) {
            return false;
        }
        let Ok(attrs) = parse_deleted_attrs(&rec, scan.limits) else {
            return false;
        };
        attrs.iter().any(|a| {
            a.type_id == 0x30
                && a.resident.as_deref().is_some_and(|value| {
                    let parent = value
                        .get(0..8)
                        .and_then(|b| <[u8; 8]>::try_from(b).ok())
                        .map(u64::from_le_bytes);
                    let len = value.get(0x40).map(|n| usize::from(*n) * 2);
                    let name = len.and_then(|len| value.get(0x42..0x42 + len));
                    let units: Vec<u16> = name
                        .unwrap_or(&[])
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes(*c))
                        .collect();
                    parent.is_some_and(|p| p & 0x0000_FFFF_FFFF_FFFF == EXTEND_RECORD)
                        && String::from_utf16_lossy(&units) == "$UsnJrnl"
                })
        })
    })
}

/// First record searched by `usn_by_name`: records 0-15 are fixed system
/// files and 16-23 are reserved.
const FIRST_SEARCH_RECORD: u64 = 24;

fn usn_from_extend_root(scan: &MftScan<'_, '_>) -> Option<u64> {
    let rec = scan
        .ntfs
        .read_record(&scan.mft_runs, EXTEND_RECORD, scan.geom.record_size)
        .ok()?;
    let attrs = parse_deleted_attrs(&rec, scan.limits).ok()?;
    let root = attrs
        .iter()
        .find(|a| a.type_id == 0x90 && a.name.as_deref() == Some("$I30"))?
        .resident
        .as_ref()?;
    let le = |off: usize, n: usize| -> Option<u64> {
        let bytes = root.get(off..off.checked_add(n)?)?;
        Some(
            bytes
                .iter()
                .rev()
                .fold(0u64, |acc, b| (acc << 8) | u64::from(*b)),
        )
    };
    let start = 0x10usize.checked_add(usize::try_from(le(0x10, 4)?).ok()?)?;
    let end = 0x10usize
        .checked_add(usize::try_from(le(0x14, 4)?).ok()?)?
        .min(root.len());
    let mut pos = start;
    let mut guard = 0;
    while pos < end && guard < 256 {
        guard += 1;
        let length = usize::try_from(le(pos + 8, 2)?).ok()?;
        let flags = le(pos + 0xC, 4)?;
        if flags & 2 != 0 || length < 0x10 {
            break;
        }
        let key = pos.checked_add(0x10)?;
        let name_len = usize::from(*root.get(key + 0x40)?);
        let units: Vec<u16> = root
            .get(key + 0x42..key + 0x42 + name_len * 2)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        if String::from_utf16_lossy(&units) == "$UsnJrnl" {
            return Some(le(pos, 8)? & 0x0000_FFFF_FFFF_FFFF);
        }
        pos = pos.checked_add(length)?;
    }
    None
}

/// The newest `max_work_bytes` of `$J`: the journal is sparse at the front,
/// where old records were dropped, and grows at the end.
fn read_usn_journal(scan: &MftScan<'_, '_>, stats: &mut HistoryStats) -> Option<Vec<u8>> {
    let Some(record) = usn_journal_record(scan) else {
        stats.usn_absent = true;
        return None;
    };
    let (runs, size) = system_data(scan, record, Some("$J"))?;
    let cluster = scan.ntfs.cluster_size;
    let first = runs
        .iter()
        .find(|r| r.lcn.is_some())?
        .vcn
        .saturating_mul(cluster)
        .min(size);
    // D-311: half the work bytes for the journal, half for its index.
    let window = scan.limits.max_work_bytes / 2;
    let mut begin = first.max(size.saturating_sub(window));
    stats.limited |= begin > first;
    begin -= begin % 4096;
    scan.ntfs
        .read_logical(&runs, begin, size.saturating_sub(begin))
        .ok()
}

fn usn_pass(scan: &MftScan<'_, '_>, found: &mut Found, stats: &mut HistoryStats) {
    let Some(journal) = read_usn_journal(scan, stats) else {
        if scan.ctx.reads.stop.reached() {
            // D-601: stopped, not unreadable.
            stats.limited = true;
        } else if !stats.usn_absent {
            stats.unreadable += 1;
        }
        return;
    };
    // D-311: the index takes the other half of the work bytes; each version
    // is charged for its entry and its name.
    let max_bytes = usize::try_from(scan.limits.max_work_bytes / 2).unwrap_or(usize::MAX);
    let (index, usn_stats) = usn::index_journal(&journal, max_bytes);
    drop(journal);
    stats.usn_records = usn_stats.records;
    stats.usn_deletes = usn_stats.deletes;
    stats.limited |= usn_stats.limited;
    for (at, version) in &found.versions {
        let Some(file) = index.get(version) else {
            continue;
        };
        let Some(entry) = found.entries.get_mut(*at) else {
            continue;
        };
        if entry.name.is_none() {
            entry.name = file
                .name
                .as_deref()
                .and_then(|n| sanitize_name(n, scan.limits.max_name_bytes));
            if entry.name.is_some() {
                entry.notes.push("usn_name".to_string());
            }
        }
        if file.deleted_at.is_some() {
            entry.notes.push("usn_delete_seen".to_string());
        }
    }
    stats.usn_unrecovered = index
        .iter()
        .filter(|(key, file)| file.deleted_at.is_some() && !found.located.contains(key))
        .count();
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// D-703 (review 2026-12-23, P5): a snapshot piece maps to one image
    /// piece per run the snapshot keeps elsewhere; the mapped pieces are held
    /// within `room`, and an entry cut there says so.
    #[test]
    fn d703_snapshot_pieces_are_bounded_once_mapped() {
        const BLOCK: u64 = 16 * 1024;
        // Blocks 0 and 2 of the snapshot live elsewhere, so the file's four
        // blocks map to four separate runs.
        let stores = [vss::Store::with_copies(
            1 << 20,
            &[(0, 40 * BLOCK), (2 * BLOCK, 50 * BLOCK)],
        )];
        let view = vss::SnapshotView::new(&stores, 0, 1 << 20);
        let mut entry = DeletedEntry::new(VSS_SOURCE);
        entry.pieces.push(MetadataPiece {
            kind: MetadataPieceKind::Physical,
            physical_start: Some(0),
            volume_offset: 0,
            length: 4 * BLOCK,
            resident_bytes: None,
        });
        let mut whole = entry.clone();
        snapshot_to_image(&view, 0, &mut whole, 16).unwrap();
        assert_eq!(whole.pieces.len(), 4, "{:?}", whole.pieces);
        assert_eq!(whole.total_length(), 4 * BLOCK);
        assert!(whole.clipped_from.is_none());

        snapshot_to_image(&view, 0, &mut entry, 2).unwrap();
        assert_eq!(entry.pieces.len(), 2);
        assert_eq!(entry.total_length(), 2 * BLOCK);
        assert_eq!(entry.clipped_from, Some(4 * BLOCK));
        assert!(entry.notes.iter().any(|n| n == "truncated_by_limits"));
    }

    #[test]
    fn piece_keys_tell_physical_and_sparse_pieces_apart() {
        let mut a = DeletedEntry::new(LOGFILE_SOURCE);
        a.pieces.push(MetadataPiece {
            kind: MetadataPieceKind::Physical,
            physical_start: Some(4096),
            volume_offset: 0,
            length: 4096,
            resident_bytes: None,
        });
        let mut b = a.clone();
        b.pieces[0].kind = MetadataPieceKind::Sparse;
        b.pieces[0].physical_start = None;
        assert_ne!(piece_key(&a), piece_key(&b));
        assert_eq!(piece_key(&a), piece_key(&a.clone()));
    }
}
