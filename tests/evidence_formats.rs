//! B-04 evidence format coverage.
//!
//! Fixtures are generated in memory and written to a temporary directory.
//! Each container must expose exactly the same byte stream as the raw image;
//! the stdout contract is checked separately for stdin.

mod common;

use common::mixed_raw_image;
use lazare::image::fuzz_support::{
    build_e01, build_vhd_dynamic, build_vhd_dynamic_with_hole, build_vhd_fixed, build_vmdk_flat,
    build_vmdk_sparse, build_vmdk_sparse_with_hole, pad_to_sector,
};
use lazare::io::{open_image, read_exact_at, ImageSource, InputFormat};
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lazare")
}

fn read_all(source: &dyn ImageSource) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0u8; source.len() as usize];
    read_exact_at(source, &mut data, 0)?;
    Ok(data)
}

fn open_and_compare(path: &Path, expected: InputFormat, data: &[u8]) {
    let opened = open_image(path, InputFormat::Auto).unwrap();
    assert_eq!(opened.format, expected, "format for {}", path.display());
    assert_eq!(
        opened.len,
        data.len() as u64,
        "length for {}",
        path.display()
    );
    let identity = opened
        .identity
        .as_ref()
        .expect("disk-backed source has an identity");
    let (size, mtime, readable) = identity.current();
    assert!(
        readable,
        "backing files are readable for {}",
        path.display()
    );
    assert_eq!(size, identity.initial_size());
    assert_eq!(mtime, identity.initial_mtime());
    let actual = read_all(opened.source.as_ref())
        .unwrap_or_else(|e| panic!("read failed for {}: {e}", path.display()));
    assert_eq!(actual, data, "bytes for {}", path.display());
}

#[test]
fn split_raw_segments_are_concatenated() {
    let dir = tempfile::tempdir().unwrap();
    let data = mixed_raw_image();
    let mid = data.len() / 2;
    let first = dir.path().join("disk.001");
    let second = dir.path().join("disk.002");
    fs::write(&first, &data[..mid]).unwrap();
    fs::write(&second, &data[mid..]).unwrap();
    open_and_compare(&first, InputFormat::Split, &data);

    // Naming any segment finds the whole set.
    open_and_compare(&second, InputFormat::Split, &data);

    // The logical size differs from each segment's size, but stable backing
    // files must not produce a false IMAGE_MODIFIED warning.
    let output = dir.path().join("split-out");
    let report_path = dir.path().join("split-report.json");
    let result = Command::new(bin())
        .args([
            "scan",
            first.to_str().unwrap(),
            "--input-format",
            "split",
            "--output",
            output.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--quiet",
            "--json-report",
            report_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["input"]["unchanged"], true);
    assert_eq!(report["input"]["size"].as_u64().unwrap(), data.len() as u64);
    assert!(!report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "IMAGE_MODIFIED"));
}

/// D-181 (M8): a split set and a VMDK descriptor named by a bare file name,
/// relative to the current directory, open.
#[test]
fn d181_bare_relative_names_open() {
    let dir = tempfile::tempdir().unwrap();
    let data = pad_to_sector(&mixed_raw_image());
    let mid = data.len() / 2;
    fs::write(dir.path().join("disk.001"), &data[..mid]).unwrap();
    fs::write(dir.path().join("disk.002"), &data[mid..]).unwrap();
    let (descriptor, flat) = build_vmdk_flat(&data);
    fs::write(dir.path().join("flat.vmdk"), descriptor).unwrap();
    fs::write(dir.path().join("disk-flat.vmdk"), flat).unwrap();
    for (name, format) in [("disk.001", "split"), ("flat.vmdk", "vmdk")] {
        let result = Command::new(bin())
            .current_dir(dir.path())
            .args([
                "scan",
                name,
                "--input-format",
                format,
                "--output",
                &format!("out-{format}"),
                "--mode",
                "raw",
                "--no-fs",
                "--quiet",
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn e01_uncompressed_and_compressed_chunks_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let data = pad_to_sector(&mixed_raw_image());
    for (name, compressed) in [("plain.E01", false), ("zlib.E01", true)] {
        let path: PathBuf = dir.path().join(name);
        fs::write(&path, build_e01(&data, compressed)).unwrap();
        open_and_compare(&path, InputFormat::E01, &data);
    }
}

#[test]
fn vhd_fixed_and_dynamic_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let data = mixed_raw_image();
    let fixed = dir.path().join("fixed.vhd");
    let dynamic = dir.path().join("dynamic.vhd");
    fs::write(&fixed, build_vhd_fixed(&data)).unwrap();
    fs::write(&dynamic, build_vhd_dynamic(&data)).unwrap();
    open_and_compare(&fixed, InputFormat::Vhd, &data);
    open_and_compare(&dynamic, InputFormat::Vhd, &data);

    let (sparse, sparse_data) = build_vhd_dynamic_with_hole();
    let sparse_path = dir.path().join("hole.vhd");
    fs::write(&sparse_path, sparse).unwrap();
    open_and_compare(&sparse_path, InputFormat::Vhd, &sparse_data);

    // A read that crosses an unallocated block must continue into the next
    // allocated block instead of zero-filling the whole caller buffer.
    let opened = open_image(&sparse_path, InputFormat::Vhd).unwrap();
    let mut buf = vec![0u8; 32];
    read_exact_at(
        opened.source.as_ref(),
        &mut buf,
        (2 * 64 * 1024 - 12) as u64,
    )
    .unwrap();
    assert!(buf[..12].iter().all(|b| *b == 0));
    assert!(buf[12..].iter().all(|b| *b == 0xBB));
}

#[test]
fn vmdk_flat_and_sparse_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let data = pad_to_sector(&mixed_raw_image());
    let (descriptor, flat) = build_vmdk_flat(&data);
    let descriptor_path = dir.path().join("flat.vmdk");
    fs::write(&descriptor_path, descriptor).unwrap();
    fs::write(dir.path().join("disk-flat.vmdk"), flat).unwrap();
    open_and_compare(&descriptor_path, InputFormat::Vmdk, &data);

    let sparse_path = dir.path().join("sparse.vmdk");
    fs::write(&sparse_path, build_vmdk_sparse(&data)).unwrap();
    open_and_compare(&sparse_path, InputFormat::Vmdk, &data);

    let (sparse, sparse_data) = build_vmdk_sparse_with_hole();
    let sparse_path = dir.path().join("hole.vmdk");
    fs::write(&sparse_path, sparse).unwrap();
    open_and_compare(&sparse_path, InputFormat::Vmdk, &sparse_data);

    // A read that crosses an unallocated grain must continue into the next
    // allocated grain instead of zero-filling the whole caller buffer.
    let opened = open_image(&sparse_path, InputFormat::Vmdk).unwrap();
    let mut buf = vec![0u8; 32];
    read_exact_at(opened.source.as_ref(), &mut buf, (2 * 16 * 512 - 12) as u64).unwrap();
    assert!(buf[..12].iter().all(|b| *b == 0));
    assert!(buf[12..].iter().all(|b| *b == 0xBB));
}

#[test]
fn stdin_scan_reports_stdin_as_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("out");
    let report_path = dir.path().join("report.json");
    let mut child = Command::new(bin())
        .args([
            "scan",
            "-",
            "--output",
            output.to_str().unwrap(),
            "--mode",
            "raw",
            "--min-size",
            "1",
            "--quiet",
            "--json-report",
            report_path.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&mixed_raw_image())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    // The fixture has no filesystem: the whole stream is scanned raw and the
    // run is complete, with an info note (D-168).
    assert_eq!(
        result.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "NO_FILESYSTEM_FOUND"));
    assert_eq!(report["image"], "-");
    assert_eq!(report["input"]["path"], "-");
    assert_eq!(report["input"]["format"], "stdin");
    assert_eq!(
        report["input"]["logical_size"],
        mixed_raw_image().len() as u64
    );
    assert_eq!(
        report["input"]["logical_size_after"],
        mixed_raw_image().len() as u64
    );
    assert_eq!(
        report["input"]["physical_size"],
        mixed_raw_image().len() as u64
    );
    assert_eq!(
        report["input"]["physical_size_after"],
        mixed_raw_image().len() as u64
    );
    assert_eq!(report["input"]["files"].as_array().unwrap().len(), 0);
    assert!(report["input"]["unchanged"].is_null());
    assert!(report["input"]["modified_unix"].is_null());
    assert_eq!(report["stats"]["carved"].as_u64().unwrap(), 3);
}

/// H-25: a compressed E01 must report its logical reconstruction size and the
/// physical size of its backing segment separately.
#[test]
fn compressed_e01_report_records_logical_and_physical_identity() {
    let dir = tempfile::tempdir().unwrap();
    let logical = pad_to_sector(&mixed_raw_image());
    let container = dir.path().join("compressed.E01");
    let physical = build_e01(&logical, true);
    fs::write(&container, &physical).unwrap();
    let output = dir.path().join("out");
    let report_path = dir.path().join("report.json");
    let result = Command::new(bin())
        .args([
            "scan",
            container.to_str().unwrap(),
            "--input-format",
            "e01",
            "-o",
            output.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--quiet",
            "--json-report",
            report_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let input = &report["input"];
    assert_eq!(input["format"], "e01");
    assert_eq!(input["logical_size"], logical.len() as u64);
    assert_eq!(input["logical_size_after"], logical.len() as u64);
    assert_eq!(input["physical_size"], physical.len() as u64);
    assert_eq!(input["physical_size_after"], physical.len() as u64);
    assert_eq!(input["size"], logical.len() as u64);
    assert_eq!(input["size_after"], physical.len() as u64);
    assert_eq!(input["unchanged"], true);
    let files = input["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "unexpected files: {files:?}");
    assert_eq!(files[0]["path"], container.to_str().unwrap());
    assert_eq!(files[0]["size"], physical.len() as u64);
    assert!(files[0]["modified_unix"].is_number());
}

/// H-25: a monolithic VMDK records every backing file and the descriptor's
/// logical capacity without conflating them.
#[test]
fn vmdk_report_records_logical_and_physical_identity() {
    let dir = tempfile::tempdir().unwrap();
    let logical = pad_to_sector(&mixed_raw_image());
    let container = dir.path().join("sparse.vmdk");
    let physical = build_vmdk_sparse(&logical);
    fs::write(&container, &physical).unwrap();
    let output = dir.path().join("out");
    let report_path = dir.path().join("report.json");
    let result = Command::new(bin())
        .args([
            "scan",
            container.to_str().unwrap(),
            "--input-format",
            "vmdk",
            "-o",
            output.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--quiet",
            "--json-report",
            report_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let input = &report["input"];
    assert_eq!(input["format"], "vmdk");
    assert_eq!(input["logical_size"], logical.len() as u64);
    assert_eq!(input["logical_size_after"], logical.len() as u64);
    assert_eq!(input["physical_size"], physical.len() as u64);
    assert_eq!(input["physical_size_after"], physical.len() as u64);
    assert_eq!(input["size"], logical.len() as u64);
    assert_eq!(input["size_after"], physical.len() as u64);
    assert_eq!(input["unchanged"], true);
    let files = input["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "unexpected files: {files:?}");
    assert_eq!(files[0]["path"], container.to_str().unwrap());
    assert_eq!(files[0]["size"], physical.len() as u64);
    assert!(files[0]["modified_unix"].is_number());
}

/// H-36: a split image with `.001`, `.002` and `.004` must warn about the
/// missing `.003`, read only the prefix before the gap, and exit 3.
#[test]
fn split_gap_warns_and_stops_at_the_gap() {
    let dir = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..3072u32).map(|i| i as u8).collect();
    let third = data.len() / 3;
    let first = dir.path().join("gap.001");
    let second = dir.path().join("gap.002");
    let fourth = dir.path().join("gap.004");
    fs::write(&first, &data[..third]).unwrap();
    fs::write(&second, &data[third..2 * third]).unwrap();
    fs::write(&fourth, &data[2 * third..]).unwrap();

    let opened = open_image(&first, InputFormat::Split).unwrap();
    assert_eq!(opened.len, (2 * third) as u64);
    assert!(
        opened.warnings.iter().any(|w| w.code == "SPLIT_SEGMENT_GAP"
            && w.message.contains('3')
            && w.message.contains("gap.002")),
        "missing split warning: {:?}",
        opened.warnings
    );
    let mut actual = vec![0u8; opened.len as usize];
    read_exact_at(opened.source.as_ref(), &mut actual, 0).unwrap();
    assert_eq!(actual, data[..2 * third]);

    let output = dir.path().join("gap-out");
    let report_path = dir.path().join("gap-report.json");
    let result = Command::new(bin())
        .args([
            "scan",
            first.to_str().unwrap(),
            "--input-format",
            "split",
            "--output",
            output.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--types",
            "jpeg",
            "--min-size",
            "1",
            "--quiet",
            "--json-report",
            report_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert!(
        report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "SPLIT_SEGMENT_GAP"),
        "missing SPLIT_SEGMENT_GAP: {report}"
    );
    assert_eq!(report["image_size"].as_u64().unwrap(), (2 * third) as u64);
}

/// H-36: VHD/VMDK are wrapped by the read-error policy.  A dynamic VHD whose
/// allocated block points past EOF is zero-filled and recorded by default.
#[test]
fn vhd_short_read_uses_the_read_error_policy() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![0xABu8; 1024];
    let mut image = build_vhd_dynamic(&data);
    let beyond = ((image.len() / 512) as u32) + 8;
    image[1536..1540].copy_from_slice(&beyond.to_be_bytes());
    let path = dir.path().join("missing-block.vhd");
    fs::write(&path, &image).unwrap();

    let opts = lazare::io::OpenOptions {
        on_read_error: lazare::io::OnReadError::ZeroFill,
        ..Default::default()
    };
    let opened = lazare::io::open_image_with_options(&path, InputFormat::Vhd, &opts).unwrap();
    let mut buf = vec![0xFFu8; 512];
    assert_eq!(opened.source.read_at(0, &mut buf).unwrap(), 512);
    assert!(
        buf.iter().all(|b| *b == 0),
        "short read was not zero-filled"
    );
    let regions = opened.unreadable_regions.lock().unwrap();
    assert_eq!(regions.len(), 1, "regions: {regions:?}");
    assert_eq!(regions[0].offset, 0);
    assert_eq!(regions[0].len, 512);
    assert!(regions[0].detail.is_some());

    let opts = lazare::io::OpenOptions {
        on_read_error: lazare::io::OnReadError::Abort,
        ..Default::default()
    };
    let opened = lazare::io::open_image_with_options(&path, InputFormat::Vhd, &opts).unwrap();
    let mut buf = vec![0u8; 512];
    assert!(opened.source.read_at(0, &mut buf).is_err());
    assert_eq!(opened.unreadable_regions.lock().unwrap().len(), 1);
}

/// H-36 (L24): a read that crosses the declared disk length is clamped to
/// `len - offset`, even though the allocated block holds more bytes.
#[test]
fn vhd_read_crossing_the_declared_length_is_clamped() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![0xABu8; 1024];
    let path = dir.path().join("clamped.vhd");
    fs::write(&path, build_vhd_dynamic(&data)).unwrap();

    let opened =
        lazare::io::open_image_with_options(&path, InputFormat::Vhd, &Default::default()).unwrap();
    assert_eq!(opened.len, 1024);
    let mut buf = vec![0xFFu8; 512];
    assert_eq!(opened.source.read_at(1000, &mut buf).unwrap(), 24);
    assert!(buf[..24].iter().all(|b| *b == 0xAB));
    assert!(
        opened.unreadable_regions.lock().unwrap().is_empty(),
        "a clamp at the declared end is not an unreadable region"
    );
}

/// H-36: a truncated flat VMDK extent is governed by the same policy.
#[test]
fn vmdk_short_read_uses_the_read_error_policy() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![0xCDu8; 1024];
    let (descriptor, flat) = build_vmdk_flat(&data);
    let descriptor_path = dir.path().join("short.vmdk");
    let flat_path = dir.path().join("disk-flat.vmdk");
    fs::write(&descriptor_path, descriptor).unwrap();
    fs::write(&flat_path, flat).unwrap();

    let opts = lazare::io::OpenOptions {
        on_read_error: lazare::io::OnReadError::ZeroFill,
        ..Default::default()
    };
    let opened =
        lazare::io::open_image_with_options(&descriptor_path, InputFormat::Vmdk, &opts).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&flat_path)
        .unwrap()
        .set_len(0)
        .unwrap();
    let mut buf = vec![0xFFu8; 512];
    assert_eq!(opened.source.read_at(0, &mut buf).unwrap(), 512);
    assert!(buf.iter().all(|b| *b == 0));
    let regions = opened.unreadable_regions.lock().unwrap();
    assert_eq!(regions.len(), 1, "regions: {regions:?}");
    assert_eq!(regions[0].offset, 0);
    assert_eq!(regions[0].len, 512);
}

/// H-36 (Q15 mechanism): `--vhd-sector-bitmap honour` returns zeroes for a
/// sector whose bit is clear; the default `ignore` keeps the old bytes.
#[test]
fn vhd_sector_bitmap_option_is_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![0xABu8; 1024];
    let mut image = build_vhd_dynamic(&data);
    // The fixture's block bitmap lives at 2048; mark every sector present,
    // then clear sector 1 (LSB-first).
    image[2048..2048 + 16].fill(0xFF);
    image[2048] &= !0x02;
    let path = dir.path().join("bitmap.vhd");
    fs::write(&path, &image).unwrap();

    let ignore = lazare::io::OpenOptions::default();
    let opened = lazare::io::open_image_with_options(&path, InputFormat::Vhd, &ignore).unwrap();
    let mut all = vec![0u8; 1024];
    read_exact_at(opened.source.as_ref(), &mut all, 0).unwrap();
    assert!(all.iter().all(|b| *b == 0xAB), "ignore changed the bytes");

    let honour = lazare::io::OpenOptions {
        vhd_sector_bitmap: lazare::io::VhdSectorBitmap::Honour,
        ..Default::default()
    };
    let opened = lazare::io::open_image_with_options(&path, InputFormat::Vhd, &honour).unwrap();
    let mut all = vec![0u8; 1024];
    read_exact_at(opened.source.as_ref(), &mut all, 0).unwrap();
    assert!(all[..512].iter().all(|b| *b == 0xAB));
    assert!(
        all[512..].iter().all(|b| *b == 0),
        "cleared bit was not honoured"
    );
}

/// H-36: a `u64::MAX` stdin cap is a typed error, not an overflow panic.
#[test]
fn max_stdin_bytes_overflow_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("out");
    let result = Command::new(bin())
        .args([
            "scan",
            "-",
            "--input-format",
            "stdin",
            "--output",
            output.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--max-stdin-bytes",
            "18446744073709551615",
            "--quiet",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("too large"), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}

/// D-191 (B9): a read of a fixed VHD that crosses the guest size stops there
/// and never returns the footer ("conectix") as disk data.
#[test]
fn d191_fixed_vhd_read_stops_before_the_footer() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![0xABu8; 1024];
    let path = dir.path().join("fixed.vhd");
    fs::write(&path, build_vhd_fixed(&data)).unwrap();
    let opened =
        lazare::io::open_image_with_options(&path, InputFormat::Vhd, &Default::default()).unwrap();
    assert_eq!(opened.len, 1024);
    let mut buf = vec![0u8; 1024];
    let got = opened.source.read_at(512, &mut buf).unwrap();
    assert_eq!(got, 512);
    assert!(buf[..512].iter().all(|b| *b == 0xAB));
    assert!(!buf.windows(8).any(|w| w == b"conectix"));
}

/// D-253: `--log-file` naming a later segment of a split image is refused
/// before anything is written to it, for `scan`, `info` and `image`.
#[test]
fn d253_log_file_on_a_later_segment_is_refused_unwritten() {
    let dir = tempfile::tempdir().unwrap();
    let data = pad_to_sector(&mixed_raw_image());
    let mid = data.len() / 2;
    let first = dir.path().join("disk.001");
    let second = dir.path().join("disk.002");
    fs::write(&first, &data[..mid]).unwrap();
    fs::write(&second, &data[mid..]).unwrap();
    let out = dir.path().join("out");
    let copy = dir.path().join("copy.raw");
    let runs: [Vec<&std::ffi::OsStr>; 3] = [
        vec![
            "scan".as_ref(),
            first.as_os_str(),
            "--output".as_ref(),
            out.as_os_str(),
            "--mode".as_ref(),
            "raw".as_ref(),
            "--no-fs".as_ref(),
        ],
        vec!["info".as_ref(), first.as_os_str()],
        vec![
            "image".as_ref(),
            first.as_os_str(),
            "--output".as_ref(),
            copy.as_os_str(),
        ],
    ];
    for args in runs {
        let result = Command::new(bin())
            .args(&args)
            .arg("--log-file")
            .arg(&second)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{args:?}: {stderr}");
        assert!(stderr.contains("--log-file"), "{args:?}: {stderr}");
        assert_eq!(
            fs::read(&second).unwrap(),
            &data[mid..],
            "{args:?} wrote to the segment"
        );
    }
    // A new log file is still written, even when the run then fails.
    let log = dir.path().join("run.log");
    Command::new(bin())
        .arg("info")
        .arg(&first)
        .arg("--log-file")
        .arg(&log)
        .output()
        .unwrap();
    assert!(!fs::read_to_string(&log).unwrap().is_empty());
}

/// D-244: a VMDK descriptor made only of ZERO extents opens and reads zeros.
#[test]
fn d244_zero_only_vmdk_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zero.vmdk");
    fs::write(
        &path,
        "# Disk DescriptorFile\nversion=1\n# Extent description\nRW 16 ZERO\n",
    )
    .unwrap();
    let opened = open_image(&path, InputFormat::Vmdk).expect("a ZERO-only VMDK opens");
    assert_eq!(opened.len, 16 * 512);
    assert_eq!(
        read_all(opened.source.as_ref()).unwrap(),
        vec![0u8; 16 * 512]
    );
}

/// D-245: when two files claim one segment number, the one named like the
/// given first segment wins, whatever order the directory lists them in.
#[test]
fn d245_duplicate_split_segment_prefers_the_matching_name() {
    let dir = tempfile::tempdir().unwrap();
    let data = pad_to_sector(&mixed_raw_image());
    let mid = data.len() / 2;
    fs::write(dir.path().join("disk.001"), &data[..mid]).unwrap();
    fs::write(dir.path().join("disk.002"), &data[mid..]).unwrap();
    // Same number, wider extension: not the set the examiner named.
    fs::write(dir.path().join("disk.0002"), vec![0xAA; data.len() - mid]).unwrap();
    let opened = open_image(&dir.path().join("disk.001"), InputFormat::Split).unwrap();
    assert_eq!(read_all(opened.source.as_ref()).unwrap(), data);
}

/// Run a command with `data` on its standard input; exit code and stderr.
fn with_stdin(args: &[&str], data: &[u8]) -> (Option<i32>, String) {
    let mut child = Command::new(bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// D-794: the first sector of a VHDX, QCOW2 and VDI image (`file` names the
/// same formats for these bytes), padded with zeros.
fn unsupported_containers() -> [(&'static str, Vec<u8>); 3] {
    let mut vdi = b"<<< Oracle VM VirtualBox Disk Image >>>\n".to_vec();
    vdi.resize(0x40, 0);
    vdi.extend_from_slice(b"\x7f\x10\xda\xbe\x01\x00\x01\x00");
    [
        ("VHDX", b"vhdxfileM\0i\0c\0r\0o\0".to_vec()),
        ("QCOW", b"QFI\xfb\0\0\0\x03".to_vec()),
        ("VDI", vdi),
    ]
    .map(|(name, mut data)| {
        data.resize(128 * 1024, 0);
        (name, data)
    })
}

/// D-794: a disk image in a format Lazare does not read is refused by name.
/// It used to be read as raw data: exit 0, no warning, and offsets that are
/// not the disk's.
#[test]
fn d794_unsupported_containers_are_refused_by_name() {
    let dir = tempfile::tempdir().unwrap();
    for (name, data) in unsupported_containers() {
        let path = dir.path().join(format!("{name}.img"));
        fs::write(&path, &data).unwrap();
        let error = open_image(&path, InputFormat::Auto)
            .err()
            .unwrap_or_else(|| panic!("{name} was opened"));
        let error = format!("{error:#}");
        assert!(error.contains(name), "{error}");
        assert!(error.contains("--input-format raw"), "{error}");
        // The way out for someone who wants the container's own bytes.
        let raw = open_image(&path, InputFormat::Raw).unwrap();
        assert_eq!(read_all(raw.source.as_ref()).unwrap(), data);

        let (image, out) = (path.to_str().unwrap(), dir.path().join("out"));
        for args in [
            vec!["info", image],
            vec!["image", image, "--hash-only"],
            vec!["scan", image, "-o", out.to_str().unwrap()],
        ] {
            let run = Command::new(bin()).args(&args).output().unwrap();
            assert_eq!(run.status.code(), Some(1), "{name}: {args:?}");
        }
        assert!(!out.exists(), "{name}: a refused image leaves no output");
    }
}

/// D-794: a VHD whose footer fails its checksum, or was cut off, is refused.
#[test]
fn d794_a_vhd_with_a_damaged_footer_is_refused() {
    let data = pad_to_sector(&mixed_raw_image());
    let mut fixed = build_vhd_fixed(&data);
    let at = fixed.len() - 512;
    fixed[at + 64] ^= 0x55;
    let dynamic = build_vhd_dynamic(&data);
    let cut = dynamic[..dynamic.len() - 512].to_vec();
    // Type 4 with a wrong checksum in both copies of the footer.
    let mut differencing = dynamic;
    let at = differencing.len() - 512;
    differencing[63] = 4;
    differencing[at + 63] = 4;
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [("fixed", fixed), ("cut", cut), ("diff", differencing)] {
        let path = dir.path().join(format!("{name}.vhd"));
        fs::write(&path, &bytes).unwrap();
        let error = open_image(&path, InputFormat::Auto)
            .err()
            .unwrap_or_else(|| panic!("{name} was opened"));
        let error = format!("{error:#}");
        assert!(error.contains("VHD image whose footer"), "{name}: {error}");
        assert!(open_image(&path, InputFormat::Raw).is_ok(), "{name}");
    }
}

/// D-794, H-24: signatures inside a raw image, and the bare VHD cookie at its
/// last sector, do not make it a container.
#[test]
fn d794_container_signatures_inside_a_raw_image_change_nothing() {
    let mut data = vec![0u8; 1024 * 1024];
    for (index, (_, container)) in unsupported_containers().iter().enumerate() {
        let at = 64 * 1024 * (index + 1) + 512;
        data[at..at + 512].copy_from_slice(&container[..512]);
    }
    let last = data.len() - 512;
    data[last..last + 8].copy_from_slice(b"conectix");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk.raw");
    fs::write(&path, &data).unwrap();
    open_and_compare(&path, InputFormat::Raw, &data);
}

/// D-794: stdin is raw data, so a container there is refused as well, unless
/// `--input-format stdin` asks for its bytes.
#[test]
fn d794_a_container_on_stdin_is_refused() {
    let e01 = build_e01(&mixed_raw_image(), true);
    let vhdx = unsupported_containers()[0].1.clone();
    for (name, data) in [("E01", e01), ("VHDX", vhdx)] {
        let (code, stderr) = with_stdin(&["image", "-", "--hash-only"], &data);
        assert_eq!(code, Some(1), "{name}: {stderr}");
        assert!(stderr.contains(name), "{name}: {stderr}");
        assert!(stderr.contains("--input-format stdin"), "{name}: {stderr}");
        let raw = ["image", "-", "--hash-only", "--input-format", "stdin"];
        let (code, stderr) = with_stdin(&raw, &data);
        assert_eq!(code, Some(0), "{name}: {stderr}");
    }
}
