//! FAT12/FAT16 support and the FAT32 backup boot sector. Volumes are built in
//! memory, so no formatter is needed;
//! the same layouts were also checked against `mkfs.fat` + mtools by hand.

mod common;

use common::{fat32_volume_sectors, jpeg_with_cluster_split, png_with_cluster_split, MemSource};
use lazare::fs::{self, FsKind, MetadataReads, VolumeCtx, DEFAULT_METADATA_LIMITS};
use proptest::prelude::*;
use serde_json::Value;
use std::fs as stdfs;
use std::path::Path;
use std::process::Command;

const BPS: usize = 512;

fn u8_of(n: usize) -> u8 {
    u8::try_from(n).expect("fits in u8")
}

fn u16_of(n: usize) -> u16 {
    u16::try_from(n).expect("fits in u16")
}

fn u32_of(n: usize) -> u32 {
    u32::try_from(n).expect("fits in u32")
}

fn idx(n: u64) -> usize {
    usize::try_from(n).expect("fits in usize")
}

#[derive(Clone, Copy, PartialEq)]
enum Width {
    Fat12,
    Fat16,
}

struct Volume {
    width: Width,
    spc: usize,
    sectors: usize,
    fat_sectors: usize,
    fat: Vec<u16>,
    root: Vec<u8>,
    data: Vec<(usize, Vec<u8>)>,
    subdirs: Vec<(usize, Vec<u8>)>,
    next: usize,
}

const ROOT_ENTRIES: usize = 512;

impl Volume {
    fn new(width: Width) -> Self {
        let (sectors, spc, fat_sectors) = match width {
            Width::Fat12 => (2880, 1usize, 9usize),
            Width::Fat16 => (16384, 2, 32),
        };
        let mut fat = vec![0u16; 2 + (sectors / spc)];
        fat[0] = 0xFFF8;
        fat[1] = 0xFFFF;
        Self {
            width,
            spc,
            sectors,
            fat_sectors,
            fat,
            root: Vec::new(),
            data: Vec::new(),
            subdirs: Vec::new(),
            next: 2,
        }
    }

    fn cluster_size(&self) -> usize {
        self.spc * BPS
    }

    fn data_start_sector(&self) -> usize {
        1 + 2 * self.fat_sectors + ROOT_ENTRIES * 32 / BPS
    }

    fn eoc(&self) -> u16 {
        match self.width {
            Width::Fat12 => 0x0FFF,
            Width::Fat16 => 0xFFFF,
        }
    }

    fn short_entry(name: &[u8; 11], attr: u8, first: usize, size: usize) -> [u8; 32] {
        let mut entry = [0u8; 32];
        entry[..11].copy_from_slice(name);
        entry[11] = attr;
        // 2024-06-15 12:30:10
        let date: u16 = ((2024 - 1980) << 9) | (6 << 5) | 15;
        let time: u16 = (12 << 11) | (30 << 5) | 5;
        entry[0x16..0x18].copy_from_slice(&time.to_le_bytes());
        entry[0x18..0x1A].copy_from_slice(&date.to_le_bytes());
        // FAT12/16 have no high cluster word; some systems store junk there.
        entry[0x14..0x16].copy_from_slice(&0x0777u16.to_le_bytes());
        entry[0x1A..0x1C].copy_from_slice(&u16_of(first).to_le_bytes());
        entry[0x1C..0x20].copy_from_slice(&u32_of(size).to_le_bytes());
        entry
    }

    /// Store `bytes` in consecutive clusters (`gap` free clusters first).
    fn store(&mut self, bytes: &[u8], gap: usize) -> usize {
        self.next += gap;
        let first = self.next;
        let count = bytes.len().div_ceil(self.cluster_size()).max(1);
        for index in 0..count {
            let cluster = first + index;
            let next = if index + 1 == count {
                self.eoc()
            } else {
                u16_of(cluster + 1)
            };
            self.fat[cluster] = next;
            let from = index * self.cluster_size();
            let to = (from + self.cluster_size()).min(bytes.len());
            self.data.push((cluster, bytes[from..to].to_vec()));
        }
        self.next += count;
        first
    }

    fn add_file(&mut self, name: &[u8; 11], bytes: &[u8], subdir: Option<usize>) -> usize {
        let first = self.store(bytes, 0);
        let entry = Self::short_entry(name, 0x20, first, bytes.len());
        match subdir {
            None => self.root.extend_from_slice(&entry),
            Some(index) => self.subdirs[index].1.extend_from_slice(&entry),
        }
        first
    }

    fn add_subdir(&mut self, name: &[u8; 11]) -> usize {
        let cluster = self.next;
        self.fat[cluster] = self.eoc();
        self.next += 1;
        self.root
            .extend_from_slice(&Self::short_entry(name, 0x10, cluster, 0));
        self.subdirs.push((cluster, Vec::new()));
        self.subdirs.len() - 1
    }

    /// Delete the entry whose first cluster is `first`: mark it `0xE5` and free its chain.
    fn delete(&mut self, first: usize) {
        let mut cluster = first;
        loop {
            let next = self.fat[cluster];
            self.fat[cluster] = 0;
            if usize::from(next) >= usize::from(self.eoc()) - 7 || next == 0 {
                break;
            }
            cluster = usize::from(next);
        }
        let mark = |entries: &mut Vec<u8>| {
            for entry in entries.as_chunks_mut::<32>().0.iter_mut() {
                if u16::from_le_bytes([entry[0x1A], entry[0x1B]]) as usize == first {
                    entry[0] = 0xE5;
                }
            }
        };
        mark(&mut self.root);
        for (_, entries) in &mut self.subdirs {
            mark(entries);
        }
    }

    fn image(&self) -> Vec<u8> {
        let mut image = vec![0u8; self.sectors * BPS];
        let mut boot = vec![0u8; BPS];
        boot[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
        boot[3..11].copy_from_slice(b"MSWIN4.1");
        boot[0x0B..0x0D].copy_from_slice(&u16_of(BPS).to_le_bytes());
        boot[0x0D] = u8_of(self.spc);
        boot[0x0E..0x10].copy_from_slice(&1u16.to_le_bytes());
        boot[0x10] = 2;
        boot[0x11..0x13].copy_from_slice(&u16_of(ROOT_ENTRIES).to_le_bytes());
        boot[0x13..0x15].copy_from_slice(&u16_of(self.sectors).to_le_bytes());
        boot[0x15] = 0xF8;
        boot[0x16..0x18].copy_from_slice(&u16_of(self.fat_sectors).to_le_bytes());
        boot[0x26] = 0x29;
        boot[0x27..0x2B].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        boot[0x2B..0x36].copy_from_slice(b"LEGACYVOL  ");
        boot[0x36..0x3E].copy_from_slice(match self.width {
            Width::Fat12 => b"FAT12   ",
            Width::Fat16 => b"FAT16   ",
        });
        boot[510..512].copy_from_slice(&[0x55, 0xAA]);
        image[..BPS].copy_from_slice(&boot);
        // Both FAT copies.
        let mut raw = Vec::new();
        match self.width {
            Width::Fat16 => {
                for value in &self.fat {
                    raw.extend_from_slice(&value.to_le_bytes());
                }
            }
            Width::Fat12 => {
                for pair in self.fat.chunks(2) {
                    let a = pair[0] & 0x0FFF;
                    let b = pair.get(1).copied().unwrap_or(0) & 0x0FFF;
                    raw.push((a & 0xFF) as u8);
                    raw.push(u8::try_from(((a >> 8) | (b << 4)) & 0xFF).expect("masked"));
                    raw.push((b >> 4) as u8);
                }
            }
        }
        for copy in 0..2 {
            let at = BPS + copy * self.fat_sectors * BPS;
            let len = raw.len().min(self.fat_sectors * BPS);
            image[at..at + len].copy_from_slice(&raw[..len]);
        }
        let root_at = (1 + 2 * self.fat_sectors) * BPS;
        image[root_at..root_at + self.root.len()].copy_from_slice(&self.root);
        let cluster_at =
            |cluster: usize| self.data_start_sector() * BPS + (cluster - 2) * self.cluster_size();
        for (cluster, entries) in &self.subdirs {
            let at = cluster_at(*cluster);
            image[at..at + entries.len()].copy_from_slice(entries);
        }
        for (cluster, bytes) in &self.data {
            let at = cluster_at(*cluster);
            image[at..at + bytes.len()].copy_from_slice(bytes);
        }
        image
    }
}

fn detect(image: &[u8]) -> lazare::fs::FsInfo {
    let source = MemSource::new(image.to_vec());
    fs::probe(&source, 0, image.len() as u64, None, None)
        .expect("probe")
        .expect("detected")
}

fn deleted(image: &[u8]) -> Vec<lazare::fs::DeletedEntry> {
    let source = MemSource::new(image.to_vec());
    let info = detect(image);
    let ctx = VolumeCtx {
        source: &source,
        offset: 0,
        max_len: info.length,
        partition_index: None,
        partition_type: None,
        reads: MetadataReads::default(),
        fat: None,
    };
    fs::deleted_entries(&ctx, &DEFAULT_METADATA_LIMITS)
        .expect("metadata")
        .entries
}

fn read_back(image: &[u8], entry: &lazare::fs::DeletedEntry) -> Vec<u8> {
    entry
        .pieces
        .iter()
        .flat_map(|p| {
            let start = idx(p.physical_start.unwrap());
            image[start..start + idx(p.length)].to_vec()
        })
        .collect()
}

fn payloads(cluster: usize) -> (Vec<u8>, Vec<u8>) {
    (
        png_with_cluster_split(2 * cluster),
        jpeg_with_cluster_split(cluster + 300),
    )
}

#[test]
fn fat12_and_fat16_are_recognised_by_default_detection() {
    for (width, kind) in [(Width::Fat12, FsKind::Fat12), (Width::Fat16, FsKind::Fat16)] {
        let image = Volume::new(width).image();
        let source = MemSource::new(image.clone());
        let probed = fs::probe(&source, 0, image.len() as u64, None, None)
            .unwrap()
            .unwrap_or_else(|| panic!("{kind:?}: probe found nothing"));
        assert_eq!(probed.kind, kind);
        let detected = fs::detect(&source, image.len() as u64, None, None).unwrap();
        assert_eq!(detected.kind, kind);
    }
}

#[test]
fn detection_classifies_by_cluster_count_and_reads_free_space() {
    for (width, kind, clusters_at_most) in [
        (Width::Fat12, FsKind::Fat12, 4084u64),
        (Width::Fat16, FsKind::Fat16, 65524),
    ] {
        let mut volume = Volume::new(width);
        let cluster = volume.cluster_size();
        let (png, _) = payloads(cluster);
        let first = volume.add_file(b"A       PNG", &png, None);
        let used = png.len().div_ceil(cluster);
        let info = detect(&volume.image());
        assert_eq!(info.kind, kind);
        assert!(info.total_clusters <= clusters_at_most && info.total_clusters > 0);
        assert_eq!(info.label.as_deref(), Some("LEGACYVOL"));
        assert_eq!(info.free_clusters, info.total_clusters - used as u64);
        // Free space starts right after the file and never overlaps it.
        let data_start = (volume.data_start_sector() * BPS) as u64;
        assert_eq!(info.data_start, data_start);
        let expected_start = data_start + ((first + used - 2) * cluster) as u64;
        assert_eq!(info.free_extents[0].offset, expected_start);
    }
}

/// D-135 (review bug 1): the FAT width comes from the cluster count the boot
/// sector declares.  A FAT16 volume truncated so that fewer than 4,085
/// clusters remain in the image is still FAT16, and its 16-bit table is
/// decoded as such.
#[test]
fn a_truncated_fat16_image_is_still_read_as_fat16() {
    let mut volume = Volume::new(Width::Fat16);
    let cluster = volume.cluster_size();
    let (png, jpeg) = payloads(cluster);
    volume.add_file(b"A       PNG", &png, None);
    volume.add_file(b"B       JPG", &jpeg, None);
    let used = (png.len().div_ceil(cluster) + jpeg.len().div_ceil(cluster)) as u64;
    let kept_clusters = 3000usize;
    let mut image = volume.image();
    image.truncate((volume.data_start_sector() + kept_clusters * volume.spc) * BPS);
    let info = detect(&image);
    assert_eq!(info.kind, FsKind::Fat16, "declared 8,143 clusters: FAT16");
    assert_eq!(info.total_clusters, kept_clusters as u64);
    // Read as FAT12, the packed table would report garbage here.
    assert_eq!(info.free_clusters, info.total_clusters - used);
    assert!(info
        .free_extents
        .iter()
        .all(|e| e.offset + e.len <= image.len() as u64));
}

#[test]
fn deleted_files_in_the_fixed_root_and_in_subdirectories_are_recovered() {
    for width in [Width::Fat12, Width::Fat16] {
        let mut volume = Volume::new(width);
        let cluster = volume.cluster_size();
        let (png, jpeg) = payloads(cluster);
        let dir = volume.add_subdir(b"DCIM       ");
        let a = volume.add_file(b"HOLIDAY PNG", &png, None);
        let b = volume.add_file(b"IMG_0001JPG", &jpeg, Some(dir));
        let _kept = volume.add_file(b"KEPT    PNG", &png, None);
        volume.delete(a);
        volume.delete(b);
        let image = volume.image();
        let entries = deleted(&image);
        assert_eq!(entries.len(), 2, "the live file stays out");
        let source = if width == Width::Fat12 {
            "fat12_dir_entry"
        } else {
            "fat16_dir_entry"
        };
        // Deleting overwrites the first name byte, so it shows as `_` (as on FAT32).
        for (name, original) in [("_OLIDAY.PNG", &png), ("_MG_0001.JPG", &jpeg)] {
            let entry = entries
                .iter()
                .find(|e| e.name.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("{name} missing: {entries:?}"));
            assert_eq!(&read_back(&image, entry), original, "{name}");
            assert_eq!(entry.metadata_source, source);
            assert_eq!(entry.mtime.as_deref(), Some("2024-06-15T12:30:10Z"));
            assert!(entry.contiguity_assumed());
            assert_eq!(entry.overwritten_clusters, 0);
        }
    }
}

#[test]
fn a_fat12_chain_across_odd_and_even_entries_is_read_correctly() {
    // The packed 12-bit table is the easiest thing to get subtly wrong: lay
    // files out so that live chains start on both parities, and make sure the
    // free-space map and the overwrite check agree with the bytes.
    let mut volume = Volume::new(Width::Fat12);
    let cluster = volume.cluster_size();
    let (png, jpeg) = payloads(cluster);
    let a = volume.add_file(b"A       PNG", &png, None); // starts on an even cluster
    let b = volume.add_file(b"B       JPG", &jpeg, None);
    assert_ne!(a % 2, b % 2, "the two files start on different parities");
    volume.delete(a);
    // The newer file now occupies what the deleted one cannot claim.
    let info = detect(&volume.image());
    let used_by_b = jpeg.len().div_ceil(cluster) as u64;
    assert_eq!(info.free_clusters, info.total_clusters - used_by_b);
    let entries = deleted(&volume.image());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].overwritten_clusters, 0);
}

#[test]
fn a_reallocated_fat16_cluster_is_counted_against_the_deleted_file() {
    let mut volume = Volume::new(Width::Fat16);
    let cluster = volume.cluster_size();
    let (png, _) = payloads(cluster);
    let first = volume.add_file(b"VICTIM  PNG", &png, None);
    volume.delete(first);
    volume.fat[first + 1] = 0xFFFF; // another file took the second cluster
    let entries = deleted(&volume.image());
    assert_eq!(entries[0].overwritten_clusters, 1);
}

#[test]
fn hostile_bpbs_are_rejected_not_trusted() {
    let base = Volume::new(Width::Fat16).image();
    let mutations: &[(usize, &[u8])] = &[
        (0x0B, &[0, 0]), // zero sector size
        (0x0D, &[3]),    // sectors per cluster not a power of two
        (0x0E, &[0, 0]), // no reserved sectors
        (0x10, &[0]),    // no FATs
        (0x11, &[0, 0]), // no root entries: looks like FAT32 now
        (0x13, &[0, 0]), // zero total sectors
        (0x16, &[0, 0]), // zero FAT size
        (0x16, &[1, 0]), // FAT too small for the clusters
        (0x0D, &[128]),  // clusters collapse to a handful
    ];
    for (at, bytes) in mutations {
        let mut image = base.clone();
        image[*at..*at + bytes.len()].copy_from_slice(bytes);
        let source = MemSource::new(image.clone());
        let result = fs::probe(&source, 0, image.len() as u64, None, None);
        if let Ok(Some(info)) = &result {
            // Accepting is fine only when the geometry still fits the image.
            assert!(info.length <= image.len() as u64, "mutation {at:#x}");
            assert!(info
                .free_extents
                .iter()
                .all(|e| e.offset + e.len <= image.len() as u64));
        }
    }
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(args)
        .output()
        .unwrap()
}

fn scan_json(image: &Path, dir: &Path, extra: &[&str]) -> Value {
    let report = dir.join("report.json");
    let out_dir = dir.join("out");
    let mut args = vec![
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--min-size",
        "1",
        "--quiet",
        "--json-report",
        report.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    let out = run(&args);
    let data = stdfs::read(&report)
        .unwrap_or_else(|e| panic!("no report ({e}): {}", String::from_utf8_lossy(&out.stderr)));
    serde_json::from_slice(&data).unwrap()
}

#[test]
fn the_cli_recovers_names_from_a_fat16_volume_by_default_and_no_fs_opts_out() {
    let mut volume = Volume::new(Width::Fat16);
    let cluster = volume.cluster_size();
    let (png, jpeg) = payloads(cluster);
    let a = volume.add_file(b"TRIP    PNG", &png, None);
    let b = volume.add_file(b"PHOTO   JPG", &jpeg, None);
    volume.delete(a);
    volume.delete(b);
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("fat16.img");
    stdfs::write(&image, volume.image()).unwrap();

    // `--no-fs` is the escape hatch: no volume is read, the image is scanned raw.
    let raw = scan_json(&image, &dir.path().join("raw"), &["--no-fs"]);
    assert!(raw["volumes"].as_array().unwrap().is_empty());
    assert_eq!(raw["mode"], "raw");

    let report = scan_json(
        &image,
        &dir.path().join("ext"),
        &["--recover=metadata", "--types", "png,jpeg"],
    );
    assert_eq!(report["filesystem"]["kind"], "fat16");
    let names: Vec<_> = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["original_name"].as_str())
        .collect();
    assert!(
        names.contains(&"_RIP.PNG") && names.contains(&"_HOTO.JPG"),
        "{names:?}"
    );
    for file in report["files"].as_array().unwrap() {
        assert_eq!(file["contiguous_assumed"], true);
    }
}

fn fat32_with_backup_boot() -> Vec<u8> {
    let mut image = fat32_volume_sectors(2048);
    // BPB_BkBootSec = 6 and a copy of the boot sector there, as formatters do.
    image[0x32..0x34].copy_from_slice(&6u16.to_le_bytes());
    let boot = image[..BPS].to_vec();
    image[6 * BPS..7 * BPS].copy_from_slice(&boot);
    image
}

#[test]
fn a_wiped_fat32_boot_sector_is_recovered_from_its_backup() {
    let mut image = fat32_with_backup_boot();
    image[..BPS].fill(0);
    let source = MemSource::new(image.clone());
    let len = image.len() as u64;
    // `probe` reads the primary sector only; detection falls back to the backup.
    assert!(fs::probe(&source, 0, len, None, None).unwrap().is_none());
    let info = fs::detect(&source, len, None, None).unwrap();
    assert_eq!(info.kind, FsKind::Fat32);
    assert_eq!(
        info.details.get("boot_sector").map(String::as_str),
        Some("backup at byte 3072")
    );
}

#[test]
fn a_backup_that_does_not_point_at_itself_is_not_trusted() {
    let mut image = fat32_with_backup_boot();
    image[..BPS].fill(0);
    image[6 * BPS + 0x32..6 * BPS + 0x34].copy_from_slice(&7u16.to_le_bytes());
    let source = MemSource::new(image.clone());
    assert!(fs::detect(&source, image.len() as u64, None, None).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn corrupted_fat12_and_fat16_metadata_never_panics(
        wide in any::<bool>(),
        edits in proptest::collection::vec((0usize..40 * BPS, any::<u8>()), 1..8),
    ) {
        let mut volume = Volume::new(if wide { Width::Fat16 } else { Width::Fat12 });
        let cluster = volume.cluster_size();
        let (png, jpeg) = payloads(cluster);
        let a = volume.add_file(b"A       PNG", &png, None);
        let dir = volume.add_subdir(b"SUB        ");
        let b = volume.add_file(b"B       JPG", &jpeg, Some(dir));
        volume.delete(a);
        volume.delete(b);
        let mut image = volume.image();
        for (at, value) in edits {
            image[at] = value;
        }
        let source = MemSource::new(image.clone());
        let len = image.len() as u64;
        if let Ok(Some(info)) = fs::probe(&source, 0, len, None, None) {
            prop_assert!(info.free_extents.iter().all(|e| e.offset + e.len <= len));
            let ctx = VolumeCtx {
                source: &source,
                offset: 0,
                max_len: info.length,
                partition_index: None,
                partition_type: None,
                reads: MetadataReads::default(),
                fat: None,
            };
            if let Ok(found) = fs::deleted_entries(&ctx, &DEFAULT_METADATA_LIMITS) {
                for entry in found.entries {
                    for piece in entry.pieces {
                        if let Some(start) = piece.physical_start {
                            prop_assert!(start + piece.length <= len);
                        }
                    }
                }
            }
        }
    }
}

/// D-128, against the bar D-78 set for promoting a filesystem: `regions[]` is
/// sorted, disjoint and covers the whole image, and the rows marked scanned add
/// up to `bytes_scanned`.
fn assert_regions_tile(report: &Value, image_len: u64) {
    let regions = report["regions"].as_array().unwrap();
    assert!(!regions.is_empty(), "no regions: {report}");
    let mut end = 0u64;
    for (i, region) in regions.iter().enumerate() {
        let offset = region["offset"].as_u64().unwrap();
        let len = region["len"].as_u64().unwrap();
        assert!(len > 0, "region {i} is empty");
        assert_eq!(offset, end, "region {i} starts at {offset}, expected {end}");
        end = offset + len;
    }
    assert_eq!(end, image_len, "regions cover {end} of {image_len} bytes");
    let scanned: u64 = regions
        .iter()
        .filter(|r| r["scanned"].as_bool().unwrap())
        .map(|r| r["len"].as_u64().unwrap())
        .sum();
    assert_eq!(report["bytes_scanned"].as_u64().unwrap(), scanned);
}

#[test]
fn regions_tile_a_fat12_and_a_fat16_image_in_every_mode() {
    for width in [Width::Fat12, Width::Fat16] {
        let mut volume = Volume::new(width);
        let cluster = volume.cluster_size();
        let (png, jpeg) = payloads(cluster);
        let a = volume.add_file(b"TRIP    PNG", &png, None);
        let b = volume.add_file(b"PHOTO   JPG", &jpeg, None);
        volume.add_file(b"KEEP    TXT", b"this file stays allocated", None);
        volume.delete(a);
        volume.delete(b);
        let bytes = volume.image();
        let info = detect(&bytes);
        let entries = deleted(&bytes);
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("volume.img");
        stdfs::write(&image, &bytes).unwrap();
        let modes: [&[&str]; 4] = [
            &[],
            &["--mode", "allocated"],
            &["--mode", "raw"],
            &["--recover=metadata"],
        ];
        for (n, mode) in modes.iter().enumerate() {
            let mut extra = vec!["--types", "png,jpeg"];
            extra.extend_from_slice(mode);
            let report = scan_json(&image, &dir.path().join(format!("run{n}")), &extra);
            assert!(
                report["filesystem"]["kind"] == "fat12" || report["filesystem"]["kind"] == "fat16",
                "{mode:?}: {}",
                report["filesystem"]
            );
            assert_regions_tile(&report, bytes.len() as u64);
            if matches!(n, 0 | 3) {
                // unallocated modes: every byte of a deleted file is in a
                // scanned row and no scanned row starts in the metadata area
                let rows = scanned_rows(&report);
                assert!(rows.iter().all(|&(offset, _)| offset >= info.data_start));
                assert_eq!(entries.len(), 2);
                for entry in &entries {
                    for piece in &entry.pieces {
                        let start = piece.physical_start.unwrap();
                        assert!(
                            rows.iter()
                                .any(|&(o, l)| o <= start && start + piece.length <= o + l),
                            "{mode:?}: a deleted file's bytes are outside the scanned rows"
                        );
                    }
                }
            }
        }
    }
}

fn scanned_rows(report: &Value) -> Vec<(u64, u64)> {
    report["regions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["scanned"].as_bool().unwrap())
        .map(|r| (r["offset"].as_u64().unwrap(), r["len"].as_u64().unwrap()))
        .collect()
}

/// D-133: the quick test on the boot sector accepts any sector whose BPB fields
/// are in range, so the first FAT entry (the media descriptor) is checked as
/// well. In the soak that preceded the switch to default detection, 986,284 of
/// 1,000,000 random in-range boot sectors in front of a zeroed area were
/// accepted without this check and none with it.
#[test]
fn a_boot_sector_over_an_area_without_a_fat_is_not_taken_for_a_volume() {
    for (width, kind) in [(Width::Fat12, FsKind::Fat12), (Width::Fat16, FsKind::Fat16)] {
        let volume = Volume::new(width);
        let fats = BPS..BPS + 2 * volume.fat_sectors * BPS;
        let len = volume.sectors * BPS;
        for (first_byte, accepted) in [(0x00u8, false), (0xEF, false), (0xF0, true), (0xF8, true)] {
            let mut image = volume.image();
            image[fats.clone()].fill(0);
            image[BPS] = first_byte;
            image[BPS + volume.fat_sectors * BPS] = first_byte;
            let source = MemSource::new(image);
            let found = fs::probe(&source, 0, len as u64, None, None);
            if accepted {
                assert_eq!(found.unwrap().map(|info| info.kind), Some(kind));
            } else {
                let err = found.expect_err("a volume without a FAT must be refused");
                assert!(
                    format!("{err:#}").contains("media descriptor"),
                    "{kind:?} {first_byte:#04x}: {err:#}"
                );
                assert!(fs::detect(&source, len as u64, None, None).is_err());
            }
        }
    }
}

/// The same refusal seen from the CLI: the scan falls back to the raw scan, so
/// nothing that the earlier releases found is lost.
#[test]
fn a_fat16_volume_whose_fat_was_wiped_is_scanned_raw_with_a_warning() {
    let mut volume = Volume::new(Width::Fat16);
    let cluster = volume.cluster_size();
    let (png, jpeg) = payloads(cluster);
    let a = volume.add_file(b"TRIP    PNG", &png, None);
    let b = volume.add_file(b"PHOTO   JPG", &jpeg, None);
    volume.delete(a);
    volume.delete(b);
    let mut image = volume.image();
    let fats = BPS..BPS + 2 * volume.fat_sectors * BPS;
    image[fats].fill(0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wiped_fat.img");
    stdfs::write(&path, &image).unwrap();

    let report = scan_json(&path, dir.path(), &["--types", "png,jpeg"]);
    assert_eq!(report["mode"], "raw");
    assert!(report["volumes"].as_array().unwrap().is_empty());
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "FS_DETECTION_FAILED"));
    assert_eq!(report["files"].as_array().unwrap().len(), 2);
}

/// Sectors of formats that carry a partition table or a BPB-like header without
/// being FAT12/16, and random sectors with the signature planted, are not
/// volumes.
#[test]
fn sectors_of_other_formats_are_not_taken_for_a_fat_volume() {
    let probe = |sector: &[u8; BPS]| {
        let mut image = sector.to_vec();
        image.resize(4096, 0);
        let len = image.len() as u64;
        fs::probe(&MemSource::new(image), 0, len, None, None)
    };
    let signed = |mut sector: [u8; BPS]| {
        sector[510..512].copy_from_slice(&[0x55, 0xAA]);
        sector
    };

    // An MBR with one partition entry and no boot code, and a GPT protective MBR.
    let mut mbr = [0u8; BPS];
    mbr[446 + 4] = 0x0E;
    mbr[446 + 8..446 + 12].copy_from_slice(&2048u32.to_le_bytes());
    mbr[446 + 12..446 + 16].copy_from_slice(&30_000u32.to_le_bytes());
    assert!(matches!(probe(&signed(mbr)), Ok(None)));
    let mut protective = [0u8; BPS];
    protective[446 + 4] = 0xEE;
    protective[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    protective[446 + 12..446 + 16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(probe(&signed(protective)), Ok(None)));

    // A BitLocker volume header: NTFS-style BPB (no reserved sectors, no FATs).
    let mut bitlocker = [0u8; BPS];
    bitlocker[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    bitlocker[3..11].copy_from_slice(b"-FVE-FS-");
    bitlocker[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
    bitlocker[0x0D] = 8;
    bitlocker[0x15] = 0xF8;
    assert!(matches!(probe(&signed(bitlocker)), Ok(None)));

    // Random sectors with the signature planted: none is accepted.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..20_000 {
        let mut sector = [0u8; BPS];
        for chunk in sector.chunks_mut(8) {
            chunk.copy_from_slice(&next().to_le_bytes());
        }
        assert!(
            !matches!(probe(&signed(sector)), Ok(Some(_))),
            "a random sector was taken for a volume"
        );
    }
}

/// D-700 (review 2026-12-23, N3): FAT12/16 read only the first FAT copy, so
/// a first copy that lost a live file's chain reported the file's clusters
/// as free. The copies are now compared: when they disagree the volume is
/// kept with allocation unknown, its deleted files are still recovered
/// with an unknown allocation state, and `--mode unallocated` reads none of
/// it. A damaged first copy that is no FAT at all falls back to the second.
#[test]
fn d700_fat16_copies_that_disagree_leave_allocation_unknown() {
    let mut volume = Volume::new(Width::Fat16);
    let cluster = volume.cluster_size();
    let (png, jpeg) = payloads(cluster);
    let live = volume.add_file(b"KEEP    PNG", &png, None);
    let gone = volume.add_file(b"PHOTO   JPG", &jpeg, None);
    volume.delete(gone);
    let image = volume.image();
    let known = detect(&image);
    assert!(!known.allocation_unknown(), "{:?}", known.details);
    assert!(deleted(&image).iter().all(|e| !e.allocation_unknown));

    let mut damaged = image.clone();
    damaged[BPS + live * 2..BPS + live * 2 + 2].fill(0);
    let info = detect(&damaged);
    assert_eq!(info.kind, FsKind::Fat16);
    assert!(info.allocation_unknown(), "{:?}", info.details);
    assert!(info.free_extents.is_empty());
    assert_eq!(info.free_clusters, 0);
    let entries = deleted(&damaged);
    assert!(!entries.is_empty());
    assert!(entries.iter().all(|e| e.allocation_unknown), "{entries:?}");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fat_copies_differ.img");
    stdfs::write(&path, &damaged).unwrap();
    let report = scan_json(&path, dir.path(), &["--mode", "unallocated"]);
    assert_eq!(report["filesystem"]["details"]["allocation"], "unknown");
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "VOLUME_ALLOCATION_UNKNOWN"));
    assert!(report["files"].as_array().unwrap().is_empty());

    // A first copy without a media descriptor is no FAT: the second is used.
    let mut wiped = image;
    wiped[BPS..BPS + volume.fat_sectors * BPS].fill(0);
    let info = detect(&wiped);
    assert!(!info.allocation_unknown(), "{:?}", info.details);
    assert!(
        info.details["fat_copy"].contains("copy 2"),
        "{:?}",
        info.details
    );
}
