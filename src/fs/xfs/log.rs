//! Whether an XFS volume was cleanly unmounted (D-388).
//!
//! The log is not replayed. Its newest record is found the way the kernel
//! finds the head, by the cycle number stamped on every 512-byte log block,
//! with a binary search and a short backward scan, so the check reads a few
//! dozen blocks whatever the log's size. A clean unmount leaves an unmount
//! record there; anything else means the free-space trees and the inodes
//! on disk may lag behind what the volume held.

use super::{be32, be64, Volume};

const RECORD_MAGIC: u32 = 0xFEED_BABE;
const BLOCK: u64 = 512;
/// Log blocks scanned back from the head for the newest record header: more
/// than the largest record the format writes.
const MAX_BACK: u64 = 2048;
const LOG_CLIENT: u8 = 0xAA;
const UNMOUNT_TRANS: u8 = 0x20;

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

struct Log<'v, 'a, 'b> {
    volume: &'v Volume<'a, 'b>,
    start: u64,
    blocks: u64,
}

impl Log<'_, '_, '_> {
    fn read(&self, index: u64) -> Option<Vec<u8>> {
        let rel = self.start.checked_add(index.checked_mul(BLOCK)?)?;
        self.volume.read_rel(rel, BLOCK).ok()
    }

    /// The cycle a log block was written in: a record header carries it after
    /// its magic, every other block in its first word.
    fn cycle(&self, index: u64) -> Option<u32> {
        let raw = self.read(index)?;
        Some(if be32(&raw, 0) == RECORD_MAGIC {
            be32(&raw, 4)
        } else {
            be32(&raw, 0)
        })
    }

    /// First block written in an older cycle than block 0: the head.
    fn head(&self) -> Option<u64> {
        let first = self.cycle(0)?;
        let (mut low, mut high) = (0u64, self.blocks);
        while low + 1 < high {
            let mid = low + (high - low) / 2;
            if self.cycle(mid)? == first {
                low = mid;
            } else {
                high = mid;
            }
        }
        Some(high)
    }

    fn state(&self) -> LogState {
        let Some(head) = self.head() else {
            return LogState::Unknown("the log is unreadable");
        };
        let floor = head.saturating_sub(MAX_BACK);
        for index in (floor..head).rev() {
            let Some(raw) = self.read(index) else {
                return LogState::Unknown("the log is unreadable");
            };
            if be32(&raw, 0) != RECORD_MAGIC {
                continue;
            }
            let cycle = be32(&raw, 4);
            let lsn = be64(&raw, 16);
            if lsn >> 32 != u64::from(cycle) || lsn & 0xFFFF_FFFF != index {
                continue;
            }
            let ops = be32(&raw, 40);
            let size = if be32(&raw, 8) == 2 {
                u64::from(be32(&raw, 320))
            } else {
                0
            };
            let header_blocks = size.div_ceil(32768).max(1);
            let Some(body) = self.read((index + header_blocks) % self.blocks) else {
                return LogState::Unknown("the log is unreadable");
            };
            let client = body.get(8).copied().unwrap_or(0);
            let flags = body.get(9).copied().unwrap_or(0);
            return if ops == 1 && client == LOG_CLIENT && flags & UNMOUNT_TRANS != 0 {
                LogState::Clean
            } else {
                LogState::Dirty
            };
        }
        LogState::Unknown("no record header found before the log head")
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
    }
    .state()
}
