//! Free space of an XFS volume (D-387): the records of each allocation
//! group's free-space-by-block B+tree, plus the blocks on its free list.
//!
//! A group whose AGF, tree or free list fails a check contributes nothing,
//! so its space counts as in use: a damaged map never calls a block free.

use super::btree::{Shape, Walk, MAX_LEVELS};
use super::{be32, crc_ok, Volume};
use crate::fs::{push_free, MAX_FREE_EXTENTS};
use crate::util::Extent;
use anyhow::{bail, Result};
use std::collections::BTreeSet;

/// One free run: `(group, first block in the group, blocks)`.
pub type Run = (u64, u64, u64);

/// Free runs of the readable groups.
#[derive(Debug, Default, Clone)]
pub struct FreeMap {
    pub runs: Vec<Run>,
    /// Groups whose map could not be read: their state is unknown.
    pub unreadable: BTreeSet<u64>,
    /// First group of those past the end of the image or not reached before
    /// a stop: it and every later group are unknown (D-481).
    pub unread_from: Option<u64>,
}

impl FreeMap {
    /// `Some(true)` when block `agbno` of `ag` is free now, `None` when the
    /// group's map is unknown.
    pub fn is_free(&self, ag: u64, agbno: u64) -> Option<bool> {
        if self.unreadable.contains(&ag) || self.unread_from.is_some_and(|first| ag >= first) {
            return None;
        }
        let index = self
            .runs
            .partition_point(|&(g, start, _)| (g, start) <= (ag, agbno));
        let Some(index) = index.checked_sub(1) else {
            return Some(false);
        };
        Some(
            self.runs
                .get(index)
                .is_some_and(|&(g, start, len)| g == ag && agbno < start + len),
        )
    }
}

/// Counters for the report.
#[derive(Debug, Default, Clone, Copy)]
pub struct FreeStats {
    pub groups_unreadable: u64,
    /// Groups that start past the end of the image (D-481).
    pub groups_past_end: u64,
    pub free_count_mismatch: u64,
}

const AGF_MAGIC: &[u8; 4] = b"XAGF";
const AGFL_MAGIC: &[u8; 4] = b"XAFL";
const AGF_CRC_AT: usize = 216;
const AGFL_CRC_AT: usize = 32;
const AGFL_V5_HEADER: usize = 36;

/// The fields of an AGF this reader uses.
struct Agf {
    bno_root: u64,
    bno_levels: u16,
    fl_first: u64,
    fl_last: u64,
    fl_count: u64,
    free_blocks: u64,
}

fn read_agf(volume: &Volume<'_, '_>, ag: u64) -> Result<Agf> {
    let sb = &volume.sb;
    let raw = volume.read_ag_sector(ag, 1)?;
    if raw.get(..4) != Some(AGF_MAGIC.as_slice())
        || be32(&raw, 4) != 1
        || u64::from(be32(&raw, 8)) != ag
        || u64::from(be32(&raw, 12)) != sb.ag_len(ag)
    {
        bail!("xfs: the AGF of group {ag} is not valid");
    }
    if sb.v5 && (!crc_ok(&raw, AGF_CRC_AT) || raw.get(64..80) != Some(sb.meta_uuid.as_slice())) {
        bail!("xfs: the AGF of group {ag} fails its checksum");
    }
    let levels = be32(&raw, 28);
    if levels == 0 || levels > u32::from(MAX_LEVELS) {
        bail!("xfs: the free-space tree of group {ag} has {levels} levels");
    }
    Ok(Agf {
        bno_root: u64::from(be32(&raw, 16)),
        bno_levels: u16::try_from(levels).unwrap_or(MAX_LEVELS),
        fl_first: u64::from(be32(&raw, 40)),
        fl_last: u64::from(be32(&raw, 44)),
        fl_count: u64::from(be32(&raw, 48)),
        free_blocks: u64::from(be32(&raw, 52)),
    })
}

/// The blocks on the group's free list, which hold no file data.
fn free_list(volume: &Volume<'_, '_>, ag: u64, agf: &Agf) -> Result<Vec<u64>> {
    let sb = &volume.sb;
    let raw = volume.read_ag_sector(ag, 3)?;
    let header = if sb.v5 {
        if raw.get(..4) != Some(AGFL_MAGIC.as_slice())
            || u64::from(be32(&raw, 4)) != ag
            || raw.get(8..24) != Some(sb.meta_uuid.as_slice())
            || !crc_ok(&raw, AGFL_CRC_AT)
        {
            bail!("xfs: the free list of group {ag} is not valid");
        }
        AGFL_V5_HEADER
    } else {
        0
    };
    let size = (raw.len().saturating_sub(header) / 4) as u64;
    if agf.fl_count == 0 {
        return Ok(Vec::new());
    }
    if agf.fl_count > size || agf.fl_first >= size || agf.fl_last >= size {
        bail!("xfs: the free list of group {ag} is out of range");
    }
    let span = (agf.fl_last + size - agf.fl_first) % size + 1;
    if span != agf.fl_count {
        bail!("xfs: the free list of group {ag} does not match its count");
    }
    let mut blocks = Vec::new();
    for i in 0..agf.fl_count {
        let slot = usize::try_from((agf.fl_first + i) % size)?;
        let agbno = u64::from(be32(&raw, header + slot * 4));
        if agbno >= sb.ag_len(ag) {
            bail!("xfs: a free-list block of group {ag} lies outside it");
        }
        blocks.push(agbno);
    }
    Ok(blocks)
}

/// The free runs of one group, sorted, or an error if any part is damaged.
fn group_runs(volume: &Volume<'_, '_>, ag: u64, stats: &mut FreeStats) -> Result<Vec<(u64, u64)>> {
    let sb = &volume.sb;
    let agf = read_agf(volume, ag)?;
    let ag_len = sb.ag_len(ag);
    let shape = Shape {
        magic: (b"ABTB", b"AB3B"),
        long: false,
        record_len: 8,
        key_len: 8,
        ag,
        owner: ag,
    };
    // Each record covers one block or more, so a tree that needs more blocks
    // than this is no real tree.
    let budget = usize::try_from(ag_len / 4 + 16).unwrap_or(usize::MAX);
    let mut walk = Walk::new(volume, shape, budget);
    let mut runs = Vec::new();
    let mut bad = false;
    let mut end = 0u64;
    let mut in_tree = 0u64;
    walk.leaves(agf.bno_root, agf.bno_levels - 1, &mut |record| {
        let start = u64::from(be32(record, 0));
        let len = u64::from(be32(record, 4));
        if len == 0 || start < end || start.saturating_add(len) > ag_len {
            bad = true;
            return false;
        }
        end = start + len;
        in_tree += len;
        runs.push((start, len));
        true
    })?;
    if bad {
        bail!("xfs: the free-space tree of group {ag} holds a bad record");
    }
    if in_tree != agf.free_blocks {
        stats.free_count_mismatch += 1;
    }
    for agbno in free_list(volume, ag, &agf)? {
        runs.push((agbno, 1));
    }
    runs.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(runs.len());
    for (start, len) in runs {
        match merged.last_mut() {
            Some(last) if last.0 + last.1 > start => {
                bail!("xfs: free runs of group {ag} overlap");
            }
            Some(last) if last.0 + last.1 == start => last.1 += len,
            _ => merged.push((start, len)),
        }
    }
    Ok(merged)
}

/// Free runs of every group (D-387).
pub fn free_space(volume: &Volume<'_, '_>) -> Result<(FreeMap, FreeStats)> {
    let mut stats = FreeStats::default();
    let mut map = FreeMap::default();
    let count = volume.sb.ag_count;
    for ag in 0..count {
        // Groups lie in order, so once one starts past the image every later
        // one does too: they are counted once, not looked at one by one.
        let past_end = volume
            .sb
            .ag_byte(ag, 0)
            .is_none_or(|rel| rel >= volume.ctx.max_len);
        if past_end || volume.ctx.reads.stop.reached() {
            map.unread_from = Some(ag);
            if past_end {
                stats.groups_past_end += count - ag;
            } else {
                stats.groups_unreadable += count - ag;
            }
            break;
        }
        match group_runs(volume, ag, &mut stats) {
            Ok(runs) => {
                if map.runs.len().saturating_add(runs.len()) > MAX_FREE_EXTENTS {
                    bail!(
                        "the free-space trees list more than {MAX_FREE_EXTENTS} separate free \
                         runs, which a real volume does not; use --mode raw to carve without it"
                    );
                }
                for (start, len) in runs {
                    map.runs.push((ag, start, len));
                }
            }
            Err(_) => {
                stats.groups_unreadable += 1;
                map.unreadable.insert(ag);
            }
        }
    }
    Ok((map, stats))
}

/// The free runs as byte extents inside the image, joined across group
/// boundaries, and the free blocks they hold: a block the image ends inside
/// counts, one past its end does not (D-481).
pub fn byte_extents(volume: &Volume<'_, '_>, map: &FreeMap) -> Result<(Vec<Extent>, u64)> {
    let sb = &volume.sb;
    let end = volume.ctx.offset.saturating_add(
        volume
            .ctx
            .max_len
            .min(sb.blocks.saturating_mul(sb.block_size)),
    );
    let mut extents = Vec::new();
    let mut blocks = 0u64;
    let mut pending: Option<Extent> = None;
    for &(ag, start, len) in &map.runs {
        let Some(rel) = sb.ag_byte(ag, start) else {
            continue;
        };
        let offset = volume.ctx.offset.saturating_add(rel);
        let stop = offset
            .saturating_add(len.saturating_mul(sb.block_size))
            .min(end);
        if stop <= offset {
            continue;
        }
        blocks += (stop - offset).div_ceil(sb.block_size);
        match pending.as_mut() {
            Some(open) if open.end() == offset => open.len += stop - offset,
            _ => {
                if let Some(done) = pending.replace(Extent {
                    offset,
                    len: stop - offset,
                }) {
                    push_free(&mut extents, done)?;
                }
            }
        }
    }
    if let Some(done) = pending {
        push_free(&mut extents, done)?;
    }
    Ok((extents, blocks))
}
