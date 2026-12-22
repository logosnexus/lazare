//! Block-group descriptors and the free-space map built from the block
//! bitmaps (D-371, D-373).

use super::crc::{crc16, crc32c};
use super::reader::Blocks;
use super::superblock::{Superblock, INCOMPAT_64BIT, INCOMPAT_FLEX_BG};
use super::{le16, le32};
use crate::fs::push_free;
use crate::util::Extent;
use anyhow::Result;
use std::collections::BTreeSet;

const BG_INODE_UNINIT: u16 = 0x1;
const BG_BLOCK_UNINIT: u16 = 0x2;

/// One decoded group descriptor.
#[derive(Debug, Clone, Copy, Default)]
pub struct GroupDesc {
    pub block_bitmap: u64,
    pub inode_bitmap: u64,
    pub inode_table: u64,
    pub flags: u16,
    pub free_blocks: u64,
    pub itable_unused: u64,
    pub block_bitmap_csum: u32,
    /// The descriptor's own checksum matched (always true without one).
    pub csum_ok: bool,
    /// Read from a backup descriptor table, which the kernel does not keep up
    /// to date (D-376): its flags and checksums are from when it was written.
    pub stale: bool,
    /// D-471: its bitmaps and inode table are blocks this descriptor may name
    /// (see [`pointers_valid`]) and no other group's metadata overlaps them.
    pub pointers_ok: bool,
}

impl GroupDesc {
    pub fn block_uninit(&self) -> bool {
        self.flags & BG_BLOCK_UNINIT != 0
    }

    pub fn inode_uninit(&self) -> bool {
        self.flags & BG_INODE_UNINIT != 0
    }

    /// D-471: the descriptor may be followed: its checksum matched and its
    /// pointers passed the kernel's descriptor checks.
    pub fn usable(&self) -> bool {
        self.csum_ok && self.pointers_ok
    }
}

/// D-471: `ext4_check_descriptors`. The block bitmap, the inode bitmap and
/// the inode table must be blocks of the volume past the superblock and
/// descriptor copies at the start of the group that holds them; without
/// `flex_bg` they must also lie in the descriptor's own group.
fn pointers_valid(sb: &Superblock, group: u64, desc: &GroupDesc) -> bool {
    let table = sb.inode_table_blocks();
    let own_first = sb.group_first_block(group);
    let own_end = own_first.saturating_add(sb.blocks_per_group);
    let fits = |start: u64, len: u64| {
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        if start < sb.first_data_block || end > sb.blocks_count {
            return false;
        }
        if !sb.has(INCOMPAT_FLEX_BG) && (start < own_first || end > own_end) {
            return false;
        }
        let holder = (start - sb.first_data_block) / sb.blocks_per_group;
        let base_end = sb
            .group_first_block(holder)
            .saturating_add(sb.base_meta_blocks(holder));
        start >= base_end
    };
    fits(desc.block_bitmap, 1) && fits(desc.inode_bitmap, 1) && fits(desc.inode_table, table)
}

/// D-471: a real volume never names one block as the metadata of two
/// groups. Every descriptor whose bitmaps or inode table overlap another
/// group's is marked unusable, both of them.
fn reject_overlaps(sb: &Superblock, groups: &mut [GroupDesc]) {
    let table = sb.inode_table_blocks();
    let mut ranges: Vec<(u64, u64, usize)> = Vec::new();
    for (index, desc) in groups.iter().enumerate() {
        if desc.pointers_ok {
            ranges.push((desc.block_bitmap, 1, index));
            ranges.push((desc.inode_bitmap, 1, index));
            ranges.push((desc.inode_table, table, index));
        }
    }
    ranges.sort_unstable();
    let mut bad = BTreeSet::new();
    let mut reach: Option<(u64, usize)> = None;
    for &(start, len, index) in &ranges {
        if let Some((end, owner)) = reach {
            if start < end {
                bad.insert(index);
                bad.insert(owner);
            }
        }
        let end = start.saturating_add(len);
        if reach.is_none_or(|(e, _)| end > e) {
            reach = Some((end, index));
        }
    }
    for index in bad {
        if let Some(desc) = groups.get_mut(index) {
            desc.pointers_ok = false;
        }
    }
}

/// The metadata blocks of every usable descriptor, sorted: `(first, count)`.
/// A block bitmap must mark those that lie in its group in use (D-471).
#[derive(Debug, Default, Clone)]
pub struct MetaIndex {
    ranges: Vec<(u64, u64)>,
}

impl MetaIndex {
    pub fn new(sb: &Superblock, groups: &[GroupDesc]) -> Self {
        let table = sb.inode_table_blocks();
        let mut ranges = Vec::new();
        for desc in groups.iter().filter(|d| d.usable()) {
            ranges.push((desc.block_bitmap, 1));
            ranges.push((desc.inode_bitmap, 1));
            ranges.push((desc.inode_table, table));
        }
        ranges.sort_unstable();
        Self { ranges }
    }

    /// Ranges that overlap `[first, end)`.
    ///
    /// D-582: a range that starts in an earlier group and runs into this one
    /// is included too. Usable ranges never overlap (D-471), so only the
    /// range just before the first one starting in `[first, end)` can.
    fn within(&self, first: u64, end: u64) -> &[(u64, u64)] {
        let mut from = self.ranges.partition_point(|r| r.0 < first);
        let to = self.ranges.partition_point(|r| r.0 < end);
        if let Some(before) = from.checked_sub(1) {
            if self
                .ranges
                .get(before)
                .is_some_and(|r| r.0.saturating_add(r.1) > first)
            {
                from = before;
            }
        }
        self.ranges.get(from..to).unwrap_or(&[])
    }
}

fn hi_lo(desc: &[u8], lo_at: usize, hi_at: usize, wide: bool) -> u64 {
    u64::from(le32(desc, lo_at))
        | if wide {
            u64::from(le32(desc, hi_at)) << 32
        } else {
            0
        }
}

fn hi_lo16(desc: &[u8], lo_at: usize, hi_at: usize, wide: bool) -> u64 {
    u64::from(le16(desc, lo_at))
        | if wide {
            u64::from(le16(desc, hi_at)) << 16
        } else {
            0
        }
}

/// `ext4_group_desc_csum`.
fn desc_checksum(sb: &Superblock, group: u64, desc: &[u8]) -> Option<u16> {
    let group = u32::try_from(group).ok()?.to_le_bytes();
    let len = usize::try_from(sb.desc_size).ok()?;
    let head = desc.get(..0x1E)?;
    let tail = desc.get(0x20..len).unwrap_or(&[]);
    if sb.metadata_csum() {
        let crc = crc32c(sb.csum_seed, &group);
        let crc = crc32c(crc32c(crc32c(crc, head), &[0, 0]), tail);
        return Some((crc & 0xFFFF) as u16);
    }
    if sb.group_csum() {
        let crc = crc16(crc16(crc16(!0, &sb.uuid), &group), head);
        let crc = if sb.has(INCOMPAT_64BIT) {
            crc16(crc, tail)
        } else {
            crc
        };
        return Some(crc);
    }
    None
}

fn decode(sb: &Superblock, group: u64, desc: &[u8]) -> GroupDesc {
    let wide = sb.has(INCOMPAT_64BIT) && sb.desc_size >= 64;
    let csum_ok = desc_checksum(sb, group, desc).is_none_or(|sum| sum == le16(desc, 0x1E));
    GroupDesc {
        block_bitmap: hi_lo(desc, 0x00, 0x20, wide),
        inode_bitmap: hi_lo(desc, 0x04, 0x24, wide),
        inode_table: hi_lo(desc, 0x08, 0x28, wide),
        flags: le16(desc, 0x12),
        free_blocks: hi_lo16(desc, 0x0C, 0x2C, wide),
        itable_unused: hi_lo16(desc, 0x1C, 0x32, wide),
        block_bitmap_csum: u32::from(le16(desc, 0x18))
            | if wide {
                u32::from(le16(desc, 0x38)) << 16
            } else {
                0
            },
        csum_ok,
        stale: false,
        pointers_ok: false,
    }
}

/// Read every group descriptor. A descriptor block that cannot be read leaves
/// its groups with `csum_ok == false`, so they are never called free.
///
/// D-376: through a backup superblock the descriptors come from the primary
/// table where a descriptor checksum proves them right, since the backup
/// table is only rewritten by `mke2fs` and `resize2fs`; the rest come from
/// the backup and are marked stale.
///
/// D-470: the table is not sized from the declared group count, which a
/// crafted or truncated superblock sets as it likes. It ends after the last
/// descriptor block that lies inside the readable image; the groups after it
/// have no descriptor to read and are counted by [`free_extents`].
pub fn read_groups(blocks: &Blocks<'_, '_>) -> Result<Vec<GroupDesc>> {
    let sb = blocks.sb;
    let per_block = sb.descs_per_block();
    let desc_len = usize::try_from(sb.desc_size).unwrap_or(32);
    let mut groups = Vec::new();
    let checked = sb.metadata_csum() || sb.group_csum();
    for nr in 0..sb.gdt_blocks() {
        let at_block = sb.descriptor_block(nr);
        let primary_at = sb.primary_descriptor_block(nr);
        let present =
            blocks.offset_of(at_block).is_some() || blocks.offset_of(primary_at).is_some();
        if !present {
            continue;
        }
        // Groups of absent blocks before this one have no descriptor.
        let first = usize::try_from(nr.saturating_mul(per_block)).unwrap_or(usize::MAX);
        if groups.len() < first {
            groups.resize(first, GroupDesc::default());
        }
        let bytes = blocks.read(at_block).ok();
        let primary = (checked && primary_at != at_block)
            .then(|| blocks.read(primary_at).ok())
            .flatten();
        for index in 0..per_block {
            let group = nr * per_block + index;
            if group >= sb.groups {
                break;
            }
            let at = usize::try_from(index)
                .unwrap_or(usize::MAX)
                .saturating_mul(desc_len);
            let slice = |b: &Option<Vec<u8>>| {
                b.as_deref()
                    .and_then(|b| b.get(at..at.saturating_add(desc_len)))
                    .map(|d| decode(sb, group, d))
            };
            let fresh = slice(&primary).filter(|d| d.csum_ok);
            let mut desc = fresh.unwrap_or_else(|| {
                let mut desc = slice(&bytes).unwrap_or_default();
                desc.stale = primary_at != at_block;
                desc
            });
            desc.pointers_ok = pointers_valid(sb, group, &desc);
            groups.push(desc);
        }
    }
    reject_overlaps(sb, &mut groups);
    Ok(groups)
}

/// Why a group's clusters were not all classified from its bitmap.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FreeStats {
    /// Free clusters inside the readable image (D-470): the clusters the
    /// free extents cover.
    pub free_clusters: u64,
    /// Groups whose descriptor checksum failed, whose descriptor names blocks
    /// it may not (D-471), or whose bitmap lay outside the volume or could
    /// not be read; their clusters count as in use.
    pub groups_unreadable: u64,
    /// Groups whose block bitmap checksum failed; their clusters count as in use.
    pub bitmap_csum_errors: u64,
    /// Groups whose block bitmap does not mark the metadata it must in use
    /// (D-471); their clusters count as in use.
    pub bitmap_inconsistent: u64,
    /// Groups that lie wholly past the end of the readable image (D-470).
    pub groups_past_end: u64,
    /// Groups with `BLOCK_UNINIT`, whose bitmap is computed as the kernel does.
    pub groups_uninit: u64,
    /// Groups whose free count in the descriptor differs from the bitmap.
    pub free_count_mismatch: u64,
}

/// `ext4_init_block_bitmap`: the bitmap of a group never written to. Only the
/// superblock backup, the descriptor table and the group's own bitmaps and
/// inode table inside it are in use.
fn uninit_bitmap(sb: &Superblock, group: u64, desc: &GroupDesc) -> Vec<u8> {
    let clusters = sb.clusters_per_group;
    let mut bitmap = vec![0u8; usize::try_from(clusters.div_ceil(8)).unwrap_or(0)];
    let mut set = |cluster: u64| {
        if let Some(byte) = usize::try_from(cluster / 8)
            .ok()
            .and_then(|i| bitmap.get_mut(i))
        {
            *byte |= 1 << (cluster % 8);
        }
    };
    let first = sb.group_first_block(group);
    let bpc = sb.blocks_per_cluster;
    let base = sb.base_meta_blocks(group).div_ceil(bpc);
    for cluster in 0..base.min(clusters) {
        set(cluster);
    }
    let end = first.saturating_add(sb.blocks_per_group);
    // D-472: only the part of each range inside the group is walked, so a
    // descriptor that names a huge range costs nothing.
    let mut mark = |start: u64, count: u64| {
        for block in start.max(first)..start.saturating_add(count).min(end) {
            set((block - first) / bpc);
        }
    };
    mark(desc.block_bitmap, 1);
    mark(desc.inode_bitmap, 1);
    mark(desc.inode_table, sb.inode_table_blocks());
    bitmap
}

fn block_bitmap_ok(sb: &Superblock, desc: &GroupDesc, bitmap: &[u8]) -> bool {
    if !sb.metadata_csum() {
        return true;
    }
    let len = usize::try_from(sb.clusters_per_group / 8).unwrap_or(usize::MAX);
    let crc = crc32c(sb.csum_seed, bitmap.get(..len).unwrap_or(bitmap));
    let wide = sb.has(INCOMPAT_64BIT) && sb.desc_size >= 64;
    if wide {
        crc == desc.block_bitmap_csum
    } else {
        crc & 0xFFFF == desc.block_bitmap_csum & 0xFFFF
    }
}

/// D-471: `ext4_valid_block_bitmap`, for every layout. The bitmap of `group`
/// must mark in use the superblock and descriptor copies at its start and
/// every bitmap and inode-table block that any group keeps inside it. A
/// block read through a descriptor that points at some other in-use block
/// is no bitmap and fails this.
fn bitmap_consistent(sb: &Superblock, meta: &MetaIndex, group: u64, bitmap: &[u8]) -> bool {
    let first = sb.group_first_block(group);
    let end = first.saturating_add(sb.blocks_per_group);
    let bpc = sb.blocks_per_cluster.max(1);
    let base = sb.base_meta_blocks(group).div_ceil(bpc);
    let clusters = sb.group_clusters(group);
    if !(0..base.min(clusters)).all(|c| bit_set(bitmap, c)) {
        return false;
    }
    meta.within(first, end).iter().all(|&(start, len)| {
        let last = start.saturating_add(len).min(end);
        let start = start.max(first);
        let (from, to) = ((start - first) / bpc, (last - first).div_ceil(bpc));
        (from..to.min(clusters)).all(|c| bit_set(bitmap, c))
    })
}

/// The block bitmap of one group, or `None` when it cannot be trusted.
pub fn group_bitmap(
    blocks: &Blocks<'_, '_>,
    meta: &MetaIndex,
    group: u64,
    desc: &GroupDesc,
    stats: &mut FreeStats,
) -> Option<Vec<u8>> {
    let sb = blocks.sb;
    if !desc.usable() {
        stats.groups_unreadable += 1;
        return None;
    }
    if desc.block_uninit() && desc.stale {
        // The group may have been put to use since the backup was written,
        // and its bitmap block may never have been written at all.
        stats.groups_unreadable += 1;
        return None;
    }
    if desc.block_uninit() && sb.group_csum() {
        stats.groups_uninit += 1;
        return Some(uninit_bitmap(sb, group, desc));
    }
    let Ok(bitmap) = blocks.read(desc.block_bitmap) else {
        stats.groups_unreadable += 1;
        return None;
    };
    if !block_bitmap_ok(sb, desc, &bitmap) {
        stats.bitmap_csum_errors += 1;
        return None;
    }
    if !bitmap_consistent(sb, meta, group, &bitmap) {
        stats.bitmap_inconsistent += 1;
        return None;
    }
    Some(bitmap)
}

/// Bit `cluster` (relative to the group) of a block bitmap: true when in use.
pub fn bit_set(bitmap: &[u8], cluster: u64) -> bool {
    usize::try_from(cluster / 8)
        .ok()
        .and_then(|i| bitmap.get(i))
        .is_some_and(|byte| byte >> (cluster % 8) & 1 != 0)
}

/// Appends free runs as byte extents, joining a run to the previous extent
/// when they touch (a free run may cross a group boundary).
struct ExtentSink<'a> {
    extents: &'a mut Vec<Extent>,
    pending: Option<Extent>,
}

impl ExtentSink<'_> {
    fn push(&mut self, extent: Extent) -> Result<()> {
        match self.pending.as_mut() {
            Some(open) if open.offset.saturating_add(open.len) == extent.offset => {
                open.len = open.len.saturating_add(extent.len);
            }
            _ => {
                if let Some(done) = self.pending.replace(extent) {
                    push_free(self.extents, done)?;
                }
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        if let Some(done) = self.pending.take() {
            push_free(self.extents, done)?;
        }
        Ok(())
    }
}

/// Free clusters of every group as byte extents inside the image, in order.
/// Bitmaps are read one group at a time and not kept.
///
/// D-470: only clusters inside the readable image count as free, so the
/// free count is the size of the extents; a group past the image end, or
/// one whose descriptor lay past it, is counted in `groups_past_end`.
pub fn free_extents(
    blocks: &Blocks<'_, '_>,
    groups: &[GroupDesc],
    meta: &MetaIndex,
) -> Result<(Vec<Extent>, FreeStats)> {
    let sb = blocks.sb;
    let mut stats = FreeStats::default();
    let mut extents = Vec::new();
    let mut sink = ExtentSink {
        extents: &mut extents,
        pending: None,
    };
    let volume_end = blocks.ctx.offset.saturating_add(blocks.ctx.max_len);
    let readable_blocks = sb
        .blocks_count
        .min(blocks.ctx.max_len / sb.block_size.max(1));
    let past_end = |group: u64| sb.group_first_block(group) >= readable_blocks;
    let listed = groups.len() as u64;
    for group in listed..sb.groups {
        if past_end(group) {
            stats.groups_past_end = sb.groups - group;
            break;
        }
        stats.groups_unreadable += 1;
    }
    for (group, desc) in (0u64..).zip(groups) {
        if blocks.ctx.reads.stop.reached() {
            break;
        }
        if past_end(group) {
            stats.groups_past_end += 1;
            continue;
        }
        let Some(bitmap) = group_bitmap(blocks, meta, group, desc, &mut stats) else {
            continue;
        };
        let first_cluster = sb.group_first_block(group) / sb.blocks_per_cluster;
        let count = sb.group_clusters(group);
        let mut free_here = 0u64;
        let mut cluster = 0u64;
        while cluster < count {
            if bit_set(&bitmap, cluster) {
                cluster += 1;
                continue;
            }
            let start = cluster;
            while cluster < count && !bit_set(&bitmap, cluster) {
                cluster += 1;
            }
            free_here += cluster - start;
            let offset = (first_cluster + start)
                .checked_mul(sb.cluster_size)
                .and_then(|rel| blocks.ctx.offset.checked_add(rel));
            let Some(offset) = offset else { continue };
            let stop = offset
                .saturating_add((cluster - start).saturating_mul(sb.cluster_size))
                .min(volume_end);
            if stop > offset {
                stats.free_clusters += (stop - offset).div_ceil(sb.cluster_size);
                sink.push(Extent {
                    offset,
                    len: stop - offset,
                })?;
            }
        }
        if free_here != desc.free_blocks {
            stats.free_count_mismatch += 1;
        }
    }
    sink.finish()?;
    Ok((extents, stats))
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn superblock() -> Superblock {
        let mut buf = vec![0u8; 1024];
        buf[0x38..0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
        buf[0x00..0x04].copy_from_slice(&512u32.to_le_bytes()); // inodes
        buf[0x04..0x08].copy_from_slice(&32768u32.to_le_bytes()); // blocks
        buf[0x14..0x18].copy_from_slice(&1u32.to_le_bytes()); // first data block
        buf[0x20..0x24].copy_from_slice(&8192u32.to_le_bytes()); // blocks per group
        buf[0x24..0x28].copy_from_slice(&8192u32.to_le_bytes());
        buf[0x28..0x2C].copy_from_slice(&128u32.to_le_bytes()); // inodes per group
        buf[0x4C..0x50].copy_from_slice(&1u32.to_le_bytes()); // rev
        buf[0x58..0x5A].copy_from_slice(&128u16.to_le_bytes()); // inode size
        buf[0x60..0x64].copy_from_slice(&INCOMPAT_FLEX_BG.to_le_bytes());
        Superblock::parse(&buf).unwrap()
    }

    fn desc(block_bitmap: u64, inode_bitmap: u64, inode_table: u64) -> GroupDesc {
        GroupDesc {
            block_bitmap,
            inode_bitmap,
            inode_table,
            csum_ok: true,
            pointers_ok: true,
            ..GroupDesc::default()
        }
    }

    #[test]
    fn d471_descriptor_pointers_must_avoid_the_start_of_their_group() {
        let sb = superblock();
        assert!(pointers_valid(&sb, 1, &desc(300, 301, 302)));
        // The superblock and descriptor copies at the start of group 1.
        assert!(!pointers_valid(&sb, 1, &desc(8193, 301, 302)));
        // Past the volume, and an inode table that runs past it.
        assert!(!pointers_valid(&sb, 1, &desc(40_000, 301, 302)));
        assert!(!pointers_valid(&sb, 1, &desc(300, 301, 32_767)));
        assert!(!pointers_valid(&sb, 1, &desc(0, 301, 302)));
    }

    #[test]
    fn d471_two_groups_naming_one_bitmap_are_both_refused() {
        let sb = superblock();
        let table = sb.inode_table_blocks();
        let mut groups = vec![
            desc(300, 301, 310),
            desc(302, 303, 310 + table),
            desc(300, 305, 310 + 2 * table),
            desc(306, 307, 310 + 3 * table),
        ];
        reject_overlaps(&sb, &mut groups);
        let ok: Vec<bool> = groups.iter().map(|d| d.pointers_ok).collect();
        assert_eq!(ok, [false, true, false, true]);
        // An inode table that covers another group's bitmap.
        let mut groups = vec![desc(300, 301, 302), desc(305, 306, 400)];
        reject_overlaps(&sb, &mut groups);
        assert!(!groups[0].pointers_ok && !groups[1].pointers_ok);
    }
}
