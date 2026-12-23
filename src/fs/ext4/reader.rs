//! Block reads for one ext volume, with the journal replayed over them when
//! the volume was not cleanly unmounted (D-374).

use super::superblock::Superblock;
use super::JOURNAL_MAGIC;
use crate::fs::VolumeCtx;
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;

/// A committed copy of a file-system block kept in the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalCopy {
    /// Absolute image offset of the copy.
    pub at: u64,
    /// The copy's first four bytes were the journal magic and are stored as zero.
    pub escaped: bool,
    /// Transaction sequence number.
    pub sequence: u32,
}

/// Blocks to read from the journal instead of their home location: the
/// newest committed copy of each, from the transactions a mount would replay.
#[derive(Debug, Default, Clone)]
pub struct Overlay {
    pub blocks: BTreeMap<u64, JournalCopy>,
    /// D-476: replay stopped before the end of the log, at the read budget,
    /// the transaction cap, the deadline or an interrupt, or (D-686) at a
    /// log block the journal inode's map does not reach or that could not
    /// be read, so later transactions a mount would apply may be missing.
    pub capped: bool,
    /// D-476: copies left out because their tag checksum failed (a mount
    /// refuses such a journal).
    pub bad_tags: u64,
}

/// Reads whole file-system blocks of one volume.
pub struct Blocks<'a, 'b> {
    pub ctx: &'a VolumeCtx<'b>,
    pub sb: &'a Superblock,
    pub overlay: Option<Overlay>,
}

impl Blocks<'_, '_> {
    /// Absolute offset of `block`, if it lies inside the declared volume and
    /// the readable part of the image.
    pub fn offset_of(&self, block: u64) -> Option<u64> {
        if block >= self.sb.blocks_count {
            return None;
        }
        let rel = block.checked_mul(self.sb.block_size)?;
        let end = rel.checked_add(self.sb.block_size)?;
        (end <= self.ctx.max_len).then(|| self.ctx.offset.saturating_add(rel))
    }

    fn block_len(&self) -> Result<usize> {
        usize::try_from(self.sb.block_size).context("ext: block size")
    }

    /// Read `block` as it stands on disk, ignoring the journal.
    pub fn read_disk(&self, block: u64) -> Result<Vec<u8>> {
        let Some(at) = self.offset_of(block) else {
            bail!("ext: block {block} lies outside the volume");
        };
        self.ctx.read_vec(at, self.block_len()?)
    }

    /// Read a journal copy of a block.
    pub fn read_copy(&self, copy: JournalCopy) -> Result<Vec<u8>> {
        let mut bytes = self.ctx.read_vec(copy.at, self.block_len()?)?;
        if copy.escaped {
            if let Some(head) = bytes.get_mut(..4) {
                head.copy_from_slice(&JOURNAL_MAGIC.to_be_bytes());
            }
        }
        Ok(bytes)
    }

    /// Read `block` as the volume would hold it after journal replay.
    pub fn read(&self, block: u64) -> Result<Vec<u8>> {
        if let Some(copy) = self.overlay.as_ref().and_then(|o| o.blocks.get(&block)) {
            return self.read_copy(*copy);
        }
        self.read_disk(block)
    }
}
