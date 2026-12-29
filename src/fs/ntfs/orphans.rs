//! `$MFT` records in free space (D-828).
//!
//! After a quick format the new `$MFT` covers only the first records of the
//! old one. A record names its runs by cluster number, and the size of a
//! cluster follows from the space its `$DATA` says it takes, so the old
//! volume need not have been formatted like the new one; it only has to have
//! begun at the same byte.

use super::{
    apply_fixup, parse_deleted_attrs, record_entry, u16_at, u32_at, u64_at, DeletedAttr, MftScan,
    NtfsCtx, NtfsGeometry, RecordOutcome, RecordSpec, FIRST_USER_RECORD, FIXUP_STRIDE,
};
use crate::fs::orphans::{Finder, Places, Window};
use crate::fs::{DeletedEntry, MetadataLimits, VolumeCtx, PIECE_COST};
use anyhow::Result;

/// Records begin on a sector, whatever the cluster size was.
const SECTOR: usize = 512;
/// Longest record NTFS uses.
const LONGEST: usize = 4096;
/// Cluster size used for a record that names no cluster.
const ANY_CLUSTER: u64 = 4096;

/// The records found so far.
pub(in crate::fs) struct Records<'a, 'b> {
    ctx: &'a VolumeCtx<'b>,
    limits: &'a MetadataLimits,
    places: Places,
}

/// Length of the record that `bytes` begin with, when its header is sound.
fn record_len(bytes: &[u8]) -> Option<usize> {
    if bytes.get(..4) != Some(b"FILE") {
        return None;
    }
    let len = u32_at(bytes, 0x1C).ok()? as usize;
    let used = u32_at(bytes, 0x18).ok()? as usize;
    let first_attr = usize::from(u16_at(bytes, 0x14).ok()?);
    let fixups = usize::from(u16_at(bytes, 6).ok()?);
    (matches!(len, 1024 | 2048 | LONGEST)
        && used <= len
        && first_attr < used
        && fixups == len / FIXUP_STRIDE + 1)
        .then_some(len)
}

/// The cluster size that the unnamed `$DATA` was written with: the space it
/// takes over the clusters of its runs.
fn cluster_size(attrs: &[DeletedAttr]) -> Option<u64> {
    let data = attrs
        .iter()
        .find(|a| a.type_id == 0x80 && a.name.is_none())?;
    if !data.non_resident {
        return Some(ANY_CLUSTER);
    }
    let clusters = data
        .runs
        .iter()
        .try_fold(0u64, |sum, run| sum.checked_add(run.clusters))?;
    let size = data.allocated_size.checked_div(clusters)?;
    (data.allocated_size % clusters == 0
        && size.is_power_of_two()
        && (512..=2 << 20).contains(&size))
    .then_some(size)
}

impl<'a, 'b> Records<'a, 'b> {
    pub(in crate::fs) fn new(ctx: &'a VolumeCtx<'b>, limits: &'a MetadataLimits) -> Self {
        Self {
            ctx,
            limits,
            places: Places::new(limits),
        }
    }

    /// A scan whose only use is to read one record: the `$MFT` it was part of
    /// is gone, so no other record is looked up.
    fn scan(&self, cluster_size: u64, record_size: u64) -> MftScan<'a, 'b> {
        let ctx = self.ctx;
        let sectors = ctx.max_len / SECTOR as u64;
        MftScan {
            ctx,
            ntfs: NtfsCtx {
                source: ctx.source,
                volume_offset: ctx.offset,
                volume_len: ctx.max_len,
                cluster_size,
                reads: ctx.reads,
            },
            geom: NtfsGeometry {
                bps: SECTOR as u32,
                spc: u32::try_from(cluster_size / SECTOR as u64).unwrap_or(1),
                total_sectors_boot: sectors,
                available_sectors: sectors,
                total_sectors: sectors,
                total_clusters: ctx.max_len / cluster_size.max(1),
                volume_len: ctx.max_len,
                mft_lcn: 0,
                mftmirr_lcn: 0,
                record_size,
                mft_abs: ctx.offset,
                serial: 0,
            },
            mft_runs: Vec::new(),
            bitmap: None,
            limits: self.limits,
            volume_end: ctx.offset.saturating_add(ctx.max_len),
            // Unknown, so no parent is out of range.
            total_records: u64::MAX,
            parents: std::cell::RefCell::default(),
            source_name: super::MFT_SOURCE,
            include_in_use: true,
            extra_reads: std::cell::Cell::new(0),
            pieces_left: std::cell::Cell::new(self.limits.max_work_bytes / PIECE_COST),
        }
    }

    fn file(&self, at: u64) -> Result<Option<DeletedEntry>> {
        let room = self.ctx.offset.saturating_add(self.ctx.max_len) - at;
        let want = LONGEST.min(usize::try_from(room).unwrap_or(LONGEST));
        let Some(mut rec) = self.ctx.read_or_unreadable(at, want)? else {
            return Ok(None);
        };
        let Some(len) = record_len(&rec) else {
            return Ok(None);
        };
        rec.truncate(len);
        if apply_fixup(&mut rec).is_err() {
            return Ok(None);
        }
        // An extension record holds a part of another record's file.
        if u64_at(&rec, 0x20)? & 0x0000_FFFF_FFFF_FFFF != 0 {
            return Ok(None);
        }
        // Since NTFS 3.1 a record knows its own number; the update sequence
        // then begins behind it.
        let number = (u16_at(&rec, 4)? >= 0x30)
            .then(|| u32_at(&rec, 0x2C).map(u64::from))
            .transpose()?;
        if number.is_some_and(|number| number < FIRST_USER_RECORD) {
            return Ok(None);
        }
        let Some(cluster_size) = parse_deleted_attrs(&rec, self.limits)
            .ok()
            .and_then(|attrs| cluster_size(&attrs))
        else {
            return Ok(None);
        };
        let spec = RecordSpec {
            index: number.unwrap_or(0),
            seq: u16_at(&rec, 0x10)?,
            source: super::MFT_SOURCE,
            detached: true,
        };
        let scan = self.scan(cluster_size, len as u64);
        let RecordOutcome::Entry(entry) = record_entry(&scan, &rec, &spec)? else {
            return Ok(None);
        };
        let mut entry = *entry;
        entry.record_offset = Some(at);
        entry.record_number = number;
        // The caller asks the map of the volume as it is now.
        entry.allocation_unknown = false;
        entry.notes.retain(|n| n != "allocation_state_unknown");
        Ok(Some(entry))
    }
}

impl Finder for Records<'_, '_> {
    fn look(&mut self, window: &Window<'_>) -> Result<()> {
        for (at, sector) in window.blocks(SECTOR) {
            if record_len(sector).is_some() {
                self.places.push(at);
            }
        }
        Ok(())
    }

    fn places(&self) -> &Places {
        &self.places
    }

    fn files(&mut self, index: usize) -> Result<Vec<DeletedEntry>> {
        let Some(at) = self.places.get(index) else {
            return Ok(Vec::new());
        };
        Ok(self.file(at)?.into_iter().collect())
    }
}
