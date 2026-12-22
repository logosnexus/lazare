//! D-153: `--metadata-history` finds deleted NTFS files whose `$MFT` record
//! was reused, from `$LogFile`, Volume Shadow Copy stores and `$UsnJrnl`.
//!
//! `fixtures/d153_ntfs_history.img.gz` is written by
//! `python3 scripts/ntfs_history_fixture.py --scenario tiny --seed 153`
//! (8 MiB, gzip -9 -n). It holds three deleted, fragmented files (two PNG,
//! one JPEG; one emptied before deletion) whose records new files reused, a
//! live JPEG, the three new files, a `$LogFile` with every operation, a
//! `$UsnJrnl:$J` and one shadow copy taken before the deletions. The image is
//! built from Lazare's own reading of the formats, so these tests pin that
//! reading; they do not show that it matches Windows.

use flate2::read::GzDecoder;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output};

const DELETED: [(&str, &str); 3] = [
    (
        "file000.png",
        "1d077925ea76a161d1d3e6575a33e6ce390e98e2324798ef93a33faeea0988dc",
    ),
    (
        "file001.jpg",
        "a9da4abec5e73c9fb8d4fef0f0ae87eb41f8af65d1fbc66228523130b4f736eb",
    ),
    (
        "file002.png",
        "321c01ea9fd65b5ce65311cf9c55afcf51e94209dbc7d3ed2704f3747b11ddb5",
    ),
];
const LIVE: [&str; 4] = [
    "file003.jpg",
    "new_file000.png.dat",
    "new_file001.jpg.dat",
    "new_file002.png.dat",
];

fn fixture() -> Vec<u8> {
    let gz = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/d153_ntfs_history.img.gz");
    let mut bytes = Vec::new();
    GzDecoder::new(fs::File::open(gz).unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

fn image(dir: &Path) -> String {
    write_image(dir, &fixture())
}

fn write_image(dir: &Path, bytes: &[u8]) -> String {
    let path = dir.join("ntfs.img");
    fs::write(&path, bytes).unwrap();
    path.to_str().unwrap().to_string()
}

/// Replace the first `from` inside `$MFT` record `number` (the fixture's
/// `$MFT` starts at cluster 16, records are 1 KiB).
fn patch_record(image: &mut [u8], number: usize, from: &[u8], to: &[u8]) {
    let start = 16 * 4096 + number * 1024;
    let record = &mut image[start..start + 1024];
    let at = record
        .windows(from.len())
        .position(|w| w == from)
        .unwrap_or_else(|| panic!("record {number} has no {from:?}"));
    record[at..at + to.len()].copy_from_slice(to);
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn run(dir: &Path, tag: &str, extra: &[&str]) -> (Output, Value) {
    let img = image(dir);
    run_image(dir, &img, tag, extra)
}

fn run_image(dir: &Path, img: &str, tag: &str, extra: &[&str]) -> (Output, Value) {
    let out = dir.join(format!("out-{tag}"));
    let json = dir.join(format!("{tag}.json"));
    let output = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(["scan", img, "-o", out.to_str().unwrap(), "--quiet"])
        .args(["--json-report", json.to_str().unwrap()])
        .args(extra)
        .output()
        .unwrap();
    let code = output.status.code();
    assert!(
        code == Some(0) || code == Some(3),
        "exit {code:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = serde_json::from_slice(&fs::read(json).unwrap()).unwrap();
    (output, report)
}

fn metadata_rows(report: &Value) -> Vec<&Value> {
    report["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["source"] == "metadata")
        .collect()
}

fn notes(row: &Value) -> Vec<&str> {
    row["metadata_notes"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn history_warning(report: &Value) -> String {
    report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "METADATA_HISTORY")
        .and_then(|w| w["message"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// Each deleted file comes back whole exactly once, structural and never
/// verified, named but never written under its name; no live file is
/// reported as deleted.
fn assert_recovered(report: &Value, note: &str) {
    let rows = metadata_rows(report);
    let mut hashes = HashSet::new();
    for row in &rows {
        let name = row["original_name"].as_str().unwrap();
        assert!(!LIVE.contains(&name), "live file {name} reported deleted");
        assert!(
            hashes.insert(row["sha256"].as_str().unwrap()),
            "{name} twice"
        );
    }
    for (name, hash) in DELETED {
        let row = rows
            .iter()
            .find(|r| r["original_name"] == name)
            .unwrap_or_else(|| panic!("{name} not recovered: {rows:#?}"));
        assert_eq!(row["sha256"], hash, "{name}");
        assert_eq!(row["validity"], "structural", "{name}");
        let notes = notes(row);
        assert!(notes.contains(&note), "{name}: {notes:?}");
        assert!(notes.contains(&"mft_record_reused") || note == "vss_snapshot_copy");
        assert!(!row["path"].as_str().unwrap().contains("file0"), "{name}");
    }
    assert_eq!(rows.len(), DELETED.len());
}

#[test]
fn d153_plain_metadata_does_not_see_files_whose_record_was_reused() {
    let dir = tempfile::tempdir().unwrap();
    let (_, report) = run(dir.path(), "base", &["--recover=metadata"]);
    assert!(metadata_rows(&report).is_empty());
    assert!(report["options"].get("metadata_history").is_none());
    let hashes: HashSet<&str> = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["sha256"].as_str())
        .collect();
    for (name, hash) in DELETED {
        assert!(!hashes.contains(hash), "{name} came back without history");
    }
}

#[test]
fn d153_all_sources_recover_each_reused_record_once() {
    let dir = tempfile::tempdir().unwrap();
    let (_, report) = run(
        dir.path(),
        "all",
        &["--recover=ntfs-history", "--history-sources", "all"],
    );
    // $LogFile is read first; the shadow copy finds the same three files and
    // adds nothing.
    let rows = metadata_rows(&report);
    for row in &rows {
        assert!(notes(row).contains(&"usn_delete_seen"), "{row:#?}");
    }
    assert_recovered(&report, "mft_record_reused");
    assert_eq!(
        report["options"]["metadata_history"],
        serde_json::json!(["logfile", "usn", "vss"])
    );
    // D-257: every option key, the history sources included, is in the
    // published schema.
    let schema: Value = serde_json::from_slice(
        &fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/report.schema.json")).unwrap(),
    )
    .unwrap();
    let props = schema
        .pointer("/$defs/options/properties")
        .and_then(Value::as_object)
        .unwrap();
    for key in report["options"].as_object().unwrap().keys() {
        assert!(
            props.contains_key(key),
            "options.{key} is not in the schema"
        );
    }
    let allowed = &props["metadata_history"]["items"]["enum"];
    for source in report["options"]["metadata_history"].as_array().unwrap() {
        assert!(allowed.as_array().unwrap().contains(source), "{source}");
    }
    let warning = history_warning(&report);
    assert!(
        warning.contains("3 entr(y/ies) added; shadow copies: 1 store(s), 0 entr"),
        "{warning}"
    );
}

#[test]
fn d153_logfile_alone_rebuilds_the_runlists() {
    let dir = tempfile::tempdir().unwrap();
    let (_, report) = run(
        dir.path(),
        "logfile",
        &["--recover=ntfs-history", "--history-sources", "logfile"],
    );
    for row in metadata_rows(&report) {
        let notes = notes(row);
        assert!(
            notes.contains(&"logfile_dealloc_image") || notes.contains(&"logfile_replayed_image"),
            "{notes:?}"
        );
    }
    assert_recovered(&report, "mft_record_reused");
}

#[test]
fn d153_shadow_copy_alone_reads_the_old_mft() {
    let dir = tempfile::tempdir().unwrap();
    let (_, report) = run(
        dir.path(),
        "vss",
        &["--recover=ntfs-history", "--history-sources", "vss"],
    );
    assert_recovered(&report, "vss_snapshot_copy");
}

#[test]
fn d153_usn_alone_names_deletions_it_cannot_recover() {
    let dir = tempfile::tempdir().unwrap();
    let (_, report) = run(
        dir.path(),
        "usn",
        &["--recover=ntfs-history", "--history-sources", "usn"],
    );
    assert!(metadata_rows(&report).is_empty());
    let warning = history_warning(&report);
    assert!(
        warning.contains("3 deletion(s), 3 with no recoverable runlist"),
        "{warning}"
    );
}

#[test]
fn d157_history_sources_require_recover_ntfs_history() {
    let dir = tempfile::tempdir().unwrap();
    let img = image(dir.path());
    let out = dir.path().join("out");
    let output = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(["scan", &img, "-o", out.to_str().unwrap(), "--quiet"])
        .args(["--recover", "metadata", "--history-sources", "all"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("--history-sources only applies to --recover ntfs-history"));
}

#[test]
fn d153_usn_journal_is_found_by_name_when_extend_has_no_index_root() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = fixture();
    // Rename `$Extend`'s `$I30` index root, as if its entries lived in an
    // index allocation that Lazare does not read.
    patch_record(&mut bytes, 11, &utf16("$I30"), &utf16("$X30"));
    let img = write_image(dir.path(), &bytes);
    let (_, report) = run_image(
        dir.path(),
        &img,
        "byname",
        &["--recover=ntfs-history", "--history-sources", "usn"],
    );
    let warning = history_warning(&report);
    assert!(warning.contains("3 deletion(s)"), "{warning}");
}

#[test]
fn d153_a_volume_without_a_usn_journal_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = fixture();
    patch_record(&mut bytes, 11, &utf16("$I30"), &utf16("$X30"));
    patch_record(&mut bytes, 30, &utf16("$UsnJrnl"), &utf16("$Other00"));
    let img = write_image(dir.path(), &bytes);
    let (output, report) = run_image(
        dir.path(),
        &img,
        "nousn",
        &["--recover=ntfs-history", "--history-sources", "all"],
    );
    assert_eq!(output.status.code(), Some(0), "{:#?}", report["warnings"]);
    assert!(history_warning(&report).contains("$UsnJrnl: not found"));
    assert_recovered(&report, "mft_record_reused");
}

/// `fixtures/d154_ntfs_zip_family.img.gz` is written by
/// `python3 scripts/ntfs_history_fixture.py --scenario ztiny --seed 153`
/// (8 MiB, gzip -9 -n): four deleted, fragmented files (DOCX, XLSX, PPTX,
/// ZIP), two of whose records new files reused; the DOCX and PPTX were emptied
/// before deletion. Only the ZIP keeps a record with its runlist.
const ZIP_FAMILY: [(&str, &str, &str); 4] = [
    (
        "file000.docx",
        "docx",
        "c084b5ee6715bb54a91be38bd0855de3fcb310468884c29c7899adb1eebc2abd",
    ),
    (
        "file001.xlsx",
        "xlsx",
        "6f9b704931fa87a94b589b95f3dad3812ed2a677c075a1608b005ce7731c1369",
    ),
    (
        "file002.pptx",
        "pptx",
        "4106db94061ecd7dd19bcbcc83444bd73fcdbfeb06deb0c80cd29d9314f5a9d7",
    ),
    (
        "file003.zip",
        "zip",
        "754db316d3ad8cea9db51d74406b130a5704ff9d22467d78211b6712fe04c9d9",
    ),
];
const ZIP_FAMILY_LIVE: [&str; 4] = [
    "file004.png",
    "file005.jpg",
    "new_file001.xlsx.dat",
    "new_file002.pptx.dat",
];

fn zip_family_image(dir: &Path) -> String {
    let gz =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/d154_ntfs_zip_family.img.gz");
    let mut bytes = Vec::new();
    GzDecoder::new(fs::File::open(gz).unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    write_image(dir, &bytes)
}

#[test]
fn d154_plain_metadata_recovers_a_deleted_zip_from_its_mft_record() {
    let dir = tempfile::tempdir().unwrap();
    let img = zip_family_image(dir.path());
    let (_, report) = run_image(dir.path(), &img, "base", &["--recover=metadata"]);
    let rows = metadata_rows(&report);
    let (name, kind, hash) = ZIP_FAMILY[3];
    let row = rows
        .iter()
        .find(|r| r["original_name"] == name)
        .unwrap_or_else(|| panic!("{name} not recovered: {rows:#?}"));
    assert_eq!(row["type"], kind);
    assert_eq!(row["sha256"], hash);
    assert_eq!(rows.len(), 1, "{rows:#?}");
}

#[test]
fn d154_history_recovers_every_deleted_office_and_zip_file_by_content() {
    let dir = tempfile::tempdir().unwrap();
    let img = zip_family_image(dir.path());
    let (_, report) = run_image(
        dir.path(),
        &img,
        "all",
        &["--recover=ntfs-history", "--history-sources", "all"],
    );
    let rows = metadata_rows(&report);
    let mut hashes = HashSet::new();
    for row in &rows {
        let name = row["original_name"].as_str().unwrap();
        assert!(
            !ZIP_FAMILY_LIVE.contains(&name),
            "live file {name} reported deleted"
        );
        assert!(
            hashes.insert(row["sha256"].as_str().unwrap()),
            "{name} twice"
        );
    }
    for (name, kind, hash) in ZIP_FAMILY {
        let row = rows
            .iter()
            .find(|r| r["original_name"] == name)
            .unwrap_or_else(|| panic!("{name} not recovered: {rows:#?}"));
        assert_eq!(row["type"], kind, "{name}");
        assert_eq!(row["sha256"], hash, "{name}");
        assert_eq!(row["validity"], "structural", "{name}");
    }
    assert_eq!(rows.len(), ZIP_FAMILY.len());
}

/// D-600 (review 2026-12-22, R6): zeroing the first 512 bytes of `$Bitmap`
/// (LCN 794 in this fixture) used to make detection drop the volume, so
/// `info` failed and `--recover metadata` could not run. The volume is now
/// kept with no cluster counted as free; `info` and every scan mode say so
/// (exit 3), `--mode unallocated` reads none of it, `--mode auto` reads it
/// whole, and the metadata pass still recovers the ZIP with its allocation
/// state unknown.
#[test]
fn d600_untrusted_bitmap_keeps_the_ntfs_volume_with_allocation_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let img = zip_family_image(dir.path());
    let mut bytes = fs::read(&img).unwrap();
    let bitmap = 794 * 4096;
    assert_ne!(bytes[bitmap], 0, "the fixture's $Bitmap moved");
    bytes[bitmap..bitmap + 512].fill(0);
    fs::write(&img, &bytes).unwrap();

    let info = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(["info", &img])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&info.stderr);
    assert_eq!(info.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("VOLUME_ALLOCATION_UNKNOWN"), "{stderr}");
    assert!(stderr.contains("cannot be trusted"), "{stderr}");

    let code_of = |report: &Value| {
        report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "VOLUME_ALLOCATION_UNKNOWN")
    };
    let (out, report) = run_image(dir.path(), &img, "unalloc", &["--mode", "unallocated"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(code_of(&report), "{:#?}", report["warnings"]);
    assert_eq!(
        report["volumes"][0]["fs"], "NTFS",
        "{:#?}",
        report["volumes"]
    );
    assert!(report["files"].as_array().unwrap().is_empty());
    let regions = report["regions"].as_array().unwrap();
    assert!(
        regions
            .iter()
            .all(|r| r["kind"] != "free" && r["scanned"] == false),
        "{regions:#?}"
    );

    let (out, report) = run_image(dir.path(), &img, "auto", &["--recover=metadata"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(code_of(&report), "{:#?}", report["warnings"]);
    let regions = report["regions"].as_array().unwrap();
    assert!(
        regions
            .iter()
            .all(|r| r["scanned"] == true && r["may_contain_allocated"] == true),
        "{regions:#?}"
    );
    let (name, _, hash) = ZIP_FAMILY[3];
    let rows = metadata_rows(&report);
    let row = rows
        .iter()
        .find(|r| r["original_name"] == name)
        .unwrap_or_else(|| panic!("{name} not recovered: {rows:#?}"));
    assert_eq!(row["sha256"], hash);
    assert_eq!(
        row["validity_reason"], "allocation_state_unknown",
        "{row:#}"
    );
}
