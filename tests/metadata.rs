//! H-28/H-29: opt-in recovery from deleted FAT32 directory entries and NTFS
//! `$MFT` records. Default output stays byte-for-byte unchanged.

mod common;

use common::{
    fat32_volume_sectors_spc, png_1x1, png_with_cluster_split, scan_options, FailingSource,
    JPEG_1X1,
};
use lazare::fs::{MetadataReads, VolumeCtx, DEFAULT_METADATA_LIMITS};
use lazare::io::{ImageSource, OnReadError, RegionLog};
use lazare::scan::{MetadataPassSpec, ScanMode, ScanOptions};
use lazare::signatures::FileType;
use proptest::prelude::*;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const CLUSTER: usize = 4096;
const DATA_START: usize = 19 * 512;

fn corpus(relative: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("bench/corpus")
        .join(relative);
    fs::read(&path).unwrap_or_else(|e| panic!("missing corpus fixture {}: {e}", path.display()))
}

fn sha256(data: &[u8]) -> String {
    lazare::util::sha256_hex(data)
}

fn le16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([
        buf.get(off).copied().unwrap_or(0),
        buf.get(off.saturating_add(1)).copied().unwrap_or(0),
    ])
}

fn le64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(
        buf.get(off..off.saturating_add(8))
            .unwrap_or(&[0u8; 8][..])
            .try_into()
            .unwrap_or([0u8; 8]),
    )
}

struct Scan {
    report: Value,
    files: Vec<Vec<u8>>,
    exit: i32,
}

fn scan(image: &[u8], dir: &Path, metadata: bool) -> Scan {
    scan_with(image, dir, metadata, &[])
}

fn scan_with(image: &[u8], dir: &Path, metadata: bool, extra: &[&str]) -> Scan {
    let mut args = vec!["--min-size", "1"];
    args.extend(extra);
    scan_sized(image, dir, metadata, &args)
}

/// [`scan_with`] without its `--min-size`.
fn scan_sized(image: &[u8], dir: &Path, metadata: bool, extra: &[&str]) -> Scan {
    let img_path = dir.join("image.img");
    let out = dir.join("out");
    let json = dir.join("report.json");
    fs::write(&img_path, image).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lazare"));
    cmd.args([
        "scan",
        img_path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--quiet",
        "--json-report",
        json.to_str().unwrap(),
        "--mode",
        "unallocated",
    ]);
    if !extra.contains(&"--types") {
        cmd.args(["--types", "jpeg,png,pdf"]);
    }
    if !extra.contains(&"--validate") {
        cmd.args(["--validate", "decode"]);
    }
    if !extra.contains(&"--max-output") {
        cmd.args(["--max-output", "134217728"]);
    }
    if metadata {
        cmd.arg("--recover=metadata");
    }
    cmd.args(extra);
    let output = cmd.output().unwrap();
    // Metadata warnings that mean evidence was skipped now exit 3 on purpose.
    let exit = output.status.code().unwrap_or(-1);
    assert!(
        exit == 0 || exit == 3,
        "scan failed: exit {exit}, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    let mut files = Vec::new();
    for entry in fs::read_dir(&out).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            files.push(fs::read(path).unwrap());
        }
    }
    Scan {
        report,
        files,
        exit,
    }
}

fn metadata_rows(report: &Value) -> Vec<&Value> {
    report["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|file| file["source"] == "metadata")
        .collect()
}

fn row_by_hash<'a>(report: &'a Value, hash: &str) -> &'a Value {
    report["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sha256"] == hash)
        .unwrap_or_else(|| panic!("missing payload in {report}"))
}

fn short_checksum(name11: &[u8]) -> u8 {
    let mut sum = 0u8;
    for byte in name11.iter().take(11) {
        sum = sum.rotate_right(1).wrapping_add(*byte);
    }
    sum
}

fn short_name(stem: &[u8], ext: &[u8]) -> Vec<u8> {
    // The real 8.3 name before deletion; the directory entry stores 0xE5 in
    // byte 0, but the LFN checksum was computed over this original name.
    let mut out = vec![b'D'];
    for byte in stem.iter().take(7) {
        out.push(byte.to_ascii_uppercase());
    }
    for byte in ext.iter().take(3) {
        out.push(byte.to_ascii_uppercase());
    }
    while out.len() < 12 {
        out.push(b' ');
    }
    out
}

fn lfn_entry(seq: u8, checksum: u8, chars: &[u16], deleted: bool) -> [u8; 32] {
    let mut entry = [0u8; 32];
    entry[0] = if deleted { 0xE5 } else { seq };
    entry[11] = 0x0F;
    entry[13] = checksum;
    for (index, unit) in chars.iter().take(13).enumerate() {
        let offset = match index {
            0..=4 => 1 + index * 2,
            5..=10 => 14 + (index - 5) * 2,
            _ => 28 + (index - 11) * 2,
        };
        if offset.saturating_add(1) < 32 {
            entry[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
        }
    }
    entry
}

/// A FAT32 volume with one deleted entry in the root directory.
fn fat_image_ex(
    payload: &[u8],
    lfn: Option<&str>,
    valid_checksum: bool,
    reallocated: bool,
    deleted_lfn_slots: bool,
) -> Vec<u8> {
    let mut image = fat32_volume_sectors_spc(2048, 8);
    let file_offset = DATA_START + CLUSTER;
    image[file_offset..file_offset + payload.len()].copy_from_slice(payload);

    let stem = b"DELETED ";
    let ext = match payload.first() {
        Some(0xFF) => b"JPG",
        Some(0x89) => b"PNG",
        _ => b"PDF",
    };
    let short = short_name(stem, ext);
    let mut summed = short.clone();
    if !valid_checksum {
        summed[0] = b'*'; // no 8.3 name begins with it
    }
    let checksum = short_checksum(&summed);
    let mut entries = Vec::new();
    if let Some(name) = lfn {
        let units: Vec<u16> = name.encode_utf16().collect();
        let count = units.len().div_ceil(13).max(1);
        for part in (0..count).rev() {
            let start = part * 13;
            let chars = &units[start..units.len().min(start + 13)];
            let mut padded = chars.to_vec();
            padded.resize(13, 0xFFFF);
            let seq =
                u8::try_from(part + 1).unwrap_or(1) | if part + 1 == count { 0x40 } else { 0 };
            entries.push(lfn_entry(seq, checksum, &padded, deleted_lfn_slots));
        }
    }
    let mut dir = [0u8; 32];
    dir[0] = 0xE5;
    dir[1..12].copy_from_slice(&short[1..12]);
    dir[11] = 0x20;
    dir[0x14..0x16].copy_from_slice(&0u16.to_le_bytes());
    dir[0x16..0x18].copy_from_slice(&0u16.to_le_bytes());
    dir[0x18..0x1A].copy_from_slice(&0u16.to_le_bytes());
    dir[0x1A..0x1C].copy_from_slice(&3u16.to_le_bytes());
    dir[0x1C..0x20].copy_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    entries.push(dir);

    let mut offset = DATA_START;
    for entry in entries {
        image[offset..offset + 32].copy_from_slice(&entry);
        offset += 32;
    }
    if reallocated {
        let fat = 512;
        image[fat + 12..fat + 16].copy_from_slice(&4u32.to_le_bytes());
    }
    image
}

fn fat_image(
    payload: &[u8],
    lfn: Option<&str>,
    valid_checksum: bool,
    reallocated: bool,
) -> Vec<u8> {
    fat_image_ex(payload, lfn, valid_checksum, reallocated, false)
}

/// Mark clusters of the assumed contiguous run as belonging to another file.
/// `index` is relative to the deleted entry's start cluster (cluster 3 here).
fn fat_image_with_reuse(payload: &[u8], reused: &[(usize, u32)]) -> Vec<u8> {
    let mut image = fat_image(payload, None, true, false);
    for (index, value) in reused {
        let cluster = 3u64.saturating_add(u64::try_from(*index).unwrap_or(u64::MAX));
        let off = 512usize
            .saturating_add(usize::try_from(cluster.saturating_mul(4)).unwrap_or(usize::MAX));
        if let Some(bytes) = image.get_mut(off..off.saturating_add(4)) {
            bytes.copy_from_slice(&(value & 0x0FFF_FFFF).to_le_bytes());
        }
    }
    image
}

fn reused_row<'a>(report: &'a Value, hash: &str) -> &'a Value {
    metadata_rows(report)
        .into_iter()
        .find(|row| row["sha256"] == hash)
        .unwrap_or_else(|| panic!("no metadata row for {hash} in {report}"))
}

fn reallocated_notes(row: &Value) -> usize {
    row["metadata_notes"].as_array().map_or(0, |notes| {
        notes
            .iter()
            .filter(|note| note.as_str() == Some("fat_cluster_reallocated"))
            .count()
    })
}

#[test]
fn fat_deleted_jpeg_png_pdf_are_recovered_with_exact_sha256_and_size() {
    for payload in [
        corpus("jpeg/jpeg_01_baseline_640x480.jpg"),
        png_1x1(),
        corpus("pdf/pdf_08_small_text.pdf"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let image = fat_image(&payload, None, true, false);
        let scan = scan(&image, dir.path(), true);
        let row = row_by_hash(&scan.report, &sha256(&payload));
        assert_eq!(row["size"], payload.len() as u64);
        assert_eq!(row["carved_size"], payload.len() as u64);
        assert_eq!(
            row["contiguous_assumed"],
            true,
            "missing metadata annotation for {} byte payload: {}",
            payload.len(),
            scan.report
        );
        assert!(row["original_name"].as_str().is_some());
        assert!(scan.files.iter().any(|f| sha256(f) == sha256(&payload)));
        assert_eq!(scan.report["options"]["metadata"], true);
    }
}

/// D-799: by default a deleted file under 256 bytes is recovered when it is
/// complete. One that is something else is left out and is no parse failure.
#[test]
fn d799_small_deleted_files_are_recovered_by_default() {
    let picture = png_1x1();
    let dir = tempfile::tempdir().unwrap();
    let image = fat_image(&picture, None, true, false);
    let found = scan_sized(&image, dir.path(), true, &[]);
    let row = row_by_hash(&found.report, &sha256(&picture));
    assert_eq!(row["contiguous_assumed"], true, "{}", found.report);

    let cut = &picture[..picture.len() - 12];
    for other in [
        &b"a short text file, not a type that is searched for"[..],
        cut,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let image = fat_image(other, None, true, false);
        let found = scan_sized(&image, dir.path(), true, &[]);
        assert_eq!(found.exit, 0, "{}", found.report);
        assert!(found.files.is_empty(), "{}", found.report);
    }
}

#[test]
fn d154_fat_deleted_office_and_zip_files_are_recovered_and_named_by_content() {
    for (name, kind) in [
        ("d137_pydocx.docx", "docx"),
        ("d137_openpyxl.xlsx", "xlsx"),
        ("d142_pptx.pptx", "pptx"),
        ("d142_deflate.zip", "zip"),
    ] {
        let payload = fs::read(format!("tests/fixtures/{name}")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let image = fat_image(&payload, None, true, false);
        let scan = scan_with(&image, dir.path(), true, &["--types", "docx,xlsx,pptx,zip"]);
        // The file is contiguous, so the carve finds it too: the metadata
        // pass annotates that row instead of adding a second one.
        let row = row_by_hash(&scan.report, &sha256(&payload));
        assert_eq!(row["type"], kind, "{name}: {row}");
        assert_eq!(row["size"], payload.len() as u64, "{name}");
        assert_eq!(row["contiguous_assumed"], true, "{name}: {row}");
        assert!(row["original_name"].as_str().is_some(), "{name}: {row}");
    }
}

#[test]
fn fat_long_and_non_ascii_names_are_display_only() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let image = fat_image(&payload, Some("café_photo.png"), true, false);
    let scan = scan(&image, dir.path(), true);
    let row = row_by_hash(&scan.report, &sha256(&payload));
    let name = row["original_name"].as_str().unwrap();
    assert_eq!(name, "café_photo.png");
    let checks = row["checks"].as_array().unwrap();
    assert!(checks
        .iter()
        .any(|check| check["name"] == "lfn_checksum" && check["ok"] == true));
    for entry in fs::read_dir(dir.path().join("out")).unwrap() {
        let filename = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!filename.contains("café"));
        assert!(filename.ends_with(".png"));
    }
}

#[test]
fn fat_bad_lfn_checksum_drops_only_the_long_name() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let image = fat_image(&payload, Some("wanted_name.png"), false, false);
    let scan = scan(&image, dir.path(), true);
    let row = row_by_hash(&scan.report, &sha256(&payload));
    let notes = row["metadata_notes"].as_array().unwrap_or_else(|| {
        panic!("no metadata notes on row in {}", scan.report);
    });
    assert!(
        notes.iter().any(|note| note == "lfn_checksum_mismatch"),
        "notes were {notes:?} in {}",
        scan.report
    );
    let name = row["original_name"].as_str().unwrap();
    assert_ne!(name, "wanted_name.png");
    let checks = row["checks"].as_array().unwrap();
    assert!(checks
        .iter()
        .any(|check| check["name"] == "lfn_checksum" && check["ok"] == false));
}

#[test]
fn fat_deleted_and_out_of_order_lfn_slots_bind_in_physical_order() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    // Every long-name slot has its sequence byte overwritten by the deletion
    // marker. Only the physical order (descending sequence) can recover it.
    let image = fat_image_ex(&payload, Some("café_photo.png"), true, false, true);
    let scan = scan(&image, dir.path(), true);
    let row = row_by_hash(&scan.report, &sha256(&payload));
    assert_eq!(row["original_name"], "café_photo.png");
    let checks = row["checks"].as_array().unwrap();
    assert!(checks
        .iter()
        .any(|check| check["name"] == "lfn_checksum" && check["ok"] == true));
}

#[test]
fn fat_reallocated_first_cluster_is_partial_with_overwrite_count() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let image = fat_image(&payload, None, true, true);
    let scan = scan(&image, dir.path(), true);
    let row = metadata_rows(&scan.report)
        .into_iter()
        .find(|row| row["sha256"] == sha256(&payload))
        .expect("deleted PNG row");
    assert_eq!(row["overwritten_clusters"], 1);
    assert_eq!(row["validity"], "partial");
    assert_eq!(row["validity_reason"], "overwritten_clusters");
}

#[test]
fn fat_reused_cluster_at_index_1_middle_and_last_is_counted() {
    for (relative, label) in [
        ("jpeg/jpeg_01_baseline_640x480.jpg", "jpeg"),
        ("png/png_07_small_200x150.png", "png"),
        ("pdf/pdf_09_text_long.pdf", "pdf"),
    ] {
        let payload = corpus(relative);
        let clusters = payload.len().div_ceil(CLUSTER);
        assert!(clusters > 3, "{label} fixture is too small: {clusters}");
        for index in [1usize, clusters / 2, clusters - 1] {
            let dir = tempfile::tempdir().unwrap();
            let image = fat_image_with_reuse(&payload, &[(index, 4)]);
            let scan = scan(&image, dir.path(), true);
            let row = reused_row(&scan.report, &sha256(&payload));
            assert_eq!(
                row["overwritten_clusters"], 1,
                "{label} reused cluster index {index} of {clusters}"
            );
            assert_eq!(row["validity"], "partial", "{label} index {index}");
            assert_eq!(row["validity_reason"], "overwritten_clusters");
            assert_eq!(reallocated_notes(row), 1, "{label} index {index}");
        }
    }
}

#[test]
fn fat_end_of_chain_at_the_start_cluster_counts_as_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let payload = JPEG_1X1.to_vec();
    let image = fat_image_with_reuse(&payload, &[(0, 0x0FFF_FFFF)]);
    let scan = scan(&image, dir.path(), true);
    let row = reused_row(&scan.report, &sha256(&payload));
    assert_eq!(row["overwritten_clusters"], 1);
    assert_eq!(row["validity"], "partial");
    assert_eq!(reallocated_notes(row), 1);
}

#[test]
fn fat_multiple_foreign_runs_count_every_cluster_and_note_each_run() {
    let dir = tempfile::tempdir().unwrap();
    let payload = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    let image = fat_image_with_reuse(
        &payload,
        &[(1, 4), (2, 4), (5, 0x0FFF_FFFF), (9, 4), (10, 4)],
    );
    let scan = scan(&image, dir.path(), true);
    let row = reused_row(&scan.report, &sha256(&payload));
    assert_eq!(row["overwritten_clusters"], 5);
    assert_eq!(reallocated_notes(row), 3);
    assert_eq!(row["validity"], "partial");
}

#[test]
fn fat_corrupted_directory_is_bounded_and_never_panics() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = fat32_volume_sectors_spc(2048, 8);
    let mut seed = 0x1234_5678u32;
    for chunk in image[DATA_START..DATA_START + CLUSTER]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
    {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        chunk.copy_from_slice(&seed.to_le_bytes());
    }
    let scan = scan(&image, dir.path(), true);
    assert!(scan.report["files"].is_array());
}

fn fat_image_with_live_subdir(payload: &[u8]) -> Vec<u8> {
    let mut image = fat32_volume_sectors_spc(2048, 8);
    let sub_cluster = 3u16;
    let file_cluster = 4u16;
    let file_offset = DATA_START + 2 * CLUSTER;
    image[file_offset..file_offset + payload.len()].copy_from_slice(payload);

    let mut live = [0u8; 32];
    live[0] = b'L';
    live[1..11].copy_from_slice(b"IVE       ");
    live[11] = 0x10;
    live[0x1A..0x1C].copy_from_slice(&sub_cluster.to_le_bytes());
    image[DATA_START..DATA_START + 32].copy_from_slice(&live);

    // The directory itself is allocated and ends at cluster 3; the deleted
    // JPEG begins in the next (free) cluster.
    let fat = 512;
    image[fat + 12..fat + 16].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());

    let short = short_name(b"DELETED ", b"JPG");
    let mut dir = [0u8; 32];
    dir[0] = 0xE5;
    dir[1..12].copy_from_slice(&short[1..12]);
    dir[11] = 0x20;
    dir[0x1A..0x1C].copy_from_slice(&file_cluster.to_le_bytes());
    dir[0x1C..0x20].copy_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    let sub_offset = DATA_START + CLUSTER;
    image[sub_offset..sub_offset + 32].copy_from_slice(&dir);
    image
}

#[test]
fn fat_deleted_file_inside_live_subdirectory_is_recovered() {
    let dir = tempfile::tempdir().unwrap();
    let payload = JPEG_1X1.to_vec();
    let image = fat_image_with_live_subdir(&payload);
    let scan = scan(&image, dir.path(), true);
    let row = row_by_hash(&scan.report, &sha256(&payload));
    assert_eq!(row["size"], payload.len() as u64);
    assert!(
        row["original_name"].as_str().is_some(),
        "row was {row} in {}",
        scan.report
    );
}

#[test]
fn metadata_flag_rejects_incompatible_scan_modes() {
    let dir = tempfile::tempdir().unwrap();
    let image = fat_image(&png_1x1(), None, true, false);
    let image_path = dir.path().join("image.img");
    fs::write(&image_path, &image).unwrap();
    let image = image_path.to_str().unwrap();
    let out = dir.path().join("out");
    let out = out.to_str().unwrap();

    for extra in [vec!["--no-fs"], vec!["--mode", "allocated"]] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lazare"));
        let reject_no_fs = extra == vec!["--no-fs"];
        cmd.args(["scan", image, "-o", out, "--quiet", "--recover=metadata"])
            .args(extra);
        if reject_no_fs {
            cmd.arg("--force");
        }
        let result = cmd.output().unwrap();
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("--recover metadata"), "stderr was {stderr}");
    }
}

#[test]
fn metadata_flag_requires_a_selected_volume() {
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("raw.img");
    fs::write(&image_path, png_1x1()).unwrap();
    let out = dir.path().join("out");
    let result = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image_path.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--quiet",
            "--recover=metadata",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success(), "{result:?}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("requires at least one selected volume"),
        "stderr was {stderr}"
    );
}

#[test]
fn default_scan_omits_metadata_option_and_rows() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let image = fat_image(&payload, None, true, false);
    let scan = scan(&image, dir.path(), false);
    assert_eq!(scan.exit, 0);
    assert!(scan.report["options"].get("metadata").is_none());
    assert!(metadata_rows(&scan.report).is_empty());
}

// ---------------------------------------------------------------------------
// NTFS fixtures
// ---------------------------------------------------------------------------

fn le16_mut(buf: &mut [u8], off: usize, value: u16) {
    if off.saturating_add(2) <= buf.len() {
        buf[off..off + 2].copy_from_slice(&value.to_le_bytes());
    }
}

fn le32_mut(buf: &mut [u8], off: usize, value: u32) {
    if off.saturating_add(4) <= buf.len() {
        buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
    }
}

fn le64_mut(buf: &mut [u8], off: usize, value: u64) {
    if off.saturating_add(8) <= buf.len() {
        buf[off..off + 8].copy_from_slice(&value.to_le_bytes());
    }
}

fn align8(len: usize) -> usize {
    len.div_ceil(8) * 8
}

fn resident_attr(type_id: u32, value: &[u8]) -> Vec<u8> {
    let value_off = 0x18usize;
    let len = align8(value_off + value.len());
    let mut attr = vec![0u8; len];
    le32_mut(&mut attr, 0, type_id);
    le32_mut(&mut attr, 4, len as u32);
    attr[8] = 0;
    le32_mut(&mut attr, 0x10, value.len() as u32);
    le16_mut(&mut attr, 0x14, value_off as u16);
    if value_off + value.len() <= attr.len() {
        attr[value_off..value_off + value.len()].copy_from_slice(value);
    }
    attr
}

fn nonresident_attr(type_id: u32, runs: &[u8], data_size: u64, flags: u16) -> Vec<u8> {
    let run_off = 0x40usize;
    let len = align8(run_off + runs.len());
    let mut attr = vec![0u8; len];
    le32_mut(&mut attr, 0, type_id);
    le32_mut(&mut attr, 4, len as u32);
    attr[8] = 1;
    le16_mut(&mut attr, 0x0C, flags);
    le16_mut(&mut attr, 0x20, run_off as u16);
    le64_mut(&mut attr, 0x30, data_size);
    le64_mut(&mut attr, 0x38, data_size);
    if run_off + runs.len() <= attr.len() {
        attr[run_off..]
            .iter_mut()
            .zip(runs)
            .for_each(|(d, s)| *d = *s);
    }
    attr
}

fn standard_info() -> Vec<u8> {
    let mut value = vec![0u8; 72];
    let filetime = 1_700_000_000u64
        .saturating_mul(10_000_000)
        .saturating_add(116_444_736_000_000_000);
    le64_mut(&mut value, 0x08, filetime);
    value
}

fn file_name_value(name: &str) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut value = vec![0u8; 0x42 + units.len() * 2];
    le64_mut(&mut value, 0, 5 | ((5u64) << 48));
    value[0x40] = u8::try_from(units.len()).unwrap_or(0);
    value[0x41] = 1;
    for (index, unit) in units.iter().enumerate() {
        le16_mut(&mut value, 0x42 + index * 2, *unit);
    }
    value
}

fn mft_record(seq: u16, attrs: &[Vec<u8>], broken_fixup: bool) -> Vec<u8> {
    mft_record_of(1024, seq, attrs, broken_fixup)
}

/// An `$MFT` record of `len` bytes. Its update sequence covers the end of
/// every 512 bytes, whatever the sector size is.
fn mft_record_of(len: usize, seq: u16, attrs: &[Vec<u8>], broken_fixup: bool) -> Vec<u8> {
    const USA: usize = 0x30;
    let strides = len / 512;
    let first_attr = align8(USA + 2 * (strides + 1));
    let mut rec = vec![0u8; len];
    rec[0..4].copy_from_slice(b"FILE");
    le16_mut(&mut rec, 0x04, USA as u16); // update sequence array offset
    le16_mut(&mut rec, 0x06, strides as u16 + 1); // the trailers plus the USN
    le16_mut(&mut rec, 0x10, seq);
    le16_mut(&mut rec, 0x12, 1);
    le16_mut(&mut rec, 0x14, first_attr as u16);
    le16_mut(&mut rec, 0x16, 0); // deleted
    le32_mut(&mut rec, 0x18, len as u32);
    le32_mut(&mut rec, 0x1C, len as u32);
    let mut offset = first_attr;
    for attr in attrs {
        if offset + attr.len() + 4 > rec.len() {
            break;
        }
        rec[offset..offset + attr.len()].copy_from_slice(attr);
        offset += attr.len();
    }
    le32_mut(&mut rec, offset, 0xFFFF_FFFF);

    // Preserve the bytes that currently occupy each trailer in the USA
    // slots, then replace the trailers with the USN.  Fixup restores the saved
    // bytes, so attributes that cross a trailer stay byte-exact.
    le16_mut(&mut rec, USA, 0xBBAA);
    let usn = if broken_fixup {
        [0xEEu8, 0xEEu8]
    } else {
        [0xAAu8, 0xBBu8]
    };
    for stride in 0..strides {
        let trailer = stride * 512 + 510;
        rec.copy_within(trailer..trailer + 2, USA + 2 + stride * 2);
        rec[trailer..trailer + 2].copy_from_slice(&usn);
    }
    rec
}

fn ntfs_geometry(image: &[u8]) -> (u64, u64, u64, u64) {
    let bps = u64::from(le16(image, 0x0B));
    let spc = u64::from(image.get(0x0D).copied().unwrap_or(1));
    let cluster = bps * spc;
    let mft_lcn = le64(image, 0x30);
    let cpr = image.get(0x40).copied().unwrap_or(0) as i8;
    let record = if cpr > 0 {
        u64::from(cpr as u8) * cluster
    } else {
        1u64 << cpr.unsigned_abs()
    };
    (cluster, record, mft_lcn * cluster, mft_lcn)
}

/// Create the NTFS fixture or fail the test.
///
/// A missing `mkntfs` used to be printed as `SKIP` and then returned, which
/// made the test a silent pass. The harness requires SKIP never to be silent:
/// by default the seven dependent tests carry a visible `#[ignore]` reason;
/// `LAZARE_REQUIRE_MKNTFS=1` enables the `lazare_has_mkntfs` cfg so CI runs
/// them and a missing tool fails with this actionable message.
fn mkntfs_image(dir: &Path) -> Vec<u8> {
    let probe = Command::new("mkntfs").arg("--version").output();
    assert!(
        probe.is_ok_and(|out| out.status.success()),
        "mkntfs is required for the NTFS metadata tests; install ntfs-3g"
    );
    let path = dir.join("ntfs.img");
    let file = fs::File::create(&path).expect("cannot create mkntfs fixture image");
    file.set_len(64 * 1024 * 1024)
        .expect("cannot size mkntfs fixture image");
    drop(file);
    let status = Command::new("mkntfs")
        .args(["-F", "-f", "-q"])
        .arg(&path)
        .arg("131072")
        .status()
        .expect("cannot execute mkntfs");
    assert!(status.success(), "mkntfs failed: {status}");
    fs::read(&path).expect("cannot read mkntfs fixture image")
}

fn runlist(clusters: u64, delta: i8) -> Vec<u8> {
    vec![0x11, clusters as u8, delta as u8]
}

fn ntfs_scan(dir: &Path, image: &[u8]) -> Scan {
    scan(image, dir, true)
}

#[test]
#[cfg_attr(
    not(lazare_has_mkntfs),
    ignore = "H-29: mkntfs SKIP; set LAZARE_REQUIRE_MKNTFS=1 and install ntfs-3g on Linux"
)]
fn ntfs_resident_deleted_record_recovers_exact_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = mkntfs_image(dir.path());
    let (_cluster, record, mft_off, _) = ntfs_geometry(&image);
    let payload = png_1x1();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("resident.png")),
        resident_attr(0x80, &payload),
    ];
    let rec = mft_record(7, &attrs, false);
    let offset = usize::try_from(mft_off + 8 * record).unwrap();
    image[offset..offset + rec.len()].copy_from_slice(&rec);
    let scan = ntfs_scan(dir.path(), &image);
    let rows = metadata_rows(&scan.report);
    let row = rows
        .iter()
        .find(|row| row["sha256"] == sha256(&payload))
        .unwrap_or_else(|| panic!("no resident row in {}", scan.report));
    assert_eq!(row["original_name"], "resident.png");
    assert_eq!(row["sparse_bytes"], 0);
    assert!(row["mtime"].as_str().is_some());
    assert!(scan.files.iter().any(|f| sha256(f) == sha256(&payload)));
    // D-836: a value inside the record has no run list to compare with the
    // size, so the record is neither "unsupported" nor short of runs.
    assert_ne!(row["validity_reason"], "unsupported", "{row}");
    assert_ne!(row["validity"], "partial", "{row}");
    let notes = row["metadata_notes"].to_string();
    assert!(!notes.contains("runlist_short"), "{row}");
    assert!(
        !scan.report.to_string().contains("METADATA_UNSUPPORTED"),
        "{}",
        scan.report
    );
}

#[test]
#[cfg_attr(
    not(lazare_has_mkntfs),
    ignore = "H-29: mkntfs SKIP; set LAZARE_REQUIRE_MKNTFS=1 and install ntfs-3g on Linux"
)]
fn ntfs_nonresident_fragmented_record_round_trips_with_negative_delta() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = mkntfs_image(dir.path());
    let (cluster, record, mft_off, _) = ntfs_geometry(&image);
    let payload = png_with_cluster_split(CLUSTER);
    assert!(payload.len() > CLUSTER);
    let first_lcn = 100u64;
    let second_lcn = 99u64;
    let first = usize::try_from(first_lcn * cluster).unwrap();
    let second = usize::try_from(second_lcn * cluster).unwrap();
    image[first..first + CLUSTER].copy_from_slice(&payload[..CLUSTER]);
    image[second..second + (payload.len() - CLUSTER)].copy_from_slice(&payload[CLUSTER..]);
    let runs = [runlist(1, 100), runlist(1, -1)].concat();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("fragmented.png")),
        nonresident_attr(0x80, &runs, payload.len() as u64, 0),
    ];
    let rec = mft_record(9, &attrs, false);
    let offset = usize::try_from(mft_off + 8 * record).unwrap();
    image[offset..offset + rec.len()].copy_from_slice(&rec);
    let scan = ntfs_scan(dir.path(), &image);
    let row = metadata_rows(&scan.report)
        .into_iter()
        .find(|row| row["sha256"] == sha256(&payload))
        .unwrap_or_else(|| panic!("no fragmented row in {}", scan.report));
    assert_eq!(row["size"], payload.len() as u64);
    assert!(row["validity"] != "verified");
    assert!(scan.files.iter().any(|f| sha256(f) == sha256(&payload)));
}

#[test]
#[cfg_attr(
    not(lazare_has_mkntfs),
    ignore = "H-29: mkntfs SKIP; set LAZARE_REQUIRE_MKNTFS=1 and install ntfs-3g on Linux"
)]
fn ntfs_unsupported_attribute_list_is_never_verified() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = mkntfs_image(dir.path());
    let (_cluster, record, mft_off, _) = ntfs_geometry(&image);
    let payload = png_1x1();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("unsupported.png")),
        resident_attr(0x20, &[0u8; 16]),
        resident_attr(0x80, &payload),
    ];
    let rec = mft_record(11, &attrs, false);
    let offset = usize::try_from(mft_off + 8 * record).unwrap();
    image[offset..offset + rec.len()].copy_from_slice(&rec);
    let scan = ntfs_scan(dir.path(), &image);
    let row = metadata_rows(&scan.report)
        .into_iter()
        .find(|row| row["sha256"] == sha256(&payload))
        .expect("unsupported row");
    assert_eq!(row["validity_reason"], "unsupported");
    assert_ne!(row["validity"], "verified");
    let notes = row["metadata_notes"].as_array().unwrap();
    assert!(notes.iter().any(|note| note == "unsupported_mft_feature"));
}

#[test]
#[cfg_attr(
    not(lazare_has_mkntfs),
    ignore = "H-29: mkntfs SKIP; set LAZARE_REQUIRE_MKNTFS=1 and install ntfs-3g on Linux"
)]
fn ntfs_fixup_mismatch_record_is_skipped_without_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = mkntfs_image(dir.path());
    let (_, record, mft_off, _) = ntfs_geometry(&image);
    let payload = png_1x1();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("broken.png")),
        resident_attr(0x80, &payload),
    ];
    let rec = mft_record(13, &attrs, true);
    let offset = usize::try_from(mft_off + 8 * record).unwrap();
    image[offset..offset + rec.len()].copy_from_slice(&rec);
    let scan = ntfs_scan(dir.path(), &image);
    assert!(metadata_rows(&scan.report)
        .iter()
        .all(|row| row["sha256"] != sha256(&payload)));
}

#[test]
#[cfg_attr(
    not(lazare_has_mkntfs),
    ignore = "H-29: mkntfs SKIP; set LAZARE_REQUIRE_MKNTFS=1 and install ntfs-3g on Linux"
)]
fn mkntfs_volume_with_deleted_record_is_recovered() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = mkntfs_image(dir.path());
    let (_, record, mft_off, _) = ntfs_geometry(&image);
    let payload = JPEG_1X1.to_vec();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("mkntfs.jpg")),
        resident_attr(0x80, &payload),
    ];
    let rec = mft_record(15, &attrs, false);
    let offset = usize::try_from(mft_off + 8 * record).unwrap();
    image[offset..offset + rec.len()].copy_from_slice(&rec);
    let scan = ntfs_scan(dir.path(), &image);
    assert!(
        metadata_rows(&scan.report)
            .iter()
            .any(|row| row["sha256"] == sha256(&payload)),
        "no mkntfs metadata row in {}",
        scan.report
    );
}

#[test]
#[cfg_attr(
    not(lazare_has_mkntfs),
    ignore = "H-35: mkntfs SKIP; set LAZARE_REQUIRE_MKNTFS=1 and install ntfs-3g on Linux"
)]
fn ntfs_deleted_record_reports_physical_mft_offset() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = mkntfs_image(dir.path());
    let (_cluster, record, mft_off, _) = ntfs_geometry(&image);
    let payload = png_1x1();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("offset.png")),
        resident_attr(0x80, &payload),
    ];
    let index = 8u64;
    let rec = mft_record(7, &attrs, false);
    let offset = usize::try_from(mft_off + index * record).unwrap();
    image[offset..offset + rec.len()].copy_from_slice(&rec);
    let scan = ntfs_scan(dir.path(), &image);
    let row = row_by_hash(&scan.report, &sha256(&payload));
    let expected = mft_off + index * record;
    assert_eq!(row["offset"].as_u64().unwrap(), expected);
    assert_eq!(row["lba"].as_u64().unwrap(), expected / 512);
}

#[test]
fn ntfs_record_in_second_mft_run_reports_that_run_offset() {
    let dir = tempfile::tempdir().unwrap();
    let mut image =
        synthetic_ntfs_image_with(&encode_runlist(&[(8, Some(4)), (8, Some(96))]), 64, 8 << 20);
    let payload = png_1x1();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("second-run.png")),
        resident_attr(0x80, &payload),
    ];
    // Records 0..31 live in the first run; record 40 is in the second run.
    let index = 40usize;
    let expected = (100 * CLUSTER + (index - 32) * 1024) as u64;
    insert_record_at(
        &mut image,
        usize::try_from(expected).unwrap(),
        &attrs,
        false,
    );
    let (results, stats, _) = direct_metadata_pass(&image, dir.path(), |_| {});
    let result = results
        .iter()
        .find(|r| r.file.sha256 == sha256(&payload))
        .unwrap_or_else(|| panic!("no second-run record"));
    assert_eq!(result.file.offset, expected);
    assert_eq!(result.file.lba, expected / 512);
    assert_eq!(stats.mft_skipped, 0);
}

#[test]
fn ntfs_mft_scan_is_not_capped_at_4096_records() {
    let dir = tempfile::tempdir().unwrap();
    // 1280 clusters at 4 KiB = 5,242,880 bytes, enough for 5,000 1 KiB records.
    let mut image = synthetic_ntfs_image_with(&[0x12, 0x00, 0x05, 0x04], 5_000, 8 << 20);
    let payload = png_1x1();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("late-record.png")),
        resident_attr(0x80, &payload),
    ];
    let index = 4_500usize;
    let offset = 4 * CLUSTER + index * 1024;
    insert_record_at(&mut image, offset, &attrs, false);
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |_| {});
    assert!(
        results.iter().any(|r| r.file.sha256 == sha256(&payload)),
        "record 4500 was not examined"
    );
    assert_eq!(stats.mft_unscanned, 0);
    assert!(warnings.iter().all(|w| w.code != "METADATA_MFT_LIMIT"));
}

#[test]
fn ntfs_mft_scan_bound_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image_with(&[0x12, 0x00, 0x05, 0x04], 5_000, 8 << 20);
    let payload = png_1x1();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("bounded.png")),
        resident_attr(0x80, &payload),
    ];
    let index = 100usize;
    insert_record_at(&mut image, 4 * CLUSTER + index * 1024, &attrs, false);
    // D-307: the volume maps the scan keeps come off --max-memory first.
    let held: u64 =
        lazare::fs::detect_all(&common::MemSource::new(image.clone()), image.len() as u64)
            .unwrap()
            .volumes
            .iter()
            .map(lazare::fs::FsInfo::retained_bytes)
            .sum();
    // D-831: the records are read one at a time, so little memory does not
    // end the scan.
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_memory = 200 * 1024 + held;
    });
    assert!(results.iter().any(|r| r.file.sha256 == sha256(&payload)));
    assert_eq!(stats.mft_unscanned, 0);
    assert!(warnings.iter().all(|w| w.code != "METADATA_MFT_LIMIT"));

    let source = common::MemSource::new(image.clone());
    let regions = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &regions);
    // 200 KiB / 1 KiB records: scan records 0..199 only.
    let limits = lazare::fs::MetadataLimits {
        max_mft_scan_bytes: 200 * 1024,
        ..DEFAULT_METADATA_LIMITS
    };
    let found = lazare::fs::ntfs::deleted_entries(&ctx, &image[..512], &limits).unwrap();
    assert_eq!(found.scan.mft_unscanned, 4_800);
    let name = found.entries.last().and_then(|e| e.name.as_deref());
    assert_eq!(name, Some("bounded.png"));
}

/// D-210 (Low 5): stopping at the deleted-entry limit leaves records
/// unscanned, and the run says so.
#[test]
fn d210_entry_limit_reports_the_records_left_unscanned() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image_with(&[0x12, 0x00, 0x05, 0x04], 5_000, 8 << 20);
    for (index, name) in [(10usize, "first.png"), (20usize, "second.png")] {
        let attrs = vec![
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value(name)),
            resident_attr(0x80, &png_1x1()),
        ];
        insert_record_at(&mut image, 4 * CLUSTER + index * 1024, &attrs, false);
    }
    let (_, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_candidates = 1;
    });
    assert!(stats.mft_unscanned > 0, "no record counted as unscanned");
    assert!(
        warnings.iter().any(|w| w.code == "METADATA_MFT_LIMIT"),
        "{warnings:?}"
    );
}

#[test]
fn ntfs_torn_fixup_record_increments_the_skipped_count() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image();
    let payload = png_1x1();
    let attrs = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x30, &file_name_value("torn.png")),
        resident_attr(0x80, &payload),
    ];
    insert_mft_record(&mut image, 13, &attrs, true);
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |_| {});
    assert!(results.iter().all(|r| r.file.sha256 != sha256(&payload)));
    assert_eq!(stats.mft_skipped, 1);
    assert!(warnings.iter().any(|w| w.code == "METADATA_MFT_SKIPPED"));
}

fn encode_runlist(runs: &[(u64, Option<i64>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (clusters, delta) in runs {
        let len = u8::try_from(*clusters).expect("test runs fit one byte");
        match delta {
            Some(value) => {
                out.push(0x11);
                out.push(len);
                out.push(*value as i8 as u8);
            }
            None => {
                out.push(0x01);
                out.push(len);
            }
        }
    }
    out
}

fn volume_ctx<'a>(
    source: &'a dyn ImageSource,
    max_len: u64,
    regions: &'a RegionLog,
) -> VolumeCtx<'a> {
    VolumeCtx {
        source,
        offset: 0,
        max_len,
        partition_index: None,
        partition_type: None,
        reads: MetadataReads {
            regions: Some(regions),
            on_read_error: OnReadError::ZeroFill,
            ..MetadataReads::default()
        },
        fat: None,
    }
}

fn direct_metadata_pass(
    image: &[u8],
    dir: &Path,
    configure: impl FnOnce(&mut ScanOptions),
) -> (
    Vec<lazare::scan::MetadataResult>,
    lazare::scan::MetadataPassStats,
    Vec<lazare::scan::Warning>,
) {
    let source = common::MemSource::new(image.to_vec());
    metadata_pass_on(image, &source, dir, configure)
}

/// The pass over the volumes of `image`, which it reads through `source`.
fn metadata_pass_on(
    image: &[u8],
    source: &dyn ImageSource,
    dir: &Path,
    configure: impl FnOnce(&mut ScanOptions),
) -> (
    Vec<lazare::scan::MetadataResult>,
    lazare::scan::MetadataPassStats,
    Vec<lazare::scan::Warning>,
) {
    let whole = common::MemSource::new(image.to_vec());
    let set = lazare::fs::detect_all(&whole, image.len() as u64).unwrap();
    let mut opts = scan_options(FileType::all().to_vec(), ScanMode::Unallocated);
    opts.metadata = true;
    opts.min_size = 1;
    configure(&mut opts);
    let mut known = HashSet::new();
    lazare::scan::run_metadata_pass(MetadataPassSpec {
        source,
        volumes: &set.volumes,
        existing: &[],
        opts: &opts,
        out_dir: dir,
        start_seq: 1,
        known: &mut known,
        initial_output_bytes: 0,
        reads: lazare::fs::MetadataReads::default(),
        interrupt: None,
    })
}

#[test]
fn unreadable_fat32_head_is_recorded_not_silently_empty() {
    let image = fat_image(&png_1x1(), None, true, false);
    let file_phys = DATA_START + CLUSTER;
    let source = FailingSource {
        data: image.clone(),
        fail_start: file_phys as u64,
        fail_end: (file_phys + 512) as u64,
    };
    let log: RegionLog = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &log);
    let entries = lazare::fs::fat32::deleted_entries(
        &ctx,
        image.get(..512).unwrap(),
        &DEFAULT_METADATA_LIMITS,
    )
    .unwrap();
    assert!(entries.entries.is_empty());
    let regions = log.lock().unwrap();
    assert_eq!(regions.len(), 1);
    assert_eq!(regions[0].offset, file_phys as u64);
}

#[test]
fn unreadable_ntfs_head_is_recorded_and_noted() {
    let mut image = synthetic_ntfs_image();
    insert_mft_record(
        &mut image,
        8,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("head-unknown.png")),
            nonresident_attr(0x80, &runlist(1, 100), 3000, 0),
        ],
        false,
    );
    let file_phys = 100 * CLUSTER;
    let source = FailingSource {
        data: image.clone(),
        fail_start: file_phys as u64,
        fail_end: (file_phys + 512) as u64,
    };
    let log: RegionLog = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &log);
    let deleted = lazare::fs::ntfs::deleted_entries(
        &ctx,
        image.get(..512).unwrap(),
        &DEFAULT_METADATA_LIMITS,
    )
    .unwrap();
    let entry = deleted
        .entries
        .iter()
        .find(|entry| entry.name.as_deref() == Some("head-unknown.png"))
        .expect("unreadable NTFS head entry was dropped");
    assert!(entry
        .notes
        .iter()
        .any(|note| note == "metadata_head_unreadable"));
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn unreadable_ntfs_bitmap_is_allocation_unknown_in_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_nonresident_bitmap();
    insert_mft_record(
        &mut image,
        8,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("bitmap-unknown.png")),
            nonresident_attr(0x80, &runlist(1, 100), png_1x1().len() as u64, 0),
        ],
        false,
    );
    let payload = png_1x1();
    let file_off = 100 * CLUSTER;
    image[file_off..file_off + payload.len()].copy_from_slice(&payload);
    let good = common::MemSource::new(image.clone());
    let set = lazare::fs::detect_all(&good, image.len() as u64).unwrap();
    let log: RegionLog = RegionLog::default();
    let source = FailingSource {
        data: image,
        fail_start: (120 * CLUSTER) as u64,
        fail_end: (120 * CLUSTER + CLUSTER) as u64,
    };
    let mut opts = scan_options(FileType::all().to_vec(), ScanMode::Unallocated);
    opts.metadata = true;
    opts.min_size = 1;
    let mut known = HashSet::new();
    let (results, _, _) = lazare::scan::run_metadata_pass(MetadataPassSpec {
        source: &source,
        volumes: &set.volumes,
        existing: &[],
        opts: &opts,
        out_dir: dir.path(),
        start_seq: 1,
        known: &mut known,
        initial_output_bytes: 0,
        reads: MetadataReads {
            regions: Some(&log),
            on_read_error: OnReadError::ZeroFill,
            ..MetadataReads::default()
        },
        interrupt: None,
    });
    let row = results
        .iter()
        .find(|result| result.file.sha256 == sha256(&payload))
        .unwrap_or_else(|| panic!("no metadata row for the unknown-bitmap file"));
    assert_eq!(row.file.overwritten_clusters, None);
    let notes = row.file.metadata_notes.as_ref().expect("metadata notes");
    assert!(notes.iter().any(|note| note == "allocation_state_unknown"));
    assert_eq!(row.file.validity_reason, "allocation_state_unknown");
    assert!(!log.lock().unwrap().is_empty());
}

/// Synthetic NTFS with a non-resident `$Bitmap` in cluster 120, so a source
/// failure can make allocation state unreadable without breaking detection.
fn synthetic_ntfs_nonresident_bitmap() -> Vec<u8> {
    const RECORD: usize = 1024;
    let mut image = synthetic_ntfs_image();
    let bitmap_len = (image.len() / CLUSTER).div_ceil(8);
    let mut bitmap = vec![0u8; bitmap_len];
    // The boot sector's cluster is in use on every NTFS volume (D-492).
    bitmap[0] |= 1;
    let mft_clusters = (16 * RECORD).div_ceil(CLUSTER);
    for cluster in 4..4 + mft_clusters {
        if let Some(byte) = bitmap.get_mut(cluster / 8) {
            *byte |= 1u8 << (cluster % 8);
        }
    }
    if let Some(byte) = bitmap.get_mut(120 / 8) {
        *byte |= 1u8 << (120 % 8);
    }
    image[120 * CLUSTER..120 * CLUSTER + bitmap_len].copy_from_slice(&bitmap);
    insert_mft_record(
        &mut image,
        6,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("$Bitmap")),
            nonresident_attr(0x80, &runlist(1, 120), bitmap_len as u64, 0),
        ],
        false,
    );
    image[4 * CLUSTER + 6 * RECORD + 0x16] = 1;
    image
}

/// A small NTFS volume built without external tools, so the recovery path is
/// exercised on every runner. `$MFT` lives at LCN 4 and record 6 holds a
/// resident `$Bitmap`; records 8-10 are real deleted-record fixtures.
fn synthetic_ntfs_image() -> Vec<u8> {
    synthetic_ntfs_image_with(&runlist(4, 4), 16, 8 * 1024 * 1024)
}

/// Synthetic NTFS volume with a caller-supplied `$MFT` runlist and size.
///
/// The first run must start at LCN 4 (the boot sector pins that LCN).  Records
/// are 1 KiB and the cluster size is 4 KiB.
fn synthetic_ntfs_image_with(runs: &[u8], records: usize, image_len: usize) -> Vec<u8> {
    synthetic_ntfs(512, 1024, runs, records, image_len)
}

/// The same with sectors of `bps` bytes and records of `record` bytes.
fn synthetic_ntfs(
    bps: usize,
    record: usize,
    runs: &[u8],
    records: usize,
    image_len: usize,
) -> Vec<u8> {
    const MFT_LCN: usize = 4;

    let mut image = vec![0u8; image_len];
    let boot = &mut image[..512];
    boot[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    boot[3..11].copy_from_slice(b"NTFS    ");
    le16_mut(boot, 0x0B, bps as u16);
    boot[0x0D] = (CLUSTER / bps) as u8;
    le16_mut(boot, 0x0E, 1);
    le16_mut(boot, 0x18, 63);
    le16_mut(boot, 0x1A, 255);
    le32_mut(boot, 0x20, 0);
    le64_mut(boot, 0x28, (image_len / bps - 1) as u64);
    le64_mut(boot, 0x30, MFT_LCN as u64);
    le64_mut(boot, 0x38, (MFT_LCN + 1) as u64);
    boot[0x40] = (record.ilog2() as u8).wrapping_neg(); // the record size as a power of two
    le64_mut(boot, 0x48, 0x2026_1128);
    boot[510..512].copy_from_slice(&[0x55, 0xAA]);

    let mft0 = mft_record_of(
        record,
        1,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("$MFT")),
            nonresident_attr(0x80, runs, (records * record) as u64, 0),
        ],
        false,
    );
    let bitmap_len = (image_len / CLUSTER).div_ceil(8);
    let mut bitmap = vec![0u8; bitmap_len];
    // The boot sector's cluster is in use on every NTFS volume (D-492).
    bitmap[0] |= 1;
    let mft_clusters = (records * record).div_ceil(CLUSTER);
    for cluster in MFT_LCN..MFT_LCN + mft_clusters {
        if let Some(byte) = bitmap.get_mut(cluster / 8) {
            *byte |= 1u8 << (cluster % 8);
        }
    }
    let mut bitmap_rec = mft_record_of(
        record,
        1,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("$Bitmap")),
            resident_attr(0x80, &bitmap),
        ],
        false,
    );
    bitmap_rec[0x16] = 1; // $Bitmap is in use; parse() requires it

    let mft_off = MFT_LCN * CLUSTER;
    image[mft_off..mft_off + record].copy_from_slice(&mft0);
    image[mft_off + record..mft_off + 2 * record].copy_from_slice(&mft0);
    let bitmap_off = mft_off + 6 * record;
    image[bitmap_off..bitmap_off + record].copy_from_slice(&bitmap_rec);
    image
}

fn insert_record_at(image: &mut [u8], offset: usize, attrs: &[Vec<u8>], broken_fixup: bool) {
    const RECORD: usize = 1024;
    let rec = mft_record(5, attrs, broken_fixup);
    image[offset..offset + RECORD].copy_from_slice(&rec);
}

fn insert_mft_record(image: &mut [u8], index: usize, attrs: &[Vec<u8>], broken_fixup: bool) {
    const RECORD: usize = 1024;
    insert_record_at(image, 4 * CLUSTER + index * RECORD, attrs, broken_fixup);
}

#[test]
fn ntfs_synthetic_resident_record_recovers_bytes_everywhere() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image();
    let payload = png_1x1();
    insert_mft_record(
        &mut image,
        8,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("synthetic.png")),
            resident_attr(0x80, &payload),
        ],
        false,
    );
    let (results, _, _) = direct_metadata_pass(&image, dir.path(), |_| {});
    let result = results
        .iter()
        .find(|r| r.file.sha256 == sha256(&payload))
        .unwrap_or_else(|| panic!("no synthetic resident result"));
    assert_eq!(result.file.original_name.as_deref(), Some("synthetic.png"));
    assert_eq!(result.file.sparse_bytes, Some(0));
}

#[test]
fn ntfs_synthetic_fragmented_record_round_trips_with_negative_delta() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image();
    let payload = png_with_cluster_split(CLUSTER);
    let first = 100 * CLUSTER;
    let second = 99 * CLUSTER;
    image[first..first + CLUSTER].copy_from_slice(&payload[..CLUSTER]);
    image[second..second + (payload.len() - CLUSTER)].copy_from_slice(&payload[CLUSTER..]);
    insert_mft_record(
        &mut image,
        9,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("synthetic-frag.png")),
            nonresident_attr(
                0x80,
                &[runlist(1, 100), runlist(1, -1)].concat(),
                payload.len() as u64,
                0,
            ),
        ],
        false,
    );
    let (results, _, _) = direct_metadata_pass(&image, dir.path(), |_| {});
    let result = results
        .iter()
        .find(|r| r.file.sha256 == sha256(&payload))
        .unwrap_or_else(|| panic!("no synthetic fragmented result"));
    assert_eq!(result.file.size, payload.len() as u64);
    assert_ne!(result.file.validity, lazare::signatures::Validity::Verified);
    assert_eq!(result.file.fragments.len(), 2);
}

#[test]
fn ntfs_synthetic_fixup_mismatch_is_skipped_without_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image();
    let payload = png_1x1();
    insert_mft_record(
        &mut image,
        10,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("broken-fixup.png")),
            resident_attr(0x80, &payload),
        ],
        true,
    );
    let (results, _, _) = direct_metadata_pass(&image, dir.path(), |_| {});
    assert!(results.iter().all(|r| r.file.sha256 != sha256(&payload)));
}

/// D-490: a deleted record whose `$DATA` starts at a VCN whose byte offset
/// overflows is one malformed record; the other deleted files of the volume
/// are still recovered instead of the whole volume being dropped.
#[test]
fn d490_overflowing_run_vcn_spoils_only_its_own_record() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image();
    let payload = png_1x1();
    insert_mft_record(
        &mut image,
        8,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("kept.png")),
            resident_attr(0x80, &payload),
        ],
        false,
    );
    let mut bad = nonresident_attr(0x80, &[0x01, 0x01], 1 << 20, 0);
    le64_mut(&mut bad, 0x10, 1 << 52);
    insert_mft_record(
        &mut image,
        9,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("overflow.bin")),
            bad,
        ],
        false,
    );
    let (results, stats, _) = direct_metadata_pass(&image, dir.path(), |_| {});
    // The volume's walk finished: every record was counted.
    assert_eq!(stats.mft_scanned, 16, "{stats:?}");
    assert!(
        results.iter().any(|r| r.file.sha256 == sha256(&payload)),
        "the good record was lost with the bad one"
    );
}

/// Where the resident `$Bitmap` value of [`synthetic_ntfs_image`] starts:
/// after the three attribute headers of its record.
fn bitmap_value_at() -> usize {
    let bitmap_rec = 4 * CLUSTER + 6 * 1024;
    bitmap_rec + 0x38 + align8(0x18 + 72) + align8(0x18 + 0x42 + 14) + 0x18
}

/// D-492: a `$Bitmap` that marks the volume's own boot sector, `$MFT` and
/// `$Bitmap` clusters free is refused, instead of reporting every cluster as
/// free and carving allocated space as if it were unallocated. D-600: the
/// volume is kept, with no cluster counted as free and allocation unknown,
/// instead of vanishing from detection.
#[test]
fn d600_zeroed_ntfs_bitmap_keeps_the_volume_not_all_free() {
    let mut image = synthetic_ntfs_image();
    let source = common::MemSource::new(image.clone());
    lazare::fs::detect(&source, image.len() as u64, None, None).unwrap();
    let value = bitmap_value_at();
    // Byte 0 holds the boot sector's cluster and the first $MFT clusters.
    assert_eq!(image[value], 0xF1, "first bitmap byte of the fixture");
    image[value] = 0;
    let image = common::mbr_image(&[(2048, 0x07, &image)]);
    let source = common::MemSource::new(image.clone());
    let set = lazare::fs::detect_all(&source, image.len() as u64).unwrap();
    assert!(set.errors.is_empty(), "{:?}", set.errors);
    let [volume] = set.volumes.as_slice() else {
        panic!("{:?}", set.volumes);
    };
    assert!(volume.allocation_unknown(), "{:?}", volume.details);
    assert!(volume.free_extents.is_empty());
    assert_eq!(volume.free_clusters, 0);
    assert!(volume.details["warning"].contains("cannot be trusted"));
    // Unallocated mode reads none of it; auto reads it whole.
    let len = image.len() as u64;
    let (_, none) =
        lazare::scan::plan_extents(lazare::scan::ScanMode::Unallocated, &set.volumes, &[], len)
            .unwrap();
    assert!(none.is_empty(), "{none:?}");
    let (_, all) =
        lazare::scan::plan_extents(lazare::scan::ScanMode::Auto, &set.volumes, &[], len).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!((all[0].offset, all[0].len), (volume.offset, volume.length));
}

/// D-495: a long name whose slots start at the end of one directory cluster
/// and finish in the next keeps its first part.
#[test]
fn d495_fat_long_name_spanning_two_directory_clusters_is_whole() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let name = "a long name that spans clusters.png";
    let mut image = fat_image(&payload, Some(name), true, false);
    let slots = name.encode_utf16().count().div_ceil(13);
    let set: Vec<u8> = image[DATA_START..DATA_START + 32 * (slots + 1)].to_vec();
    image[DATA_START..DATA_START + set.len()].fill(0);
    // The first (physically) slot ends cluster 2; the rest and the short
    // entry open cluster 10, which follows cluster 2 in the root's chain.
    image[DATA_START + CLUSTER - 32..DATA_START + CLUSTER].copy_from_slice(&set[..32]);
    let next = DATA_START + 8 * CLUSTER;
    image[next..next + set.len() - 32].copy_from_slice(&set[32..]);
    let fat = 512;
    image[fat + 8..fat + 12].copy_from_slice(&10u32.to_le_bytes());
    image[fat + 40..fat + 44].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    let scan = scan(&image, dir.path(), true);
    let row = row_by_hash(&scan.report, &sha256(&payload));
    assert_eq!(row["original_name"], name, "{row}");
}

#[test]
fn metadata_verified_only_never_writes_partial_rows() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let image = fat_image(&payload, None, true, false);
    let scan = scan_with(&image, dir.path(), true, &["--verified-only"]);
    assert!(metadata_rows(&scan.report).is_empty());
    assert!(scan.report["files"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["validity"] == "verified"));
    let warnings = scan.report["warnings"].as_array().unwrap();
    assert!(warnings
        .iter()
        .any(|w| w["code"] == "METADATA_VERIFIED_ONLY"));
}

#[test]
fn metadata_types_filter_applies_to_the_second_pass() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let image = fat_image(&payload, None, true, false);
    let scan = scan_with(&image, dir.path(), true, &["--types", "pdf"]);
    assert_eq!(scan.report["options"]["types"], serde_json::json!(["pdf"]));
    assert!(scan.report["files"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["sha256"] != sha256(&payload)));
    assert!(metadata_rows(&scan.report).is_empty());
}

#[test]
fn metadata_output_cap_is_reserved_before_a_single_write() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let image = fat_image(&payload, None, true, false);
    let scan = scan_with(&image, dir.path(), true, &["--max-output", "64"]);
    assert!(scan.report["files"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["sha256"] != sha256(&payload)));
    let warnings = scan.report["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w["code"] == "OUTPUT_LIMIT"));
}

/// D-802: a file left out by `--max-output` keeps its number, so the files the
/// metadata pass adds are numbered after the highest one in the report, not
/// after their count, which would give a number twice.
#[test]
fn d802_added_files_are_numbered_after_a_file_that_was_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let picture = png_1x1();
    // The clusters of the deleted picture are in use again, so only its
    // directory entry leads to it.
    let mut image = fat_image_with_reuse(&picture, &[(0, 0x0FFF_FFFF)]);
    let photo = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    let cut = &photo[..photo.len() / 2];
    let at = DATA_START + 8 * CLUSTER;
    image[at..at + cut.len()].copy_from_slice(cut);
    let next = at + cut.len().next_multiple_of(CLUSTER) + CLUSTER;
    image[next..next + JPEG_1X1.len()].copy_from_slice(JPEG_1X1);

    let limit = cut.len().to_string();
    let scan = scan_with(&image, dir.path(), true, &["--max-output", &limit]);
    let files = scan.report["files"].as_array().unwrap();
    let found: Vec<(u64, &str)> = files
        .iter()
        .map(|f| (f["seq"].as_u64().unwrap(), f["sha256"].as_str().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            (2, sha256(JPEG_1X1).as_str()),
            (3, sha256(&picture).as_str())
        ],
        "{}",
        scan.report
    );
}

#[test]
fn metadata_memory_cap_bounds_materialised_candidate_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_with_cluster_split(CLUSTER);
    let image = fat_image(&payload, None, true, false);
    let (results, stats, _) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_memory = 128;
    });
    assert!(results.iter().all(|result| result.file.carved_size <= 128));
    assert!(stats.parse_failed > 0 || results.is_empty());
}

#[test]
fn metadata_time_budget_zero_is_unlimited_and_tiny_budget_expires() {
    let image = fat_image(&png_1x1(), None, true, false);
    let unlimited_dir = tempfile::tempdir().unwrap();
    let (_, _, unlimited_warnings) = direct_metadata_pass(&image, unlimited_dir.path(), |_| {});
    assert!(!unlimited_warnings
        .iter()
        .any(|w| w.code == "METADATA_TIME_LIMIT"));

    let tiny_dir = tempfile::tempdir().unwrap();
    let (_, stats, tiny_warnings) = direct_metadata_pass(&image, tiny_dir.path(), |opts| {
        opts.time_budget = Duration::from_nanos(1);
    });
    assert!(stats.time_limited);
    assert!(tiny_warnings
        .iter()
        .any(|w| w.code == "METADATA_TIME_LIMIT"));
}

#[test]
fn metadata_manifest_includes_metadata_rows() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_1x1();
    let image = fat_image(&payload, None, true, false);
    let scan = scan_with(&image, dir.path(), true, &["--manifest"]);
    let annotated = scan.report["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["original_name"].is_string())
        .unwrap_or_else(|| panic!("no annotated row in {}", scan.report));
    let manifest = fs::read_to_string(dir.path().join("out/SHA256SUMS")).unwrap();
    assert!(manifest.contains(annotated["sha256"].as_str().unwrap()));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]
    #[test]
    fn ntfs_runlist_roundtrip_includes_negative_offsets_and_sparse_runs(
        runs in prop::collection::vec((1u8..=16, -64i64..=64, any::<bool>()), 1..8)
    ) {
        let mut lcn = 0i64;
        let prepared: Vec<(u64, Option<i64>)> = runs
            .iter()
            .enumerate()
            .map(|(index, (clusters, delta, sparse))| {
                if *sparse {
                    return (u64::from(*clusters), None);
                }
                // The first extent must start at a positive LCN so the parser
                // can accumulate later negative deltas without going below 0.
                let requested = if index == 0 {
                    1i64.saturating_add(delta.saturating_abs())
                } else {
                    *delta
                };
                let next = lcn.saturating_add(requested);
                let applied = if next < 0 {
                    requested.saturating_abs()
                } else {
                    requested
                };
                lcn = lcn.saturating_add(applied);
                (u64::from(*clusters), Some(applied))
            })
            .collect();
        let encoded = encode_runlist(&prepared);
        let parsed = lazare::fs::ntfs::parse_runlist_public(&encoded)
            .expect("generated runlist must parse");
        prop_assert_eq!(parsed.len(), prepared.len());
        let mut vcn = 0u64;
        let mut lcn = 0i64;
        for ((clusters, delta), (got_vcn, got_lcn, got_clusters)) in prepared.iter().zip(parsed) {
            let expected_lcn = match delta {
                Some(value) => {
                    lcn = lcn.saturating_add(*value);
                    Some(u64::try_from(lcn).unwrap_or(0))
                }
                None => None,
            };
            prop_assert_eq!(got_vcn, vcn);
            prop_assert_eq!(got_lcn, expected_lcn);
            prop_assert_eq!(got_clusters, *clusters);
            vcn = vcn.saturating_add(*clusters);
        }
    }
}

// ---------------------------------------------------------------------------
// NTFS recovery of real volumes: `$ATTRIBUTE_LIST` extents, real start VCNs and
// parent sequence numbers. Appended; nothing above changed.
// ---------------------------------------------------------------------------

/// One non-resident `$DATA` extent the way a real volume writes it: the
/// starting/last VCN and, on the first extent, the allocated size.
fn data_extent(start_vcn: u64, runs: &[u8], clusters: u64, real_size: u64) -> Vec<u8> {
    let mut attr = nonresident_attr(0x80, runs, real_size, 0);
    le64_mut(&mut attr, 0x10, start_vcn);
    le64_mut(&mut attr, 0x18, start_vcn + clusters - 1);
    if start_vcn == 0 {
        le64_mut(&mut attr, 0x28, clusters * CLUSTER as u64);
    }
    attr
}

/// An `$ATTRIBUTE_LIST` entry for an unnamed attribute.
fn list_entry(type_id: u32, start_vcn: u64, record: u64, seq: u16) -> Vec<u8> {
    let mut entry = vec![0u8; 0x20];
    le32_mut(&mut entry, 0, type_id);
    le16_mut(&mut entry, 4, 0x20);
    le64_mut(&mut entry, 8, start_vcn);
    le64_mut(&mut entry, 0x10, record | (u64::from(seq) << 48));
    entry
}

fn put_record(image: &mut [u8], index: usize, mut record: Vec<u8>, base: Option<(u64, u16)>) {
    if let Some((number, seq)) = base {
        le64_mut(&mut record, 0x20, number | (u64::from(seq) << 48));
    }
    let at = 4 * CLUSTER + index * 1024;
    image[at..at + 1024].copy_from_slice(&record);
}

/// Absolute-LCN runlist for one run (the first run of every extent is absolute).
fn single_run(clusters: u8, lcn: u16) -> Vec<u8> {
    let [lo, hi] = lcn.to_le_bytes();
    vec![0x21, clusters, lo, hi]
}

struct Listed {
    image: Vec<u8>,
    payload: Vec<u8>,
}

/// A deleted PNG whose two clusters live in two `$DATA` extents: the first in
/// the base record (index 8), the second in an extension record (index 9),
/// tied together by a resident `$ATTRIBUTE_LIST`. `tweak` may damage it.
fn listed_png(tweak: impl FnOnce(&mut Vec<Vec<u8>>, &mut Vec<Vec<u8>>)) -> Listed {
    // Freeing a record increments its sequence number (ntfs-3g does; checked
    // on a real volume), so the base now carries 12 while the references made
    // while it was live still say 11.
    listed_png_with(12, 11, tweak)
}

fn listed_png_with(
    base_seq: u16,
    reference_seq: u16,
    tweak: impl FnOnce(&mut Vec<Vec<u8>>, &mut Vec<Vec<u8>>),
) -> Listed {
    let payload = png_with_cluster_split(CLUSTER);
    assert!(payload.len() > CLUSTER && payload.len() <= 2 * CLUSTER);
    let (first_lcn, second_lcn) = (100u16, 300u16);
    let mut image = synthetic_ntfs_image();
    for (lcn, part) in [
        (first_lcn, &payload[..CLUSTER]),
        (second_lcn, &payload[CLUSTER..]),
    ] {
        let at = usize::from(lcn) * CLUSTER;
        image[at..at + part.len()].copy_from_slice(part);
    }
    let mut list = [
        list_entry(0x10, 0, 8, 11),
        list_entry(0x30, 0, 8, 11),
        list_entry(0x80, 0, 8, 11),
        list_entry(0x80, 1, 9, 3),
    ]
    .concat();
    let mut base = vec![
        resident_attr(0x10, &standard_info()),
        resident_attr(0x20, &list),
        resident_attr(0x30, &file_name_value("listed.png")),
        data_extent(0, &single_run(1, first_lcn), 1, payload.len() as u64),
    ];
    let mut extension = vec![data_extent(1, &single_run(1, second_lcn), 1, 0)];
    tweak(&mut base, &mut extension);
    list.clear();
    put_record(&mut image, 8, mft_record(base_seq, &base, false), None);
    put_record(
        &mut image,
        9,
        mft_record(3, &extension, false),
        Some((8, reference_seq)),
    );
    Listed { image, payload }
}

fn rows_with_hash(image: &[u8], hash: &str) -> (Vec<Value>, Value) {
    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(image, dir.path(), true, &[]);
    let rows = scan.report["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["sha256"] == hash)
        .cloned()
        .collect();
    (rows, scan.report)
}

fn notes(row: &Value) -> Vec<&str> {
    row["metadata_notes"]
        .as_array()
        .map(|n| n.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

#[test]
fn ntfs_attribute_list_extents_merge_into_one_exact_file() {
    let Listed { image, payload } = listed_png(|_, _| {});
    let hash = sha256(&payload);

    let (rows, report) = rows_with_hash(&image, &hash);
    assert_eq!(rows.len(), 1, "one row, not one per extent: {report}");
    let row = &rows[0];
    assert_eq!(row["original_name"], "listed.png");
    assert_eq!(row["size"], payload.len() as u64);
    let found = notes(row);
    assert!(found.contains(&"attribute_list_resolved"), "{found:?}");
    assert!(!found.contains(&"unsupported_mft_feature"), "{found:?}");
    assert_ne!(row["validity_reason"], "unsupported");
}

#[test]
fn ntfs_attribute_list_accepts_exactly_the_sequence_numbers_a_free_produces() {
    // (base sequence now, sequence in the extension's base reference, merged?)
    let cases = [
        (12u16, 11u16, true), // freed: incremented once
        (11, 11, true),       // a writer that does not increment
        (1, u16::MAX, true),  // wrapped: 0xFFFF becomes 1, skipping 0
        (12, 0, true),        // no sequence recorded
        (12, 10, false),      // two behind: another life of the record
        (12, 13, false),      // ahead of the base: not ours
        (12, u16::MAX, false),
    ];
    for (base_seq, reference_seq, merged) in cases {
        let Listed { image, payload } = listed_png_with(base_seq, reference_seq, |_, _| {});
        let (rows, report) = rows_with_hash(&image, &sha256(&payload));
        assert_eq!(
            rows.len(),
            usize::from(merged),
            "base {base_seq}, reference {reference_seq}: {report}"
        );
    }
}

#[test]
fn ntfs_attribute_lists_are_resolved_for_volumes_inside_a_partition_table() {
    let Listed { image, payload } = listed_png(|_, _| {});
    let wrapped = common::mbr_image(&[(2048, 0x07, &image)]);
    let (rows, report) = rows_with_hash(&wrapped, &sha256(&payload));
    assert_eq!(
        rows.len(),
        1,
        "the partition loop must reach the same reader: {report}"
    );
    assert!(notes(&rows[0]).contains(&"attribute_list_resolved"));
}

#[test]
fn ntfs_attribute_list_extension_owned_by_another_file_is_not_trusted() {
    let Listed { image, payload } = listed_png(|_, _| {});
    let mut image = image;
    // Index 9 now belongs to base record 12 (it was reused by another file).
    let at = 4 * CLUSTER + 9 * 1024;
    let mut record = image[at..at + 1024].to_vec();
    le64_mut(&mut record, 0x20, 12 | (3u64 << 48));
    image[at..at + 1024].copy_from_slice(&record);
    let (rows, _) = rows_with_hash(&image, &sha256(&payload));
    assert!(rows.is_empty(), "a foreign extension must not be merged");
}

#[test]
fn ntfs_attribute_list_with_a_vcn_gap_stays_unsupported() {
    let Listed { image, payload } = listed_png(|_, extension| {
        // The continuation claims to start at VCN 2: VCN 1 is missing.
        *extension = vec![data_extent(2, &single_run(1, 300), 1, 0)];
    });
    let (rows, report) = rows_with_hash(&image, &sha256(&payload));
    assert!(rows.is_empty(), "{report}");
    let flagged = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| notes(row).contains(&"attribute_list_unresolved"));
    let warned = report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "METADATA_UNSUPPORTED");
    assert!(flagged || warned, "the gap must be visible: {report}");
}

#[test]
fn ntfs_garbage_attribute_list_stays_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image();
    let payload = png_1x1();
    insert_mft_record(
        &mut image,
        8,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("garbage.png")),
            resident_attr(0x20, &[0u8; 16]),
            resident_attr(0x80, &payload),
        ],
        false,
    );
    let scan = scan_with(&image, dir.path(), true, &[]);
    let row = metadata_rows(&scan.report)
        .into_iter()
        .find(|row| row["sha256"] == sha256(&payload))
        .expect("the resident bytes are still recovered");
    assert_eq!(row["validity_reason"], "unsupported");
    assert!(notes(row).contains(&"attribute_list_unresolved"));
    assert!(notes(row).contains(&"unsupported_mft_feature"));
}

#[test]
fn ntfs_parent_check_follows_the_parent_record() {
    // `file_name_value` points at parent record 5 with sequence 5.
    for (parent_seq, expect_mismatch) in [(5u16, false), (9u16, true)] {
        let dir = tempfile::tempdir().unwrap();
        let mut image = synthetic_ntfs_image();
        let payload = png_with_cluster_split(CLUSTER);
        let at = 100 * CLUSTER;
        image[at..at + CLUSTER].copy_from_slice(&payload[..CLUSTER]);
        image[at + CLUSTER..at + payload.len()].copy_from_slice(&payload[CLUSTER..]);
        // The file's own sequence (11) differs from its parent's, as on any
        // real volume; only the parent's current sequence is relevant.
        put_record(
            &mut image,
            8,
            mft_record(
                11,
                &[
                    resident_attr(0x10, &standard_info()),
                    resident_attr(0x30, &file_name_value("child.png")),
                    data_extent(0, &single_run(2, 100), 2, payload.len() as u64),
                ],
                false,
            ),
            None,
        );
        put_record(&mut image, 5, mft_record(parent_seq, &[], false), None);
        let scan = scan_with(&image, dir.path(), true, &[]);
        let row = scan.report["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["sha256"] == sha256(&payload).as_str())
            .unwrap_or_else(|| panic!("no row: {}", scan.report));
        assert_eq!(
            notes(row).contains(&"parent_sequence_mismatch"),
            expect_mismatch,
            "parent sequence {parent_seq}: {:?}",
            notes(row)
        );
        assert!(
            !notes(row).contains(&"unsupported_mft_feature"),
            "a real start VCN of 0 is supported"
        );
    }
}

/// Decode a non-resident runlist into `(lcn, clusters)` pairs.
fn decode_runs(bytes: &[u8]) -> Vec<(u64, u64)> {
    let (mut out, mut at, mut lcn) = (Vec::new(), 0usize, 0i64);
    while let Some(&header) = bytes.get(at) {
        if header == 0 {
            break;
        }
        let (len_size, off_size) = (usize::from(header & 15), usize::from(header >> 4));
        let read = |from: usize, size: usize, signed: bool| -> i64 {
            let mut buf = [0u8; 8];
            buf[..size].copy_from_slice(&bytes[from..from + size]);
            if signed && size > 0 && bytes[from + size - 1] & 0x80 != 0 {
                buf[size..].fill(0xFF);
            }
            i64::from_le_bytes(buf)
        };
        let clusters = read(at + 1, len_size, false);
        lcn += read(at + 1 + len_size, off_size, true);
        out.push((
            u64::try_from(lcn).expect("positive lcn"),
            u64::try_from(clusters).expect("positive length"),
        ));
        at += 1 + len_size + off_size;
    }
    out
}

/// Undo the update-sequence fixup of a 1 KiB record read from the image.
fn unfixup(mut record: Vec<u8>) -> Vec<u8> {
    let usa = usize::from(le16(&record, 4));
    let count = usize::from(le16(&record, 6));
    for sector in 1..count {
        let saved = [record[usa + 2 * sector], record[usa + 2 * sector + 1]];
        record[sector * 512 - 2..sector * 512].copy_from_slice(&saved);
    }
    record
}

fn attr_of(record: &[u8], type_id: u32) -> Option<&[u8]> {
    let mut at = usize::from(le16(record, 0x14));
    while at + 8 <= record.len() {
        let kind = u32::from_le_bytes(record[at..at + 4].try_into().unwrap());
        let len = u32::from_le_bytes(record[at + 4..at + 8].try_into().unwrap()) as usize;
        if kind == 0xFFFF_FFFF || len == 0 {
            return None;
        }
        if kind == type_id && record[at + 9] == 0 {
            return Some(&record[at..at + len]);
        }
        at += len;
    }
    None
}

fn runs_of(attr: &[u8]) -> Vec<(u64, u64)> {
    decode_runs(&attr[usize::from(le16(attr, 0x20))..])
}

/// Delete the file `name` from an ntfs-3g volume the way a driver does:
/// clear the record's in-use flag, its `$MFT` bitmap bit and its clusters.
fn delete_in_place(image: &mut [u8], name: &str) {
    let (cluster, record_size, mft_off, _) = ntfs_geometry(image);
    let record = |image: &[u8], n: usize| {
        let at = usize::try_from(mft_off).unwrap() + n * 1024;
        unfixup(image[at..at + 1024].to_vec())
    };
    let bitmap_lcn = runs_of(attr_of(&record(image, 6), 0x80).expect("$Bitmap data"))[0].0;
    let mft_bitmap = record(image, 0);
    let mft_bitmap_lcn = runs_of(attr_of(&mft_bitmap, 0xB0).expect("$MFT bitmap"))[0].0;
    assert_eq!(record_size, 1024);
    let units: Vec<u16> = name.encode_utf16().collect();
    for n in 24..4096usize {
        let rec = record(image, n);
        if rec.get(0..4) != Some(b"FILE") || le16(&rec, 0x16) & 1 == 0 {
            continue;
        }
        let Some(file_name) = attr_of(&rec, 0x30) else {
            continue;
        };
        let value = usize::from(le16(file_name, 0x14));
        let len = usize::from(file_name[value + 0x40]);
        let stored: Vec<u16> = file_name[value + 0x42..value + 0x42 + len * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        if stored != units {
            continue;
        }
        for (lcn, clusters) in runs_of(attr_of(&rec, 0x80).expect("non-resident $DATA")) {
            for c in lcn..lcn + clusters {
                let byte = usize::try_from(bitmap_lcn * cluster + c / 8).unwrap();
                image[byte] &= !(1 << (c % 8));
            }
        }
        let byte = usize::try_from(mft_bitmap_lcn * cluster).unwrap() + n / 8;
        image[byte] &= !(1 << (n % 8));
        let flags = usize::try_from(mft_off).unwrap() + n * 1024 + 0x16;
        image[flags] &= !1;
        return;
    }
    panic!("{name} not found in the ntfs-3g volume");
}

#[test]
#[cfg_attr(
    not(lazare_has_mkntfs),
    ignore = "H-29: mkntfs SKIP; set LAZARE_REQUIRE_MKNTFS=1 and install ntfs-3g on Linux"
)]
fn ntfs3g_files_are_judged_by_their_real_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("ntfs.img");
    mkntfs_image(dir.path());
    let cp = Command::new("ntfscp").arg("--version").output();
    assert!(
        cp.is_ok_and(|out| out.status.success()),
        "ntfscp is required for this test; install ntfs-3g"
    );
    let files = [
        ("camera.png", png_with_cluster_split(CLUSTER)),
        ("camera.jpg", common::jpeg_with_cluster_split(2 * CLUSTER)),
    ];
    for (name, bytes) in &files {
        let source = dir.path().join(format!("src-{name}"));
        fs::write(&source, bytes).unwrap();
        let status = Command::new("ntfscp")
            .args(["-f"])
            .arg(&image_path)
            .arg(&source)
            .arg(name)
            .status()
            .expect("cannot run ntfscp");
        assert!(status.success(), "ntfscp failed for {name}");
    }
    let mut image = fs::read(&image_path).unwrap();
    for (name, _) in &files {
        delete_in_place(&mut image, name);
    }

    // Before D-133 the default rules misjudged these ordinary files: they read
    // the allocated size as a starting VCN and compared the parent's sequence
    // number with the file's own, so every one carried `unsupported_mft_feature`.
    let out_dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, out_dir.path(), true, &[]);
    for (name, bytes) in &files {
        let row = scan.report["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["sha256"] == sha256(bytes).as_str())
            .unwrap_or_else(|| panic!("{name} not recovered: {}", scan.report));
        assert_eq!(row["original_name"], *name);
        assert!(
            !notes(row).contains(&"unsupported_mft_feature"),
            "{name}: {:?}",
            notes(row)
        );
        assert!(!notes(row).contains(&"parent_sequence_mismatch"));
    }
    assert!(scan.report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .all(|w| w["code"] != "METADATA_UNSUPPORTED"));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Whatever bytes sit in an `$ATTRIBUTE_LIST` and its would-be extension
    /// record, the metadata pass must neither panic nor invent bytes outside
    /// the image.
    #[test]
    fn ntfs_attribute_lists_never_panic(
        list in proptest::collection::vec(any::<u8>(), 0..160),
        ext_vcn in 0u64..4,
        ext_record in 0u64..20,
        ext_seq in 0u16..16,
        base_seq in 0u16..16,
    ) {
        let payload = png_with_cluster_split(CLUSTER);
        let mut image = synthetic_ntfs_image();
        put_record(
            &mut image,
            8,
            mft_record(
                11,
                &[
                    resident_attr(0x10, &standard_info()),
                    resident_attr(0x20, &list),
                    resident_attr(0x30, &file_name_value("fuzz.png")),
                    data_extent(0, &single_run(1, 100), 1, payload.len() as u64),
                ],
                false,
            ),
            None,
        );
        put_record(
            &mut image,
            9,
            mft_record(
                3,
                &[data_extent(ext_vcn, &single_run(1, 300), 1, 0)],
                false,
            ),
            Some((ext_record, ext_seq)),
        );
        let _ = base_seq;
        let source = common::MemSource::new(image.clone());
        if let Ok(set) = lazare::fs::detect_all(&source, image.len() as u64) {
            let mut known = HashSet::new();
            let mut scan_opts = scan_options(FileType::all().to_vec(), ScanMode::Unallocated);
            scan_opts.metadata = true;
            scan_opts.min_size = 1;
            let dir = tempfile::tempdir().unwrap();
            let _ = lazare::scan::run_metadata_pass(MetadataPassSpec {
                source: &source,
                volumes: &set.volumes,
                existing: &[],
                opts: &scan_opts,
                out_dir: dir.path(),
                start_seq: 1,
                known: &mut known,
                initial_output_bytes: 0,
                reads: lazare::fs::MetadataReads::default(),
                interrupt: None,
            });
        }
    }
}

/// D-805: a metadata file that cannot be written ends that pass; the files of
/// the scan are still reported.
#[test]
fn d805_a_metadata_file_that_cannot_be_written_keeps_the_report() {
    let mut image = fat_image(&png_1x1(), None, true, true);
    let free = DATA_START + 20 * CLUSTER;
    image[free..free + JPEG_1X1.len()].copy_from_slice(JPEG_1X1);
    let dir = tempfile::tempdir().unwrap();
    let whole = scan(&image, dir.path(), true);
    let name = metadata_rows(&whole.report)[0]["path"].as_str().unwrap();
    assert_eq!(whole.files.len(), 2, "{}", whole.report);

    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("out").join(name)).unwrap();
    let cut = scan_with(&image, dir.path(), true, &["--force"]);
    assert_eq!(cut.exit, 3, "{}", cut.report);
    let warnings = cut.report["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "OUTPUT_WRITE_FAILED"),
        "{warnings:?}"
    );
    assert_eq!(cut.report["files"].as_array().unwrap().len(), 1);
    row_by_hash(&cut.report, &sha256(JPEG_1X1));
    assert_eq!(cut.files, [JPEG_1X1.to_vec()]);
}

/// D-143 (LZ-05): a metadata-only result is published through a private
/// temporary file and a rename, so a symlink planted at its name is replaced,
/// not followed.
#[cfg(unix)]
#[test]
fn d143_metadata_result_does_not_follow_a_planted_symlink() {
    let payload = png_1x1();
    let image = fat_image(&payload, None, true, true);
    let first = tempfile::tempdir().unwrap();
    let scan = scan(&image, first.path(), true);
    let row = metadata_rows(&scan.report)
        .into_iter()
        .find(|row| row["sha256"] == sha256(&payload))
        .expect("deleted PNG row");
    let name = row["path"].as_str().unwrap().to_string();
    assert!(!name.is_empty(), "metadata row has no file: {row}");

    let second = tempfile::tempdir().unwrap();
    let victim = second.path().join("victim.txt");
    fs::write(&victim, b"keep me").unwrap();
    let out = second.path().join("out");
    fs::create_dir(&out).unwrap();
    std::os::unix::fs::symlink(&victim, out.join(&name)).unwrap();
    let rerun = scan_with(&image, second.path(), true, &["--force"]);
    assert_eq!(
        fs::read(&victim).unwrap(),
        b"keep me",
        "symlink was followed"
    );
    let published = fs::symlink_metadata(out.join(&name)).unwrap();
    assert!(
        published.file_type().is_file(),
        "result is not a regular file"
    );
    assert!(rerun.files.iter().any(|f| sha256(f) == sha256(&payload)));
}

// ---------------------------------------------------------------------------
// D-151: the per-entry cap follows --max-size, an oversized entry keeps its
// prefix, and every limit that cut a file names that file.
// ---------------------------------------------------------------------------

/// A valid PNG made `extra` bytes longer than [`png_1x1`] by trailing `tEXt`
/// chunks of about 1 KiB. The image data comes first and every chunk is small,
/// so a prefix cut anywhere past the first bytes is a truncated PNG whose
/// valid part reaches nearly to the cut.
fn png_with_text(extra: usize) -> Vec<u8> {
    let base = png_1x1();
    let iend = base.len() - 12;
    let mut out = base[..iend].to_vec();
    for _ in 0..extra.div_ceil(1000) {
        let mut text = b"Comment\0".to_vec();
        text.extend(std::iter::repeat_n(b'P', 992));
        out.extend_from_slice(&common::chunk(b"tEXt", &text));
    }
    out.extend_from_slice(&base[iend..]);
    out
}

/// A synthetic NTFS volume with one deleted, contiguous, non-resident file.
fn ntfs_with_deleted_file(name: &str, payload: &[u8], lcn: u64) -> Vec<u8> {
    ntfs_with_deleted_files(&[(name, payload, lcn)])
}

/// The same with several deleted files, in MFT records 8, 9, ... Each `lcn`
/// must fit the one-byte run offset of the `runlist` helper.
fn ntfs_with_deleted_files(files: &[(&str, &[u8], u64)]) -> Vec<u8> {
    let mut image = synthetic_ntfs_image();
    for (record, (name, payload, lcn)) in files.iter().enumerate() {
        let start = usize::try_from(*lcn).unwrap() * CLUSTER;
        image[start..start + payload.len()].copy_from_slice(payload);
        let clusters = u64::try_from(payload.len().div_ceil(CLUSTER)).unwrap();
        insert_mft_record(
            &mut image,
            8 + record,
            &[
                resident_attr(0x10, &standard_info()),
                resident_attr(0x30, &file_name_value(name)),
                nonresident_attr(
                    0x80,
                    &runlist(clusters, *lcn as i8),
                    payload.len() as u64,
                    0,
                ),
            ],
            false,
        );
    }
    image
}

#[test]
fn d151_ntfs_entry_above_max_size_keeps_a_prefix_and_names_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_with_text(60 * 1024);
    let image = ntfs_with_deleted_file("big-holiday.png", &payload, 100);
    let cap = 16 * 1024usize;
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_size = cap as u64;
        opts.max_truncated_size = u64::MAX;
    });
    let prefix = &payload[..cap];
    let row = results
        .iter()
        .find(|r| r.file.sha256 == sha256(prefix))
        .unwrap_or_else(|| panic!("no prefix row: {results:#?} {warnings:#?}"))
        .file
        .clone();
    assert_eq!(row.carved_size, cap as u64);
    assert_eq!(row.size, payload.len() as u64, "size is the declared size");
    assert_eq!(row.original_name.as_deref(), Some("big-holiday.png"));
    assert_eq!(row.validity, lazare::signatures::Validity::Partial);
    assert!(row
        .metadata_notes
        .as_ref()
        .is_some_and(|notes| notes.iter().any(|n| n == "truncated_by_limits")));
    assert_eq!(fs::read(dir.path().join(&row.path)).unwrap(), prefix);
    // The old behaviour dropped the entry into the anonymous counters.
    assert_eq!((stats.clipped, stats.unsupported), (1, 0), "{stats:?}");
    let warning = warnings
        .iter()
        .find(|w| w.code == "METADATA_TRUNCATED_BY_LIMITS")
        .unwrap_or_else(|| panic!("no named warning: {warnings:#?}"));
    assert!(warning.message.contains("big-holiday.png"), "{warning:?}");
    assert!(warning.message.contains("--max-size"), "{warning:?}");
    assert_eq!(warning.file_type, Some(FileType::Png));
    assert_eq!(warning.offset, Some(100 * CLUSTER as u64));
    assert_eq!(warning.size, Some(payload.len() as u64));
    assert!(
        warning.incomplete(),
        "a clipped file leaves evidence unread"
    );
}

#[test]
fn d151_ntfs_entry_that_fits_the_cap_is_not_clipped() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_with_text(20 * 1024);
    let image = ntfs_with_deleted_file("fits.png", &payload, 100);
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_size = 20 * 1024 + 4096;
    });
    let row = &results
        .iter()
        .find(|r| r.file.sha256 == sha256(&payload))
        .unwrap_or_else(|| panic!("no row: {warnings:#?}"))
        .file;
    assert_eq!(row.carved_size, payload.len() as u64);
    assert!(row
        .metadata_notes
        .as_ref()
        .is_some_and(|notes| !notes.iter().any(|n| n == "truncated_by_limits")));
    assert_eq!(stats.unsupported, 0);
    assert!(warnings
        .iter()
        .all(|w| w.code != "METADATA_TRUNCATED_BY_LIMITS" && w.code != "METADATA_MEMORY_LIMIT"));
}

#[test]
fn d151_memory_budget_clips_an_entry_and_names_the_flag() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_with_text(200 * 1024);
    let image = ntfs_with_deleted_file("memory.png", &payload, 100);
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_size = 1024 * 1024;
        opts.max_truncated_size = u64::MAX;
        opts.max_memory = 128 * 1024;
    });
    let row = &results
        .iter()
        .find(|r| r.file.carved_size > 0 && r.file.original_name.as_deref() == Some("memory.png"))
        .unwrap_or_else(|| panic!("no clipped row: {warnings:#?}"))
        .file;
    assert!(row.carved_size <= 128 * 1024, "{}", row.carved_size);
    assert!(stats.memory_limited);
    let warning = warnings
        .iter()
        .find(|w| w.code == "METADATA_MEMORY_LIMIT")
        .unwrap_or_else(|| panic!("no memory warning: {warnings:#?}"));
    assert!(warning.message.contains("memory.png"), "{warning:?}");
    assert!(warning.message.contains("--max-memory"), "{warning:?}");
}

#[test]
fn d151_fat_entry_above_max_size_keeps_a_prefix_and_names_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let payload = png_with_text(60 * 1024);
    let image = fat_image(&payload, Some("holiday-photo.png"), true, false);
    let cap = 16 * 1024usize;
    let (results, _, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_size = cap as u64;
        opts.max_truncated_size = u64::MAX;
    });
    let row = &results
        .iter()
        .find(|r| r.file.sha256 == sha256(&payload[..cap]))
        .unwrap_or_else(|| panic!("no prefix row: {results:#?} {warnings:#?}"))
        .file;
    assert_eq!(row.size, payload.len() as u64);
    assert_eq!(row.carved_size, cap as u64);
    assert_eq!(row.validity, lazare::signatures::Validity::Partial);
    let warning = warnings
        .iter()
        .find(|w| w.code == "METADATA_TRUNCATED_BY_LIMITS")
        .unwrap_or_else(|| panic!("no named warning: {warnings:#?}"));
    assert!(warning.message.contains("holiday-photo.png"), "{warning:?}");
}

/// With the default limits `--max-size` (64 MiB) is four times
/// `--max-truncated-size` (16 MiB), so the readable front of a clipped video
/// or archive is longer than the truncated-file limit. It is still kept: that
/// limit is for files truncated in the image, not for a prefix the per-entry
/// cap chose (D-151). Same 4:1 ratio, scaled down.
#[test]
fn d151_clipped_entry_is_kept_at_the_default_limit_ratio() {
    let dir = tempfile::tempdir().unwrap();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/d142_h264.mp4");
    let payload = fs::read(path).unwrap();
    let image = ntfs_with_deleted_file("holiday.mp4", &payload, 100);
    let cap = 8 * 1024usize;
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_size = cap as u64;
        opts.max_truncated_size = cap as u64 / 4;
    });
    let row = &results
        .iter()
        .find(|r| r.file.original_name.as_deref() == Some("holiday.mp4"))
        .unwrap_or_else(|| panic!("clipped video dropped: {warnings:#?}"))
        .file;
    assert_eq!(row.carved_size, cap as u64);
    assert_eq!(row.size, payload.len() as u64, "size is the declared size");
    assert_eq!(row.sha256, sha256(&payload[..cap]));
    assert_eq!(row.validity, lazare::signatures::Validity::Partial);
    assert_eq!(stats.clipped, 1, "{stats:?}");
    assert!(
        warnings.iter().all(|w| w.code != "TRUNCATED_TOO_LARGE"),
        "{warnings:#?}"
    );
    let warning = warnings
        .iter()
        .find(|w| w.code == "METADATA_TRUNCATED_BY_LIMITS")
        .unwrap_or_else(|| panic!("no named warning: {warnings:#?}"));
    assert!(warning.message.contains("holiday.mp4"), "{warning:?}");
}

/// A clipped entry that `--max-output` then stops is reported by the output
/// warning only: it is neither counted as clipped nor named as one, since no
/// row of it was written.
#[test]
fn d151_entry_stopped_by_max_output_is_not_counted_as_clipped() {
    let dir = tempfile::tempdir().unwrap();
    let first = png_with_text(60 * 1024);
    let second = png_with_text(70 * 1024);
    let image = ntfs_with_deleted_files(&[
        ("first-holiday.png", &first, 40),
        ("second-holiday.png", &second, 90),
    ]);
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_size = 16 * 1024;
        // Room for the first 16 KiB prefix, not for the second.
        opts.max_output = 20 * 1024;
    });
    let names: Vec<_> = results
        .iter()
        .filter_map(|r| r.file.original_name.as_deref())
        .collect();
    assert_eq!(names, ["first-holiday.png"], "{warnings:#?}");
    assert!(stats.output_limited, "{stats:?}");
    assert_eq!(stats.clipped, 1, "{stats:?}");
    let named: Vec<_> = warnings
        .iter()
        .filter(|w| w.code == "METADATA_TRUNCATED_BY_LIMITS")
        .collect();
    assert_eq!(named.len(), 1, "{warnings:#?}");
    assert!(named[0].message.contains("first-holiday.png"));
}

/// A deleted file that is itself truncated (its declared size ends before the
/// file does) is not clipped, so `--max-truncated-size` still applies, and the
/// warning names it without blaming `--max-size`.
#[test]
fn d151_too_large_truncated_warning_names_the_deleted_file() {
    let dir = tempfile::tempdir().unwrap();
    let whole = png_with_text(60 * 1024);
    let payload = &whole[..32 * 1024];
    let image = ntfs_with_deleted_file("named.png", payload, 100);
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        // The valid part of a truncated PNG ends after its image data, a few
        // dozen bytes in; 16 makes even that "too large".
        opts.max_truncated_size = 16;
    });
    assert!(results.iter().all(|r| r.file.original_name.is_none()));
    // The same pass with the row kept: the file is dropped for its size, not
    // for failing to parse, so the two runs agree on `parse_failed`.
    let (kept, kept_stats, _) = direct_metadata_pass(&image, dir.path(), |_| {});
    assert!(
        kept.iter()
            .any(|r| r.file.original_name.as_deref() == Some("named.png")),
        "control run must keep the truncated file"
    );
    assert_eq!(stats.parse_failed, kept_stats.parse_failed, "{stats:?}");
    assert_eq!(stats.clipped, 0, "{stats:?}");
    let warning = warnings
        .iter()
        .find(|w| w.code == "TRUNCATED_TOO_LARGE")
        .unwrap_or_else(|| panic!("no TRUNCATED_TOO_LARGE: {warnings:#?}"));
    assert!(warning.message.contains("named.png"), "{warning:?}");
    assert!(
        warning.message.contains("--max-truncated-size"),
        "{warning:?}"
    );
    assert!(!warning.message.contains("--max-size"), "{warning:?}");
}

/// A PNG split at a cluster boundary whose second half sits *before* the first:
/// the normal scan carves only the first cluster, the metadata pass rebuilds
/// the whole file, so the metadata row extends the carved prefix.
#[test]
fn d151_metadata_row_that_extends_a_carved_prefix_is_cross_referenced() {
    let dir = tempfile::tempdir().unwrap();
    let mut image = synthetic_ntfs_image();
    let payload = png_with_cluster_split(CLUSTER);
    let first = 100 * CLUSTER;
    let second = 99 * CLUSTER;
    image[first..first + CLUSTER].copy_from_slice(&payload[..CLUSTER]);
    image[second..second + (payload.len() - CLUSTER)].copy_from_slice(&payload[CLUSTER..]);
    insert_mft_record(
        &mut image,
        9,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("split.png")),
            nonresident_attr(
                0x80,
                &[runlist(1, 100), runlist(1, -1)].concat(),
                payload.len() as u64,
                0,
            ),
        ],
        false,
    );
    let scan = scan_with(&image, dir.path(), true, &["--types", "png"]);
    let rows = scan.report["files"].as_array().unwrap();
    let whole = rows
        .iter()
        .find(|row| row["sha256"] == sha256(&payload).as_str())
        .unwrap_or_else(|| panic!("no whole row: {}", scan.report));
    assert_eq!(whole["source"], "metadata");
    let carved = rows
        .iter()
        .find(|row| row["source"] == "carve" && row["offset"] == whole["offset"])
        .unwrap_or_else(|| panic!("no carved prefix row: {}", scan.report));
    assert_ne!(carved["sha256"], whole["sha256"]);
    let notes = |row: &Value| -> Vec<String> {
        row["metadata_notes"]
            .as_array()
            .map(|notes| {
                notes
                    .iter()
                    .filter_map(|n| n.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let carved_seq = carved["seq"].as_u64().unwrap();
    let whole_seq = whole["seq"].as_u64().unwrap();
    assert!(
        notes(whole).contains(&format!("extends_seq_{carved_seq}")),
        "{whole}"
    );
    assert!(
        notes(carved).contains(&format!("extended_by_seq_{whole_seq}")),
        "{carved}"
    );
    // The normal scan's row and file are untouched.
    assert_eq!(carved["path"].as_str().map(str::is_empty), Some(false));
}

/// A synthetic NTFS volume with the first cluster of a split JPEG in the last
/// whole cluster: the carve is cut by the end of its free extent.
fn ntfs_with_jpeg_head_at_extent_end() -> (Vec<u8>, usize) {
    let mut image = synthetic_ntfs_image();
    let jpeg = common::jpeg_with_cluster_split(CLUSTER);
    // The boot sector counts 16383 sectors, so cluster 2046 is the last one.
    let at = 2046 * CLUSTER;
    image[at..at + CLUSTER].copy_from_slice(&jpeg[..CLUSTER]);
    (image, at)
}

fn hint_warning(report: &Value) -> Option<&Value> {
    report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "PARTIAL_AT_EXTENT_END")
}

#[test]
fn d151_partial_carve_at_extent_end_suggests_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let (image, at) = ntfs_with_jpeg_head_at_extent_end();
    let scan = scan_with(&image, dir.path(), false, &["--types", "jpeg"]);
    let carved = scan.report["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["offset"] == at as u64 && row["validity"] == "partial");
    assert!(carved, "no partial JPEG at the extent end: {}", scan.report);
    let hint = hint_warning(&scan.report)
        .unwrap_or_else(|| panic!("no PARTIAL_AT_EXTENT_END: {}", scan.report["warnings"]));
    assert!(hint["message"]
        .as_str()
        .unwrap()
        .contains("--recover metadata"));
    assert_eq!(hint["type"], "jpeg");
    assert_eq!(hint["offset"], at as u64);
    // Informational: it must not turn a clean run into exit 3.
    assert_eq!(scan.exit, 0, "{}", scan.report["warnings"]);
}

#[test]
fn d151_extent_end_hint_is_absent_when_metadata_ran_or_the_file_is_whole() {
    let dir = tempfile::tempdir().unwrap();
    let (image, _) = ntfs_with_jpeg_head_at_extent_end();
    let with_metadata = scan_with(&image, dir.path(), true, &["--types", "jpeg"]);
    assert!(hint_warning(&with_metadata.report).is_none());

    let other = tempfile::tempdir().unwrap();
    let mut whole = synthetic_ntfs_image();
    let at = 2046 * CLUSTER;
    whole[at..at + JPEG_1X1.len()].copy_from_slice(JPEG_1X1);
    let scan = scan_with(&whole, other.path(), false, &["--types", "jpeg"]);
    assert!(hint_warning(&scan.report).is_none(), "{}", scan.report);
}

/// The per-file names survive the CLI's report assembly: the scan's own
/// warnings are collapsed by `(code, type)`, the metadata pass's are appended
/// afterwards, so two clipped PNGs stay two named warnings (D-151).
#[test]
fn d151_cli_names_every_clipped_file_and_exits_three() {
    let dir = tempfile::tempdir().unwrap();
    let first = png_with_text(60 * 1024);
    let second = png_with_text(70 * 1024);
    let image = ntfs_with_deleted_files(&[
        ("first-holiday.png", &first, 40),
        ("second-holiday.png", &second, 90),
    ]);
    let scan = scan_with(
        &image,
        dir.path(),
        true,
        &["--max-size", "16K", "--max-truncated-size", "1G"],
    );
    let clipped: Vec<&Value> = scan.report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["code"] == "METADATA_TRUNCATED_BY_LIMITS")
        .collect();
    assert_eq!(clipped.len(), 2, "{:#?}", scan.report["warnings"]);
    let expected = ["first-holiday.png", "second-holiday.png"];
    for (warning, name) in clipped.iter().zip(expected) {
        let message = warning["message"].as_str().unwrap();
        assert!(message.contains(name), "{message}");
        assert!(message.contains("--max-size"), "{message}");
        assert!(warning.get("count").is_none_or(Value::is_null), "{warning}");
    }
    assert_eq!(scan.exit, 3, "a clipped file is an incomplete result");
    // Both files start with the same 16 KiB. Each is still its own file: the
    // second must not be dropped as a duplicate of the first one's prefix.
    let names: Vec<&str> = scan.report["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["original_name"].as_str())
        .collect();
    assert!(names.contains(&"first-holiday.png"), "{names:?}");
    assert!(names.contains(&"second-holiday.png"), "{names:?}");
    let summary = scan.report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "METADATA")
        .unwrap();
    assert!(
        summary["message"]
            .as_str()
            .unwrap()
            .contains("2 file(s) clipped"),
        "{summary}"
    );
}

/// D-164: the `METADATA` summary is a note. It carries `"severity": "info"`,
/// is printed as `note[METADATA]` and does not make a clean run exit 3.
#[test]
fn d164_metadata_summary_is_an_info_note() {
    let dir = tempfile::tempdir().unwrap();
    let image = fat_image(&png_1x1(), None, true, false);
    let img_path = dir.path().join("image.img");
    let json = dir.path().join("report.json");
    fs::write(&img_path, image).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(["--color", "never", "scan", img_path.to_str().unwrap(), "-o"])
        .arg(dir.path().join("out"))
        .args(["--json-report", json.to_str().unwrap(), "--min-size", "1"])
        .args(["--types", "png", "--recover", "metadata"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("note[METADATA]"), "{stderr}");
    assert!(!stderr.contains("warning[METADATA]"), "{stderr}");
    let report: Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    let warnings = report["warnings"].as_array().unwrap();
    let summary = warnings.iter().find(|w| w["code"] == "METADATA").unwrap();
    assert_eq!(summary["severity"], "info");
    assert!(warnings
        .iter()
        .filter(|w| w["code"] != "METADATA")
        .all(|w| w.get("severity").is_none()));
}

/// D-189 (B6): a panic while analysing one deleted entry is contained; the
/// run finishes, names the entry and exits 3.
#[test]
#[cfg(feature = "test-hooks")]
fn d189_metadata_analysis_panic_is_contained() {
    let payload = png_1x1();
    let dir = tempfile::tempdir().unwrap();
    let image = fat_image(&payload, None, true, false);
    let img_path = dir.path().join("image.img");
    let json = dir.path().join("report.json");
    fs::write(&img_path, &image).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .env("LAZARE_TEST_PANIC_AT_OFFSET", DATA_START.to_string())
        .args(["scan", img_path.to_str().unwrap(), "-o"])
        .arg(dir.path().join("out"))
        .args(["--quiet", "--recover=metadata", "--mode", "unallocated"])
        .args([
            "--types",
            "jpeg,png,pdf",
            "--validate",
            "decode",
            "--min-size",
            "1",
        ])
        .arg("--json-report")
        .arg(&json)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    let warnings = report["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "METADATA_PARSE_FAILED"
            && w["message"].as_str().unwrap().contains("panicked")),
        "{warnings:?}"
    );
}

/// D-284 (regression for D-577): a deleted file whose only `$DATA` extent
/// starts after VCN 0 (its base record's runs are gone) is not written from
/// those runs, which would shift every byte; it is reported unsupported.
#[test]
fn d577_ntfs_runs_that_do_not_start_at_vcn_zero_are_not_recovered() {
    let mut image = synthetic_ntfs_image();
    let payload = png_1x1();
    // Two clusters long; this extent holds VCN 1, the base record held VCN 0.
    let mut data = nonresident_attr(0x80, &runlist(1, 100), (2 * CLUSTER) as u64, 0);
    le64_mut(&mut data, 0x10, 1); // starting VCN of this extent
    insert_mft_record(
        &mut image,
        8,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("late-extent.png")),
            data,
        ],
        false,
    );
    image[100 * CLUSTER..100 * CLUSTER + payload.len()].copy_from_slice(&payload);
    let source = common::MemSource::new(image.clone());
    let log: RegionLog = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &log);
    let deleted = lazare::fs::ntfs::deleted_entries(
        &ctx,
        image.get(..512).unwrap(),
        &DEFAULT_METADATA_LIMITS,
    )
    .unwrap();
    let entry = deleted
        .entries
        .iter()
        .find(|entry| entry.name.as_deref() == Some("late-extent.png"))
        .expect("the late-extent record is listed");
    assert!(entry.unsupported, "{:?}", entry.notes);
    assert!(
        entry.pieces.is_empty(),
        "no piece is written from shifted runs"
    );
    assert!(
        entry
            .notes
            .iter()
            .any(|note| note == "runlist_not_contiguous_from_start"),
        "{:?}",
        entry.notes
    );
}

/// D-284 (regression for D-577): the same record with its extent at VCN 0
/// keeps its piece, so the test above is about the starting VCN alone.
#[test]
fn d577_ntfs_runs_from_vcn_zero_keep_their_piece() {
    let mut image = synthetic_ntfs_image();
    let payload = png_1x1();
    insert_mft_record(
        &mut image,
        8,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("first-extent.png")),
            nonresident_attr(0x80, &runlist(1, 100), payload.len() as u64, 0),
        ],
        false,
    );
    image[100 * CLUSTER..100 * CLUSTER + payload.len()].copy_from_slice(&payload);
    let source = common::MemSource::new(image.clone());
    let log: RegionLog = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &log);
    let deleted = lazare::fs::ntfs::deleted_entries(
        &ctx,
        image.get(..512).unwrap(),
        &DEFAULT_METADATA_LIMITS,
    )
    .unwrap();
    let entry = deleted
        .entries
        .iter()
        .find(|entry| entry.name.as_deref() == Some("first-extent.png"))
        .expect("the first-extent record is listed");
    assert!(!entry.pieces.is_empty(), "{:?}", entry.notes);
    assert!(!entry
        .notes
        .iter()
        .any(|note| note == "runlist_not_contiguous_from_start"));
}

/// D-603 (review 2026-12-22, R10): long-name slots left by a set whose short
/// entry is gone must not be glued onto the next set's name. A new set starts
/// at a live slot with the 0x40 bit, at a slot whose checksum differs from
/// the one before (the only sign left on deleted slots), or where a live
/// sequence does not count down.
#[test]
fn d603_fat_long_name_slots_of_an_orphaned_set_are_not_merged() {
    let payload = png_1x1();
    let name = "real name.png";
    for deleted in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut image = fat_image_ex(&payload, Some(name), true, false, deleted);
        let mut orphan_chars: Vec<u16> = "orphan.txt".encode_utf16().collect();
        orphan_chars.push(0);
        orphan_chars.resize(13, 0xFFFF);
        let orphan = lfn_entry(0x41, 0x5A, &orphan_chars, deleted);
        let set: Vec<u8> = image[DATA_START..DATA_START + 64].to_vec();
        image[DATA_START..DATA_START + 32].copy_from_slice(&orphan);
        image[DATA_START + 32..DATA_START + 96].copy_from_slice(&set);
        let scan = scan(&image, dir.path(), true);
        let row = row_by_hash(&scan.report, &sha256(&payload));
        assert_eq!(
            row["original_name"], name,
            "deleted slots: {deleted}; {row}"
        );
    }
}

/// D-604 (review 2026-12-22, R11): on a truncated FAT32 image whose root
/// directory cluster is inside the declared data area but past the readable
/// one, the volume is refused (the FAT, read only as far as the image holds
/// clusters, cannot hold the root's entry) with that reason, not as a FAT
/// whose root cluster "is marked free".
#[test]
fn d604_fat32_root_beyond_the_readable_image_names_the_cause() {
    let mut image = fat32_volume_sectors_spc(2048, 8);
    image[0x2C..0x30].copy_from_slice(&250u32.to_le_bytes());
    image[512 + 250 * 4..512 + 251 * 4].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    let source = common::MemSource::new(image.clone());
    lazare::fs::probe(&source, 0, image.len() as u64, None, None)
        .unwrap()
        .expect("whole, the volume parses");
    image.truncate(1024 * 512);
    let source = common::MemSource::new(image.clone());
    let err = lazare::fs::probe(&source, 0, image.len() as u64, None, None).unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("beyond the readable image"), "{text}");
    assert!(!text.contains("marked free"), "{text}");
}

#[path = "../fuzz/fuzz_targets/common.rs"]
mod fuzz_common;

/// D-608 (review 2026-12-22, S18): the `ntfs_mft` fuzz target put its input
/// at byte 4096 while its boot sector puts `$MFT` at byte 512, so record 0
/// read as zeros and every input stopped at "$MFT record 0 has bad
/// signature". The committed seeds that start with `FILE` now reach the
/// record parser.
#[test]
fn d608_ntfs_mft_fuzz_seeds_reach_the_record_parser() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/corpus/ntfs_mft");
    let mut reached = 0;
    let mut seeds = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let seed = fs::read(entry.unwrap().path()).unwrap();
        if !seed.starts_with(b"FILE") {
            continue;
        }
        seeds += 1;
        let image = fuzz_common::ntfs_image(&seed);
        assert_eq!(&image[fuzz_common::NTFS_MFT_OFFSET..][..4], b"FILE");
        let src = fuzz_common::MemSource::new(image);
        let result = lazare::fs::probe(&src, 0, src.len(), None, None);
        let text = match &result {
            Ok(_) => String::new(),
            Err(e) => format!("{e:#}"),
        };
        let stopped = [
            "record 0 has bad signature",
            "cannot read $MFT record 0",
            "is outside the volume",
        ];
        if !stopped.iter().any(|s| text.contains(s)) {
            reached += 1;
        }
    }
    assert!(seeds > 0, "no FILE seed in the corpus");
    assert_eq!(
        reached, seeds,
        "seeds that stopped before the record parser"
    );
}

/// D-605 (review 2026-12-22, S3): one `$MFT` record may hold 4096 runs, each
/// kept as a piece, and the scan budget counted records, so 4096 entries
/// could retain about 1 GiB of pieces outside `--max-memory`. The pieces
/// one scan keeps now come out of `max_work_bytes` (within `--max-memory`):
/// the entry that reaches the budget keeps the pieces that fit, marked as
/// truncated, and the records after it are counted as unscanned.
#[test]
fn d605_ntfs_pieces_kept_by_one_scan_are_bounded() {
    let mut image = synthetic_ntfs_image();
    let payload = png_1x1();
    let mut runs = runlist(1, 100);
    for _ in 1..8 {
        runs.extend(runlist(1, 2));
    }
    runs.push(0);
    let size = 8 * CLUSTER as u64;
    insert_mft_record(
        &mut image,
        8,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("fragments.png")),
            nonresident_attr(0x80, &runs, size, 0),
        ],
        false,
    );
    insert_mft_record(
        &mut image,
        9,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("after.png")),
            resident_attr(0x80, &payload),
        ],
        false,
    );
    image[100 * CLUSTER..100 * CLUSTER + payload.len()].copy_from_slice(&payload);
    let source = common::MemSource::new(image.clone());
    let log = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &log);
    let run = |limits: &lazare::fs::MetadataLimits| {
        lazare::fs::ntfs::deleted_entries(&ctx, image.get(..512).unwrap(), limits).unwrap()
    };
    let named = |deleted: &lazare::fs::DeletedEntries, name: &str| {
        deleted
            .entries
            .iter()
            .find(|e| e.name.as_deref() == Some(name))
            .cloned()
    };

    let full = run(&DEFAULT_METADATA_LIMITS);
    assert_eq!(named(&full, "fragments.png").unwrap().pieces.len(), 8);
    assert!(named(&full, "after.png").is_some());

    let mut tight = DEFAULT_METADATA_LIMITS;
    tight.max_work_bytes = 3 * std::mem::size_of::<lazare::fs::MetadataPiece>() as u64;
    // Without the cluster map the volume's own records are not kept.
    tight.max_bitmap_bytes = 0;
    let cut = run(&tight);
    let entry = named(&cut, "fragments.png").expect("the entry keeps what fits");
    assert_eq!(entry.pieces.len(), 3);
    assert!(
        entry.notes.iter().any(|n| n == "truncated_by_limits"),
        "{entry:?}"
    );
    assert_eq!(entry.clipped_from, Some(size));
    assert!(named(&cut, "after.png").is_none());
    assert!(cut.scan.mft_unscanned > 0, "{:?}", cut.scan);
}

/// D-703 (review 2026-12-23, P11): a resident value was charged as one
/// piece whatever its size, so records with resident data up to the record
/// size kept many times the bytes the piece budget allowed. The resident
/// bytes are now charged too: here the first file's 512 resident bytes
/// spend the four pieces left in the budget, and the next record is left
/// unscanned.
#[test]
fn d703_ntfs_resident_bytes_are_charged_to_the_piece_budget() {
    let mut image = synthetic_ntfs_image();
    let mut payload = png_1x1();
    payload.resize(512, 0);
    for (record, name) in [(8, "first.png"), (9, "second.png")] {
        insert_mft_record(
            &mut image,
            record,
            &[
                resident_attr(0x10, &standard_info()),
                resident_attr(0x30, &file_name_value(name)),
                resident_attr(0x80, &payload),
            ],
            false,
        );
    }
    let source = common::MemSource::new(image.clone());
    let log = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &log);
    let run = |limits: &lazare::fs::MetadataLimits| {
        lazare::fs::ntfs::deleted_entries(&ctx, image.get(..512).unwrap(), limits).unwrap()
    };
    let names = |deleted: &lazare::fs::DeletedEntries| -> Vec<String> {
        deleted
            .entries
            .iter()
            .filter_map(|e| e.name.clone())
            .filter(|name| name.ends_with(".png"))
            .collect()
    };

    let full = run(&DEFAULT_METADATA_LIMITS);
    assert_eq!(names(&full), ["first.png", "second.png"]);

    let mut tight = DEFAULT_METADATA_LIMITS;
    // Two pieces go to the two `$MFT` copies the fixture leaves unused.
    tight.max_work_bytes = 6 * std::mem::size_of::<lazare::fs::MetadataPiece>() as u64;
    let cut = run(&tight);
    assert_eq!(names(&cut), ["first.png"]);
    let first = cut
        .entries
        .iter()
        .find(|e| e.name.as_deref() == Some("first.png"))
        .unwrap();
    assert_eq!(first.total_length(), 512, "a resident value is kept whole");
    assert!(cut.scan.mft_unscanned > 0, "{:?}", cut.scan);
}

/// D-809: a deleted file whose content is gone is no failure of the pass. The
/// note counts such entries by reason, and the exit code does not change.
#[test]
fn d809_entries_without_content_are_counted_by_reason() {
    let mut image = synthetic_ntfs_image();
    let mut add = |index: usize, name: &str, cluster: i8, flags: u16| {
        let attrs = [
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value(name)),
            nonresident_attr(0x80, &runlist(1, cluster), CLUSTER as u64, flags),
        ];
        insert_mft_record(&mut image, index, &attrs, false);
    };
    // The `$MFT` is in cluster 4 now, as records 0 and 1 of the image say, which
    // look deleted too. The other clusters are free; the third entry is
    // compressed.
    add(8, "reused.jpg", 4, 0);
    add(9, "damaged.png", 100, 0);
    add(10, "packed.jpg", 101, 1);
    add(11, "unreadable.jpg", 102, 0);
    image[100 * CLUSTER..][..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    let source = FailingSource {
        data: image.clone(),
        fail_start: (102 * CLUSTER) as u64,
        fail_end: (103 * CLUSTER) as u64,
    };
    let dir = tempfile::tempdir().unwrap();
    let (results, stats, warnings) = metadata_pass_on(&image, &source, dir.path(), |_| {});
    let lost = lazare::scan::LostEntries {
        reused: 3,
        unsupported: 1,
        unreadable: 1,
        damaged: 1,
        start_unknown: 0,
    };
    assert_eq!(stats.lost, lost, "{results:?}");
    assert_eq!(stats.parse_failed, 0);
    let codes: Vec<&str> = warnings.iter().map(|w| w.code.as_str()).collect();
    assert_eq!(codes, ["METADATA_UNSUPPORTED"], "{warnings:?}");

    // In a scan the cluster can be read and holds no file.
    let dir = tempfile::tempdir().unwrap();
    let scanned = scan(&image, dir.path(), true);
    assert_eq!(scanned.exit, 0, "{}", scanned.report);
    let notes = scanned.report["warnings"].as_array().unwrap();
    let note = notes.iter().find(|w| w["code"] == "METADATA").unwrap();
    let text = note["message"].as_str().unwrap();
    let counts = "no file is left of 3 whose clusters other files use now, \
                  1 with unsupported features, 1 with damaged content";
    assert!(text.contains(counts), "{text}");
}

/// D-809: entries that could not be read at all are a failure, named with its
/// volume and reason.
#[test]
fn d809_a_volume_whose_entries_cannot_be_read_is_named() {
    let image = synthetic_ntfs_image();
    let source = FailingSource {
        data: image.clone(),
        fail_start: 0,
        fail_end: 512,
    };
    let dir = tempfile::tempdir().unwrap();
    let (_, stats, warnings) = metadata_pass_on(&image, &source, dir.path(), |_| {});
    assert_eq!(stats.parse_failed, 1);
    let failed: Vec<_> = warnings
        .iter()
        .filter(|w| w.code == "METADATA_PARSE_FAILED")
        .collect();
    assert_eq!(failed.len(), 1, "{warnings:?}");
    assert!(failed[0].incomplete());
    let text = &failed[0].message;
    assert!(text.contains("NTFS volume at byte 0"), "{text}");
    assert!(text.contains("synthetic metadata read failure"), "{text}");
}

/// D-742 (review N17): `--max-work-per-candidate` meters the metadata pass's
/// analysis and its decode check, as it does every carve: an entry that
/// reaches it is skipped with `WORK_LIMIT`, not examined without a bound.
#[test]
fn d742_metadata_analysis_and_validation_are_metered() {
    let payload = png_1x1();
    let len = payload.len() as u64;
    let image = fat_image(&payload, None, true, false);

    let dir = tempfile::tempdir().unwrap();
    let (results, stats, _) = direct_metadata_pass(&image, dir.path(), |_| {});
    assert!(!results.is_empty());
    assert_eq!(stats.work_limited, 0);

    // Too little for the analysis (two passes over the file).
    let dir = tempfile::tempdir().unwrap();
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_work_per_candidate = len;
    });
    assert!(results.is_empty());
    assert_eq!(stats.work_limited, 1);
    assert_eq!(stats.parse_failed, 0, "a work stop is not a parse failure");
    assert!(warnings.iter().any(|w| w.code == "WORK_LIMIT"));

    // Enough for the analysis, not for the decode check after it.
    let dir = tempfile::tempdir().unwrap();
    let (results, stats, warnings) = direct_metadata_pass(&image, dir.path(), |opts| {
        opts.max_work_per_candidate = 3 * len;
    });
    assert!(results.is_empty());
    assert_eq!(stats.work_limited, 1);
    assert!(warnings.iter().any(|w| w.code == "WORK_LIMIT"));
}

// ---------------------------------------------------------------------------
// D-825: a row is annotated only when its file holds the deleted file's bytes.
// ---------------------------------------------------------------------------

/// A deleted NTFS file in two runs, `head` clusters from cluster 100 on and
/// the rest from cluster 80 on, with filler behind the first run.
fn ntfs_with_split_file(name: &str, payload: &[u8], head: usize) -> Vec<u8> {
    let mut image = synthetic_ntfs_image();
    let cut = head * CLUSTER;
    let first = 100 * CLUSTER;
    let second = 80 * CLUSTER;
    let filler = first + cut..first + payload.len() + CLUSTER;
    image[filler].fill(0x5A);
    image[first..first + cut].copy_from_slice(&payload[..cut]);
    image[second..second + payload.len() - cut].copy_from_slice(&payload[cut..]);
    let rest = u64::try_from((payload.len() - cut).div_ceil(CLUSTER)).unwrap();
    insert_mft_record(
        &mut image,
        9,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value(name)),
            nonresident_attr(
                0x80,
                &[
                    runlist(u64::try_from(head).unwrap(), 100),
                    runlist(rest, -20),
                ]
                .concat(),
                payload.len() as u64,
                0,
            ),
        ],
        false,
    );
    image
}

fn row_notes(row: &Value) -> Vec<String> {
    row["metadata_notes"]
        .as_array()
        .map(|notes| {
            notes
                .iter()
                .filter_map(|n| n.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// A database names its own length, so the carve that reads on over the gap
/// has the size of the deleted file and other bytes. The recovered file used
/// to be dropped, and its name given to the wrong carve.
#[test]
fn d825_a_carve_of_the_same_place_and_size_does_not_replace_the_file() {
    let payload = include_bytes!("fixtures/d152_btree.sqlite").to_vec();
    let image = ntfs_with_split_file("ledger.sqlite", &payload, 3);
    for validate in ["structure", "decode"] {
        let dir = tempfile::tempdir().unwrap();
        let scan = scan_with(
            &image,
            dir.path(),
            true,
            &["--types", "sqlite", "--validate", validate],
        );
        let rows = scan.report["files"].as_array().unwrap();
        let whole = row_by_hash(&scan.report, &sha256(&payload));
        assert_eq!(whole["source"], "metadata");
        assert_eq!(whole["original_name"], "ledger.sqlite");
        assert_eq!(whole["fragments"].as_array().unwrap().len(), 2);
        assert!(scan.files.contains(&payload));
        let carved = rows
            .iter()
            .find(|row| row["source"] == "carve")
            .unwrap_or_else(|| panic!("the carve stays: {}", scan.report));
        assert_eq!(carved["offset"], whole["offset"]);
        assert_eq!(carved["size"], whole["size"]);
        assert_ne!(carved["sha256"], whole["sha256"]);
        assert!(carved["original_name"].is_null(), "{carved}");
        let seq = |row: &Value| row["seq"].as_u64().unwrap();
        assert!(row_notes(whole).contains(&format!("differs_from_seq_{}", seq(carved))));
        assert!(row_notes(carved).contains(&format!("differs_from_seq_{}", seq(whole))));
        let summary = scan.report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["code"] == "METADATA")
            .unwrap();
        assert!(
            summary["message"]
                .as_str()
                .unwrap()
                .contains("1 added file(s) start where another row starts and hold other bytes"),
            "{summary}"
        );
    }
}

// ---------------------------------------------------------------------------
// D-827: a FAT file that was split went around clusters that were taken.
// ---------------------------------------------------------------------------

/// What lies between the two parts of a split file.
#[derive(Clone, Copy, PartialEq)]
enum Gap {
    /// Clusters in use.
    Live,
    /// Free clusters that another deleted entry starts at.
    Deleted,
    /// Free clusters that nothing names.
    Unnamed,
}

/// A FAT32 volume with one deleted file, split after `head` clusters around a
/// gap of `len` clusters.
fn fat_image_with_split_file(payload: &[u8], head: usize, len: usize, gap: Gap) -> Vec<u8> {
    let mut image = fat32_volume_sectors_spc(2048, 8);
    let at = |cluster: usize| DATA_START + (cluster - 2) * CLUSTER;
    let first = 3usize;
    let cut = head * CLUSTER;
    let tail = first + head + len;
    image[at(first)..at(first) + cut].copy_from_slice(&payload[..cut]);
    image[at(first + head)..at(tail)].fill(0x5A);
    image[at(tail)..at(tail) + payload.len() - cut].copy_from_slice(&payload[cut..]);
    let entry = |name: &[u8; 11], cluster: usize, size: usize| {
        let mut entry = [0u8; 32];
        entry[..11].copy_from_slice(name);
        entry[11] = 0x20;
        entry[0x1A..0x1C].copy_from_slice(&u16::try_from(cluster).unwrap().to_le_bytes());
        entry[0x1C..0x20].copy_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
        entry
    };
    let mut root = entry(b"\xE5PLIT   BIN", first, payload.len()).to_vec();
    match gap {
        Gap::Live => {
            root.extend(entry(b"KEPT    TMP", first + head, len * CLUSTER));
            for cluster in first + head..tail {
                let next = if cluster + 1 == tail {
                    0x0FFF_FFFFu32
                } else {
                    u32::try_from(cluster + 1).unwrap()
                };
                let slot = 512 + cluster * 4;
                image[slot..slot + 4].copy_from_slice(&next.to_le_bytes());
            }
        }
        Gap::Deleted => root.extend(entry(b"\xE5PACER  TMP", first + head, len * CLUSTER)),
        Gap::Unnamed => {}
    }
    image[at(2)..at(2) + root.len()].copy_from_slice(&root);
    image
}

#[test]
fn d827_a_split_fat_file_is_read_around_the_clusters_that_were_taken() {
    let database = include_bytes!("fixtures/d152_btree.sqlite").to_vec();
    for (name, payload, head) in [
        ("sqlite", database, 4),
        ("png", corpus("png/png_07_small_200x150.png"), 2),
        ("jpeg", corpus("jpeg/jpeg_01_baseline_640x480.jpg"), 2),
        ("pdf", corpus("pdf/pdf_09_text_long.pdf"), 1),
    ] {
        for (gap, note) in [
            (Gap::Live, "layout_skips_allocated_clusters"),
            (Gap::Deleted, "layout_skips_clusters_of_deleted_files"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let image = fat_image_with_split_file(&payload, head, 3, gap);
            let scan = scan_with(&image, dir.path(), true, &["--types", name]);
            let row = reused_row(&scan.report, &sha256(&payload));
            assert_eq!(row["validity"], "structural", "{name}: {row}");
            assert_eq!(row["overwritten_clusters"], 0, "{name}");
            assert_eq!(row["original_name"], "_PLIT.BIN", "{name}");
            assert!(row["contiguous_assumed"].is_null(), "{name}: {row}");
            assert!(row_notes(row).iter().any(|n| n == note), "{name}: {row}");
            assert_eq!(row["fragments"].as_array().unwrap().len(), 2, "{name}");
            assert!(row["checks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|check| check["name"] == "cluster_layout" && check["ok"].is_null()));
            assert!(scan.files.contains(&payload), "{name}");
        }
    }
}

/// D-833: on a disk with several volumes the pass puts a file into the folder
/// of its volume, as the scan does.
#[test]
fn d833_files_of_several_volumes_go_into_the_folder_of_their_volume() {
    let payloads = [
        corpus("png/png_07_small_200x150.png"),
        corpus("jpeg/jpeg_01_baseline_640x480.jpg"),
    ];
    let volumes = payloads
        .each_ref()
        .map(|payload| fat_image_with_split_file(payload, 2, 3, Gap::Live));
    let second = 2048 + (volumes[0].len() / 512) as u64;
    let image = common::mbr_image(&[(2048, 0x0C, &volumes[0]), (second, 0x0C, &volumes[1])]);
    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, dir.path(), true, &["--manifest"]);
    let manifest = fs::read_to_string(dir.path().join("out/SHA256SUMS")).unwrap();
    for (payload, folder) in payloads.iter().zip(["part1/", "part2/"]) {
        let row = row_by_hash(&scan.report, &sha256(payload));
        assert_eq!(row["source"], "metadata", "{row}");
        let path = row["path"].as_str().unwrap();
        assert!(path.starts_with(folder), "{path}");
        assert_eq!(
            &fs::read(dir.path().join("out").join(path)).unwrap(),
            payload
        );
        assert!(manifest.contains(path), "{manifest}");
    }
}

/// A place that nothing supports is not invented, and a layout that does not
/// check out is not written: the run from the first cluster stays, labelled
/// as before.
#[test]
fn d827_a_layout_is_kept_only_for_a_whole_file() {
    let payload = corpus("png/png_07_small_200x150.png");
    let dir = tempfile::tempdir().unwrap();
    let image = fat_image_with_split_file(&payload, 2, 3, Gap::Unnamed);
    let scan = scan_with(&image, dir.path(), true, &["--types", "png"]);
    assert!(scan.files.iter().all(|f| *f != payload));

    // The gap is in use, and the file's last cluster was overwritten.
    let mut image = fat_image_with_split_file(&payload, 2, 3, Gap::Live);
    let clusters = payload.len().div_ceil(CLUSTER);
    let last = DATA_START + (3 + clusters - 1 + 3 - 2) * CLUSTER;
    image[last..last + CLUSTER].fill(0xA5);
    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, dir.path(), true, &["--types", "png"]);
    for row in metadata_rows(&scan.report) {
        assert_eq!(row["validity"], "partial", "{row}");
        assert_eq!(row["contiguous_assumed"], true, "{row}");
        assert_eq!(row["overwritten_clusters"], 3, "{row}");
        assert_eq!(reallocated_notes(row), 1, "{row}");
    }
}

/// D-825: the directory entry of a file that the scan joined from its pieces
/// still gives it its name, though the entry alone could not find the pieces.
#[test]
fn d825_a_joined_file_gets_the_name_of_the_entry_that_starts_there() {
    let payload = corpus("png/png_07_small_200x150.png");
    let dir = tempfile::tempdir().unwrap();
    let image = fat_image_with_split_file(&payload, 2, 3, Gap::Unnamed);
    let scan = scan_with(
        &image,
        dir.path(),
        true,
        &["--types", "png", "--recover", "fragments"],
    );
    let row = row_by_hash(&scan.report, &sha256(&payload));
    assert_eq!(row["source"], "joined", "{row}");
    assert_eq!(row["original_name"], "_PLIT.BIN", "{row}");
    assert_eq!(
        scan.report["files"].as_array().unwrap().len(),
        1,
        "{}",
        scan.report
    );
}

/// D-829: the words that the update sequence protects are 512 bytes apart on
/// every volume. One word per sector was read on a volume with 4096-byte
/// sectors, and the other seven were left in the data of a resident file.
#[test]
fn d829_update_sequences_are_512_bytes_apart_on_4096_byte_sectors() {
    const RECORD: usize = 4096;
    let payload = png_with_text(2000);
    assert!(payload.len() > 2000 && payload.len() < RECORD - 512);
    let mut image = synthetic_ntfs(4096, RECORD, &runlist(16, 4), 16, 8 * 1024 * 1024);
    let record = mft_record_of(
        RECORD,
        5,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("resident.png")),
            resident_attr(0x80, &payload),
        ],
        false,
    );
    let at = 4 * CLUSTER + 9 * RECORD;
    image[at..at + RECORD].copy_from_slice(&record);
    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, dir.path(), true, &[]);
    assert_eq!(scan.report["filesystem"]["bytes_per_sector"], 4096);
    let row = row_by_hash(&scan.report, &sha256(&payload));
    assert_eq!(row["original_name"], "resident.png", "{row}");
    assert_eq!(row["source"], "metadata", "{row}");
}

// ---------------------------------------------------------------------------
// D-828: records in free space.
// ---------------------------------------------------------------------------

/// An `$MFT` record of a file in runs of `(clusters, first cluster)`, as the
/// record of a live file has it: with the space that the runs take.
fn file_record(name: &str, runs: &[(u64, u64)], cluster: usize, size: usize) -> Vec<u8> {
    let mut last = 0i32;
    let mut list = Vec::new();
    for &(clusters, first) in runs {
        let first = i32::try_from(first).unwrap();
        list.extend([0x41, u8::try_from(clusters).unwrap()]);
        list.extend((first - last).to_le_bytes());
        last = first;
    }
    let mut data = nonresident_attr(0x80, &list, size as u64, 0);
    let clusters: u64 = runs.iter().map(|run| run.0).sum();
    le64_mut(&mut data, 0x28, clusters * cluster as u64);
    let mut record = mft_record(
        7,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value(name)),
            data,
        ],
        false,
    );
    record[0x16] = 1; // it was in use when the volume was formatted
    le32_mut(&mut record, 0x2C, 40); // its own number
    record
}

const OLD_RECORD: usize = 5 * 1024 * 1024;

/// `image` with an old record in free space and the file it names, in two
/// parts that no carver can join: the second lies before the first.
fn with_old_record(mut image: Vec<u8>, cluster: usize, payload: &[u8]) -> Vec<u8> {
    let head = payload.len().div_ceil(cluster) / 2;
    let rest = payload.len().div_ceil(cluster) - head;
    let (first, second) = (3 * 1024 * 1024 / cluster, 2 * 1024 * 1024 / cluster);
    let cut = head * cluster;
    image[first * cluster..][..cut].copy_from_slice(&payload[..cut]);
    image[first * cluster + cut..][..payload.len()].fill(0x5A);
    image[second * cluster..][..payload.len() - cut].copy_from_slice(&payload[cut..]);
    let runs = [(head as u64, first as u64), (rest as u64, second as u64)];
    let record = file_record("holiday.png", &runs, cluster, payload.len());
    image[OLD_RECORD..OLD_RECORD + record.len()].copy_from_slice(&record);
    image
}

fn metadata_message(report: &Value) -> &str {
    report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "METADATA")
        .and_then(|w| w["message"].as_str())
        .expect("the summary of the metadata pass")
}

const ORPHANS: [&str; 4] = ["--types", "png", "--recover", "orphans"];

/// The volume can be NTFS again, with other clusters, or something else: the
/// record says how large its clusters were.
#[test]
fn d828_an_old_mft_record_in_free_space_gives_its_file_back() {
    let payload = corpus("png/png_07_small_200x150.png");
    for (volume, cluster) in [
        (synthetic_ntfs_image(), CLUSTER),
        (synthetic_ntfs_image(), 1024),
        (fat32_volume_sectors_spc(16384, 8), CLUSTER),
        (fat32_volume_sectors_spc(16384, 1), CLUSTER),
    ] {
        let image = with_old_record(volume, cluster, &payload);
        let dir = tempfile::tempdir().unwrap();
        let plain = scan_with(&image, dir.path(), true, &["--types", "png"]);
        assert!(plain.files.iter().all(|f| *f != payload));
        assert!(!metadata_message(&plain.report).contains("old record"));
        assert!(plain.report["options"].get("metadata_orphans").is_none());

        let dir = tempfile::tempdir().unwrap();
        let scan = scan_with(&image, dir.path(), false, &ORPHANS);
        assert_eq!(scan.exit, 0);
        assert!(scan.files.contains(&payload));
        let row = row_by_hash(&scan.report, &sha256(&payload));
        assert_eq!(row["original_name"], "holiday.png", "{row}");
        assert_eq!(row["validity"], "structural", "never verified: {row}");
        assert_eq!(row["overwritten_clusters"], 0, "{row}");
        assert_eq!(row["fragments"].as_array().unwrap().len(), 2, "{row}");
        assert_eq!(row_notes(row)[0], "orphan_record", "{row}");
        let text = metadata_message(&scan.report);
        assert!(
            text.contains("1 old record(s) in ") && text.contains("1 file(s) taken from them"),
            "{text}"
        );
        assert_eq!(scan.report["options"]["metadata_orphans"], true);
    }
    let schema = include_str!("../docs/report.schema.json");
    let schema: Value = serde_json::from_str(schema).unwrap();
    assert_eq!(
        schema["$defs"]["options"]["properties"]["metadata_orphans"]["type"],
        "boolean"
    );
}

/// `mkntfs` begins the `$MFT` 16 KiB into the volume. When the volume becomes
/// exFAT that place lies in front of the first cluster, in space that aligns
/// the tables and is not written. FAT32 with many reserved sectors is the same.
#[test]
fn d828_an_old_mft_record_in_front_of_the_first_cluster_is_read() {
    let payload = corpus("png/png_07_small_200x150.png");
    let mut volume = fat32_volume_sectors_spc(16384, 8);
    let more = 64u16; // sectors
    volume.splice(512..512, vec![0u8; usize::from(more) * 512]);
    le16_mut(&mut volume, 0x0E, 1 + more);
    le32_mut(&mut volume, 0x20, 16384 + u32::from(more));
    let mut image = with_old_record(volume, CLUSTER, &payload);
    image.copy_within(OLD_RECORD..OLD_RECORD + 1024, 16 * 1024);
    image[OLD_RECORD..OLD_RECORD + 1024].fill(0);

    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, dir.path(), false, &ORPHANS);
    assert_eq!(scan.report["filesystem"]["kind"], "fat32");
    let row = row_by_hash(&scan.report, &sha256(&payload));
    assert_eq!(row["original_name"], "holiday.png", "{row}");
    let text = metadata_message(&scan.report);
    assert!(text.contains("1 old record(s) in "), "{text}");
}

/// LZ-06 (D-836): a small file kept inside its old record has no clusters to
/// lose, so a quick format leaves it whole and its record gives it back.
#[test]
fn d836_an_old_record_with_the_file_inside_gives_it_back() {
    let payload = png_1x1();
    let mut record = mft_record(
        7,
        &[
            resident_attr(0x10, &standard_info()),
            resident_attr(0x30, &file_name_value("small.png")),
            resident_attr(0x80, &payload),
        ],
        false,
    );
    record[0x16] = 1;
    le32_mut(&mut record, 0x2C, 40);
    let mut image = fat32_volume_sectors_spc(16384, 8);
    image[OLD_RECORD..OLD_RECORD + record.len()].copy_from_slice(&record);
    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, dir.path(), false, &ORPHANS);
    assert_eq!(scan.exit, 0, "{}", scan.report);
    let row = row_by_hash(&scan.report, &sha256(&payload));
    assert_eq!(row["original_name"], "small.png", "{row}");
    assert_ne!(row["validity_reason"], "unsupported", "{row}");
    assert!(
        !row_notes(row).iter().any(|n| n == "runlist_short"),
        "{row}"
    );
    let text = metadata_message(&scan.report);
    assert!(text.contains("1 file(s) taken from them"), "{text}");
}

/// LZ-03 (D-838): Windows clears the high half of a deleted FAT32 entry's
/// first cluster. On a volume of more than 65,536 clusters the low half names
/// a place 65,536 clusters (or a multiple) too early, which may hold another
/// file. The name goes only to content that fits the recorded size and name.
#[test]
fn d838_a_fat32_entry_without_the_high_half_of_its_cluster_finds_its_file() {
    const SECTORS: u32 = 70_000;
    let mut image = fat32_volume_sectors_spc(SECTORS, 1);
    let fat_sectors = (u64::from(SECTORS) * 4 + 1024).div_ceil(512) as usize;
    let data_start = (1 + fat_sectors) * 512;
    let at = |cluster: usize| data_start + (cluster - 2) * 512;
    let png = corpus("png/png_07_small_200x150.png");
    let jpeg = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    let other = corpus("jpeg/jpeg_04_grayscale_512x512.jpg");
    image[at(300)..at(300) + png.len()].copy_from_slice(&png);
    image[at(300 + 0x1_0000)..at(300 + 0x1_0000) + jpeg.len()].copy_from_slice(&jpeg);
    // Nothing at the low place of the second picture.
    image[at(900 + 0x1_0000)..at(900 + 0x1_0000) + other.len()].copy_from_slice(&other);
    let entry = |name: &[u8; 11], cluster: u32, size: usize| {
        let mut entry = [0u8; 32];
        entry[..11].copy_from_slice(name);
        entry[0] = 0xE5;
        entry[11] = 0x20;
        let low = u16::try_from(cluster & 0xFFFF).unwrap();
        entry[0x1A..0x1C].copy_from_slice(&low.to_le_bytes());
        entry[0x1C..0x20].copy_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
        entry
    };
    let root = [
        entry(b"HOLIDAY PNG", 300, png.len()),
        entry(b"EARTH   JPG", 300 + 0x1_0000, jpeg.len()),
        entry(b"MOON    JPG", 900 + 0x1_0000, other.len()),
    ]
    .concat();
    image[at(2)..at(2) + root.len()].copy_from_slice(&root);

    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, dir.path(), true, &["--types", "png,jpeg"]);
    for (payload, name) in [
        (&png, "_OLIDAY.PNG"),
        (&jpeg, "_ARTH.JPG"),
        (&other, "_OON.JPG"),
    ] {
        let row = row_by_hash(&scan.report, &sha256(payload));
        assert_eq!(row["original_name"], name, "{row}");
        let notes = row_notes(row);
        let guessed = notes.iter().any(|n| n == "fat32_cluster_high_word_lost");
        assert!(guessed, "{row}");
    }
    // No name lands on content of another type or size.
    for row in scan.report["files"].as_array().unwrap() {
        if let Some(name) = row["original_name"].as_str() {
            let ext = name.rsplit('.').next().unwrap().to_ascii_lowercase();
            let kind = row["type"].as_str().unwrap();
            let named = if ext == "jpg" { "jpeg" } else { ext.as_str() };
            assert_eq!(kind, named, "{name}: {row}");
        }
    }
}

/// LZ-03 (D-838): a name whose extension names another type than the content
/// is no proof against the row, but it is no longer called structural.
#[test]
fn d838_a_name_of_another_type_makes_the_row_suspect() {
    const SECTORS: u32 = 16_384;
    let mut image = fat32_volume_sectors_spc(SECTORS, 8);
    let fat_sectors = (u64::from(SECTORS) * 4 + 1024).div_ceil(512) as usize;
    let data_start = (1 + fat_sectors) * 512;
    let at = |cluster: usize| data_start + (cluster - 2) * CLUSTER;
    let png = corpus("png/png_07_small_200x150.png");
    image[at(40)..at(40) + png.len()].copy_from_slice(&png);
    let mut entry = [0u8; 32];
    entry[..11].copy_from_slice(b"\xE5HOTO   JPG");
    entry[11] = 0x20;
    entry[0x1A..0x1C].copy_from_slice(&40u16.to_le_bytes());
    entry[0x1C..0x20].copy_from_slice(&u32::try_from(png.len()).unwrap().to_le_bytes());
    image[at(2)..at(2) + 32].copy_from_slice(&entry);
    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, dir.path(), true, &["--types", "png"]);
    let row = row_by_hash(&scan.report, &sha256(&png));
    assert_eq!(row["original_name"], "_HOTO.JPG", "{row}");
    // The carved row keeps its own label, and the note tells of the name.
    assert_eq!(row["source"], "carve", "{row}");
    assert!(row.to_string().contains("name_extension_differs"), "{row}");
}

/// An old record is no proof that its clusters still hold the file.
#[test]
fn d828_an_old_record_counts_only_for_a_whole_file_in_free_clusters() {
    let payload = corpus("png/png_07_small_200x150.png");
    let second = 2 * 1024 * 1024usize;
    let image = with_old_record(fat32_volume_sectors_spc(16384, 8), CLUSTER, &payload);
    let left_out = |image: &[u8], why: &str| {
        let dir = tempfile::tempdir().unwrap();
        let scan = scan_with(image, dir.path(), false, &ORPHANS);
        assert!(metadata_rows(&scan.report).is_empty(), "{why}");
        let text = metadata_message(&scan.report);
        assert!(
            text.contains("0 file(s) taken from them and 1 left out"),
            "{why}: {text}"
        );
        assert_eq!(scan.exit, 0, "{why}: no loss to report");
    };
    let mut overwritten = image.clone();
    overwritten[second..second + 512].fill(0xA5);
    left_out(&overwritten, "other bytes in the second part");

    // The bytes are all there, in a cluster that a live file has by now.
    let mut taken = image;
    let data_start = 512 + (16384usize * 4 + 1024).div_ceil(512) * 512;
    let cluster = 2 + (second - data_start) / CLUSTER;
    taken[512 + cluster * 4..][..4].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    left_out(&taken, "a cluster in use");
}

/// What the volume knows about a file comes before what an old record says.
#[test]
fn d828_an_old_record_does_not_rename_a_file_that_the_volume_names() {
    let payload = corpus("png/png_07_small_200x150.png");
    let mut image = ntfs_with_deleted_file("new name.png", &payload, 100);
    let clusters = payload.len().div_ceil(CLUSTER) as u64;
    let old = file_record("old name.png", &[(clusters, 100)], CLUSTER, payload.len());
    image[OLD_RECORD..OLD_RECORD + old.len()].copy_from_slice(&old);
    let dir = tempfile::tempdir().unwrap();
    let scan = scan_with(&image, dir.path(), false, &ORPHANS);
    let rows = scan.report["files"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["original_name"], "new name.png");
    assert!(metadata_message(&scan.report).contains("suppressed 1 duplicate(s)"));
}

/// A search that has to stop early says so.
#[test]
fn d828_records_that_were_not_searched_are_named() {
    let payload = corpus("png/png_07_small_200x150.png");
    let mut image = with_old_record(synthetic_ntfs_image(), CLUSTER, &payload);
    image.copy_within(OLD_RECORD..OLD_RECORD + 1024, OLD_RECORD + 1024);
    let source = common::MemSource::new(image.clone());
    let info = lazare::fs::detect(&source, image.len() as u64, None, None).unwrap();
    let regions = RegionLog::default();
    let ctx = volume_ctx(&source, info.length, &regions);
    let find = |max_work_bytes: u64| {
        let limits = lazare::fs::MetadataLimits {
            max_work_bytes,
            ..lazare::fs::DEFAULT_METADATA_LIMITS
        };
        let found = lazare::fs::orphans::Orphans::find(&ctx, &info, &limits).unwrap();
        found.stats
    };
    let all = find(1 << 20);
    assert_eq!((all.records, all.full), (2, false));
    assert_eq!(all.searched_bytes, all.free_bytes);
    let one = find(8);
    assert_eq!((one.records, one.full), (1, true));

    // A bitmap that calls the boot sector free says nothing about the rest.
    image[bitmap_value_at()] = 0;
    let dir = tempfile::tempdir().unwrap();
    let (results, stats, warnings) =
        direct_metadata_pass(&image, dir.path(), |opts| opts.metadata_orphans = true);
    assert!(results.is_empty());
    assert_eq!(stats.orphans, lazare::scan::OrphanPassStats::default());
    let limit = warnings
        .iter()
        .find(|w| w.code == "METADATA_ORPHAN_LIMIT")
        .unwrap_or_else(|| panic!("{warnings:?}"));
    assert!(limit.incomplete());
}

/// A FAT32 volume after a quick format, with an old directory in clusters 3
/// and 5: a live file with a long name, a split one with the file it was
/// split around, a deleted one, and, in the second cluster, one more file.
/// Returns the payloads with their names.
fn reformatted_fat() -> (Vec<u8>, Vec<(&'static str, Vec<u8>)>) {
    let mut image = fat32_volume_sectors_spc(4096, 8);
    let data_start = 512 + (4096usize * 4 + 1024).div_ceil(512) * 512;
    let at = |cluster: usize| data_start + (cluster - 2) * CLUSTER;
    let files = vec![
        ("holiday photo.png", corpus("png/png_07_small_200x150.png")),
        ("SPLIT.JPG", corpus("jpeg/jpeg_01_baseline_640x480.jpg")),
        ("_ONE.PDF", corpus("pdf/pdf_09_text_long.pdf")),
        ("LAST.PNG", png_with_text(5000)),
    ];
    let entry = |name: &[u8; 11], cluster: usize, size: usize| {
        let mut entry = [0u8; 32];
        entry[..11].copy_from_slice(name);
        entry[11] = 0x20;
        entry[0x1A..0x1C].copy_from_slice(&u16::try_from(cluster).unwrap().to_le_bytes());
        entry[0x1C..0x20].copy_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
        entry
    };
    let directory = |name: &[u8; 11], cluster: usize| {
        let mut directory = entry(name, cluster, 0);
        directory[11] = 0x10;
        directory
    };
    let short = b"HOLIDA~1PNG";
    let name: Vec<u16> = "holiday photo.png".encode_utf16().collect();
    let sum = short_checksum(short);
    let mut first = vec![directory(b".          ", 3), directory(b"..         ", 0)];
    first.push(lfn_entry(0x42, sum, &name[13..], false));
    first.push(lfn_entry(0x01, sum, &name[..13], false));
    first.push(entry(short, 40, files[0].1.len()));
    // Split after two clusters, around the three clusters of another file.
    first.push(entry(b"SPLIT   JPG", 80, files[1].1.len()));
    first.push(entry(b"GAP     TMP", 82, 3 * CLUSTER));
    first.push(entry(b"\xE5ONE    PDF", 150, files[2].1.len()));
    while first.len() < CLUSTER / 32 {
        first.push(entry(b"EMPTY   TXT", 0, 0));
    }
    let last = [entry(b"LAST    PNG", 200, files[3].1.len())];
    image[at(3)..at(4)].copy_from_slice(&first.concat());
    image[at(5)..at(5) + 32].copy_from_slice(&last.concat());
    for (cluster, file) in [(40, 0), (150, 2), (200, 3)] {
        let bytes = &files[file].1;
        image[at(cluster)..at(cluster) + bytes.len()].copy_from_slice(bytes);
    }
    let split = &files[1].1;
    image[at(80)..at(82)].copy_from_slice(&split[..2 * CLUSTER]);
    image[at(82)..at(85)].fill(0x5A);
    image[at(85)..at(85) + split.len() - 2 * CLUSTER].copy_from_slice(&split[2 * CLUSTER..]);
    (image, files)
}

#[test]
fn d828_an_old_fat_directory_in_free_space_gives_its_files_back() {
    let (image, files) = reformatted_fat();
    let types = ["--types", "png,jpeg,pdf"];
    let dir = tempfile::tempdir().unwrap();
    let plain = scan_with(&image, dir.path(), true, &types);
    assert!(metadata_message(&plain.report).contains("examined 0 candidate(s)"));

    let dir = tempfile::tempdir().unwrap();
    let mut args = types.to_vec();
    args.extend(["--recover", "orphans"]);
    let scan = scan_with(&image, dir.path(), false, &args);
    for (name, payload) in &files {
        let row = row_by_hash(&scan.report, &sha256(payload));
        assert_eq!(row["original_name"], *name, "{row}");
        // A carved file keeps the label that the scan gave it.
        if row["source"] == "metadata" {
            assert_eq!(row["validity"], "structural", "{name}: {row}");
        }
        assert_eq!(row_notes(row)[0], "orphan_record", "{name}: {row}");
        let split = row_notes(row)
            .iter()
            .any(|n| n == "layout_skips_clusters_of_deleted_files");
        assert_eq!(split, *name == "SPLIT.JPG", "{row}");
    }
    let text = metadata_message(&scan.report);
    assert!(
        text.contains("2 old record(s) in ") && text.contains("4 file(s) taken from them"),
        "{text}"
    );
}

/// What only looks like a directory is not one.
#[test]
fn d828_other_bytes_in_free_space_are_no_fat_directory() {
    let (image, files) = reformatted_fat();
    let records = |image: &[u8]| {
        let source = common::MemSource::new(image.to_vec());
        let info = lazare::fs::detect(&source, image.len() as u64, None, None).unwrap();
        let regions = RegionLog::default();
        let ctx = volume_ctx(&source, info.length, &regions);
        let limits = lazare::fs::DEFAULT_METADATA_LIMITS;
        let found = lazare::fs::orphans::Orphans::find(&ctx, &info, &limits).unwrap();
        found.stats.records
    };
    assert_eq!(records(&image), 2);
    let data_start = 512 + (4096usize * 4 + 1024).div_ceil(512) * 512;
    let second = data_start + 3 * CLUSTER;
    type Damage = dyn Fn(&mut [u8]);
    let damage: [(&str, &Damage); 6] = [
        ("a lower-case short name", &|d| d[0] = b'l'),
        ("a reserved attribute", &|d| d[11] |= 0x80),
        ("no such date", &|d| {
            d[0x18..0x1A].copy_from_slice(&[0xFF, 0xFF])
        }),
        ("a cluster past the volume", &|d| d[0x15] = 0x0F),
        ("bytes behind the last entry", &|d| d[CLUSTER - 1] = 1),
        ("only a label", &|d| d[11] = 0x08),
    ];
    for (what, change) in damage {
        let mut image = image.clone();
        change(&mut image[second..second + CLUSTER]);
        assert_eq!(records(&image), 1, "{what}");
    }
    // The first cluster moved: its own entry names another place.
    let mut image = image;
    image.copy_within(
        data_start + CLUSTER..data_start + 2 * CLUSTER,
        data_start + 300 * CLUSTER,
    );
    assert_eq!(records(&image), 2);
    // File content is no directory either.
    let mut image = fat32_volume_sectors_spc(4096, 8);
    let mut at = data_start + CLUSTER;
    for (_, payload) in &files {
        image[at..at + payload.len()].copy_from_slice(payload);
        at += payload.len().next_multiple_of(CLUSTER);
    }
    let mut state = 0x2545_F491u32;
    for byte in &mut image[at..at + 200 * CLUSTER] {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = state as u8;
    }
    image[at + 200 * CLUSTER..][..2 * CLUSTER].fill(b' ');
    image[at + 210 * CLUSTER..][..2 * CLUSTER].fill(b'A');
    assert_eq!(records(&image), 0);
}

/// Offset of the directory `depth` levels below the root of [`nested_fat`].
fn nested_directory(depth: usize) -> usize {
    DATA_START + (1 + 2 * depth) * CLUSTER
}

/// A FAT32 volume with `depth` directories, each inside the one before, and a
/// deleted PNG in each. The root holds the first of them, and one more
/// directory with a deleted PNG.
fn nested_fat(depth: usize) -> Vec<u8> {
    let mut image = fat32_volume_sectors_spc(2048, 8);
    let entry = |name: &[u8; 11], attributes: u8, cluster: usize, size: usize| {
        let mut entry = [0u8; 32];
        entry[..11].copy_from_slice(name);
        entry[11] = attributes;
        entry[0x1A..0x1C].copy_from_slice(&u16::try_from(cluster).unwrap().to_le_bytes());
        entry[0x1C..0x20].copy_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
        entry
    };
    let png = png_1x1();
    let mut put = |directory: usize, slot: usize, entry: [u8; 32]| {
        let at = directory + slot * 32;
        image[at..at + 32].copy_from_slice(&entry);
    };
    let mut parent = DATA_START;
    for level in 0..=depth {
        // The last one is the second directory of the root.
        let parent_of = if level == depth { DATA_START } else { parent };
        let cluster = 3 + 2 * level;
        put(
            parent_of,
            usize::from(level == depth),
            entry(b"DIRECTORY  ", 0x10, cluster, 0),
        );
        parent = nested_directory(level);
        let name: [u8; 11] = format!("\u{1}{level:07}PNG")
            .into_bytes()
            .try_into()
            .unwrap();
        let mut file = entry(&name, 0x20, cluster + 1, png.len());
        file[0] = 0xE5;
        put(parent, 2, file);
    }
    for level in 0..=depth {
        let at = nested_directory(level) + CLUSTER;
        image[at..at + png.len()].copy_from_slice(&png);
        let fat = 512 + (3 + 2 * level) * 4;
        image[fat..fat + 4].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    }
    image
}

/// D-831: the walk of a FAT volume ended eight directories below the root.
/// What it leaves out for another reason is counted.
#[test]
fn d831_fat_directories_are_read_however_deep_they_lie() {
    let image = nested_fat(40);
    let source = common::MemSource::new(image.clone());
    let regions = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &regions);
    let read = |limits: &lazare::fs::MetadataLimits| {
        lazare::fs::fat32::deleted_entries(&ctx, &image[..512], limits).unwrap()
    };
    let all = read(&DEFAULT_METADATA_LIMITS);
    assert_eq!(all.entries.len(), 41);
    assert_eq!(all.scan, lazare::fs::MetadataScanStats::default());
    let some = read(&lazare::fs::MetadataLimits {
        max_mft_scan_bytes: 10 * CLUSTER as u64,
        ..DEFAULT_METADATA_LIMITS
    });
    assert_eq!(some.entries.len(), 9);
    assert_eq!(some.scan.dirs_unread, 1, "{:?}", some.scan);

    let dir = tempfile::tempdir().unwrap();
    let (_, _, warnings) = direct_metadata_pass(&image, dir.path(), |o| o.max_candidates = 5);
    let limit = warnings
        .iter()
        .find(|w| w.code == "METADATA_MFT_LIMIT")
        .unwrap_or_else(|| panic!("{warnings:?}"));
    assert!(limit.incomplete());
    assert!(limit.message.contains("so deleted files may be missing"));
}

/// D-831: one directory cluster that could not be read ended the pass over the
/// whole volume.
#[test]
fn d831_an_unreadable_fat_directory_costs_only_its_own_files() {
    let image = nested_fat(6);
    let lost = nested_directory(3) as u64;
    let source = FailingSource {
        data: image.clone(),
        fail_start: lost,
        fail_end: lost + 512,
    };
    let regions = RegionLog::default();
    let ctx = volume_ctx(&source, image.len() as u64, &regions);
    let found =
        lazare::fs::fat32::deleted_entries(&ctx, &image[..512], &DEFAULT_METADATA_LIMITS).unwrap();
    // Those of the three directories above it and of the other one.
    assert_eq!(found.entries.len(), 4);
    assert_eq!(found.scan.dirs_skipped, 1);
    assert_eq!(regions.lock().unwrap().len(), 1);

    let dir = tempfile::tempdir().unwrap();
    let (_, _, warnings) = metadata_pass_on(&image, &source, dir.path(), |_| {});
    let skipped = warnings
        .iter()
        .find(|w| w.code == "METADATA_MFT_SKIPPED")
        .unwrap_or_else(|| panic!("{warnings:?}"));
    assert!(skipped.incomplete());
    assert!(skipped
        .message
        .contains("directory walk skipped 1 cluster(s)"));
}
