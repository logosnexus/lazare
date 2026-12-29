#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! `exFAT` volumes: boot-sector parsing, allocation-bitmap free space and
//! deleted file entry-set recovery.
//!
//! The parser is read-only and bounded.  A deleted `exFAT` file keeps its
//! stream-extension entry, so its first cluster and exact length survive.  When
//! the `NoFatChain` flag is set the clusters are contiguous by definition, which
//! makes recovery exact.  Otherwise the file has a FAT chain, and unlike FAT32
//! the drivers do not clear it: deletion only frees the clusters in the
//! allocation bitmap.  The chain is followed when it still fits the file
//! exactly (D-827); when a later file has written over it, contiguity is an
//! assumption, reported as such.

use super::fat32::dos_datetime;
use super::layout::push_claim;
use super::{
    sanitize_name, DeletedEntries, DeletedEntry, FsInfo, FsKind, MetadataLimits, MetadataPiece,
    MetadataPieceKind, MetadataScanStats, VolumeCtx, PIECE_COST,
};
use crate::fs::push_free;
use crate::io::{ImageSource, OnReadError};
use crate::signatures::FileType;
use crate::util::Extent;
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(super) mod orphans;

const ENTRY_LEN: usize = 32;
const TYPE_END: u8 = 0x00;
const TYPE_BITMAP: u8 = 0x81;
const TYPE_LABEL: u8 = 0x83;
const TYPE_FILE: u8 = 0x05;
const TYPE_STREAM: u8 = 0x40;
const TYPE_NAME: u8 = 0x41;
const IN_USE: u8 = 0x80;
const FLAG_NO_FAT_CHAIN: u8 = 0x02;
const ATTR_DIRECTORY: u16 = 0x0010;
const FIRST_DATA_CLUSTER: u64 = 2;
const MAX_CLUSTER_COUNT: u64 = 0xFFFF_FFF5;
const MAX_BITMAP_BYTES: u64 = 128 * 1024 * 1024;
const MAX_DIR_BYTES: u64 = 64 * 1024 * 1024;
const FAT_EOC_MIN: u32 = 0xFFFF_FFF8;
const FAT_PAGE: u64 = 4096;

/// Public so the metadata pass and tests share one source name.
pub const METADATA_SOURCE: &str = "exfat_dir_entry";
/// Note: the deleted file's `NoFatChain` flag proves contiguous clusters.
pub const NOTE_NO_FAT_CHAIN: &str = "exfat_no_fat_chain";
/// Note: the deleted file's FAT chain is whole and was followed (D-827).
pub const NOTE_CHAIN_KEPT: &str = "exfat_fat_chain_intact";
/// Note: the FAT chain no longer fits the file, so contiguous clusters are
/// assumed.
pub const NOTE_CHAIN_ASSUMED: &str = "exfat_chain_assumed_contiguous";

fn le16(buf: &[u8], off: usize) -> u16 {
    buf.get(off..off.saturating_add(2))
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map_or(0, u16::from_le_bytes)
}

fn le32(buf: &[u8], off: usize) -> u32 {
    buf.get(off..off.saturating_add(4))
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map_or(0, u32::from_le_bytes)
}

fn le64(buf: &[u8], off: usize) -> u64 {
    buf.get(off..off.saturating_add(8))
        .and_then(|b| <[u8; 8]>::try_from(b).ok())
        .map_or(0, u64::from_le_bytes)
}

/// True when `boot` carries the `exFAT` file-system name and a zeroed
/// `MustBeZero` area (the cheap test used by volume detection).
#[must_use]
pub fn looks_like_exfat(boot: &[u8]) -> bool {
    boot.get(3..11) == Some(b"EXFAT   ")
        && boot
            .get(11..64)
            .is_some_and(|zero| zero.iter().all(|b| *b == 0))
        && boot.get(510..512) == Some(&[0x55, 0xAA])
}

struct Geometry {
    bps: u32,
    spc: u32,
    cluster_size: u64,
    fat_offset: u64,
    heap_start: u64,
    cluster_count: u64,
    declared_clusters: u64,
    root_cluster: u64,
    volume_len: u64,
    serial: u32,
    revision: u16,
    percent_in_use: u8,
    fat_count: u8,
    clamped: bool,
}

impl Geometry {
    fn cluster_phys(&self, cluster: u64) -> Option<u64> {
        let index = cluster.checked_sub(FIRST_DATA_CLUSTER)?;
        self.heap_start
            .checked_add(index.checked_mul(self.cluster_size)?)
    }

    fn valid_cluster(&self, cluster: u64) -> bool {
        cluster >= FIRST_DATA_CLUSTER && cluster < self.cluster_count.saturating_add(2)
    }
}

fn parse_geometry(boot: &[u8], offset: u64, max_len: u64) -> Result<Geometry> {
    if boot.len() < 512 || !looks_like_exfat(boot) {
        bail!("exFAT: not an exFAT boot sector");
    }
    let bps_shift = u32::from(boot.get(0x6C).copied().unwrap_or(0));
    let spc_shift = u32::from(boot.get(0x6D).copied().unwrap_or(0));
    let fat_count = boot.get(0x6E).copied().unwrap_or(0);
    if !(9..=12).contains(&bps_shift) {
        bail!("exFAT: invalid bytes-per-sector shift {bps_shift}");
    }
    if spc_shift > 25 - bps_shift {
        bail!("exFAT: invalid sectors-per-cluster shift {spc_shift}");
    }
    if !(1..=2).contains(&fat_count) {
        bail!("exFAT: invalid FAT count {fat_count}");
    }
    let bps = 1u32 << bps_shift;
    let spc = 1u32 << spc_shift;
    let bps64 = u64::from(bps);
    let fat_off_sectors = u64::from(le32(boot, 0x50));
    let fat_len_sectors = u64::from(le32(boot, 0x54));
    let heap_off_sectors = u64::from(le32(boot, 0x58));
    let declared_clusters = u64::from(le32(boot, 0x5C));
    let root_cluster = u64::from(le32(boot, 0x60));
    let vol_sectors = le64(boot, 0x48);
    if fat_off_sectors < 24 || fat_len_sectors == 0 {
        bail!("exFAT: FAT region is not valid");
    }
    if declared_clusters == 0 || declared_clusters > MAX_CLUSTER_COUNT {
        bail!("exFAT: cluster count {declared_clusters} is not valid");
    }
    let fat_end = fat_off_sectors
        .checked_add(
            fat_len_sectors
                .checked_mul(u64::from(fat_count))
                .context("exFAT: FAT area overflow")?,
        )
        .context("exFAT: FAT area overflow")?;
    if heap_off_sectors < fat_end {
        bail!("exFAT: cluster heap overlaps the FAT region");
    }
    let heap_end = declared_clusters
        .checked_mul(u64::from(spc))
        .and_then(|sectors| sectors.checked_add(heap_off_sectors))
        .context("exFAT: cluster heap overflow")?;
    if vol_sectors == 0 || heap_end > vol_sectors {
        bail!("exFAT: cluster heap exceeds the declared volume length");
    }
    if fat_len_sectors.saturating_mul(bps64) < declared_clusters.saturating_add(2).saturating_mul(4)
    {
        bail!("exFAT: FAT is too small for the cluster count");
    }
    if root_cluster < FIRST_DATA_CLUSTER || root_cluster >= declared_clusters.saturating_add(2) {
        bail!("exFAT: root directory cluster {root_cluster} is outside the heap");
    }
    let available_sectors = max_len / bps64;
    let total_sectors = vol_sectors.min(available_sectors);
    if heap_off_sectors >= total_sectors {
        bail!("exFAT: cluster heap starts beyond the end of the image");
    }
    let usable = ((total_sectors - heap_off_sectors) / u64::from(spc)).min(declared_clusters);
    let cluster_size = bps64 * u64::from(spc);
    Ok(Geometry {
        bps,
        spc,
        cluster_size,
        fat_offset: offset
            .checked_add(fat_off_sectors * bps64)
            .context("exFAT: FAT offset overflow")?,
        heap_start: offset
            .checked_add(heap_off_sectors * bps64)
            .context("exFAT: heap offset overflow")?,
        cluster_count: usable,
        declared_clusters,
        root_cluster,
        volume_len: total_sectors * bps64,
        serial: le32(boot, 0x64),
        revision: le16(boot, 0x68),
        percent_in_use: boot.get(0x70).copied().unwrap_or(0),
        fat_count,
        clamped: vol_sectors > available_sectors,
    })
}

/// Reads FAT entries through a one-page cache.
struct FatReader<'a, 'b> {
    ctx: &'a VolumeCtx<'b>,
    fat_offset: u64,
    fat_end: u64,
    page_start: u64,
    page: Vec<u8>,
    /// Bytes read so far, for the bound on following chains.
    read: u64,
}

impl<'a, 'b> FatReader<'a, 'b> {
    fn new(ctx: &'a VolumeCtx<'b>, geom: &Geometry) -> Self {
        let fat_end = geom
            .fat_offset
            .saturating_add(geom.cluster_count.saturating_add(2).saturating_mul(4));
        Self {
            ctx,
            fat_offset: geom.fat_offset,
            fat_end,
            page_start: u64::MAX,
            page: Vec::new(),
            read: 0,
        }
    }

    /// FAT entry for `cluster`, or `None` when it lies outside the FAT.
    fn get(&mut self, cluster: u64) -> Result<Option<u32>> {
        let at = self.fat_offset.saturating_add(cluster.saturating_mul(4));
        if at.saturating_add(4) > self.fat_end {
            return Ok(None);
        }
        let page_start = at - at % FAT_PAGE;
        if page_start != self.page_start {
            let len = FAT_PAGE.min(self.fat_end.saturating_sub(page_start));
            self.page = self
                .ctx
                .read_vec(page_start, usize::try_from(len).unwrap_or(0))?;
            self.page_start = page_start;
            self.read = self.read.saturating_add(len);
        }
        let within = usize::try_from(at - page_start).unwrap_or(usize::MAX);
        Ok(self
            .page
            .get(within..within.saturating_add(4))
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(u32::from_le_bytes))
    }
}

/// How the clusters of one object are located.
#[derive(Clone, Copy)]
struct ObjectRef {
    first: u64,
    len: u64,
    contiguous: bool,
}

/// Cluster list for an object, bounded by `max_clusters`.
///
/// `contiguous` objects (`NoFatChain`, or an assumption for deleted ones) are
/// the run `first..first + ceil(len / cluster_size)`; others follow the FAT. A
/// chain that ends early or loops yields the clusters found so far.
fn cluster_list(
    geom: &Geometry,
    fat: &mut FatReader<'_, '_>,
    object: ObjectRef,
    max_clusters: u64,
) -> Result<Vec<u64>> {
    let wanted = if object.len == 0 {
        max_clusters
    } else {
        object.len.div_ceil(geom.cluster_size).min(max_clusters)
    };
    let mut out = Vec::new();
    if object.contiguous {
        for index in 0..wanted {
            let cluster = object.first.saturating_add(index);
            if !geom.valid_cluster(cluster) {
                break;
            }
            out.push(cluster);
        }
        return Ok(out);
    }
    let mut seen = BTreeSet::new();
    let mut cluster = object.first;
    while out.len() < usize::try_from(wanted).unwrap_or(usize::MAX) {
        if !geom.valid_cluster(cluster) || !seen.insert(cluster) {
            break;
        }
        out.push(cluster);
        match fat.get(cluster)? {
            Some(next) if next < FAT_EOC_MIN => cluster = u64::from(next),
            _ => break,
        }
    }
    Ok(out)
}

fn read_clusters(
    ctx: &VolumeCtx<'_>,
    geom: &Geometry,
    clusters: &[u64],
    byte_limit: u64,
) -> Result<Vec<u8>> {
    read_clusters_or(ctx, geom, clusters, byte_limit, |phys, bytes| {
        ctx.read_vec(phys, bytes)
    })
}

/// [`read_clusters`] with `read` for each run of consecutive clusters.
fn read_clusters_or(
    ctx: &VolumeCtx<'_>,
    geom: &Geometry,
    clusters: &[u64],
    byte_limit: u64,
    mut read: impl FnMut(u64, usize) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let volume_end = ctx.offset.saturating_add(ctx.max_len);
    let mut index = 0usize;
    while index < clusters.len() {
        let Some(first) = clusters.get(index).copied() else {
            break;
        };
        // Consecutive clusters are one read.
        let mut run = 1u64;
        while clusters
            .get(index + usize::try_from(run).unwrap_or(usize::MAX))
            .is_some_and(|next| *next == first.saturating_add(run))
        {
            run += 1;
        }
        let Some(phys) = geom.cluster_phys(first) else {
            break;
        };
        let room = byte_limit.saturating_sub(out.len() as u64) / geom.cluster_size;
        let fits = volume_end.saturating_sub(phys) / geom.cluster_size;
        let take = run.min(room).min(fits);
        if take == 0 {
            break;
        }
        let bytes = take
            .checked_mul(geom.cluster_size)
            .and_then(|bytes| usize::try_from(bytes).ok())
            .context("exFAT: directory run too large")?;
        // D-702: the runs accumulate in one buffer, so the buffer, not each
        // read, is what `--max-memory` bounds.
        ctx.reads.check_read(
            "an exFAT directory or allocation bitmap",
            (out.len() as u64).saturating_add(bytes as u64),
        )?;
        out.extend_from_slice(&read(phys, bytes)?);
        if take < run {
            break;
        }
        index += usize::try_from(run).unwrap_or(usize::MAX);
    }
    Ok(out)
}

struct RootInfo {
    bitmap_first: u64,
    bitmap_len: u64,
    label: Option<String>,
}

fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect()
}

fn read_root_info(
    ctx: &VolumeCtx<'_>,
    geom: &Geometry,
    fat: &mut FatReader<'_, '_>,
    limits: &MetadataLimits,
) -> Result<RootInfo> {
    let max_clusters = (MAX_DIR_BYTES / geom.cluster_size).max(1);
    let clusters = cluster_list(
        geom,
        fat,
        ObjectRef {
            first: geom.root_cluster,
            len: 0,
            contiguous: false,
        },
        max_clusters,
    )?;
    let root = read_clusters(ctx, geom, &clusters, MAX_DIR_BYTES)?;
    let mut bitmap = None;
    let mut label = None;
    for entry in root.as_chunks::<ENTRY_LEN>().0 {
        match entry.first().copied().unwrap_or(TYPE_END) {
            TYPE_END => break,
            TYPE_BITMAP if bitmap.is_none() && entry.get(1).copied().unwrap_or(1) & 1 == 0 => {
                bitmap = Some((u64::from(le32(entry, 0x14)), le64(entry, 0x18)));
            }
            TYPE_LABEL if label.is_none() => {
                let count = usize::from(entry.get(1).copied().unwrap_or(0)).min(11);
                let units: Vec<u16> = utf16_units(entry.get(2..24).unwrap_or(&[]))
                    .into_iter()
                    .take(count)
                    .collect();
                label = sanitize_name(&String::from_utf16_lossy(&units), limits.max_name_bytes);
            }
            _ => {}
        }
    }
    let (bitmap_first, bitmap_len) =
        bitmap.context("exFAT: root directory has no allocation bitmap")?;
    Ok(RootInfo {
        bitmap_first,
        bitmap_len,
        label,
    })
}

fn read_bitmap(
    ctx: &VolumeCtx<'_>,
    geom: &Geometry,
    fat: &mut FatReader<'_, '_>,
    root: &RootInfo,
) -> Result<std::result::Result<Vec<u8>, String>> {
    let needed = geom.declared_clusters.div_ceil(8);
    // D-701: a map too short for the clusters says nothing about the ones it
    // leaves out, but the volume and its directories are still there: keep
    // the volume with allocation unknown, as for a short NTFS `$Bitmap`.
    if root.bitmap_len < needed {
        return Ok(Err(format!(
            "the allocation bitmap is too short ({} bytes, {needed} required for {} clusters)",
            root.bitmap_len, geom.declared_clusters
        )));
    }
    if root.bitmap_len > MAX_BITMAP_BYTES {
        bail!(
            "exFAT: allocation bitmap length {} does not fit {} clusters",
            root.bitmap_len,
            geom.declared_clusters
        );
    }
    // D-702: the map is read into one buffer, run by run; refuse it whole
    // when it is larger than `--max-memory` leaves for one metadata read.
    ctx.reads
        .check_read("the exFAT allocation bitmap", root.bitmap_len)?;
    let max_clusters = root.bitmap_len.div_ceil(geom.cluster_size);
    let mut clusters = cluster_list(
        geom,
        fat,
        ObjectRef {
            first: root.bitmap_first,
            len: root.bitmap_len,
            contiguous: false,
        },
        max_clusters,
    )?;
    if (clusters.len() as u64) < max_clusters {
        // The bitmap file is allocated contiguously by every formatter in use.
        clusters = cluster_list(
            geom,
            fat,
            ObjectRef {
                first: root.bitmap_first,
                len: root.bitmap_len,
                contiguous: true,
            },
            max_clusters,
        )?;
    }
    let mut bytes = read_clusters(ctx, geom, &clusters, MAX_BITMAP_BYTES + geom.cluster_size)?;
    let want = usize::try_from(root.bitmap_len).context("exFAT: bitmap length")?;
    if bytes.len() < usize::try_from(needed).unwrap_or(usize::MAX) {
        return Ok(Err("the allocation bitmap is not readable".into()));
    }
    bytes.truncate(want);
    // D-492: the bitmap's own first cluster and the root directory's are in
    // use on every exFAT volume; a map that marks them free (a zeroed or
    // foreign area) would make the whole heap look free.
    for (what, cluster) in [
        ("its own first cluster", root.bitmap_first),
        ("the root directory cluster", geom.root_cluster),
    ] {
        if bitmap_used(&bytes, cluster) != Some(true) {
            return Ok(Err(format!(
                "the allocation bitmap cannot be trusted: {what} {cluster} is marked free"
            )));
        }
    }
    Ok(Ok(bytes))
}

fn bitmap_used(bitmap: &[u8], cluster: u64) -> Option<bool> {
    let index = cluster.checked_sub(FIRST_DATA_CLUSTER)?;
    let byte = bitmap.get(usize::try_from(index / 8).ok()?)?;
    Some((byte >> (index % 8)) & 1 != 0)
}

/// Call `each(start, end)` for every free run in the allocation bitmap (bit
/// set = used), in order; runs stop at `clusters`.
fn for_each_free_run(
    bitmap: &[u8],
    clusters: u64,
    mut each: impl FnMut(u64, u64) -> Result<()>,
) -> Result<()> {
    let mut open: Option<u64> = None;
    let mut close = |open: &mut Option<u64>, at: u64| -> Result<()> {
        if let Some(start) = open.take() {
            let end = at.min(clusters);
            if end > start {
                each(start, end)?;
            }
        }
        Ok(())
    };
    for (byte_index, byte) in bitmap.iter().enumerate() {
        let base = (byte_index as u64).saturating_mul(8);
        if base >= clusters {
            break;
        }
        match *byte {
            0xFF => close(&mut open, base)?,
            0x00 => {
                open.get_or_insert(base);
            }
            partial => {
                for bit in 0..8u64 {
                    let at = base + bit;
                    if at >= clusters {
                        break;
                    }
                    if (partial >> bit) & 1 != 0 {
                        close(&mut open, at)?;
                    } else {
                        open.get_or_insert(at);
                    }
                }
            }
        }
    }
    close(&mut open, clusters)
}

/// Free clusters and their byte extents.  Extents are built directly, in
/// order and never adjacent, so no intermediate run list or merge copy is
/// held, and their number is capped (D-175).
fn bitmap_free_extents(
    bitmap: &[u8],
    geom: &Geometry,
    volume_end: u64,
) -> Result<(u64, Vec<Extent>)> {
    let mut extents = Vec::new();
    let mut free = 0u64;
    for_each_free_run(bitmap, geom.cluster_count, |start, end| {
        free += end - start;
        // Runs are bitmap bit indexes, which count from the first data cluster.
        let Some(offset) = start
            .checked_mul(geom.cluster_size)
            .and_then(|o| geom.heap_start.checked_add(o))
        else {
            return Ok(());
        };
        let len = (end - start).saturating_mul(geom.cluster_size);
        let stop = offset.saturating_add(len).min(volume_end);
        if stop > offset {
            push_free(
                &mut extents,
                Extent {
                    offset,
                    len: stop - offset,
                },
            )?;
        }
        Ok(())
    })?;
    Ok((free, extents))
}

fn details(geom: &Geometry) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("volume_serial".into(), format!("{:08X}", geom.serial));
    map.insert(
        "fs_revision".into(),
        format!("{}.{:02}", geom.revision >> 8, geom.revision & 0xFF),
    );
    map.insert("fat_count".into(), geom.fat_count.to_string());
    map.insert("root_cluster".into(), geom.root_cluster.to_string());
    map.insert("percent_in_use".into(), geom.percent_in_use.to_string());
    if geom.clamped {
        map.insert(
            "warning".into(),
            format!(
                "cluster count clamped from {} to {}",
                geom.declared_clusters, geom.cluster_count
            ),
        );
    }
    map
}

/// Parse an `exFAT` volume: geometry, allocation bitmap and free extents.
pub fn parse(ctx: &VolumeCtx<'_>, boot: &[u8]) -> Result<FsInfo> {
    let geom = parse_geometry(boot, ctx.offset, ctx.max_len)?;
    let mut fat = FatReader::new(ctx, &geom);
    let root = read_root_info(ctx, &geom, &mut fat, &super::DEFAULT_METADATA_LIMITS)
        .context("exFAT: root directory unreadable")?;
    let volume_end = ctx.offset.saturating_add(geom.volume_len);
    let mut details = details(&geom);
    // D-600: a map that cannot be used leaves the volume and its directories
    // readable; keep the volume, count no cluster as free, and say why.
    let (free_clusters, extents) = match read_bitmap(ctx, &geom, &mut fat, &root)? {
        Ok(bitmap) => bitmap_free_extents(&bitmap, &geom, volume_end)?,
        Err(why) => {
            super::mark_allocation_unknown(&mut details, &why);
            (0, Vec::new())
        }
    };
    Ok(FsInfo {
        kind: FsKind::ExFat,
        offset: ctx.offset,
        length: geom.volume_len,
        bytes_per_sector: geom.bps,
        sectors_per_cluster: geom.spc,
        cluster_size: geom.cluster_size,
        data_start: geom.heap_start,
        total_clusters: geom.cluster_count,
        free_clusters,
        free_extents: extents,
        partition_index: ctx.partition_index,
        partition_type: ctx.partition_type.clone(),
        label: root.label,
        details,
        fat_cache: None,
        boot_at: None,
    })
}

/// `SetChecksum` of an entry set (the stored checksum field is skipped).
#[must_use]
pub fn set_checksum(set: &[u8]) -> u16 {
    checksum_with(set, 0)
}

/// `SetChecksum` with `in_use` added to the type byte of every entry.
fn checksum_with(set: &[u8], in_use: u8) -> u16 {
    let mut sum = 0u16;
    for (index, byte) in set.iter().enumerate() {
        if index == 2 || index == 3 {
            continue;
        }
        let byte = if index % ENTRY_LEN == 0 {
            byte | in_use
        } else {
            *byte
        };
        sum = sum.rotate_right(1).wrapping_add(u16::from(byte));
    }
    sum
}

/// Whether an entry set matches the checksum in its first entry. D-827:
/// deleting a file clears the in-use bit of each entry and leaves the checksum
/// as it was, so for a deleted set it is the set with those bits restored
/// that has to match; a driver that computed it again is accepted too.
fn checksum_holds(set: &[u8], in_use: bool) -> bool {
    let stored = le16(set, 2);
    set_checksum(set) == stored || (!in_use && checksum_with(set, IN_USE) == stored)
}

struct FileSet {
    attributes: u16,
    modified: u32,
    flags: u8,
    valid_len: u64,
    first_cluster: u64,
    data_len: u64,
    name: Option<String>,
    checksum_ok: bool,
    in_use: bool,
}

/// Parse the entry set that starts at `bytes[start]`. Returns the set and the
/// number of entries it spans, or `None` when the bytes are not a plausible set.
fn parse_file_set(bytes: &[u8], start: usize, limits: &MetadataLimits) -> Option<(FileSet, usize)> {
    let primary = bytes.get(start * ENTRY_LEN..(start + 1) * ENTRY_LEN)?;
    let kind = primary.first().copied()?;
    if kind & !IN_USE != TYPE_FILE {
        return None;
    }
    let secondary = usize::from(primary.get(1).copied()?);
    if !(2..=18).contains(&secondary) {
        return None;
    }
    let total = secondary + 1;
    let set = bytes.get(start * ENTRY_LEN..(start + total) * ENTRY_LEN)?;
    let stream = set.get(ENTRY_LEN..2 * ENTRY_LEN)?;
    if stream.first().copied()? & !IN_USE != TYPE_STREAM {
        return None;
    }
    let name_len = usize::from(stream.get(3).copied()?);
    let name_entries = set.get(2 * ENTRY_LEN..)?;
    if name_len == 0 || name_len > secondary.saturating_sub(1) * 15 {
        return None;
    }
    let mut units = Vec::new();
    for entry in name_entries.as_chunks::<ENTRY_LEN>().0 {
        if entry.first().copied()? & !IN_USE != TYPE_NAME {
            return None;
        }
        units.extend(utf16_units(entry.get(2..)?));
    }
    units.truncate(name_len);
    let data_len = le64(stream, 0x18);
    let valid_len = le64(stream, 0x08);
    Some((
        FileSet {
            attributes: le16(primary, 4),
            modified: le32(primary, 0x0C),
            flags: stream.get(1).copied()?,
            valid_len,
            first_cluster: u64::from(le32(stream, 0x14)),
            data_len,
            name: sanitize_name(&String::from_utf16_lossy(&units), limits.max_name_bytes),
            checksum_ok: checksum_holds(set, kind & IN_USE != 0),
            in_use: kind & IN_USE != 0,
        },
        total,
    ))
}

#[derive(Clone, Copy)]
struct DirRef {
    object: ObjectRef,
    depth: usize,
}

struct Walker<'a, 'b> {
    ctx: &'a VolumeCtx<'b>,
    geom: Geometry,
    limits: &'a MetadataLimits,
    bitmap: Option<Vec<u8>>,
    fat: FatReader<'a, 'b>,
    queue: VecDeque<DirRef>,
    visited: BTreeSet<u64>,
    out: Vec<DeletedEntry>,
    /// Clusters the deleted entries name, whatever they hold.
    claims: Vec<Extent>,
    /// Pieces the entries kept may still hold in all (as D-605 for NTFS).
    pieces_left: u64,
    work: u64,
    stats: MetadataScanStats,
}

/// A run of `count` clusters from cluster `first` on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClusterRun {
    first: u64,
    count: u64,
}

impl Walker<'_, '_> {
    fn volume_end(&self) -> u64 {
        self.ctx.offset.saturating_add(self.ctx.max_len)
    }

    fn run(&mut self) -> Result<()> {
        while let Some(dir) = self.queue.pop_front() {
            if self.ctx.reads.stop.reached()
                || self.out.len() >= self.limits.max_entries
                || self.work >= self.limits.max_mft_scan_bytes
                || dir.depth > self.limits.max_depth
            {
                self.stats.dirs_unread += self.queue.len() as u64 + 1;
                break;
            }
            if !self.visited.insert(dir.object.first) {
                continue;
            }
            self.walk_directory(dir)?;
        }
        Ok(())
    }

    fn walk_directory(&mut self, dir: DirRef) -> Result<()> {
        let max_clusters = (MAX_DIR_BYTES / self.geom.cluster_size).max(1);
        let clusters = cluster_list(&self.geom, &mut self.fat, dir.object, max_clusters)?;
        let budget = self.limits.max_mft_scan_bytes.saturating_sub(self.work);
        // D-702: one directory's buffer also stays within what `--max-memory`
        // leaves for one metadata read; a longer directory is cut there, as
        // at the work budget, instead of failing the whole pass.
        let memory = match self.ctx.reads.max_read_bytes {
            0 => u64::MAX,
            cap => cap,
        };
        let limit = budget.min(MAX_DIR_BYTES).min(memory);
        let bytes = self.read_directory(&clusters, limit)?;
        self.work = self.work.saturating_add(bytes.len() as u64);
        let whole = (clusters.len() as u64).saturating_mul(self.geom.cluster_size);
        let mut cut = whole > limit;
        let per_cluster = usize::try_from(self.geom.cluster_size)
            .unwrap_or(usize::MAX)
            .checked_div(ENTRY_LEN)
            .unwrap_or(1)
            .max(1);
        let entries = bytes.len() / ENTRY_LEN;
        let mut index = 0usize;
        while index < entries {
            // D-496: a large directory polls the pass's deadline per entry.
            if self.out.len() >= self.limits.max_entries || self.ctx.reads.stop.reached() {
                cut = true;
                break;
            }
            let kind = bytes.get(index * ENTRY_LEN).copied().unwrap_or(TYPE_END);
            if kind == TYPE_END {
                cut = false;
                break;
            }
            let Some((set, span)) = parse_file_set(&bytes, index, self.limits) else {
                index += 1;
                continue;
            };
            let record = clusters
                .get(index / per_cluster)
                .and_then(|cluster| self.geom.cluster_phys(*cluster))
                .map(|phys| phys + ((index % per_cluster) * ENTRY_LEN) as u64);
            self.handle_set(&set, record, dir.depth)?;
            index += span;
        }
        self.stats.dirs_unread += u64::from(cut);
        Ok(())
    }

    /// The bytes of a directory. A cluster that cannot be read is counted and
    /// taken for unused entries, so that the walk goes on behind it (D-831).
    fn read_directory(&mut self, clusters: &[u64], limit: u64) -> Result<Vec<u8>> {
        const UNUSED: u8 = 0x01;
        let ctx = self.ctx;
        let size = usize::try_from(self.geom.cluster_size)?;
        let skipped = &mut self.stats.dirs_skipped;
        read_clusters_or(ctx, &self.geom, clusters, limit, |phys, bytes| {
            if let Ok(data) = ctx.read_vec(phys, bytes) {
                return Ok(data);
            }
            let mut out = Vec::with_capacity(bytes);
            for at in (0..bytes).step_by(size) {
                match ctx.read_or_unreadable(phys + at as u64, size)? {
                    Some(data) => out.extend(data),
                    None => {
                        *skipped += 1;
                        out.resize(out.len() + size, UNUSED);
                    }
                }
            }
            Ok(out)
        })
    }

    fn handle_set(&mut self, set: &FileSet, record: Option<u64>, depth: usize) -> Result<()> {
        let is_dir = set.attributes & ATTR_DIRECTORY != 0;
        // A live file's clusters are the bitmap's business, and a set without
        // clusters names none.
        if (set.in_use && !is_dir)
            || set.data_len == 0
            || !self.geom.valid_cluster(set.first_cluster)
        {
            return Ok(());
        }
        let chained = set.flags & FLAG_NO_FAT_CHAIN == 0;
        let chain = if chained && !set.in_use {
            self.kept_chain(set.first_cluster, set.data_len)?
        } else {
            None
        };
        if !set.in_use {
            self.claim(set, chain.as_deref());
        }
        if is_dir {
            // A live directory is read through its FAT chain, and so is a
            // deleted one while its chain is whole; without it, a deleted
            // directory is read as a contiguous run.
            if set.data_len <= MAX_DIR_BYTES && (!set.in_use || set.checksum_ok) {
                self.queue.push_back(DirRef {
                    object: ObjectRef {
                        first: set.first_cluster,
                        len: set.data_len,
                        contiguous: !chained || (!set.in_use && chain.is_none()),
                    },
                    depth: depth.saturating_add(1),
                });
            }
            return Ok(());
        }
        if let Some(entry) = self.deleted_file(set, chain.as_deref(), record)? {
            self.pieces_left = self.pieces_left.saturating_sub(entry.pieces.len() as u64);
            self.out.push(entry);
        }
        Ok(())
    }

    /// D-827: the clusters that the FAT still chains from `first`, when they
    /// are exactly the ones a file of `len` bytes takes: every link names a
    /// cluster of the volume and the last one ends the chain. An entry that a
    /// later file has written over leads elsewhere, and the count then fails.
    /// A chain that comes back to a cluster never ends, so it fails as well.
    fn kept_chain(&mut self, first: u64, len: u64) -> Result<Option<Vec<ClusterRun>>> {
        let wanted = len.div_ceil(self.geom.cluster_size);
        if wanted > self.geom.cluster_count {
            return Ok(None);
        }
        let most = self.pieces_left.min(self.limits.max_runlist_entries as u64);
        let mut runs: Vec<ClusterRun> = Vec::new();
        let mut cluster = first;
        for left in (0..wanted).rev() {
            if !self.geom.valid_cluster(cluster)
                || self.fat.read > self.limits.max_mft_scan_bytes
                || self.ctx.reads.stop.reached()
            {
                return Ok(None);
            }
            let room = (runs.len() as u64) < most;
            match runs.last_mut() {
                Some(run) if run.first.saturating_add(run.count) == cluster => run.count += 1,
                _ if room => runs.push(ClusterRun {
                    first: cluster,
                    count: 1,
                }),
                _ => return Ok(None),
            }
            let next = match self.fat.get(cluster) {
                Ok(next) => next,
                Err(error) if self.ctx.reads.on_read_error == OnReadError::Abort => {
                    return Err(error);
                }
                Err(_) => None,
            };
            match next {
                Some(end) if end >= FAT_EOC_MIN => return Ok((left == 0).then_some(runs)),
                Some(next) if left > 0 => cluster = u64::from(next),
                _ => return Ok(None),
            }
        }
        Ok(None)
    }

    /// D-827: note the clusters a deleted entry names: its chain, or one run.
    fn claim(&mut self, set: &FileSet, chain: Option<&[ClusterRun]>) {
        let whole = [ClusterRun {
            first: set.first_cluster,
            count: set.data_len.div_ceil(self.geom.cluster_size),
        }];
        for run in chain.unwrap_or(&whole) {
            if let Some(offset) = self.geom.cluster_phys(run.first) {
                let len = run.count.saturating_mul(self.geom.cluster_size);
                push_claim(&mut self.claims, offset, len);
            }
        }
    }

    /// How many of the first `needed` clusters of `runs` are in use now.
    fn overwritten_clusters(&self, runs: &[ClusterRun], needed: u64) -> Option<u64> {
        let bitmap = self.bitmap.as_deref()?;
        let mut left = needed.min(self.geom.cluster_count);
        let mut used = 0u64;
        for run in runs {
            let count = run.count.min(left);
            // D-607: bit `n` of the map is cluster `n + 2`; clusters 0 and 1
            // are not in it. Counted a byte at a time.
            let from = run.first.max(FIRST_DATA_CLUSTER);
            let to = run.first.saturating_add(count);
            used = used.saturating_add(super::count_set_bits(
                bitmap,
                from - FIRST_DATA_CLUSTER,
                to.saturating_sub(from),
            ));
            left -= count;
        }
        Some(used)
    }

    /// The first bytes of the file, when they carry a known signature:
    /// without one a deleted entry is only a guess.
    fn known_head(&self, start: u64, size: u64) -> Result<bool> {
        let readable = self.volume_end().saturating_sub(start).min(512).min(size);
        let head = if readable == 0 {
            Vec::new()
        } else {
            let want = usize::try_from(readable).unwrap_or(512);
            self.ctx
                .read_or_unreadable(start, want)?
                .unwrap_or_default()
        };
        Ok(FileType::head_is_known(&head))
    }

    fn deleted_file(
        &mut self,
        set: &FileSet,
        chain: Option<&[ClusterRun]>,
        record: Option<u64>,
    ) -> Result<Option<DeletedEntry>> {
        let limits = self.limits;
        let size = set.data_len;
        if size < limits.min_size || set.valid_len == 0 || set.valid_len > size {
            return Ok(None);
        }
        let Some(start) = self.geom.cluster_phys(set.first_cluster) else {
            return Ok(None);
        };
        if !self.known_head(start, size)? {
            return Ok(None);
        }
        let mut entry = DeletedEntry::new(METADATA_SOURCE);
        entry.name = set.name.clone();
        entry.mtime = dos_datetime(
            u16::try_from(set.modified >> 16).unwrap_or(0),
            u16::try_from(set.modified & 0xFFFF).unwrap_or(0),
        );
        entry.record_offset = record;
        let note = if set.flags & FLAG_NO_FAT_CHAIN != 0 {
            NOTE_NO_FAT_CHAIN
        } else if chain.is_some() {
            NOTE_CHAIN_KEPT
        } else {
            NOTE_CHAIN_ASSUMED
        };
        entry.notes.push(note.to_string());
        if !set.checksum_ok {
            entry.notes.push("entry_set_checksum_mismatch".to_string());
        }
        let whole = [ClusterRun {
            first: set.first_cluster,
            count: size.div_ceil(self.geom.cluster_size),
        }];
        let runs = chain.unwrap_or(&whole);
        let needed = size
            .min(limits.max_entry_bytes)
            .div_ceil(self.geom.cluster_size);
        match self.overwritten_clusters(runs, needed) {
            Some(count) => {
                entry.overwritten_clusters = count;
                if count > 0 {
                    entry.notes.push("bitmap_cluster_allocated".to_string());
                }
            }
            None => {
                entry.allocation_unknown = true;
                entry.notes.push("allocation_state_unknown".to_string());
            }
        }
        // Every cluster of a chain lies in the volume; a run may pass its end.
        let in_volume = if chain.is_some() {
            u64::MAX
        } else {
            self.volume_end().saturating_sub(start)
        };
        let readable = entry.clip_readable(size, in_volume, limits.max_entry_bytes);
        let initialized = set.valid_len.min(readable);
        self.push_pieces(&mut entry, runs, initialized);
        if set.valid_len < size {
            entry.notes.push("uninitialized_tail".to_string());
            let tail = readable.saturating_sub(initialized);
            if tail > 0 {
                entry.pieces.push(MetadataPiece {
                    kind: MetadataPieceKind::Sparse,
                    physical_start: None,
                    volume_offset: initialized,
                    length: tail,
                    resident_bytes: None,
                });
            }
        }
        Ok((!entry.pieces.is_empty()).then_some(entry))
    }

    /// The first `len` bytes of `runs` as pieces of the file.
    fn push_pieces(&self, entry: &mut DeletedEntry, runs: &[ClusterRun], len: u64) {
        let mut at = 0u64;
        for run in runs {
            let Some(start) = self.geom.cluster_phys(run.first) else {
                return;
            };
            let bytes = run.count.saturating_mul(self.geom.cluster_size);
            let length = bytes.min(len.saturating_sub(at));
            if length == 0 {
                return;
            }
            entry.pieces.push(MetadataPiece {
                kind: MetadataPieceKind::Physical,
                physical_start: Some(start),
                volume_offset: at,
                length,
                resident_bytes: None,
            });
            at = at.saturating_add(length);
        }
    }
}

/// Recover deleted `exFAT` file entry sets. Bounded in depth, entries and bytes.
pub fn deleted_entries(
    ctx: &VolumeCtx<'_>,
    boot: &[u8],
    limits: &MetadataLimits,
) -> Result<DeletedEntries> {
    let geom = parse_geometry(boot, ctx.offset, ctx.max_len)?;
    let mut fat = FatReader::new(ctx, &geom);
    let root = read_root_info(ctx, &geom, &mut fat, limits)?;
    let bitmap = read_bitmap(ctx, &geom, &mut fat, &root)
        .ok()
        .and_then(std::result::Result::ok);
    let root = DirRef {
        object: ObjectRef {
            first: geom.root_cluster,
            len: 0,
            contiguous: false,
        },
        depth: 0,
    };
    let mut walker = Walker {
        ctx,
        geom,
        limits,
        bitmap,
        fat,
        queue: VecDeque::from([root]),
        visited: BTreeSet::new(),
        out: Vec::new(),
        claims: Vec::new(),
        pieces_left: limits.max_work_bytes / PIECE_COST,
        work: 0,
        stats: MetadataScanStats::default(),
    };
    walker.run()?;
    walker.claims.sort_unstable_by_key(|claim| claim.offset);
    Ok(DeletedEntries {
        entries: walker.out,
        claims: walker.claims,
        scan: walker.stats,
    })
}

/// Bounded parser entry point for the `exfat_dir` fuzz target.
#[doc(hidden)]
pub fn deleted_entries_fuzz(
    boot: &[u8],
    image: &[u8],
    limits: &MetadataLimits,
) -> Vec<DeletedEntry> {
    let source = super::fat32::SliceSource { data: image };
    let ctx = VolumeCtx {
        source: &source,
        offset: 0,
        max_len: source.len(),
        partition_index: None,
        partition_type: None,
        reads: Default::default(),
        fat: None,
    };
    deleted_entries(&ctx, boot, limits)
        .unwrap_or_default()
        .entries
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn set_checksum_matches_the_specification_example_shape() {
        // The checksum ignores bytes 2 and 3 of the primary entry.
        let mut set = vec![0u8; 3 * ENTRY_LEN];
        set[0] = 0x85;
        set[1] = 2;
        let a = set_checksum(&set);
        set[2] = 0xAA;
        set[3] = 0x55;
        assert_eq!(set_checksum(&set), a);
        set[4] = 1;
        assert_ne!(set_checksum(&set), a);
    }

    fn bitmap_free_runs(bitmap: &[u8], clusters: u64) -> Vec<(u64, u64)> {
        let mut runs = Vec::new();
        for_each_free_run(bitmap, clusters, |start, end| {
            runs.push((start, end));
            Ok(())
        })
        .unwrap();
        runs
    }

    #[test]
    fn bitmap_runs_cover_partial_bytes_and_stop_at_the_cluster_count() {
        // Bits: used, free, free, used, four free, then a fully free byte (the
        // run continues across the byte boundary), then a fully used byte.
        let bitmap = [0b0000_1001u8, 0x00, 0xFF];
        let runs = bitmap_free_runs(&bitmap, 20);
        assert_eq!(runs, vec![(1, 3), (4, 16)]);
        // A run that would pass the cluster count is clamped to it.
        assert_eq!(bitmap_free_runs(&[0u8, 0u8], 11), vec![(0, 11)]);
        assert!(bitmap_free_runs(&[0xFF], 8).is_empty());
    }

    #[test]
    fn bitmap_used_maps_cluster_two_to_bit_zero() {
        let bitmap = [0b0000_0101u8];
        assert_eq!(bitmap_used(&bitmap, 2), Some(true));
        assert_eq!(bitmap_used(&bitmap, 3), Some(false));
        assert_eq!(bitmap_used(&bitmap, 4), Some(true));
        assert_eq!(bitmap_used(&bitmap, 1), None);
        assert_eq!(bitmap_used(&bitmap, 100), None);
    }

    #[test]
    fn hostile_boot_sectors_are_rejected_without_panicking() {
        assert!(!looks_like_exfat(&[0u8; 512]));
        let mut boot = vec![0u8; 512];
        boot[3..11].copy_from_slice(b"EXFAT   ");
        boot[510] = 0x55;
        boot[511] = 0xAA;
        assert!(looks_like_exfat(&boot));
        // Zero shifts, zero counts: every field check must bail.
        assert!(parse_geometry(&boot, 0, 1 << 20).is_err());
        boot[0x6C] = 9;
        boot[0x6E] = 1;
        assert!(parse_geometry(&boot, 0, 1 << 20).is_err());
        boot[20] = 1; // MustBeZero must stay zero
        assert!(!looks_like_exfat(&boot));
    }
}
