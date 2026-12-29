//! XFS inodes and the extent maps they hold or point to (D-389, D-390).
//!
//! A live inode's data fork is read by its format and extent count. A freed
//! inode has its mode, size and extent count cleared, but the kernel leaves
//! the rest of the literal area alone: the extent records of a small file,
//! or the root of a larger file's block-map tree, are still there. Records
//! are read as long as they make one list, since nothing else says where it
//! ends (D-835), and a tree root only when the block it points to proves to
//! be that inode's block-map block.

use super::btree::{Shape, Walk, MAX_LEVELS};
use super::superblock::{Superblock, INCOMPAT_NREXT64};
use super::{be16, be32, be64, crc_ok, Volume};
use std::collections::BTreeMap;

pub const FORMAT_LOCAL: u8 = 1;
pub const FORMAT_EXTENTS: u8 = 2;
pub const FORMAT_BTREE: u8 = 3;
const DIFLAG2_BIGTIME: u64 = 0x8;
const DIFLAG2_NREXT64: u64 = 0x10;
const CRC_AT: usize = 100;
const RECORD: usize = 16;
/// Seconds between 1901-12-13 (the bigtime epoch) and 1970-01-01.
const BIGTIME_OFFSET: i64 = 1 << 31;

/// The fields of an inode this reader uses.
#[derive(Debug, Clone)]
pub struct Inode {
    pub number: u64,
    pub mode: u16,
    pub format: u8,
    pub size: u64,
    pub extents: u64,
    pub fork_off: usize,
    pub mtime: Option<i64>,
    /// The literal area after the inode core.
    pub literal: Vec<u8>,
}

impl Inode {
    pub fn is_dir(&self) -> bool {
        self.mode & 0xF000 == 0x4000
    }

    pub fn is_regular(&self) -> bool {
        self.mode & 0xF000 == 0x8000
    }

    pub fn is_free(&self) -> bool {
        self.mode == 0
    }

    /// Bytes of the literal area that belong to the data fork.
    pub fn data_fork(&self) -> &[u8] {
        let len = if self.fork_off > 0 {
            self.fork_off.min(self.literal.len())
        } else {
            self.literal.len()
        };
        self.literal.get(..len).unwrap_or(&[])
    }
}

/// Parse inode `number` from its on-disk bytes, after checking its magic,
/// version and, on a version 5 volume, its checksum and self-number.
pub fn parse(sb: &Superblock, number: u64, raw: &[u8]) -> Option<Inode> {
    if raw.get(..2) != Some(b"IN".as_slice()) {
        return None;
    }
    let version = *raw.get(4)?;
    let core = match (sb.v5, version) {
        (true, 3) => 176,
        (false, 1 | 2) => 100,
        _ => return None,
    };
    if sb.v5 && (!crc_ok(raw, CRC_AT) || be64(raw, 152) != number) {
        return None;
    }
    let flags2 = if version == 3 { be64(raw, 120) } else { 0 };
    let extents = if sb.has(INCOMPAT_NREXT64) && flags2 & DIFLAG2_NREXT64 != 0 {
        be64(raw, 24)
    } else {
        u64::from(be32(raw, 76))
    };
    let seconds = if flags2 & DIFLAG2_BIGTIME != 0 {
        i64::try_from(be64(raw, 40) / 1_000_000_000)
            .ok()
            .map(|s| s - BIGTIME_OFFSET)
    } else {
        Some(i64::from(be32(raw, 40) as i32))
    };
    Some(Inode {
        number,
        mode: be16(raw, 2),
        format: *raw.get(5)?,
        size: be64(raw, 56),
        extents,
        fork_off: usize::from(*raw.get(82)?) * 8,
        mtime: seconds.filter(|&s| s > 0),
        literal: raw.get(core..)?.to_vec(),
    })
}

/// Read inode `number` from the volume.
pub fn read(volume: &Volume<'_, '_>, number: u64) -> Option<Inode> {
    let rel = volume.sb.inode_byte(number)?;
    let raw = volume.read_rel(rel, volume.sb.inode_size).ok()?;
    parse(&volume.sb, number, &raw)
}

/// One mapping of file blocks to volume blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    /// First file block.
    pub logical: u64,
    /// First file-system block.
    pub start: u64,
    pub len: u64,
    /// Preallocated, never written: reads as zeros.
    pub unwritten: bool,
}

impl Mapping {
    fn decode(record: &[u8]) -> Self {
        let hi = be64(record, 0);
        let lo = be64(record, 8);
        Self {
            logical: (hi >> 9) & ((1u64 << 54) - 1),
            start: ((hi & 0x1FF) << 43) | (lo >> 21),
            len: lo & 0x1F_FFFF,
            unwritten: hi >> 63 != 0,
        }
    }

    /// True when the mapping names blocks of one group of this volume.
    fn fits(&self, sb: &Superblock) -> bool {
        let last = self.start.saturating_add(self.len.saturating_sub(1));
        self.len > 0
            && match (sb.split_fsb(self.start), sb.split_fsb(last)) {
                (Some((ag, _)), Some((end_ag, _))) => ag == end_ag,
                _ => false,
            }
    }
}

/// A file's block map.
#[derive(Debug, Default, Clone)]
pub struct FileMap {
    pub mappings: Vec<Mapping>,
    /// Part of the map was damaged, unreadable or over a limit.
    pub incomplete: bool,
    /// The map came from a block-map tree.
    pub btree: bool,
    /// Tree blocks read to find and build the map (D-480).
    pub blocks_read: u64,
}

impl FileMap {
    /// True when `mapping` names blocks of the volume and lies behind the
    /// mappings so far.
    fn goes_on(&self, mapping: Mapping, sb: &Superblock) -> bool {
        mapping.fits(sb) && mapping.logical >= self.end_block()
    }

    /// Append `mapping` if the map goes on with it and has room for it;
    /// false otherwise.
    fn push(&mut self, mapping: Mapping, sb: &Superblock, cap: usize) -> bool {
        let fits = self.goes_on(mapping, sb) && self.mappings.len() < cap;
        if fits {
            self.mappings.push(mapping);
        }
        fits
    }

    /// File blocks the map covers, up to its last mapping.
    pub fn end_block(&self) -> u64 {
        self.mappings
            .last()
            .map_or(0, |m| m.logical.saturating_add(m.len))
    }

    /// The volume block holding file block `logical`, if mapped and written.
    pub fn lookup(&self, logical: u64) -> Option<u64> {
        let index = self.mappings.partition_point(|m| m.logical <= logical);
        let m = self.mappings.get(index.checked_sub(1)?)?;
        (logical < m.logical + m.len && !m.unwritten).then(|| m.start + (logical - m.logical))
    }
}

fn bmbt_shape(owner: u64) -> Shape {
    Shape {
        magic: (b"BMAP", b"BMA3"),
        long: true,
        record_len: RECORD,
        key_len: 8,
        ag: 0,
        owner,
    }
}

/// Walk a block-map tree whose root, held in `root`, has `root_ptrs` child
/// pointers at level `level`.
fn walk_tree(
    volume: &Volume<'_, '_>,
    owner: u64,
    level: u16,
    root_ptrs: &[u64],
    cap: usize,
) -> FileMap {
    let mut map = FileMap {
        btree: true,
        ..FileMap::default()
    };
    let budget = cap / 8 + 64;
    let mut walk = Walk::new(volume, bmbt_shape(owner), budget);
    let sb = &volume.sb;
    for &ptr in root_ptrs {
        let mut ok = true;
        let result = walk.leaves(ptr, level - 1, &mut |record| {
            ok = map.push(Mapping::decode(record), sb, cap);
            ok
        });
        if result.is_err() || !ok {
            map.incomplete = true;
            break;
        }
    }
    map.blocks_read = walk.blocks_read as u64;
    map
}

/// The root of a block-map tree in a data fork: its level and child pointers
/// for a fork that holds `max` of them.
fn tree_root(fork: &[u8], max: usize) -> Option<(u16, Vec<u64>)> {
    let level = be16(fork, 0);
    let records = usize::from(be16(fork, 2));
    if level == 0 || level >= MAX_LEVELS || records == 0 || records > max {
        return None;
    }
    let base = 4 + max * 8;
    let ptrs = (0..records).map(|i| be64(fork, base + i * 8)).collect();
    Some((level, ptrs))
}

/// The map of a live inode, by its format.
pub fn live_map(volume: &Volume<'_, '_>, inode: &Inode, cap: usize) -> FileMap {
    let sb = &volume.sb;
    let fork = inode.data_fork();
    match inode.format {
        FORMAT_EXTENTS => {
            let mut map = FileMap::default();
            let count = usize::try_from(inode.extents).unwrap_or(usize::MAX);
            if count > fork.len() / RECORD {
                map.incomplete = true;
            }
            for record in fork.as_chunks::<RECORD>().0.iter().take(count) {
                if !map.push(Mapping::decode(record), sb, cap) {
                    map.incomplete = true;
                    break;
                }
            }
            map
        }
        FORMAT_BTREE => match tree_root(fork, fork.len().saturating_sub(4) / RECORD) {
            Some((level, ptrs)) => walk_tree(volume, inode.number, level, &ptrs, cap),
            None => FileMap {
                incomplete: true,
                btree: true,
                ..FileMap::default()
            },
        },
        _ => FileMap::default(),
    }
}

/// The extent records a freed inode left in its literal area: records up to
/// the first empty one, each in range and after the one before.
///
/// D-835: the number of records and the size of the data fork were cleared,
/// so what is no such record ends the list as well: the attribute fork behind
/// a full data fork, or what an earlier file, link or directory left in the
/// inode. The kernel writes a list in one go, and the checksum of a version 5
/// inode says that these bytes are the ones it wrote. Without a checksum they
/// can also be a damaged record.
fn freed_extents(sb: &Superblock, literal: &[u8], cap: usize) -> FileMap {
    let mut map = FileMap::default();
    for record in literal.as_chunks::<RECORD>().0 {
        if record.iter().all(|&b| b == 0) {
            break;
        }
        let mapping = Mapping::decode(record);
        if !map.goes_on(mapping, sb) {
            map.incomplete = !sb.v5 && !map.mappings.is_empty();
            break;
        }
        if !map.push(mapping, sb, cap) {
            map.incomplete = true;
            break;
        }
    }
    map
}

/// The block-map tree root a freed inode left in its literal area. Its fork
/// size was cleared with the rest, so each possible size is tried and kept
/// only when every child pointer leads to a valid block-map block of this
/// inode one level down. The sizes place the pointers at overlapping
/// offsets, so each pointer is read once whatever the number of sizes that
/// name it (D-480); `probes` counts the blocks read.
fn freed_tree(
    volume: &Volume<'_, '_>,
    inode: &Inode,
    cap: usize,
    probes: &mut u64,
) -> Option<FileMap> {
    let literal = &inode.literal;
    let largest = literal.len().saturating_sub(4) / RECORD;
    let records = usize::from(be16(literal, 2));
    let mut checked: BTreeMap<u64, bool> = BTreeMap::new();
    for max in records.max(1)..=largest {
        if volume.ctx.reads.stop.reached() {
            return None;
        }
        let (level, ptrs) = tree_root(literal, max)?;
        let walk = Walk::new(volume, bmbt_shape(inode.number), 0);
        let all_valid = ptrs.iter().all(|&ptr| {
            *checked.entry(ptr).or_insert_with(|| {
                volume.sb.fsb_byte(ptr).is_some_and(|rel| {
                    *probes += 1;
                    volume
                        .read_block_at(rel)
                        .is_ok_and(|bytes| walk.check(&bytes, rel, level - 1).is_ok())
                })
            })
        });
        if all_valid {
            return Some(walk_tree(volume, inode.number, level, &ptrs, cap));
        }
    }
    None
}

/// The map a freed inode left behind: empty when it kept none, with the
/// blocks read to find out.
pub fn freed_map(volume: &Volume<'_, '_>, inode: &Inode, cap: usize) -> FileMap {
    let mut probes = 0;
    let mut map = freed_tree(volume, inode, cap, &mut probes)
        .unwrap_or_else(|| freed_extents(&volume.sb, &inode.literal, cap));
    map.blocks_read = map.blocks_read.saturating_add(probes);
    map
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn record(logical: u64, start: u64, len: u64, unwritten: bool) -> [u8; 16] {
        let hi = (u64::from(unwritten) << 63) | (logical << 9) | (start >> 43);
        let lo = (start << 21) | len;
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&hi.to_be_bytes());
        out[8..].copy_from_slice(&lo.to_be_bytes());
        out
    }

    #[test]
    fn d389_an_extent_record_unpacks_into_its_four_fields() {
        let start = (3u64 << 40) | 0x1234_5678;
        let m = Mapping::decode(&record(0x2_0000_0001, start, 0x1F_FFFF, true));
        assert_eq!(m.logical, 0x2_0000_0001);
        assert_eq!(m.start, start);
        assert_eq!(m.len, 0x1F_FFFF);
        assert!(m.unwritten);
        let m = Mapping::decode(&record(9, 77, 1, false));
        assert_eq!((m.logical, m.start, m.len, m.unwritten), (9, 77, 1, false));
    }

    #[test]
    fn d389_a_lookup_finds_written_blocks_only() {
        let map = FileMap {
            mappings: vec![
                Mapping {
                    logical: 0,
                    start: 100,
                    len: 4,
                    unwritten: false,
                },
                Mapping {
                    logical: 10,
                    start: 500,
                    len: 2,
                    unwritten: true,
                },
                Mapping {
                    logical: 12,
                    start: 900,
                    len: 3,
                    unwritten: false,
                },
            ],
            ..FileMap::default()
        };
        assert_eq!(map.lookup(0), Some(100));
        assert_eq!(map.lookup(3), Some(103));
        assert_eq!(map.lookup(4), None);
        assert_eq!(map.lookup(10), None);
        assert_eq!(map.lookup(14), Some(902));
        assert_eq!(map.lookup(15), None);
        assert_eq!(map.end_block(), 15);
    }
}
