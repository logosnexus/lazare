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
//! Names come from directory blocks: every directory block copy in the journal
//! and, once the deleted inodes are known, the current directory tree with the
//! slack of its live entries.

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

/// D-475: the cached block bitmaps, evicted oldest first.
#[derive(Default)]
struct BitmapCache {
    by_group: BTreeMap<u64, Option<Vec<u8>>>,
    order: VecDeque<u64>,
}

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

/// What a live directory entry says its inode is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildKind {
    Dir,
    Other,
    /// No file type in the entry: only the inode can tell.
    Unknown,
}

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
        // D-477: with no copy old enough, the block comes from its home
        // location, not from the replayed overlay, which holds only copies
        // newer than the inode copy being mapped.
        match copy {
            Some(copy) => self.blocks.read_copy(*copy).ok(),
            None => self.blocks.read_disk(block).ok(),
        }
    }
}

struct Recovery<'v, 'a, 'b> {
    volume: &'v Volume<'a, 'b>,
    limits: &'v MetadataLimits,
    names: Names,
    /// Bytes read by the current stage. Every stage starts at zero (D-831):
    /// with one budget for all of them, the first left the others nothing on
    /// a large volume.
    work: u64,
    bitmaps: BitmapCache,
    stats: MetadataScanStats,
    out: Vec<DeletedEntry>,
    emitted: BTreeSet<(u64, u32)>,
}

impl Recovery<'_, '_, '_> {
    fn sb(&self) -> &Superblock {
        self.volume.blocks.sb
    }

    fn halted(&self) -> bool {
        self.volume.blocks.ctx.reads.stop.reached()
    }

    fn stop(&self) -> bool {
        self.halted()
            || self.work >= self.limits.max_mft_scan_bytes
            || self.out.len() >= self.limits.max_entries
    }

    fn filetype(&self) -> bool {
        self.sb().has(INCOMPAT_FILETYPE)
    }

    /// Tree or indirect blocks a map may still read, from the work budget
    /// (D-473).
    fn node_allowance(&self) -> usize {
        let left = self.limits.max_mft_scan_bytes.saturating_sub(self.work);
        usize::try_from(left / self.sb().block_size.max(1)).unwrap_or(usize::MAX)
    }

    /// Charge `blocks` block reads to the work budget.
    fn charge(&mut self, blocks: u64) {
        self.work = self
            .work
            .saturating_add(blocks.saturating_mul(self.sb().block_size));
    }

    /// Read inode `number` now, charging the block read (D-474).
    fn read_inode(&mut self, number: u64) -> Option<Inode> {
        self.charge(1);
        self.volume.inode(number).map(|(inode, _)| inode)
    }

    /// Names of the inodes in `wanted` from the live directory tree, the slack
    /// of each block included. The directories left unread are counted.
    ///
    /// D-474: every inode and directory block read is charged to the work
    /// budget, the queue and the visited set hold at most `max_candidates`
    /// directories, and a volume without file types in its entries (classic
    /// ext2) is descended through each live child's own inode.
    ///
    /// D-579: the budget and the stop are checked before each child's inode
    /// is read, not only per directory, and a child found not to be a
    /// directory is remembered (up to `max_candidates`), so a directory that
    /// names one inode many times reads it once.
    fn walk_directories(&mut self, wanted: &BTreeSet<u64>) {
        self.work = 0;
        self.stats.dirs_unread = self.unread_after_walk(wanted);
    }

    fn unread_after_walk(&mut self, wanted: &BTreeSet<u64>) -> u64 {
        let mut unread = 0u64;
        let mut queue = VecDeque::from([(2u64, 0usize)]);
        let mut visited = BTreeSet::from([2u64]);
        let mut not_dirs = BTreeSet::new();
        let cap = self.limits.max_candidates_usize();
        while let Some((number, depth)) = queue.pop_front() {
            if self.stop() {
                return unread + queue.len() as u64 + 1;
            }
            let Some(dir_inode) = self.read_inode(number) else {
                continue;
            };
            if !dir_inode.is_dir() || dir_inode.flags & (FL_INLINE_DATA | FL_ENCRYPT) != 0 {
                continue;
            }
            for (child, name) in self.directory_names(&dir_inode, wanted) {
                if visited.contains(&child) || not_dirs.contains(&child) {
                    continue;
                }
                if depth >= self.limits.max_depth || visited.len() >= cap {
                    unread += u64::from(name == ChildKind::Dir);
                    continue;
                }
                let descend = match name {
                    ChildKind::Dir => true,
                    ChildKind::Unknown => {
                        if self.stop() {
                            return unread + queue.len() as u64 + 1;
                        }
                        let is_dir = self.read_inode(child).is_some_and(|i| i.is_dir());
                        if !is_dir && not_dirs.len() < cap {
                            not_dirs.insert(child);
                        }
                        is_dir
                    }
                    ChildKind::Other => false,
                };
                if descend && visited.insert(child) {
                    queue.push_back((child, depth + 1));
                }
            }
        }
        // The last directory may have ended at the budget.
        unread.max(u64::from(self.stop()))
    }

    /// The names in the blocks of one directory, those of the inodes in
    /// `wanted` recorded in [`Names`], and the live children that may be
    /// directories.
    fn directory_names(
        &mut self,
        dir_inode: &Inode,
        wanted: &BTreeSet<u64>,
    ) -> Vec<(u64, ChildKind)> {
        let inodes = self.sb().inodes_count;
        let want = dir_inode.size.min(self.limits.max_mft_scan_bytes);
        let Ok(map) = inode::block_map(
            &self.volume.blocks,
            self.sb(),
            dir_inode,
            want,
            self.limits.max_runlist_entries,
            self.node_allowance(),
        ) else {
            return Vec::new();
        };
        self.charge(map.nodes_read as u64);
        let mut children = Vec::new();
        for run in map.runs.iter().filter(|r| !r.unwritten) {
            for block in run.physical..run.physical + run.len {
                if self.stop() {
                    return children;
                }
                self.charge(1);
                let Ok(bytes) = self.volume.blocks.read(block) else {
                    continue;
                };
                let Some(found) = dir::names(&bytes, self.filetype(), inodes) else {
                    continue;
                };
                for name in found {
                    if name.name == b"." || name.name == b".." {
                        continue;
                    }
                    if !name.deleted {
                        let kind = match (self.filetype(), name.file_type) {
                            (false, _) => ChildKind::Unknown,
                            (true, 2) => ChildKind::Dir,
                            _ => ChildKind::Other,
                        };
                        if kind != ChildKind::Other {
                            children.push((u64::from(name.inode), kind));
                        }
                    }
                    if wanted.contains(&u64::from(name.inode)) {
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
        children
    }

    /// True when inode `number` with `generation` is a live file now.
    ///
    /// D-579: the inode read is charged to the work budget like every other.
    fn live_now(&mut self, number: u64, generation: u32) -> bool {
        self.read_inode(number).is_some_and(|now| {
            now.generation == generation && now.links > 0 && now.dtime == 0 && now.mode != 0
        })
    }

    /// Deleted inodes in the current tables whose map survived.
    ///
    /// D-472: a slot that holds no inode (its group is uninitialised, past
    /// the used part of its table, or has no usable descriptor) skips the
    /// rest of its group at once, so the loop costs one step per group plus
    /// one per inode read, whatever the declared inode count.
    ///
    /// D-580: the table is read a block at a time, and `max_mft_scan_bytes`
    /// counts the bytes of those block reads, so each block is read once
    /// for all the inodes it holds instead of once per inode.
    fn scan_current(&mut self) -> Vec<Candidate> {
        let sb = self.volume.blocks.sb;
        let base = self.volume.blocks.ctx.offset;
        let mut found = Vec::new();
        let mut scanned = 0u64;
        let mut read_bytes = 0u64;
        let mut cached: Option<(u64, Option<Vec<u8>>)> = None;
        let mut number = FIRST_INO;
        while number <= sb.inodes_count {
            if self.halted() {
                self.stats.mft_unscanned = sb.inodes_count + 1 - number;
                break;
            }
            let Some(at) = self.volume.inode_offset(number) else {
                let group = (number - 1) / sb.inodes_per_group;
                number = (group + 1)
                    .saturating_mul(sb.inodes_per_group)
                    .saturating_add(1)
                    .max(number + 1);
                continue;
            };
            let block = (at - base) / sb.block_size;
            if cached.as_ref().is_none_or(|(b, _)| *b != block) {
                // The table scan has its own budget, `max_mft_scan_bytes`.
                if read_bytes.saturating_add(sb.block_size) > self.limits.max_mft_scan_bytes {
                    self.stats.mft_unscanned = sb.inodes_count + 1 - number;
                    break;
                }
                read_bytes += sb.block_size;
                cached = Some((block, self.volume.blocks.read(block).ok()));
            }
            scanned += 1;
            let current = number;
            number += 1;
            let within = usize::try_from((at - base) % sb.block_size).unwrap_or(usize::MAX);
            let len = usize::try_from(sb.inode_size).unwrap_or(usize::MAX);
            let inode = cached
                .as_ref()
                .and_then(|(_, bytes)| bytes.as_deref())
                .and_then(|bytes| bytes.get(within..within.saturating_add(len)))
                .and_then(|raw| inode::parse(sb, current, raw));
            let Some(inode) = inode else {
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
        // D-579: once the budget or the stop is reached no inode is read to
        // check a candidate; the candidates left are kept unchecked, and the
        // candidate loop, which stops at the same point, reports them as not
        // examined without emitting any of them.
        let mut out = Vec::new();
        for cand in best.into_values() {
            if self.stop() || !self.live_now(cand.inode.number, cand.inode.generation) {
                out.push(cand);
            }
        }
        out
    }

    /// D-475: each bitmap read is charged to the work budget, and a full
    /// cache drops its oldest bitmap only, so runs that alternate between
    /// many groups do not read every bitmap again.
    fn bitmap_used(&mut self, block: u64) -> Option<bool> {
        let sb = self.volume.blocks.sb;
        let rel = block.checked_sub(sb.first_data_block)?;
        let group = rel / sb.blocks_per_group;
        if !self.bitmaps.by_group.contains_key(&group) {
            if self.bitmaps.order.len() >= MAX_CACHED_BITMAPS {
                if let Some(old) = self.bitmaps.order.pop_front() {
                    self.bitmaps.by_group.remove(&old);
                }
            }
            let desc = self.volume.groups.get(usize::try_from(group).ok()?)?;
            let mut stats = super::groups::FreeStats::default();
            self.charge(1);
            let bitmap = super::groups::group_bitmap(
                &self.volume.blocks,
                &self.volume.meta,
                group,
                desc,
                &mut stats,
            );
            self.bitmaps.by_group.insert(group, bitmap);
            self.bitmaps.order.push_back(group);
        }
        let bitmap = self.bitmaps.by_group.get(&group)?.as_deref()?;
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
            // D-473: the tree walk may read what the work budget leaves, and
            // every node it read is charged.
            let nodes = self.node_allowance();
            let runs = self.limits.max_runlist_entries;
            let map = if cand.seen == NOW {
                inode::block_map(&self.volume.blocks, sb, inode, want, runs, nodes)
            } else {
                let source = AsOf {
                    blocks: &self.volume.blocks,
                    copies,
                    sequence: cand.seen,
                };
                inode::block_map(&source, sb, inode, want, runs, nodes)
            }
            .ok()?;
            self.charge(map.nodes_read as u64);
            self.charge(map.runs.len() as u64);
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
        let mut readable = entry.clip_readable(size, in_volume, self.limits.max_entry_bytes);
        // D-685: past the last run of a map that stopped early (a node out
        // of range, unreadable or over a cap) the bytes are unknown, not a
        // hole: the entry ends with its last run instead of a made-up
        // zero-filled tail.
        if map.incomplete {
            readable = readable.min(logical_bytes);
        }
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
        // D-684: the runs never overlap, so this visits each of the at most
        // `want_blocks` blocks once; it still polls the deadline and the
        // interrupt, and what it did not reach is left unknown.
        'runs: for run in map.runs.iter().filter(|r| !r.unwritten) {
            for index in 0..run.len {
                if run.logical + index >= want_blocks {
                    break;
                }
                if self.volume.blocks.ctx.reads.stop.reached() {
                    unknown = true;
                    break 'runs;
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
    let len = sb.inode_table_blocks();
    // D-471: only a usable descriptor says where an inode table is.
    let mut tables: Vec<_> = (0u64..)
        .zip(&volume.groups)
        .filter(|(_, d)| d.usable())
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
        bitmaps: BitmapCache::default(),
        stats: MetadataScanStats::default(),
        out: Vec::new(),
        emitted: BTreeSet::new(),
    };
    let copies = match volume.journal() {
        Ok(journal) if sb.has_journal() && !sb.external_journal => {
            let budget = journal::LogBudget {
                read_bytes: limits.max_mft_scan_bytes,
                memory: limits.max_work_bytes,
            };
            let scan = journal::scan(&volume.blocks, &journal, budget);
            recovery.stats.journal_cut = scan.capped;
            Some((journal, journal::committed_copies(&scan)))
        }
        _ => None,
    };
    let mut candidates = recovery.scan_current();
    let empty = BTreeMap::new();
    if let Some((journal, copies)) = &copies {
        candidates.extend(recovery.scan_journal(journal, copies));
    }
    let copies = copies.as_ref().map_or(&empty, |(_, c)| c);
    let wanted: BTreeSet<u64> = candidates.iter().map(|c| c.inode.number).collect();
    if !wanted.is_empty() {
        recovery.walk_directories(&wanted);
    }
    recovery.work = 0;
    for (index, cand) in candidates.iter().enumerate() {
        // D-473: the work budget, the deadline and the entry limit all end
        // the loop, and the candidates left are reported as not examined.
        if recovery.stop() {
            let left = (candidates.len() - index) as u64;
            recovery.stats.mft_unscanned = recovery.stats.mft_unscanned.saturating_add(left);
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
        claims: Vec::new(),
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

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn superblock() -> Superblock {
        let mut buf = vec![0u8; 1024];
        buf[0x38..0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
        buf[0x00..0x04].copy_from_slice(&128u32.to_le_bytes()); // inodes
        buf[0x04..0x08].copy_from_slice(&64u32.to_le_bytes()); // blocks
        buf[0x14..0x18].copy_from_slice(&1u32.to_le_bytes()); // first data block
        buf[0x20..0x24].copy_from_slice(&8192u32.to_le_bytes()); // blocks per group
        buf[0x24..0x28].copy_from_slice(&8192u32.to_le_bytes());
        buf[0x28..0x2C].copy_from_slice(&128u32.to_le_bytes()); // inodes per group
        buf[0x4C..0x50].copy_from_slice(&1u32.to_le_bytes()); // rev
        buf[0x58..0x5A].copy_from_slice(&128u16.to_le_bytes()); // inode size
        Superblock::parse(&buf).unwrap()
    }

    #[test]
    fn d477_a_tree_block_with_no_old_enough_copy_is_read_from_disk() {
        // Block 10 holds 0xAA on disk; the replayed overlay maps it to a
        // newer journal copy at block 20 (0xBB). Mapping an inode copy of
        // sequence 5 must not see that newer copy.
        let mut image = vec![0u8; 64 * 1024];
        image[10 * 1024..11 * 1024].fill(0xAA);
        image[20 * 1024..21 * 1024].fill(0xBB);
        let source = crate::fs::fat32::SliceSource { data: &image };
        let ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: image.len() as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let sb = superblock();
        let copy = JournalCopy {
            at: 20 * 1024,
            escaped: false,
            sequence: 9,
        };
        let mut overlay = super::super::reader::Overlay::default();
        overlay.blocks.insert(10, copy);
        let blocks = Blocks {
            ctx: &ctx,
            sb: &sb,
            overlay: Some(overlay),
        };
        let copies = BTreeMap::new();
        let as_of = AsOf {
            blocks: &blocks,
            copies: &copies,
            sequence: 5,
        };
        assert_eq!(as_of.node(10).unwrap()[0], 0xAA);
        let mut copies = BTreeMap::new();
        copies.insert(10, vec![copy]);
        let as_of = AsOf {
            blocks: &blocks,
            copies: &copies,
            sequence: 9,
        };
        assert_eq!(as_of.node(10).unwrap()[0], 0xBB);
    }

    /// An image source that counts its reads.
    struct Counting {
        data: Vec<u8>,
        reads: std::sync::atomic::AtomicU64,
    }

    impl crate::io::ImageSource for Counting {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(self.data.len());
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    fn fixture(name: &str) -> Vec<u8> {
        use std::io::Read;
        let path = format!(
            "{}/tests/fixtures/ext4/{name}.img.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap())
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    #[test]
    fn d579_journal_candidates_are_not_checked_past_the_work_budget() {
        // Reading every journal copy spends the budget exactly; checking
        // whether each candidate is live now would read its inode past it.
        let source = Counting {
            data: fixture("ext4_kernel"),
            reads: Default::default(),
        };
        let ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: source.data.len() as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let sb = read_superblock(&ctx, superblock_at(&ctx, None)).unwrap();
        let volume = Volume::open(&ctx, &sb).unwrap();
        let journal = volume.journal().unwrap();
        let budget = journal::LogBudget {
            read_bytes: 1 << 30,
            memory: 1 << 30,
        };
        let scan = journal::scan(&volume.blocks, &journal, budget);
        let copies = journal::committed_copies(&scan);
        let n_copies: u64 = copies.values().map(|list| list.len() as u64).sum();
        let run = |limits: &MetadataLimits, work: u64| {
            let mut recovery = Recovery {
                volume: &volume,
                limits,
                names: Names::default(),
                work,
                bitmaps: BitmapCache::default(),
                stats: MetadataScanStats::default(),
                out: Vec::new(),
                emitted: BTreeSet::new(),
            };
            source.reads.store(0, std::sync::atomic::Ordering::Relaxed);
            let found = recovery.scan_journal(&journal, &copies);
            let reads = source.reads.load(std::sync::atomic::Ordering::Relaxed);
            (found.len(), reads, recovery.work)
        };
        let limits = crate::fs::DEFAULT_METADATA_LIMITS;
        let (found, reads, _) = run(&limits, 0);
        assert!(found > 0, "ext4_kernel has journal candidates");
        assert!(reads > n_copies, "{reads} reads for {n_copies} copies");
        let spent = limits.max_mft_scan_bytes - n_copies * sb.block_size;
        let (_, reads, work) = run(&limits, spent);
        assert_eq!(work, limits.max_mft_scan_bytes);
        assert_eq!(reads, n_copies);
    }

    /// `ext2_nofiletype` with its root directory (block 76, 1 KiB) rewritten
    /// to `.`, `..` and 83 more names, the inode of each from `inode(i)`.
    fn root_naming(inode: impl Fn(u32) -> u32) -> Vec<u8> {
        let mut bytes = fixture("ext2_nofiletype");
        let root = &mut bytes[76 * 1024..77 * 1024];
        assert_eq!(&root[..4], &2u32.to_le_bytes());
        root.fill(0);
        let mut at = 0usize;
        let mut put = |ino: u32, name: &[u8], len: usize| {
            root[at..at + 4].copy_from_slice(&ino.to_le_bytes());
            root[at + 4..at + 6].copy_from_slice(&u16::try_from(len).unwrap().to_le_bytes());
            root[at + 6..at + 8].copy_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
            root[at + 8..at + 8 + name.len()].copy_from_slice(name);
            at += len;
        };
        put(2, b".", 12);
        put(2, b"..", 12);
        for i in 0..83u32 {
            let len = if i == 82 { 1024 - 24 - 82 * 12 } else { 12 };
            put(inode(i), format!("f{i:03}").as_bytes(), len);
        }
        bytes
    }

    /// Walk the directories of `data` for the name of inode 12: the reads it
    /// took and the directories it left.
    fn walk(data: Vec<u8>, max_mft_scan_bytes: u64) -> (u64, u64) {
        let source = Counting {
            data,
            reads: Default::default(),
        };
        let ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: source.data.len() as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let limits = MetadataLimits {
            max_mft_scan_bytes,
            ..crate::fs::DEFAULT_METADATA_LIMITS
        };
        let sb = read_superblock(&ctx, superblock_at(&ctx, None)).unwrap();
        let volume = Volume::open(&ctx, &sb).unwrap();
        let mut recovery = Recovery {
            volume: &volume,
            limits: &limits,
            names: Names::default(),
            // What another stage has read is not the walk's (D-831).
            work: limits.max_mft_scan_bytes,
            bitmaps: BitmapCache::default(),
            stats: MetadataScanStats::default(),
            out: Vec::new(),
            emitted: BTreeSet::new(),
        };
        source.reads.store(0, std::sync::atomic::Ordering::Relaxed);
        recovery.walk_directories(&BTreeSet::from([12]));
        assert!(recovery.names.by_inode.keys().all(|&inode| inode == 12));
        let reads = source.reads.load(std::sync::atomic::Ordering::Relaxed);
        (reads, recovery.stats.dirs_unread)
    }

    #[test]
    fn d579_the_directory_walk_reads_no_child_inode_past_its_budget() {
        // No file types, so each live name's inode is read to see whether it
        // is a directory: 83 names of 83 different inodes. With three blocks
        // of budget (the root inode, its block and one child) the walk stops
        // there and says so.
        let (all, unread) = walk(root_naming(|i| 20 + i), 1 << 26);
        assert!(all >= 83, "{all}");
        assert_eq!(unread, 0);
        let (few, unread) = walk(root_naming(|i| 20 + i), 3 * 1024);
        assert!(few <= 4, "{few}");
        assert_eq!(unread, 1);
        // 83 names of one file: its inode is read once.
        let (once, unread) = walk(root_naming(|_| 12), 1 << 26);
        assert!(once <= 4, "{once}");
        assert_eq!(unread, 0);
    }

    #[test]
    fn d585_each_block_bitmap_is_read_and_charged_once() {
        // D-475: ext4_uninit has four groups of 2048 blocks. Looking up blocks
        // of groups 0 and 2 again and again reads and charges each bitmap
        // once.
        let source = Counting {
            data: fixture("ext4_uninit"),
            reads: Default::default(),
        };
        let ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: source.data.len() as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let sb = read_superblock(&ctx, superblock_at(&ctx, None)).unwrap();
        let volume = Volume::open(&ctx, &sb).unwrap();
        let limits = crate::fs::DEFAULT_METADATA_LIMITS;
        let mut recovery = Recovery {
            volume: &volume,
            limits: &limits,
            names: Names::default(),
            work: 0,
            bitmaps: BitmapCache::default(),
            stats: MetadataScanStats::default(),
            out: Vec::new(),
            emitted: BTreeSet::new(),
        };
        source.reads.store(0, std::sync::atomic::Ordering::Relaxed);
        // Block 100 is the inode table (in use); 5000 is used by the
        // journal in group 2, 5200 is free there.
        for _ in 0..10 {
            assert_eq!(recovery.bitmap_used(100), Some(true));
            assert_eq!(recovery.bitmap_used(5000), Some(true));
            assert_eq!(recovery.bitmap_used(5200), Some(false));
        }
        assert_eq!(recovery.work, 2 * sb.block_size);
        assert_eq!(source.reads.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(recovery.bitmaps.order.len(), 2);
    }

    /// Open `ext4_uninit` under `stop` and run `body` on a fresh recovery.
    fn with_uninit(
        stop: crate::fs::MetadataStop<'_>,
        body: impl FnOnce(&mut Recovery<'_, '_, '_>),
    ) {
        let data = fixture("ext4_uninit");
        let source = crate::fs::fat32::SliceSource { data: &data };
        let mut ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: data.len() as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let sb = read_superblock(&ctx, superblock_at(&ctx, None)).unwrap();
        ctx.reads.stop = stop;
        let volume = Volume::open(&ctx, &sb).unwrap();
        let limits = crate::fs::DEFAULT_METADATA_LIMITS;
        let mut recovery = Recovery {
            volume: &volume,
            limits: &limits,
            names: Names::default(),
            work: 0,
            bitmaps: BitmapCache::default(),
            stats: MetadataScanStats::default(),
            out: Vec::new(),
            emitted: BTreeSet::new(),
        };
        body(&mut recovery);
    }

    fn one_run_map(physical: u64, len: u64, incomplete: bool) -> BlockMap {
        BlockMap {
            runs: vec![inode::Run {
                logical: 0,
                physical,
                len,
                unwritten: false,
            }],
            incomplete,
            ..BlockMap::default()
        }
    }

    /// D-684: the overwrite check polls the deadline and interrupt; once
    /// either is reached the blocks it did not look at leave the overwrite
    /// state unknown instead of "not overwritten".
    #[test]
    fn d684_the_overwrite_check_stops_at_the_deadline() {
        let now = crate::fs::MetadataStop {
            deadline: Some(std::time::Instant::now()),
            interrupt: None,
        };
        with_uninit(now, |recovery| {
            let block = recovery.sb().block_size;
            let map = one_run_map(5200, 4, false);
            let mut entry = DeletedEntry::new(SOURCE_INODE);
            recovery.overwritten(&mut entry, &map, 4 * block);
            assert!(entry.allocation_unknown, "{:?}", entry.notes);
            assert_eq!(recovery.work, 0, "a bitmap was read past the deadline");
        });
        // The control: with no deadline the free blocks are checked.
        with_uninit(crate::fs::MetadataStop::default(), |recovery| {
            let block = recovery.sb().block_size;
            let map = one_run_map(5200, 4, false);
            let mut entry = DeletedEntry::new(SOURCE_INODE);
            recovery.overwritten(&mut entry, &map, 4 * block);
            assert!(!entry.allocation_unknown, "{:?}", entry.notes);
            assert_eq!(entry.overwritten_clusters, 0);
        });
    }

    /// D-685: bytes past the last run of a map that stopped early are not
    /// known to be a hole, so no zero-filled tail is made up for them; a
    /// complete map still ends in a sparse tail, as the kernel reads it.
    #[test]
    fn d685_an_incomplete_map_gets_no_zero_filled_tail() {
        with_uninit(crate::fs::MetadataStop::default(), |recovery| {
            let block = recovery.sb().block_size;
            let mut entry = DeletedEntry::new(SOURCE_INODE);
            recovery.pieces(&mut entry, &one_run_map(5200, 2, true), 8 * block);
            assert!(
                entry
                    .pieces
                    .iter()
                    .all(|p| p.kind == MetadataPieceKind::Physical),
                "{:?}",
                entry.pieces
            );
            let covered: u64 = entry.pieces.iter().map(|p| p.length).sum();
            assert_eq!(covered, 2 * block);
            let mut entry = DeletedEntry::new(SOURCE_INODE);
            recovery.pieces(&mut entry, &one_run_map(5200, 2, false), 8 * block);
            let last = entry.pieces.last().unwrap();
            assert_eq!(last.kind, MetadataPieceKind::Sparse);
            assert_eq!(last.volume_offset + last.length, 8 * block);
        });
    }
}
