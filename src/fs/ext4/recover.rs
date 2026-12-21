//! Deleted files of an ext2/3/4 volume (D-380, D-381).
//!
//! A kernel that deletes a file zeroes its inode's block map and size and
//! clears its directory entry, so the live structures rarely hold it. The
//! journal often does: every transaction that touched the inode table or a
//! directory left a full copy of those blocks in the log. So recovery reads
//!
//! 1. the current inode tables, for deleted inodes whose map survived (an
//!    older kernel, or `debugfs`, leaves them) — source [`SOURCE_INODE`];
//! 2. the inode-table copies in committed journal transactions, for inodes
//!    that were live in the copy and are not live now — source
//!    [`SOURCE_JOURNAL`]. The tree blocks of such a file are read from the
//!    newest journal copy no newer than the inode copy, else from disk.
//!
//! Names come from directory blocks: the slack of live entries in the current
//! directory tree and every directory block copy in the journal.

use super::dir;
use super::inode::{self, BlockMap, Inode, NodeSource, FL_ENCRYPT, FL_INLINE_DATA};
use super::journal::{self, Journal};
use super::reader::{Blocks, JournalCopy};
use super::superblock::{Superblock, INCOMPAT_FILETYPE};
use super::{read_superblock, superblock_at, Volume};
use crate::fs::{
    sanitize_name, DeletedEntries, DeletedEntry, MetadataLimits, MetadataPiece, MetadataPieceKind,
    MetadataScanStats, VolumeCtx,
};
use crate::signatures::FileType;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Source of an entry rebuilt from a deleted inode still holding its map.
pub const SOURCE_INODE: &str = "ext4_inode";
/// Source of an entry rebuilt from an inode copy kept in the journal.
pub const SOURCE_JOURNAL: &str = "ext4_journal_inode";

/// Note: the file's map and size came from a journal copy of its inode.
pub const NOTE_FROM_JOURNAL: &str = "ext4_inode_from_journal";
/// Note: some extent or indirect block was unreadable or out of range.
pub const NOTE_MAP_INCOMPLETE: &str = "ext4_block_map_incomplete";
/// Note: an extent block's checksum did not match.
pub const NOTE_EXTENT_CSUM: &str = "ext4_extent_checksum_mismatch";

/// First inode number an ordinary file can have.
const FIRST_INO: u64 = 11;
/// Most block bitmaps kept while counting overwritten blocks.
const MAX_CACHED_BITMAPS: usize = 64;
/// Moment of an observation on disk, newer than every journal copy.
const NOW: u64 = u64::MAX;

/// One inode found deleted, with the moment it was seen live.
struct Candidate {
    inode: Inode,
    source: &'static str,
    /// Journal sequence of the copy, or [`NOW`] for the current inode.
    seen: u64,
}

/// Names by inode number, with the moment each was seen.
#[derive(Default)]
struct Names {
    by_inode: BTreeMap<u32, Vec<(u64, Vec<u8>)>>,
    count: usize,
}

impl Names {
    fn add(&mut self, inode: u32, seen: u64, name: Vec<u8>, cap: usize) {
        if self.count >= cap {
            return;
        }
        let list = self.by_inode.entry(inode).or_default();
        if !list.iter().any(|(s, n)| *s == seen && *n == name) {
            list.push((seen, name));
            self.count += 1;
        }
    }

    /// The name seen last no later than `seen`, else the earliest after it.
    fn pick(&self, inode: u64, seen: u64) -> Option<&[u8]> {
        let list = self.by_inode.get(&u32::try_from(inode).ok()?)?;
        list.iter()
            .filter(|(s, _)| *s <= seen)
            .max_by_key(|(s, _)| *s)
            .or_else(|| list.iter().min_by_key(|(s, _)| *s))
            .map(|(_, n)| n.as_slice())
    }
}

/// Reads tree nodes as the journal held them at one sequence.
struct AsOf<'a, 'b, 'c> {
    blocks: &'a Blocks<'b, 'c>,
    copies: &'a BTreeMap<u64, Vec<JournalCopy>>,
    sequence: u64,
}

impl NodeSource for AsOf<'_, '_, '_> {
    fn node(&self, block: u64) -> Option<Vec<u8>> {
        let copy = self.copies.get(&block).and_then(|list| {
            list.iter()
                .filter(|c| u64::from(c.sequence) <= self.sequence)
                .max_by_key(|c| c.sequence)
        });
        match copy {
            Some(copy) => self.blocks.read_copy(*copy).ok(),
            None => self.blocks.read(block).ok(),
        }
    }
}

struct Recovery<'v, 'a, 'b> {
    volume: &'v Volume<'a, 'b>,
    limits: &'v MetadataLimits,
    names: Names,
    work: u64,
    bitmaps: BTreeMap<u64, Option<Vec<u8>>>,
    stats: MetadataScanStats,
    out: Vec<DeletedEntry>,
    emitted: BTreeSet<(u64, u32)>,
}

impl Recovery<'_, '_, '_> {
    fn sb(&self) -> &Superblock {
        self.volume.blocks.sb
    }

    fn stop(&self) -> bool {
        self.volume.blocks.ctx.reads.stop.reached()
            || self.work >= self.limits.max_work_bytes
            || self.out.len() >= self.limits.max_entries
    }

    fn filetype(&self) -> bool {
        self.sb().has(INCOMPAT_FILETYPE)
    }

    /// Names from the live directory tree, the slack of each block included.
    fn walk_directories(&mut self) {
        let mut queue = VecDeque::from([(2u64, 0usize)]);
        let mut visited = BTreeSet::from([2u64]);
        let inodes = self.sb().inodes_count;
        while let Some((number, depth)) = queue.pop_front() {
            if self.stop() {
                return;
            }
            let Some((dir_inode, _)) = self.volume.inode(number) else {
                continue;
            };
            if !dir_inode.is_dir() || dir_inode.flags & (FL_INLINE_DATA | FL_ENCRYPT) != 0 {
                continue;
            }
            let want = dir_inode.size.min(self.limits.max_work_bytes);
            let Ok(map) = inode::block_map(
                &self.volume.blocks,
                self.sb(),
                &dir_inode,
                want,
                self.limits.max_runlist_entries,
            ) else {
                continue;
            };
            for run in map.runs.iter().filter(|r| !r.unwritten) {
                for block in run.physical..run.physical + run.len {
                    if self.stop() {
                        return;
                    }
                    self.work = self.work.saturating_add(self.sb().block_size);
                    let Ok(bytes) = self.volume.blocks.read(block) else {
                        continue;
                    };
                    let Some(found) = dir::names(&bytes, self.filetype(), inodes) else {
                        continue;
                    };
                    for name in found {
                        let child = u64::from(name.inode);
                        if !name.deleted
                            && name.file_type == 2
                            && depth < self.limits.max_depth
                            && name.name != b"."
                            && name.name != b".."
                            && visited.insert(child)
                        {
                            queue.push_back((child, depth + 1));
                        }
                        if name.name != b"." && name.name != b".." {
                            self.names.add(
                                name.inode,
                                NOW,
                                name.name,
                                self.limits.max_candidates_usize(),
                            );
                        }
                    }
                }
            }
        }
    }

    /// True when inode `number` with `generation` is a live file now.
    fn live_now(&self, number: u64, generation: u32) -> bool {
        self.volume.inode(number).is_some_and(|(now, _)| {
            now.generation == generation && now.links > 0 && now.dtime == 0 && now.mode != 0
        })
    }

    /// Deleted inodes in the current tables whose map survived.
    fn scan_current(&mut self) -> Vec<Candidate> {
        let sb = self.volume.blocks.sb;
        let per_inode = sb.inode_size;
        let budget = self.limits.max_mft_scan_bytes / per_inode.max(1);
        let mut found = Vec::new();
        let mut scanned = 0u64;
        for number in FIRST_INO..=sb.inodes_count {
            if scanned >= budget || self.stop() {
                self.stats.mft_unscanned = sb.inodes_count + 1 - number;
                break;
            }
            if self.volume.inode_offset(number).is_none() {
                continue;
            }
            scanned += 1;
            let Some((inode, _)) = self.volume.inode(number) else {
                self.stats.mft_skipped += 1;
                continue;
            };
            if !inode.csum_ok {
                self.stats.mft_skipped += 1;
                continue;
            }
            let deleted = inode.links == 0 || inode.dtime != 0;
            if deleted && inode.is_regular() && inode.size > 0 && has_map(&inode) {
                found.push(Candidate {
                    inode,
                    source: SOURCE_INODE,
                    seen: NOW,
                });
            }
        }
        self.stats.mft_scanned = usize::try_from(scanned).unwrap_or(usize::MAX);
        found
    }

    /// Inode-table and directory copies in the journal.
    fn scan_journal(
        &mut self,
        journal: &Journal,
        copies: &BTreeMap<u64, Vec<JournalCopy>>,
    ) -> Vec<Candidate> {
        let sb = self.volume.blocks.sb;
        let tables = inode_tables(self.volume);
        let inodes = sb.inodes_count;
        let mut best: BTreeMap<(u64, u32), Candidate> = BTreeMap::new();
        let _ = journal;
        for (&target, list) in copies {
            for copy in list {
                if self.stop() {
                    return best.into_values().collect();
                }
                self.work = self.work.saturating_add(sb.block_size);
                let Ok(bytes) = self.volume.blocks.read_copy(*copy) else {
                    continue;
                };
                let seen = u64::from(copy.sequence);
                if let Some(first_inode) = table_first_inode(&tables, sb, target) {
                    let len = usize::try_from(sb.inode_size).unwrap_or(256);
                    for (slot, raw) in (0u64..).zip(bytes.chunks_exact(len)) {
                        let number = first_inode + slot;
                        if number < FIRST_INO || number > inodes {
                            continue;
                        }
                        let Some(inode) = inode::parse(sb, number, raw) else {
                            continue;
                        };
                        let live_then = inode.links > 0 && inode.dtime == 0;
                        if !live_then
                            || !inode.csum_ok
                            || !inode.is_regular()
                            || inode.size == 0
                            || !has_map(&inode)
                        {
                            continue;
                        }
                        let key = (number, inode.generation);
                        if best.get(&key).is_some_and(|c| c.seen >= seen) {
                            continue;
                        }
                        if best.len() >= self.limits.max_candidates_usize()
                            && !best.contains_key(&key)
                        {
                            continue;
                        }
                        best.insert(
                            key,
                            Candidate {
                                inode,
                                source: SOURCE_JOURNAL,
                                seen,
                            },
                        );
                    }
                } else if let Some(found) = dir::names(&bytes, self.filetype(), inodes) {
                    for name in found {
                        if name.name != b"." && name.name != b".." {
                            self.names.add(
                                name.inode,
                                seen,
                                name.name,
                                self.limits.max_candidates_usize(),
                            );
                        }
                    }
                }
            }
        }
        best.into_values()
            .filter(|c| !self.live_now(c.inode.number, c.inode.generation))
            .collect()
    }

    fn bitmap_used(&mut self, block: u64) -> Option<bool> {
        let sb = self.volume.blocks.sb;
        let rel = block.checked_sub(sb.first_data_block)?;
        let group = rel / sb.blocks_per_group;
        if !self.bitmaps.contains_key(&group) {
            if self.bitmaps.len() >= MAX_CACHED_BITMAPS {
                self.bitmaps.clear();
            }
            let desc = self.volume.groups.get(usize::try_from(group).ok()?)?;
            let mut stats = super::groups::FreeStats::default();
            let bitmap = super::groups::group_bitmap(&self.volume.blocks, group, desc, &mut stats);
            self.bitmaps.insert(group, bitmap);
        }
        let bitmap = self.bitmaps.get(&group)?.as_deref()?;
        let cluster = (block - sb.group_first_block(group)) / sb.blocks_per_cluster;
        Some(super::groups::bit_set(bitmap, cluster))
    }

    fn entry(
        &mut self,
        cand: &Candidate,
        copies: &BTreeMap<u64, Vec<JournalCopy>>,
    ) -> Option<DeletedEntry> {
        let sb = self.volume.blocks.sb;
        let inode = &cand.inode;
        if inode.size < self.limits.min_size || inode.flags & FL_ENCRYPT != 0 {
            return None;
        }
        let mut entry = DeletedEntry::new(cand.source);
        let want = inode.size.min(self.limits.max_entry_bytes);
        if inode.flags & FL_INLINE_DATA != 0 {
            let len = usize::try_from(inode.size)
                .ok()
                .filter(|&n| n <= inode.block.len())?;
            let bytes = inode.block.get(..len)?.to_vec();
            if !FileType::head_is_known(&bytes) {
                return None;
            }
            entry.pieces.push(MetadataPiece {
                kind: MetadataPieceKind::Resident,
                physical_start: None,
                volume_offset: 0,
                length: inode.size,
                resident_bytes: Some(bytes),
            });
        } else {
            let map = if cand.seen == NOW {
                inode::block_map(
                    &self.volume.blocks,
                    sb,
                    inode,
                    want,
                    self.limits.max_runlist_entries,
                )
            } else {
                let source = AsOf {
                    blocks: &self.volume.blocks,
                    copies,
                    sequence: cand.seen,
                };
                inode::block_map(&source, sb, inode, want, self.limits.max_runlist_entries)
            }
            .ok()?;
            self.work = self
                .work
                .saturating_add(sb.block_size.saturating_mul(map.runs.len() as u64));
            if !self.pieces(&mut entry, &map, inode.size)? {
                return None;
            }
            if map.incomplete {
                entry.notes.push(NOTE_MAP_INCOMPLETE.to_string());
            }
            if map.csum_errors > 0 {
                entry.notes.push(NOTE_EXTENT_CSUM.to_string());
            }
            self.overwritten(&mut entry, &map, want);
        }
        let name = self
            .names
            .pick(inode.number, cand.seen)
            .map(|n| String::from_utf8_lossy(n).into_owned());
        entry.name = name.and_then(|n| sanitize_name(&n, self.limits.max_name_bytes));
        entry.mtime = (inode.mtime > 0).then(|| crate::util::iso8601_utc(u64::from(inode.mtime)));
        entry.record_offset = self.volume.inode_offset(inode.number);
        entry.record_number = Some(inode.number);
        if cand.source == SOURCE_JOURNAL {
            entry.notes.push(NOTE_FROM_JOURNAL.to_string());
        }
        Some(entry)
    }

    /// Turn the runs into pieces and check the file's first bytes. `None` on a
    /// read error under `--on-read-error abort`; `Some(false)` when the file
    /// does not start with a known signature.
    fn pieces(&mut self, entry: &mut DeletedEntry, map: &BlockMap, size: u64) -> Option<bool> {
        let sb = self.volume.blocks.sb;
        let blocks = &self.volume.blocks;
        let want = size.min(self.limits.max_entry_bytes);
        let mut logical_bytes = 0u64;
        let mut in_volume = size;
        for run in &map.runs {
            let start = run.logical.saturating_mul(sb.block_size);
            if start >= want {
                break;
            }
            if start > logical_bytes {
                push_piece(
                    entry,
                    MetadataPieceKind::Sparse,
                    None,
                    logical_bytes,
                    start - logical_bytes,
                );
            }
            let len = run.len.saturating_mul(sb.block_size).min(want - start);
            if run.unwritten {
                push_piece(entry, MetadataPieceKind::Sparse, None, start, len);
            } else {
                let last = run.physical + (len.div_ceil(sb.block_size)).saturating_sub(1);
                match (blocks.offset_of(run.physical), blocks.offset_of(last)) {
                    (Some(at), Some(_)) => {
                        push_piece(entry, MetadataPieceKind::Physical, Some(at), start, len);
                    }
                    _ => {
                        in_volume = start;
                        break;
                    }
                }
            }
            logical_bytes = start + len;
        }
        let readable = entry.clip_readable(size, in_volume, self.limits.max_entry_bytes);
        if logical_bytes < readable {
            push_piece(
                entry,
                MetadataPieceKind::Sparse,
                None,
                logical_bytes,
                readable - logical_bytes,
            );
        }
        trim_pieces(entry, readable);
        let first = entry.pieces.first()?;
        if first.kind != MetadataPieceKind::Physical || first.volume_offset != 0 {
            return Some(false);
        }
        let at = first.physical_start?;
        let head_len = usize::try_from(first.length.min(512)).ok()?;
        let head = self
            .volume
            .blocks
            .ctx
            .read_or_unreadable(at, head_len)
            .ok()?
            .unwrap_or_default();
        Some(FileType::head_is_known(&head))
    }

    fn overwritten(&mut self, entry: &mut DeletedEntry, map: &BlockMap, want: u64) {
        let sb = self.volume.blocks.sb;
        let mut used = 0u64;
        let mut unknown = false;
        let want_blocks = want.div_ceil(sb.block_size);
        for run in map.runs.iter().filter(|r| !r.unwritten) {
            for index in 0..run.len {
                if run.logical + index >= want_blocks {
                    break;
                }
                match self.bitmap_used(run.physical + index) {
                    Some(true) => used += 1,
                    Some(false) => {}
                    None => unknown = true,
                }
            }
        }
        entry.overwritten_clusters = used / sb.blocks_per_cluster.max(1)
            + u64::from(!used.is_multiple_of(sb.blocks_per_cluster.max(1)));
        if used > 0 {
            entry.notes.push("bitmap_cluster_allocated".to_string());
        }
        if unknown {
            entry.allocation_unknown = true;
            entry.notes.push("allocation_state_unknown".to_string());
        }
    }
}

fn push_piece(
    entry: &mut DeletedEntry,
    kind: MetadataPieceKind,
    at: Option<u64>,
    offset: u64,
    len: u64,
) {
    if len == 0 {
        return;
    }
    if let Some(last) = entry.pieces.last_mut() {
        let joins = last.kind == kind
            && last.volume_offset + last.length == offset
            && match (last.physical_start, at) {
                (Some(prev), Some(next)) => prev + last.length == next,
                (None, None) => true,
                _ => false,
            };
        if joins {
            last.length += len;
            return;
        }
    }
    entry.pieces.push(MetadataPiece {
        kind,
        physical_start: at,
        volume_offset: offset,
        length: len,
        resident_bytes: None,
    });
}

fn trim_pieces(entry: &mut DeletedEntry, readable: u64) {
    entry.pieces.retain(|p| p.volume_offset < readable);
    if let Some(last) = entry.pieces.last_mut() {
        last.length = last.length.min(readable - last.volume_offset);
    }
}

fn has_map(inode: &Inode) -> bool {
    if inode.flags & FL_INLINE_DATA != 0 {
        return true;
    }
    if inode.flags & inode::FL_EXTENTS != 0 {
        inode::has_extent_root(inode)
    } else {
        inode::has_block_pointers(inode)
    }
}

/// `(first block, block count, first inode number)` of each inode table.
fn inode_tables(volume: &Volume<'_, '_>) -> Vec<(u64, u64, u64)> {
    let sb = volume.blocks.sb;
    let len = sb
        .inodes_per_group
        .saturating_mul(sb.inode_size)
        .div_ceil(sb.block_size);
    let mut tables: Vec<_> = (0u64..)
        .zip(&volume.groups)
        .filter(|(_, d)| d.inode_table != 0)
        .map(|(g, d)| (d.inode_table, len, g * sb.inodes_per_group + 1))
        .collect();
    tables.sort_unstable();
    tables
}

/// First inode number held by `block`, if it lies in an inode table.
fn table_first_inode(tables: &[(u64, u64, u64)], sb: &Superblock, block: u64) -> Option<u64> {
    let index = tables.partition_point(|t| t.0 <= block).checked_sub(1)?;
    let &(start, len, first) = tables.get(index)?;
    let rel = block.checked_sub(start).filter(|&r| r < len)?;
    Some(first + rel * (sb.block_size / sb.inode_size.max(1)))
}

impl MetadataLimits {
    fn max_candidates_usize(&self) -> usize {
        usize::try_from(self.max_candidates).unwrap_or(usize::MAX)
    }
}

/// Recover deleted files of the volume read through `boot_at` (a backup
/// superblock) or the primary superblock.
pub fn deleted_entries(
    ctx: &VolumeCtx<'_>,
    boot_at: Option<u64>,
    limits: &MetadataLimits,
) -> Result<DeletedEntries> {
    let sb = read_superblock(ctx, superblock_at(ctx, boot_at))?;
    let volume = Volume::open(ctx, &sb)?;
    let mut recovery = Recovery {
        volume: &volume,
        limits,
        names: Names::default(),
        work: 0,
        bitmaps: BTreeMap::new(),
        stats: MetadataScanStats::default(),
        out: Vec::new(),
        emitted: BTreeSet::new(),
    };
    let copies = match volume.journal() {
        Ok(journal) if sb.has_journal() && !sb.external_journal => {
            let scan = journal::scan(&volume.blocks, &journal, limits.max_work_bytes);
            recovery.work = recovery
                .work
                .saturating_add(scan.headers_seen.saturating_mul(sb.block_size));
            Some((journal, journal::committed_copies(&scan)))
        }
        _ => None,
    };
    recovery.walk_directories();
    let mut candidates = recovery.scan_current();
    let empty = BTreeMap::new();
    if let Some((journal, copies)) = &copies {
        candidates.extend(recovery.scan_journal(journal, copies));
    }
    let copies = copies.as_ref().map_or(&empty, |(_, c)| c);
    for cand in &candidates {
        if recovery.out.len() >= limits.max_entries || volume.blocks.ctx.reads.stop.reached() {
            break;
        }
        let key = (cand.inode.number, cand.inode.generation);
        if recovery.emitted.contains(&key) {
            continue;
        }
        if let Some(entry) = recovery.entry(cand, copies) {
            recovery.emitted.insert(key);
            recovery.out.push(entry);
        }
    }
    Ok(DeletedEntries {
        entries: recovery.out,
        scan: recovery.stats,
    })
}

/// Bounded parser entry point for the `ext4_metadata` fuzz target.
#[doc(hidden)]
pub fn deleted_entries_fuzz(image: &[u8], limits: &MetadataLimits) -> Vec<DeletedEntry> {
    let source = crate::fs::fat32::SliceSource { data: image };
    let ctx = VolumeCtx {
        source: &source,
        offset: 0,
        max_len: image.len() as u64,
        partition_index: None,
        partition_type: None,
        reads: Default::default(),
        fat: None,
    };
    deleted_entries(&ctx, None, limits)
        .map(|found| found.entries)
        .unwrap_or_default()
}
