//! Bounded walks of XFS B+trees (D-386): the short-form trees of an
//! allocation group (free space, inodes) and the long-form block-map trees of
//! a file.
//!
//! A block is used only when its header says it is the block the walk
//! expects: the tree's magic, the level one below its parent's, a record count
//! that fits the block and, on a version 5 volume, a matching CRC32C, disk
//! address, UUID and owner. The walk refuses a tree deeper than the format
//! allows, a pointer it already followed, and more blocks than its budget.

use super::{be16, be32, be64, crc_ok, Volume};
use anyhow::{bail, Result};
use std::collections::BTreeSet;

/// Deepest tree the format builds.
pub const MAX_LEVELS: u16 = 9;

/// What a tree's blocks look like.
#[derive(Debug, Clone, Copy)]
pub struct Shape {
    /// Magic of a version 4 block and of a version 5 block.
    pub magic: (&'static [u8; 4], &'static [u8; 4]),
    /// Long form: 64-bit sibling pointers and owner, pointers are file-system
    /// block numbers. Short form: 32-bit, pointers are blocks in `ag`.
    pub long: bool,
    pub record_len: usize,
    pub key_len: usize,
    /// Allocation group of a short-form tree.
    pub ag: u64,
    /// Owner a version 5 block must name: the group for a short-form tree,
    /// the inode for a block map.
    pub owner: u64,
}

impl Shape {
    pub fn header_len(&self, v5: bool) -> usize {
        match (self.long, v5) {
            (false, false) => 16,
            (false, true) => 56,
            (true, false) => 24,
            (true, true) => 72,
        }
    }

    fn crc_at(&self) -> usize {
        if self.long {
            64
        } else {
            52
        }
    }

    fn ptr_len(&self) -> usize {
        if self.long {
            8
        } else {
            4
        }
    }
}

/// Budget and bookkeeping of one walk.
pub struct Walk<'v, 'a, 'b> {
    pub volume: &'v Volume<'a, 'b>,
    pub shape: Shape,
    pub max_blocks: usize,
    pub blocks_read: usize,
    /// D-581: blocks after which [`Self::leaves`] ends quietly, with
    /// [`Self::truncated`] set, instead of failing as at `max_blocks`.
    pub stop_at: usize,
    pub truncated: bool,
    visited: BTreeSet<u64>,
}

impl<'v, 'a, 'b> Walk<'v, 'a, 'b> {
    pub fn new(volume: &'v Volume<'a, 'b>, shape: Shape, max_blocks: usize) -> Self {
        Self {
            volume,
            shape,
            max_blocks,
            blocks_read: 0,
            stop_at: usize::MAX,
            truncated: false,
            visited: BTreeSet::new(),
        }
    }

    /// Volume-relative byte offset of the block a pointer names.
    fn locate(&self, ptr: u64) -> Option<u64> {
        let sb = &self.volume.sb;
        if self.shape.long {
            sb.fsb_byte(ptr)
        } else {
            (ptr < sb.ag_len(self.shape.ag)).then(|| sb.ag_byte(self.shape.ag, ptr))?
        }
    }

    /// Read the block `ptr` names and check that it is a block of this tree
    /// at `level`. Returns its bytes and record count.
    pub fn block(&mut self, ptr: u64, level: u16) -> Result<(Vec<u8>, usize)> {
        let Some(rel) = self.locate(ptr) else {
            bail!("xfs: a tree pointer {ptr} lies outside the volume");
        };
        if !self.visited.insert(rel) {
            bail!("xfs: a tree pointer {ptr} was already followed");
        }
        if self.blocks_read >= self.max_blocks {
            bail!("xfs: the tree has more than {} blocks", self.max_blocks);
        }
        self.blocks_read += 1;
        let bytes = self.volume.read_block_at(rel)?;
        let records = self.check(&bytes, rel, level)?;
        Ok((bytes, records))
    }

    /// Check a block's header without reading it again.
    pub fn check(&self, bytes: &[u8], rel: u64, level: u16) -> Result<usize> {
        let sb = &self.volume.sb;
        let shape = &self.shape;
        let magic = if sb.v5 { shape.magic.1 } else { shape.magic.0 };
        if bytes.get(..4) != Some(magic.as_slice()) {
            bail!("xfs: a tree block at byte {rel} has the wrong magic");
        }
        if be16(bytes, 4) != level {
            bail!("xfs: a tree block at byte {rel} is not at level {level}");
        }
        let records = usize::from(be16(bytes, 6));
        let room = bytes.len().saturating_sub(shape.header_len(sb.v5));
        let per = if level == 0 {
            shape.record_len
        } else {
            shape.key_len + shape.ptr_len()
        };
        if records > room / per.max(1) {
            bail!("xfs: a tree block at byte {rel} claims {records} records");
        }
        if sb.v5 {
            let (blkno, uuid_at, owner) = if shape.long {
                (be64(bytes, 24), 40, be64(bytes, 56))
            } else {
                (be64(bytes, 16), 32, u64::from(be32(bytes, 48)))
            };
            if !crc_ok(bytes, shape.crc_at()) {
                bail!("xfs: a tree block at byte {rel} fails its checksum");
            }
            if blkno != rel / 512
                || bytes.get(uuid_at..uuid_at + 16) != Some(self.volume.sb.meta_uuid.as_slice())
                || owner != shape.owner
            {
                bail!("xfs: a tree block at byte {rel} belongs elsewhere");
            }
        }
        Ok(records)
    }

    /// The child pointers of a node block holding `records` keys.
    pub fn pointers(&self, bytes: &[u8], records: usize) -> Vec<u64> {
        let header = self.shape.header_len(self.volume.sb.v5);
        let max = bytes.len().saturating_sub(header) / (self.shape.key_len + self.shape.ptr_len());
        let base = header + max * self.shape.key_len;
        (0..records)
            .map(|i| {
                let at = base + i * self.shape.ptr_len();
                if self.shape.long {
                    be64(bytes, at)
                } else {
                    u64::from(be32(bytes, at))
                }
            })
            .collect()
    }

    /// Visit the records of every leaf under the node at `ptr` and `level`,
    /// leftmost first. `visit` returns false to stop the walk early.
    pub fn leaves(
        &mut self,
        ptr: u64,
        level: u16,
        visit: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<()> {
        if level >= MAX_LEVELS {
            bail!("xfs: a tree of {} levels", level + 1);
        }
        let mut stack = vec![(ptr, level)];
        while let Some((ptr, level)) = stack.pop() {
            if self.volume.ctx.reads.stop.reached() {
                bail!("xfs: the tree walk was stopped");
            }
            if self.blocks_read >= self.stop_at {
                self.truncated = true;
                return Ok(());
            }
            let (bytes, records) = self.block(ptr, level)?;
            if level == 0 {
                if !self.records(&bytes, records, visit) {
                    return Ok(());
                }
            } else {
                for child in self.pointers(&bytes, records).into_iter().rev() {
                    stack.push((child, level - 1));
                }
            }
        }
        Ok(())
    }

    /// Visit the `records` records of a leaf block.
    pub fn records(
        &self,
        bytes: &[u8],
        records: usize,
        visit: &mut dyn FnMut(&[u8]) -> bool,
    ) -> bool {
        let header = self.shape.header_len(self.volume.sb.v5);
        for i in 0..records {
            let at = header + i * self.shape.record_len;
            let Some(record) = bytes.get(at..at + self.shape.record_len) else {
                return false;
            };
            if !visit(record) {
                return false;
            }
        }
        true
    }
}
