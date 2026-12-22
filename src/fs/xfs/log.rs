//! Whether an XFS volume was cleanly unmounted (D-388, D-484).
//!
//! The log is not replayed. Its head is found the way the kernel's
//! `xlog_find_head` finds it, by the cycle number stamped on every 512-byte
//! log block: a binary search for where the newest cycle ends, a scan of the
//! blocks before it for a hole an unfinished write left (wrapping round the
//! end of the log when the head is near its start), and a step back over a
//! record that does not end at the head. The volume is clean only when the
//! newest record before the head is an unmount record that ends exactly at
//! the head; anything else means the free-space trees and the inodes on disk
//! may lag behind what the volume held. The checksums of the newest records
//! are not checked, so a torn last write reads as dirty, where the kernel
//! would drop it.

use super::{be32, Volume};

const RECORD_MAGIC: u32 = 0xFEED_BABE;
const BLOCK: u64 = 512;
/// Blocks a record header spans per 32 KiB of record (`XLOG_HEADER_CYCLE_SIZE`).
const HEADER_CYCLE_SIZE: u64 = 32 * 1024;
/// Log blocks scanned back from the head for the newest record header: more
/// than the largest record the format writes.
const MAX_BACK: u64 = 2048;
/// Log blocks read at once when looking for a cycle number.
const CHUNK: u64 = 128;
const UNMOUNT_TRANS: u8 = 0x20;
const UNREADABLE: &str = "the log is unreadable";

/// What the log says about the last unmount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogState {
    External,
    Clean,
    Dirty,
    Unknown(&'static str),
}

impl LogState {
    pub fn describe(&self) -> String {
        match self {
            LogState::External => "external device, not read".to_string(),
            LogState::Clean => "internal, clean".to_string(),
            LogState::Dirty => "internal, needs recovery; not replayed".to_string(),
            LogState::Unknown(why) => format!("internal, state unknown ({why})"),
        }
    }

    pub fn warning(&self) -> Option<String> {
        match self {
            LogState::Dirty => Some(
                "the volume was not cleanly unmounted and its log was not replayed: \
                 free space and deleted files are as last written to disk"
                    .to_string(),
            ),
            LogState::External => Some(
                "the log is on another device: free space is as last written to disk".to_string(),
            ),
            LogState::Clean | LogState::Unknown(_) => None,
        }
    }
}

type Found<T> = Result<T, &'static str>;

struct Log<'v, 'a, 'b> {
    volume: &'v Volume<'a, 'b>,
    start: u64,
    blocks: u64,
    /// Version 2 log: records up to 256 KiB and larger headers.
    v2: bool,
}

impl Log<'_, '_, '_> {
    /// `count` log blocks from block `index`, which must lie in the log.
    fn read(&self, index: u64, count: u64) -> Found<Vec<u8>> {
        let rel = index
            .checked_mul(BLOCK)
            .and_then(|at| self.start.checked_add(at))
            .ok_or(UNREADABLE)?;
        self.volume
            .read_rel(rel, count.saturating_mul(BLOCK))
            .map_err(|_| UNREADABLE)
    }

    /// The cycle a log block was written in: a record header carries it after
    /// its magic, every other block in its first word.
    fn block_cycle(raw: &[u8]) -> u32 {
        if be32(raw, 0) == RECORD_MAGIC {
            be32(raw, 4)
        } else {
            be32(raw, 0)
        }
    }

    fn cycle(&self, index: u64) -> Found<u32> {
        Ok(Self::block_cycle(&self.read(index, 1)?))
    }

    /// Most blocks the in-core log can have in flight (`XLOG_TOTAL_REC_SHIFT`).
    fn in_flight(&self) -> u64 {
        if self.v2 {
            4096
        } else {
            512
        }
    }

    /// Blocks of the largest record (`XLOG_REC_SHIFT`).
    fn largest_record(&self) -> u64 {
        if self.v2 {
            512
        } else {
            64
        }
    }

    /// Header blocks of the record whose header is `raw`.
    fn header_blocks(&self, raw: &[u8]) -> u64 {
        let size = u64::from(be32(raw, 320));
        if self.v2 && be32(raw, 8) & 2 != 0 && size > HEADER_CYCLE_SIZE {
            size.div_ceil(HEADER_CYCLE_SIZE)
        } else {
            1
        }
    }

    /// Binary search between `first`, written in another cycle, and `last`,
    /// written in `cycle`, for the first block written in `cycle`
    /// (`xlog_find_cycle_start`).
    fn cycle_start(&self, mut first: u64, mut last: u64, cycle: u32) -> Found<u64> {
        let mut mid = first + (last - first) / 2;
        while mid != first && mid != last {
            if self.cycle(mid)? == cycle {
                last = mid;
            } else {
                first = mid;
            }
            mid = first + (last - first) / 2;
        }
        Ok(last)
    }

    /// The first of `count` blocks from `start` written in `cycle`
    /// (`xlog_find_verify_cycle`).
    fn find_cycle(&self, start: u64, count: u64, cycle: u32) -> Found<Option<u64>> {
        let end = start.saturating_add(count).min(self.blocks);
        let mut at = start;
        while at < end {
            let len = CHUNK.min(end - at);
            let raw = self.read(at, len)?;
            for (i, block) in raw.chunks(BLOCK as usize).enumerate() {
                if Self::block_cycle(block) == cycle {
                    return Ok(Some(at + i as u64));
                }
            }
            at += len;
        }
        Ok(None)
    }

    /// Step `last` back to the newest record header in `[start, last)` when
    /// that record does not end at `last` plus `extra`
    /// (`xlog_find_verify_log_record`). `Ok(true)` when the search reached
    /// block 0 without finding a header.
    fn verify_record(&self, start: u64, last: &mut u64, extra: u64) -> Found<bool> {
        let mut i = *last;
        let raw = loop {
            let Some(prev) = i.checked_sub(1) else {
                return Ok(true);
            };
            i = prev;
            if i < start {
                return Err("no record header before the log head");
            }
            let raw = self.read(i, 1)?;
            if be32(&raw, 0) == RECORD_MAGIC {
                break raw;
            }
        };
        let len = u64::from(be32(&raw, 12)).div_ceil(BLOCK);
        if *last - i + extra != len + self.header_blocks(&raw) {
            *last = i;
        }
        Ok(false)
    }

    /// The head of a log the kernel would call zeroed: none written at all,
    /// or written once from its start (`xlog_find_zeroed`).
    fn zeroed_head(&self) -> Found<Option<u64>> {
        if self.cycle(0)? == 0 {
            return Ok(Some(0));
        }
        let last = self.blocks - 1;
        if self.cycle(last)? != 0 {
            return Ok(None);
        }
        let mut head = self.cycle_start(0, last, 0)?;
        let scan = self.in_flight().min(head);
        let start = head - scan;
        if let Some(hole) = self.find_cycle(start, scan, 0)? {
            head = hole;
        }
        if self.verify_record(start, &mut head, 0)? {
            return Err("no record header before the log head");
        }
        Ok(Some(head))
    }

    /// The block after the newest complete record (`xlog_find_head`).
    fn head(&self) -> Found<u64> {
        if let Some(head) = self.zeroed_head()? {
            return Ok(head);
        }
        let n = self.blocks;
        let first_half = self.cycle(0)?;
        let last_half = self.cycle(n - 1)?;
        let (mut head, stop_on) = if first_half == last_half {
            // Written all round in one cycle: the head is at the end unless
            // a hole of the cycle before lies there.
            (n, last_half.wrapping_sub(1))
        } else {
            (self.cycle_start(0, n - 1, last_half)?, last_half)
        };
        let scan = self.in_flight().min(n);
        if head >= scan {
            if let Some(hole) = self.find_cycle(head - scan, scan, stop_on)? {
                head = hole;
            }
        } else {
            // The window wraps: an older hole at the end of the log is the
            // head; else a block of the head's cycle at the start moves the
            // head back to it.
            let start = n - (scan - head);
            if let Some(hole) = self.find_cycle(start, scan - head, stop_on.wrapping_sub(1))? {
                return self.validate_head(hole);
            }
            if let Some(hole) = self.find_cycle(0, head, stop_on)? {
                head = hole;
            }
        }
        self.validate_head(head)
    }

    /// Step the head back over a record that does not end there.
    fn validate_head(&self, mut head: u64) -> Found<u64> {
        let n = self.blocks;
        let scan = self.largest_record();
        if head >= scan {
            if self.verify_record(head - scan, &mut head, 0)? {
                return Err("no record header before the log head");
            }
        } else if self.verify_record(0, &mut head, 0)? {
            // The newest record may wrap round the end of the log.
            let mut wrapped = n;
            if self.verify_record(n.saturating_sub(scan - head), &mut wrapped, head)? {
                return Err("no record header before the log head");
            }
            if wrapped != n {
                head = wrapped;
            }
        }
        Ok(if head == n { 0 } else { head })
    }

    /// The newest record header before block `head`, wrapping round the end
    /// of the log.
    fn newest_header(&self, head: u64) -> Found<(u64, Vec<u8>)> {
        let n = self.blocks;
        for back in 1..=MAX_BACK.min(n) {
            let index = (head + n - back) % n;
            let raw = self.read(index, 1)?;
            if be32(&raw, 0) == RECORD_MAGIC {
                return Ok((index, raw));
            }
        }
        Err("no record header found before the log head")
    }

    fn state(&self) -> Found<LogState> {
        let head = self.head()?;
        if head == 0 && self.cycle(0)? == 0 {
            return Err("the log holds no records");
        }
        let (index, raw) = self.newest_header(head)?;
        let n = self.blocks;
        let header_blocks = self.header_blocks(&raw);
        let len = u64::from(be32(&raw, 12)).div_ceil(BLOCK);
        let after = (index + header_blocks + len) % n;
        if after != head || be32(&raw, 40) != 1 {
            return Ok(LogState::Dirty);
        }
        let body = self.read((index + header_blocks) % n, 1)?;
        let flags = body.get(9).copied().unwrap_or(0);
        Ok(if flags & UNMOUNT_TRANS != 0 {
            LogState::Clean
        } else {
            LogState::Dirty
        })
    }
}

/// The state of the volume's log.
pub fn state(volume: &Volume<'_, '_>) -> LogState {
    let sb = &volume.sb;
    if sb.log_start == 0 {
        return LogState::External;
    }
    let Some(start) = sb.fsb_byte(sb.log_start) else {
        return LogState::Unknown("the log lies outside the volume");
    };
    let blocks = sb.log_blocks.saturating_mul(sb.block_size) / BLOCK;
    if blocks == 0 {
        return LogState::Unknown("the log is empty");
    }
    Log {
        volume,
        start,
        blocks,
        v2: sb.log_v2,
    }
    .state()
    .unwrap_or_else(LogState::Unknown)
}
