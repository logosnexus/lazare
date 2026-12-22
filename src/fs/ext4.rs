#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! ext2, ext3 and ext4 volumes (D-370 to D-381): free space from the block
//! bitmaps, and deleted files from the inodes and the journal.
//!
//! Every structure read from the image is untrusted. Counts that size a read
//! or an allocation are checked against the superblock geometry and against
//! hard caps, and every walk (group table, extent tree, journal, directory
//! tree) is bounded.

pub(crate) mod crc;
mod dir;
mod groups;
mod inode;
mod journal;
mod reader;
mod recover;
mod superblock;

use super::{FsInfo, FsKind, VolumeCtx};
use crate::io::read_vec_at;
use anyhow::{bail, Context, Result};
use groups::{GroupDesc, MetaIndex};
use inode::Inode;
use reader::Blocks;
use std::collections::BTreeMap;
pub use superblock::Flavor;
use superblock::{Superblock, SUPERBLOCK_LEN, SUPERBLOCK_OFFSET};

pub use recover::{
    deleted_entries, deleted_entries_fuzz, NOTE_EXTENT_CSUM, NOTE_FROM_JOURNAL,
    NOTE_MAP_INCOMPLETE, SOURCE_INODE, SOURCE_JOURNAL,
};

/// Magic number of every jbd2 journal block (big-endian on disk).
pub(crate) const JOURNAL_MAGIC: u32 = 0xC03B_3998;

/// The most bytes of journal one parse reads to replay it (D-374).
const MAX_REPLAY_BYTES: u64 = 256 << 20;

pub(crate) fn le16(buf: &[u8], at: usize) -> u16 {
    buf.get(at..at.saturating_add(2))
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map_or(0, u16::from_le_bytes)
}

pub(crate) fn le32(buf: &[u8], at: usize) -> u32 {
    buf.get(at..at.saturating_add(4))
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map_or(0, u32::from_le_bytes)
}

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

/// True when the volume at `offset` carries the ext superblock magic.
pub fn looks_like(source: &dyn crate::io::ImageSource, offset: u64, image_len: u64) -> bool {
    let at = offset.saturating_add(SUPERBLOCK_OFFSET);
    if at.saturating_add(SUPERBLOCK_LEN as u64) > image_len {
        return false;
    }
    read_vec_at(source, at, SUPERBLOCK_LEN).is_ok_and(|sb| superblock::has_magic(&sb))
}

impl Flavor {
    fn kind(self) -> FsKind {
        match self {
            Flavor::Ext2 => FsKind::Ext2,
            Flavor::Ext3 => FsKind::Ext3,
            Flavor::Ext4 => FsKind::Ext4,
        }
    }
}

/// True when the primary superblock passes validation.
pub(crate) fn superblock_valid(ctx: &VolumeCtx<'_>) -> bool {
    read_superblock(
        ctx,
        SuperblockAt {
            at: ctx.offset.saturating_add(SUPERBLOCK_OFFSET),
            group: 0,
        },
    )
    .is_ok()
}

/// How the journal shaped what was read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum JournalState {
    None,
    Clean,
    /// Blocks taken from the journal; whether replay stopped early (D-476);
    /// copies left out for a bad tag checksum.
    Replayed {
        blocks: usize,
        capped: bool,
        bad_tags: u64,
    },
    External,
    Unreadable(String),
}

/// One opened volume: superblock, descriptors and the replay overlay.
pub(crate) struct Volume<'a, 'b> {
    pub blocks: Blocks<'a, 'b>,
    pub groups: Vec<GroupDesc>,
    /// Where every usable descriptor's metadata lies (D-471).
    pub meta: MetaIndex,
    journal: JournalState,
}

/// Where the superblock was read: the primary one, or the backup at an
/// absolute offset in `group`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SuperblockAt {
    pub at: u64,
    pub group: u64,
}

fn read_superblock(ctx: &VolumeCtx<'_>, at: SuperblockAt) -> Result<Superblock> {
    let raw = read_vec_at(ctx.source, at.at, SUPERBLOCK_LEN)
        .with_context(|| format!("ext: cannot read the superblock at byte {}", at.at))?;
    let mut sb = Superblock::parse(&raw)?;
    sb.backup_group = at.group;
    Ok(sb)
}

impl<'a, 'b> Volume<'a, 'b> {
    pub(crate) fn open(ctx: &'a VolumeCtx<'b>, sb: &'a Superblock) -> Result<Self> {
        let mut blocks = Blocks {
            ctx,
            sb,
            overlay: None,
        };
        let mut groups = groups::read_groups(&blocks)?;
        let journal = if !sb.has_journal() {
            JournalState::None
        } else if sb.external_journal {
            JournalState::External
        } else if !sb.needs_recovery() {
            JournalState::Clean
        } else {
            let probe = Volume {
                blocks: Blocks {
                    ctx,
                    sb,
                    overlay: None,
                },
                groups: groups.clone(),
                meta: MetaIndex::default(),
                journal: JournalState::None,
            };
            // D-578: what the replay keeps comes out of the memory one
            // metadata read may take under `--max-memory`.
            let budget = journal::ReplayBudget {
                read_bytes: MAX_REPLAY_BYTES,
                memory: match ctx.reads.max_read_bytes {
                    0 => journal::MAX_REPLAY_MEMORY,
                    n => n.min(journal::MAX_REPLAY_MEMORY),
                },
            };
            match probe
                .journal()
                .map(|j| journal::replay_overlay(&probe.blocks, &j, budget))
            {
                Ok(overlay) => {
                    let state = JournalState::Replayed {
                        blocks: overlay.blocks.len(),
                        capped: overlay.capped,
                        bad_tags: overlay.bad_tags,
                    };
                    blocks.overlay = Some(overlay);
                    groups = groups::read_groups(&blocks)?;
                    state
                }
                Err(err) => JournalState::Unreadable(format!("{err:#}")),
            }
        };
        let meta = MetaIndex::new(sb, &groups);
        Ok(Self {
            blocks,
            groups,
            meta,
            journal,
        })
    }

    /// The journal of this volume, opened through its inode.
    pub(crate) fn journal(&self) -> Result<journal::Journal> {
        let sb = self.blocks.sb;
        let Some((inode, _)) = self.inode(u64::from(sb.journal_inum)) else {
            bail!("ext: the journal inode is unreadable");
        };
        journal::open(&self.blocks, &inode)
    }

    /// Image offset of inode `number`, unless its slot was never initialised.
    pub(crate) fn inode_offset(&self, number: u64) -> Option<u64> {
        let sb = self.blocks.sb;
        if number == 0 || number > sb.inodes_count {
            return None;
        }
        let group = (number - 1) / sb.inodes_per_group;
        let index = (number - 1) % sb.inodes_per_group;
        let desc = self.groups.get(usize::try_from(group).ok()?)?;
        // D-471: a descriptor whose checksum failed or whose pointers are not
        // its own metadata drives no inode read.
        if !desc.usable() {
            return None;
        }
        if sb.group_csum()
            && (desc.inode_uninit()
                || index >= sb.inodes_per_group.saturating_sub(desc.itable_unused))
        {
            return None;
        }
        let byte = index.checked_mul(sb.inode_size)?;
        let block = desc.inode_table.checked_add(byte / sb.block_size)?;
        let at = self.blocks.offset_of(block)?;
        Some(at + byte % sb.block_size)
    }

    /// Read inode `number` as the volume holds it now (after replay).
    pub(crate) fn inode(&self, number: u64) -> Option<(Inode, u64)> {
        let at = self.inode_offset(number)?;
        let sb = self.blocks.sb;
        let block = (at - self.blocks.ctx.offset) / sb.block_size;
        let within = usize::try_from((at - self.blocks.ctx.offset) % sb.block_size).ok()?;
        let bytes = self.blocks.read(block).ok()?;
        let len = usize::try_from(sb.inode_size).ok()?;
        let raw = bytes.get(within..within + len)?;
        Some((inode::parse(sb, number, raw)?, at))
    }
}

fn features(sb: &Superblock) -> String {
    let mut names = Vec::new();
    for &(flag, name) in superblock::COMPAT_NAMES {
        if sb.compat & flag != 0 {
            names.push(name);
        }
    }
    for &(flag, name) in superblock::INCOMPAT_NAMES {
        if sb.incompat & flag != 0 {
            names.push(name);
        }
    }
    for &(flag, name) in superblock::RO_COMPAT_NAMES {
        if sb.ro_compat & flag != 0 {
            names.push(name);
        }
    }
    names.join(" ")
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
    sb: &Superblock,
    volume: &Volume<'_, '_>,
    stats: &groups::FreeStats,
    at: SuperblockAt,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("block_size".into(), sb.block_size.to_string());
    if sb.blocks_per_cluster > 1 {
        map.insert("bigalloc_cluster_size".into(), sb.cluster_size.to_string());
    }
    map.insert("block_groups".into(), sb.groups.to_string());
    map.insert("inodes".into(), sb.inodes_count.to_string());
    map.insert("uuid".into(), uuid_text(&sb.uuid));
    map.insert("features".into(), features(sb));
    map.insert(
        "state".into(),
        if sb.state & 1 != 0 {
            "clean"
        } else {
            "not clean"
        }
        .to_string(),
    );
    let journal = match &volume.journal {
        JournalState::None => "none".to_string(),
        JournalState::Clean => "internal, empty".to_string(),
        JournalState::Replayed {
            blocks,
            capped,
            bad_tags,
        } => {
            let mut text = format!("internal, {blocks} block(s) replayed from it");
            if *capped {
                text.push_str(
                    "; replay stopped before the end of the log, so later changes are missing",
                );
            }
            if *bad_tags > 0 {
                text.push_str(&format!(
                    "; {bad_tags} block copy(ies) with a bad checksum left out"
                ));
            }
            text
        }
        JournalState::External => {
            "external device, not read; free space is as last written".to_string()
        }
        JournalState::Unreadable(why) => {
            format!("internal, needs replay but unreadable ({why}); free space is as last written")
        }
    };
    map.insert("journal".into(), journal);
    if at.group > 0 {
        map.insert(
            "superblock".into(),
            format!("backup in group {} at byte {}", at.group, at.at),
        );
    }
    let mut warnings = Vec::new();
    if let JournalState::Replayed {
        capped, bad_tags, ..
    } = &volume.journal
    {
        if *capped || *bad_tags > 0 {
            warnings.push(
                "the journal was only partly replayed: free space and deleted files may be \
                 as last written to disk"
                    .to_string(),
            );
        }
    }
    if stats.groups_unreadable > 0 {
        warnings.push(format!(
            "{} group(s) with a bad descriptor or unreadable bitmap counted as in use",
            stats.groups_unreadable
        ));
    }
    if stats.bitmap_csum_errors > 0 {
        warnings.push(format!(
            "{} group(s) with a block bitmap checksum mismatch counted as in use",
            stats.bitmap_csum_errors
        ));
    }
    if stats.bitmap_inconsistent > 0 {
        warnings.push(format!(
            "{} group(s) whose block bitmap does not mark its own metadata in use counted as in use",
            stats.bitmap_inconsistent
        ));
    }
    if stats.free_count_mismatch > 0 {
        warnings.push(format!(
            "{} group(s) whose free count differs from the bitmap",
            stats.free_count_mismatch
        ));
    }
    if !warnings.is_empty() {
        map.insert("warning".into(), warnings.join("; "));
    }
    map
}

/// Parse an ext2/3/4 volume through the superblock at `at`.
pub(crate) fn parse_at(ctx: &VolumeCtx<'_>, at: SuperblockAt) -> Result<FsInfo> {
    let sb = read_superblock(ctx, at)?;
    let volume = Volume::open(ctx, &sb)?;
    let (free_extents, stats) = groups::free_extents(&volume.blocks, &volume.groups, &volume.meta)?;
    let declared = sb.blocks_count.saturating_mul(sb.block_size);
    let mut details = details(&sb, &volume, &stats, at);
    if declared > ctx.max_len {
        let mut text = format!("declared {declared} bytes, image holds {}", ctx.max_len);
        if stats.groups_past_end > 0 {
            text.push_str(&format!(
                "; {} group(s) past the end of the image counted as in use",
                stats.groups_past_end
            ));
        }
        details.insert("volume_clamped".into(), text);
    }
    let label = String::from_utf8_lossy(&sb.label);
    Ok(FsInfo {
        kind: sb.flavor.kind(),
        offset: ctx.offset,
        length: declared.min(ctx.max_len),
        bytes_per_sector: 512,
        sectors_per_cluster: u32::try_from(sb.cluster_size / 512).unwrap_or(u32::MAX),
        cluster_size: sb.cluster_size,
        data_start: ctx.offset,
        total_clusters: sb.total_clusters(),
        free_clusters: stats.free_clusters,
        free_extents,
        partition_index: ctx.partition_index,
        partition_type: ctx.partition_type.clone(),
        label: super::sanitize_name(&label, 64),
        details,
        fat_cache: None,
        boot_at: (at.group > 0).then_some(at.at),
    })
}

/// Parse the volume through its primary superblock.
pub fn parse(ctx: &VolumeCtx<'_>) -> Result<FsInfo> {
    parse_at(
        ctx,
        SuperblockAt {
            at: ctx.offset.saturating_add(SUPERBLOCK_OFFSET),
            group: 0,
        },
    )
}

/// Find a backup superblock of a volume whose primary one is damaged
/// (D-376). Group 1 holds a backup in every layout but `sparse_super2`
/// without one there; its place depends on the block size and the group
/// size, so each block size is tried with the default group of
/// `8 × block size` blocks first and then with smaller power-of-two groups
/// down to 256 blocks (`mke2fs -g`). A candidate counts only when its own
/// block size, group size and group number say it is that backup.
pub(crate) fn find_backup(ctx: &VolumeCtx<'_>) -> Option<SuperblockAt> {
    let end = ctx.offset.saturating_add(ctx.max_len);
    for log in 0..=6u32 {
        let block = 1024u64 << log;
        let first_data = u64::from(block == 1024);
        let mut per_group = block.saturating_mul(8);
        while per_group >= 256 {
            let at = ctx
                .offset
                .saturating_add(per_group.saturating_add(first_data).saturating_mul(block));
            per_group /= 2;
            if at.saturating_add(SUPERBLOCK_LEN as u64) > end {
                continue;
            }
            let candidate = SuperblockAt { at, group: 1 };
            if let Ok(sb) = read_superblock(ctx, candidate) {
                if sb.block_size == block
                    && sb.group_nr == 1
                    && sb.blocks_per_group == per_group * 2
                {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Parse the volume through a backup superblock, when the primary one is gone.
pub fn parse_backup(ctx: &VolumeCtx<'_>) -> Result<Option<FsInfo>> {
    let Some(at) = find_backup(ctx) else {
        return Ok(None);
    };
    let mut fs = parse_at(ctx, at)?;
    fs.boot_at = Some(at.at);
    Ok(Some(fs))
}

/// The superblock location a detected volume was read through.
pub(crate) fn superblock_at(ctx: &VolumeCtx<'_>, boot_at: Option<u64>) -> SuperblockAt {
    match boot_at {
        Some(at) => SuperblockAt { at, group: 1 },
        None => SuperblockAt {
            at: ctx.offset.saturating_add(SUPERBLOCK_OFFSET),
            group: 0,
        },
    }
}

/// Bounded parser entry point for the `ext4_volume` fuzz target.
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
