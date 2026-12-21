//! Deleted files of an XFS volume (D-392 to D-394).
//!
//! Freed inodes are found through each group's inode B+tree, whose records
//! mark every free slot. A freed inode whose literal area still holds its
//! extent records, or the root of its block-map tree, gives the file's blocks
//! back; its size was cleared, so the file runs to the end of its last block
//! and the analyser finds where the content ends. Names come from the
//! leftover entries in directory blocks, found by walking the live tree.

use super::btree::{Shape, Walk, MAX_LEVELS};
use super::dir::{self, Name};
use super::inode::{self, FileMap, Inode, FORMAT_LOCAL};
use super::space::{self, FreeMap};
use super::{be16, be32, crc_ok, Volume};
use crate::fs::{
    sanitize_name, DeletedEntries, DeletedEntry, MetadataLimits, MetadataPiece, MetadataPieceKind,
    MetadataScanStats, VolumeCtx,
};
use crate::signatures::FileType;
use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Source of an entry rebuilt from a freed inode.
pub const SOURCE_INODE: &str = "xfs_inode";
/// Note: the size was cleared with the inode, so the file runs to the end
/// of its last block.
pub const NOTE_SIZE_FROM_EXTENTS: &str = "xfs_size_from_extents";
/// Note: the map came from a block-map tree whose root the inode kept.
pub const NOTE_BTREE_MAP: &str = "xfs_block_map_tree";
/// Note: part of the map was damaged, unreadable or over a limit.
pub const NOTE_MAP_INCOMPLETE: &str = "xfs_block_map_incomplete";

const AGI_MAGIC: &[u8; 4] = b"XAGI";
const AGI_CRC_AT: usize = 312;
/// First file block of a directory's leaf section: data blocks lie below.
const DIR_LEAF_OFFSET: u64 = 32 << 30;
const INODES_PER_RECORD: u64 = 64;

struct Recovery<'v, 'a, 'b> {
    volume: &'v Volume<'a, 'b>,
    limits: &'v MetadataLimits,
    free: FreeMap,
    live_names: BTreeMap<u64, Vec<u8>>,
    /// Names of removed entries, by the low 32 bits of their inode number.
    old_names: BTreeMap<u32, Vec<u8>>,
    names: usize,
    work: u64,
    stats: MetadataScanStats,
    out: Vec<DeletedEntry>,
}

/// One freed inode that kept a map.
struct Candidate {
    inode: Inode,
    map: FileMap,
    at: u64,
}

impl Recovery<'_, '_, '_> {
    fn stop(&self) -> bool {
        self.volume.ctx.reads.stop.reached()
            || self.work >= self.limits.max_work_bytes
            || self.out.len() >= self.limits.max_entries
    }

    fn cap(&self) -> usize {
        usize::try_from(self.limits.max_candidates).unwrap_or(usize::MAX)
    }

    fn add_name(&mut self, found: Name) {
        if self.names >= self.cap() {
            return;
        }
        if found.deleted {
            let Ok(low) = u32::try_from(found.inode) else {
                return;
            };
            if self.old_names.insert(low, found.name).is_none() {
                self.names += 1;
            }
        } else if self.live_names.insert(found.inode, found.name).is_none() {
            self.names += 1;
        }
    }

    /// The names in directory `dir`, and its subdirectories.
    fn read_directory(&mut self, dir: &Inode) -> Vec<u64> {
        let sb = &self.volume.sb;
        let mut found = Vec::new();
        if !sb.dirv2 {
            return Vec::new();
        }
        if dir.format == FORMAT_LOCAL {
            found = dir::short_form(sb, dir.data_fork());
        } else {
            let map = inode::live_map(self.volume, dir, self.limits.max_runlist_entries);
            let per_block = (sb.dir_block_size / sb.block_size).max(1);
            let leaf = (DIR_LEAF_OFFSET / sb.block_size).min(dir.size.div_ceil(sb.block_size));
            for mapping in &map.mappings {
                let first = mapping.logical.next_multiple_of(per_block);
                let mut logical = first;
                while logical < mapping.logical + mapping.len && logical < leaf {
                    if self.stop() {
                        break;
                    }
                    self.work = self.work.saturating_add(sb.dir_block_size);
                    if let Some((bytes, rel)) = self.dir_block(&map, logical, per_block) {
                        if let Some(names) = dir::names(sb, &bytes, rel, dir.number) {
                            found.extend(names);
                        }
                    }
                    logical += per_block;
                }
            }
        }
        let mut subdirs = Vec::new();
        for name in found {
            // Without a file type in the entry, the inode itself says
            // whether it is a directory.
            if !name.deleted && (name.is_dir() || name.file_type == 0) {
                subdirs.push(name.inode);
            }
            self.add_name(name);
        }
        subdirs
    }

    /// The directory block starting at file block `logical`.
    fn dir_block(&self, map: &FileMap, logical: u64, per_block: u64) -> Option<(Vec<u8>, u64)> {
        let sb = &self.volume.sb;
        let first = sb.fsb_byte(map.lookup(logical)?)?;
        let mut bytes = Vec::new();
        for i in 0..per_block {
            let rel = sb.fsb_byte(map.lookup(logical + i)?)?;
            bytes.extend(self.volume.read_block_at(rel).ok()?);
        }
        Some((bytes, first))
    }

    fn walk_directories(&mut self) {
        let root = self.volume.sb.root_inode;
        let mut queue = VecDeque::from([(root, 0usize)]);
        let mut visited = BTreeSet::from([root]);
        while let Some((number, depth)) = queue.pop_front() {
            if self.stop() {
                return;
            }
            let Some(dir) = inode::read(self.volume, number) else {
                continue;
            };
            if !dir.is_dir() {
                continue;
            }
            for child in self.read_directory(&dir) {
                if depth < self.limits.max_depth
                    && visited.len() < self.cap()
                    && visited.insert(child)
                {
                    queue.push_back((child, depth + 1));
                }
            }
        }
    }

    /// The root and depth of group `ag`'s inode tree.
    fn inode_tree(&self, ag: u64) -> Result<(u64, u16)> {
        let sb = &self.volume.sb;
        let raw = self.volume.read_ag_sector(ag, 2)?;
        if raw.get(..4) != Some(AGI_MAGIC.as_slice())
            || be32(&raw, 4) != 1
            || u64::from(be32(&raw, 8)) != ag
            || u64::from(be32(&raw, 12)) != sb.ag_len(ag)
        {
            bail!("xfs: the AGI of group {ag} is not valid");
        }
        if sb.v5
            && (!crc_ok(&raw, AGI_CRC_AT) || raw.get(296..312) != Some(sb.meta_uuid.as_slice()))
        {
            bail!("xfs: the AGI of group {ag} fails its checksum");
        }
        let levels = be32(&raw, 24);
        if levels == 0 || levels > u32::from(MAX_LEVELS) {
            bail!("xfs: the inode tree of group {ag} has {levels} levels");
        }
        Ok((
            u64::from(be32(&raw, 20)),
            u16::try_from(levels - 1).unwrap_or(0),
        ))
    }

    /// Free inode slots of group `ag`, from its inode tree.
    fn free_slots(&mut self, ag: u64) -> Result<Vec<u64>> {
        let sb = &self.volume.sb;
        let (root, level) = self.inode_tree(ag)?;
        let shape = Shape {
            magic: (b"IABT", b"IAB3"),
            long: false,
            record_len: 16,
            key_len: 4,
            ag,
            owner: ag,
        };
        let sparse = sb.has(super::superblock::INCOMPAT_SPINODES);
        let budget = usize::try_from(sb.ag_len(ag) / 8 + 16).unwrap_or(usize::MAX);
        let mut walk = Walk::new(self.volume, shape, budget);
        let cap = self.cap();
        let mut slots = Vec::new();
        walk.leaves(root, level, &mut |record| {
            let start = u64::from(be32(record, 0));
            let holes = if sparse { be16(record, 4) } else { 0 };
            let free = super::be64(record, 8);
            for i in 0..INODES_PER_RECORD {
                if holes & (1 << (i / 4)) != 0 || free & (1 << i) == 0 {
                    continue;
                }
                if slots.len() >= cap {
                    return false;
                }
                slots.push(sb.inode_number(ag, start + i));
            }
            true
        })?;
        Ok(slots)
    }

    /// Freed inodes that kept a map.
    fn scan_inodes(&mut self) -> Vec<Candidate> {
        let sb = &self.volume.sb;
        let budget = self.limits.max_mft_scan_bytes / sb.inode_size.max(1);
        let mut found = Vec::new();
        let mut scanned = 0u64;
        for ag in 0..sb.ag_count {
            if self.stop() {
                break;
            }
            let Ok(slots) = self.free_slots(ag) else {
                self.stats.mft_skipped += 1;
                continue;
            };
            for (index, number) in slots.iter().copied().enumerate() {
                if scanned >= budget || self.stop() || found.len() >= self.cap() {
                    self.stats.mft_unscanned = self
                        .stats
                        .mft_unscanned
                        .saturating_add((slots.len() - index) as u64);
                    break;
                }
                scanned += 1;
                let Some(at) = sb.inode_byte(number) else {
                    continue;
                };
                let Ok(raw) = self.volume.read_rel(at, sb.inode_size) else {
                    self.stats.mft_skipped += 1;
                    continue;
                };
                let Some(inode) = inode::parse(sb, number, &raw) else {
                    if raw.get(..2) == Some(b"IN".as_slice()) {
                        self.stats.mft_skipped += 1;
                    }
                    continue;
                };
                if !inode.is_free() {
                    continue;
                }
                let Some(map) =
                    inode::freed_map(self.volume, &inode, self.limits.max_runlist_entries)
                else {
                    continue;
                };
                self.work = self
                    .work
                    .saturating_add(sb.block_size.saturating_mul(map.mappings.len() as u64));
                found.push(Candidate {
                    inode,
                    map,
                    at: self.volume.ctx.offset.saturating_add(at),
                });
            }
        }
        self.stats.mft_scanned = usize::try_from(scanned).unwrap_or(usize::MAX);
        found
    }

    fn entry(&mut self, cand: &Candidate) -> Option<DeletedEntry> {
        let sb = &self.volume.sb;
        let size = cand.map.end_block().saturating_mul(sb.block_size);
        if size < self.limits.min_size || size == 0 {
            return None;
        }
        let mut entry = DeletedEntry::new(SOURCE_INODE);
        if !self.pieces(&mut entry, &cand.map, size)? {
            return None;
        }
        entry.notes.push(NOTE_SIZE_FROM_EXTENTS.to_string());
        if cand.map.btree {
            entry.notes.push(NOTE_BTREE_MAP.to_string());
        }
        if cand.map.incomplete {
            entry.notes.push(NOTE_MAP_INCOMPLETE.to_string());
        }
        self.overwritten(&mut entry, &cand.map, size.min(self.limits.max_entry_bytes));
        let number = cand.inode.number;
        let name = self.live_names.get(&number).or_else(|| {
            u32::try_from(number)
                .ok()
                .and_then(|low| self.old_names.get(&low))
        });
        entry.name = name
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .and_then(|n| sanitize_name(&n, self.limits.max_name_bytes));
        entry.mtime = cand
            .inode
            .mtime
            .and_then(|s| u64::try_from(s).ok())
            .map(crate::util::iso8601_utc);
        entry.record_offset = Some(cand.at);
        entry.record_number = Some(number);
        Some(entry)
    }

    /// Turn the map into pieces and check the file's first bytes. `None` on
    /// a read error under `--on-read-error abort`; `Some(false)` when the
    /// file does not start with a known signature.
    fn pieces(&mut self, entry: &mut DeletedEntry, map: &FileMap, size: u64) -> Option<bool> {
        let sb = &self.volume.sb;
        let want = size.min(self.limits.max_entry_bytes);
        let mut logical_bytes = 0u64;
        let mut in_volume = size;
        for m in &map.mappings {
            let start = m.logical.saturating_mul(sb.block_size);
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
            let len = m.len.saturating_mul(sb.block_size).min(want - start);
            if m.unwritten {
                push_piece(entry, MetadataPieceKind::Sparse, None, start, len);
            } else {
                let at = sb
                    .fsb_byte(m.start)
                    .and_then(|rel| self.volume.absolute(rel, len));
                let Some(at) = at else {
                    in_volume = start;
                    break;
                };
                push_piece(entry, MetadataPieceKind::Physical, Some(at), start, len);
            }
            logical_bytes = start + len;
        }
        let readable = entry.clip_readable(size, in_volume, self.limits.max_entry_bytes);
        trim_pieces(entry, readable);
        let first = entry.pieces.first()?;
        if first.kind != MetadataPieceKind::Physical || first.volume_offset != 0 {
            return Some(false);
        }
        let at = first.physical_start?;
        let head_len = usize::try_from(first.length.min(512)).ok()?;
        let head = self
            .volume
            .ctx
            .read_or_unreadable(at, head_len)
            .ok()?
            .unwrap_or_default();
        Some(FileType::head_is_known(&head))
    }

    fn overwritten(&mut self, entry: &mut DeletedEntry, map: &FileMap, want: u64) {
        let sb = &self.volume.sb;
        let want_blocks = want.div_ceil(sb.block_size);
        let mut used = 0u64;
        let mut unknown = false;
        for m in map.mappings.iter().filter(|m| !m.unwritten) {
            for index in 0..m.len {
                if m.logical + index >= want_blocks {
                    break;
                }
                match sb
                    .split_fsb(m.start + index)
                    .and_then(|(ag, agbno)| self.free.is_free(ag, agbno))
                {
                    Some(true) => {}
                    Some(false) => used += 1,
                    None => unknown = true,
                }
            }
        }
        entry.overwritten_clusters = used;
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

/// Recover deleted files of the XFS volume at `ctx`.
pub fn deleted_entries(ctx: &VolumeCtx<'_>, limits: &MetadataLimits) -> Result<DeletedEntries> {
    let volume = Volume::open(ctx)?;
    let (free, _) = space::free_space(&volume)?;
    let mut recovery = Recovery {
        volume: &volume,
        limits,
        free,
        live_names: BTreeMap::new(),
        old_names: BTreeMap::new(),
        names: 0,
        work: 0,
        stats: MetadataScanStats::default(),
        out: Vec::new(),
    };
    recovery.walk_directories();
    let candidates = recovery.scan_inodes();
    for cand in &candidates {
        if recovery.out.len() >= limits.max_entries || ctx.reads.stop.reached() {
            break;
        }
        if let Some(entry) = recovery.entry(cand) {
            recovery.out.push(entry);
        }
    }
    Ok(DeletedEntries {
        entries: recovery.out,
        scan: recovery.stats,
    })
}

/// Bounded parser entry point for the `xfs_metadata` fuzz target.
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
    deleted_entries(&ctx, limits)
        .map(|found| found.entries)
        .unwrap_or_default()
}
