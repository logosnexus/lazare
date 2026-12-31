#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
use super::{
    fat32::SliceSource, read_or_unreadable, sanitize_name, DeletedEntries, DeletedEntry, FsInfo,
    FsKind, MetadataLimits, MetadataPiece, MetadataPieceKind, MetadataReads, MetadataScanStats,
    MetadataStop, VolumeCtx, PIECE_COST,
};
use crate::fs::push_free;
use crate::io::{read_vec_at, ImageSource, OnReadError};
use crate::signatures::FileType;
use crate::util::Extent;
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;

mod history;
pub use history::{LOGFILE_SOURCE, VSS_SOURCE};

/// `metadata_source` of an entry read from an `$MFT` record.
pub const MFT_SOURCE: &str = "ntfs_deleted_mft";

mod logfile;
pub(super) mod orphans;
mod usn;
mod vss;

#[derive(Debug, Clone, Copy)]
struct Run {
    vcn: u64,
    lcn: Option<u64>,
    clusters: u64,
}

#[derive(Debug, Clone)]
struct DataAttr {
    type_id: u32,
    runs: Vec<Run>,
    data_size: u64,
    resident: Option<Vec<u8>>,
}

/// Shared read context for the NTFS parser.
struct NtfsCtx<'a> {
    source: &'a dyn ImageSource,
    volume_offset: u64,
    volume_len: u64,
    cluster_size: u64,
    reads: MetadataReads<'a>,
}

/// Sector count of an NTFS volume.
///
/// The boot sector stores "sectors in volume − 1": the backup copy of the
/// boot sector occupies the very last sector of the volume.  Verified against
/// `bench/images/all-deleted_ntfs.img`, where the field says 126,975 while the
/// backup boot sector (NTFS OEM signature) sits at partition sector 126,975
/// and the `$Bitmap` covers the matching 15,872 clusters.  The clamp keeps a
/// truncated image safe.  (`// A-07`)
pub(crate) fn volume_sectors(field: u64, available_sectors: u64) -> u64 {
    field.saturating_add(1).min(available_sectors)
}

struct NtfsGeometry {
    bps: u32,
    spc: u32,
    total_sectors_boot: u64,
    available_sectors: u64,
    total_sectors: u64,
    total_clusters: u64,
    volume_len: u64,
    mft_lcn: u64,
    mftmirr_lcn: u64,
    record_size: u64,
    mft_abs: u64,
    serial: u64,
}

fn parse_geometry(boot: &[u8], offset: u64, max_len: u64) -> Result<NtfsGeometry> {
    if boot.len() < 512 {
        bail!("NTFS: boot sector is shorter than 512 bytes");
    }
    let bps = u32::from(u16_at(boot, 0x0b)?);
    let spc = u32::from(u8_at(boot, 0x0d)?);
    let total_sectors_boot = u64_at(boot, 0x28)?;
    let mft_lcn = u64_at(boot, 0x30)?;
    let mftmirr_lcn = u64_at(boot, 0x38)?;
    let cpr = u8_at(boot, 0x40)? as i8;
    let serial = u64_at(boot, 0x48)?;

    if !(512..=4096).contains(&bps) || !bps.is_power_of_two() {
        bail!("NTFS: invalid bytes/sector {bps}");
    }
    if spc == 0 || spc > 128 || !spc.is_power_of_two() {
        bail!("NTFS: invalid sectors/cluster {spc}");
    }
    if total_sectors_boot == 0 {
        bail!("NTFS: total sector count is zero");
    }
    let cluster_size = u64::from(bps) * u64::from(spc);
    let available_sectors = max_len / u64::from(bps);
    let total_sectors = volume_sectors(total_sectors_boot, available_sectors);
    let total_clusters = total_sectors / u64::from(spc);
    if total_clusters == 0 {
        bail!("NTFS: volume has no clusters");
    }
    let volume_len = total_sectors * u64::from(bps);
    if mft_lcn >= total_clusters {
        bail!("NTFS: $MFT LCN {mft_lcn} is outside the volume");
    }

    let record_size: u64 = if cpr > 0 {
        (cpr as u64)
            .checked_mul(cluster_size)
            .context("NTFS: invalid MFT record size")?
    } else if cpr < 0 {
        1u64.checked_shl(u32::from(cpr.unsigned_abs()))
            .context("NTFS: invalid MFT record size")?
    } else {
        bail!("NTFS: clusters per MFT record is zero");
    };
    if !(256..=65536).contains(&record_size) || !record_size.is_multiple_of(u64::from(bps)) {
        bail!("NTFS: implausible MFT record size {record_size}");
    }
    let mft_abs = offset
        .checked_add(
            mft_lcn
                .checked_mul(cluster_size)
                .context("NTFS: $MFT offset overflow")?,
        )
        .context("NTFS: $MFT absolute offset overflow")?;

    Ok(NtfsGeometry {
        bps,
        spc,
        total_sectors_boot,
        available_sectors,
        total_sectors,
        total_clusters,
        volume_len,
        mft_lcn,
        mftmirr_lcn,
        record_size,
        mft_abs,
        serial,
    })
}

fn bitmap_free_extents(
    bitmap: &[u8],
    total_clusters: u64,
    cluster_size: u64,
    volume_offset: u64,
    volume_len: u64,
) -> Result<(u64, Vec<Extent>)> {
    let mut free_clusters = 0u64;
    let mut extents: Vec<Extent> = Vec::new();
    let mut run: Option<(u64, u64, u64)> = None; // (physical start, first cluster, next cluster)
    for cluster in 0..total_clusters {
        let byte = bitmap
            .get((cluster / 8) as usize)
            .copied()
            .context("NTFS: $Bitmap became shorter than expected")?;
        let used = (byte >> (cluster % 8)) & 1 != 0;
        if !used {
            free_clusters += 1;
            let phys = volume_offset
                .checked_add(cluster.saturating_mul(cluster_size))
                .context("NTFS: cluster offset overflow")?;
            match run {
                Some((start, first, next)) if next == cluster => {
                    run = Some((start, first, cluster + 1));
                }
                Some((start, first, next)) => {
                    push_free(
                        &mut extents,
                        Extent {
                            offset: start,
                            len: (next - first).saturating_mul(cluster_size),
                        },
                    )?;
                    run = Some((phys, cluster, cluster + 1));
                }
                None => run = Some((phys, cluster, cluster + 1)),
            }
        } else if let Some((start, first, next)) = run.take() {
            push_free(
                &mut extents,
                Extent {
                    offset: start,
                    len: (next - first).saturating_mul(cluster_size),
                },
            )?;
        }
    }
    if let Some((start, first, next)) = run.take() {
        push_free(
            &mut extents,
            Extent {
                offset: start,
                len: (next - first).saturating_mul(cluster_size),
            },
        )?;
    }
    for e in &mut extents {
        let end = e.end().min(volume_offset.saturating_add(volume_len));
        e.len = end.saturating_sub(e.offset);
    }
    extents.retain(|e| e.len > 0);
    Ok((free_clusters, crate::util::merge_extents(extents)))
}

fn ntfs_details(
    geom: &NtfsGeometry,
    mft_data_size: u64,
    mft_records: u64,
    bitmap_len: usize,
) -> BTreeMap<String, String> {
    let mut details = BTreeMap::new();
    details.insert("total_sectors".into(), geom.total_sectors.to_string());
    details.insert("mft_lcn".into(), geom.mft_lcn.to_string());
    details.insert("mft_mirror_lcn".into(), geom.mftmirr_lcn.to_string());
    details.insert("mft_record_size".into(), geom.record_size.to_string());
    details.insert("mft_data_size".into(), mft_data_size.to_string());
    details.insert("mft_records".into(), mft_records.to_string());
    details.insert("bitmap_bytes".into(), bitmap_len.to_string());
    details.insert("volume_serial".into(), format!("{:016X}", geom.serial));
    if geom.total_sectors_boot > geom.available_sectors {
        details.insert(
            "warning".into(),
            format!(
                "total_sectors clamped from {} to {}",
                geom.total_sectors_boot, geom.total_sectors
            ),
        );
    }
    details
}

/// Parse an NTFS volume and return filesystem metadata/extents.
pub fn parse(ctx: &VolumeCtx<'_>, boot: &[u8]) -> Result<FsInfo> {
    let geom = parse_geometry(boot, ctx.offset, ctx.max_len)?;
    let ntfs = NtfsCtx {
        source: ctx.source,
        volume_offset: ctx.offset,
        volume_len: geom.volume_len,
        cluster_size: u64::from(geom.bps) * u64::from(geom.spc),
        reads: ctx.reads,
    };

    let mut rec0 = read_vec_at(ctx.source, geom.mft_abs, geom.record_size as usize)
        .context("NTFS: cannot read $MFT record 0")?;
    apply_fixup(&mut rec0)?;
    if rec0.get(0..4) != Some(b"FILE") {
        bail!("NTFS: $MFT record 0 has bad signature");
    }
    let mft_attrs = parse_attrs(&rec0)?;
    let mft_data = pick_data(&mft_attrs).context("NTFS: $MFT has no unnamed $DATA attribute")?;
    let mft_runs = mft_data.runs.clone();
    if mft_runs.is_empty() {
        bail!("NTFS: $MFT $DATA has an empty runlist");
    }
    let mft_data_size = mft_data.data_size;
    let mft_records = mft_data_size / geom.record_size;
    if mft_records <= 6 {
        bail!("NTFS: $MFT contains only {mft_records} records; $Bitmap (record 6) missing");
    }

    // $Bitmap is MFT record number 6 and is authoritative for cluster allocation.
    let bitmap_rec = ntfs
        .read_record(&mft_runs, 6, geom.record_size)
        .context("NTFS: cannot read $Bitmap MFT record")?;
    if bitmap_rec.get(0..4) != Some(b"FILE") {
        bail!("NTFS: $Bitmap record has bad signature");
    }
    if bitmap_rec.get(0x16).copied().unwrap_or(0) & 1 == 0 {
        bail!("NTFS: $Bitmap record is not marked in use");
    }
    let bitmap_attrs = parse_attrs(&bitmap_rec)?;
    let bitmap_attr =
        pick_data(&bitmap_attrs).context("NTFS: $Bitmap has no unnamed $DATA attribute")?;
    let bitmap_data_size = bitmap_attr.data_size;
    let bitmap: Vec<u8> = if let Some(res) = &bitmap_attr.resident {
        res.clone()
    } else {
        if bitmap_data_size > 512 * 1024 * 1024 {
            bail!("NTFS: $Bitmap larger than 512 MiB is not supported");
        }
        // D-283: only the bytes that cover the volume's clusters are used.
        let needed = geom.total_clusters.div_ceil(8);
        ntfs.read_logical(&bitmap_attr.runs, 0, bitmap_data_size.min(needed))?
    };
    let needed_bitmap = geom.total_clusters.div_ceil(8) as usize;
    // D-600: a map that is too short or frees the volume's own metadata says
    // nothing about allocation, but the volume and its $MFT are still there:
    // keep the volume, count no cluster as free, and say why.
    let untrusted = if bitmap.len() < needed_bitmap {
        Some(format!(
            "$Bitmap is too small ({} bytes, {} required)",
            bitmap.len(),
            needed_bitmap
        ))
    } else {
        bitmap_problem(&bitmap, &mft_runs, &bitmap_attr.runs)
            .map(|problem| format!("$Bitmap cannot be trusted: {problem}"))
    };
    let (free_clusters, extents) = if untrusted.is_some() {
        (0, Vec::new())
    } else {
        bitmap_free_extents(
            &bitmap,
            geom.total_clusters,
            ntfs.cluster_size,
            ctx.offset,
            geom.volume_len,
        )?
    };
    let mut details = ntfs_details(&geom, mft_data_size, mft_records, bitmap.len());
    if let Some(why) = &untrusted {
        super::mark_allocation_unknown(&mut details, why);
    }

    // Optional nicety: volume label from $Volume (MFT record 3), attribute 0x60.
    let label = ntfs
        .read_volume_label(&mft_runs, geom.record_size)
        .ok()
        .flatten();

    Ok(FsInfo {
        kind: FsKind::Ntfs,
        offset: ctx.offset,
        length: geom.volume_len,
        bytes_per_sector: geom.bps,
        sectors_per_cluster: geom.spc,
        cluster_size: ntfs.cluster_size,
        data_start: ctx.offset,
        total_clusters: geom.total_clusters,
        free_clusters,
        free_extents: extents,
        partition_index: ctx.partition_index,
        partition_type: ctx.partition_type.clone(),
        label,
        details,
        fat_cache: None,
        boot_at: None,
    })
}

fn u8_at(buf: &[u8], off: usize) -> Result<u8> {
    buf.get(off)
        .copied()
        .with_context(|| format!("NTFS: byte at offset {off} is outside the buffer"))
}

fn u16_at(buf: &[u8], off: usize) -> Result<u16> {
    let b = buf
        .get(off..off + 2)
        .with_context(|| format!("NTFS: u16 at offset {off} is outside the buffer"))?;
    Ok(u16::from_le_bytes(
        b.try_into().context("NTFS: invalid u16")?,
    ))
}

fn u32_at(buf: &[u8], off: usize) -> Result<u32> {
    let b = buf
        .get(off..off + 4)
        .with_context(|| format!("NTFS: u32 at offset {off} is outside the buffer"))?;
    Ok(u32::from_le_bytes(
        b.try_into().context("NTFS: invalid u32")?,
    ))
}

fn u64_at(buf: &[u8], off: usize) -> Result<u64> {
    let b = buf
        .get(off..off + 8)
        .with_context(|| format!("NTFS: u64 at offset {off} is outside the buffer"))?;
    Ok(u64::from_le_bytes(
        b.try_into().context("NTFS: invalid u64")?,
    ))
}

/// Distance between the update-sequence words of a record. D-829: it is 512
/// bytes on every volume; a disk with 4096-byte sectors has eight of them in
/// each sector.
const FIXUP_STRIDE: usize = 512;

/// Put back the words that the update sequence of a record replaced.
fn apply_fixup(rec: &mut [u8]) -> Result<()> {
    if rec.len() < 8 {
        bail!("NTFS: record too short");
    }
    let usa_off = u16_at(rec, 4)? as usize;
    let usa_cnt = u16_at(rec, 6)? as usize;
    let sectors = rec.len() / FIXUP_STRIDE;
    if sectors == 0 || usa_cnt < sectors + 1 {
        bail!("NTFS: invalid update sequence array");
    }
    let usa_end = usa_off
        .checked_add(
            usa_cnt
                .checked_mul(2)
                .context("NTFS: update sequence overflow")?,
        )
        .context("NTFS: update sequence overflow")?;
    if usa_end > rec.len() {
        bail!("NTFS: update sequence array outside record");
    }
    let usn = [
        u8_at(rec, usa_off)?,
        u8_at(rec, usa_off.checked_add(1).context("NTFS: USN overflow")?)?,
    ];
    for i in 0..sectors {
        let end = (i + 1) * FIXUP_STRIDE;
        if end > rec.len() {
            break;
        }
        if rec.get(end - 2..end) != Some(&usn) {
            bail!("NTFS: update sequence mismatch in record");
        }
        let src = usa_off
            .checked_add(2 + i * 2)
            .context("NTFS: update sequence index overflow")?;
        let replacement = [
            u8_at(rec, src)?,
            u8_at(rec, src.checked_add(1).context("NTFS: USN overflow")?)?,
        ];
        let dst = rec
            .get_mut(end - 2..end)
            .context("NTFS: fixup target outside record")?;
        dst.copy_from_slice(&replacement);
    }
    Ok(())
}

fn parse_attrs(rec: &[u8]) -> Result<Vec<DataAttr>> {
    let first_attr = u16_at(rec, 0x14)? as usize;
    if first_attr >= rec.len() {
        bail!("NTFS: attribute offset outside record");
    }
    let mut pos = first_attr;
    let mut out = Vec::new();
    let mut guard = 0;
    while pos.checked_add(8).is_some_and(|end| end <= rec.len()) {
        guard += 1;
        if guard > 4096 {
            bail!("NTFS: attribute loop guard exceeded");
        }
        let type_id = u32_at(rec, pos)?;
        if type_id == 0xFFFF_FFFF {
            break;
        }
        let len = u32_at(rec, pos + 4)? as usize;
        let attr_end = pos
            .checked_add(len)
            .context("NTFS: attribute length overflow")?;
        if len < 0x18 || attr_end > rec.len() {
            bail!("NTFS: invalid attribute length {len}");
        }
        let non_resident = u8_at(rec, pos + 8)?;
        let name_len = u8_at(rec, pos + 9)? as usize;
        if type_id == 0x80 && name_len == 0 {
            if non_resident == 0 {
                let value_len = u32_at(rec, pos + 0x10)? as usize;
                let value_off = u16_at(rec, pos + 0x14)? as usize;
                let value_end = value_off
                    .checked_add(value_len)
                    .context("NTFS: resident $DATA length overflow")?;
                if value_end > len {
                    bail!("NTFS: resident $DATA value outside attribute");
                }
                let value = rec
                    .get(pos + value_off..pos + value_end)
                    .context("NTFS: resident $DATA outside record")?
                    .to_vec();
                out.push(DataAttr {
                    type_id,
                    runs: Vec::new(),
                    data_size: value_len as u64,
                    resident: Some(value),
                });
            } else {
                // D-494: the non-resident header is 0x40 bytes; a shorter
                // attribute would borrow its sizes from the next one.
                if len < NONRESIDENT_HEADER {
                    bail!("NTFS: non-resident attribute shorter than its header");
                }
                let start_vcn = u64_at(rec, pos + 0x10)?;
                let run_off = u16_at(rec, pos + 0x20)? as usize;
                let data_size = u64_at(rec, pos + 0x30)?;
                if run_off >= len {
                    bail!("NTFS: runlist offset outside attribute");
                }
                let run_data = rec
                    .get(pos + run_off..attr_end)
                    .context("NTFS: runlist outside record")?;
                let mut runs = parse_runlist(run_data)?;
                for r in &mut runs {
                    r.vcn = r.vcn.saturating_add(start_vcn);
                }
                out.push(DataAttr {
                    type_id,
                    runs,
                    data_size,
                    resident: None,
                });
            }
        }
        // Volume label lives in a resident attribute 0x60 (handled separately).
        if type_id == 0x60 && non_resident == 0 {
            let value_len = u32_at(rec, pos + 0x10)? as usize;
            let value_off = u16_at(rec, pos + 0x14)? as usize;
            let value_end = value_off
                .checked_add(value_len)
                .context("NTFS: volume label length overflow")?;
            if value_end <= len {
                let value = rec
                    .get(pos + value_off..pos + value_end)
                    .context("NTFS: volume label outside record")?
                    .to_vec();
                out.push(DataAttr {
                    type_id,
                    runs: Vec::new(),
                    data_size: value_len as u64,
                    resident: Some(value),
                });
            }
        }
        pos = attr_end;
    }
    Ok(out)
}

/// Pick the (first) unnamed $DATA attribute. Multiple extents are not merged here;
/// small/forensic images normally keep $MFT in a single attribute.
///
/// D-214 (Low 11): only the extent that starts at VCN 0 qualifies. A later
/// extent read on its own would be zero-filled up to its first run.
fn pick_data(attrs: &[DataAttr]) -> Option<&DataAttr> {
    attrs.iter().find(|a| {
        a.type_id == 0x80
            && (a.data_size > 0 || !a.runs.is_empty())
            && a.runs.first().is_none_or(|run| run.vcn == 0)
    })
}

/// Bounded runlist parser entry point for regression/property tests.
#[doc(hidden)]
pub fn parse_runlist_public(data: &[u8]) -> Result<Vec<(u64, Option<u64>, u64)>> {
    parse_runlist(data).map(|runs| {
        runs.into_iter()
            .map(|run| (run.vcn, run.lcn, run.clusters))
            .collect()
    })
}

fn parse_runlist(data: &[u8]) -> Result<Vec<Run>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut vcn = 0u64;
    let mut lcn = 0i64;
    while pos < data.len() {
        let Some(&header) = data.get(pos) else {
            break;
        };
        pos += 1;
        if header == 0 {
            break;
        }
        let len_bytes = (header & 0x0F) as usize;
        let off_bytes = (header >> 4) as usize;
        if len_bytes == 0 || len_bytes > 8 || off_bytes > 8 {
            bail!("NTFS: invalid runlist header 0x{header:02x}");
        }
        let end = pos
            .checked_add(len_bytes + off_bytes)
            .context("NTFS: runlist entry overflow")?;
        if end > data.len() {
            bail!("NTFS: truncated runlist");
        }
        let clusters = read_uint_le(
            data.get(pos..pos + len_bytes)
                .context("NTFS: truncated run length")?,
        );
        pos += len_bytes;
        if clusters == 0 {
            bail!("NTFS: zero-length run");
        }
        let physical = if off_bytes == 0 {
            None
        } else {
            let delta = read_int_le(
                data.get(pos..pos + off_bytes)
                    .context("NTFS: truncated run offset")?,
            );
            pos += off_bytes;
            lcn = lcn
                .checked_add(delta)
                .context("NTFS: runlist LCN overflow")?;
            if lcn < 0 {
                bail!("NTFS: negative runlist LCN");
            }
            Some(lcn as u64)
        };
        out.push(Run {
            vcn,
            lcn: physical,
            clusters,
        });
        vcn = vcn
            .checked_add(clusters)
            .context("NTFS: runlist VCN overflow")?;
    }
    Ok(out)
}

fn read_uint_le(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for (i, &byte) in b.iter().enumerate() {
        v |= u64::from(byte) << (i * 8);
    }
    v
}

fn read_int_le(b: &[u8]) -> i64 {
    let raw = read_uint_le(b);
    let bits = (b.len() * 8) as u32;
    if bits == 64 {
        raw as i64
    } else {
        let shift = 64 - bits;
        ((raw << shift) as i64) >> shift
    }
}

/// D-601: bytes of a metadata stream read between two polls of the stop.
const READ_SLICE: u64 = 4 << 20;

/// D-601: the error of a metadata read cut short by the deadline or an
/// interrupt, which the pass reports as its stop, not as damage.
pub(crate) const STOPPED_READ: &str =
    "NTFS: metadata read stopped by the time budget or an interrupt";

impl NtfsCtx<'_> {
    fn read_logical(&self, runs: &[Run], byte_off: u64, len: u64) -> Result<Vec<u8>> {
        if len > 512 * 1024 * 1024 {
            bail!("NTFS: logical read larger than 512 MiB is not supported");
        }
        self.reads.check_read("NTFS: a metadata stream read", len)?;
        let end = byte_off
            .checked_add(len)
            .context("NTFS: logical read overflow")?;
        // D-283: refuse a read the runlist cannot cover before holding its
        // buffer, and allocate it fallibly.
        let covered = runs
            .iter()
            .filter_map(|run| {
                run.vcn
                    .checked_add(run.clusters)?
                    .checked_mul(self.cluster_size)
            })
            .max()
            .unwrap_or(0);
        if covered < end {
            bail!(
                "NTFS: runlist does not cover requested range ({} of {len} bytes)",
                covered.saturating_sub(byte_off).min(len)
            );
        }
        let mut out: Vec<u8> = Vec::new();
        out.try_reserve_exact(usize::try_from(len).unwrap_or(usize::MAX))
            .context("NTFS: cannot allocate a metadata read")?;
        let mut cur = byte_off;
        for run in runs {
            let run_start = run
                .vcn
                .checked_mul(self.cluster_size)
                .context("NTFS: run start overflow")?;
            let run_end = run_start
                .checked_add(
                    run.clusters
                        .checked_mul(self.cluster_size)
                        .context("NTFS: run length overflow")?,
                )
                .context("NTFS: run end overflow")?;
            if run_end <= cur {
                continue;
            }
            if run_start > cur {
                let gap = (run_start.min(end) - cur) as usize;
                out.resize(out.len().saturating_add(gap), 0);
                cur += gap as u64;
                if cur >= end {
                    break;
                }
            }
            let within = cur - run_start;
            let take = (run_end - cur).min(end - cur);
            if take == 0 {
                continue;
            }
            match run.lcn {
                Some(lcn) => {
                    let phys = self
                        .volume_offset
                        .checked_add(
                            lcn.checked_mul(self.cluster_size)
                                .context("NTFS: run physical offset overflow")?,
                        )
                        .and_then(|v| v.checked_add(within))
                        .context("NTFS: run physical offset overflow")?;
                    let phys_end = phys.checked_add(take).context("NTFS: run read overflow")?;
                    if phys_end > self.volume_offset.saturating_add(self.volume_len) {
                        bail!("NTFS: run points outside the volume");
                    }
                    // D-601: a long stream (`$Bitmap`, `$LogFile`, the USN
                    // journal) is read in slices, and the pass's deadline and
                    // interrupt are polled between them, so one read no longer
                    // outlasts `--time-budget` or Ctrl-C by its whole length.
                    let mut at = phys;
                    let mut left = take;
                    while left > 0 {
                        if self.reads.stop.reached() {
                            bail!("{STOPPED_READ}");
                        }
                        let n = left.min(READ_SLICE);
                        let len = usize::try_from(n).unwrap_or(usize::MAX);
                        let Some(bytes) = read_or_unreadable(self.source, self.reads, at, len)?
                        else {
                            bail!("NTFS: unreadable metadata range at byte {at}");
                        };
                        out.extend_from_slice(&bytes);
                        at = at.saturating_add(n);
                        left -= n;
                    }
                }
                None => out.resize(out.len().saturating_add(take as usize), 0),
            }
            cur += take;
            if cur >= end {
                break;
            }
        }
        if (out.len() as u64) < len {
            bail!(
                "NTFS: runlist does not cover requested range ({} of {} bytes)",
                out.len(),
                len
            );
        }
        out.truncate(len as usize);
        Ok(out)
    }

    fn read_record(&self, mft_runs: &[Run], record_no: u64, record_size: u64) -> Result<Vec<u8>> {
        let mut rec = self.read_record_raw(mft_runs, record_no, record_size)?;
        apply_fixup(&mut rec)?;
        Ok(rec)
    }

    fn read_record_raw(
        &self,
        mft_runs: &[Run],
        record_no: u64,
        record_size: u64,
    ) -> Result<Vec<u8>> {
        let byte_off = record_no
            .checked_mul(record_size)
            .context("NTFS: MFT record offset overflow")?;
        self.read_logical(mft_runs, byte_off, record_size)
    }

    /// Physical image offset of one `$MFT` byte, following the runlist.
    ///
    /// Returns `None` for a sparse run or a byte outside every run.  Record
    /// provenance must use this mapping; the record index alone is not a
    /// physical offset (H-35).
    fn record_physical(&self, mft_runs: &[Run], byte_off: u64) -> Option<u64> {
        for run in mft_runs {
            let run_start = run.vcn.checked_mul(self.cluster_size)?;
            let run_bytes = run.clusters.checked_mul(self.cluster_size)?;
            let run_end = run_start.checked_add(run_bytes)?;
            if byte_off < run_start || byte_off >= run_end {
                continue;
            }
            let lcn = run.lcn?;
            let within = byte_off.checked_sub(run_start)?;
            return self
                .volume_offset
                .checked_add(lcn.checked_mul(self.cluster_size)?)?
                .checked_add(within);
        }
        None
    }

    fn read_volume_label(&self, mft_runs: &[Run], record_size: u64) -> Result<Option<String>> {
        let rec = self.read_record(mft_runs, 3, record_size)?;
        if rec.get(0..4) != Some(b"FILE") {
            return Ok(None);
        }
        let attrs = parse_attrs(&rec)?;
        for a in attrs {
            if let Some(data) = a.resident {
                if data.len() >= 2 && data.len() % 2 == 0 {
                    let units: Vec<u16> = data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes(*c))
                        .take_while(|&c| c != 0)
                        .collect();
                    let s = String::from_utf16_lossy(&units);
                    if !s.is_empty() && s.chars().all(|c| !c.is_control()) {
                        return Ok(Some(s));
                    }
                }
            }
        }
        Ok(None)
    }
}

/// An attribute as needed by deleted-record recovery.
#[derive(Debug, Clone)]
struct DeletedAttr {
    type_id: u32,
    name: Option<String>,
    flags: u16,
    non_resident: bool,
    resident: Option<Vec<u8>>,
    runs: Vec<Run>,
    data_size: u64,
    initialized_size: u64,
    /// Bytes that the clusters of the first extent take (zero for a resident
    /// attribute).
    allocated_size: u64,
    /// The starting VCN of this extent (offset 0x10; zero for a resident one).
    start_vcn: u64,
}

fn parse_deleted_attrs(rec: &[u8], limits: &MetadataLimits) -> Result<Vec<DeletedAttr>> {
    let first = u16_at(rec, 0x14)? as usize;
    if first >= rec.len() {
        bail!("NTFS: attribute offset outside record");
    }
    let mut pos = first;
    let mut out = Vec::new();
    let mut guard = 0usize;
    while pos.checked_add(8).is_some_and(|end| end <= rec.len()) {
        guard = guard.saturating_add(1);
        if guard > 4096 || out.len() >= 512 {
            break;
        }
        let type_id = u32_at(rec, pos)?;
        if type_id == 0xFFFF_FFFF {
            break;
        }
        let len = u32_at(rec, pos.saturating_add(4))? as usize;
        let attr_end = pos.checked_add(len).context("NTFS: attribute overflow")?;
        if len < 0x18 || attr_end > rec.len() {
            bail!("NTFS: invalid attribute length {len}");
        }
        let non_resident = u8_at(rec, pos.saturating_add(8))? != 0;
        let name_len = u8_at(rec, pos.saturating_add(9))? as usize;
        let name_off = u16_at(rec, pos.saturating_add(0x0A))? as usize;
        let flags = u16_at(rec, pos.saturating_add(0x0C))?;
        let name = if name_len == 0 {
            None
        } else {
            let bytes = name_len.saturating_mul(2);
            let start = pos
                .checked_add(name_off)
                .context("NTFS: name offset overflow")?;
            let end = start
                .checked_add(bytes)
                .context("NTFS: name end overflow")?;
            if end > attr_end {
                bail!("NTFS: attribute name outside attribute");
            }
            let units: Vec<u16> = rec
                .get(start..end)
                .context("NTFS: attribute name outside record")?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            sanitize_name(&String::from_utf16_lossy(&units), limits.max_name_bytes)
        };

        let mut allocated_size = 0;
        let (resident, runs, data_size, initialized_size, start_vcn) = if non_resident {
            // D-494: every field below lies inside the 0x40-byte header.
            if len < NONRESIDENT_HEADER {
                bail!("NTFS: non-resident attribute shorter than its header");
            }
            allocated_size = u64_at(rec, pos.saturating_add(0x28))?;
            let data_size = u64_at(rec, pos.saturating_add(0x30))?;
            let initialized_size = u64_at(rec, pos.saturating_add(0x38))?;
            let run_off = u16_at(rec, pos.saturating_add(0x20))? as usize;
            let start = pos
                .checked_add(run_off)
                .context("NTFS: runlist offset overflow")?;
            if start > attr_end {
                bail!("NTFS: runlist offset outside attribute");
            }
            let mut runs = parse_runlist(rec.get(start..attr_end).unwrap_or(&[]))?;
            if runs.len() > limits.max_runlist_entries {
                bail!("NTFS: runlist exceeds bound");
            }
            let start_vcn = u64_at(rec, pos.saturating_add(0x10))?;
            for r in &mut runs {
                r.vcn = r.vcn.saturating_add(start_vcn);
            }
            (None, runs, data_size, initialized_size, start_vcn)
        } else {
            let value_len = u32_at(rec, pos.saturating_add(0x10))? as usize;
            let value_off = u16_at(rec, pos.saturating_add(0x14))? as usize;
            let start = pos
                .checked_add(value_off)
                .context("NTFS: resident value offset overflow")?;
            let end = start
                .checked_add(value_len)
                .context("NTFS: resident value end overflow")?;
            if end > attr_end {
                bail!("NTFS: resident value outside attribute");
            }
            let bytes = rec
                .get(start..end)
                .context("NTFS: resident value outside record")?
                .to_vec();
            (
                Some(bytes),
                Vec::new(),
                value_len as u64,
                value_len as u64,
                0,
            )
        };
        out.push(DeletedAttr {
            type_id,
            name,
            flags,
            non_resident,
            resident,
            runs,
            data_size,
            initialized_size,
            allocated_size,
            start_vcn,
        });
        pos = attr_end;
    }
    Ok(out)
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days.saturating_add(719_468);
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era.saturating_mul(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_000) / 365;
    let year = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    (year, month, day)
}

fn filetime_iso(raw: u64) -> Option<String> {
    if raw == 0 || raw == u64::MAX {
        return None;
    }
    let unix = (raw / 10_000_000) as i64 - 11_644_473_600;
    if unix < 0 {
        return None;
    }
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    ))
}

fn read_volume_bitmap(
    ntfs: &NtfsCtx<'_>,
    mft_runs: &[Run],
    geom: &NtfsGeometry,
    limits: &MetadataLimits,
) -> Result<Option<Vec<u8>>> {
    let rec = ntfs.read_record(mft_runs, 6, geom.record_size)?;
    if rec.get(0..4) != Some(b"FILE") {
        return Ok(None);
    }
    let Ok(attrs) = parse_deleted_attrs(&rec, limits) else {
        return Ok(None);
    };
    let Some(attr) = attrs
        .iter()
        .find(|a| a.type_id == 0xB0 || a.type_id == 0x80)
    else {
        return Ok(None);
    };
    let Ok(needed) = usize::try_from(geom.total_clusters.div_ceil(8)) else {
        return Ok(None);
    };
    if needed as u64 > limits.max_bitmap_bytes {
        return Ok(None);
    }
    let bitmap = match &attr.resident {
        Some(bytes) => bytes.get(..needed).map(<[u8]>::to_vec),
        None => Some(ntfs.read_logical(&attr.runs, 0, needed as u64)?),
    };
    // D-492: a map that marks the volume's own metadata free is no map; the
    // allocation state is then unknown, as for an unreadable one.
    Ok(bitmap.filter(|bitmap| bitmap_problem(bitmap, mft_runs, &attr.runs).is_none()))
}

/// D-492: why `$Bitmap` cannot describe this volume, or `None` when it marks
/// the clusters every NTFS volume uses as in use: the boot sector (cluster
/// 0), the first cluster of `$MFT` and the first cluster of each of
/// `$Bitmap`'s own runs. A zeroed or foreign map fails at once, and treating
/// it as valid would make allocated space look free.
fn bitmap_problem(bitmap: &[u8], mft_runs: &[Run], bitmap_runs: &[Run]) -> Option<String> {
    if !bitmap_used(bitmap, 0) {
        return Some("the boot sector cluster is marked free".into());
    }
    let first_mft = mft_runs.iter().find_map(|run| run.lcn);
    if let Some(lcn) = first_mft.filter(|&lcn| !bitmap_used(bitmap, lcn)) {
        return Some(format!("the first $MFT cluster {lcn} is marked free"));
    }
    bitmap_runs
        .iter()
        .filter_map(|run| run.lcn)
        .find(|&lcn| !bitmap_used(bitmap, lcn))
        .map(|lcn| format!("its own cluster {lcn} is marked free"))
}

/// Resolve `$Bitmap` for a metadata scan, honouring `--on-read-error`.
///
/// `None` means the allocation state is unknown (unreadable or structurally
/// absent), never an empty bitmap that claims every cluster is free (H-43).
fn bitmap_for_scan(
    ctx: &VolumeCtx<'_>,
    ntfs: &NtfsCtx<'_>,
    mft_runs: &[Run],
    geom: &NtfsGeometry,
    limits: &MetadataLimits,
) -> Result<Option<Vec<u8>>> {
    match read_volume_bitmap(ntfs, mft_runs, geom, limits) {
        Ok(bitmap) => Ok(bitmap),
        Err(err) if ctx.reads.on_read_error == OnReadError::Abort => Err(err),
        Err(_) => Ok(None),
    }
}

fn bitmap_used(bitmap: &[u8], lcn: u64) -> bool {
    let Some(index) = lcn.checked_div(8).and_then(|v| usize::try_from(v).ok()) else {
        return false;
    };
    bitmap
        .get(index)
        .is_some_and(|byte| (byte >> (lcn % 8)) & 1 != 0)
}

/// D-209: how many of the `count` clusters from `lcn` the bitmap marks used.
fn bitmap_used_count(bitmap: &[u8], lcn: u64, count: u64) -> u64 {
    // D-607: a byte at a time, not a cluster at a time.
    super::count_set_bits(bitmap, lcn, count)
}

/// A record's current sequence number and whether it is in use.
#[derive(Clone, Copy)]
struct SeqState {
    seq: u16,
    in_use: bool,
}

/// The sequence number a record had before it was freed.
///
/// Freeing a record increments its sequence number, skipping zero (checked
/// with ntfs-3g, which does so in `ntfs_mft_record_free`), so a reference made
/// while the record was live is one behind the freed record.
fn previous_sequence(seq: u16) -> u16 {
    match seq {
        0 => 0,
        1 => u16::MAX,
        n => n.saturating_sub(1),
    }
}

/// Does a reference carrying `reference` still name the record in `current`?
/// A zero sequence in the reference means none was recorded.
fn reference_names(reference: u16, current: SeqState) -> bool {
    reference == 0
        || reference == current.seq
        || (!current.in_use && reference == previous_sequence(current.seq))
}

struct NtfsRecordMetaCtx<'a> {
    attrs: &'a [DeletedAttr],
    data: &'a DeletedAttr,
    geom: &'a NtfsGeometry,
    limits: &'a MetadataLimits,
    count: u64,
    /// The parent record's current state named by `$FILE_NAME`; `None` when
    /// that record could not be read, in which case nothing is claimed.
    parent: Option<SeqState>,
}

struct NtfsRecordMeta {
    name: Option<String>,
    mtime: Option<String>,
    notes: Vec<String>,
    unsupported: bool,
}

fn ntfs_record_meta(ctx: &NtfsRecordMetaCtx<'_>) -> NtfsRecordMeta {
    let mut notes: Vec<String> = Vec::new();
    let mut unsupported = ctx.attrs.iter().any(|a| {
        a.type_id == 0x20 || (a.flags & 0x0001) != 0 || (a.flags & 0x4000) != 0 || a.start_vcn > 0
    });
    if unsupported {
        notes.push("unsupported_mft_feature".to_string());
    }
    if (ctx.data.flags & 0x8000) != 0 {
        notes.push("sparse_attribute".to_string());
    }
    if ctx.data.initialized_size < ctx.data.data_size {
        notes.push("uninitialized_tail".to_string());
    }

    let std_info = ctx
        .attrs
        .iter()
        .find(|a| a.type_id == 0x10 && !a.non_resident);
    let mtime = std_info
        .and_then(|a| a.resident.as_ref())
        .and_then(|v| u64_at(v, 0x08).ok())
        .and_then(filetime_iso);
    let file_name = ctx
        .attrs
        .iter()
        .find(|a| a.type_id == 0x30 && !a.non_resident);
    let name = file_name.and_then(|a| {
        let value = a.resident.as_ref()?;
        let len = usize::from(u8_at(value, 0x40).ok()?);
        let units: Vec<u16> = value
            .get(0x42..)?
            .as_chunks::<2>()
            .0
            .iter()
            .take(len)
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        sanitize_name(&String::from_utf16_lossy(&units), ctx.limits.max_name_bytes)
    });
    if let Some(parent) = file_name
        .and_then(|a| a.resident.as_ref())
        .and_then(|v| u64_at(v, 0).ok())
    {
        let parent_seq = (parent >> 48) as u16;
        let parent_no = parent & 0x0000_FFFF_FFFF_FFFF;
        let mismatch = ctx
            .parent
            .is_some_and(|current| !reference_names(parent_seq, current));
        if mismatch {
            notes.push("parent_sequence_mismatch".to_string());
            unsupported = true;
        }
        if parent_no >= ctx.count && parent_no != 0 {
            notes.push("parent_out_of_range".to_string());
            unsupported = true;
        }
    }

    // D-836: a resident value lies inside the record and has no run list,
    // so the runs are compared with the size only for a non-resident value.
    let covered: u64 = if !ctx.data.non_resident {
        ctx.data.data_size
    } else {
        ctx.data.runs.iter().fold(0u64, |acc, run| {
            let offset = run.vcn.saturating_mul(ctx.ntfs_cluster_size());
            if offset >= ctx.data.data_size {
                return acc;
            }
            let length = run
                .clusters
                .saturating_mul(ctx.ntfs_cluster_size())
                .min(ctx.data.data_size.saturating_sub(offset));
            acc.saturating_add(length)
        })
    };
    if covered < ctx.data.data_size {
        notes.push("runlist_short".to_string());
        if ctx.data.initialized_size >= ctx.data.data_size {
            unsupported = true;
        }
    }
    NtfsRecordMeta {
        name,
        mtime,
        notes,
        unsupported,
    }
}

impl NtfsRecordMetaCtx<'_> {
    fn ntfs_cluster_size(&self) -> u64 {
        u64::from(self.geom.bps) * u64::from(self.geom.spc)
    }
}

fn ntfs_resident_entry(
    limits: &MetadataLimits,
    bytes: &[u8],
    unsupported: bool,
    mut entry: DeletedEntry,
) -> Option<DeletedEntry> {
    if !FileType::head_is_known(bytes) && !unsupported {
        return None;
    }
    // D-151: a resident value is bounded by the record, but the cap applies
    // here too, so no path drops a file without saying so.
    let cap = usize::try_from(limits.max_entry_bytes).unwrap_or(usize::MAX);
    let kept = bytes.get(..cap.min(bytes.len())).unwrap_or(bytes);
    if kept.len() < bytes.len() {
        entry.notes.push("truncated_by_limits".to_string());
        entry.clipped_from = Some(bytes.len() as u64);
    }
    entry.pieces.push(MetadataPiece {
        kind: MetadataPieceKind::Resident,
        physical_start: None,
        volume_offset: 0,
        length: kept.len() as u64,
        resident_bytes: Some(kept.to_vec()),
    });
    Some(entry)
}

struct NtfsRunSpecCtx<'a, 'b> {
    ctx: &'a VolumeCtx<'b>,
    ntfs: &'a NtfsCtx<'b>,
    geom: &'a NtfsGeometry,
    bitmap: Option<&'a [u8]>,
    limits: &'a MetadataLimits,
    volume_end: u64,
    /// D-605: most pieces this entry may hold.
    pieces_left: u64,
}

fn ntfs_nonresident_pieces(
    spec: &NtfsRunSpecCtx<'_, '_>,
    data: &DeletedAttr,
    entry: &mut DeletedEntry,
) -> Result<(Vec<u8>, bool)> {
    let mut total = 0u64;
    let mut head: Vec<u8> = Vec::new();
    let mut head_unreadable = false;
    let mut bad_run = false;
    let mut clipped = false;
    // D-284: the pieces are written one after another, so the runs must
    // cover the file from VCN 0 without a gap. An extent that starts later
    // (its base record's runs are missing) would shift every byte.
    let mut next_vcn = 0u64;
    let mut not_from_start = false;
    if spec.bitmap.is_none() {
        entry.allocation_unknown = true;
        entry.notes.push("allocation_state_unknown".to_string());
    }
    for run in &data.runs {
        // D-490: a VCN whose byte offset overflows is a malformed runlist of
        // this one record; it must not abort the whole volume's scan.
        let Some(offset) = run.vcn.checked_mul(spec.ntfs.cluster_size) else {
            bad_run = true;
            break;
        };
        if offset >= data.data_size {
            break;
        }
        if run.vcn != next_vcn {
            not_from_start = true;
            break;
        }
        next_vcn = run.vcn.saturating_add(run.clusters);
        let raw_len = run.clusters.saturating_mul(spec.ntfs.cluster_size);
        let declared = raw_len.min(data.data_size.saturating_sub(offset));
        if declared == 0 {
            continue;
        }
        // D-605: the pieces kept by one scan are bounded as a whole; the
        // entry keeps the prefix that fits, as at the per-entry byte cap.
        if entry.pieces.len() as u64 >= spec.pieces_left {
            clipped = true;
            break;
        }
        // D-151: keep the prefix the per-entry cap allows. The file used to be
        // dropped whole, with nothing but an anonymous counter to show for it.
        let length = declared.min(spec.limits.max_entry_bytes.saturating_sub(total));
        if length == 0 {
            clipped = true;
            break;
        }
        clipped |= length < declared;
        total = total.saturating_add(length);
        match run.lcn {
            Some(lcn) => {
                if lcn >= spec.geom.total_clusters {
                    bad_run = true;
                    break;
                }
                let Some(phys) = lcn
                    .checked_mul(spec.ntfs.cluster_size)
                    .and_then(|bytes| spec.ctx.offset.checked_add(bytes))
                else {
                    bad_run = true;
                    break;
                };
                if phys.saturating_add(length) > spec.volume_end {
                    bad_run = true;
                    break;
                }
                if let Some(bitmap) = spec.bitmap {
                    // D-209 (Low 4): count every reused cluster of the part
                    // kept, not one for the run's first cluster.
                    let clusters = length.div_ceil(spec.ntfs.cluster_size.max(1));
                    entry.overwritten_clusters = entry
                        .overwritten_clusters
                        .saturating_add(bitmap_used_count(bitmap, lcn, clusters));
                }
                if head.is_empty() && !head_unreadable {
                    let want = usize::try_from(length.min(512)).unwrap_or(512);
                    match spec.ctx.read_or_unreadable(phys, want) {
                        Ok(Some(bytes)) => head = bytes,
                        Ok(None) => head_unreadable = true,
                        Err(err) => return Err(err),
                    }
                }
                entry.pieces.push(MetadataPiece {
                    kind: MetadataPieceKind::Physical,
                    physical_start: Some(phys),
                    volume_offset: offset,
                    length,
                    resident_bytes: None,
                });
            }
            None => {
                entry.pieces.push(MetadataPiece {
                    kind: MetadataPieceKind::Sparse,
                    physical_start: None,
                    volume_offset: offset,
                    length,
                    resident_bytes: None,
                });
            }
        }
        if clipped {
            break;
        }
    }
    if clipped && !bad_run {
        entry.notes.push("truncated_by_limits".to_string());
        entry.clipped_from = Some(data.data_size);
    }
    if bad_run {
        entry.notes.push("runlist_out_of_bounds".to_string());
        entry.unsupported = true;
        entry.pieces.clear();
    } else if not_from_start {
        entry
            .notes
            .push("runlist_not_contiguous_from_start".to_string());
        entry.unsupported = true;
        entry.pieces.clear();
    }
    if entry.overwritten_clusters > 0 {
        entry.notes.push("bitmap_cluster_allocated".to_string());
    }
    if head_unreadable {
        entry.notes.push("metadata_head_unreadable".to_string());
    }
    Ok((head, head_unreadable))
}

/// Everything the per-record deleted-entry builder needs.
struct MftScan<'a, 'b> {
    ctx: &'a VolumeCtx<'b>,
    ntfs: NtfsCtx<'b>,
    geom: NtfsGeometry,
    mft_runs: Vec<Run>,
    bitmap: Option<Vec<u8>>,
    limits: &'a MetadataLimits,
    volume_end: u64,
    total_records: u64,
    /// Current sequence number of parent records already looked up.
    parents: std::cell::RefCell<BTreeMap<u64, Option<SeqState>>>,
    /// `metadata_source` of the entries this scan builds.
    source_name: &'static str,
    /// Also build entries for records in use (a snapshot's `$MFT`, D-153).
    include_in_use: bool,
    /// D-252: bytes `$ATTRIBUTE_LIST` resolution may still read. It shares
    /// `max_mft_scan_bytes`, so extension records cannot multiply the I/O
    /// of one scan.
    extra_reads: std::cell::Cell<u64>,
    /// D-605: pieces the entries this scan keeps may still hold, from
    /// `max_work_bytes` (itself within `--max-memory`); shared with the
    /// snapshot scans of the history pass.
    pieces_left: std::cell::Cell<u64>,
}

/// D-703: what `pieces` cost against the piece budget, in pieces: one each,
/// plus the inline bytes of a resident piece counted in piece sizes, since
/// a resident value (up to the record size) is held as well.
fn piece_units(pieces: &[MetadataPiece]) -> u64 {
    pieces.iter().fold(0u64, |sum, piece| {
        let inline = piece
            .resident_bytes
            .as_ref()
            .map_or(0, |bytes| (bytes.len() as u64).div_ceil(PIECE_COST));
        sum.saturating_add(1).saturating_add(inline)
    })
}

impl MftScan<'_, '_> {
    /// D-252: take `bytes` from the extension-read budget.
    fn charge_extra(&self, bytes: u64) -> Option<()> {
        let left = self.extra_reads.get().checked_sub(bytes)?;
        self.extra_reads.set(left);
        Some(())
    }
}

impl MftScan<'_, '_> {
    /// Current sequence number and in-use state of record `number`, if it is
    /// a readable `FILE` record.
    fn record_sequence(&self, number: u64) -> Option<SeqState> {
        if let Some(known) = self.parents.borrow().get(&number) {
            return *known;
        }
        let found = (number < self.total_records)
            .then(|| {
                self.ntfs
                    .read_record_raw(&self.mft_runs, number, self.geom.record_size)
                    .ok()
            })
            .flatten()
            .filter(|rec| rec.get(0..4) == Some(b"FILE".as_slice()))
            .and_then(|rec| {
                Some(SeqState {
                    seq: u16_at(&rec, 0x10).ok()?,
                    in_use: u16_at(&rec, 0x16).ok()? & 1 != 0,
                })
            });
        self.parents.borrow_mut().insert(number, found);
        found
    }
}

/// What one `$MFT` slot turned out to be.
enum RecordOutcome {
    /// Not a deleted file record (unused, in use, no `$DATA`, not recoverable).
    Nothing,
    /// A record that looked real but could not be read or fixed up.
    Damaged,
    /// A deleted record worth reporting.
    Entry(Box<DeletedEntry>),
}

/// Limit on the extension records one `$ATTRIBUTE_LIST` may pull in.
const MAX_EXTENSION_RECORDS: usize = 32;

/// Length of a non-resident attribute header up to its runlist offset field
/// group: `start_vcn` (0x10) to `initialized_size` (0x38..0x40).
const NONRESIDENT_HEADER: usize = 0x40;

/// One entry of an `$ATTRIBUTE_LIST`.
struct ListEntry {
    type_id: u32,
    named: bool,
    record: u64,
}

fn parse_attribute_list(bytes: &[u8]) -> Option<Vec<ListEntry>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos.checked_add(0x1A).is_some_and(|end| end <= bytes.len()) {
        let len = usize::from(u16_at(bytes, pos + 4).ok()?);
        if len < 0x1A || pos.checked_add(len)? > bytes.len() || out.len() >= 4096 {
            return None;
        }
        out.push(ListEntry {
            type_id: u32_at(bytes, pos).ok()?,
            named: u8_at(bytes, pos + 6).ok()? != 0,
            record: u64_at(bytes, pos + 0x10).ok()? & 0x0000_FFFF_FFFF_FFFF,
        });
        pos += len;
    }
    (pos == bytes.len() && !out.is_empty()).then_some(out)
}

/// Resolve a record's `$ATTRIBUTE_LIST`: read the extension records it names,
/// check each really belongs to this base record, and merge the `$DATA`
/// extents by starting VCN. Returns the merged attributes and a stable note,
/// or the original attributes with an "unresolved" note when anything about
/// the list is inconsistent (the record then stays unsupported).
fn resolve_attribute_list(
    scan: &MftScan<'_, '_>,
    base: (u64, u16),
    attrs: Vec<DeletedAttr>,
) -> (Vec<DeletedAttr>, &'static str) {
    const UNRESOLVED: &str = "attribute_list_unresolved";
    let merged = (|| {
        let list = attrs.iter().find(|a| a.type_id == 0x20)?;
        let bytes = match &list.resident {
            Some(bytes) => bytes.clone(),
            None if list.data_size <= 1024 * 1024 => {
                scan.charge_extra(list.data_size)?;
                scan.ntfs.read_logical(&list.runs, 0, list.data_size).ok()?
            }
            None => return None,
        };
        let entries = parse_attribute_list(&bytes)?;
        let mut extensions: Vec<u64> = entries
            .iter()
            .filter(|e| matches!(e.type_id, 0x10 | 0x30 | 0x80) && !(e.type_id == 0x80 && e.named))
            .map(|e| e.record)
            .filter(|record| *record != base.0)
            .collect();
        extensions.sort_unstable();
        extensions.dedup();
        if extensions.len() > MAX_EXTENSION_RECORDS {
            return None;
        }
        let mut from_extensions: Vec<DeletedAttr> = Vec::new();
        for record in extensions {
            if record >= scan.total_records || scan.ctx.reads.stop.reached() {
                return None;
            }
            scan.charge_extra(scan.geom.record_size)?;
            let rec = scan
                .ntfs
                .read_record(&scan.mft_runs, record, scan.geom.record_size)
                .ok()?;
            if rec.get(0..4) != Some(b"FILE") {
                return None;
            }
            // The extension record must name this record as its base.
            let owner = u64_at(&rec, 0x20).ok()?;
            let owner_seq = u16::try_from(owner >> 48).ok()?;
            let freed_base = SeqState {
                seq: base.1,
                in_use: false,
            };
            if owner & 0x0000_FFFF_FFFF_FFFF != base.0 || !reference_names(owner_seq, freed_base) {
                return None;
            }
            for attr in parse_deleted_attrs(&rec, scan.limits).ok()? {
                if matches!(attr.type_id, 0x10 | 0x30 | 0x80) {
                    from_extensions.push(attr);
                }
            }
        }
        let base_attrs: Vec<DeletedAttr> = attrs
            .iter()
            .filter(|a| a.type_id != 0x20)
            .cloned()
            .collect();
        merge_data_extents(base_attrs, from_extensions, scan.limits)
    })();
    match merged {
        Some(merged) => (merged, "attribute_list_resolved"),
        None => (attrs, UNRESOLVED),
    }
}

/// Merge the unnamed non-resident `$DATA` extents of one file by starting VCN.
/// The first extent carries the sizes; the extents must be VCN-contiguous.
/// Every other base attribute is kept, so compressed/encrypted flags on them
/// still mark the record unsupported; an extension's `$STANDARD_INFORMATION`
/// or `$FILE_NAME` is added only when the base record has none.
fn merge_data_extents(
    base: Vec<DeletedAttr>,
    extensions: Vec<DeletedAttr>,
    limits: &MetadataLimits,
) -> Option<Vec<DeletedAttr>> {
    let is_data = |a: &DeletedAttr| a.type_id == 0x80 && a.name.is_none();
    let (mut data, mut rest): (Vec<DeletedAttr>, Vec<DeletedAttr>) =
        base.into_iter().partition(is_data);
    for attr in extensions {
        if is_data(&attr) {
            data.push(attr);
        } else if !rest.iter().any(|a| a.type_id == attr.type_id) {
            rest.push(attr);
        }
    }
    if data.is_empty() || data.iter().any(|a| !a.non_resident) {
        return None;
    }
    data.sort_by_key(|a| a.start_vcn);
    let mut merged = data.first()?.clone();
    if merged.start_vcn != 0 {
        return None;
    }
    let end_vcn = |a: &DeletedAttr, floor: u64| {
        a.runs
            .last()
            .map_or(floor, |run| run.vcn.saturating_add(run.clusters))
    };
    let mut next_vcn = end_vcn(&merged, 0);
    for part in data.iter().skip(1) {
        if part.start_vcn != next_vcn {
            return None;
        }
        merged.runs.extend(part.runs.iter().copied());
        next_vcn = end_vcn(part, next_vcn);
        if merged.runs.len() > limits.max_runlist_entries {
            return None;
        }
    }
    rest.push(merged);
    Some(rest)
}

/// Record number named by the resident `$FILE_NAME`'s parent reference.
fn parent_reference(attrs: &[DeletedAttr]) -> Option<u64> {
    let value = attrs
        .iter()
        .find(|a| a.type_id == 0x30 && !a.non_resident)?
        .resident
        .as_ref()?;
    u64_at(value, 0)
        .ok()
        .map(|parent| parent & 0x0000_FFFF_FFFF_FFFF)
}

/// First record number that is not an NTFS system file. Records 0-23 are
/// metadata files or reserved, and a history scan of records in use skips them.
const FIRST_USER_RECORD: u64 = 24;

fn scan_mft_record(scan: &MftScan<'_, '_>, index: u64) -> Result<RecordOutcome> {
    let geom = &scan.geom;
    let Ok(mut rec) = scan
        .ntfs
        .read_record_raw(&scan.mft_runs, index, geom.record_size)
    else {
        return Ok(RecordOutcome::Damaged);
    };
    if rec.get(0..4) != Some(b"FILE") {
        // Unused/zeroed MFT slots are not damaged records.
        return Ok(RecordOutcome::Nothing);
    }
    if apply_fixup(&mut rec).is_err() {
        return Ok(RecordOutcome::Damaged);
    }
    let seq = u16_at(&rec, 0x10).unwrap_or(0);
    let in_use = u8_at(&rec, 0x16).unwrap_or(0) & 1 != 0;
    if seq == 0 || (in_use && !(scan.include_in_use && index >= FIRST_USER_RECORD)) {
        return Ok(RecordOutcome::Nothing);
    }
    // An extension record continues another file's attributes; it is read
    // through that file's `$ATTRIBUTE_LIST`, never as a file of its own.
    if u64_at(&rec, 0x20).is_ok_and(|base| base & 0x0000_FFFF_FFFF_FFFF != 0) {
        return Ok(RecordOutcome::Nothing);
    }
    record_entry(
        scan,
        &rec,
        &RecordSpec {
            index,
            seq,
            source: scan.source_name,
            detached: false,
        },
    )
}

/// One record image to turn into a deleted entry.
struct RecordSpec {
    index: u64,
    seq: u16,
    source: &'static str,
    /// The image comes from `$LogFile`, not from the `$MFT` it sits in: its
    /// extension records and parent are not read (D-153).
    detached: bool,
}

/// Build the deleted entry for one fixed-up record image.
fn record_entry(scan: &MftScan<'_, '_>, rec: &[u8], spec: &RecordSpec) -> Result<RecordOutcome> {
    let outcome = build_record_entry(scan, rec, spec)?;
    // D-605: an entry that is kept takes its pieces from the scan's budget;
    // D-703: a resident value's bytes too.
    if let RecordOutcome::Entry(entry) = &outcome {
        let used = piece_units(&entry.pieces);
        scan.pieces_left
            .set(scan.pieces_left.get().saturating_sub(used));
    }
    Ok(outcome)
}

fn build_record_entry(
    scan: &MftScan<'_, '_>,
    rec: &[u8],
    spec: &RecordSpec,
) -> Result<RecordOutcome> {
    let limits = scan.limits;
    let geom = &scan.geom;
    let index = spec.index;
    let Ok(mut attrs) = parse_deleted_attrs(rec, limits) else {
        return Ok(RecordOutcome::Nothing);
    };
    let mut list_note = None;
    if attrs.iter().any(|a| a.type_id == 0x20) {
        if spec.detached {
            list_note = Some("attribute_list_unresolved");
        } else {
            let (resolved, note) = resolve_attribute_list(scan, (index, spec.seq), attrs);
            attrs = resolved;
            list_note = Some(note);
        }
    }
    // A reference to the parent is judged against the parent's own current
    // sequence number, not this record's.
    let parent = if spec.detached {
        None
    } else {
        parent_reference(&attrs).and_then(|number| scan.record_sequence(number))
    };
    let Some(data) = attrs.iter().find(|a| a.type_id == 0x80 && a.name.is_none()) else {
        return Ok(RecordOutcome::Nothing);
    };
    let meta = ntfs_record_meta(&NtfsRecordMetaCtx {
        attrs: &attrs,
        data,
        geom,
        limits,
        count: scan.total_records,
        parent,
    });
    let unsupported = meta.unsupported;
    let mut entry = DeletedEntry::new(spec.source);
    entry.name = meta.name;
    entry.mtime = meta.mtime;
    entry.notes = meta.notes;
    entry.notes.extend(list_note.map(str::to_string));
    entry.unsupported = unsupported;
    entry.record_offset = if spec.detached {
        None
    } else {
        scan.ntfs
            .record_physical(&scan.mft_runs, index.saturating_mul(geom.record_size))
    };
    entry.record_number = Some(index);

    if let Some(bytes) = &data.resident {
        return Ok(ntfs_resident_entry(limits, bytes, unsupported, entry)
            .map_or(RecordOutcome::Nothing, |e| {
                RecordOutcome::Entry(Box::new(e))
            }));
    }
    let run_spec = NtfsRunSpecCtx {
        ctx: scan.ctx,
        ntfs: &scan.ntfs,
        geom,
        bitmap: scan.bitmap.as_deref(),
        limits,
        volume_end: scan.volume_end,
        pieces_left: scan.pieces_left.get(),
    };
    let (head, head_unreadable) = ntfs_nonresident_pieces(&run_spec, data, &mut entry)?;
    if entry.pieces.is_empty() {
        return Ok(if entry.unsupported {
            RecordOutcome::Entry(Box::new(entry))
        } else {
            RecordOutcome::Nothing
        });
    }
    if !FileType::head_is_known(&head)
        && !entry.unsupported
        && !head_unreadable
        && entry.overwritten_clusters == 0
    {
        return Ok(RecordOutcome::Nothing);
    }
    Ok(RecordOutcome::Entry(Box::new(entry)))
}

/// Recover deleted NTFS `$MFT` records, bounded by `limits`.
///
/// A file whose `$DATA` runs spill into extension records is read through its
/// `$ATTRIBUTE_LIST`; extension records are never reported as files of their own.
pub fn deleted_entries(
    ctx: &VolumeCtx<'_>,
    boot: &[u8],
    limits: &MetadataLimits,
) -> Result<DeletedEntries> {
    let (record_scan, scan_records) = open_mft_scan(ctx, boot, limits, MFT_SOURCE, true)?;
    // H-35: `max_entries` bounds emitted entries only.  The scan itself is
    // bounded by the size of `$MFT` and the byte budget, and every record left
    // unscanned is reported instead of disappearing silently.
    let mut scan = MetadataScanStats {
        mft_unscanned: record_scan.total_records.saturating_sub(scan_records),
        ..MetadataScanStats::default()
    };
    let mut out = Vec::new();
    for index in 0..scan_records {
        // D-290: the walk polls the pass's deadline and interrupt; the
        // records it leaves are counted as unscanned. D-496: every record,
        // since one record can resolve an attribute list of 32 more.
        if ctx.reads.stop.reached() {
            scan.mft_unscanned = scan
                .mft_unscanned
                .saturating_add(scan_records.saturating_sub(index));
            break;
        }
        // D-605: so are the records left once the piece budget is spent.
        if out.len() >= limits.max_entries || record_scan.pieces_left.get() == 0 {
            // D-210 (Low 5): the records left at the entry limit are
            // unscanned too, so the run warns instead of stopping silently.
            scan.mft_unscanned = scan
                .mft_unscanned
                .saturating_add(scan_records.saturating_sub(index));
            break;
        }
        scan.mft_scanned = scan.mft_scanned.saturating_add(1);
        match scan_mft_record(&record_scan, index)? {
            RecordOutcome::Nothing => {}
            RecordOutcome::Damaged => scan.mft_skipped = scan.mft_skipped.saturating_add(1),
            RecordOutcome::Entry(entry) => out.push(*entry),
        }
    }
    if limits.history.any() && !ctx.reads.stop.reached() {
        let room = limits.max_entries.saturating_sub(out.len());
        let found = history::history_entries(&record_scan, &out, room, &mut scan.history)?;
        out.extend(found);
    }
    Ok(DeletedEntries {
        entries: out,
        scan,
        ..DeletedEntries::default()
    })
}

/// Read the geometry, `$MFT` runlist and `$Bitmap` of the volume `ctx`
/// names, and return the scan state plus the number of records to scan.
fn open_mft_scan<'a, 'b>(
    ctx: &'a VolumeCtx<'b>,
    boot: &[u8],
    limits: &'a MetadataLimits,
    source_name: &'static str,
    with_bitmap: bool,
) -> Result<(MftScan<'a, 'b>, u64)> {
    let geom = parse_geometry(boot, ctx.offset, ctx.max_len)?;
    let ntfs = NtfsCtx {
        source: ctx.source,
        volume_offset: ctx.offset,
        volume_len: geom.volume_len,
        cluster_size: u64::from(geom.bps) * u64::from(geom.spc),
        reads: ctx.reads,
    };
    let mut rec0 = read_vec_at(ctx.source, geom.mft_abs, geom.record_size as usize)
        .context("NTFS: cannot read $MFT record 0")?;
    apply_fixup(&mut rec0)?;
    if rec0.get(0..4) != Some(b"FILE") {
        bail!("NTFS: $MFT record 0 has bad signature");
    }
    let mft_attrs = parse_attrs(&rec0)?;
    let mft_data = pick_data(&mft_attrs).context("NTFS: $MFT has no unnamed $DATA attribute")?;
    let mft_runs = mft_data.runs.clone();
    let total_records = mft_data
        .data_size
        .checked_div(geom.record_size)
        .unwrap_or(0);
    let scan_records = total_records.min(limits.max_mft_scan_bytes / geom.record_size.max(1));
    let volume_end = ctx.offset.saturating_add(ctx.max_len);
    // D-606: a snapshot's `$Bitmap` says nothing about today's clusters, so
    // its caller skips the read (and cannot lose the snapshot to it).
    let bitmap = if with_bitmap {
        bitmap_for_scan(ctx, &ntfs, &mft_runs, &geom, limits)?
    } else {
        None
    };
    Ok((
        MftScan {
            ctx,
            ntfs,
            geom,
            mft_runs,
            bitmap,
            limits,
            volume_end,
            total_records,
            parents: std::cell::RefCell::default(),
            source_name,
            include_in_use: false,
            extra_reads: std::cell::Cell::new(limits.max_mft_scan_bytes),
            pieces_left: std::cell::Cell::new(limits.max_work_bytes / PIECE_COST),
        },
        scan_records,
    ))
}

/// Bounded parser entry point for the `ntfs_deleted_mft` fuzz target.
#[doc(hidden)]
pub fn deleted_entries_fuzz(
    boot: &[u8],
    image: &[u8],
    limits: &MetadataLimits,
) -> Vec<DeletedEntry> {
    let source = SliceSource { data: image };
    let ctx = VolumeCtx {
        source: &source,
        offset: 0,
        max_len: image.len() as u64,
        partition_index: None,
        partition_type: None,
        reads: Default::default(),
        fat: None,
    };
    deleted_entries(&ctx, boot, limits)
        .map(|deleted| deleted.entries)
        .unwrap_or_default()
}

/// Bounded entry point for the `ntfs_history` fuzz target (D-153): the same
/// bytes are read as a `$LogFile` (then replayed), as a volume with Volume
/// Shadow Copy stores and as a `$UsnJrnl:$J` stream.
#[doc(hidden)]
pub fn history_parsers_fuzz(data: &[u8]) -> usize {
    let geom = logfile::LogGeometry {
        cluster_size: 4096,
        record_size: 1024,
        mft_records: 4096,
    };
    let log_limits = logfile::LogLimits {
        max_ops: 256,
        max_op_bytes: 256 * 1024,
        max_images: 64,
        max_seen: 1 << 16,
    };
    let mut log = data.to_vec();
    let parsed = logfile::parse_log(&mut log, &geom, &log_limits, &MetadataStop::default());
    drop(log);
    let images = logfile::replay(&parsed.ops, &geom, &log_limits);

    let source = SliceSource { data };
    let volume = vss::VolumeAt {
        source: &source,
        offset: 0,
        len: data.len() as u64,
    };
    let vss_limits = vss::VssLimits {
        max_catalog_blocks: 8,
        max_stores: 4,
        max_descriptors: 4096,
    };
    let (stores, _) = vss::read_stores(&volume, &vss_limits);
    let mut mapped = 0usize;
    for index in 0..stores.len() {
        let view = vss::SnapshotView::new(&stores, index, data.len() as u64);
        for offset in (0..view.len()).step_by(vss::BLOCK as usize).take(64) {
            mapped = mapped.saturating_add(usize::from(view.locate(offset).is_some()));
        }
        mapped = mapped.saturating_add(view.map_range(0, view.len()).map_or(0, |m| m.len()));
    }

    let (journal, _) = usn::index_journal(data, 1024);
    images
        .len()
        .saturating_add(mapped)
        .saturating_add(journal.len())
}

#[cfg(test)]
// Test fixtures use fixed slices and expect valid layouts; the production
// parser above remains subject to the deny list.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {

    #[test]
    fn d214_a_data_extent_that_starts_past_vcn_0_is_not_picked() {
        let extent = |vcn: u64| super::DataAttr {
            type_id: 0x80,
            runs: vec![super::Run {
                vcn,
                lcn: Some(100),
                clusters: 4,
            }],
            data_size: 4096,
            resident: None,
        };
        assert!(super::pick_data(&[extent(8)]).is_none());
        let both = [extent(8), extent(0)];
        assert_eq!(super::pick_data(&both).unwrap().runs[0].vcn, 0);
    }

    /// Fails every read that touches `bad`.
    struct FailingSource {
        data: Vec<u8>,
        bad: std::ops::Range<u64>,
    }

    impl ImageSource for FailingSource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            if offset < self.bad.end && offset + buf.len() as u64 > self.bad.start {
                return Err(std::io::Error::other("bad sector"));
            }
            let start = usize::try_from(offset).unwrap().min(self.data.len());
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    /// D-606 (review 2026-12-22, S5): the shadow-copy scan opens each
    /// snapshot without reading its `$Bitmap`, so a map that cannot be read
    /// (here under `--on-read-error abort`) no longer loses a snapshot whose
    /// `$MFT` is fine. The fixture's `$Bitmap` is the cluster at LCN 794.
    #[test]
    fn d606_an_mft_scan_without_its_bitmap_never_reads_it() {
        use std::io::Read as _;
        let gz = std::fs::File::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/d153_ntfs_history.img.gz"
        ))
        .unwrap();
        let mut data = Vec::new();
        flate2::read::GzDecoder::new(gz)
            .read_to_end(&mut data)
            .unwrap();
        let boot = data[..512].to_vec();
        let source = FailingSource {
            data,
            bad: 794 * 4096..795 * 4096,
        };
        let ctx = VolumeCtx {
            source: &source,
            offset: 0,
            max_len: source.len(),
            partition_index: None,
            partition_type: None,
            reads: crate::fs::MetadataReads {
                on_read_error: OnReadError::Abort,
                ..Default::default()
            },
            fat: None,
        };
        let limits = crate::fs::DEFAULT_METADATA_LIMITS;
        assert!(open_mft_scan(&ctx, &boot, &limits, "test", true).is_err());
        let (scan, records) = open_mft_scan(&ctx, &boot, &limits, "test", false).unwrap();
        assert!(scan.bitmap.is_none());
        assert!(records > FIRST_USER_RECORD);
    }

    #[test]
    fn d209_every_reused_cluster_of_a_run_is_counted() {
        // Clusters 2, 3 and 5 are in use; cluster 4 is free.
        let bitmap = [0b0010_1100u8];
        assert_eq!(super::bitmap_used_count(&bitmap, 2, 4), 3);
        assert_eq!(super::bitmap_used_count(&bitmap, 4, 1), 0);
        assert_eq!(super::bitmap_used_count(&bitmap, 6, 100), 0);
    }
    use super::*;

    // A-07: the boot sector counts sectors minus one (the backup boot sector
    // lives in the last sector), and the count never exceeds the image.
    #[test]
    fn volume_sector_count_includes_the_backup_boot_sector() {
        assert_eq!(volume_sectors(126_975, 1_000_000), 126_976);
        assert_eq!(volume_sectors(0, 1_000_000), 1);
        // A truncated image clamps instead of reading past the end.
        assert_eq!(volume_sectors(126_975, 126_975), 126_975);
        assert_eq!(volume_sectors(10, 4), 4);
    }

    #[test]
    fn corrupt_attribute_header_is_an_error_not_a_panic() {
        let mut rec = vec![0u8; 0x100];
        rec[0x14..0x16].copy_from_slice(&0xF8u16.to_le_bytes());
        rec[0xF8..0xFC].copy_from_slice(&0x80u32.to_le_bytes());
        rec[0xFC..0x100].copy_from_slice(&0x18u32.to_le_bytes());
        assert!(parse_attrs(&rec).is_err());
    }

    /// D-494: a non-resident attribute shorter than its 0x40-byte header
    /// would read its sizes and runlist offset from the next attribute; both
    /// attribute parsers refuse it.
    #[test]
    fn d494_short_nonresident_header_is_refused() {
        let mut rec = vec![0u8; 0x200];
        rec[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
        rec[0x38..0x3C].copy_from_slice(&0x80u32.to_le_bytes());
        rec[0x3C..0x40].copy_from_slice(&0x18u32.to_le_bytes());
        rec[0x40] = 1;
        rec[0x50..0x54].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        // Bytes the short header would borrow: a runlist offset inside it and
        // a data size.
        rec[0x58..0x5A].copy_from_slice(&0x10u16.to_le_bytes());
        rec[0x68..0x70].copy_from_slice(&(1u64 << 40).to_le_bytes());
        assert!(parse_attrs(&rec).is_err());
        assert!(parse_deleted_attrs(&rec, &crate::fs::DEFAULT_METADATA_LIMITS).is_err());
    }

    #[test]
    fn attribute_offset_outside_record_is_an_error() {
        let mut rec = vec![0u8; 0x40];
        rec[0x14..0x16].copy_from_slice(&0xFFFFu16.to_le_bytes());
        assert!(parse_attrs(&rec).is_err());
    }

    #[test]
    fn rejects_short_boot_sector() {
        let src = crate::io::tests::MemSource::new(vec![0u8; 1024]);
        let ctx = VolumeCtx {
            source: &src,
            offset: 0,
            max_len: 1024,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        assert!(parse(&ctx, &[0u8; 100]).is_err());
    }

    // D-153: the history readers return, bounded, on hostile bytes laid out to
    // look like their formats. A stand-in for the `ntfs_history` fuzz target
    // where libFuzzer is not available.
    #[test]
    fn history_parsers_return_on_hostile_bytes() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..300 {
            let len = 0x4000 * (1 + (next() % 6) as usize);
            let mut data: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            // Plant the magic values the readers look for, so the walk gets
            // past its first check.
            for page in (0..len).step_by(4096) {
                let magic: &[u8] = match (round + page / 4096) % 3 {
                    0 => b"RSTR",
                    1 => b"RCRD",
                    _ => b"FILE",
                };
                data[page..page + 4].copy_from_slice(magic);
            }
            if len > 0x2000 {
                data[0x1E00..0x1E10].copy_from_slice(&vss::VSS_ID);
            }
            let _ = history_parsers_fuzz(&data);
        }
    }

    struct Zeros(u64);

    impl ImageSource for Zeros {
        fn len(&self) -> u64 {
            self.0
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.0.saturating_sub(offset) as usize);
            buf[..n].fill(0);
            Ok(n)
        }
    }

    /// D-283: a logical read the runlist cannot cover is refused before its
    /// buffer is held; a covered one still reads.
    #[test]
    fn d283_uncovered_logical_read_is_refused_first() {
        let source = Zeros(1 << 20);
        let ntfs = NtfsCtx {
            source: &source,
            volume_offset: 0,
            volume_len: 1 << 20,
            cluster_size: 4096,
            reads: MetadataReads::default(),
        };
        let runs = [Run {
            vcn: 0,
            lcn: Some(1),
            clusters: 2,
        }];
        let err = ntfs.read_logical(&runs, 0, 400 << 20).unwrap_err();
        assert!(err.to_string().contains("does not cover"), "{err}");
        assert_eq!(ntfs.read_logical(&runs, 0, 8192).unwrap().len(), 8192);
    }

    /// Zeros that request the interrupt on their first read and count reads.
    struct StopAfterFirst<'a> {
        len: u64,
        interrupt: &'a crate::scan::Interrupt,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl ImageSource for StopAfterFirst<'_> {
        fn len(&self) -> u64 {
            self.len
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.interrupt.request();
            let n = buf.len().min(self.len.saturating_sub(offset) as usize);
            buf[..n].fill(0);
            Ok(n)
        }
    }

    /// D-601 (review 2026-12-22, R5): a long metadata stream is read in
    /// slices with the stop polled between them, so a `$Bitmap` or
    /// `$LogFile` read ends at the next slice after Ctrl-C or the deadline
    /// instead of reading the whole stream first.
    #[test]
    fn d601_a_long_metadata_read_stops_between_slices() {
        let interrupt = crate::scan::Interrupt::new();
        let source = StopAfterFirst {
            len: 32 << 20,
            interrupt: &interrupt,
            reads: std::sync::atomic::AtomicUsize::new(0),
        };
        let ntfs = NtfsCtx {
            source: &source,
            volume_offset: 0,
            volume_len: 32 << 20,
            cluster_size: 4096,
            reads: MetadataReads {
                stop: crate::fs::MetadataStop {
                    deadline: None,
                    interrupt: Some(&interrupt),
                },
                ..MetadataReads::default()
            },
        };
        let runs = [Run {
            vcn: 0,
            lcn: Some(0),
            clusters: (16 << 20) / 4096,
        }];
        let err = ntfs.read_logical(&runs, 0, 16 << 20).unwrap_err();
        assert_eq!(err.to_string(), STOPPED_READ);
        assert_eq!(
            source.reads.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "slices read after the stop"
        );
    }
}
