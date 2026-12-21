//! Block-group descriptors and the free-space map built from the block
//! bitmaps (D-371, D-373).

use super::crc::{crc16, crc32c};
use super::reader::Blocks;
use super::superblock::{Superblock, INCOMPAT_64BIT};
use super::{le16, le32};
use crate::fs::push_free;
use crate::util::Extent;
use anyhow::Result;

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
}

impl GroupDesc {
    pub fn block_uninit(&self) -> bool {
        self.flags & BG_BLOCK_UNINIT != 0
    }

    pub fn inode_uninit(&self) -> bool {
        self.flags & BG_INODE_UNINIT != 0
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
    }
}

/// Read every group descriptor. A descriptor block that cannot be read leaves
/// its groups with `csum_ok == false`, so they are never called free.
///
/// D-376: through a backup superblock the descriptors come from the primary
/// table where a descriptor checksum proves them right, since the backup
/// table is only rewritten by `mke2fs` and `resize2fs`; the rest come from
/// the backup and are marked stale.
pub fn read_groups(blocks: &Blocks<'_, '_>) -> Result<Vec<GroupDesc>> {
    let sb = blocks.sb;
    let per_block = sb.descs_per_block();
    let desc_len = usize::try_from(sb.desc_size).unwrap_or(32);
    let mut groups = Vec::with_capacity(usize::try_from(sb.groups).unwrap_or(0));
    let checked = sb.metadata_csum() || sb.group_csum();
    for nr in 0..sb.gdt_blocks() {
        let at_block = sb.descriptor_block(nr);
        let bytes = blocks.read(at_block).ok();
        let primary_at = sb.primary_descriptor_block(nr);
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
            let desc = fresh.unwrap_or_else(|| {
                let mut desc = slice(&bytes).unwrap_or_default();
                desc.stale = primary_at != at_block;
                desc
            });
            groups.push(desc);
        }
    }
    Ok(groups)
}

/// Why a group's clusters were not all classified from its bitmap.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FreeStats {
    pub free_clusters: u64,
    /// Groups whose descriptor checksum failed or whose bitmap lay outside the
    /// volume or could not be read; their clusters count as in use.
    pub groups_unreadable: u64,
    /// Groups whose block bitmap checksum failed; their clusters count as in use.
    pub bitmap_csum_errors: u64,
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
    let inode_table_blocks = sb
        .inodes_per_group
        .saturating_mul(sb.inode_size)
        .div_ceil(sb.block_size);
    let mut mark = |start: u64, count: u64| {
        for block in start..start.saturating_add(count) {
            if block >= first && block < end {
                set((block - first) / bpc);
            }
        }
    };
    mark(desc.block_bitmap, 1);
    mark(desc.inode_bitmap, 1);
    mark(desc.inode_table, inode_table_blocks);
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

/// The block bitmap of one group, or `None` when it cannot be trusted.
pub fn group_bitmap(
    blocks: &Blocks<'_, '_>,
    group: u64,
    desc: &GroupDesc,
    stats: &mut FreeStats,
) -> Option<Vec<u8>> {
    let sb = blocks.sb;
    if !desc.csum_ok {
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
pub fn free_extents(
    blocks: &Blocks<'_, '_>,
    groups: &[GroupDesc],
) -> Result<(Vec<Extent>, FreeStats)> {
    let sb = blocks.sb;
    let mut stats = FreeStats::default();
    let mut extents = Vec::new();
    let mut sink = ExtentSink {
        extents: &mut extents,
        pending: None,
    };
    let volume_end = blocks.ctx.offset.saturating_add(blocks.ctx.max_len);
    for (group, desc) in (0u64..).zip(groups) {
        if blocks.ctx.reads.stop.reached() {
            break;
        }
        let Some(bitmap) = group_bitmap(blocks, group, desc, &mut stats) else {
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
                sink.push(Extent {
                    offset,
                    len: stop - offset,
                })?;
            }
        }
        if free_here != desc.free_blocks {
            stats.free_count_mismatch += 1;
        }
        stats.free_clusters += free_here;
    }
    sink.finish()?;
    Ok((extents, stats))
}
