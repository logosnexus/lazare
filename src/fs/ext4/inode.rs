//! Inodes and their block maps: extent trees and indirect blocks (D-377).
//!
//! A map is walked with hard caps on depth, node count and runs, so a crafted
//! tree cannot loop or allocate without bound.

use super::crc::crc32c;
use super::reader::Blocks;
use super::superblock::Superblock;
use super::{le16, le32};
use anyhow::{bail, Result};

pub const S_IFMT: u16 = 0xF000;
pub const S_IFREG: u16 = 0x8000;
pub const S_IFDIR: u16 = 0x4000;

pub const FL_EXTENTS: u32 = 0x8_0000;
pub const FL_ENCRYPT: u32 = 0x800;
pub const FL_INLINE_DATA: u32 = 0x1000_0000;

const EXTENT_MAGIC: u16 = 0xF30A;
const EXTENT_MAX_DEPTH: u16 = 5;
const INIT_MAX_LEN: u32 = 32_768;
/// The most tree or indirect blocks one map may read (D-377).
pub const MAX_MAP_NODES: usize = 4096;

/// The fields of one inode that recovery uses.
#[derive(Debug, Clone)]
pub struct Inode {
    pub number: u64,
    pub mode: u16,
    pub links: u16,
    pub size: u64,
    pub flags: u32,
    pub dtime: u32,
    pub mtime: u32,
    pub generation: u32,
    /// The 60-byte `i_block` area: extent root, block pointers or inline data.
    pub block: [u8; 60],
    pub csum_ok: bool,
}

impl Inode {
    pub fn is_regular(&self) -> bool {
        self.mode & S_IFMT == S_IFREG
    }

    pub fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }
}

/// `ext4_inode_csum`: the inode bytes with both checksum fields as zero,
/// seeded by the inode number and generation.
fn checksum(sb: &Superblock, number: u64, raw: &[u8]) -> Option<(u32, bool)> {
    let num = u32::try_from(number).ok()?.to_le_bytes();
    let generation = raw.get(0x64..0x68)?;
    let seed = crc32c(crc32c(sb.csum_seed, &num), generation);
    let extra = if raw.len() > 128 {
        usize::from(le16(raw, 0x80))
    } else {
        0
    };
    let has_hi = raw.len() > 128 && extra >= 4;
    let mut crc = crc32c(seed, raw.get(..0x7C)?);
    crc = crc32c(crc, &[0, 0]);
    crc = crc32c(crc, raw.get(0x7E..raw.len().min(0x82))?);
    if raw.len() > 0x82 {
        if has_hi {
            crc = crc32c(crc, &[0, 0]);
        } else {
            crc = crc32c(crc, raw.get(0x82..0x84)?);
        }
        crc = crc32c(crc, raw.get(0x84..)?);
    }
    Some((crc, has_hi))
}

/// Decode an inode record of `sb.inode_size` bytes.
pub fn parse(sb: &Superblock, number: u64, raw: &[u8]) -> Option<Inode> {
    if raw.len() < 128 {
        return None;
    }
    let mut block = [0u8; 60];
    block.copy_from_slice(raw.get(0x28..0x64)?);
    let csum_ok = if sb.metadata_csum() {
        let (crc, has_hi) = checksum(sb, number, raw)?;
        let stored_lo = u32::from(le16(raw, 0x7C));
        if has_hi {
            crc == stored_lo | u32::from(le16(raw, 0x82)) << 16
        } else {
            crc & 0xFFFF == stored_lo
        }
    } else {
        true
    };
    let size = u64::from(le32(raw, 0x04)) | u64::from(le32(raw, 0x6C)) << 32;
    Some(Inode {
        number,
        mode: le16(raw, 0x00),
        links: le16(raw, 0x1A),
        size,
        flags: le32(raw, 0x20),
        dtime: le32(raw, 0x14),
        mtime: le32(raw, 0x10),
        generation: le32(raw, 0x64),
        block,
        csum_ok,
    })
}

/// One run of a file: `len` blocks of the file from `logical` stored at
/// `physical`. An unwritten run reads as zeros.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub logical: u64,
    pub physical: u64,
    pub len: u64,
    pub unwritten: bool,
}

/// How a block map was decoded.
#[derive(Debug, Default)]
pub struct BlockMap {
    pub runs: Vec<Run>,
    /// An extent block checksum failed; the node was still used.
    pub csum_errors: u64,
    /// A node lay outside the volume, could not be read, or a cap was hit;
    /// the map is incomplete.
    pub incomplete: bool,
    /// Tree or indirect blocks the walk read, for the caller's work budget
    /// (D-473).
    pub nodes_read: usize,
}

/// Reads tree and indirect blocks, the journal copy first when the caller
/// supplies one (deleted files are mapped from the newest copy that still
/// held their tree).
pub trait NodeSource {
    fn node(&self, block: u64) -> Option<Vec<u8>>;
}

impl NodeSource for Blocks<'_, '_> {
    fn node(&self, block: u64) -> Option<Vec<u8>> {
        self.read(block).ok()
    }
}

struct Walk<'s, S: NodeSource> {
    src: &'s S,
    sb: &'s Superblock,
    seed: u32,
    /// The most logical blocks the map can need.
    want_blocks: u64,
    max_runs: usize,
    /// The most nodes this walk may read: [`MAX_MAP_NODES`] or less (D-473).
    max_nodes: usize,
    nodes: usize,
    map: BlockMap,
}

impl<S: NodeSource> Walk<'_, S> {
    fn push(&mut self, run: Run) {
        if run.len == 0 || run.logical >= self.want_blocks {
            return;
        }
        if run.physical == 0 || run.physical.saturating_add(run.len) > self.sb.blocks_count {
            self.map.incomplete = true;
            return;
        }
        if self.map.runs.len() >= self.max_runs {
            self.map.incomplete = true;
            return;
        }
        // D-684: the kernel keeps extents in ascending, non-overlapping
        // order. An entry that starts inside or before what the map already
        // holds is damage: it is dropped and the map called incomplete, so
        // the runs kept never overlap and the overwrite check visits each
        // logical block once.
        if let Some(last) = self.map.runs.last() {
            if run.logical < last.logical.saturating_add(last.len) {
                self.map.incomplete = true;
                return;
            }
        }
        let len = run.len.min(self.want_blocks - run.logical);
        if let Some(last) = self.map.runs.last_mut() {
            if !run.unwritten
                && !last.unwritten
                && last.logical + last.len == run.logical
                && last.physical + last.len == run.physical
            {
                last.len += len;
                return;
            }
        }
        self.map.runs.push(Run { len, ..run });
    }

    fn read_node(&mut self, block: u64) -> Option<Vec<u8>> {
        if self.nodes >= self.max_nodes {
            self.map.incomplete = true;
            return None;
        }
        self.nodes += 1;
        let node = self.src.node(block);
        if node.is_none() {
            self.map.incomplete = true;
        }
        node
    }

    fn extent_node(&mut self, node: &[u8], depth_left: u16, in_block: bool) {
        if le16(node, 0) != EXTENT_MAGIC {
            self.map.incomplete = true;
            return;
        }
        let entries = usize::from(le16(node, 2));
        let max = usize::from(le16(node, 4));
        let depth = le16(node, 6);
        let room = node.len().saturating_sub(12) / 12;
        if entries > max || max > room || depth > depth_left {
            self.map.incomplete = true;
            return;
        }
        if in_block && self.sb.metadata_csum() {
            let tail = 12 + 12 * max;
            let ok = node
                .get(..tail)
                .zip(node.get(tail..tail + 4))
                .is_some_and(|(body, stored)| crc32c(self.seed, body) == le32(stored, 0));
            if !ok {
                self.map.csum_errors += 1;
            }
        }
        for index in 0..entries {
            let at = 12 + 12 * index;
            let Some(entry) = node.get(at..at + 12) else {
                break;
            };
            let logical = u64::from(le32(entry, 0));
            if depth == 0 {
                let raw_len = u32::from(le16(entry, 4));
                let (len, unwritten) = if raw_len > INIT_MAX_LEN {
                    (raw_len - INIT_MAX_LEN, true)
                } else {
                    (raw_len, false)
                };
                let physical = u64::from(le16(entry, 6)) << 32 | u64::from(le32(entry, 8));
                self.push(Run {
                    logical,
                    physical,
                    len: u64::from(len),
                    unwritten,
                });
            } else {
                if logical >= self.want_blocks {
                    break;
                }
                let child = u64::from(le16(entry, 8)) << 32 | u64::from(le32(entry, 4));
                if let Some(child_node) = self.read_node(child) {
                    self.extent_node(&child_node, depth - 1, true);
                }
            }
            if self.map.incomplete && self.nodes >= self.max_nodes {
                return;
            }
        }
    }

    /// Walk one indirect block of `level` (1 = pointers to data).
    fn indirect(&mut self, block: u64, level: u32, logical: &mut u64) {
        let per = self.sb.block_size / 4;
        let span = per.saturating_pow(level - 1);
        if block == 0 {
            *logical = logical.saturating_add(per.saturating_mul(span));
            return;
        }
        let Some(node) = self.read_node(block) else {
            *logical = logical.saturating_add(per.saturating_mul(span));
            return;
        };
        for chunk in node.as_chunks::<4>().0 {
            if *logical >= self.want_blocks {
                return;
            }
            let ptr = u64::from(u32::from_le_bytes(*chunk));
            if level == 1 {
                if ptr != 0 {
                    self.push(Run {
                        logical: *logical,
                        physical: ptr,
                        len: 1,
                        unwritten: false,
                    });
                }
                *logical += 1;
            } else {
                self.indirect(ptr, level - 1, logical);
            }
        }
    }
}

/// The inode's `i_csum_seed`, which also seeds its extent block checksums.
pub fn inode_seed(sb: &Superblock, inode: &Inode) -> u32 {
    let num = u32::try_from(inode.number).unwrap_or(0).to_le_bytes();
    crc32c(crc32c(sb.csum_seed, &num), &inode.generation.to_le_bytes())
}

/// Map the first `want_bytes` of `inode` to runs. At most `max_runs` runs are
/// kept; the walk reads no more than `max_nodes` blocks, and never more than
/// [`MAX_MAP_NODES`] (D-473: the caller passes what its work budget leaves).
pub fn block_map<S: NodeSource>(
    src: &S,
    sb: &Superblock,
    inode: &Inode,
    want_bytes: u64,
    max_runs: usize,
    max_nodes: usize,
) -> Result<BlockMap> {
    if inode.flags & FL_INLINE_DATA != 0 {
        bail!("ext: inline data has no block map");
    }
    let mut walk = Walk {
        src,
        sb,
        seed: inode_seed(sb, inode),
        want_blocks: want_bytes.div_ceil(sb.block_size),
        max_runs: max_runs.max(1),
        max_nodes: max_nodes.min(MAX_MAP_NODES),
        nodes: 0,
        map: BlockMap::default(),
    };
    if inode.flags & FL_EXTENTS != 0 {
        let root = inode.block;
        walk.extent_node(&root, EXTENT_MAX_DEPTH, false);
    } else {
        let mut logical = 0u64;
        for slot in 0..12 {
            let ptr = u64::from(le32(&inode.block, slot * 4));
            if ptr != 0 {
                walk.push(Run {
                    logical,
                    physical: ptr,
                    len: 1,
                    unwritten: false,
                });
            }
            logical += 1;
        }
        for (slot, level) in [(12, 1), (13, 2), (14, 3)] {
            if logical >= walk.want_blocks {
                break;
            }
            let ptr = u64::from(le32(&inode.block, slot * 4));
            walk.indirect(ptr, level, &mut logical);
        }
    }
    walk.map.runs.sort_by_key(|run| run.logical);
    walk.map.nodes_read = walk.nodes;
    Ok(walk.map)
}

/// True when the 60-byte `i_block` of an extent-mapped inode holds a root
/// with at least one entry (the kernel zeroes it when the file is deleted).
pub fn has_extent_root(inode: &Inode) -> bool {
    le16(&inode.block, 0) == EXTENT_MAGIC && le16(&inode.block, 2) > 0
}

/// True when an indirect-mapped inode still holds any block pointer.
pub fn has_block_pointers(inode: &Inode) -> bool {
    inode
        .block
        .as_chunks::<4>()
        .0
        .iter()
        .any(|c| u32::from_le_bytes(*c) != 0)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    struct NoNodes;
    impl NodeSource for NoNodes {
        fn node(&self, _block: u64) -> Option<Vec<u8>> {
            None
        }
    }

    struct Loop(Vec<u8>);
    impl NodeSource for Loop {
        fn node(&self, _block: u64) -> Option<Vec<u8>> {
            Some(self.0.clone())
        }
    }

    fn sb() -> Superblock {
        let mut buf = vec![0u8; 1024];
        buf[0x38..0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
        buf[0x00..0x04].copy_from_slice(&2048u32.to_le_bytes()); // inodes
        buf[0x04..0x08].copy_from_slice(&8192u32.to_le_bytes()); // blocks
        buf[0x14..0x18].copy_from_slice(&1u32.to_le_bytes()); // first data block
        buf[0x20..0x24].copy_from_slice(&8192u32.to_le_bytes()); // blocks per group
        buf[0x24..0x28].copy_from_slice(&8192u32.to_le_bytes());
        buf[0x28..0x2C].copy_from_slice(&2048u32.to_le_bytes()); // inodes per group
        buf[0x4C..0x50].copy_from_slice(&1u32.to_le_bytes()); // rev
        buf[0x58..0x5A].copy_from_slice(&128u16.to_le_bytes()); // inode size
        Superblock::parse(&buf).unwrap()
    }

    fn extent_inode(root: &[u8]) -> Inode {
        let mut block = [0u8; 60];
        block[..root.len()].copy_from_slice(root);
        Inode {
            number: 12,
            mode: S_IFREG,
            links: 0,
            size: 0,
            flags: FL_EXTENTS,
            dtime: 0,
            mtime: 0,
            generation: 0,
            block,
            csum_ok: true,
        }
    }

    fn header(entries: u16, max: u16, depth: u16) -> Vec<u8> {
        let mut h = Vec::new();
        h.extend_from_slice(&0xF30Au16.to_le_bytes());
        h.extend_from_slice(&entries.to_le_bytes());
        h.extend_from_slice(&max.to_le_bytes());
        h.extend_from_slice(&depth.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h
    }

    #[test]
    fn d377_leaf_extents_map_and_unwritten_runs_are_marked() {
        let mut root = header(2, 4, 0);
        for (logical, len, start) in [(0u32, 3u16, 100u32), (3, 32_768 + 2, 200)] {
            root.extend_from_slice(&logical.to_le_bytes());
            root.extend_from_slice(&len.to_le_bytes());
            root.extend_from_slice(&0u16.to_le_bytes());
            root.extend_from_slice(&start.to_le_bytes());
        }
        let map = block_map(
            &NoNodes,
            &sb(),
            &extent_inode(&root),
            5 * 1024,
            16,
            MAX_MAP_NODES,
        )
        .unwrap();
        assert_eq!(map.runs.len(), 2);
        assert_eq!(map.runs[0].physical, 100);
        assert!(map.runs[1].unwritten);
        assert_eq!(map.runs[1].len, 2);
        assert!(!map.incomplete);
    }

    #[test]
    fn d377_a_self_referencing_index_stops_at_the_depth_limit() {
        let mut node = header(1, 84, 1);
        node.extend_from_slice(&0u32.to_le_bytes());
        node.extend_from_slice(&7u32.to_le_bytes());
        node.extend_from_slice(&[0u8; 6]);
        node.resize(1024, 0);
        let mut root = header(1, 4, 5);
        root.extend_from_slice(&0u32.to_le_bytes());
        root.extend_from_slice(&7u32.to_le_bytes());
        root.extend_from_slice(&[0u8; 6]);
        let map = block_map(
            &Loop(node),
            &sb(),
            &extent_inode(&root),
            1 << 20,
            16,
            MAX_MAP_NODES,
        )
        .unwrap();
        assert!(map.runs.is_empty());
        assert!(map.incomplete);
    }

    fn leaf_root(extents: &[(u32, u16, u32)]) -> Vec<u8> {
        let mut root = header(u16::try_from(extents.len()).unwrap(), 4, 0);
        for &(logical, len, start) in extents {
            root.extend_from_slice(&logical.to_le_bytes());
            root.extend_from_slice(&len.to_le_bytes());
            root.extend_from_slice(&0u16.to_le_bytes());
            root.extend_from_slice(&start.to_le_bytes());
        }
        root
    }

    /// D-684: a leaf entry that starts inside, or before, the blocks an
    /// earlier entry mapped is dropped and the map called incomplete, so the
    /// runs a map keeps never overlap and each logical block is checked once.
    #[test]
    fn d684_overlapping_or_backward_extents_are_dropped() {
        for extents in [
            [(0u32, 8u16, 100u32), (4, 8, 200), (16, 4, 300)],
            [(8, 8, 100), (0, 8, 200), (16, 4, 300)],
            [(0, 8, 100), (0, 8, 200), (16, 4, 300)],
        ] {
            let map = block_map(
                &NoNodes,
                &sb(),
                &extent_inode(&leaf_root(&extents)),
                20 * 1024,
                16,
                MAX_MAP_NODES,
            )
            .unwrap();
            assert!(map.incomplete, "{extents:?}");
            let kept: Vec<_> = map.runs.iter().map(|r| (r.logical, r.physical)).collect();
            assert_eq!(
                kept,
                vec![(u64::from(extents[0].0), 100), (16, 300)],
                "{extents:?}"
            );
            let mut end = 0;
            for run in &map.runs {
                assert!(run.logical >= end, "{extents:?}: {:?}", map.runs);
                end = run.logical + run.len;
            }
        }
        // The control: ascending entries with a hole between them.
        let map = block_map(
            &NoNodes,
            &sb(),
            &extent_inode(&leaf_root(&[(0, 8, 100), (10, 4, 300)])),
            20 * 1024,
            16,
            MAX_MAP_NODES,
        )
        .unwrap();
        assert!(!map.incomplete);
        assert_eq!(map.runs.len(), 2);
    }

    #[test]
    fn d377_runs_past_the_volume_are_dropped() {
        let mut root = header(1, 4, 0);
        root.extend_from_slice(&0u32.to_le_bytes());
        root.extend_from_slice(&8u16.to_le_bytes());
        root.extend_from_slice(&0u16.to_le_bytes());
        root.extend_from_slice(&8190u32.to_le_bytes());
        let map = block_map(
            &NoNodes,
            &sb(),
            &extent_inode(&root),
            8 * 1024,
            16,
            MAX_MAP_NODES,
        )
        .unwrap();
        assert!(map.runs.is_empty());
        assert!(map.incomplete);
    }
}
