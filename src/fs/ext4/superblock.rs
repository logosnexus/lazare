//! The ext2/ext3/ext4 superblock: validation, features and group geometry
//! (D-370, D-371).

use super::crc::crc32c;
use super::{le16, le32};
use anyhow::{bail, Result};

/// Byte offset of the primary superblock from the start of the volume.
pub const SUPERBLOCK_OFFSET: u64 = 1024;
/// Length of the superblock.
pub const SUPERBLOCK_LEN: usize = 1024;
/// `s_magic`.
pub const MAGIC: u16 = 0xEF53;
const MAGIC_AT: usize = 0x38;

pub const COMPAT_HAS_JOURNAL: u32 = 0x4;
pub const COMPAT_SPARSE_SUPER2: u32 = 0x200;

pub const INCOMPAT_FILETYPE: u32 = 0x2;
pub const INCOMPAT_RECOVER: u32 = 0x4;
pub const INCOMPAT_JOURNAL_DEV: u32 = 0x8;
pub const INCOMPAT_META_BG: u32 = 0x10;
pub const INCOMPAT_EXTENTS: u32 = 0x40;
pub const INCOMPAT_64BIT: u32 = 0x80;
const INCOMPAT_MMP: u32 = 0x100;
pub const INCOMPAT_FLEX_BG: u32 = 0x200;
const INCOMPAT_EA_INODE: u32 = 0x400;
const INCOMPAT_DIRDATA: u32 = 0x1000;
pub const INCOMPAT_CSUM_SEED: u32 = 0x2000;
const INCOMPAT_LARGEDIR: u32 = 0x4000;
pub const INCOMPAT_INLINE_DATA: u32 = 0x8000;
const INCOMPAT_ENCRYPT: u32 = 0x1_0000;
const INCOMPAT_CASEFOLD: u32 = 0x2_0000;
/// Every incompatible feature whose layout this reader knows. Any other one
/// may move the structures it reads, so the volume is refused (as the kernel
/// refuses to mount it).
const INCOMPAT_KNOWN: u32 = INCOMPAT_FILETYPE
    | INCOMPAT_RECOVER
    | INCOMPAT_META_BG
    | INCOMPAT_EXTENTS
    | INCOMPAT_64BIT
    | INCOMPAT_MMP
    | INCOMPAT_FLEX_BG
    | INCOMPAT_EA_INODE
    | INCOMPAT_DIRDATA
    | INCOMPAT_CSUM_SEED
    | INCOMPAT_LARGEDIR
    | INCOMPAT_INLINE_DATA
    | INCOMPAT_ENCRYPT
    | INCOMPAT_CASEFOLD;

pub const RO_COMPAT_SPARSE_SUPER: u32 = 0x1;
const RO_COMPAT_LARGE_FILE: u32 = 0x2;
const RO_COMPAT_BTREE_DIR: u32 = 0x4;
pub const RO_COMPAT_HUGE_FILE: u32 = 0x8;
pub const RO_COMPAT_GDT_CSUM: u32 = 0x10;
pub const RO_COMPAT_BIGALLOC: u32 = 0x200;
pub const RO_COMPAT_METADATA_CSUM: u32 = 0x400;

/// Features an ext3 volume may have (blkid's rule): anything beyond them
/// makes the volume ext4.
/// Feature names as `dumpe2fs` prints them, for the report's details.
pub const COMPAT_NAMES: &[(u32, &str)] = &[
    (0x1, "dir_prealloc"),
    (0x2, "imagic_inodes"),
    (COMPAT_HAS_JOURNAL, "has_journal"),
    (0x8, "ext_attr"),
    (0x10, "resize_inode"),
    (0x20, "dir_index"),
    (0x40, "lazy_bg"),
    (0x100, "exclude_bitmap"),
    (COMPAT_SPARSE_SUPER2, "sparse_super2"),
    (0x400, "fast_commit"),
    (0x800, "stable_inodes"),
    (0x1000, "orphan_file"),
];
pub const INCOMPAT_NAMES: &[(u32, &str)] = &[
    (0x1, "compression"),
    (INCOMPAT_FILETYPE, "filetype"),
    (INCOMPAT_RECOVER, "needs_recovery"),
    (INCOMPAT_META_BG, "meta_bg"),
    (INCOMPAT_EXTENTS, "extent"),
    (INCOMPAT_64BIT, "64bit"),
    (INCOMPAT_MMP, "mmp"),
    (INCOMPAT_FLEX_BG, "flex_bg"),
    (INCOMPAT_EA_INODE, "ea_inode"),
    (INCOMPAT_DIRDATA, "dirdata"),
    (INCOMPAT_CSUM_SEED, "metadata_csum_seed"),
    (INCOMPAT_LARGEDIR, "large_dir"),
    (INCOMPAT_INLINE_DATA, "inline_data"),
    (INCOMPAT_ENCRYPT, "encrypt"),
    (INCOMPAT_CASEFOLD, "casefold"),
];
pub const RO_COMPAT_NAMES: &[(u32, &str)] = &[
    (RO_COMPAT_SPARSE_SUPER, "sparse_super"),
    (RO_COMPAT_LARGE_FILE, "large_file"),
    (RO_COMPAT_BTREE_DIR, "btree_dir"),
    (RO_COMPAT_HUGE_FILE, "huge_file"),
    (RO_COMPAT_GDT_CSUM, "uninit_bg"),
    (0x20, "dir_nlink"),
    (0x40, "extra_isize"),
    (0x100, "quota"),
    (RO_COMPAT_BIGALLOC, "bigalloc"),
    (RO_COMPAT_METADATA_CSUM, "metadata_csum"),
    (0x1000, "read-only"),
    (0x2000, "project"),
    (0x8000, "verity"),
    (0x10000, "orphan_present"),
];

const EXT3_INCOMPAT: u32 = INCOMPAT_FILETYPE | INCOMPAT_RECOVER | INCOMPAT_META_BG;
const EXT3_RO_COMPAT: u32 = RO_COMPAT_SPARSE_SUPER | RO_COMPAT_LARGE_FILE | RO_COMPAT_BTREE_DIR;

/// Most block groups a volume may have before it is refused (D-371): the
/// descriptors are kept in memory, about 40 bytes each.
pub const MAX_GROUPS: u64 = 1 << 20;

/// Which member of the family the features make the volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// No journal, block maps.
    Ext2,
    /// A journal, block maps.
    Ext3,
    /// Any ext4-only feature.
    Ext4,
}

/// The fields of a validated superblock that the readers use.
#[derive(Debug, Clone)]
pub struct Superblock {
    pub block_size: u64,
    pub cluster_size: u64,
    /// Blocks per allocation cluster (1 without `bigalloc`).
    pub blocks_per_cluster: u64,
    pub blocks_count: u64,
    pub first_data_block: u64,
    pub blocks_per_group: u64,
    pub clusters_per_group: u64,
    pub inodes_per_group: u64,
    pub inodes_count: u64,
    pub inode_size: u64,
    pub groups: u64,
    pub desc_size: u64,
    pub first_meta_bg: u64,
    pub reserved_gdt: u64,
    pub compat: u32,
    pub incompat: u32,
    pub ro_compat: u32,
    pub uuid: [u8; 16],
    pub label: Vec<u8>,
    pub journal_inum: u32,
    pub external_journal: bool,
    pub backup_bgs: [u32; 2],
    /// Seed of every `metadata_csum` checksum.
    pub csum_seed: u32,
    pub state: u16,
    pub group_nr: u16,
    /// Group whose backup copy of the superblock this is (0 for the primary).
    /// Its descriptor table copy follows it (D-376).
    pub backup_group: u64,
    pub flavor: Flavor,
}

/// True when `buf` (a superblock) carries the ext magic number.
#[must_use]
pub fn has_magic(buf: &[u8]) -> bool {
    le16(buf, MAGIC_AT) == MAGIC
}

fn power_of_two_shift(log: u32, base: u64, max_log: u32) -> Option<u64> {
    (log <= max_log).then(|| base << log)
}

impl Superblock {
    /// Validate and decode a superblock. Every field that sizes a later read
    /// or allocation is checked here.
    pub fn parse(buf: &[u8]) -> Result<Self> {
        if buf.len() < SUPERBLOCK_LEN || !has_magic(buf) {
            bail!("ext: no superblock magic");
        }
        let incompat = le32(buf, 0x60);
        let ro_compat = le32(buf, 0x64);
        let compat = le32(buf, 0x5C);
        if incompat & INCOMPAT_JOURNAL_DEV != 0 {
            bail!("ext: this is an external journal device, not a file system");
        }
        if incompat & !INCOMPAT_KNOWN != 0 {
            bail!(
                "ext: unknown incompatible feature(s) {:#x}",
                incompat & !INCOMPAT_KNOWN
            );
        }
        check_superblock_csum(buf, ro_compat)?;
        let mut sb = Self::geometry(buf, compat, incompat, ro_compat)?;
        sb.csum_seed = if incompat & INCOMPAT_CSUM_SEED != 0 {
            le32(buf, 0x270)
        } else {
            crc32c(!0, &sb.uuid)
        };
        Ok(sb)
    }

    fn geometry(buf: &[u8], compat: u32, incompat: u32, ro_compat: u32) -> Result<Self> {
        let Some(block_size) = power_of_two_shift(le32(buf, 0x18), 1024, 6) else {
            bail!("ext: block size is not valid");
        };
        let bigalloc = ro_compat & RO_COMPAT_BIGALLOC != 0;
        let cluster_size = if bigalloc {
            power_of_two_shift(le32(buf, 0x1C), 1024, 21)
                .filter(|size| *size >= block_size)
                .ok_or_else(|| anyhow::anyhow!("ext: cluster size is not valid"))?
        } else {
            block_size
        };
        let blocks_per_cluster = cluster_size / block_size;
        let bits = block_size.saturating_mul(8);
        let blocks_per_group = u64::from(le32(buf, 0x20));
        let clusters_per_group = if bigalloc {
            u64::from(le32(buf, 0x24))
        } else {
            blocks_per_group
        };
        if clusters_per_group == 0
            || clusters_per_group > bits
            || blocks_per_group != clusters_per_group.saturating_mul(blocks_per_cluster)
        {
            bail!("ext: blocks per group {blocks_per_group} is not valid");
        }
        let inodes_per_group = u64::from(le32(buf, 0x28));
        if inodes_per_group == 0 || inodes_per_group > bits {
            bail!("ext: inodes per group {inodes_per_group} is not valid");
        }
        let rev_level = le32(buf, 0x4C);
        let inode_size = if rev_level == 0 {
            128
        } else {
            u64::from(le16(buf, 0x58))
        };
        if inode_size < 128 || !inode_size.is_power_of_two() || inode_size > block_size {
            bail!("ext: inode size {inode_size} is not valid");
        }
        let wide = incompat & INCOMPAT_64BIT != 0;
        let blocks_count = u64::from(le32(buf, 0x04))
            | if wide {
                u64::from(le32(buf, 0x150)) << 32
            } else {
                0
            };
        let first_data_block = u64::from(le32(buf, 0x14));
        let expected_first = u64::from(block_size == 1024 && !bigalloc);
        if first_data_block != expected_first {
            bail!("ext: first data block {first_data_block} is not valid");
        }
        if blocks_count <= first_data_block {
            bail!("ext: block count {blocks_count} is not valid");
        }
        let groups = (blocks_count - first_data_block).div_ceil(blocks_per_group);
        if groups > MAX_GROUPS {
            bail!("ext: {groups} block groups is more than this reader keeps ({MAX_GROUPS})");
        }
        let inodes_count = u64::from(le32(buf, 0x00));
        if inodes_count == 0 || inodes_count > groups.saturating_mul(inodes_per_group) {
            bail!("ext: inode count {inodes_count} does not fit the groups");
        }
        let desc_size = if wide {
            let size = u64::from(le16(buf, 0xFE));
            if !(64..=1024).contains(&size) || !size.is_power_of_two() {
                bail!("ext: group descriptor size {size} is not valid");
            }
            size
        } else {
            32
        };
        let mut uuid = [0u8; 16];
        if let Some(bytes) = buf.get(0x68..0x78) {
            uuid.copy_from_slice(bytes);
        }
        let label = buf
            .get(0x78..0x88)
            .map(|name| name.split(|b| *b == 0).next().unwrap_or(&[]).to_vec())
            .unwrap_or_default();
        let journal_uuid_set = buf
            .get(0xD0..0xE0)
            .is_some_and(|u| u.iter().any(|b| *b != 0));
        let journal_inum = le32(buf, 0xE0);
        let flavor = if incompat & !EXT3_INCOMPAT != 0 || ro_compat & !EXT3_RO_COMPAT != 0 {
            Flavor::Ext4
        } else if compat & COMPAT_HAS_JOURNAL != 0 {
            Flavor::Ext3
        } else {
            Flavor::Ext2
        };
        Ok(Self {
            block_size,
            cluster_size,
            blocks_per_cluster,
            blocks_count,
            first_data_block,
            blocks_per_group,
            clusters_per_group,
            inodes_per_group,
            inodes_count,
            inode_size,
            groups,
            desc_size,
            first_meta_bg: u64::from(le32(buf, 0x104)),
            reserved_gdt: u64::from(le16(buf, 0xCE)),
            compat,
            incompat,
            ro_compat,
            uuid,
            label,
            journal_inum,
            external_journal: journal_uuid_set && journal_inum == 0,
            backup_bgs: [le32(buf, 0x24C), le32(buf, 0x250)],
            csum_seed: 0,
            state: le16(buf, 0x3A),
            group_nr: le16(buf, 0x5A),
            backup_group: 0,
            flavor,
        })
    }

    pub fn metadata_csum(&self) -> bool {
        self.ro_compat & RO_COMPAT_METADATA_CSUM != 0
    }

    /// Group descriptors carry a checksum (`gdt_csum` or `metadata_csum`),
    /// which is also when the kernel honours the `BLOCK_UNINIT` flag.
    pub fn group_csum(&self) -> bool {
        self.ro_compat & (RO_COMPAT_METADATA_CSUM | RO_COMPAT_GDT_CSUM) != 0
    }

    pub fn has(&self, incompat: u32) -> bool {
        self.incompat & incompat != 0
    }

    pub fn has_journal(&self) -> bool {
        self.compat & COMPAT_HAS_JOURNAL != 0
    }

    pub fn needs_recovery(&self) -> bool {
        self.has(INCOMPAT_RECOVER)
    }

    /// Total allocation clusters, counted from block 0.
    pub fn total_clusters(&self) -> u64 {
        self.blocks_count.div_ceil(self.blocks_per_cluster)
    }

    pub fn descs_per_block(&self) -> u64 {
        (self.block_size / self.desc_size).max(1)
    }

    /// Blocks of one group's inode table.
    pub fn inode_table_blocks(&self) -> u64 {
        self.inodes_per_group
            .saturating_mul(self.inode_size)
            .div_ceil(self.block_size)
    }

    /// Blocks of the group descriptor table.
    pub fn gdt_blocks(&self) -> u64 {
        self.groups.div_ceil(self.descs_per_block())
    }

    pub fn group_first_block(&self, group: u64) -> u64 {
        self.first_data_block
            .saturating_add(group.saturating_mul(self.blocks_per_group))
    }

    /// Clusters that group `group` covers (the last group may be short).
    pub fn group_clusters(&self, group: u64) -> u64 {
        let first = self.group_first_block(group) / self.blocks_per_cluster;
        self.total_clusters()
            .saturating_sub(first)
            .min(self.clusters_per_group)
    }

    /// `ext4_bg_has_super`: the group holds a superblock backup.
    pub fn has_super(&self, group: u64) -> bool {
        if group == 0 {
            return true;
        }
        if self.compat & COMPAT_SPARSE_SUPER2 != 0 {
            return self
                .backup_bgs
                .iter()
                .any(|bg| *bg != 0 && u64::from(*bg) == group);
        }
        if self.ro_compat & RO_COMPAT_SPARSE_SUPER == 0 || group == 1 {
            return true;
        }
        [3u64, 5, 7].iter().any(|base| is_power_of(group, *base))
    }

    /// Block of the `nr`-th group-descriptor block (`descriptor_loc`).
    pub fn descriptor_block(&self, nr: u64) -> u64 {
        if self.backup_group > 0 && (!self.has(INCOMPAT_META_BG) || nr < self.first_meta_bg) {
            return self
                .group_first_block(self.backup_group)
                .saturating_add(nr + 1);
        }
        self.primary_descriptor_block(nr)
    }

    /// Where block `nr` of the primary descriptor table lives, whichever
    /// superblock the volume was read through.
    pub fn primary_descriptor_block(&self, nr: u64) -> u64 {
        let sb_block = if self.block_size == 1024 { 1 } else { 0 };
        if !self.has(INCOMPAT_META_BG) || nr < self.first_meta_bg {
            return sb_block + nr + 1;
        }
        let group = nr.saturating_mul(self.descs_per_block());
        let mut has_super = u64::from(self.has_super(group));
        if self.block_size == 1024 && nr == 0 && self.first_data_block == 0 {
            has_super += 1;
        }
        self.group_first_block(group).saturating_add(has_super)
    }

    /// Blocks at the start of `group` taken by the superblock backup and the
    /// descriptor table (`ext4_num_base_meta_blocks`).
    pub fn base_meta_blocks(&self, group: u64) -> u64 {
        let sup = u64::from(self.has_super(group));
        let dpb = self.descs_per_block();
        if !self.has(INCOMPAT_META_BG) || group < self.first_meta_bg.saturating_mul(dpb) {
            if sup == 0 {
                return 0;
            }
            let gdt = if self.has(INCOMPAT_META_BG) {
                self.first_meta_bg
            } else {
                self.gdt_blocks()
            };
            return sup + gdt + self.reserved_gdt;
        }
        let first = group / dpb * dpb;
        let meta = u64::from(group == first || group == first + 1 || group == first + dpb - 1);
        sup + meta
    }
}

fn is_power_of(mut value: u64, base: u64) -> bool {
    while value > 1 && value.is_multiple_of(base) {
        value /= base;
    }
    value == 1
}

/// Verify `s_checksum` when the volume has `metadata_csum`. A mismatch is an
/// error: the caller then tries a backup superblock.
fn check_superblock_csum(buf: &[u8], ro_compat: u32) -> Result<()> {
    if ro_compat & RO_COMPAT_METADATA_CSUM == 0 {
        return Ok(());
    }
    if buf.get(0x175).copied() != Some(1) {
        bail!("ext: unknown metadata checksum type");
    }
    let stored = le32(buf, 0x3FC);
    let computed = crc32c(!0, buf.get(..0x3FC).unwrap_or(&[]));
    if stored != computed {
        bail!("ext: superblock checksum mismatch");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn d371_sparse_super_backups_are_groups_0_1_and_powers_of_3_5_7() {
        let groups: Vec<u64> = (0..60)
            .filter(|g| is_power_of(*g, 3) || is_power_of(*g, 5) || is_power_of(*g, 7) || *g < 2)
            .collect();
        assert_eq!(groups, vec![0, 1, 3, 5, 7, 9, 25, 27, 49]);
    }
}
