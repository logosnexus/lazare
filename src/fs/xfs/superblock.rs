//! The XFS superblock: validation, features and allocation-group geometry
//! (D-384, D-385).

use super::{be16, be32, be64, crc_ok};
use anyhow::{bail, Result};

/// `XFSB`.
pub const MAGIC: &[u8; 4] = b"XFSB";
/// Bytes of the superblock that are parsed (the first sector holds it).
pub const SUPERBLOCK_LEN: usize = 512;
/// Byte offset of `sb_crc`.
pub const CRC_AT: usize = 224;

const VERSION_NUMBITS: u16 = 0x000f;
const VERSION_LOGV2: u16 = 0x0400;
const VERSION_DIRV2: u16 = 0x2000;
const VERSION_MOREBITS: u16 = 0x8000;
const FEATURES2_FTYPE: u32 = 0x200;

pub const INCOMPAT_FTYPE: u32 = 0x1;
pub const INCOMPAT_SPINODES: u32 = 0x2;
const INCOMPAT_META_UUID: u32 = 0x4;
pub const INCOMPAT_BIGTIME: u32 = 0x8;
pub const INCOMPAT_NEEDSREPAIR: u32 = 0x10;
pub const INCOMPAT_NREXT64: u32 = 0x20;
/// File range exchange: only adds log items, which are not replayed.
const INCOMPAT_EXCHANGE: u32 = 0x40;
/// Parent pointers: extended attributes, which are not read.
const INCOMPAT_PARENT: u32 = 0x80;
/// Every incompatible feature this reader handles (D-385, D-482): those that
/// change what it reads, and two that leave it as it was. The others, among
/// them the metadata directory tree (0x100) and zoned realtime devices
/// (0x200), move what it reads, so the volume is refused, as a kernel that
/// does not know a feature refuses to mount it.
const INCOMPAT_KNOWN: u32 = INCOMPAT_FTYPE
    | INCOMPAT_SPINODES
    | INCOMPAT_META_UUID
    | INCOMPAT_BIGTIME
    | INCOMPAT_NEEDSREPAIR
    | INCOMPAT_NREXT64
    | INCOMPAT_EXCHANGE
    | INCOMPAT_PARENT;

/// Feature names as `xfs_info` prints them, for the report's details.
const INCOMPAT_NAMES: &[(u32, &str)] = &[
    (INCOMPAT_FTYPE, "ftype"),
    (INCOMPAT_SPINODES, "sparse"),
    (INCOMPAT_META_UUID, "meta_uuid"),
    (INCOMPAT_BIGTIME, "bigtime"),
    (INCOMPAT_NEEDSREPAIR, "needsrepair"),
    (INCOMPAT_NREXT64, "nrext64"),
    (INCOMPAT_EXCHANGE, "exchange"),
    (INCOMPAT_PARENT, "parent"),
];
const RO_COMPAT_NAMES: &[(u32, &str)] = &[
    (0x1, "finobt"),
    (0x2, "rmapbt"),
    (0x4, "reflink"),
    (0x8, "inobtcount"),
];

/// Most allocation groups read from one volume (the format allows 2^32).
const MAX_AG_COUNT: u64 = 1 << 20;

/// A validated superblock.
#[derive(Debug, Clone)]
pub struct Superblock {
    pub block_size: u64,
    pub sector_size: u64,
    pub blocks: u64,
    pub ag_blocks: u64,
    pub ag_count: u64,
    pub ag_block_log: u32,
    pub inode_size: u64,
    pub inodes_per_block_log: u32,
    pub dir_block_size: u64,
    pub root_inode: u64,
    pub log_start: u64,
    pub log_blocks: u64,
    pub realtime_blocks: u64,
    pub inode_count: u64,
    /// `sb_ifree`: free inodes in allocated chunks, as last written (a
    /// lazy counter; an estimate on a volume not cleanly unmounted).
    pub free_inodes: u64,
    pub uuid: [u8; 16],
    /// The UUID version 5 metadata blocks carry (`sb_meta_uuid` when the
    /// volume's UUID was changed after mkfs).
    pub meta_uuid: [u8; 16],
    pub label: [u8; 12],
    /// Version 5: every metadata block carries a CRC32C, an owner and a UUID.
    pub v5: bool,
    pub ftype: bool,
    pub dirv2: bool,
    /// Version 2 log records (always on a version 5 volume).
    pub log_v2: bool,
    pub incompat: u32,
    pub ro_compat: u32,
}

/// True when `raw` starts with the superblock magic.
pub fn has_magic(raw: &[u8]) -> bool {
    raw.get(..4) == Some(MAGIC.as_slice())
}

fn log2_exact(value: u64) -> Option<u32> {
    value.is_power_of_two().then(|| value.trailing_zeros())
}

/// `N` bytes at `at`, or zeros when the buffer is too short.
fn bytes_at<const N: usize>(raw: &[u8], at: usize) -> [u8; N] {
    raw.get(at..at.saturating_add(N))
        .and_then(|bytes| <[u8; N]>::try_from(bytes).ok())
        .unwrap_or([0u8; N])
}

impl Superblock {
    /// Parse and validate the first sector of the volume.
    pub fn parse(raw: &[u8]) -> Result<Self> {
        if !has_magic(raw) {
            bail!("xfs: no superblock magic");
        }
        let version = be16(raw, 100);
        let number = version & VERSION_NUMBITS;
        if number != 4 && number != 5 {
            bail!("xfs: superblock version {number} is not 4 or 5");
        }
        let v5 = number == 5;
        let block_size = u64::from(be32(raw, 4));
        let sector_size = u64::from(be16(raw, 102));
        let inode_size = u64::from(be16(raw, 104));
        let inodes_per_block = u64::from(be16(raw, 106));
        let block_log = raw.get(120).copied().map_or(0, u32::from);
        let sector_log = raw.get(121).copied().map_or(0, u32::from);
        let inode_log = raw.get(122).copied().map_or(0, u32::from);
        let inodes_per_block_log = raw.get(123).copied().map_or(0, u32::from);
        let ag_block_log = raw.get(124).copied().map_or(0, u32::from);
        let dir_block_log = raw.get(192).copied().map_or(0, u32::from);
        if !(512..=65536).contains(&block_size) || log2_exact(block_size) != Some(block_log) {
            bail!("xfs: block size {block_size} is not a power of two from 512 to 65536");
        }
        if !(512..=32768).contains(&sector_size)
            || log2_exact(sector_size) != Some(sector_log)
            || sector_size > block_size
        {
            bail!("xfs: sector size {sector_size} does not fit the block size");
        }
        if !(256..=2048).contains(&inode_size)
            || log2_exact(inode_size) != Some(inode_log)
            || inode_size > block_size
            || inodes_per_block != block_size / inode_size
            || log2_exact(inodes_per_block) != Some(inodes_per_block_log)
        {
            bail!("xfs: inode size {inode_size} does not fit the block size");
        }
        if v5 && inode_size < 512 {
            bail!("xfs: a version 5 volume has 512-byte inodes or larger");
        }
        let blocks = be64(raw, 8);
        let ag_blocks = u64::from(be32(raw, 84));
        let ag_count = u64::from(be32(raw, 88));
        if ag_blocks < 64
            || ag_block_log >= 32
            || (1u64 << ag_block_log) < ag_blocks
            || (1u64 << ag_block_log) >= ag_blocks.saturating_mul(2)
        {
            bail!("xfs: allocation group size {ag_blocks} does not match its log");
        }
        if ag_count == 0 || ag_count > MAX_AG_COUNT {
            bail!("xfs: {ag_count} allocation groups");
        }
        let span = ag_blocks.saturating_mul(ag_count);
        if blocks == 0 || blocks > span || blocks <= span - ag_blocks {
            bail!("xfs: {blocks} blocks do not fill {ag_count} groups of {ag_blocks}");
        }
        if blocks.checked_mul(block_size).is_none() {
            bail!("xfs: the volume size overflows");
        }
        if dir_block_log > 16 || (block_size << dir_block_log) > 65536 {
            bail!("xfs: directory block size out of range");
        }
        let sector = raw
            .get(..usize::try_from(sector_size).unwrap_or(usize::MAX))
            .unwrap_or(raw);
        if v5 && !crc_ok(sector, CRC_AT) {
            bail!("xfs: superblock checksum mismatch");
        }
        let features2 = if version & VERSION_MOREBITS != 0 {
            be32(raw, 200)
        } else {
            0
        };
        let incompat = if v5 { be32(raw, 216) } else { 0 };
        if incompat & !INCOMPAT_KNOWN != 0 {
            bail!(
                "xfs: unknown incompatible features {:#x}",
                incompat & !INCOMPAT_KNOWN
            );
        }
        let uuid = bytes_at::<16>(raw, 32);
        let meta_uuid = if incompat & INCOMPAT_META_UUID != 0 {
            bytes_at::<16>(raw, 248)
        } else {
            uuid
        };
        let label = bytes_at::<12>(raw, 108);
        Ok(Self {
            block_size,
            sector_size,
            blocks,
            ag_blocks,
            ag_count,
            ag_block_log,
            inode_size,
            inodes_per_block_log,
            dir_block_size: block_size << dir_block_log,
            root_inode: be64(raw, 56),
            log_start: be64(raw, 48),
            log_blocks: u64::from(be32(raw, 96)),
            realtime_blocks: be64(raw, 16),
            inode_count: be64(raw, 128),
            free_inodes: be64(raw, 136),
            uuid,
            meta_uuid,
            label,
            v5,
            ftype: if v5 {
                incompat & INCOMPAT_FTYPE != 0
            } else {
                features2 & FEATURES2_FTYPE != 0
            },
            dirv2: v5 || version & VERSION_DIRV2 != 0,
            log_v2: v5 || version & VERSION_LOGV2 != 0,
            incompat,
            ro_compat: if v5 { be32(raw, 212) } else { 0 },
        })
    }

    /// Blocks in allocation group `ag` (the last one may be short).
    pub fn ag_len(&self, ag: u64) -> u64 {
        let start = ag.saturating_mul(self.ag_blocks);
        self.blocks.saturating_sub(start).min(self.ag_blocks)
    }

    /// Volume-relative byte offset of block `agbno` of group `ag`.
    pub fn ag_byte(&self, ag: u64, agbno: u64) -> Option<u64> {
        ag.checked_mul(self.ag_blocks)?
            .checked_add(agbno)?
            .checked_mul(self.block_size)
    }

    /// Split a file-system block number into `(group, block in group)`.
    pub fn split_fsb(&self, fsb: u64) -> Option<(u64, u64)> {
        let ag = fsb >> self.ag_block_log;
        let agbno = fsb & ((1u64 << self.ag_block_log) - 1);
        (ag < self.ag_count && agbno < self.ag_len(ag)).then_some((ag, agbno))
    }

    /// Volume-relative byte offset of file-system block `fsb`.
    pub fn fsb_byte(&self, fsb: u64) -> Option<u64> {
        let (ag, agbno) = self.split_fsb(fsb)?;
        self.ag_byte(ag, agbno)
    }

    /// Volume-relative byte offset of inode `ino`, if the number is in range.
    pub fn inode_byte(&self, ino: u64) -> Option<u64> {
        let agino_bits = self.ag_block_log + self.inodes_per_block_log;
        let ag = ino.checked_shr(agino_bits)?;
        let agbno = (ino >> self.inodes_per_block_log) & ((1u64 << self.ag_block_log) - 1);
        let slot = ino & ((1u64 << self.inodes_per_block_log) - 1);
        if ag >= self.ag_count || agbno >= self.ag_len(ag) {
            return None;
        }
        self.ag_byte(ag, agbno)?
            .checked_add(slot.checked_mul(self.inode_size)?)
    }

    /// Inode number of `agino` in group `ag`.
    pub fn inode_number(&self, ag: u64, agino: u64) -> u64 {
        (ag << (self.ag_block_log + self.inodes_per_block_log)) | agino
    }

    /// True when inode chunk `agino` of group `ag` (64 inodes from it) lies
    /// after the group's header sectors and inside the group, as the
    /// kernel's `xfs_verify_agino` requires of an inode tree record (D-480).
    pub fn chunk_fits(&self, ag: u64, agino: u64) -> bool {
        let first_block = (4 * self.sector_size).div_ceil(self.block_size);
        let last = agino.saturating_add(63) >> self.inodes_per_block_log;
        agino >> self.inodes_per_block_log >= first_block && last < self.ag_len(ag)
    }

    /// True when some inode number needs more than 32 bits, so the low half
    /// of a number does not say which inode it is (D-483).
    pub fn wide_inodes(&self) -> bool {
        let agino_bits = self.ag_block_log + self.inodes_per_block_log;
        let last = self.inode_number(self.ag_count.saturating_sub(1), (1u64 << agino_bits) - 1);
        last > u64::from(u32::MAX)
    }

    pub fn has(&self, incompat: u32) -> bool {
        self.incompat & incompat != 0
    }

    /// Feature names for the report.
    pub fn features(&self) -> String {
        let mut names = vec![if self.v5 { "crc" } else { "v4" }];
        if self.ftype {
            names.push("ftype");
        }
        for &(flag, name) in INCOMPAT_NAMES {
            if flag != INCOMPAT_FTYPE && self.incompat & flag != 0 {
                names.push(name);
            }
        }
        for &(flag, name) in RO_COMPAT_NAMES {
            if self.ro_compat & flag != 0 {
                names.push(name);
            }
        }
        names.join(" ")
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::Read;

    fn first_sector(name: &str) -> Vec<u8> {
        let path = format!(
            "{}/tests/fixtures/xfs/{name}.img.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut raw = vec![0u8; 512];
        flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap())
            .read_exact(&mut raw)
            .unwrap();
        raw
    }

    #[test]
    fn d385_a_real_superblock_gives_its_geometry() {
        let sb = Superblock::parse(&first_sector("xfs_v5")).unwrap();
        assert!(sb.v5);
        assert_eq!(
            (sb.block_size, sb.sector_size, sb.inode_size),
            (4096, 512, 512)
        );
        assert_eq!(sb.ag_count, 2);
        assert_eq!(sb.blocks, 2 * sb.ag_blocks);
        // A block address packs the group above the block in the group.
        let fsb = (1u64 << sb.ag_block_log) | 7;
        assert_eq!(sb.split_fsb(fsb), Some((1, 7)));
        assert_eq!(sb.fsb_byte(fsb), Some((sb.ag_blocks + 7) * 4096));
        // A block past the last group is no address on this volume.
        assert_eq!(sb.split_fsb(5u64 << sb.ag_block_log), None);

        let v4 = Superblock::parse(&first_sector("xfs_v4")).unwrap();
        assert!(!v4.v5);
        assert_eq!(v4.inode_size, 256);
    }

    #[test]
    fn d385_a_block_size_that_disagrees_with_its_log_is_refused() {
        let mut raw = first_sector("xfs_v4");
        // Version 4 has no checksum, so only the field is wrong.
        raw[120] += 1;
        assert!(Superblock::parse(&raw).is_err());
        let mut raw = first_sector("xfs_v4");
        raw[124] += 1; // sb_agblklog
        assert!(Superblock::parse(&raw).is_err());
    }
}
