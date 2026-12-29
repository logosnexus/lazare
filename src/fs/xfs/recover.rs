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
use std::collections::btree_map::Entry;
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
/// Note: the name was matched by the low half of the inode number on a
/// volume whose inode numbers do not fit 32 bits (D-483).
pub const NOTE_NAME_LOW_BITS: &str = "xfs_name_from_low_inode_bits";
/// Note: the volume has a realtime section, whose blocks a freed inode's map
/// cannot be told apart from (D-485).
pub const NOTE_REALTIME: &str = "xfs_realtime_volume";

const AGI_MAGIC: &[u8; 4] = b"XAGI";
const AGI_CRC_AT: usize = 312;
/// First file block of a directory's leaf section: data blocks lie below.
const DIR_LEAF_OFFSET: u64 = 32 << 30;
const INODES_PER_RECORD: u64 = 64;

pub(super) struct Recovery<'v, 'a, 'b> {
    volume: &'v Volume<'a, 'b>,
    limits: &'v MetadataLimits,
    free: &'v FreeMap,
    live_names: BTreeMap<u64, Vec<u8>>,
    /// Names of removed entries that kept their whole inode number; `None`
    /// when two different names claim one inode (D-483).
    old_names: BTreeMap<u64, Option<Vec<u8>>>,
    /// Names of removed entries that kept only the low 32 bits of it.
    old_low: BTreeMap<u32, Option<Vec<u8>>>,
    /// Low halves that more than one candidate shares: a name kept by the
    /// low half alone says nothing about which of them it named.
    low_shared: BTreeSet<u32>,
    names: usize,
    /// Bytes read by the current stage. Every stage starts at zero (D-831).
    work: u64,
    stats: MetadataScanStats,
    out: Vec<DeletedEntry>,
}

/// The inodes that a name is looked for.
#[derive(Default)]
struct Wanted {
    numbers: BTreeSet<u64>,
    lows: BTreeSet<u32>,
}

impl Wanted {
    fn has(&self, name: &Name) -> bool {
        if name.low_only {
            u32::try_from(name.inode).is_ok_and(|low| self.lows.contains(&low))
        } else {
            self.numbers.contains(&name.inode)
        }
    }
}

/// One inode with a map to read a deleted file through.
pub(super) struct Candidate {
    pub inode: Inode,
    pub map: FileMap,
    /// Image offset of the inode.
    pub at: u64,
    /// The size of the file, where the inode still has it (D-828). Freeing an
    /// inode clears it.
    pub size: Option<u64>,
}

/// Free inode slots of one group, from its inode tree.
struct Slots {
    numbers: Vec<u64>,
    /// Free slots past the candidate cap, not listed (D-480).
    left: u64,
    /// D-581: free slots the group's AGI counts, or the slots its tree
    /// listed when that is more.
    free: u64,
    /// D-687: the group's inode tree could not be walked; none of its slots
    /// are listed and every free one its AGI counts is in `left`.
    unreadable: bool,
}

/// What one free inode slot held.
enum Slot {
    Nothing,
    Damaged,
    Found(Candidate),
}

/// Remember `name` for `key`; a second, different name makes it ambiguous.
/// True when the key is new.
pub(super) fn remember<K: Ord>(
    map: &mut BTreeMap<K, Option<Vec<u8>>>,
    key: K,
    name: Vec<u8>,
) -> bool {
    match map.entry(key) {
        Entry::Vacant(slot) => {
            slot.insert(Some(name));
            true
        }
        Entry::Occupied(mut slot) => {
            if slot.get().as_ref() != Some(&name) {
                slot.insert(None);
            }
            false
        }
    }
}

impl<'v, 'a, 'b> Recovery<'v, 'a, 'b> {
    pub(super) fn new(
        volume: &'v Volume<'a, 'b>,
        limits: &'v MetadataLimits,
        free: &'v FreeMap,
    ) -> Self {
        Self {
            volume,
            limits,
            free,
            live_names: BTreeMap::new(),
            old_names: BTreeMap::new(),
            old_low: BTreeMap::new(),
            low_shared: BTreeSet::new(),
            names: 0,
            work: 0,
            stats: MetadataScanStats::default(),
            out: Vec::new(),
        }
    }

    fn stop(&self) -> bool {
        self.volume.ctx.reads.stop.reached()
            || self.work >= self.limits.max_mft_scan_bytes
            || self.out.len() >= self.limits.max_entries
    }

    fn cap(&self) -> usize {
        usize::try_from(self.limits.max_candidates).unwrap_or(usize::MAX)
    }

    fn charge(&mut self, bytes: u64) {
        self.work = self.work.saturating_add(bytes);
    }

    fn add_name(&mut self, found: Name) {
        if self.names >= self.cap() {
            return;
        }
        let new = if !found.deleted {
            self.live_names.insert(found.inode, found.name).is_none()
        } else if found.low_only {
            let Ok(low) = u32::try_from(found.inode) else {
                return;
            };
            remember(&mut self.old_low, low, found.name)
        } else {
            remember(&mut self.old_names, found.inode, found.name)
        };
        if new {
            self.names += 1;
        }
    }

    /// The name of inode `number`: a live one, a removed entry that kept the
    /// whole number, or one that kept its low half when no other candidate
    /// shares it. True with a name matched by the low half alone on a volume
    /// whose inode numbers do not fit 32 bits.
    fn name_of(&self, number: u64) -> (Option<&Vec<u8>>, bool) {
        if let Some(name) = self.live_names.get(&number) {
            return (Some(name), false);
        }
        if let Some(found) = self.old_names.get(&number) {
            return (found.as_ref(), false);
        }
        let low = u32::try_from(number & u64::from(u32::MAX)).unwrap_or(0);
        if self.low_shared.contains(&low) {
            return (None, false);
        }
        match self.old_low.get(&low).and_then(Option::as_ref) {
            Some(name) => (Some(name), self.volume.sb.wide_inodes()),
            None => (None, false),
        }
    }

    /// The names in directory `dir` of the inodes in `wanted`, and its
    /// subdirectories.
    fn read_directory(&mut self, dir: &Inode, wanted: &Wanted) -> Vec<u64> {
        let sb = &self.volume.sb;
        let mut subdirs = Vec::new();
        if !sb.dirv2 {
            return subdirs;
        }
        if dir.format == FORMAT_LOCAL {
            self.take_names(dir::short_form(sb, dir.data_fork()), wanted, &mut subdirs);
        } else {
            let map = inode::live_map(self.volume, dir, self.limits.max_runlist_entries);
            let per_block = (sb.dir_block_size / sb.block_size).max(1);
            let leaf = (DIR_LEAF_OFFSET / sb.block_size).min(dir.size.div_ceil(sb.block_size));
            self.charge(map.blocks_read.saturating_mul(sb.block_size));
            for mapping in &map.mappings {
                let first = mapping.logical.next_multiple_of(per_block);
                let mut logical = first;
                while logical < mapping.logical + mapping.len && logical < leaf {
                    // Stop once the names kept reach the cap, not after
                    // reading every block (D-479).
                    if self.stop() || self.names >= self.cap() {
                        break;
                    }
                    if let Some((bytes, rel)) = self.dir_block(&map, logical, per_block) {
                        if let Some(names) = dir::names(sb, &bytes, rel, dir.number) {
                            self.take_names(names, wanted, &mut subdirs);
                        }
                    }
                    logical += per_block;
                }
            }
        }
        subdirs
    }

    fn take_names(&mut self, found: Vec<Name>, wanted: &Wanted, subdirs: &mut Vec<u64>) {
        for name in found {
            // Without a file type in the entry, the inode itself says
            // whether it is a directory.
            if !name.deleted && (name.is_dir() || name.file_type == 0) {
                subdirs.push(name.inode);
            }
            if wanted.has(&name) {
                self.add_name(name);
            }
        }
    }

    /// The directory block starting at file block `logical`. Each block
    /// read is charged to the work budget, and only those (D-479).
    fn dir_block(&mut self, map: &FileMap, logical: u64, per_block: u64) -> Option<(Vec<u8>, u64)> {
        let volume = self.volume;
        let sb = &volume.sb;
        let first = sb.fsb_byte(map.lookup(logical)?)?;
        let mut bytes = Vec::new();
        for i in 0..per_block {
            let rel = sb.fsb_byte(map.lookup(logical + i)?)?;
            self.charge(sb.block_size);
            bytes.extend(volume.read_block_at(rel).ok()?);
        }
        Some((bytes, first))
    }

    /// Names from the live directory tree. The directories left unread are
    /// counted.
    fn walk_directories(&mut self, wanted: &Wanted) {
        self.work = 0;
        self.stats.dirs_unread = self.unread_after_walk(wanted);
    }

    fn unread_after_walk(&mut self, wanted: &Wanted) -> u64 {
        let mut unread = 0u64;
        let root = self.volume.sb.root_inode;
        let mut queue = VecDeque::from([(root, 0usize)]);
        let mut visited = BTreeSet::from([root]);
        while let Some((number, depth)) = queue.pop_front() {
            if self.stop() || self.names >= self.cap() {
                return unread + queue.len() as u64 + 1;
            }
            let Some(dir) = inode::read(self.volume, number) else {
                continue;
            };
            if !dir.is_dir() {
                continue;
            }
            for child in self.read_directory(&dir, wanted) {
                if visited.contains(&child) {
                    continue;
                }
                if depth >= self.limits.max_depth || visited.len() >= self.cap() {
                    unread += 1;
                    continue;
                }
                visited.insert(child);
                queue.push_back((child, depth + 1));
            }
        }
        // The last directory may have ended at the budget.
        unread.max(u64::from(self.stop()))
    }

    /// The root and depth of group `ag`'s inode tree, and the free inodes
    /// its AGI counts.
    fn inode_tree(&self, ag: u64) -> Result<(u64, u16, u64)> {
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
            u64::from(be32(&raw, 28)),
        ))
    }

    /// Free inode slots of group `ag`, from its inode tree. A record whose
    /// chunk does not fit the group is skipped (D-480).
    ///
    /// D-581: the walk ends at the first free slot past the cap, and before
    /// a block read once the work budget is spent; the free slots it did not
    /// list are then taken from the AGI's free count.
    fn free_slots(&mut self, ag: u64) -> Result<Slots> {
        let volume = self.volume;
        let sb = &volume.sb;
        let (root, level, agi_free) = self.inode_tree(ag)?;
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
        let mut walk = Walk::new(volume, shape, budget);
        let most = self.limits.max_mft_scan_bytes;
        let work_left = most.saturating_sub(self.work) / sb.block_size.max(1);
        walk.stop_at = usize::try_from(work_left).unwrap_or(usize::MAX);
        let cap = self.cap();
        let mut numbers = Vec::new();
        let mut capped = false;
        let result = walk.leaves(root, level, &mut |record| {
            let start = u64::from(be32(record, 0));
            if !sb.chunk_fits(ag, start) {
                return true;
            }
            let holes = if sparse { be16(record, 4) } else { 0 };
            let free = super::be64(record, 8);
            for i in 0..INODES_PER_RECORD {
                if holes & (1 << (i / 4)) != 0 || free & (1 << i) == 0 {
                    continue;
                }
                if numbers.len() >= cap {
                    capped = true;
                    return false;
                }
                numbers.push(sb.inode_number(ag, start + i));
            }
            true
        });
        self.charge((walk.blocks_read as u64).saturating_mul(sb.block_size));
        if result.is_err() {
            // D-687: the AGI was read, so its free count says how many slots
            // the unreadable tree kept from the scan.
            return Ok(Slots {
                numbers: Vec::new(),
                left: agi_free,
                free: agi_free,
                unreadable: true,
            });
        }
        let listed = numbers.len() as u64;
        let left = if capped || walk.truncated {
            agi_free.saturating_sub(listed).max(u64::from(capped))
        } else {
            0
        };
        Ok(Slots {
            numbers,
            left,
            free: agi_free.max(listed + left),
            unreadable: false,
        })
    }

    /// What free slot `number` holds.
    fn inspect(&mut self, number: u64) -> Slot {
        let volume = self.volume;
        let sb = &volume.sb;
        let Some(at) = sb.inode_byte(number) else {
            return Slot::Nothing;
        };
        let Ok(raw) = volume.read_rel(at, sb.inode_size) else {
            return Slot::Damaged;
        };
        let Some(inode) = inode::parse(sb, number, &raw) else {
            return if raw.get(..2) == Some(b"IN".as_slice()) {
                Slot::Damaged
            } else {
                Slot::Nothing
            };
        };
        if !inode.is_free() {
            return Slot::Nothing;
        }
        let map = inode::freed_map(volume, &inode, self.limits.max_runlist_entries);
        self.charge(map.blocks_read.saturating_mul(sb.block_size));
        if map.mappings.is_empty() {
            return Slot::Nothing;
        }
        self.charge(sb.block_size.saturating_mul(map.mappings.len() as u64));
        Slot::Found(Candidate {
            inode,
            map,
            at: volume.ctx.offset.saturating_add(at),
            size: None,
        })
    }

    /// Freed inodes that kept a map. Once the scan budget, the work budget
    /// or the cap is spent the scan ends, and every free slot it did not
    /// read, and every slot of the groups it did not reach, counts as
    /// unscanned (D-480).
    ///
    /// D-581: the free slots of the groups not reached are the superblock's
    /// free inode count less those of the groups reached, not every block
    /// left counted as inode room.
    ///
    /// D-687: a group whose inode tree cannot be walked counts the free
    /// inodes of its AGI as unscanned; one whose AGI cannot be read leaves
    /// its share to the superblock count, as an unreached group does.
    fn scan_inodes(&mut self) -> Vec<Candidate> {
        let volume = self.volume;
        let sb = &volume.sb;
        let budget = self.limits.max_mft_scan_bytes / sb.inode_size.max(1);
        let mut found = Vec::new();
        let mut scanned = 0u64;
        let mut free_reached = 0u64;
        // D-687: a group whose AGI could not be read was passed with no free
        // count of its own.
        let mut uncounted = false;
        let mut ag = 0;
        while ag < sb.ag_count {
            if scanned >= budget || self.stop() || found.len() >= self.cap() {
                break;
            }
            if sb
                .ag_byte(ag, 0)
                .is_none_or(|rel| rel >= volume.ctx.max_len)
            {
                // Groups lie in order: this one and every later one start
                // past the image.
                let past = usize::try_from(sb.ag_count - ag).unwrap_or(usize::MAX);
                self.stats.mft_skipped = self.stats.mft_skipped.saturating_add(past);
                ag = sb.ag_count;
                break;
            }
            let Ok(slots) = self.free_slots(ag) else {
                self.stats.mft_skipped += 1;
                uncounted = true;
                ag += 1;
                continue;
            };
            free_reached = free_reached.saturating_add(slots.free);
            if slots.unreadable {
                self.stats.mft_skipped += 1;
            }
            let mut left = slots.left;
            for (index, number) in slots.numbers.iter().copied().enumerate() {
                if scanned >= budget || self.stop() || found.len() >= self.cap() {
                    left += (slots.numbers.len() - index) as u64;
                    break;
                }
                scanned += 1;
                match self.inspect(number) {
                    Slot::Nothing => {}
                    Slot::Damaged => self.stats.mft_skipped += 1,
                    Slot::Found(candidate) => found.push(candidate),
                }
            }
            self.stats.mft_unscanned = self.stats.mft_unscanned.saturating_add(left);
            ag += 1;
        }
        if ag < sb.ag_count || uncounted {
            self.stats.mft_unscanned = self
                .stats
                .mft_unscanned
                .saturating_add(sb.free_inodes.saturating_sub(free_reached));
        }
        self.stats.mft_scanned = usize::try_from(scanned).unwrap_or(usize::MAX);
        found
    }

    pub(super) fn entry(&mut self, cand: &Candidate) -> Option<DeletedEntry> {
        let sb = &self.volume.sb;
        let mapped = cand.map.end_block().saturating_mul(sb.block_size);
        let size = cand.size.unwrap_or(mapped);
        if size < self.limits.min_size || size == 0 {
            return None;
        }
        let mut entry = DeletedEntry::new(SOURCE_INODE);
        if !self.pieces(&mut entry, &cand.map, size)? {
            return None;
        }
        if cand.size.is_none() {
            entry.notes.push(NOTE_SIZE_FROM_EXTENTS.to_string());
        }
        if cand.map.btree {
            entry.notes.push(NOTE_BTREE_MAP.to_string());
        }
        if cand.map.incomplete {
            entry.notes.push(NOTE_MAP_INCOMPLETE.to_string());
        }
        self.overwritten(&mut entry, &cand.map, size.min(self.limits.max_entry_bytes));
        let number = cand.inode.number;
        let (name, by_low_bits) = self.name_of(number);
        if by_low_bits {
            entry.notes.push(NOTE_NAME_LOW_BITS.to_string());
        }
        if sb.realtime_blocks > 0 {
            entry.notes.push(NOTE_REALTIME.to_string());
            entry.unsupported = true;
        }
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
    let mut recovery = Recovery::new(&volume, limits, &free);
    let candidates = recovery.scan_inodes();
    let mut wanted = Wanted::default();
    for cand in &candidates {
        let low = u32::try_from(cand.inode.number & u64::from(u32::MAX)).unwrap_or(0);
        wanted.numbers.insert(cand.inode.number);
        if !wanted.lows.insert(low) {
            recovery.low_shared.insert(low);
        }
    }
    if !candidates.is_empty() {
        recovery.walk_directories(&wanted);
    }
    for (index, cand) in candidates.iter().enumerate() {
        if recovery.out.len() >= limits.max_entries || ctx.reads.stop.reached() {
            let left = (candidates.len() - index) as u64;
            recovery.stats.mft_unscanned = recovery.stats.mft_unscanned.saturating_add(left);
            break;
        }
        if let Some(entry) = recovery.entry(cand) {
            recovery.out.push(entry);
        }
    }
    Ok(DeletedEntries {
        claims: Vec::new(),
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

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::fs::fat32::SliceSource;
    use crate::fs::DEFAULT_METADATA_LIMITS;
    use std::io::Read;

    fn fixture(name: &str) -> Vec<u8> {
        let path = format!(
            "{}/tests/fixtures/xfs/{name}.img.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap())
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    /// Run `f` on a recovery of fixture `name` under `limits`.
    fn with_recovery(
        name: &str,
        limits: &MetadataLimits,
        f: impl FnOnce(&mut Recovery<'_, '_, '_>),
    ) {
        let bytes = fixture(name);
        let source = SliceSource { data: &bytes };
        let ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: bytes.len() as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let volume = Volume::open(&ctx).unwrap();
        let (free, _) = space::free_space(&volume).unwrap();
        let mut recovery = Recovery::new(&volume, limits, &free);
        f(&mut recovery);
    }

    fn removed(inode: u64, name: &str, low_only: bool) -> Name {
        Name {
            inode,
            name: name.as_bytes().to_vec(),
            deleted: true,
            low_only,
            file_type: 1,
        }
    }

    /// An extent record of a data fork.
    fn extent(logical: u64, start: u64, len: u64) -> [u8; 16] {
        let hi = (logical << 9) | (start >> 43);
        let lo = (start << 21) | len;
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&hi.to_be_bytes());
        out[8..].copy_from_slice(&lo.to_be_bytes());
        out
    }

    /// The root directory, remapped so its one data block appears `blocks`
    /// times in a row.
    fn repeated_root(r: &Recovery<'_, '_, '_>, blocks: u64) -> Inode {
        let sb = &r.volume.sb;
        let mut root = inode::read(r.volume, sb.root_inode).unwrap();
        let map = inode::live_map(r.volume, &root, 64);
        let start = map.mappings[0].start;
        root.literal.fill(0);
        for logical in 0..blocks {
            let at = usize::try_from(logical).unwrap() * 16;
            root.literal[at..at + 16].copy_from_slice(&extent(logical, start, 1));
        }
        root.format = inode::FORMAT_EXTENTS;
        root.extents = blocks;
        root.fork_off = 0;
        root.size = blocks * sb.block_size;
        root
    }

    fn every_number() -> Wanted {
        Wanted {
            numbers: (0..4096).collect(),
            lows: (0..4096).collect(),
        }
    }

    #[test]
    fn d479_the_name_walk_stops_reading_blocks_at_the_cap() {
        with_recovery("xfs_v5", &DEFAULT_METADATA_LIMITS, |r| {
            let root = repeated_root(r, 3);
            r.read_directory(&root, &every_number());
            assert_eq!(r.work, 3 * r.volume.sb.block_size);
        });
        let limits = MetadataLimits {
            max_candidates: 1,
            ..DEFAULT_METADATA_LIMITS
        };
        with_recovery("xfs_v5", &limits, |r| {
            let root = repeated_root(r, 3);
            r.read_directory(&root, &every_number());
            assert_eq!(r.names, 1);
            // The first block holds more names than the cap, so no other
            // block is read.
            assert_eq!(r.work, r.volume.sb.block_size);
        });
    }

    #[test]
    fn d483_names_are_kept_by_the_whole_inode_number() {
        with_recovery("xfs_v5", &DEFAULT_METADATA_LIMITS, |r| {
            let wide = (5u64 << 32) | 0x42;
            r.add_name(removed(wide, "wide.png", false));
            r.add_name(removed(0x42, "low.png", true));
            // The entry that kept its whole number names that inode only.
            assert_eq!(
                r.name_of(wide).0.map(Vec::as_slice),
                Some(b"wide.png".as_slice())
            );
            assert_eq!(
                r.name_of(0x42).0.map(Vec::as_slice),
                Some(b"low.png".as_slice())
            );
            // Two different names for one inode name neither.
            r.add_name(removed(0x77, "one.png", false));
            r.add_name(removed(0x77, "two.png", false));
            assert_eq!(r.name_of(0x77).0, None);
            // A low half that two candidates share names neither.
            r.low_shared.insert(0x42);
            assert_eq!(r.name_of(0x42).0, None);
        });
    }

    #[test]
    fn d480_a_pointer_named_by_many_root_sizes_is_read_once() {
        with_recovery("xfs_v5", &DEFAULT_METADATA_LIMITS, |r| {
            let sb = &r.volume.sb;
            // A freed inode whose literal area reads as a one-pointer tree
            // root at level 1, every pointer slot naming block 1 (the AGF
            // block, no block-map block).
            let mut literal = vec![0u8; usize::try_from(sb.inode_size).unwrap() - 176];
            literal[..2].copy_from_slice(&1u16.to_be_bytes());
            literal[2..4].copy_from_slice(&1u16.to_be_bytes());
            for slot in literal[4..].as_chunks_mut::<8>().0 {
                slot.copy_from_slice(&1u64.to_be_bytes());
            }
            let inode = Inode {
                number: 0x1000,
                mode: 0,
                format: 0,
                size: 0,
                extents: 0,
                fork_off: 0,
                mtime: None,
                literal,
            };
            let map = inode::freed_map(r.volume, &inode, 64);
            assert!(map.mappings.is_empty());
            assert_eq!(map.blocks_read, 1);
        });
    }
}
