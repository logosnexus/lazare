//! Filesystem detection on synthetic FAT32 volumes and MBR layouts.

mod common;

use common::{fat32_volume, fat32_volume_sectors, mbr_image, MemSource};
use lazare::fs::{self, FsKind, PartitionSel, RegionKind};
use lazare::io::ImageSource;

#[test]
fn detects_fat32_superfloppy() {
    let image = fat32_volume();
    let src = MemSource::new(image);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert_eq!(info.kind, FsKind::Fat32);
    assert_eq!(info.offset, 0);
    assert_eq!(info.bytes_per_sector, 512);
    assert_eq!(info.cluster_size, 512);
    assert_eq!(info.partition_index, None);
    assert_eq!(info.label.as_deref(), Some("LAZARE"));
    // Cluster 2 is allocated, so the free area starts at cluster 3.
    assert_eq!(info.free_clusters, info.total_clusters - 1);
    assert!(!info.free_extents.is_empty());
    assert_eq!(info.free_extents[0].offset, 10_240); // data start + cluster 2
}

#[test]
fn detects_fat32_inside_mbr_partition() {
    let volume = fat32_volume();
    let image = mbr_image(&[(1, 0x0C, &volume)]);
    let src = MemSource::new(image);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert_eq!(info.kind, FsKind::Fat32);
    assert_eq!(info.offset, 512);
    assert_eq!(info.partition_index, Some(1));
    assert_eq!(info.partition_type.as_deref(), Some("FAT32 LBA"));
}

#[test]
fn partition_override_selects_the_requested_volume() {
    let small = fat32_volume_sectors(2048);
    let large = fat32_volume_sectors(4096);
    let image = mbr_image(&[(1, 0x0C, &small), (4096, 0x0C, &large)]);
    let src = MemSource::new(image);
    let len = src.len();

    // Historical default: the largest supported volume wins.
    let auto = fs::detect(&src, len, None, None).unwrap();
    assert_eq!(auto.offset, 4096 * 512);
    assert_eq!(auto.partition_index, Some(2));

    let first = fs::detect(&src, len, None, Some(1)).unwrap();
    assert_eq!(first.offset, 512);
    assert_eq!(first.partition_index, Some(1));

    assert!(fs::detect(&src, len, None, Some(9)).is_err());
}

#[test]
fn rejects_images_without_a_supported_filesystem() {
    let src = MemSource::new(vec![0u8; 64 * 1024]);
    let err = fs::detect(&src, src.len(), None, None).unwrap_err();
    assert!(format!("{err:#}").contains("no FAT32/NTFS filesystem"));
    // The guarded wrapper returns an error rather than aborting the process.
    assert!(fs::detect_guarded(&src, src.len(), None, None).is_err());
}

#[test]
fn malformed_fat32_is_an_error_not_a_panic() {
    let mut image = fat32_volume();
    // Break the sectors-per-cluster field and the FAT size.
    image[0x0D] = 0;
    image[0x24..0x28].copy_from_slice(&0u32.to_le_bytes());
    let src = MemSource::new(image);
    assert!(fs::detect_guarded(&src, src.len(), None, None).is_err());
}

#[test]
fn forced_offset_outside_the_image_is_rejected() {
    let src = MemSource::new(fat32_volume());
    let err = fs::detect(&src, src.len(), Some(src.len()), None).unwrap_err();
    assert!(format!("{err:#}").contains("outside the image"));
}

/// A-07: `detect_all` reports every volume, the gaps between partitions and
/// the partitions whose filesystem is unsupported.
#[test]
fn detect_all_reports_volumes_gaps_and_unsupported_partitions() {
    let big = fat32_volume_sectors(4096);
    let small = fat32_volume_sectors(2048);
    let linux = [0u8; 512];
    let image = mbr_image(&[
        (2048, 0x0C, &big),
        (2048 + 4096, 0x0C, &small),
        (2048 + 4096 + 2048, 0x83, &linux),
    ]);
    let src = MemSource::new(image);
    let set = fs::detect_all(&src, src.len()).unwrap();

    assert_eq!(set.volumes.len(), 2);
    assert_eq!(set.volumes[0].partition_index, Some(1));
    assert_eq!(set.volumes[1].partition_index, Some(2));
    assert_eq!(set.unsupported.len(), 1);
    assert_eq!(set.unsupported[0].index, 3);
    assert!(!set.superfloppy);

    // A 1 MiB leading gap before the first partition and nothing else: the
    // partitions are contiguous with the image end.
    assert_eq!(set.gaps.len(), 1);
    assert_eq!(set.gaps[0].offset, 0);
    assert_eq!(set.gaps[0].len, 2048 * 512);

    // Selection semantics (historical default = largest volume).
    let largest = fs::select_volumes(&set, PartitionSel::Largest).unwrap();
    assert_eq!(largest.len(), 1);
    assert_eq!(largest[0].partition_index, Some(1));
    let all = fs::select_volumes(&set, PartitionSel::All).unwrap();
    assert_eq!(all.len(), 2);
    let second = fs::select_volumes(&set, PartitionSel::Index(2)).unwrap();
    assert_eq!(second[0].partition_index, Some(2));
    let missing = fs::select_volumes(&set, PartitionSel::Index(9)).unwrap_err();
    assert!(format!("{missing:#}").contains("partition 9 not found"));

    // `regions[]` covers every range of the image exactly once per kind.
    let regions = set.regions(&all, false, true, false, false);
    let gap = regions
        .iter()
        .filter(|r| r.kind == RegionKind::Gap)
        .collect::<Vec<_>>();
    assert_eq!(gap.len(), 1);
    assert!(!gap[0].scanned, "a plain scan does not read the gap");
    let unsupported = regions
        .iter()
        .filter(|r| r.kind == RegionKind::Unsupported)
        .collect::<Vec<_>>();
    assert_eq!(unsupported.len(), 1);
    assert!(!unsupported[0].scanned);

    // `--include-gaps` marks gaps and unsupported partitions as scanned.
    let with_gaps = set.regions(&all, false, true, false, true);
    assert!(with_gaps
        .iter()
        .filter(|r| r.kind == RegionKind::Gap || r.kind == RegionKind::Unsupported)
        .all(|r| r.scanned));
    let extents = set.unscanned_extents();
    assert_eq!(extents.len(), 2);

    // A raw scan reads everything.
    let raw = set.regions(&all, true, false, false, false);
    assert!(raw.iter().all(|r| r.scanned));
}

/// A-07: a superfloppy image is a single volume with no partition structure,
/// so no gap warnings can exist and every selection returns that volume.
#[test]
fn detect_all_on_a_superfloppy_has_no_gaps() {
    let src = MemSource::new(fat32_volume());
    let set = fs::detect_all(&src, src.len()).unwrap();
    assert!(set.superfloppy);
    assert_eq!(set.volumes.len(), 1);
    assert!(set.gaps.is_empty());
    assert!(set.unsupported.is_empty());
    for sel in [
        PartitionSel::Largest,
        PartitionSel::All,
        PartitionSel::Index(1),
    ] {
        let picked = fs::select_volumes(&set, sel).unwrap();
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].partition_index, None);
    }
}

/// D-172 (H1): a boot sector that declares more sectors than its partition
/// holds is clamped to the partition, so its "free" clusters cannot reach the
/// next partition's allocated data.
#[test]
fn d172_volume_is_bounded_by_its_partition() {
    let mut p1 = fat32_volume_sectors(2048);
    // Inflate P1's BPB to cover P2 (total 6144 sectors, FAT 128 sectors).
    p1[0x20..0x24].copy_from_slice(&6144u32.to_le_bytes());
    p1[0x24..0x28].copy_from_slice(&128u32.to_le_bytes());
    let p2 = fat32_volume_sectors(2048);
    let image = mbr_image(&[(2048, 0x0C, &p1), (4096, 0x0C, &p2)]);
    let src = MemSource::new(image);
    let set = fs::detect_all(&src, src.len()).unwrap();
    let v1 = set
        .volumes
        .iter()
        .find(|v| v.partition_index == Some(1))
        .unwrap();
    assert_eq!(v1.offset, 2048 * 512);
    assert!(v1.length <= 2048 * 512, "volume length {}", v1.length);
    for e in &v1.free_extents {
        assert!(e.end() <= 4096 * 512, "free extent {e:?} reaches P2");
    }
    assert!(v1
        .details
        .get("warning")
        .is_some_and(|w| w.contains("clamped")));
}

/// D-172: when malformed partition metadata makes two volumes overlap, the
/// scan plan never treats bytes one volume allocates as free.
#[test]
fn d172_overlapping_volumes_never_scan_allocated_bytes() {
    let image = mbr_image(&[(2048, 0x0C, &fat32_volume_sectors(2048))]);
    let src = MemSource::new(image);
    let free = fs::detect(&src, src.len(), None, None).unwrap();
    let mut allocated = free.clone();
    allocated.free_extents.clear();
    allocated.free_clusters = 0;
    let (_, planned) = lazare::scan::plan_extents(
        lazare::scan::ScanMode::Unallocated,
        &[free.clone(), allocated],
        &[],
        src.len(),
    )
    .unwrap();
    assert!(planned.is_empty(), "planned {planned:?}");
    let (_, alone) =
        lazare::scan::plan_extents(lazare::scan::ScanMode::Unallocated, &[free], &[], src.len())
            .unwrap();
    assert!(!alone.is_empty());
}

/// D-174 (M1): a zeroed FAT32 table is no FAT, so the volume is reported as
/// unreadable instead of "every cluster free".
#[test]
fn d174_zeroed_fat32_table_is_refused() {
    let mut volume = fat32_volume_sectors(2048);
    let fat_len = (2048usize * 4 + 1024).div_ceil(512) * 512;
    volume[512..512 + fat_len].fill(0);
    let image = mbr_image(&[(2048, 0x0C, &volume)]);
    let src = MemSource::new(image);
    let set = fs::detect_all(&src, src.len()).unwrap();
    assert!(set.volumes.is_empty(), "{:?}", set.volumes);
    assert!(set
        .errors
        .iter()
        .any(|e| e.reason.contains("not a valid table")));
}

/// D-174: a damaged first FAT falls back to the second copy.
#[test]
fn d174_second_fat_copy_is_used_when_the_first_is_damaged() {
    let mut volume = fat32_volume_sectors(4096);
    let fat_sectors = (4096u32 * 4 + 1024).div_ceil(512);
    // Two FATs: copy the first FAT behind it, then zero the first.
    volume[0x10] = 2;
    let fat_len = fat_sectors as usize * 512;
    let first: Vec<u8> = volume[512..512 + fat_len].to_vec();
    volume[512 + fat_len..512 + 2 * fat_len].copy_from_slice(&first);
    volume[512..512 + fat_len].fill(0);
    let src = MemSource::new(volume);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert!(info
        .details
        .get("fat_copy")
        .is_some_and(|n| n.contains("copy 2")));
    assert!(info.free_clusters < info.total_clusters);
}

/// D-197 (S2): a partition table that repeats one start offset is probed
/// once; the repeat is reported, not parsed (and its FAT not kept) again.
#[test]
fn d197_repeated_partition_start_is_probed_once() {
    let volume = fat32_volume_sectors(2048);
    let image = mbr_image(&[
        (2048, 0x0C, &volume),
        (2048, 0x0C, &volume),
        (2048, 0x0C, &volume),
    ]);
    let src = MemSource::new(image);
    let set = fs::detect_all(&src, src.len()).unwrap();
    assert_eq!(set.volumes.len(), 1, "{:?}", set.volumes);
    let repeats: Vec<_> = set
        .errors
        .iter()
        .filter(|e| e.reason.contains("same offset as partition 1"))
        .collect();
    assert_eq!(repeats.len(), 2, "{:?}", set.errors);
}

/// D-308: detection reads a FAT or allocation bitmap only when it fits in a
/// quarter of `--max-memory`; a volume whose table does not fit is listed as
/// not parsed, with the limit named, and the rest of the image still is.
#[test]
fn d308_detection_reads_are_bounded_by_max_memory() {
    let big = fat32_volume_sectors(65536);
    let small = fat32_volume_sectors(2048);
    let image = mbr_image(&[(2048, 0x0C, &big), (2048 + 65536, 0x0C, &small)]);
    let src = MemSource::new(image);

    let set = fs::detect_all_within(&src, src.len(), 0).unwrap();
    assert_eq!(set.volumes.len(), 2);

    // The large volume's FAT is about 254 KiB, the small one's about 8 KiB;
    // a 64 KiB limit lets one read take 16 KiB.
    let set = fs::detect_all_within(&src, src.len(), 64 * 1024).unwrap();
    assert_eq!(set.volumes.len(), 1, "{:?}", set.errors);
    assert_eq!(set.volumes[0].partition_index, Some(2));
    assert_eq!(set.errors.len(), 1);
    assert!(
        set.errors[0].reason.contains("--max-memory"),
        "{}",
        set.errors[0].reason
    );
}

/// D-493: a FAT32 root directory at cluster 0 or 1 (reserved entries) or past
/// the data area could never be read; the volume is refused at detection
/// instead of looking empty.
#[test]
fn d493_fat32_root_cluster_outside_the_data_area_is_refused() {
    for root in [0u32, 1, 0x0FFF_FFF0] {
        let mut volume = fat32_volume_sectors(2048);
        volume[0x2C..0x30].copy_from_slice(&root.to_le_bytes());
        let image = mbr_image(&[(2048, 0x0C, &volume)]);
        let src = MemSource::new(image);
        let set = fs::detect_all(&src, src.len()).unwrap();
        assert!(set.volumes.is_empty(), "root {root}: {:?}", set.volumes);
        assert!(
            set.errors
                .iter()
                .any(|e| e.reason.contains("outside the data area")),
            "root {root}: {:?}",
            set.errors
        );
    }
}

/// A FAT32 volume with two FAT copies in which clusters 3 to 10 hold one
/// file's chain, written to both copies; returns the image and one copy's
/// length in bytes.
fn fat32_two_copies_with_a_file() -> (Vec<u8>, usize) {
    let mut volume = fat32_volume_sectors(4096);
    let fat_len = ((4096usize * 4 + 1024).div_ceil(512)) * 512;
    volume[0x10] = 2;
    for cluster in 3..=10usize {
        let next: u32 = if cluster == 10 {
            0x0FFF_FFFF
        } else {
            cluster as u32 + 1
        };
        volume[512 + cluster * 4..512 + cluster * 4 + 4].copy_from_slice(&next.to_le_bytes());
    }
    let first: Vec<u8> = volume[512..512 + fat_len].to_vec();
    volume[512 + fat_len..512 + 2 * fat_len].copy_from_slice(&first);
    (volume, fat_len)
}

fn probe_volume(volume: &[u8]) -> fs::FsInfo {
    let src = MemSource::new(volume.to_vec());
    fs::probe(&src, 0, src.len(), None, None)
        .unwrap()
        .expect("the volume is detected")
}

/// D-700 (review 2026-12-23, N3): only the first FAT copy was read, and a
/// copy that kept its media descriptor and root entry was trusted even when
/// the rest of its chains were gone, so a damaged first FAT reported live
/// files as free space. Every copy is now read and compared: copies that
/// disagree keep the volume with allocation unknown instead of trusting
/// one of them.
#[test]
fn d700_fat32_copies_that_disagree_leave_allocation_unknown() {
    let (mut volume, fat_len) = fat32_two_copies_with_a_file();
    let agreed = probe_volume(&volume);
    assert!(!agreed.allocation_unknown(), "{:?}", agreed.details);
    assert_eq!(agreed.free_clusters, agreed.total_clusters - 9);

    // The first copy loses the file's chain but keeps entries 0, 1 and the root.
    volume[512 + 12..512 + 44].fill(0);
    let info = probe_volume(&volume);
    assert!(info.allocation_unknown(), "{:?}", info.details);
    assert!(info.free_extents.is_empty());
    assert_eq!(info.free_clusters, 0);
    assert!(
        info.details["warning"].contains("FAT copies 1 and 2 disagree on 8 cluster"),
        "{:?}",
        info.details
    );

    // A second copy that is no FAT at all cannot contradict the first.
    let (mut volume, fat_len2) = fat32_two_copies_with_a_file();
    assert_eq!(fat_len, fat_len2);
    volume[512 + fat_len..512 + 2 * fat_len].fill(0);
    let info = probe_volume(&volume);
    assert!(!info.allocation_unknown(), "{:?}", info.details);
    assert_eq!(info.free_clusters, info.total_clusters - 9);
}

/// D-700: with mirroring disabled (`BPB_ExtFlags` bit 7) only the active FAT
/// is kept up to date, so it is the one read and the others are not
/// compared with it.
#[test]
fn d700_fat32_with_mirroring_disabled_reads_the_active_copy() {
    let (mut volume, _) = fat32_two_copies_with_a_file();
    volume[512 + 12..512 + 44].fill(0);
    volume[0x28..0x2A].copy_from_slice(&0x0080u16.to_le_bytes());
    let info = probe_volume(&volume);
    assert!(!info.allocation_unknown(), "{:?}", info.details);
    assert_eq!(info.free_clusters, info.total_clusters - 1);
    assert!(!info.details.contains_key("fat_copy"));

    volume[0x28..0x2A].copy_from_slice(&0x0081u16.to_le_bytes());
    let info = probe_volume(&volume);
    assert!(!info.allocation_unknown(), "{:?}", info.details);
    assert_eq!(info.free_clusters, info.total_clusters - 9);
    assert!(
        info.details["fat_copy"].contains("copy 2"),
        "{:?}",
        info.details
    );
}

/// D-704 (review 2026-12-23, N13): the coverage map let the row that starts
/// first win where volumes overlap (D-172 gave allocated rows priority only
/// at an equal start), so a free row of the first volume covered the second
/// volume's boot sector and FAT and was reported as free and scanned,
/// although the scan plan leaves those bytes out. Allocated rows now win
/// wherever they overlap a free row, and every scanned row is in the plan.
#[test]
fn d704_a_free_row_never_covers_another_volumes_allocated_bytes() {
    let image = mbr_image(&[
        (2048, 0x0C, &fat32_volume_sectors(4096)),
        (4096, 0x0C, &fat32_volume_sectors(1024)),
    ]);
    let src = MemSource::new(image);
    let set = fs::detect_all(&src, src.len()).unwrap();
    assert_eq!(set.volumes.len(), 2, "{:?}", set.errors);
    let (_, plan) = lazare::scan::plan_extents(
        lazare::scan::ScanMode::Unallocated,
        &set.volumes,
        &[],
        src.len(),
    )
    .unwrap();
    let regions = set.regions_with_plan(fs::RegionPlanSpec {
        selected: &set.volumes,
        whole_image_scanned: false,
        scans_free: true,
        scans_allocated: false,
        include_gaps: false,
        scans_unknown: false,
        plan: &plan,
        max_regions: 0,
    });
    let second = &set.volumes[1];
    let boot = second.offset;
    let at_boot = regions
        .iter()
        .find(|r| r.offset <= boot && boot < r.offset + r.len)
        .unwrap();
    assert_eq!(at_boot.kind, RegionKind::Allocated, "{at_boot:?}");
    assert!(!at_boot.scanned);
    for region in regions.iter().filter(|r| r.scanned) {
        assert!(
            plan.iter()
                .any(|e| e.offset <= region.offset && region.offset + region.len <= e.end()),
            "{region:?} is reported scanned but is not in the plan {plan:?}"
        );
    }
}
