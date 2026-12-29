#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! XFS volumes (D-384 to D-396): free space from the free-space B+trees, a
//! check of the log, and deleted files from the inodes that kept their
//! extent lists.
//!
//! Every structure read from the image is untrusted. Each B+tree block is
//! checked for its magic, level, record count and, on a version 5 volume,
//! its CRC32C, block number, UUID and owner before a record is used, and
//! every walk is bounded by a block budget and a visited set.

mod btree;
mod dir;
mod inode;
mod log;
pub(super) mod orphans;
mod recover;
mod space;
mod superblock;

use super::{FsInfo, FsKind, VolumeCtx};
use crate::io::read_vec_at;
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use superblock::{Superblock, SUPERBLOCK_LEN};

pub use recover::{
    deleted_entries, deleted_entries_fuzz, NOTE_BTREE_MAP, NOTE_MAP_INCOMPLETE, NOTE_NAME_LOW_BITS,
    NOTE_REALTIME, NOTE_SIZE_FROM_EXTENTS, SOURCE_INODE,
};

pub(crate) fn be16(buf: &[u8], at: usize) -> u16 {
    buf.get(at..at.saturating_add(2))
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map_or(0, u16::from_be_bytes)
}

pub(crate) fn be32(buf: &[u8], at: usize) -> u32 {
    buf.get(at..at.saturating_add(4))
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map_or(0, u32::from_be_bytes)
}

pub(crate) fn be64(buf: &[u8], at: usize) -> u64 {
    buf.get(at..at.saturating_add(8))
        .and_then(|b| <[u8; 8]>::try_from(b).ok())
        .map_or(0, u64::from_be_bytes)
}

/// XFS metadata checksum: CRC32C of the structure with its four-byte CRC
/// field taken as zero, stored inverted in little-endian order.
pub(crate) fn crc_ok(data: &[u8], crc_at: usize) -> bool {
    let Some(stored) = data.get(crc_at..crc_at.saturating_add(4)) else {
        return false;
    };
    let (Some(head), Some(tail)) = (data.get(..crc_at), data.get(crc_at + 4..)) else {
        return false;
    };
    let crc = super::ext4::crc::crc32c(!0, head);
    let crc = super::ext4::crc::crc32c(crc, &[0; 4]);
    let crc = !super::ext4::crc::crc32c(crc, tail);
    stored == crc.to_le_bytes()
}

/// True when the volume at `offset` carries the XFS superblock magic.
pub fn looks_like(source: &dyn crate::io::ImageSource, offset: u64, image_len: u64) -> bool {
    if offset.saturating_add(SUPERBLOCK_LEN as u64) > image_len {
        return false;
    }
    read_vec_at(source, offset, SUPERBLOCK_LEN).is_ok_and(|sb| superblock::has_magic(&sb))
}

/// One opened volume: its validated superblock and bounded block reads.
pub(crate) struct Volume<'a, 'b> {
    pub ctx: &'a VolumeCtx<'b>,
    pub sb: Superblock,
}

impl<'a, 'b> Volume<'a, 'b> {
    pub(crate) fn open(ctx: &'a VolumeCtx<'b>) -> Result<Self> {
        let first = ctx
            .read_vec(ctx.offset, SUPERBLOCK_LEN)
            .context("xfs: cannot read the superblock")?;
        let sector = u64::from(be16(&first, 102));
        let raw = if sector > SUPERBLOCK_LEN as u64 && sector <= 32768 && sector <= ctx.max_len {
            ctx.read_vec(ctx.offset, usize::try_from(sector)?)?
        } else {
            first
        };
        let sb = Superblock::parse(&raw)?;
        Ok(Self { ctx, sb })
    }

    /// Absolute image offset of `len` bytes at volume-relative byte `rel`,
    /// if they lie inside the declared volume and the readable image.
    pub(crate) fn absolute(&self, rel: u64, len: u64) -> Option<u64> {
        let end = rel.checked_add(len)?;
        let declared = self.sb.blocks.checked_mul(self.sb.block_size)?;
        (end <= declared && end <= self.ctx.max_len).then(|| self.ctx.offset.saturating_add(rel))
    }

    /// Read `len` bytes at volume-relative byte `rel`.
    pub(crate) fn read_rel(&self, rel: u64, len: u64) -> Result<Vec<u8>> {
        let Some(at) = self.absolute(rel, len) else {
            bail!("xfs: a read at volume byte {rel} lies outside the volume");
        };
        self.ctx.read_vec(at, usize::try_from(len)?)
    }

    /// Read one block, given its volume-relative byte offset.
    pub(crate) fn read_block_at(&self, rel: u64) -> Result<Vec<u8>> {
        self.read_rel(rel, self.sb.block_size)
    }

    /// Read sector `index` of allocation group `ag` (its AGF, AGI or AGFL).
    pub(crate) fn read_ag_sector(&self, ag: u64, index: u64) -> Result<Vec<u8>> {
        let start = self.sb.ag_byte(ag, 0).context("xfs: group offset")?;
        let rel = start
            .checked_add(index.saturating_mul(self.sb.sector_size))
            .context("xfs: group offset")?;
        self.read_rel(rel, self.sb.sector_size)
    }
}

fn uuid_text(uuid: &[u8; 16]) -> String {
    let hex: String = uuid.iter().map(|b| format!("{b:02x}")).collect();
    let part = |range: std::ops::Range<usize>| hex.get(range).unwrap_or_default().to_string();
    format!(
        "{}-{}-{}-{}-{}",
        part(0..8),
        part(8..12),
        part(12..16),
        part(16..20),
        part(20..32)
    )
}

fn details(
    volume: &Volume<'_, '_>,
    stats: &space::FreeStats,
    log: &log::LogState,
) -> BTreeMap<String, String> {
    let sb = &volume.sb;
    let mut map = BTreeMap::new();
    map.insert("block_size".into(), sb.block_size.to_string());
    map.insert("sector_size".into(), sb.sector_size.to_string());
    map.insert("allocation_groups".into(), sb.ag_count.to_string());
    map.insert("ag_blocks".into(), sb.ag_blocks.to_string());
    map.insert("inode_size".into(), sb.inode_size.to_string());
    map.insert("inodes".into(), sb.inode_count.to_string());
    map.insert("uuid".into(), uuid_text(&sb.uuid));
    map.insert("version".into(), if sb.v5 { "5" } else { "4" }.to_string());
    map.insert("features".into(), sb.features());
    map.insert("log".into(), log.describe());
    let mut warnings = Vec::new();
    if let Some(warning) = log.warning() {
        warnings.push(warning);
    }
    if sb.realtime_blocks > 0 {
        warnings.push(format!(
            "a realtime section of {} block(s) lives on another device and was not read",
            sb.realtime_blocks
        ));
    }
    if sb.has(superblock::INCOMPAT_NEEDSREPAIR) {
        warnings.push("the volume is marked as needing xfs_repair".to_string());
    }
    if stats.groups_unreadable > 0 {
        warnings.push(format!(
            "{} allocation group(s) with an unreadable or damaged free-space tree counted as in use",
            stats.groups_unreadable
        ));
    }
    if stats.groups_past_end > 0 {
        warnings.push(format!(
            "{} allocation group(s) past the end of the image counted as in use",
            stats.groups_past_end
        ));
    }
    if stats.free_count_mismatch > 0 {
        warnings.push(format!(
            "{} allocation group(s) whose free count differs from the free-space tree",
            stats.free_count_mismatch
        ));
    }
    if !warnings.is_empty() {
        map.insert("warning".into(), warnings.join("; "));
    }
    map
}

/// Parse an XFS volume through its primary superblock.
pub fn parse(ctx: &VolumeCtx<'_>) -> Result<FsInfo> {
    let volume = Volume::open(ctx)?;
    let sb = &volume.sb;
    let (free, stats) = space::free_space(&volume)?;
    let (free_extents, free_blocks) = space::byte_extents(&volume, &free)?;
    let log = log::state(&volume);
    let declared = sb.blocks.saturating_mul(sb.block_size);
    let mut details = details(&volume, &stats, &log);
    if declared > ctx.max_len {
        details.insert(
            "volume_clamped".into(),
            format!("declared {declared} bytes, image holds {}", ctx.max_len),
        );
    }
    let label = String::from_utf8_lossy(&sb.label);
    let label = label.trim_end_matches('\0');
    Ok(FsInfo {
        kind: FsKind::Xfs,
        offset: ctx.offset,
        length: declared.min(ctx.max_len),
        bytes_per_sector: u32::try_from(sb.sector_size).unwrap_or(512),
        sectors_per_cluster: u32::try_from(sb.block_size / sb.sector_size).unwrap_or(1),
        cluster_size: sb.block_size,
        data_start: ctx.offset,
        total_clusters: sb.blocks,
        free_clusters: free_blocks,
        free_extents,
        partition_index: ctx.partition_index,
        partition_type: ctx.partition_type.clone(),
        label: super::sanitize_name(label, 64),
        details,
        fat_cache: None,
        boot_at: None,
    })
}

/// True when the superblock at the volume start passes validation.
pub(crate) fn superblock_valid(ctx: &VolumeCtx<'_>) -> bool {
    Volume::open(ctx).is_ok()
}

/// Bounded parser entry point for the `xfs_volume` fuzz target.
#[doc(hidden)]
pub fn parse_fuzz(image: &[u8]) -> Option<FsInfo> {
    let source = super::fat32::SliceSource { data: image };
    let ctx = VolumeCtx {
        source: &source,
        offset: 0,
        max_len: image.len() as u64,
        partition_index: None,
        partition_type: None,
        reads: Default::default(),
        fat: None,
    };
    parse(&ctx).ok()
}
