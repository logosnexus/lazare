#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
use super::layout::push_claim;
use super::{
    sanitize_name, DeletedEntries, DeletedEntry, FsInfo, FsKind, MetadataLimits, MetadataPiece,
    MetadataPieceKind, MetadataScanStats, VolumeCtx,
};
use crate::fs::push_free;
use crate::io::ImageSource;
use crate::signatures::FileType;
use crate::util::Extent;
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(super) mod orphans;

const FAT_BAD: u32 = 0x0FFF_FFF7;

fn le16(boot: &[u8], off: usize) -> u16 {
    let lo = boot.get(off).copied().unwrap_or(0);
    let hi = boot.get(off + 1).copied().unwrap_or(0);
    u16::from_le_bytes([lo, hi])
}

fn le32(boot: &[u8], off: usize) -> u32 {
    let b = [
        boot.get(off).copied().unwrap_or(0),
        boot.get(off + 1).copied().unwrap_or(0),
        boot.get(off + 2).copied().unwrap_or(0),
        boot.get(off + 3).copied().unwrap_or(0),
    ];
    u32::from_le_bytes(b)
}

/// Which FAT width a volume uses (the entry size of its allocation table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FatWidth {
    /// 12-bit entries (at most 4084 clusters).
    Fat12,
    /// 16-bit entries (at most 65524 clusters).
    Fat16,
    /// 32-bit entries, 28 of them significant.
    Fat32,
}

impl FatWidth {
    fn kind(self) -> FsKind {
        match self {
            Self::Fat12 => FsKind::Fat12,
            Self::Fat16 => FsKind::Fat16,
            Self::Fat32 => FsKind::Fat32,
        }
    }

    fn source(self) -> &'static str {
        match self {
            Self::Fat12 => "fat12_dir_entry",
            Self::Fat16 => "fat16_dir_entry",
            Self::Fat32 => "fat32_dir_entry",
        }
    }
}

/// A parsed volume geometry plus what only FAT12/16 add: the FAT width and the
/// fixed root directory region that sits before the data area.
struct FatLayout {
    geom: Fat32Geometry,
    width: FatWidth,
    /// Absolute offset and size of the fixed FAT12/16 root directory; zero for FAT32.
    root_dir_offset: u64,
    root_dir_bytes: u64,
}

struct Fat32Geometry {
    bps: u32,
    spc: u32,
    reserved: u32,
    num_fats: u32,
    fat_size: u64,
    total_from_boot: u64,
    available_sectors: u64,
    total_sectors: u64,
    data_start_sector: u64,
    data_start_byte: u64,
    total_clusters: u64,
    cluster_size: u64,
    fat_bytes_needed: u64,
    fat_offset: u64,
    volume_len: u64,
    root_cluster: u64,
    serial: u32,
    /// D-700: the FAT copy `BPB_ExtFlags` names as the only one kept up to
    /// date, when mirroring is disabled (FAT32 only).
    active_fat: Option<u32>,
}

fn parse_geometry(boot: &[u8], offset: u64, max_len: u64) -> Result<Fat32Geometry> {
    if boot.len() < 512 {
        bail!("FAT32: boot sector is shorter than 512 bytes");
    }
    let bps = u32::from(le16(boot, 0x0b));
    let spc = u32::from(boot.get(0x0d).copied().unwrap_or(0));
    let reserved = u32::from(le16(boot, 0x0e));
    let num_fats = u32::from(boot.get(0x10).copied().unwrap_or(0));
    let total16 = u64::from(le16(boot, 0x13));
    let total32 = u64::from(le32(boot, 0x20));
    let fat_size = u64::from(le32(boot, 0x24));
    let root_cluster = u64::from(le32(boot, 0x2c));
    let serial = le32(boot, 0x43);
    let ext_flags = le16(boot, 0x28);

    if !(512..=4096).contains(&bps) || !bps.is_power_of_two() {
        bail!("FAT32: invalid bytes/sector {bps}");
    }
    if spc == 0 || spc > 128 || !spc.is_power_of_two() {
        bail!("FAT32: invalid sectors/cluster {spc}");
    }
    if reserved == 0 || num_fats == 0 || num_fats > 4 {
        bail!("FAT32: invalid reserved/FAT count");
    }
    if fat_size == 0 {
        bail!("FAT32: zero FAT size");
    }

    let cluster_size = u64::from(bps) * u64::from(spc);
    let total_from_boot = if total32 != 0 { total32 } else { total16 };
    if total_from_boot == 0 {
        bail!("FAT32: total sector count is zero");
    }
    let available_sectors = max_len / u64::from(bps);
    let total_sectors = total_from_boot.min(available_sectors);
    let data_start_sector = u64::from(reserved)
        + u64::from(num_fats)
            .checked_mul(fat_size)
            .context("FAT32: FAT area overflow")?;
    if data_start_sector >= total_sectors {
        bail!("FAT32: data region starts beyond end of volume");
    }
    let data_sectors = total_sectors - data_start_sector;
    let total_clusters = data_sectors / u64::from(spc);
    if total_clusters == 0 {
        bail!("FAT32: volume has no data clusters");
    }
    if total_clusters > 0x0FFF_FFF5 {
        bail!("FAT32: cluster count {total_clusters} exceeds FAT32 limit");
    }
    // D-493: the root directory is a cluster chain in the data area. Entries
    // 0 and 1 are reserved, so a root at 0 or 1 (or past the declared data
    // area) could never be read, and the volume would look empty.
    let declared_clusters = total_from_boot.saturating_sub(data_start_sector) / u64::from(spc);
    if root_cluster < 2 || root_cluster >= declared_clusters.saturating_add(2) {
        bail!("FAT32: root directory cluster {root_cluster} is outside the data area");
    }
    // D-604: the FAT is read, and the directories walked, only as far as the
    // image holds clusters; a root past them would be reported as "marked
    // free" by the FAT check, so name the real cause.
    if root_cluster >= total_clusters.saturating_add(2) {
        bail!(
            "FAT32: root directory cluster {root_cluster} lies beyond the readable image \
             ({total_clusters} of {declared_clusters} clusters are present)"
        );
    }

    let fat_entries = total_clusters
        .checked_add(2)
        .context("FAT32: cluster count overflow")?;
    let fat_bytes_needed = fat_entries
        .checked_mul(4)
        .context("FAT32: FAT size overflow")?;
    let fat_area_bytes = fat_size
        .checked_mul(u64::from(bps))
        .context("FAT32: FAT size overflow")?;
    if fat_bytes_needed > fat_area_bytes {
        bail!(
            "FAT32: FAT is too small ({fat_area_bytes} bytes available, {fat_bytes_needed} needed)"
        );
    }
    if fat_bytes_needed > 512 * 1024 * 1024 {
        bail!("FAT32: FAT larger than 512 MiB is not supported");
    }
    let fat_offset = offset
        .checked_add(u64::from(reserved) * u64::from(bps))
        .context("FAT32: FAT offset overflow")?;
    let data_start_byte = offset
        .checked_add(data_start_sector * u64::from(bps))
        .context("FAT32: data offset overflow")?;

    Ok(Fat32Geometry {
        bps,
        spc,
        reserved,
        num_fats,
        fat_size,
        total_from_boot,
        available_sectors,
        total_sectors,
        data_start_sector,
        data_start_byte,
        total_clusters,
        cluster_size,
        fat_bytes_needed,
        fat_offset,
        volume_len: total_sectors * u64::from(bps),
        root_cluster,
        serial,
        active_fat: (ext_flags & 0x80 != 0).then_some(u32::from(ext_flags & 0x0F)),
    })
}

fn fat_free_extents(
    fat: &[u8],
    data_start_byte: u64,
    total_clusters: u64,
    cluster_size: u64,
) -> Result<(u64, u64, Vec<Extent>)> {
    let mut free_clusters = 0u64;
    let mut bad_clusters = 0u64;
    let mut extents: Vec<Extent> = Vec::new();
    let mut run: Option<(u64, u64, u64)> = None; // (physical start, first cluster, next cluster)

    for cluster in 2..(total_clusters + 2) {
        let index = (cluster as usize)
            .checked_mul(4)
            .context("FAT32: FAT entry index overflow")?;
        let raw = u32::from_le_bytes(
            fat.get(index..index + 4)
                .context("FAT32: FAT entry outside the table")?
                .try_into()
                .context("FAT32: invalid FAT entry")?,
        ) & 0x0FFF_FFFF;
        if raw == 0 {
            free_clusters += 1;
            let phys = data_start_byte
                .checked_add((cluster - 2).saturating_mul(cluster_size))
                .context("FAT32: cluster offset overflow")?;
            match run {
                Some((start, first, next)) if next == cluster => {
                    run = Some((start, first, cluster + 1));
                }
                Some((start, first, next)) => {
                    let len = (next - first) * cluster_size;
                    push_free(&mut extents, Extent { offset: start, len })?;
                    run = Some((phys, cluster, cluster + 1));
                }
                None => run = Some((phys, cluster, cluster + 1)),
            }
        } else if raw == FAT_BAD {
            bad_clusters += 1;
            if let Some((start, first, next)) = run.take() {
                push_free(
                    &mut extents,
                    Extent {
                        offset: start,
                        len: (next - first) * cluster_size,
                    },
                )?;
            }
        } else if let Some((start, first, next)) = run.take() {
            push_free(
                &mut extents,
                Extent {
                    offset: start,
                    len: (next - first) * cluster_size,
                },
            )?;
        }
    }
    if let Some((start, first, next)) = run.take() {
        push_free(
            &mut extents,
            Extent {
                offset: start,
                len: (next - first) * cluster_size,
            },
        )?;
    }
    Ok((free_clusters, bad_clusters, extents))
}

fn clamp_free_extents(
    mut extents: Vec<Extent>,
    volume_offset: u64,
    volume_len: u64,
) -> Vec<Extent> {
    // Clamp to the image (paranoia around a malformed total-sector field).
    let vol_end = volume_offset.saturating_add(volume_len);
    for e in &mut extents {
        let end = e.end().min(vol_end);
        e.len = end.saturating_sub(e.offset);
    }
    extents.retain(|e| e.len > 0);
    crate::util::merge_extents(extents)
}

fn fat32_details(geom: &Fat32Geometry, bad_clusters: u64) -> BTreeMap<String, String> {
    let mut details = BTreeMap::new();
    details.insert("total_sectors".into(), geom.total_sectors.to_string());
    details.insert("reserved_sectors".into(), geom.reserved.to_string());
    details.insert("fat_count".into(), geom.num_fats.to_string());
    details.insert("fat_size_sectors".into(), geom.fat_size.to_string());
    details.insert(
        "data_start_sector".into(),
        geom.data_start_sector.to_string(),
    );
    details.insert("root_cluster".into(), geom.root_cluster.to_string());
    details.insert("bad_clusters".into(), bad_clusters.to_string());
    details.insert("volume_serial".into(), format!("{:08X}", geom.serial));
    if geom.total_from_boot > geom.available_sectors {
        details.insert(
            "warning".into(),
            format!(
                "total_sectors clamped from {} to {}",
                geom.total_from_boot, geom.total_sectors
            ),
        );
    }
    details
}

/// D-174 (M1): why a FAT32 table cannot be trusted, or `None` when it looks
/// like a FAT.  Entry 0 carries the media descriptor (0xF0 or more) and the
/// root directory's first cluster is in use; a zeroed or foreign area fails
/// both, and treating it as a FAT would mark the whole volume free.
fn fat32_table_problem(fat: &[u8], root_cluster: u64) -> Option<String> {
    let entry = |cluster: u64| -> Option<u32> {
        let at = usize::try_from(cluster.checked_mul(4)?).ok()?;
        let bytes: [u8; 4] = fat.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes) & 0x0FFF_FFFF)
    };
    match entry(0) {
        Some(first) if first & 0xFF >= 0xF0 => {}
        _ => return Some("the first FAT entry is not a media descriptor".into()),
    }
    match entry(root_cluster) {
        Some(0) | None => Some(format!(
            "the root directory cluster {root_cluster} is marked free"
        )),
        Some(_) => None,
    }
}

/// D-700: the FAT a volume is read through, chosen among its copies.
struct FatChoice {
    /// The table as 32-bit little-endian entries, whatever the on-disk width.
    table: Vec<u8>,
    /// Which copy was used and why, when it is not the first (`fat_copy`).
    note: Option<String>,
    /// Why the table cannot say which clusters are free: two copies that
    /// both look like a FAT disagree, and nothing tells which one is right.
    disagree: Option<String>,
}

/// D-700: how another FAT copy compares with the one in use.
enum CopyCheck {
    /// Same value for every cluster.
    Agrees,
    /// Unreadable or no FAT (no media descriptor, root cluster free): it can
    /// neither confirm nor contradict the copy in use.
    Unusable,
    /// `entries` cluster entries differ, the first at cluster `first`.
    Differs { entries: u64, first: u64 },
}

/// D-700: bytes of a FAT32 copy compared per read, so a second copy never
/// doubles the memory the table takes.
const FAT_COMPARE_SLICE: usize = 4 * 1024 * 1024;

fn fat_copy_offset(geom: &Fat32Geometry, copy: u32) -> Result<u64> {
    geom.fat_offset
        .checked_add(
            u64::from(copy).saturating_mul(geom.fat_size.saturating_mul(u64::from(geom.bps))),
        )
        .context("FAT: FAT copy offset overflow")
}

/// Why a FAT12/16 table (on-disk bytes) is no FAT, or `None`. The first FAT
/// entry carries the media descriptor (0xF0 or more) in its low byte; a
/// zeroed or foreign area is no FAT table, whatever the boot sector claims.
fn legacy_table_problem(raw: &[u8]) -> Option<String> {
    raw.first()
        .is_none_or(|media| *media < 0xF0)
        .then(|| "the first FAT entry is not a media descriptor".to_string())
}

/// Read one copy whole, as 32-bit entries; `Ok(Err(problem))` when it is no FAT.
fn read_fat_copy(
    ctx: &VolumeCtx<'_>,
    layout: &FatLayout,
    copy: u32,
) -> Result<std::result::Result<Vec<u8>, String>> {
    let geom = &layout.geom;
    let len = usize::try_from(geom.fat_bytes_needed).context("FAT: table too large")?;
    let at = fat_copy_offset(geom, copy)?;
    let raw = ctx
        .read_vec(at, len)
        .with_context(|| format!("FAT: cannot read FAT at byte {at}"))?;
    Ok(match layout.width {
        FatWidth::Fat32 => match fat32_table_problem(&raw, geom.root_cluster) {
            None => Ok(raw),
            Some(problem) => Err(problem),
        },
        width => match legacy_table_problem(&raw) {
            None => Ok(normalise_legacy_fat(&raw, width, geom.total_clusters)?),
            Some(problem) => Err(problem),
        },
    })
}

/// D-700: count the data-cluster entries (cluster 2 on; 0 and 1 hold the
/// media descriptor and the dirty flags) whose 28-bit values differ between
/// `a` and `b`, two runs of 32-bit entries that start at cluster `base`.
fn count_differences(a: &[u8], b: &[u8], base: u64, diff: &mut (u64, Option<u64>)) {
    for (index, (x, y)) in a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .enumerate()
    {
        let cluster = base.saturating_add(index as u64);
        if cluster >= 2
            && u32::from_le_bytes(*x) & 0x0FFF_FFFF != u32::from_le_bytes(*y) & 0x0FFF_FFFF
        {
            diff.0 = diff.0.saturating_add(1);
            diff.1.get_or_insert(cluster);
        }
    }
}

/// D-700: compare copy `copy` with `table`, the copy in use.
fn check_fat_copy(
    ctx: &VolumeCtx<'_>,
    layout: &FatLayout,
    copy: u32,
    table: &[u8],
) -> Result<CopyCheck> {
    let geom = &layout.geom;
    let mut diff = (0u64, None);
    if layout.width == FatWidth::Fat32 {
        // Read in slices: the copy in use is already held, and up to 512 MiB.
        let Ok(at) = fat_copy_offset(geom, copy) else {
            return Ok(CopyCheck::Unusable);
        };
        let root_at = usize::try_from(geom.root_cluster.saturating_mul(4)).unwrap_or(usize::MAX);
        let mut root_used = false;
        let mut done = 0usize;
        while done < table.len() {
            let want = FAT_COMPARE_SLICE.min(table.len() - done);
            let Some(mine) = table.get(done..done.saturating_add(want)) else {
                break;
            };
            let Ok(theirs) = ctx.read_vec(at.saturating_add(done as u64), want) else {
                return Ok(CopyCheck::Unusable);
            };
            if done == 0 && theirs.first().is_none_or(|media| *media < 0xF0) {
                return Ok(CopyCheck::Unusable);
            }
            if let Some(entry) = root_at
                .checked_sub(done)
                .and_then(|off| theirs.get(off..off.checked_add(4)?))
            {
                root_used = <[u8; 4]>::try_from(entry)
                    .is_ok_and(|raw| u32::from_le_bytes(raw) & 0x0FFF_FFFF != 0);
            }
            if mine != theirs.as_slice() {
                count_differences(mine, &theirs, (done / 4) as u64, &mut diff);
            }
            done = done.saturating_add(want);
        }
        if !root_used {
            return Ok(CopyCheck::Unusable);
        }
    } else {
        // FAT12/16 tables are at most 128 KiB: read and expand the copy whole.
        let Ok(Ok(theirs)) = read_fat_copy(ctx, layout, copy) else {
            return Ok(CopyCheck::Unusable);
        };
        count_differences(table, &theirs, 0, &mut diff);
    }
    Ok(match diff {
        (0, _) | (_, None) => CopyCheck::Agrees,
        (entries, Some(first)) => CopyCheck::Differs { entries, first },
    })
}

/// D-700 (review 2026-12-23, N3): read the FAT through every copy.
///
/// The first copy that looks like a FAT ([`fat32_table_problem`], or the
/// media descriptor for FAT12/16) is used (D-174: a damaged primary falls
/// back to the next copy); every other copy that looks like a FAT is then
/// compared with it. A first copy that keeps its first entries but lost the
/// rest of its chains used to be trusted and report live files as free;
/// when two copies disagree nothing says which is right, so the choice says
/// so and the caller marks allocation unknown. With FAT32 mirroring disabled
/// only the active copy is current, so it is read first and not compared.
fn choose_fat(ctx: &VolumeCtx<'_>, layout: &FatLayout) -> Result<FatChoice> {
    let geom = &layout.geom;
    let copies = geom.num_fats.max(1);
    let active = geom.active_fat.filter(|&a| a < copies);
    let mut order: Vec<u32> = active.into_iter().collect();
    order.extend((0..copies).filter(|&c| Some(c) != active));
    let mut first_problem: Option<String> = None;
    let mut chosen = None;
    for &copy in &order {
        match read_fat_copy(ctx, layout, copy)? {
            Ok(table) => {
                chosen = Some((copy, table));
                break;
            }
            Err(problem) => {
                first_problem.get_or_insert(format!("copy {}: {problem}", copy + 1));
            }
        }
    }
    let Some((copy, table)) = chosen else {
        let problem = first_problem.unwrap_or_default();
        match layout.width {
            FatWidth::Fat32 => bail!(
                "FAT32: the FAT at byte {} is not a valid table ({problem})",
                geom.fat_offset
            ),
            _ => bail!(
                "FAT12/16: the FAT at byte {} is not a valid table: the first FAT entry \
                 is not a media descriptor ({problem})",
                geom.fat_offset
            ),
        }
    };
    let note = if Some(copy) == active && copy != 0 {
        Some(format!(
            "FAT copy {} used: mirroring is disabled and it is the active FAT",
            copy + 1
        ))
    } else if Some(copy) == order.first().copied() {
        None
    } else {
        Some(format!(
            "FAT copy {} used: {}",
            copy + 1,
            first_problem.unwrap_or_default()
        ))
    };
    let mut disagree = None;
    if active.is_none() {
        for other in (0..copies).filter(|&c| c != copy) {
            if let CopyCheck::Differs { entries, first } =
                check_fat_copy(ctx, layout, other, &table)?
            {
                let (low, high) = (copy.min(other) + 1, copy.max(other) + 1);
                disagree = Some(format!(
                    "FAT copies {low} and {high} disagree on {entries} cluster entries \
                     (the first at cluster {first})"
                ));
                break;
            }
        }
    }
    Ok(FatChoice {
        table,
        note,
        disagree,
    })
}

/// What [`parse`] and [`parse_legacy`] report from the FAT: the table kept
/// for the metadata pass, the free clusters and extents, and the details.
/// D-700: when the copies disagree the volume is kept with allocation
/// unknown, no cluster counted as free, and no table is kept, so the
/// metadata pass reads the copies again and finds the same disagreement.
#[allow(clippy::type_complexity)]
fn allocation_from_fat(
    ctx: &VolumeCtx<'_>,
    layout: &FatLayout,
) -> Result<(
    Option<std::sync::Arc<[u8]>>,
    u64,
    Vec<Extent>,
    BTreeMap<String, String>,
)> {
    let geom = &layout.geom;
    let choice = choose_fat(ctx, layout)?;
    let (free_clusters, bad_clusters, extents) = fat_free_extents(
        &choice.table,
        geom.data_start_byte,
        geom.total_clusters,
        geom.cluster_size,
    )?;
    let mut details = fat32_details(geom, bad_clusters);
    if let Some(note) = choice.note {
        details.insert("fat_copy".into(), note);
    }
    if let Some(why) = &choice.disagree {
        super::mark_allocation_unknown(&mut details, why);
        return Ok((None, 0, Vec::new(), details));
    }
    let extents = clamp_free_extents(extents, ctx.offset, geom.volume_len);
    Ok((Some(choice.table.into()), free_clusters, extents, details))
}

/// Parse a FAT12/16/32 volume and return filesystem metadata/extents.
pub fn parse(ctx: &VolumeCtx<'_>, boot: &[u8]) -> Result<FsInfo> {
    let layout = FatLayout {
        geom: parse_geometry(boot, ctx.offset, ctx.max_len)?,
        width: FatWidth::Fat32,
        root_dir_offset: 0,
        root_dir_bytes: 0,
    };
    let geom = &layout.geom;
    let (fat_cache, free_clusters, extents, details) = allocation_from_fat(ctx, &layout)?;
    let label = String::from_utf8_lossy(boot.get(0x47..0x52).unwrap_or(&[]))
        .trim_end_matches([' ', '\0'])
        .to_string();

    Ok(FsInfo {
        kind: FsKind::Fat32,
        offset: ctx.offset,
        length: geom.volume_len,
        bytes_per_sector: geom.bps,
        sectors_per_cluster: geom.spc,
        cluster_size: geom.cluster_size,
        data_start: geom.data_start_byte,
        total_clusters: geom.total_clusters,
        free_clusters,
        free_extents: extents,
        partition_index: ctx.partition_index,
        partition_type: ctx.partition_type.clone(),
        label: Some(label),
        details,
        fat_cache,
        boot_at: None,
    })
}

/// True when the BPB describes a FAT12/16 volume (fixed root directory and a
/// 16-bit FAT size), which FAT32 formatting forbids.
#[must_use]
pub fn is_legacy_bpb(boot: &[u8]) -> bool {
    le16(boot, 0x11) != 0 && le16(boot, 0x16) != 0
}

/// Cheap plausibility test for a FAT12/16 boot sector; it runs after the FAT32
/// and NTFS tests have declined the sector.
#[must_use]
pub fn looks_like_legacy_fat(boot: &[u8]) -> bool {
    let bps = le16(boot, 0x0b);
    let spc = boot.get(0x0d).copied().unwrap_or(0);
    let fats = boot.get(0x10).copied().unwrap_or(0);
    boot.get(510..512) == Some(&[0x55, 0xAA])
        && matches!(bps, 512 | 1024 | 2048 | 4096)
        && spc != 0
        && spc.is_power_of_two()
        && le16(boot, 0x0e) != 0
        && (1..=4).contains(&fats)
        && is_legacy_bpb(boot)
        && (le16(boot, 0x13) != 0 || le32(boot, 0x20) != 0)
        && boot.get(0x15).is_some_and(|media| *media >= 0xF0)
}

fn parse_geometry_legacy(boot: &[u8], offset: u64, max_len: u64) -> Result<FatLayout> {
    if boot.len() < 512 {
        bail!("FAT12/16: boot sector is shorter than 512 bytes");
    }
    let bps = u32::from(le16(boot, 0x0b));
    let spc = u32::from(boot.get(0x0d).copied().unwrap_or(0));
    let reserved = u32::from(le16(boot, 0x0e));
    let num_fats = u32::from(boot.get(0x10).copied().unwrap_or(0));
    let root_entries = u64::from(le16(boot, 0x11));
    let total16 = u64::from(le16(boot, 0x13));
    let total32 = u64::from(le32(boot, 0x20));
    let fat_size = u64::from(le16(boot, 0x16));
    if !(512..=4096).contains(&bps) || !bps.is_power_of_two() {
        bail!("FAT12/16: invalid bytes/sector {bps}");
    }
    if spc == 0 || spc > 128 || !spc.is_power_of_two() {
        bail!("FAT12/16: invalid sectors/cluster {spc}");
    }
    if reserved == 0 || num_fats == 0 || num_fats > 4 || fat_size == 0 || root_entries == 0 {
        bail!("FAT12/16: invalid reserved/FAT/root-directory fields");
    }
    let total_from_boot = if total16 != 0 { total16 } else { total32 };
    if total_from_boot == 0 {
        bail!("FAT12/16: total sector count is zero");
    }
    let bps64 = u64::from(bps);
    let root_bytes = root_entries * 32;
    let root_sectors = root_bytes.div_ceil(bps64);
    let fat_sectors = u64::from(num_fats)
        .checked_mul(fat_size)
        .context("FAT12/16: FAT area overflow")?;
    let root_sector = u64::from(reserved) + fat_sectors;
    let data_start_sector = root_sector + root_sectors;
    if data_start_sector >= total_from_boot {
        bail!("FAT12/16: data region starts beyond end of volume");
    }
    // D-135 (review bug 1): the FAT width is a property of the
    // volume, so it is decided from the cluster count the boot sector
    // declares, as Microsoft's rule says.  A truncated image keeps its FAT16
    // table width; only the clusters that are actually present are read.
    let declared_clusters = (total_from_boot - data_start_sector) / u64::from(spc);
    if declared_clusters == 0 {
        bail!("FAT12/16: volume has no data clusters");
    }
    let width = if declared_clusters < 4085 {
        FatWidth::Fat12
    } else if declared_clusters < 65525 {
        FatWidth::Fat16
    } else {
        bail!("FAT12/16: {declared_clusters} clusters is too many for FAT16");
    };
    let table_bytes = |clusters: u64| {
        let entries = clusters + 2;
        match width {
            FatWidth::Fat12 => (entries * 3).div_ceil(2),
            _ => entries * 2,
        }
    };
    let declared_bytes = table_bytes(declared_clusters);
    if declared_bytes > fat_size * bps64 {
        bail!(
            "FAT12/16: FAT is too small ({} bytes, {declared_bytes} needed)",
            fat_size * bps64
        );
    }
    // Only now clamp to the image: the extents and the FAT read cover the
    // clusters that the image really holds.
    let available_sectors = max_len / bps64;
    let total_sectors = total_from_boot.min(available_sectors);
    if data_start_sector >= total_sectors {
        bail!("FAT12/16: data region starts beyond end of volume");
    }
    let total_clusters = (total_sectors - data_start_sector) / u64::from(spc);
    if total_clusters == 0 {
        bail!("FAT12/16: volume has no data clusters");
    }
    let raw_bytes = table_bytes(total_clusters);
    let cluster_size = bps64 * u64::from(spc);
    let base = |sector: u64| {
        offset
            .checked_add(sector * bps64)
            .context("FAT12/16: offset overflow")
    };
    Ok(FatLayout {
        width,
        root_dir_offset: base(root_sector)?,
        root_dir_bytes: root_bytes,
        geom: Fat32Geometry {
            bps,
            spc,
            reserved,
            num_fats,
            fat_size,
            total_from_boot,
            available_sectors,
            total_sectors,
            data_start_sector,
            data_start_byte: base(data_start_sector)?,
            total_clusters,
            cluster_size,
            fat_bytes_needed: raw_bytes,
            fat_offset: base(u64::from(reserved))?,
            volume_len: total_sectors * bps64,
            root_cluster: 0,
            serial: le32(boot, 0x27),
            active_fat: None,
        },
    })
}

/// Geometry for either family: the legacy BPB when it describes FAT12/16.
fn layout_for(boot: &[u8], offset: u64, max_len: u64) -> Result<FatLayout> {
    if is_legacy_bpb(boot) {
        return parse_geometry_legacy(boot, offset, max_len);
    }
    Ok(FatLayout {
        geom: parse_geometry(boot, offset, max_len)?,
        width: FatWidth::Fat32,
        root_dir_offset: 0,
        root_dir_bytes: 0,
    })
}

fn legacy_entry(raw: &[u8], width: FatWidth, cluster: usize) -> Option<u32> {
    let value = match width {
        FatWidth::Fat12 => {
            let at = cluster.checked_add(cluster / 2)?;
            let pair = u16::from(*raw.get(at)?) | u16::from(*raw.get(at + 1)?) << 8;
            u32::from(if cluster.is_multiple_of(2) {
                pair & 0x0FFF
            } else {
                pair >> 4
            })
        }
        _ => {
            let at = cluster.checked_mul(2)?;
            u32::from(u16::from_le_bytes([*raw.get(at)?, *raw.get(at + 1)?]))
        }
    };
    let (bad, eoc) = match width {
        FatWidth::Fat12 => (0x0FF7, 0x0FF8),
        _ => (0xFFF7, 0xFFF8),
    };
    Some(if value == bad {
        FAT_BAD
    } else if value >= eoc {
        0x0FFF_FFFF
    } else {
        value
    })
}

/// Expand a packed FAT12/16 table into the 32-bit layout the FAT32 code reads.
fn normalise_legacy_fat(raw: &[u8], width: FatWidth, total_clusters: u64) -> Result<Vec<u8>> {
    let entries = usize::try_from(total_clusters.saturating_add(2)).context("FAT12/16: size")?;
    let mut out = Vec::new();
    out.try_reserve_exact(entries.saturating_mul(4))
        .context("FAT12/16: cannot reserve the FAT table")?;
    for cluster in 0..entries {
        let value =
            legacy_entry(raw, width, cluster).context("FAT12/16: FAT entry outside the table")?;
        out.extend_from_slice(&value.to_le_bytes());
    }
    Ok(out)
}

/// Parse a FAT12 or FAT16 volume.
pub fn parse_legacy(ctx: &VolumeCtx<'_>, boot: &[u8]) -> Result<FsInfo> {
    let layout = parse_geometry_legacy(boot, ctx.offset, ctx.max_len)?;
    let geom = &layout.geom;
    let (fat_cache, free_clusters, extents, mut details) = allocation_from_fat(ctx, &layout)?;
    details.insert("fat_width".into(), layout.width.kind().to_string());
    details.insert(
        "root_entries".into(),
        (layout.root_dir_bytes / 32).to_string(),
    );
    details.remove("root_cluster");
    let label = String::from_utf8_lossy(boot.get(0x2b..0x36).unwrap_or(&[]))
        .trim_end_matches([' ', '\0'])
        .to_string();
    Ok(FsInfo {
        kind: layout.width.kind(),
        offset: ctx.offset,
        length: geom.volume_len,
        bytes_per_sector: geom.bps,
        sectors_per_cluster: geom.spc,
        cluster_size: geom.cluster_size,
        data_start: geom.data_start_byte,
        total_clusters: geom.total_clusters,
        free_clusters,
        free_extents: extents,
        partition_index: ctx.partition_index,
        partition_type: ctx.partition_type.clone(),
        label: Some(label),
        details,
        fat_cache,
        boot_at: None,
    })
}

fn le16_at(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([
        buf.get(off).copied().unwrap_or(0),
        buf.get(off.saturating_add(1)).copied().unwrap_or(0),
    ])
}

fn le32_at(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([
        buf.get(off).copied().unwrap_or(0),
        buf.get(off.saturating_add(1)).copied().unwrap_or(0),
        buf.get(off.saturating_add(2)).copied().unwrap_or(0),
        buf.get(off.saturating_add(3)).copied().unwrap_or(0),
    ])
}

fn fat_value(fat: &[u8], cluster: u64) -> Option<u32> {
    let index = usize::try_from(cluster).ok()?.checked_mul(4)?;
    let end = index.checked_add(4)?;
    let bytes: [u8; 4] = fat.get(index..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes) & 0x0FFF_FFFF)
}

/// Count reused clusters in the contiguous run assumed for a deleted file.
///
/// Every FAT entry is checked, including end-of-chain values: any non-zero
/// entry means the cluster now belongs to another file. The second return value
/// is the number of contiguous reused runs, used for one note per run.
fn reused_clusters(
    fat: &[u8],
    start: u64,
    size: u64,
    cluster_size: u64,
    total_clusters: u64,
) -> (u64, u64) {
    if cluster_size == 0 || start < 2 {
        return (0, 0);
    }
    let wanted = size.div_ceil(cluster_size);
    let available = total_clusters.saturating_add(2).saturating_sub(start);
    let mut overwritten = 0u64;
    let mut runs = 0u64;
    let mut previous = false;
    // D-607: one walk over the FAT's entries for the run, not an index
    // computation and bounds check per cluster.
    let take = usize::try_from(wanted.min(available)).unwrap_or(usize::MAX);
    let entries = usize::try_from(start)
        .ok()
        .and_then(|s| s.checked_mul(4))
        .and_then(|at| fat.get(at..))
        .unwrap_or(&[]);
    for raw in entries.as_chunks::<4>().0.iter().take(take) {
        let foreign = u32::from_le_bytes(*raw) & 0x0FFF_FFFF != 0;
        if foreign {
            overwritten = overwritten.saturating_add(1);
            if !previous {
                runs = runs.saturating_add(1);
            }
        }
        previous = foreign;
    }
    (overwritten, runs)
}

pub(super) fn dos_datetime(date: u16, time: u16) -> Option<String> {
    let year = 1980u32.saturating_add(u32::from(date >> 9));
    let month = (date >> 5) & 0x0F;
    let day = date & 0x1F;
    let hour = (time >> 11) & 0x1F;
    let minute = (time >> 5) & 0x3F;
    let second = (time & 0x1F).saturating_mul(2);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

/// The checksum of an 8.3 name that each slot of its long name carries.
///
/// D-830: the FAT specification rotates the sum to the right. It was rotated
/// to the left here and in the tests, which agreed with each other and with
/// no volume.
fn lfn_checksum(short: &[u8]) -> u8 {
    short
        .iter()
        .take(11)
        .fold(0u8, |sum, byte| sum.rotate_right(1).wrapping_add(*byte))
}

/// Legal first bytes of an 8.3 name at the moment it was deleted.
///
/// `0xE5` is the deletion marker itself and `0x00` marks an empty slot.
/// Restricting the brute-force inversion to this set keeps a corrupted LFN
/// checksum from being "explained" by an impossible short-name byte.
fn plausible_short_first(byte: u8) -> bool {
    byte.is_ascii_uppercase()
        || byte.is_ascii_lowercase()
        || byte.is_ascii_digit()
        || matches!(
            byte,
            b'$' | b'%'
                | b'\''
                | b'-'
                | b'_'
                | b'@'
                | b'~'
                | b'`'
                | b'{'
                | b'}'
                | b'!'
                | b'#'
                | b'&'
                | b'('
                | b')'
                | b'^'
        )
        || byte >= 0x80
}

/// Recover the original 8.3 name from the bytes left after deletion.
///
/// FAT replaces byte 0 with `0xE5` but keeps the other ten bytes. The LFN
/// checksum is over the original eleven bytes; the rotate/add checksum is
/// invertible in byte 0, so a plausible candidate is unique when the LFN is
/// genuine. An implausible or ambiguous candidate means the LFN is unbound.
fn original_short_name(stored: &[u8], lfn_sum: u8) -> Option<Vec<u8>> {
    let rest = stored.get(1..11)?;
    if stored.first().copied() != Some(0xE5) {
        return Some(stored.to_vec());
    }
    let mut found = None;
    let mut matches = 0usize;
    for first in 0u8..=u8::MAX {
        if !plausible_short_first(first) {
            continue;
        }
        let mut candidate = Vec::with_capacity(11);
        candidate.push(first);
        candidate.extend_from_slice(rest);
        if lfn_checksum(&candidate) == lfn_sum {
            matches = matches.saturating_add(1);
            found = Some(candidate);
            if matches > 1 {
                return None;
            }
        }
    }
    found
}

/// Decode LFN slots in physical order; they are one set (D-603), so all
/// carry the same checksum.
///
/// FAT stores long-name slots in descending sequence (`0x40` marks the first,
/// highest slot), so reversing the physical order yields the original UTF-16
/// string. Deleted slots have byte 0 overwritten with `0xE5`, which destroys
/// their sequence byte; physical order is the only reliable ordering left.
fn decode_lfn(parts: &[(u8, Vec<u16>, u8)], limit: usize) -> Option<(String, u8)> {
    let checksum = parts.last().map(|part| part.2)?;
    let mut units = Vec::new();
    for (_, chars, _) in parts.iter().rev() {
        units.extend(chars.iter().copied());
    }
    units.retain(|u| *u != 0 && *u != 0xFFFF);
    if units.is_empty() {
        return None;
    }
    let raw = String::from_utf16_lossy(&units);
    sanitize_name(&raw, limit).map(|name| (name, checksum))
}

/// An 8.3 name as it is shown. Bits 3 and 4 of `case`, the entry's byte 12,
/// say that the name before or after the dot is in lower case (D-830):
/// Windows writes no long name where that is all it would add.
fn short_display_name(raw: &[u8], case: u8, limit: usize) -> Option<String> {
    let mut base = Vec::new();
    for byte in raw.iter().take(8) {
        if *byte == 0 || *byte == 0x20 {
            break;
        }
        base.push(if *byte == 0xE5 { b'_' } else { *byte });
    }
    let mut ext = Vec::new();
    for byte in raw.iter().skip(8).take(3) {
        if *byte == 0 || *byte == 0x20 {
            break;
        }
        ext.push(*byte);
    }
    if case & 0x08 != 0 {
        base.make_ascii_lowercase();
    }
    if case & 0x10 != 0 {
        ext.make_ascii_lowercase();
    }
    let stem = String::from_utf8_lossy(&base);
    let suffix = String::from_utf8_lossy(&ext);
    let text = if suffix.is_empty() {
        stem.into_owned()
    } else {
        format!("{stem}.{suffix}")
    };
    sanitize_name(&text, limit)
}

/// D-838: Windows clears the high 16 bits of the first cluster of a FAT32
/// entry when it deletes the file. The low half then names one of the
/// clusters 65,536 apart, and the note marks such an entry.
pub const NOTE_HIGH_WORD_LOST: &str = "fat32_cluster_high_word_lost";
/// Clusters between two first clusters with the same low half.
const HIGH_STEP: u64 = 0x1_0000;
/// Most first clusters tried for one entry: a volume of 2^24 clusters, or 64
/// GiB with 4 KiB clusters.
const MAX_HIGH_GUESSES: u64 = 256;

/// The first clusters a deleted FAT32 entry may have meant. Only one when the
/// high half is set or the volume has too few clusters to need one.
fn start_candidates(entry: &[u8], start: u64, deleted: bool, total_clusters: u64) -> Vec<u64> {
    let end = total_clusters.saturating_add(2);
    let cleared = deleted && le16_at(entry, 0x14) == 0 && end > HIGH_STEP;
    if !cleared {
        return vec![start];
    }
    (0..MAX_HIGH_GUESSES)
        .map(|k| start.saturating_add(k.saturating_mul(HIGH_STEP)))
        .take_while(|&s| s < end)
        .filter(|&s| s >= 2)
        .collect()
}

fn fat32_start(entry: &[u8]) -> u64 {
    let start_high = u64::from(le16_at(entry, 0x14));
    let start_low = u64::from(le16_at(entry, 0x1A));
    (start_high << 16 | start_low) & 0x0FFF_FFFF
}

/// First cluster of a directory entry. FAT12/16 have no high word: those two
/// bytes hold an extended-attribute index on some systems, so they are ignored.
fn dir_start(entry: &[u8], width: FatWidth) -> u64 {
    match width {
        FatWidth::Fat32 => fat32_start(entry),
        _ => u64::from(le16_at(entry, 0x1A)),
    }
}

/// Most bytes of one directory: 65,536 entries, by the specification.
const MAX_DIR_BYTES: u64 = 65_536 * 32;
/// Most clusters read of a deleted directory, whose end nothing marks.
const DELETED_DIR_CLUSTERS: u64 = 128;

fn fat32_next_cluster(fat: &[u8], current: u64, total_clusters: u64, deleted_chain: bool) -> u64 {
    if deleted_chain {
        return current.saturating_add(1);
    }
    match fat_value(fat, current) {
        Some(value) if value >= 2 && u64::from(value) < total_clusters.saturating_add(2) => {
            u64::from(value)
        }
        _ => 0,
    }
}

struct Fat32LfnSlot {
    /// The slot's first byte: its sequence number, or `0xE5` once deleted.
    first: u8,
    chars: Vec<u16>,
    checksum: u8,
}

/// D-603: whether `slot` begins a new long-name set rather than continuing
/// the slots held so far. Every slot of a set carries the short name's
/// checksum, the physically first one has the `0x40` bit, and live sequence
/// numbers count down by one; a deleted slot keeps only its checksum.
fn starts_new_lfn_set(held: &[(u8, Vec<u16>, u8)], slot: &Fat32LfnSlot) -> bool {
    let Some(&(prev_first, _, prev_checksum)) = held.last() else {
        return false;
    };
    if prev_checksum != slot.checksum {
        return true;
    }
    if slot.first == 0xE5 {
        return false;
    }
    if slot.first & 0x40 != 0 {
        return true;
    }
    prev_first != 0xE5 && prev_first & 0x1F != (slot.first & 0x1F).saturating_add(1)
}

fn parse_fat32_lfn_slot(entry: &[u8]) -> Option<Fat32LfnSlot> {
    let first = entry.first().copied().unwrap_or(0);
    let seq = first & 0x1F;
    // A deleted LFN slot has no sequence byte left; its physical position in
    // `lfn_parts` still carries the ordering.
    if first != 0xE5 && seq == 0 {
        return None;
    }
    let mut chars = Vec::new();
    for off in [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30] {
        let lo = entry.get(off).copied().unwrap_or(0);
        let hi = entry.get(off.saturating_add(1)).copied().unwrap_or(0);
        chars.push(u16::from_le_bytes([lo, hi]));
    }
    let checksum = entry.get(13).copied().unwrap_or(0);
    Some(Fat32LfnSlot {
        first,
        chars,
        checksum,
    })
}

struct Fat32DeletedEntryCtx<'a, 'b> {
    ctx: &'a VolumeCtx<'b>,
    geom: &'a Fat32Geometry,
    fat: &'a [u8],
    /// D-700: the FAT copies disagree, so `fat` cannot say which clusters
    /// were reused.
    allocation_unknown: bool,
    limits: &'a MetadataLimits,
    volume_end: u64,
    phys: u64,
    entry_index: usize,
}

fn build_fat32_deleted_entry(
    spec: &Fat32DeletedEntryCtx<'_, '_>,
    entry: &[u8],
    short: &[u8],
    lfn_parts: &[(u8, Vec<u16>, u8)],
    start: u64,
    size: u64,
) -> Result<Option<DeletedEntry>> {
    let Fat32DeletedEntryCtx {
        ctx,
        geom,
        fat,
        allocation_unknown,
        limits,
        volume_end,
        phys,
        entry_index,
    } = *spec;
    let file_phys = geom
        .data_start_byte
        .checked_add(start.saturating_sub(2).saturating_mul(geom.cluster_size))
        .context("FAT32: file cluster offset overflow")?;
    let head_len = usize::try_from(size.min(512)).unwrap_or(512);
    // Clamp before reading: a file that ends at the volume edge is legitimate
    // and keeps its readable prefix instead of being dropped without a note.
    let readable_head = volume_end
        .saturating_sub(file_phys)
        .min(u64::try_from(head_len).unwrap_or(u64::MAX));
    let head = if readable_head == 0 {
        Vec::new()
    } else {
        let readable_head = usize::try_from(readable_head).unwrap_or(usize::MAX);
        ctx.read_or_unreadable(file_phys, readable_head)?
            .unwrap_or_default()
    };
    // An allocated FAT chain plus mismatching content is a guess, not evidence
    // of recovery: never emit a partial row for it.
    if !FileType::head_is_known(&head) {
        return Ok(None);
    }
    // D-151: only the bytes the cap keeps are examined and recovered.
    let (overwritten, overwritten_runs) = if allocation_unknown {
        (0, 0)
    } else {
        reused_clusters(
            fat,
            start,
            size.min(limits.max_entry_bytes),
            geom.cluster_size,
            geom.total_clusters,
        )
    };

    let shown = || {
        let case = entry.get(12).copied().unwrap_or(0);
        short_display_name(short, case, limits.max_name_bytes)
    };
    let (name, mismatch, lfn_recovered) =
        if let Some((name, lfn_sum)) = decode_lfn(lfn_parts, limits.max_name_bytes) {
            match original_short_name(short, lfn_sum) {
                Some(original) if lfn_checksum(&original) == lfn_sum => (Some(name), false, true),
                _ => (shown(), true, true),
            }
        } else {
            (shown(), false, false)
        };

    let mut entry_out = DeletedEntry::new("fat32_dir_entry");
    entry_out.name = name;
    entry_out.mtime = dos_datetime(le16_at(entry, 0x18), le16_at(entry, 0x16));
    entry_out.lfn_checksum_mismatch = mismatch;
    entry_out.lfn_recovered = lfn_recovered;
    entry_out.record_offset = Some(
        phys.saturating_add(u64::try_from(entry_index.saturating_mul(32)).unwrap_or(u64::MAX)),
    );
    if mismatch {
        entry_out.notes.push("lfn_checksum_mismatch".to_string());
    }
    if allocation_unknown {
        entry_out.allocation_unknown = true;
        entry_out.notes.push("allocation_state_unknown".to_string());
    }
    if overwritten > 0 {
        entry_out.overwritten_clusters = overwritten;
        for _ in 0..overwritten_runs.min(64) {
            entry_out.notes.push("fat_cluster_reallocated".to_string());
        }
    }
    let readable = entry_out.clip_readable(
        size,
        volume_end.saturating_sub(file_phys),
        limits.max_entry_bytes,
    );
    if readable > 0 {
        entry_out.pieces.push(MetadataPiece {
            kind: MetadataPieceKind::Physical,
            physical_start: Some(file_phys),
            volume_offset: 0,
            length: readable,
            resident_bytes: None,
        });
    }
    if entry_out.pieces.is_empty() {
        return Ok(None);
    }
    Ok(Some(entry_out))
}

/// D-827: note the clusters a deleted entry names: `size` bytes from cluster
/// `start` on, taken as one run.
fn claim_clusters(geom: &Fat32Geometry, start: u64, size: u64, claims: &mut Vec<Extent>) {
    if start < 2 || start >= geom.total_clusters.saturating_add(2) {
        return;
    }
    let offset = geom
        .data_start_byte
        .saturating_add((start - 2).saturating_mul(geom.cluster_size));
    let len = size
        .div_ceil(geom.cluster_size.max(1))
        .saturating_mul(geom.cluster_size);
    push_claim(claims, offset, len);
}

struct DirScan<'a, 'b> {
    ctx: &'a VolumeCtx<'b>,
    layout: &'a FatLayout,
    fat: &'a [u8],
    /// D-700: see [`Fat32DeletedEntryCtx::allocation_unknown`].
    allocation_unknown: bool,
    limits: &'a MetadataLimits,
    volume_end: u64,
}

#[derive(Default)]
struct DirState {
    queue: VecDeque<(u64, usize, bool)>,
    out: Vec<DeletedEntry>,
    /// D-827: clusters the deleted entries name, whatever they hold.
    claims: Vec<Extent>,
    /// D-495: long-name slots read so far in the current directory. A
    /// directory is walked one cluster at a time and a long-name set may
    /// start in one cluster and end in the next, so the slots are kept
    /// across blocks (at most 32) and cleared
    /// when a new directory starts.
    lfn_parts: Vec<(u8, Vec<u16>, u8)>,
    /// A limit or the deadline ended the scan of a block early.
    cut: bool,
}

/// One block of directory entries: a cluster, or the fixed FAT12/16 root.
struct DirBlock<'a> {
    data: &'a [u8],
    phys: u64,
    depth: usize,
    /// D-828: the block was found in free space, so the files its entries
    /// name are gone whether they were deleted or not, and the directories
    /// in it are found the same way.
    orphan: bool,
}

fn scan_dir_block(
    scan: &DirScan<'_, '_>,
    block: &DirBlock<'_>,
    state: &mut DirState,
) -> Result<()> {
    let DirScan {
        ctx,
        layout,
        fat,
        allocation_unknown,
        limits,
        volume_end,
    } = *scan;
    let geom = &layout.geom;
    let mut lfn_parts = std::mem::take(&mut state.lfn_parts);
    for (entry_index, entry) in block.data.as_chunks::<32>().0.iter().enumerate() {
        if state.out.len() >= limits.max_entries || ctx.reads.stop.reached() {
            state.cut = true;
            break;
        }
        let first = entry.first().copied().unwrap_or(0);
        let attr = entry.get(11).copied().unwrap_or(0);
        if attr == 0x0F {
            match parse_fat32_lfn_slot(entry) {
                Some(slot) => {
                    if starts_new_lfn_set(&lfn_parts, &slot) {
                        lfn_parts.clear();
                    }
                    if lfn_parts.len() >= 32 {
                        lfn_parts.clear();
                    } else {
                        lfn_parts.push((slot.first, slot.chars, slot.checksum));
                    }
                }
                None => lfn_parts.clear(),
            }
            continue;
        }

        let start = dir_start(entry, layout.width);
        if block.orphan {
            // Neither a label nor a directory, and in use before the end.
            if first == 0 || attr & 0x18 != 0 {
                lfn_parts.clear();
                continue;
            }
        } else if first != 0xE5 {
            // Live subdirectories are traversed too: deleted files are
            // often left inside a directory whose own entry is intact.
            if attr & 0x10 != 0 && start >= 2 && start < geom.total_clusters.saturating_add(2) {
                state
                    .queue
                    .push_back((start, block.depth.saturating_add(1), false));
            }
            lfn_parts.clear();
            continue;
        }

        // For a deleted entry byte 0 has been overwritten with 0xE5;
        // the LFN checksum must be checked against the original name.
        let short: Vec<u8> = entry.iter().take(11).copied().collect();
        let is_dir = attr & 0x10 != 0;
        let size = u64::from(le32_at(entry, 0x1C));
        let starts = match layout.width {
            FatWidth::Fat32 => start_candidates(entry, start, first == 0xE5, geom.total_clusters),
            _ => vec![start],
        };
        let guessed = starts.len() > 1 || starts.first() != Some(&start);
        // D-838: a first cluster that is only a guess claims nothing.
        if !guessed {
            claim_clusters(
                geom,
                start,
                if is_dir { 1 } else { size },
                &mut state.claims,
            );
        }

        if is_dir && start >= 2 && start < geom.total_clusters.saturating_add(2) {
            state
                .queue
                .push_back((start, block.depth.saturating_add(1), true));
            lfn_parts.clear();
            continue;
        }
        if size < limits.min_size {
            lfn_parts.clear();
            continue;
        }
        if !guessed && (start < 2 || start >= geom.total_clusters.saturating_add(2)) {
            lfn_parts.clear();
            continue;
        }

        let spec = Fat32DeletedEntryCtx {
            ctx,
            geom,
            fat,
            allocation_unknown,
            limits,
            volume_end,
            phys: block.phys,
            entry_index,
        };
        let mut found = Vec::new();
        for start in starts {
            if let Some(mut entry_out) =
                build_fat32_deleted_entry(&spec, entry, &short, &lfn_parts, start, size)?
            {
                entry_out.metadata_source = layout.width.source();
                if guessed {
                    entry_out.notes.push(NOTE_HIGH_WORD_LOST.to_string());
                }
                found.push(entry_out);
            }
        }
        if !found.is_empty() {
            let mut entry_out = found.remove(0);
            entry_out.start_guesses = found;
            state.out.push(entry_out);
        }
        lfn_parts.clear();
    }
    state.lfn_parts = lfn_parts;
    Ok(())
}

/// The FAT to read a volume with, and whether its copies disagree.
///
/// D-700: a kept table is one whose copies agreed; without one, every copy is
/// read and compared again, and copies that disagree leave each entry's
/// allocation unknown (the first usable copy still gives the directory
/// chains).
fn usable_fat<'a>(
    ctx: &VolumeCtx<'a>,
    layout: &FatLayout,
) -> Result<(std::borrow::Cow<'a, [u8]>, bool)> {
    if let Some(fat) = ctx.fat {
        return Ok((std::borrow::Cow::Borrowed(fat), false));
    }
    let choice = choose_fat(ctx, layout)?;
    let unknown = choice.disagree.is_some();
    Ok((std::borrow::Cow::Owned(choice.table), unknown))
}

/// Recover deleted FAT directory entries (FAT12, FAT16 and FAT32). Bounded in
/// depth, entries and bytes.
pub fn deleted_entries(
    ctx: &VolumeCtx<'_>,
    boot: &[u8],
    limits: &MetadataLimits,
) -> Result<DeletedEntries> {
    let layout = layout_for(boot, ctx.offset, ctx.max_len)?;
    let geom = &layout.geom;
    let (fat, allocation_unknown) = usable_fat(ctx, &layout)?;
    let cluster_bytes = usize::try_from(geom.cluster_size).context("FAT32: cluster too large")?;
    let volume_end = ctx.offset.saturating_add(ctx.max_len);
    let scan = DirScan {
        ctx,
        layout: &layout,
        fat: &fat,
        allocation_unknown,
        limits,
        volume_end,
    };
    let mut state = DirState::default();
    // D-831: what the walk left unread is counted, so that the run says so.
    let mut stats = MetadataScanStats::default();
    if layout.width == FatWidth::Fat32 {
        state.queue.push_back((geom.root_cluster, 0, false));
    } else {
        // FAT12/16: the root directory is a fixed region before the data area.
        let root_len = usize::try_from(layout.root_dir_bytes).context("FAT12/16: root size")?;
        let root = ctx.read_vec(layout.root_dir_offset, root_len)?;
        let block = DirBlock {
            data: &root,
            phys: layout.root_dir_offset,
            depth: 0,
            orphan: false,
        };
        scan_dir_block(&scan, &block, &mut state)?;
    }
    let mut visited = BTreeSet::new();
    // D-247: the bytes read of directories are bounded, as exFAT's are.
    let mut work = 0u64;

    let ended = |depth: usize, work: u64, state: &DirState| {
        ctx.reads.stop.reached()
            || depth > limits.max_depth
            || work >= limits.max_mft_scan_bytes
            || state.out.len() >= limits.max_entries
            || state.queue.len() >= limits.max_entries
    };
    while let Some((cluster, depth, deleted_chain)) = state.queue.pop_front() {
        if ended(depth, work, &state) {
            stats.dirs_unread += state.queue.len() as u64 + 1;
            break;
        }
        if cluster < 2
            || cluster >= geom.total_clusters.saturating_add(2)
            || !visited.insert(cluster)
        {
            continue;
        }
        state.lfn_parts.clear();
        let mut current = cluster;
        let most = if deleted_chain {
            DELETED_DIR_CLUSTERS
        } else {
            (MAX_DIR_BYTES / geom.cluster_size).max(1)
        };
        for _ in 0..most {
            // D-496: a long directory chain polls the deadline too.
            if ended(depth, work, &state) {
                stats.dirs_unread += 1;
                break;
            }
            let phys = geom
                .data_start_byte
                .checked_add(current.saturating_sub(2).saturating_mul(geom.cluster_size))
                .context("FAT32: directory cluster offset overflow")?;
            if phys >= volume_end {
                break;
            }
            work = work.saturating_add(geom.cluster_size);
            // Without its root the volume names nothing, and the error says
            // why; any other cluster costs only the entries in it.
            let data = if current == geom.root_cluster {
                Some(ctx.read_vec(phys, cluster_bytes)?)
            } else {
                ctx.read_or_unreadable(phys, cluster_bytes)?
            };
            if let Some(data) = data {
                let block = DirBlock {
                    data: &data,
                    phys,
                    depth,
                    orphan: false,
                };
                scan_dir_block(&scan, &block, &mut state)?;
            } else {
                stats.dirs_skipped += 1;
                state.lfn_parts.clear();
            }

            // D-247: every cluster walked is visited, so a head queued into
            // a chain already read stops at once instead of re-reading it.
            let next = fat32_next_cluster(&fat, current, geom.total_clusters, deleted_chain);
            if next < 2 || next >= geom.total_clusters.saturating_add(2) || !visited.insert(next) {
                break;
            }
            current = next;
        }
    }
    if state.cut && stats.dirs_unread == 0 {
        stats.dirs_unread = 1;
    }
    state.claims.sort_unstable_by_key(|claim| claim.offset);
    Ok(DeletedEntries {
        entries: state.out,
        claims: state.claims,
        scan: stats,
    })
}

/// A read-only slice source used only by the fuzz harness (never by the CLI).
#[doc(hidden)]
pub struct SliceSource<'a> {
    pub data: &'a [u8],
}

impl ImageSource for SliceSource<'_> {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= self.data.len() {
            return Ok(0);
        }
        let available = self.data.len().saturating_sub(start);
        let n = buf.len().min(available);
        if let (Some(dst), Some(src)) = (buf.get_mut(..n), self.data.get(start..start + n)) {
            dst.copy_from_slice(src);
        }
        Ok(n)
    }
}

/// Bounded parser entry point for the `fat32_dir` fuzz target.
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
        .unwrap_or_default()
        .entries
}

#[cfg(test)]
// Test fixtures use fixed slices and expect valid layouts; the production
// parser above remains subject to the deny list.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::fs::DEFAULT_METADATA_LIMITS;
    use crate::io::tests::MemSource;

    fn boot() -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[0x0b..0x0d].copy_from_slice(&512u16.to_le_bytes());
        b[0x0d] = 1;
        b[0x0e..0x10].copy_from_slice(&1u16.to_le_bytes());
        b[0x10] = 1;
        b[0x13..0x15].copy_from_slice(&0u16.to_le_bytes());
        b[0x20..0x24].copy_from_slice(&16u32.to_le_bytes());
        b[0x24..0x28].copy_from_slice(&1u32.to_le_bytes());
        b[0x2c..0x30].copy_from_slice(&2u32.to_le_bytes());
        b[0x47..0x52].copy_from_slice(b"TESTVOL    ");
        b[510] = 0x55;
        b[511] = 0xAA;
        b
    }

    #[test]
    fn d830_the_case_bits_of_a_short_name_are_shown() {
        let shown = |raw: &[u8; 11], case| short_display_name(raw, case, 64).unwrap();
        assert_eq!(shown(b"README  TXT", 0x00), "README.TXT");
        assert_eq!(shown(b"README  TXT", 0x08), "readme.TXT");
        assert_eq!(shown(b"README  TXT", 0x10), "README.txt");
        assert_eq!(shown(b"\xE5EADME     ", 0x18), "_eadme");
    }

    /// Values from a volume that the Linux kernel wrote.
    #[test]
    fn d830_the_long_name_checksum_is_the_one_that_drivers_write() {
        for (short, sum) in [
            (b"CSDL       ", 0x0E),
            (b"LUUTRU~1   ", 0xE0),
            (b"TAILIE~1   ", 0xA8),
            (b"NHAT_K~3DB ", 0xD1),
        ] {
            assert_eq!(lfn_checksum(short), sum, "{short:?}");
            // Deleting the file wrote over the first byte.
            let mut stored = short.to_vec();
            stored[0] = 0xE5;
            assert_eq!(original_short_name(&stored, sum).unwrap(), short);
        }
    }

    #[test]
    fn rejects_boot_sector_shorter_than_512() {
        let src = MemSource::new(vec![0u8; 1024]);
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

    #[test]
    fn head_is_clamped_to_the_volume_before_reading() {
        // H-43: the head read must use the readable prefix, not fail and turn
        // the file into an empty value.  The geometry intentionally includes
        // cluster 3 while the volume view ends 100 bytes into it.
        const DATA_START: usize = 19 * 512;
        const CLUSTER_SIZE: usize = 4096;
        let mut payload = vec![0u8; 3000];
        payload[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let file_phys = DATA_START + CLUSTER_SIZE;
        let mut image = vec![0u8; file_phys + payload.len()];
        image[file_phys..file_phys + payload.len()].copy_from_slice(&payload);
        let src = MemSource::new(image);
        let ctx = VolumeCtx {
            source: &src,
            offset: 0,
            max_len: (file_phys + 100) as u64,
            partition_index: None,
            partition_type: None,
            reads: Default::default(),
            fat: None,
        };
        let geom = Fat32Geometry {
            bps: 512,
            spc: 8,
            reserved: 1,
            num_fats: 1,
            fat_size: 18,
            total_from_boot: 2048,
            available_sectors: 2048,
            total_sectors: 2048,
            data_start_sector: 19,
            data_start_byte: DATA_START as u64,
            total_clusters: 254,
            cluster_size: CLUSTER_SIZE as u64,
            fat_bytes_needed: 1024,
            fat_offset: 512,
            volume_len: 2048 * 512,
            root_cluster: 2,
            serial: 0,
            active_fat: None,
        };
        let fat = vec![0u8; 2048];
        let mut entry = [0u8; 32];
        entry[0] = 0xE5;
        entry[1..12].copy_from_slice(b"DELETED PNG");
        entry[11] = 0x20;
        entry[0x1A..0x1C].copy_from_slice(&3u16.to_le_bytes());
        entry[0x1C..0x20].copy_from_slice(&3000u32.to_le_bytes());
        let short: Vec<u8> = entry.iter().take(11).copied().collect();
        let spec = Fat32DeletedEntryCtx {
            ctx: &ctx,
            geom: &geom,
            fat: &fat,
            allocation_unknown: false,
            limits: &DEFAULT_METADATA_LIMITS,
            volume_end: (file_phys + 100) as u64,
            phys: DATA_START as u64,
            entry_index: 0,
        };
        let out = build_fat32_deleted_entry(&spec, &entry, &short, &[], 3, 3000)
            .unwrap()
            .expect("the readable 100-byte prefix must keep the entry");
        assert_eq!(out.total_length(), 100);
        assert!(out.notes.iter().any(|note| note == "truncated_by_volume"));
    }

    #[test]
    fn parses_minimal_fat32() {
        // reserved=1 sector, one FAT of 1 sector, 16 total sectors, 512 B cluster.
        // Cluster 2 is the root directory (allocated); clusters 3.. are free.
        let mut img = vec![0u8; 16 * 512];
        img[..512].copy_from_slice(&boot());
        // FAT entry 0/1 are reserved; entry 2 = end-of-chain; entries 3.. = free.
        let fat = 512usize;
        img[fat..fat + 4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
        img[fat + 4..fat + 8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        img[fat + 8..fat + 12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        let src = MemSource::new(img);
        let ctx = VolumeCtx {
            source: &src,
            offset: 0,
            max_len: 16 * 512,
            partition_index: Some(1),
            partition_type: Some("FAT32".into()),
            reads: Default::default(),
            fat: None,
        };
        let fs = parse(&ctx, &boot()).unwrap();
        assert_eq!(fs.kind, FsKind::Fat32);
        assert_eq!(fs.cluster_size, 512);
        assert_eq!(fs.total_clusters, 14);
        assert_eq!(fs.free_clusters, 13);
        assert_eq!(fs.label.as_deref(), Some("TESTVOL"));
    }

    struct CountingSource {
        data: Vec<u8>,
        fat_hits: std::sync::atomic::AtomicUsize,
    }

    impl ImageSource for CountingSource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let end = offset.saturating_add(buf.len() as u64);
            if end > 512 && offset < 1024 {
                self.fat_hits
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if start >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    #[test]
    fn d290_the_walk_stops_at_an_interrupt() {
        let mut img = vec![0u8; 16 * 512];
        img[..512].copy_from_slice(&boot());
        let fat = 512usize;
        img[fat..fat + 4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
        img[fat + 4..fat + 8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        img[fat + 8..fat + 12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        // A deleted 600-byte file at cluster 3 in the root directory.
        let entry = 1024usize;
        img[entry] = 0xE5;
        img[entry + 1..entry + 11].copy_from_slice(b"ILE    PNG");
        img[entry + 11] = 0x20;
        img[entry + 26..entry + 28].copy_from_slice(&3u16.to_le_bytes());
        img[entry + 28..entry + 32].copy_from_slice(&600u32.to_le_bytes());
        img[1536..1544].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let src = MemSource::new(img);
        let interrupt = crate::scan::Interrupt::new();
        let ctx = |stop| VolumeCtx {
            source: &src,
            offset: 0,
            max_len: 16 * 512,
            partition_index: None,
            partition_type: None,
            reads: crate::fs::MetadataReads {
                stop,
                ..Default::default()
            },
            fat: None,
        };
        let watching = crate::fs::MetadataStop {
            deadline: None,
            interrupt: Some(&interrupt),
        };
        let found = deleted_entries(&ctx(watching), &boot(), &DEFAULT_METADATA_LIMITS).unwrap();
        assert_eq!(
            found.entries.len(),
            1,
            "the deleted entry is found without a stop"
        );
        let expired = crate::fs::MetadataStop {
            deadline: Some(std::time::Instant::now()),
            interrupt: None,
        };
        assert!(
            deleted_entries(&ctx(expired), &boot(), &DEFAULT_METADATA_LIMITS)
                .unwrap()
                .entries
                .is_empty()
        );
        interrupt.request();
        assert!(
            deleted_entries(&ctx(watching), &boot(), &DEFAULT_METADATA_LIMITS)
                .unwrap()
                .entries
                .is_empty()
        );
    }

    #[test]
    fn the_metadata_pass_reuses_the_fat_read_by_parsing() {
        let mut img = vec![0u8; 16 * 512];
        img[..512].copy_from_slice(&boot());
        let fat = 512usize;
        img[fat..fat + 4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
        img[fat + 4..fat + 8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        img[fat + 8..fat + 12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        let src = CountingSource {
            data: img,
            fat_hits: std::sync::atomic::AtomicUsize::new(0),
        };
        let ctx = VolumeCtx {
            source: &src,
            offset: 0,
            max_len: 16 * 512,
            partition_index: Some(1),
            partition_type: Some("FAT32".into()),
            reads: Default::default(),
            fat: None,
        };
        let fs = parse(&ctx, &boot()).unwrap();
        assert_eq!(src.fat_hits.load(std::sync::atomic::Ordering::Relaxed), 1);
        let metadata_ctx = VolumeCtx {
            source: &src,
            offset: 0,
            max_len: 16 * 512,
            partition_index: Some(1),
            partition_type: Some("FAT32".into()),
            reads: Default::default(),
            fat: fs.fat_cache.as_deref(),
        };
        deleted_entries(&metadata_ctx, &boot(), &DEFAULT_METADATA_LIMITS).unwrap();
        assert_eq!(
            src.fat_hits.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "the metadata pass read the FAT again instead of reusing the parse cache"
        );
    }
}
