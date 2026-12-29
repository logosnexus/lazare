//! The jbd2 journal of an ext3/ext4 volume (D-374, D-378).
//!
//! Two readers share one scan of the log:
//! - [`replay_overlay`] follows the transactions a mount would replay, so a
//!   volume that was not cleanly unmounted is read as the kernel would see it;
//! - [`committed_copies`] keeps every block copy of every committed
//!   transaction still whole in the log, the main source for deleted files,
//!   whose inodes the kernel zeroes on disk but whose older copies the
//!   journal often still holds.
//!
//! A transaction counts only when its descriptor, revoke and commit blocks
//! all carry its sequence number at the positions the descriptors imply and
//! none of its data positions holds a journal header (data blocks never begin
//! with the magic, so a header there means a later write reused the slot).

use super::crc::crc32c;
use super::inode::{self, BlockMap, Inode};
use super::reader::{Blocks, JournalCopy, Overlay};
use super::{be32, JOURNAL_MAGIC};
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;

const BLOCK_DESCRIPTOR: u32 = 1;
const BLOCK_COMMIT: u32 = 2;
const BLOCK_SB_V1: u32 = 3;
const BLOCK_SB_V2: u32 = 4;
const BLOCK_REVOKE: u32 = 5;

const INCOMPAT_REVOKE: u32 = 0x1;
const INCOMPAT_64BIT: u32 = 0x2;
const INCOMPAT_CSUM_V2: u32 = 0x8;
const INCOMPAT_CSUM_V3: u32 = 0x10;
const INCOMPAT_FAST_COMMIT: u32 = 0x20;
const INCOMPAT_KNOWN: u32 = 0x3F;

const TAG_ESCAPE: u32 = 0x1;
const TAG_SAME_UUID: u32 = 0x2;
const TAG_LAST: u32 = 0x8;

/// The most transactions and block copies one scan keeps (D-378).
pub const MAX_TRANSACTIONS: usize = 1 << 16;
pub const MAX_COPIES: usize = 1 << 20;

/// D-578: the most bytes a replay keeps for its block copies and revoke
/// records, when `--max-memory` leaves it more. A revoke block of 4 KiB holds
/// up to 1022 records, so a log read to its byte budget could otherwise
/// keep tens of millions of them.
pub const MAX_REPLAY_MEMORY: u64 = 64 << 20;
/// D-578: bytes one kept revoke record costs: its place in the
/// transaction's list and its entry in the replay's revoke map.
const REVOKE_RECORD_BYTES: u64 = 48;
/// D-578: bytes one kept block copy costs: its place in the transaction's
/// list and its entry in the overlay.
const COPY_RECORD_BYTES: u64 = 80;

/// What one pass over the log may read and keep (D-578).
#[derive(Debug, Clone, Copy)]
pub struct LogBudget {
    /// Bytes of log read.
    pub read_bytes: u64,
    /// Bytes kept for copies and revoke records.
    pub memory: u64,
}

/// The decoded journal superblock and the map of the journal inode.
pub struct Journal {
    pub block_size: u64,
    /// First log block and one past the last (fast-commit area excluded).
    pub first: u64,
    pub end: u64,
    pub sequence: u32,
    /// Log block where replay starts; 0 when the journal is empty.
    pub start: u64,
    pub incompat: u32,
    pub csum_seed: u32,
    /// File-system block of each journal block, by run.
    map: BlockMap,
}

impl Journal {
    fn csum_v2v3(&self) -> bool {
        self.incompat & (INCOMPAT_CSUM_V2 | INCOMPAT_CSUM_V3) != 0
    }

    fn tag_bytes(&self) -> usize {
        if self.incompat & INCOMPAT_CSUM_V3 != 0 {
            return 16;
        }
        let base = if self.incompat & INCOMPAT_CSUM_V2 != 0 {
            14
        } else {
            12
        };
        if self.incompat & INCOMPAT_64BIT != 0 {
            base
        } else {
            base - 4
        }
    }

    /// The file-system block holding journal block `pos`.
    pub fn fs_block(&self, pos: u64) -> Option<u64> {
        let runs = &self.map.runs;
        let index = runs
            .partition_point(|run| run.logical <= pos)
            .checked_sub(1)?;
        let run = runs.get(index)?;
        (pos < run.logical + run.len && !run.unwritten).then(|| run.physical + (pos - run.logical))
    }

    fn next(&self, pos: u64) -> u64 {
        if pos + 1 >= self.end {
            self.first
        } else {
            pos + 1
        }
    }
}

/// Load the journal superblock through the journal inode.
pub fn open(blocks: &Blocks<'_, '_>, journal_inode: &Inode) -> Result<Journal> {
    let sb = blocks.sb;
    let first_block = inode::block_map(
        blocks,
        sb,
        journal_inode,
        sb.block_size,
        1,
        inode::MAX_MAP_NODES,
    )?;
    let Some(head) = first_block.runs.first().filter(|run| run.logical == 0) else {
        bail!("ext: the journal inode maps no first block");
    };
    let raw = blocks.read_disk(head.physical)?;
    if be32(&raw, 0) != JOURNAL_MAGIC {
        bail!("ext: the journal superblock has no jbd2 magic");
    }
    let kind = be32(&raw, 4);
    if kind != BLOCK_SB_V1 && kind != BLOCK_SB_V2 {
        bail!("ext: the journal superblock has block type {kind}");
    }
    if u64::from(be32(&raw, 0x0C)) != sb.block_size {
        bail!("ext: the journal block size differs from the file system's");
    }
    let maxlen = u64::from(be32(&raw, 0x10));
    let first = u64::from(be32(&raw, 0x14));
    let incompat = if kind == BLOCK_SB_V2 {
        be32(&raw, 0x28)
    } else {
        0
    };
    if incompat & !INCOMPAT_KNOWN != 0 {
        bail!("ext: the journal uses unknown features {incompat:#x}");
    }
    let fc_blocks = if incompat & INCOMPAT_FAST_COMMIT != 0 {
        match be32(&raw, 0x54) {
            0 => 256,
            n => u64::from(n),
        }
    } else {
        0
    };
    let end = maxlen.saturating_sub(fc_blocks);
    if first == 0 || first >= end || maxlen > sb.blocks_count {
        bail!("ext: the journal superblock geometry is not valid");
    }
    let max_runs = usize::try_from(maxlen).unwrap_or(usize::MAX).min(1 << 16);
    let map = inode::block_map(
        blocks,
        sb,
        journal_inode,
        maxlen * sb.block_size,
        max_runs,
        inode::MAX_MAP_NODES,
    )
    .context("ext: journal inode map")?;
    let uuid = raw.get(0x30..0x40).unwrap_or(&[]);
    Ok(Journal {
        block_size: sb.block_size,
        first,
        end,
        sequence: be32(&raw, 0x18),
        start: u64::from(be32(&raw, 0x1C)),
        incompat,
        csum_seed: crc32c(!0, uuid),
        map,
    })
}

/// One tagged copy in a descriptor block.
#[derive(Debug, Clone, Copy)]
struct Tag {
    target: u64,
    escaped: bool,
    checksum: u32,
}

/// One committed transaction as found in the log.
#[derive(Debug, Default)]
pub struct Transaction {
    pub sequence: u32,
    /// Log position after the commit block.
    pub after: u64,
    /// `(target block, copy)` in log order.
    pub copies: Vec<(u64, JournalCopy)>,
    pub revoked: Vec<u64>,
    /// Copies dropped because their tag checksum did not match.
    pub bad_tags: u64,
}

/// What the scan of the log found.
#[derive(Debug, Default)]
pub struct Scan {
    pub transactions: Vec<Transaction>,
    pub rejected: u64,
    pub bad_tags: u64,
    pub capped: bool,
}

struct Reader<'a, 'b, 'c> {
    blocks: &'a Blocks<'b, 'c>,
    journal: &'a Journal,
    /// Bytes of log read, charged to the caller's work budget.
    read_bytes: u64,
    budget: u64,
    /// D-476: a read was refused at the budget, the deadline or an interrupt.
    stopped: bool,
    /// D-578: revoke records are kept only for a replay; the scan for
    /// deleted files never applies them.
    keep_revokes: bool,
    /// D-578: bytes the kept copies and revoke records take, and the most
    /// they may take. Past it the transaction being read is dropped and
    /// the walk stops, as at the read budget.
    held: u64,
    memory: u64,
    /// D-686: a log block was asked for that the journal inode's map does
    /// not reach, or that could not be read: whatever the log held past it
    /// is unknown, so a walk that ends there ended early.
    cut_short: bool,
}

impl Reader<'_, '_, '_> {
    fn read(&mut self, pos: u64) -> Option<(u64, Vec<u8>)> {
        if self.read_bytes >= self.budget || self.blocks.ctx.reads.stop.reached() {
            self.stopped = true;
            return None;
        }
        // D-472: a position is charged whether or not the journal inode maps
        // it, so a log full of holes still ends within the budget.
        self.read_bytes += self.journal.block_size;
        let Some(fs) = self.journal.fs_block(pos) else {
            self.cut_short = true;
            return None;
        };
        let Ok(bytes) = self.blocks.read_disk(fs) else {
            self.cut_short = true;
            return None;
        };
        Some((fs, bytes))
    }

    /// Block type and sequence of a journal header block.
    fn header(&mut self, pos: u64) -> Option<(u32, u32, Vec<u8>)> {
        let (_, bytes) = self.read(pos)?;
        (be32(&bytes, 0) == JOURNAL_MAGIC).then(|| (be32(&bytes, 4), be32(&bytes, 8), bytes))
    }

    fn tags(&self, block: &[u8]) -> Vec<Tag> {
        let journal = self.journal;
        let size = journal.tag_bytes();
        let limit = block
            .len()
            .saturating_sub(if journal.csum_v2v3() { 4 } else { 0 });
        let mut at = 12usize;
        let mut tags = Vec::new();
        while at + size <= limit {
            let (low, flags, high, checksum) = if journal.incompat & INCOMPAT_CSUM_V3 != 0 {
                (
                    be32(block, at),
                    be32(block, at + 4),
                    be32(block, at + 8),
                    be32(block, at + 12),
                )
            } else {
                let flags = u32::from(super::be16(block, at + 6));
                let high = if journal.incompat & INCOMPAT_64BIT != 0 {
                    be32(block, at + 8)
                } else {
                    0
                };
                (
                    be32(block, at),
                    flags,
                    high,
                    u32::from(super::be16(block, at + 4)),
                )
            };
            let high = if journal.incompat & INCOMPAT_64BIT != 0 {
                high
            } else {
                0
            };
            tags.push(Tag {
                target: u64::from(high) << 32 | u64::from(low),
                escaped: flags & TAG_ESCAPE != 0,
                checksum,
            });
            at += size;
            if flags & TAG_SAME_UUID == 0 {
                at += 16;
            }
            if flags & TAG_LAST != 0 {
                break;
            }
        }
        tags
    }

    /// D-578: keep the revoke records of `block`, charging each one;
    /// `false` once the replay's memory is spent.
    fn revokes(&mut self, block: &[u8], out: &mut Vec<u64>) -> bool {
        if !self.keep_revokes {
            return true;
        }
        let wide = self.journal.incompat & INCOMPAT_64BIT != 0;
        let width = if wide { 8 } else { 4 };
        let used = usize::try_from(be32(block, 12))
            .unwrap_or(0)
            .min(block.len());
        let mut at = 16usize;
        while at + width <= used {
            let low = u64::from(be32(block, at + width - 4));
            let high = if wide { u64::from(be32(block, at)) } else { 0 };
            if !self.hold(REVOKE_RECORD_BYTES) {
                return false;
            }
            out.push(high << 32 | low);
            at += width;
        }
        true
    }

    /// D-578: charge `bytes` kept; `false` (and the walk stops) once that
    /// would pass the memory budget.
    fn hold(&mut self, bytes: u64) -> bool {
        if self.held.saturating_add(bytes) > self.memory {
            self.stopped = true;
            return false;
        }
        self.held += bytes;
        true
    }

    fn tag_ok(&self, tag: &Tag, sequence: u32, data: &[u8]) -> bool {
        if !self.journal.csum_v2v3() {
            return true;
        }
        let crc = crc32c(
            crc32c(self.journal.csum_seed, &sequence.to_be_bytes()),
            data,
        );
        if self.journal.incompat & INCOMPAT_CSUM_V3 != 0 {
            crc == tag.checksum
        } else {
            crc & 0xFFFF == tag.checksum & 0xFFFF
        }
    }

    /// Follow one transaction from its first block. `None` when it is not
    /// whole: a header is missing, a data slot holds a header, or no commit
    /// block closes it.
    fn transaction(&mut self, start: u64, sequence: u32) -> Option<Transaction> {
        let mut txn = Transaction {
            sequence,
            ..Transaction::default()
        };
        let mut pos = start;
        let span = self.journal.end - self.journal.first;
        let mut walked = 0u64;
        loop {
            if walked > span {
                return None;
            }
            let (kind, seq, block) = self.header(pos)?;
            if seq != sequence {
                return None;
            }
            walked += 1;
            pos = self.journal.next(pos);
            match kind {
                BLOCK_DESCRIPTOR => {
                    for tag in self.tags(&block) {
                        walked += 1;
                        let (fs, data) = self.read(pos)?;
                        if be32(&data, 0) == JOURNAL_MAGIC {
                            return None;
                        }
                        let at = self.blocks.offset_of(fs)?;
                        if self.tag_ok(&tag, sequence, &data) {
                            if txn.copies.len() >= MAX_COPIES || !self.hold(COPY_RECORD_BYTES) {
                                return None;
                            }
                            txn.copies.push((
                                tag.target,
                                JournalCopy {
                                    at,
                                    escaped: tag.escaped,
                                    sequence,
                                },
                            ));
                        } else {
                            txn.bad_tags += 1;
                        }
                        pos = self.journal.next(pos);
                    }
                }
                BLOCK_REVOKE if self.journal.incompat & INCOMPAT_REVOKE != 0 => {
                    if !self.revokes(&block, &mut txn.revoked) {
                        return None;
                    }
                }
                BLOCK_COMMIT => {
                    txn.after = pos;
                    return Some(txn);
                }
                _ => return None,
            }
        }
    }
}

/// Scan the whole log for committed transactions, oldest sequence first.
/// The log is read twice, for its header blocks and for its transactions, and
/// `budget` bounds each time. It used to bound both together at 64 MiB: a
/// volume from 16 GB on has a log of that size, so nothing was left for the
/// transactions, and the scan found none (D-831).
///
/// A first pass lists the header blocks; a transaction starts at a
/// descriptor or revoke block whose previous header (around the ring) is of
/// another sequence, so a transaction that wraps is still read from its start.
pub fn scan(blocks: &Blocks<'_, '_>, journal: &Journal, budget: LogBudget) -> Scan {
    // D-578: revoke records are not kept at all.
    let mut reader = Reader {
        blocks,
        journal,
        read_bytes: 0,
        budget: budget.read_bytes,
        stopped: false,
        keep_revokes: false,
        held: 0,
        memory: budget.memory,
        cut_short: false,
    };
    let mut out = Scan::default();
    let mut headers: Vec<(u64, u32, u32)> = Vec::new();
    for pos in journal.first..journal.end {
        if blocks.ctx.reads.stop.reached() || reader.read_bytes >= reader.budget {
            out.capped = true;
            break;
        }
        if let Some((kind, sequence, _)) = reader.header(pos) {
            if headers.len() >= MAX_COPIES {
                out.capped = true;
                break;
            }
            headers.push((pos, kind, sequence));
        }
    }
    reader.read_bytes = 0;
    let uniform = headers
        .first()
        .is_some_and(|&(_, _, first)| headers.iter().all(|&(_, _, seq)| seq == first));
    for (index, &(pos, kind, sequence)) in headers.iter().enumerate() {
        if blocks.ctx.reads.stop.reached() || reader.stopped {
            out.capped = true;
            break;
        }
        let previous = index
            .checked_sub(1)
            .and_then(|i| headers.get(i))
            .or_else(|| headers.last());
        let starts = (kind == BLOCK_DESCRIPTOR || kind == BLOCK_REVOKE)
            && ((uniform && index == 0) || previous.is_none_or(|&(_, _, seq)| seq != sequence));
        if !starts {
            continue;
        }
        match reader.transaction(pos, sequence) {
            Some(txn) => {
                out.bad_tags += txn.bad_tags;
                if out.transactions.len() >= MAX_TRANSACTIONS {
                    out.capped = true;
                    break;
                }
                out.transactions.push(txn);
            }
            None => out.rejected += 1,
        }
    }
    out.capped |= reader.stopped || reader.cut_short;
    out.transactions.sort_by_key(|txn| txn.sequence);
    out.transactions.dedup_by_key(|txn| txn.sequence);
    out
}

/// The overlay a mount would apply: the transactions from the journal's start
/// with consecutive sequence numbers, last copy wins, minus revoked copies.
///
/// D-476: the replay polls the pass's deadline and interrupt through every
/// read, and the overlay says when it stopped before the end of the log or
/// left out copies whose tag checksum failed.
///
/// D-578: the copies and revoke records kept are charged against
/// `budget.memory`; a transaction that would pass it is not applied and the
/// replay ends there, reported as stopped early.
pub fn replay_overlay(blocks: &Blocks<'_, '_>, journal: &Journal, budget: LogBudget) -> Overlay {
    let mut reader = Reader {
        blocks,
        journal,
        read_bytes: 0,
        budget: budget.read_bytes,
        stopped: false,
        keep_revokes: true,
        held: 0,
        memory: budget.memory,
        cut_short: false,
    };
    let mut txns = Vec::new();
    let mut pos = journal.start;
    let mut sequence = journal.sequence;
    if pos != 0 {
        while txns.len() < MAX_TRANSACTIONS {
            let Some(txn) = reader.transaction(pos, sequence) else {
                break;
            };
            pos = txn.after;
            sequence = sequence.wrapping_add(1);
            txns.push(txn);
        }
    }
    let mut revoked: BTreeMap<u64, u32> = BTreeMap::new();
    for txn in &mut txns {
        for block in std::mem::take(&mut txn.revoked) {
            let entry = revoked.entry(block).or_insert(txn.sequence);
            *entry = (*entry).max(txn.sequence);
        }
    }
    let mut overlay = Overlay {
        // D-686: a replay that ended at a log block it could not map or read
        // may have stopped before the end of the log.
        capped: reader.stopped || reader.cut_short || txns.len() >= MAX_TRANSACTIONS,
        bad_tags: txns.iter().map(|txn| txn.bad_tags).sum(),
        ..Overlay::default()
    };
    for txn in &txns {
        for &(target, copy) in &txn.copies {
            if revoked
                .get(&target)
                .is_some_and(|&seq| copy.sequence <= seq)
            {
                continue;
            }
            overlay.blocks.insert(target, copy);
        }
    }
    overlay
}

/// Every committed copy of each block, newest sequence last.
pub fn committed_copies(scan: &Scan) -> BTreeMap<u64, Vec<JournalCopy>> {
    let mut copies: BTreeMap<u64, Vec<JournalCopy>> = BTreeMap::new();
    for txn in &scan.transactions {
        for &(target, copy) in &txn.copies {
            copies.entry(target).or_default().push(copy);
        }
    }
    copies
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::fs::ext4::{read_superblock, superblock_at, Volume};
    use crate::fs::VolumeCtx;

    fn fixture(name: &str) -> Vec<u8> {
        use std::io::Read;
        let path = format!(
            "{}/tests/fixtures/ext4/{name}.img.gz",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap())
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    /// D-831: a log as long as the budget was read once for its headers and
    /// then not at all for its transactions.
    #[test]
    fn d831_a_log_as_long_as_the_budget_gives_its_transactions() {
        let data = fixture("ext4_kernel");
        let source = crate::fs::fat32::SliceSource { data: &data };
        let ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: data.len() as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let sb = read_superblock(&ctx, superblock_at(&ctx, None)).unwrap();
        let volume = Volume::open(&ctx, &sb).unwrap();
        let journal = volume.journal().unwrap();
        let length = (journal.end - journal.first) * journal.block_size;
        let run = |read_bytes: u64, memory: u64| {
            let budget = LogBudget { read_bytes, memory };
            let found = scan(&volume.blocks, &journal, budget);
            (found.transactions.len(), found.capped)
        };
        let (all, capped) = run(4 * length, 1 << 20);
        assert!(all > 1);
        assert!(!capped);
        assert_eq!(run(length, 1 << 20), (all, false));
        // A shorter budget, and one that holds a single copy, are reported.
        assert!(run(length - journal.block_size, 1 << 20).1);
        let (some, capped) = run(length, COPY_RECORD_BYTES);
        assert!(some < all, "{some} of {all}");
        assert!(capped);
    }

    /// D-686: a replay that ends at a log block the journal inode's map does
    /// not reach (the map stopped early) cannot tell whether the log went on,
    /// so it is reported as stopped early, not as complete.
    #[test]
    fn d686_a_replay_cut_short_by_an_incomplete_journal_map_is_partial() {
        let data = fixture("ext4_dirty");
        let source = crate::fs::fat32::SliceSource { data: &data };
        let ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: data.len() as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let sb = read_superblock(&ctx, superblock_at(&ctx, None)).unwrap();
        let volume = Volume::open(&ctx, &sb).unwrap();
        let budget = LogBudget {
            read_bytes: 256 << 20,
            memory: MAX_REPLAY_MEMORY,
        };
        let mut journal = volume.journal().unwrap();
        assert_eq!(journal.start, 1);
        let whole = replay_overlay(&volume.blocks, &journal, budget);
        assert!(!whole.capped);
        assert!(!whole.blocks.is_empty());
        // The map keeps log blocks 0 and 1 only: the transaction that starts
        // at block 1 runs into the part the map lost.
        journal.map.runs.truncate(1);
        journal.map.runs[0].len = 2;
        journal.map.incomplete = true;
        let cut = replay_overlay(&volume.blocks, &journal, budget);
        assert!(cut.capped, "a cut-short replay was reported complete");
    }
}
