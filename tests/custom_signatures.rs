//! D-410..D-413: user-defined signatures (`scan --signatures FILE`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lazare")
}

fn run(args: &[&str]) -> Output {
    Command::new(bin()).args(args).output().unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

const MIB: usize = 1 << 20;

/// A zero image with custom files at known offsets; zeroes hold no built-in
/// header, so every carve comes from the custom pass.
fn image() -> Vec<u8> {
    let mut img = vec![0u8; 3 * MIB];
    let mut put = |at: usize, bytes: &[u8]| img[at..at + bytes.len()].copy_from_slice(bytes);
    // `lztest` with its footer: header across the first 1 MiB window edge.
    put(MIB - 3, b"LZTEST\x01\x02");
    put(MIB - 3 + 4000, b"ENDLZ");
    // `lztest` without a footer: cut at its max-size (8 KiB).
    put(2 * MIB, b"LZTEST\x09\x09");
    // `magc`, header 16 bytes into the file, no footer: cut at 4 KiB.
    put(2 * MIB + 100_016, b"MAGC");
    // `needs-end` with no footer anywhere: dropped.
    put(2 * MIB + 300_000, b"NEEDEND!");
    img
}

const SIGNATURES: &str = r#"
# A test definition file.
[[signature]]
name = "lztest"
extension = "lzt"
description = "Test container"
header = "4C 5A 54 45 53 54 ?? ??"
footer = "45 4E 44 4C 5A"
max-size = "8K"

[[signature]]
name = "magc"
extension = "mgc"
header = "4D414743"
header-offset = 16
max-size = 4096

[[signature]]
name = "needs-end"
extension = "bin"
header = "4E45454445 4E 44 21"
footer = "FFEEDDCC"
require-footer = true
max-size = "1M"
"#;

struct Case {
    _dir: tempfile::TempDir,
    image: std::path::PathBuf,
    sigs: std::path::PathBuf,
    out: std::path::PathBuf,
    report: std::path::PathBuf,
    root: std::path::PathBuf,
}

fn case(signatures: &str) -> Case {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let image = root.join("disk.img");
    fs::write(&image, image_bytes()).unwrap();
    let sigs = root.join("sigs.toml");
    fs::write(&sigs, signatures).unwrap();
    Case {
        image,
        sigs,
        out: root.join("out"),
        report: root.join("report.json"),
        root,
        _dir: dir,
    }
}

fn image_bytes() -> Vec<u8> {
    image()
}

fn scan(case: &Case, extra: &[&str]) -> Output {
    let mut args = vec![
        "scan",
        case.image.to_str().unwrap(),
        "-o",
        case.out.to_str().unwrap(),
        "--no-fs",
        "--quiet",
        "--signatures",
        case.sigs.to_str().unwrap(),
        "--json-report",
        case.report.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    run(&args)
}

fn report(case: &Case) -> serde_json::Value {
    serde_json::from_slice(&fs::read(&case.report).unwrap()).unwrap()
}

#[test]
fn d411_custom_carves_follow_their_definitions() {
    let case = case(SIGNATURES);
    let csv = case.root.join("r.csv");
    let out = scan(
        &case,
        &["--manifest", "--csv-report", csv.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let report = report(&case);
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 3, "{files:#?}");
    let img = image();
    let expect = [
        (
            MIB - 3,
            4005,
            "lztest",
            "lzt",
            "structural",
            "custom_footer_found",
            "complete",
        ),
        (
            2 * MIB,
            8192,
            "lztest",
            "lzt",
            "partial",
            "custom_footer_not_found",
            "truncated",
        ),
        (
            2 * MIB + 100_000,
            4096,
            "magc",
            "mgc",
            "partial",
            "custom_no_footer",
            "truncated",
        ),
    ];
    for (file, (offset, size, name, ext, validity, reason, status)) in files.iter().zip(expect) {
        assert_eq!(file["type"], "custom");
        assert_eq!(file["signature"], name);
        assert_eq!(file["offset"], offset as u64);
        assert_eq!(file["size"], size as u64);
        assert_eq!(file["validity"], validity);
        assert_eq!(file["validity_reason"], reason);
        assert_eq!(file["status"], status);
        assert_eq!(file["validation"], "unverified");
        let path = file["path"].as_str().unwrap();
        assert!(path.starts_with(&format!("{:05}_{name}_", file["seq"].as_u64().unwrap())));
        assert!(path.ends_with(&format!(".{ext}")), "{path}");
        let written = fs::read(case.out.join(path)).unwrap();
        assert_eq!(written, img[offset..offset + size], "{path}");
        let digest = sha256(&written);
        assert_eq!(file["sha256"], digest);
    }
    assert_eq!(report["stats"]["rejected"], 1, "needs-end has no footer");
    let options = &report["options"]["custom_signatures"];
    assert_eq!(options["file"], case.sigs.to_str().unwrap());
    assert_eq!(options["sha256"], sha256(SIGNATURES.as_bytes()));
    assert_eq!(
        options["definitions"][0]["header"],
        "4C 5A 54 45 53 54 ?? ??"
    );
    assert_eq!(options["definitions"][1]["header_offset"], 16);
    let manifest = fs::read_to_string(case.out.join("SHA256SUMS")).unwrap();
    assert_eq!(manifest.lines().filter(|l| !l.starts_with('#')).count(), 3);
    let verify = run(&[
        "verify",
        case.out.to_str().unwrap(),
        "--report",
        case.report.to_str().unwrap(),
        "--strict",
    ]);
    assert_eq!(
        verify.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&verify.stdout)
    );
    let csv = fs::read_to_string(&csv).unwrap();
    assert!(csv.lines().next().unwrap().ends_with(",signature"));
    assert!(csv.lines().nth(3).unwrap().ends_with(",magc"), "{csv}");
}

#[test]
fn d412_custom_fields_are_in_the_published_schema() {
    let schema: serde_json::Value = serde_json::from_slice(
        &fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/report.schema.json")).unwrap(),
    )
    .unwrap();
    let case = case(SIGNATURES);
    let out = scan(&case, &[]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let report = report(&case);
    let file_props = schema.pointer("/$defs/file/properties").unwrap();
    for file in report["files"].as_array().unwrap() {
        for key in file.as_object().unwrap().keys() {
            assert!(file_props.get(key).is_some(), "schema lacks files[].{key}");
        }
    }
    let types = file_props["type"]["enum"].as_array().unwrap();
    assert!(types.iter().any(|t| t == "custom"));
    let custom = schema
        .pointer("/$defs/options/properties/custom_signatures/properties")
        .unwrap();
    for key in report["options"]["custom_signatures"]
        .as_object()
        .unwrap()
        .keys()
    {
        assert!(
            custom.get(key).is_some(),
            "schema lacks custom_signatures.{key}"
        );
    }
}

#[test]
fn d410_a_bad_signature_file_is_a_usage_error_naming_the_line() {
    let case = case("[[signature]]\nname = \"x1\"\nextension = \"bin\"\nheader = \"ZZ\"\n");
    let out = scan(&case, &[]);
    assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("line 4"), "{err}");
    assert!(!case.out.exists(), "nothing is written for a usage error");

    let list = run(&["signatures", "--signatures", case.sigs.to_str().unwrap()]);
    assert_eq!(list.status.code(), Some(2));
    assert!(stderr(&list).contains("line 4"));
}

#[test]
fn d413_signatures_lists_a_checked_file() {
    let case = case(SIGNATURES);
    let out = run(&["signatures", "--signatures", case.sigs.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("JPEG"),
        "the built-in table still comes first"
    );
    assert!(
        text.contains("lztest") && text.contains("@16 4D 41 47 43"),
        "{text}"
    );
    assert!(text.contains("required"), "{text}");
}

#[test]
fn d411_verified_only_skips_the_custom_pass_and_is_incomplete() {
    let case = case(SIGNATURES);
    let out = scan(&case, &["--verified-only"]);
    assert_eq!(out.status.code(), Some(3), "stderr: {}", stderr(&out));
    let report = report(&case);
    assert_eq!(report["files"].as_array().unwrap().len(), 0);
    let codes: Vec<&str> = report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"CUSTOM_SIGNATURES_SKIPPED"), "{codes:?}");
}

#[test]
fn d411_the_candidate_limit_covers_custom_headers() {
    let case = case(SIGNATURES);
    let out = scan(&case, &["--max-candidates", "1"]);
    assert_eq!(out.status.code(), Some(3), "stderr: {}", stderr(&out));
    let report = report(&case);
    assert_eq!(report["files"].as_array().unwrap().len(), 1);
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "CANDIDATE_LIMIT"));
}

#[test]
fn d410_signatures_need_report_schema_2() {
    let case = case(SIGNATURES);
    let out = scan(&case, &["--report-schema", "1"]);
    assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr(&out));
    assert!(stderr(&out).contains("schema 2"));
}

#[test]
fn d410_the_config_file_takes_signatures() {
    let case = case(SIGNATURES);
    let config = case.root.join("lazare.toml");
    fs::write(
        &config,
        format!("[scan]\nsignatures = {:?}\n", case.sigs.to_str().unwrap()),
    )
    .unwrap();
    let out = run(&[
        "scan",
        "--config",
        config.to_str().unwrap(),
        case.image.to_str().unwrap(),
        "-o",
        case.out.to_str().unwrap(),
        "--no-fs",
        "--quiet",
        "--json-report",
        case.report.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert_eq!(report(&case)["files"].as_array().unwrap().len(), 3);
}

fn sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
