//! Command-line contract: exit codes, report schema compatibility, and the
//! guarantee that the source image is never modified.

mod common;

use common::{mixed_raw_image, png_1x1};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lazare")
}

fn image_file(dir: &Path) -> PathBuf {
    let path = dir.join("source.img");
    fs::write(&path, mixed_raw_image()).unwrap();
    path
}

fn run(args: &[&str]) -> Output {
    Command::new(bin()).args(args).output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn successful_raw_scan_returns_zero_and_leaves_the_source_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let before = fs::read(&image).unwrap();
    let out_dir = dir.path().join("out");
    let report_path = dir.path().join("report.json");
    let csv_path = dir.path().join("report.csv");

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--min-size",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
        "--csv-report",
        csv_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert_eq!(fs::read(&image).unwrap(), before, "source image changed");

    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["schema_version"], 2);
    assert_eq!(report["mode"], "raw");
    assert_eq!(
        report["tool"],
        format!("Lazare {}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(report["files"].as_array().unwrap().len(), 3);
    assert!(report["input"]["unchanged"].as_bool().unwrap());
    assert_eq!(report["options"]["align"], "none");
    assert_eq!(report["options"]["validate"], "structure");
    assert_eq!(report["options"]["max_truncated_size"], 16 * 1024 * 1024);
    for file in report["files"].as_array().unwrap() {
        assert!(file["validation"].is_string());
        assert_eq!(file["validity"], "structural");
        assert_eq!(file["validity_reason"], "structure_only");
        assert!(file["tail_trimmed_bytes"].is_number());
        assert!(file["aligned"].is_boolean());
        assert!(file["nested_in"].is_null());
        assert!(file["sha256_output"].is_null());
        assert!(file["checks"].is_array());
        assert!(file["validated_bytes"].is_number());
        assert!(file["lba"].is_number());
        assert!(file["extent_id"].is_number());
        assert!(file["source"].is_string());
        assert!(file["fragments"].is_array());
    }

    let csv = fs::read_to_string(&csv_path).unwrap();
    let header = csv.lines().next().unwrap();
    let legacy =
        "seq,type,offset,size,carved_size,sha256,status,score,width,height,repaired,path,notes";
    assert_eq!(
        header,
        format!(
            "{legacy},validation,validated_bytes,lba,cluster,partition_index,extent_id,allocated,source,fragments,validity,sha256_original,alternatives,signature"
        )
    );
    assert_eq!(csv.lines().count(), 4);
}

#[test]
fn report_schema_one_has_the_v01_shape() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out_dir = dir.path().join("out");
    let report_path = dir.path().join("report.json");

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--min-size",
        "1",
        "--report-schema",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));

    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let mut keys: Vec<_> = report.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "bytes_scanned",
            "duration_ms",
            "files",
            "filesystem",
            "image",
            "image_size",
            "mode",
            "output_dir",
            "started_at_unix",
            "stats",
            "throughput_mib_s",
            "tool",
        ]
    );
    let file = &report["files"][0];
    let mut file_keys: Vec<_> = file.as_object().unwrap().keys().cloned().collect();
    file_keys.sort();
    assert_eq!(
        file_keys,
        vec![
            "carved_size",
            "height",
            "notes",
            "offset",
            "path",
            "repaired",
            "score",
            "seq",
            "sha256",
            "size",
            "status",
            "type",
            "width",
        ]
    );
    // D-576: the schema-2 counters that are written for this scan must be
    // gone (`trimmed_tail` was checked here, a key that no longer exists).
    let stats = report["stats"].as_object().unwrap();
    for key in SCHEMA2_STATS {
        assert!(!stats.contains_key(*key), "schema 1 kept stats.{key}");
    }
}

/// The stats counters schema 1 drops (`strip_v2_fields` in `src/report.rs`).
const SCHEMA2_STATS: &[&str] = &[
    "internal_errors",
    "skipped_verified_only",
    "too_large_truncated",
    "cleanup_failed",
];

/// Top-level keys of the JSON report written for `args`, and its stats keys.
fn report_keys(dir: &Path, name: &str, args: &[&str]) -> (Vec<String>, Vec<String>) {
    let image = image_file(dir);
    let report_path = dir.join(format!("{name}.json"));
    let out_dir = dir.join(name);
    let mut argv = vec![
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--min-size",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
    ];
    argv.extend_from_slice(args);
    let out = run(&argv);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let keys = |v: &serde_json::Value| -> Vec<String> {
        let mut k: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    (keys(&report), keys(&report["stats"]))
}

/// D-576 (the D-301 count): the schema's description of schema 1 names every
/// top-level key that schema 1 drops and the right number of stats counters.
#[test]
fn d576_schema_description_matches_what_schema_one_drops() {
    let schema: serde_json::Value = serde_json::from_slice(
        &fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/report.schema.json")).unwrap(),
    )
    .unwrap();
    let description = schema["description"].as_str().unwrap();
    let dir = tempfile::tempdir().unwrap();
    // D-681: the case options make the scan write case_id and examiner, so
    // the check covers the keys only they produce.
    let case = ["--case-number", "CASE-1", "--examiner", "Examiner"];
    let (v2_keys, v2_stats) = report_keys(dir.path(), "v2", &case);
    let v1_args: Vec<&str> = case
        .iter()
        .copied()
        .chain(["--report-schema", "1"])
        .collect();
    let (v1_keys, v1_stats) = report_keys(dir.path(), "v1", &v1_args);
    for key in ["case_id", "examiner"] {
        assert!(
            v2_keys.iter().any(|k| k == key),
            "schema 2 report has no {key}"
        );
    }
    for key in v2_keys.iter().filter(|k| !v1_keys.contains(k)) {
        assert!(
            description.contains(key.as_str()),
            "the schema description does not say that schema 1 drops {key}"
        );
    }
    // Every dropped counter the scan wrote is one of the listed ones, and the
    // description counts the listed ones (`cleanup_failed` is written only
    // when nonzero, so it is not in this report).
    for key in v2_stats.iter().filter(|k| !v1_stats.contains(k)) {
        assert!(
            SCHEMA2_STATS.contains(&key.as_str()),
            "schema 1 drops stats.{key}, which SCHEMA2_STATS does not list"
        );
    }
    let words = [
        "zero", "one", "two", "three", "four", "five", "six", "seven",
    ];
    let count = format!("{} newer stats counters", words[SCHEMA2_STATS.len()]);
    assert!(
        description.contains(&count),
        "the schema description must say `{count}`"
    );
}

/// D-576: a contained panic reports the candidate's file type, so the schema
/// allows the same types for `internal_errors[].type` as for `files[].type`.
#[test]
fn d576_internal_error_types_match_file_types() {
    let schema: serde_json::Value = serde_json::from_slice(
        &fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/report.schema.json")).unwrap(),
    )
    .unwrap();
    let file_types = &schema["$defs"]["file"]["properties"]["type"]["enum"];
    let error_types = &schema["$defs"]["internal_error"]["properties"]["type"]["enum"];
    assert!(file_types.is_array());
    assert_eq!(error_types, file_types);
}

/// D-168: an image with no filesystem at all is scanned whole, as asked; the
/// run is complete, so it exits 0 with an info note.
#[test]
fn auto_mode_without_a_filesystem_scans_raw_and_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out_dir = dir.path().join("out");
    let report_path = dir.path().join("report.json");

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--quiet",
        "--min-size",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(!stdout(&out).contains("panicked"));
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["mode"], "raw");
    let warnings = report["warnings"].as_array().unwrap();
    let note = warnings
        .iter()
        .find(|w| w["code"] == "NO_FILESYSTEM_FOUND")
        .unwrap_or_else(|| panic!("no NO_FILESYSTEM_FOUND note in {warnings:?}"));
    assert_eq!(note["severity"], "info");
    assert!(warnings.iter().all(|w| w["code"] != "FS_DETECTION_FAILED"));
}

/// D-168: an unsupported filesystem is still scanned raw, but its live files
/// cannot be told apart, so the run stays incomplete (exit 3) and the
/// warning names what was found.
#[test]
fn auto_mode_on_an_unsupported_filesystem_exits_three() {
    let dir = tempfile::tempdir().unwrap();
    let mut data = mixed_raw_image();
    data[1080..1082].copy_from_slice(&0xEF53u16.to_le_bytes());
    let image = dir.path().join("ext.img");
    fs::write(&image, data).unwrap();
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--quiet",
        "--min-size",
        "1",
    ]);
    assert_eq!(out.status.code(), Some(3), "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains("warning[FS_DETECTION_FAILED]"),
        "stderr: {err}"
    );
    assert!(err.contains("ext2/3/4"), "stderr: {err}");
}

#[test]
fn unallocated_mode_without_a_filesystem_is_a_runtime_error() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "unallocated",
        "--quiet",
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("filesystem detection failed"));
}

#[test]
fn non_empty_output_directory_requires_force() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out_dir = dir.path().join("out");
    fs::create_dir(&out_dir).unwrap();
    fs::write(out_dir.join("keep.txt"), b"user data").unwrap();

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("is not empty"));

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--force",
        "--min-size",
        "1",
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(out_dir.join("keep.txt").exists());
}

#[test]
fn usage_errors_exit_two() {
    let out = run(&["scan", "x.img", "-o", "out", "--types", "bogus"]);
    assert_eq!(out.status.code(), Some(2));
    let out = run(&["scan", "x.img", "-o", "out", "--not-a-flag"]);
    assert_eq!(out.status.code(), Some(2));
    let out = run(&["info"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn info_and_signatures_have_stable_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("plain.img");
    fs::write(&image, vec![0u8; 64 * 1024]).unwrap();
    let out = run(&["info", image.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));

    let out = run(&["signatures"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("JPEG"));
    assert!(stdout(&out).contains("PNG"));
    assert!(stdout(&out).contains("PDF"));
}

#[test]
fn emitted_report_matches_the_published_schema() {
    let schema: serde_json::Value = serde_json::from_slice(
        &fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/report.schema.json")).unwrap(),
    )
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let report_path = dir.path().join("report.json");
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--min-size",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();

    let keys = |v: &serde_json::Value| {
        let mut k: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    let schema_props = |path: &str| {
        let mut k: Vec<_> = schema
            .pointer(path)
            .unwrap_or_else(|| panic!("schema pointer missing: {path}"))
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        k.sort();
        k
    };
    // B-06 fields are optional so default reports keep their historical JSON
    // shape.  Validate required fields and reject unknown keys for those defs.
    let assert_schema_keys = |def_path: &str, value: &serde_json::Value, optional: bool| {
        let actual = keys(value);
        let props = schema_props(&format!("{def_path}/properties"));
        if !optional {
            assert_eq!(actual, props);
            return;
        }
        let def = schema.pointer(def_path).unwrap();
        let required: Vec<_> = def
            .pointer("/required")
            .and_then(|v| v.as_array())
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        for key in &required {
            assert!(actual.contains(key), "missing required key {key}");
        }
        for key in &actual {
            assert!(props.contains(key), "unknown key {key}");
        }
    };

    assert_schema_keys("", &report, false);
    assert_schema_keys("/properties/tool_info", &report["tool_info"], false);
    // H-62: four corrupt PNG ends depend on the inflater that stops first, so
    // every schema-2 report names the locked back-end and its versions.
    let lock =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock")).unwrap();
    let lock_version = |package: &str| -> String {
        let needle = format!("name = \"{package}\"");
        for block in lock.split("[[package]]") {
            if block.lines().any(|line| line.trim() == needle) {
                for line in block.lines() {
                    if let Some(value) = line.trim().strip_prefix("version = \"") {
                        return value.trim_end_matches('"').to_string();
                    }
                }
            }
        }
        panic!("{package} missing from Cargo.lock");
    };
    assert_eq!(
        report["tool_info"]["inflate_backend"],
        format!(
            "miniz_oxide {} (flate2 {})",
            lock_version("miniz_oxide"),
            lock_version("flate2")
        )
    );
    assert_schema_keys("/properties/input", &report["input"], false);
    assert!(
        schema
            .pointer("/$defs/file/properties/alternatives")
            .is_some(),
        "schema must describe the additive H-29 alternatives count"
    );
    assert!(
        schema.pointer("/$defs/file/properties/join").is_some()
            && schema
                .pointer("/$defs/file/properties/join_alternatives")
                .is_some()
            && schema.pointer("/$defs/join_evidence").is_some()
            && schema.pointer("/$defs/join_alternative").is_some(),
        "schema must describe the additive H-30 join fields"
    );
    assert_schema_keys("/$defs/options", &report["options"], true);
    // `cleanup_failed` is written only when nonzero (H-45), so stats is checked
    // like the other defs with optional keys (D-150).
    assert_schema_keys("/$defs/stats", &report["stats"], true);
    assert_schema_keys("/$defs/file", &report["files"][0], true);
    for file in report["files"].as_array().unwrap() {
        for check in file["checks"].as_array().unwrap() {
            assert_schema_keys("/$defs/validation_check", check, false);
            assert!(
                check["ok"].is_null() || check["ok"].is_boolean(),
                "check.ok must be true/false/null: {check}"
            );
        }
    }
}

#[test]
fn fragment_recovery_is_opt_in_and_reported_only_when_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let report_path = dir.path().join("bgc-report.json");
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("bgc-out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--min-size",
        "1",
        "--recover=fragments",
        "--fragment-max-gap",
        "4",
        "--fragment-max-candidates",
        "32",
        "--fragment-time-limit",
        "250ms",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    // D-263: `--no-fs` leaves no volume, so the requested recovery did not
    // run and the run is incomplete.
    assert_eq!(out.status.code(), Some(3), "stderr: {}", stderr(&out));
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["options"]["fragment_recovery"], true);
    assert_eq!(report["options"]["max_gap"], 4);
    assert_eq!(report["options"]["max_frag_candidates"], 32);
    assert_eq!(report["options"]["frag_time_limit_ms"], 250);
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "FRAGMENT_RECOVERY_SKIPPED"));
    for file in report["files"].as_array().unwrap() {
        assert!(file.get("fragment_checks").is_none());
        assert!(file.get("confidence").is_none());
        assert_eq!(file["source"], "carve");
    }

    let rejected = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("bad-out").to_str().unwrap(),
        "--fragment-max-gap",
        "4",
    ]);
    assert_eq!(
        rejected.status.code(),
        Some(2),
        "stderr: {}",
        stderr(&rejected)
    );
    assert!(stderr(&rejected).contains("only applies to --recover fragments"));
}

/// A-07 step 2: a default scan reads both volumes and the gap, so nothing is
/// reported as skipped and the run exits 0.
#[test]
fn multi_volume_default_scan_reads_every_volume_and_gap() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("multi.img");
    fs::write(
        &image,
        common::mbr_two_fat32(common::JPEG_1X1, &common::png_1x1()),
    )
    .unwrap();
    let out_dir = dir.path().join("out");
    let report_path = dir.path().join("report.json");

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--quiet",
        "--min-size",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert!(!err.contains("VOLUME_NOT_SCANNED"), "stderr: {err}");
    assert!(!err.contains("GAP_NOT_SCANNED"), "stderr: {err}");

    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["mode"], "unallocated");
    assert_eq!(report["options"]["partition"], "all");
    assert_eq!(report["options"]["include_gaps"], true);

    let volumes = report["volumes"].as_array().unwrap();
    assert_eq!(volumes.len(), 2, "both volumes must be listed");
    assert!(volumes.iter().all(|v| v["scanned"] == true));

    let regions = report["regions"].as_array().unwrap();
    let gap = regions
        .iter()
        .find(|r| r["kind"] == "gap")
        .expect("the 1 MiB gap must appear in regions[]");
    assert_eq!(gap["scanned"], true);
    assert_eq!(gap["len"], 1024 * 1024);

    // Both the JPEG and the PNG volume were carved into their own directory.
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "files: {files:#?}");
    let paths: Vec<&str> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert!(paths.iter().any(|p| p.starts_with("part1/")), "{paths:?}");
    assert!(paths.iter().any(|p| p.starts_with("part2/")), "{paths:?}");
}

/// A-07 step 2: `--partition largest --no-gaps` restores the historical
/// single-volume run, including its coded warnings and exit 3.
#[test]
fn legacy_default_can_be_restored_with_largest_and_no_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("multi.img");
    fs::write(
        &image,
        common::mbr_two_fat32(common::JPEG_1X1, &common::png_1x1()),
    )
    .unwrap();
    let report_path = dir.path().join("report.json");

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--partition",
        "largest",
        "--no-gaps",
        "--quiet",
        "--min-size",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3), "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("VOLUME_NOT_SCANNED"), "stderr: {err}");
    assert!(err.contains("GAP_NOT_SCANNED"), "stderr: {err}");

    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["options"]["partition"], "largest");
    assert_eq!(report["options"]["include_gaps"], false);
    let volumes = report["volumes"].as_array().unwrap();
    assert_eq!(volumes[0]["scanned"], true);
    assert_eq!(volumes[1]["scanned"], false);
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "files: {files:#?}");
}

/// A-07: with `--no-gaps`, `--partition all` scans every volume into its own
/// `part<N>/` sub-directory but still leaves the gap unread (exit 3).
#[test]
fn partition_all_writes_each_volume_into_its_own_subdirectory() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("multi.img");
    fs::write(
        &image,
        common::mbr_two_fat32(common::JPEG_1X1, &common::png_1x1()),
    )
    .unwrap();
    let out_dir = dir.path().join("out");
    let report_path = dir.path().join("report.json");

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--partition",
        "all",
        "--no-gaps",
        "--quiet",
        "--min-size",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3), "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("GAP_NOT_SCANNED"), "stderr: {err}");
    assert!(!err.contains("VOLUME_NOT_SCANNED"), "stderr: {err}");

    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let volumes = report["volumes"].as_array().unwrap();
    assert_eq!(volumes.len(), 2);
    assert_eq!(volumes[0]["scanned"], true);
    assert_eq!(volumes[1]["scanned"], true);

    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "files: {files:#?}");
    let paths: Vec<&str> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert!(paths.iter().any(|p| p.starts_with("part1/")), "{paths:?}");
    assert!(paths.iter().any(|p| p.starts_with("part2/")), "{paths:?}");
    for p in &paths {
        assert!(out_dir.join(p).exists(), "missing output {p}");
    }
    assert_eq!(report["options"]["partition"], "all");
    assert_eq!(report["options"]["include_gaps"], false);
}

/// A-07: `--include-gaps` stays accepted after step 2 (gaps are on by default)
/// and still finishes with exit 0 and an honest `regions[]`. Since D-157 the
/// old name is dropped with a deprecation notice.
#[test]
fn include_gaps_finishes_with_exit_zero() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("multi.img");
    fs::write(
        &image,
        common::mbr_two_fat32(common::JPEG_1X1, &common::png_1x1()),
    )
    .unwrap();
    let report_path = dir.path().join("report.json");

    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--partition",
        "all",
        "--include-gaps",
        "--quiet",
        "--min-size",
        "1",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert!(!err.contains("GAP_NOT_SCANNED"), "stderr: {err}");
    assert!(!err.contains("VOLUME_NOT_SCANNED"), "stderr: {err}");
    assert!(
        err.contains("--include-gaps is the default and no longer an option"),
        "stderr: {err}"
    );

    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let regions = report["regions"].as_array().unwrap();
    // Gaps and both volumes' free space are read now; the allocated clusters
    // stay unread by design (that is what `auto`/`unallocated` means).
    assert!(
        regions
            .iter()
            .any(|r| r["kind"] == "gap" && r["scanned"] == true),
        "regions: {regions:#?}"
    );
    assert!(
        regions
            .iter()
            .any(|r| r["kind"] == "free" && r["scanned"] == true),
        "regions: {regions:#?}"
    );
    assert!(
        regions
            .iter()
            .any(|r| r["kind"] == "allocated" && r["scanned"] == false),
        "regions: {regions:#?}"
    );
    assert_eq!(report["options"]["include_gaps"], true);
}

#[test]
fn verbose_prints_each_carved_file_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--verbose",
        "--min-size",
        "1",
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let verbose_stderr = stderr(&out);
    let lines: Vec<_> = verbose_stderr
        .lines()
        .filter(|line| line.starts_with("[+] "))
        .collect();
    assert_eq!(lines.len(), 3, "verbose lines: {lines:#?}");
}

/// D-799: without `--min-size` a complete file is written whatever its size
/// and only a truncated one has to reach 256 bytes. A size that is given holds
/// for both.
#[test]
fn d799_the_default_size_floor_is_for_truncated_files_only() {
    let png = png_1x1();
    let (whole, cut) = (png.len(), png.len() - 12);
    let mut bytes = vec![0u8; 4096];
    bytes.extend_from_slice(&png);
    bytes.resize(8192, 0);
    bytes.extend_from_slice(&png[..cut]);
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("small.img");
    fs::write(&image, bytes).unwrap();
    let between = (cut + 1).to_string();
    let cases: [(&[&str], &[u64], [u64; 2]); 4] = [
        (&[], &[4096], [256, 0]),
        (&["--min-size", "1"], &[4096, 8192], [1, 1]),
        (&["--min-size", &between], &[4096], [cut as u64 + 1; 2]),
        (&["--min-size", "256"], &[], [256, 256]),
    ];
    assert!(whole < 256);
    for (extra, offsets, floors) in cases {
        let name = extra.join("");
        let report_path = dir.path().join(format!("{name}.json"));
        let out_dir = dir.path().join(format!("out{name}"));
        let mut args = vec!["scan", image.to_str().unwrap(), "--mode", "raw", "--no-fs"];
        args.extend(["--quiet", "-o", out_dir.to_str().unwrap()]);
        args.extend(["--json-report", report_path.to_str().unwrap()]);
        args.extend(extra);
        let out = run(&args);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
        let files = report["files"].as_array().unwrap();
        let written: Vec<u64> = files
            .iter()
            .map(|f| f["offset"].as_u64().unwrap())
            .collect();
        assert_eq!(written, offsets, "{extra:?}: {report:#}");
        assert_eq!(report["stats"]["below_min_size"], 2 - offsets.len());
        let options = &report["options"];
        assert_eq!(options["min_size"], floors[0]);
        assert_eq!(options["min_complete_size"], floors[1]);
    }
}

#[test]
fn verified_only_withholds_structural_results() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let report_path = dir.path().join("verified-only.json");
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--min-size",
        "1",
        "--verified-only",
        "--json-report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    assert_eq!(report["files"].as_array().unwrap().len(), 0);
    assert_eq!(report["stats"]["skipped_verified_only"], 3);
    assert_eq!(report["options"]["verified_only"], true);
}

/// D-135 (review bug 2): a session, report or log path that names the input
/// image is refused before anything is written, so the evidence survives.
#[test]
fn a_scan_refuses_to_write_any_file_over_its_input_image() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let before = fs::read(&image).unwrap();
    let image_arg = image.to_str().unwrap();
    // The same file under another spelling must be caught too.
    let dotted = dir.path().join(".").join("source.img");

    for flag in [
        "--save-session",
        "--json-report",
        "--csv-report",
        "--html-report",
        "--log-file",
    ] {
        for target in [image_arg, dotted.to_str().unwrap()] {
            let out_dir = dir
                .path()
                .join(format!("out{}", flag.trim_start_matches('-')));
            let out = run(&[
                "scan",
                image_arg,
                "-o",
                out_dir.to_str().unwrap(),
                "--mode",
                "raw",
                "--no-fs",
                "--quiet",
                flag,
                target,
            ]);
            assert_ne!(out.status.code(), Some(0), "{flag} {target} was accepted");
            assert!(
                stderr(&out).contains("would overwrite the input image"),
                "{flag}: {}",
                stderr(&out)
            );
            assert_eq!(
                fs::read(&image).unwrap(),
                before,
                "{flag} changed the image"
            );
        }
    }
}

/// D-135 (review bug 2): two outputs that name the same file are refused,
/// since the later writer would silently replace the earlier one.
#[test]
fn a_scan_refuses_two_outputs_that_name_the_same_file() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let shared = dir.path().join("report.out");
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--json-report",
        shared.to_str().unwrap(),
        "--csv-report",
        shared.to_str().unwrap(),
    ]);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("--json-report and --csv-report name the same file"),
        "{}",
        stderr(&out)
    );
    assert!(!shared.exists(), "a report was written before the refusal");
}

/// D-135 (review bug 2): a hard link to the image is the same file even
/// though its name differs.
#[cfg(unix)]
#[test]
fn a_scan_refuses_a_report_that_is_a_hard_link_to_the_image() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let before = fs::read(&image).unwrap();
    let link = dir.path().join("looks-harmless.json");
    fs::hard_link(&image, &link).unwrap();
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--json-report",
        link.to_str().unwrap(),
    ]);
    assert_ne!(out.status.code(), Some(0));
    assert_eq!(fs::read(&image).unwrap(), before);
}

/// D-143 (LZ-06/LZ-07): both reports are published by a rename that replaces
/// whatever is at the report path. A symlink there is replaced, not followed,
/// and an existing report is overwritten in one step.
#[cfg(unix)]
#[test]
fn d143_reports_replace_a_symlink_and_an_old_report() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let victim = dir.path().join("victim.txt");
    fs::write(&victim, b"keep me").unwrap();
    let csv_path = dir.path().join("report.csv");
    std::os::unix::fs::symlink(&victim, &csv_path).unwrap();
    let json_path = dir.path().join("report.json");
    fs::write(&json_path, b"old report").unwrap();
    let out_dir = dir.path().join("out");
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--json-report",
        json_path.to_str().unwrap(),
        "--csv-report",
        csv_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert_eq!(
        fs::read(&victim).unwrap(),
        b"keep me",
        "CSV followed a symlink"
    );
    assert!(fs::symlink_metadata(&csv_path)
        .unwrap()
        .file_type()
        .is_file());
    assert!(fs::read_to_string(&csv_path)
        .unwrap()
        .starts_with("seq,type,"));
    let report: serde_json::Value = serde_json::from_slice(&fs::read(&json_path).unwrap()).unwrap();
    assert_eq!(report["schema_version"], 2);
    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
}

/// D-293: a report named like the next segment of a split image is refused
/// before anything is written, so the next open does not read it as evidence.
#[test]
fn d293_report_named_as_the_next_segment_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let image = mixed_raw_image();
    let half = image.len() / 2;
    fs::write(dir.path().join("t.001"), &image[..half]).unwrap();
    fs::write(dir.path().join("t.002"), &image[half..]).unwrap();
    let first = dir.path().join("t.001");
    let report = dir.path().join("t.003");
    let out = run(&[
        "scan",
        first.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--json-report",
        report.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("segment"), "{}", stderr(&out));
    assert!(!report.exists());
}

/// D-644: when a report is refused as the next segment before the log is
/// examined, the log named as a segment too is still not created.
#[test]
fn d644_a_log_named_as_a_segment_is_not_created_when_a_report_is_refused_first() {
    let dir = tempfile::tempdir().unwrap();
    let image = mixed_raw_image();
    let half = image.len() / 2;
    fs::write(dir.path().join("t.001"), &image[..half]).unwrap();
    fs::write(dir.path().join("t.002"), &image[half..]).unwrap();
    let first = dir.path().join("t.001");
    let report = dir.path().join("t.003");
    let log = dir.path().join("t.000");
    let out = run(&[
        "scan",
        first.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--json-report",
        report.to_str().unwrap(),
        "--log-file",
        log.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("--json-report"), "{}", stderr(&out));
    assert!(!report.exists());
    assert!(!log.exists(), "the log became a segment of the image");
}

/// D-527: `image`'s image, map and log and `info`'s log are held to the same
/// rule: none may become the next segment of the source set.
#[test]
fn d527_image_and_info_outputs_named_as_the_next_segment_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let image = mixed_raw_image();
    let half = image.len() / 2;
    fs::write(dir.path().join("t.001"), &image[..half]).unwrap();
    fs::write(dir.path().join("t.002"), &image[half..]).unwrap();
    let first = dir.path().join("t.001");
    let next = dir.path().join("t.003");
    let elsewhere = dir.path().join("copy.raw");
    for args in [
        vec![
            "image",
            first.to_str().unwrap(),
            "-o",
            next.to_str().unwrap(),
        ],
        vec![
            "image",
            first.to_str().unwrap(),
            "-o",
            elsewhere.to_str().unwrap(),
            "--map",
            next.to_str().unwrap(),
        ],
        vec![
            "image",
            first.to_str().unwrap(),
            "--hash-only",
            "--log-file",
            next.to_str().unwrap(),
        ],
        vec![
            "info",
            first.to_str().unwrap(),
            "--log-file",
            next.to_str().unwrap(),
        ],
    ] {
        let out = run(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("segment"),
            "{args:?}: {}",
            stderr(&out)
        );
        assert!(!next.exists(), "{args:?}");
        assert!(!elsewhere.exists(), "{args:?}");
    }
}

/// D-296: two report paths that differ only by `..` through a directory that
/// does not exist yet are the same file.
#[test]
fn d296_equivalent_paths_through_a_missing_directory_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let json = dir.path().join("sf").join("..").join("sf").join("r.json");
    let csv = dir.path().join("sf").join("r.json");
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--json-report",
        json.to_str().unwrap(),
        "--csv-report",
        csv.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("same file"), "{}", stderr(&out));
}

/// D-298: `--no-fs` with a mode that needs a filesystem is a usage error,
/// exit 2, found before the image is opened.
#[test]
fn d298_no_fs_with_unallocated_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(&[
        "scan",
        dir.path().join("missing.img").to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--no-fs",
        "--mode",
        "unallocated",
    ]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("--no-fs"), "{}", stderr(&out));
}

/// D-648: a FIFO named as the image or as `--log-file` is refused at once
/// instead of blocking the open until something writes to (or reads) it;
/// a character device such as `/dev/null` is still a valid log.
#[cfg(unix)]
#[test]
fn d648_a_fifo_image_or_log_is_refused_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let fifo = dir.path().join("pipe");
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let limit = std::time::Duration::from_secs(60);
    let fifo_arg = fifo.to_str().unwrap();
    let (code, _, err) = common::lazare_within(dir.path(), &["info", fifo_arg], limit);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("FIFO"), "{err}");
    let (code, _, err) = common::lazare_within(
        dir.path(),
        &["scan", fifo_arg, "-o", "o1", "--no-fs", "--mode", "raw"],
        limit,
    );
    assert_ne!(code, 0, "{err}");
    assert!(err.contains("FIFO"), "{err}");
    let image_arg = image.to_str().unwrap();
    let (code, _, err) = common::lazare_within(
        dir.path(),
        &[
            "scan",
            image_arg,
            "-o",
            "o2",
            "--no-fs",
            "--mode",
            "raw",
            "--log-file",
            fifo_arg,
        ],
        limit,
    );
    assert_ne!(code, 0, "{err}");
    assert!(err.contains("FIFO"), "{err}");
    let (code, _, err) = common::lazare_within(
        dir.path(),
        &[
            "scan",
            image_arg,
            "-o",
            "o3",
            "--no-fs",
            "--mode",
            "raw",
            "--log-file",
            "/dev/null",
        ],
        limit,
    );
    assert_eq!(code, 0, "{err}");
}

/// D-649: a `--log-file` that can no longer be written is said once on the
/// terminal and the run exits with an error instead of 0 with an empty log.
#[cfg(target_os = "linux")]
#[test]
fn d649_a_log_that_cannot_be_written_is_reported_and_fails_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.path().join("out").to_str().unwrap(),
        "--no-fs",
        "--mode",
        "raw",
        "--log-file",
        "/dev/full",
    ]);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert_eq!(
        err.matches("the log file can no longer be written").count(),
        1,
        "{err}"
    );
}

/// D-650: a report named like a carved file in the output directory (or as
/// its manifest) is refused before the scan, instead of replacing the
/// carved file after it; another name inside the output directory is fine.
#[test]
fn d650_a_report_cannot_replace_a_carved_file() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out_dir = dir.path().join("col");
    let scan = |extra: &[&str]| {
        let mut list = vec![
            "scan",
            image.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            "--no-fs",
            "--mode",
            "raw",
        ];
        list.extend_from_slice(extra);
        run(&list)
    };
    let first = scan(&["--json-report", dir.path().join("r.json").to_str().unwrap()]);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("r.json")).unwrap()).unwrap();
    let carved = report["files"][0]["path"].as_str().unwrap().to_string();
    let carved_path = out_dir.join(&carved);
    let before = fs::read(&carved_path).unwrap();
    fs::remove_dir_all(&out_dir).unwrap();
    for flag in [
        "--json-report",
        "--csv-report",
        "--html-report",
        "--log-file",
    ] {
        let out = scan(&[flag, carved_path.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(1), "{flag}: {}", stderr(&out));
        assert!(stderr(&out).contains("carved file"), "{}", stderr(&out));
        assert!(!carved_path.exists(), "{flag}: the scan ran");
    }
    let manifest = out_dir.join("SHA256SUMS");
    let out = scan(&["--manifest", "--json-report", manifest.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("manifest"), "{}", stderr(&out));
    let inside = out_dir.join("report.json");
    let out = scan(&["--json-report", inside.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(fs::read(&carved_path).unwrap(), before);
}

/// D-651: `--no-fs` with `--offset` or `--partition` is a usage error
/// instead of scanning the whole image and ignoring the volume choice.
#[test]
fn d651_no_fs_conflicts_with_a_volume_choice() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out_dir = dir.path().join("out");
    for extra in [["--offset", "4"], ["--partition", "1"]] {
        let mut list = vec![
            "scan",
            image.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            "--no-fs",
        ];
        list.extend_from_slice(&extra);
        let out = run(&list);
        assert_eq!(out.status.code(), Some(2), "{extra:?}: {}", stderr(&out));
        assert!(stderr(&out).contains(extra[0]), "{}", stderr(&out));
        assert!(!out_dir.exists());
    }
}

/// D-652: `--threads` above 1024 is a usage error instead of an attempt to
/// start that many threads.
#[test]
fn d652_threads_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out_dir = dir.path().join("out");
    for n in ["1025", "1000000"] {
        let out = run(&[
            "scan",
            image.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            "--threads",
            n,
        ]);
        assert_eq!(out.status.code(), Some(2), "{n}: {}", stderr(&out));
        assert!(stderr(&out).contains("1024"), "{}", stderr(&out));
    }
    let out = run(&[
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--threads",
        "2",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

/// D-653: `--mode auto`'s help says what it scans when a volume is found
/// (its free space), not "all regions".
#[test]
fn d653_mode_auto_help_matches_what_it_scans() {
    let out = run(&["scan", "--help"]);
    let text = stdout(&out);
    assert!(
        text.contains("free space of the detected volumes, or the whole image if none is found"),
        "{text}"
    );
    assert!(!text.contains("scan all regions"), "{text}");
}

/// D-844: `--version` names the commit the binary was built from, as the
/// reports do, unless the build did not know it.
#[test]
fn d844_version_names_the_commit() {
    let out = std::process::Command::new(bin())
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    let line = String::from_utf8(out.stdout).unwrap();
    let commit = env!("LAZARE_GIT_COMMIT");
    let want = if commit == "unknown" {
        format!("lazare {}\n", env!("CARGO_PKG_VERSION"))
    } else {
        format!("lazare {} ({commit})\n", env!("CARGO_PKG_VERSION"))
    };
    assert_eq!(line, want);
}
