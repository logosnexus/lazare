//! D-814: the JSON report is written row by row, with the bytes it had when
//! the whole report was one tree in memory.

mod common;

use common::{fat32_with_pieces, png_1x1, scan_options, MemSource, JPEG_1X1};
use lazare::fs::{Region, RegionKind};
use lazare::image::UnreadableRegion;
use lazare::io::ImageSource;
use lazare::report::write_json;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanReport};
use lazare::signatures::FileType;
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// The peak of memory belongs to the whole process, so the tests take turns.
static ALONE: Mutex<()> = Mutex::new(());

/// A scan of a small FAT32 volume with files in its free space.
fn small_report() -> ScanReport {
    let png = png_1x1();
    let image = fat32_with_pieces(2048, 1, &[(0, JPEG_1X1), (8, &png), (16, JPEG_1X1)]);
    let source = MemSource::new(image);
    let volume = lazare::fs::detect(&source, source.len(), None, None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let input = ScanInput {
        source: &source,
        image: "rows.img",
        image_identity: None,
        image_len: source.len(),
        volumes: std::slice::from_ref(&volume),
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &Arc::new(Mutex::new(Vec::new())),
        skip_unreadable: false,
        interrupt: None,
    };
    let types = vec![FileType::Jpeg, FileType::Png];
    let opts = scan_options(types, ScanMode::Unallocated);
    let mut report = run_scan(&input, &opts, &ScanContext::default()).unwrap();
    assert_eq!(report.files.len(), 3);
    let region = |offset| Region {
        kind: RegionKind::Free,
        offset,
        len: 512,
        scanned: true,
        partition_index: None,
        may_contain_allocated: false,
        extent_id: Some(0),
        summarized: false,
    };
    report.regions = vec![region(0), region(512)];
    report.unreadable_regions = vec![UnreadableRegion {
        offset: 1024,
        len: 512,
        reason: "test".into(),
        detail: None,
    }];
    report
}

#[test]
fn d814_the_rows_are_written_as_the_whole_tree_was() {
    let _alone = ALONE.lock();
    let report = small_report();
    let tree = serde_json::to_value(&report).unwrap();
    assert!(!tree["filesystem"]["free_extents"]
        .as_array()
        .unwrap()
        .is_empty());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.json");
    write_json(&report, &path, 2).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(written, serde_json::to_string_pretty(&tree).unwrap());

    // Schema 1 has fewer keys; those it has say the same.
    write_json(&report, &path, 1).unwrap();
    let old: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(old["filesystem"], tree["filesystem"]);
    assert!(old.get("regions").is_none() && old.get("unreadable_regions").is_none());
    let rows = old["files"].as_array().unwrap();
    assert_eq!(rows.len(), report.files.len());
    for (row, full) in rows.iter().zip(tree["files"].as_array().unwrap()) {
        let row = row.as_object().unwrap();
        assert!(row.contains_key("sha256") && !row.contains_key("validity"));
        assert!(row.iter().all(|(key, value)| full[key] == *value));
    }
}

#[cfg(target_os = "linux")]
fn peak_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"));
    let number = line.unwrap().split_whitespace().next().unwrap();
    number.parse().unwrap()
}

/// The tree took more than 5 KiB per file, outside `--max-memory`: a raw scan
/// that wrote 122,292 files peaked at 1,287 MiB under a limit of 1 GiB.
#[cfg(target_os = "linux")]
#[test]
fn d814_a_long_report_needs_no_memory_of_its_own() {
    let _alone = ALONE.lock();
    let mut report = small_report();
    report.files = vec![report.files[0].clone(); 20_000];
    report.regions = vec![report.regions[0].clone(); 20_000];
    let volume = report.filesystem.as_mut().unwrap();
    volume.free_extents = vec![volume.free_extents[0]; 20_000];
    let dir = tempfile::tempdir().unwrap();
    let before = peak_kib();
    write_json(&report, &dir.path().join("report.json"), 2).unwrap();
    // Linux adds up its page counts per processor only roughly, so the second
    // reading can be a little lower than the first.
    let grown = peak_kib().saturating_sub(before);
    assert!(
        grown <= 8 * 1024,
        "writing the report took {grown} KiB more"
    );
}
