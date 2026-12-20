//! D-142: PPTX, plain ZIP, MP4 and RAR carving and validation, end to end
//! through the CLI. Fixtures come from python-pptx, Python's zipfile, ffmpeg
//! and a byte-level RAR writer; `tests/fixtures/make_d142.py` documents how
//! they were made.

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

/// Fixture, type, and the validity a `--validate decode` scan must report.
const FIXTURES: [(&str, &str, &str); 8] = [
    ("d142_pptx.pptx", "pptx", "verified"),
    ("d142_deflate.zip", "zip", "verified"),
    ("d142_bzip2.zip", "zip", "structural"),
    ("d142_h264.mp4", "mp4", "structural"),
    ("d142_h265.mp4", "mp4", "structural"),
    ("d142_rar4.rar", "rar", "verified"),
    ("d142_rar5.rar", "rar", "verified"),
    ("d142_rar5_packed.rar", "rar", "structural"),
];

fn fixture(name: &str) -> Vec<u8> {
    fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// Deterministic non-zero filler, so nothing in the gaps looks like padding.
fn filler(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_761).max(1);
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

/// Lay payloads out on 4 KiB boundaries with filler between them.
fn image(payloads: &[Vec<u8>]) -> Vec<u8> {
    let mut out = filler(8192, 1);
    for (i, payload) in payloads.iter().enumerate() {
        out.extend_from_slice(payload);
        let pad = (4096 - out.len() % 4096) % 4096 + 4096;
        out.extend_from_slice(&filler(pad, i as u32 + 2));
    }
    out
}

fn scan(image_bytes: &[u8], extra: &[&str]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("image.raw");
    fs::write(&image_path, image_bytes).unwrap();
    let out = dir.path().join("out");
    let report = dir.path().join("report.json");
    let mut args = vec![
        "scan",
        image_path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--quiet",
        "--json-report",
        report.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    let proc = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(&args)
        .output()
        .unwrap();
    assert_eq!(
        proc.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&proc.stderr)
    );
    let mut report: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    if let Some(files) = report["files"].as_array_mut() {
        for file in files {
            let path = out.join(file["path"].as_str().unwrap());
            let bytes = fs::read(path).unwrap();
            file["_bytes_sha256"] = Value::String(lazare::util::sha256_hex(&bytes));
        }
    }
    report
}

fn files(report: &Value) -> &Vec<Value> {
    report["files"].as_array().unwrap()
}

#[test]
fn d142_complete_files_are_byte_identical_with_honest_validity() {
    let payloads: Vec<Vec<u8>> = FIXTURES.iter().map(|(name, ..)| fixture(name)).collect();
    let report = scan(
        &image(&payloads),
        &["--types", "pptx,zip,mp4,rar", "--validate", "decode"],
    );
    let found = files(&report);
    assert_eq!(found.len(), FIXTURES.len(), "report: {report:#}");
    for ((name, kind, validity), payload) in FIXTURES.iter().zip(&payloads) {
        let hash = lazare::util::sha256_hex(payload);
        let file = found
            .iter()
            .find(|f| f["sha256"] == hash.as_str())
            .unwrap_or_else(|| panic!("{name} not carved intact: {report:#}"));
        assert_eq!(file["type"], *kind, "{name}");
        assert_eq!(file["validity"], *validity, "{name}: {file:#}");
        assert_eq!(file["_bytes_sha256"], hash.as_str(), "{name}");
        assert_eq!(file["status"], "complete", "{name}");
        assert!(
            file["path"]
                .as_str()
                .unwrap()
                .ends_with(&format!(".{kind}")),
            "{name}: {file:#}"
        );
    }
}

#[test]
fn d142_mp4_reports_its_tracks_and_never_claims_decoded_frames() {
    let report = scan(
        &image(&[fixture("d142_h264.mp4")]),
        &["--types", "mp4", "--validate", "decode"],
    );
    let found = files(&report);
    assert_eq!(found.len(), 1, "report: {report:#}");
    let notes = found[0]["notes"].to_string();
    assert!(notes.contains("vide avc1 160x120"), "{notes}");
    assert!(notes.contains("NAL units"), "{notes}");
    assert!(notes.contains("frames not decoded"), "{notes}");
}

#[test]
fn d142_plain_zip_never_takes_an_office_package() {
    // A default scan carves each OOXML package once, under its own type, and
    // the generic ZIP type leaves it alone even when it is the only type.
    let payloads = vec![
        fixture("d137_pydocx.docx"),
        fixture("d142_pptx.pptx"),
        fixture("d142_deflate.zip"),
    ];
    let report = scan(&image(&payloads), &[]);
    let mut kinds: Vec<String> = files(&report)
        .iter()
        .map(|f| f["type"].as_str().unwrap().to_string())
        .collect();
    kinds.sort();
    assert_eq!(kinds, ["docx", "pptx", "zip"], "report: {report:#}");

    let report = scan(&image(&payloads[..2]), &["--types", "zip"]);
    assert!(files(&report).is_empty(), "report: {report:#}");
}

#[test]
fn d142_truncated_files_are_partial() {
    for (name, kind) in [
        ("d142_h265.mp4", "mp4"),
        ("d142_rar4.rar", "rar"),
        ("d142_rar5.rar", "rar"),
    ] {
        let original = fixture(name);
        let cut = original.len() * 3 / 4;
        let report = scan(
            &image(&[original[..cut].to_vec()]),
            &["--types", kind, "--validate", "decode"],
        );
        let found = files(&report);
        assert_eq!(found.len(), 1, "{name}: {report:#}");
        assert_eq!(found[0]["validity"], "partial", "{name}: {:#}", found[0]);
        assert_eq!(found[0]["status"], "truncated", "{name}: {:#}", found[0]);
    }
}

#[test]
fn d142_damaged_stored_rar_data_is_suspect() {
    for name in ["d142_rar4.rar", "d142_rar5.rar"] {
        let mut damaged = fixture(name);
        // The middle of the archive is file data, not a header.
        let at = damaged.len() / 2;
        damaged[at] ^= 0x40;
        let report = scan(
            &image(&[damaged]),
            &["--types", "rar", "--validate", "decode"],
        );
        let found = files(&report);
        assert_eq!(found.len(), 1, "{name}: {report:#}");
        assert_eq!(found[0]["validity"], "suspect", "{name}: {:#}", found[0]);
    }
}

#[test]
fn d142_damaged_mp4_sample_table_is_suspect() {
    let mut damaged = fixture("d142_h265.mp4");
    // Point the first chunk offset outside the media data.
    let stco = damaged
        .windows(4)
        .position(|w| w == b"stco")
        .expect("fixture has an stco box");
    let first = stco + 12;
    damaged[first..first + 4].copy_from_slice(&0x00ff_ff00u32.to_be_bytes());
    let report = scan(
        &image(&[damaged]),
        &["--types", "mp4", "--validate", "decode"],
    );
    let found = files(&report);
    assert_eq!(found.len(), 1, "report: {report:#}");
    assert_eq!(found[0]["validity"], "suspect", "{:#}", found[0]);
}

#[test]
fn d142_encrypted_rar_headers_are_not_carved() {
    // A RAR 5 marker followed by an archive encryption header.
    let body = [4u8, 0, 0, 0];
    let mut block = vec![body.len() as u8];
    block.extend_from_slice(&body);
    let mut archive = b"Rar!\x1a\x07\x01\x00".to_vec();
    archive.extend_from_slice(&crc32fast::hash(&block).to_le_bytes());
    archive.extend_from_slice(&block);
    archive.extend_from_slice(&filler(2000, 9));
    let report = scan(&image(&[archive]), &["--types", "rar", "--min-size", "1"]);
    assert!(files(&report).is_empty(), "report: {report:#}");
}

#[test]
fn d142_default_types_include_the_new_formats() {
    let report = scan(&image(&[fixture("d142_rar5.rar")]), &[]);
    let selected = report["options"]["types"].as_array().unwrap();
    for expected in ["pptx", "mp4", "zip", "rar"] {
        assert!(
            selected.iter().any(|kind| kind.as_str() == Some(expected)),
            "default --types omitted {expected}: {report:#}"
        );
    }
}

fn verdict(kind: lazare::signatures::FileType, data: &[u8], at_limit: bool) -> String {
    use lazare::signatures::{analyze_with_limits, Need, PdfEofMode, ValidationLimits};
    match analyze_with_limits(
        kind,
        data,
        at_limit,
        PdfEofMode::Smart,
        ValidationLimits::default(),
    ) {
        Need::Analyzed(a) => format!(
            "analyzed end={} complete={} score={} notes={:?}",
            a.end, a.complete, a.score, a.notes
        ),
        Need::More => "more".into(),
        Need::Reject(reason) => format!("reject {reason}"),
        Need::WorkLimit => "work limit".into(),
    }
}

/// H-47 contract for the D-142 analyzers: a prefix may ask for more bytes,
/// but a final verdict on a prefix must equal the verdict on the whole input.
#[test]
fn d142_final_prefix_verdicts_are_stable() {
    use lazare::signatures::FileType;
    for (name, kind, _) in FIXTURES {
        let kind = match kind {
            "pptx" => FileType::Pptx,
            "zip" => FileType::Zip,
            "mp4" => FileType::Mp4,
            _ => FileType::Rar,
        };
        let original = fixture(name);
        let mut tailed = original.clone();
        tailed.extend_from_slice(&filler(3000, 7));
        for (tag, full) in [("whole", &original), ("tailed", &tailed)] {
            let late = verdict(kind, full, true);
            let step = if full.len() <= 16 * 1024 {
                1
            } else {
                full.len() / 600
            };
            let lens = (0..=2048.min(full.len()))
                .chain((2048..=full.len()).step_by(step))
                .chain([original.len().saturating_sub(1), original.len()]);
            for len in lens.filter(|&len| len <= full.len()) {
                let early = verdict(kind, &full[..len], false);
                if early != "more" {
                    assert_eq!(early, late, "{name} {tag}: prefix {len}/{}", full.len());
                }
            }
        }
    }
}

/// RAR 4 header CRC-16: the low half of the CRC-32 of `bytes`.
fn rar4_crc(bytes: &[u8]) -> u16 {
    (crc32fast::hash(bytes) & 0xffff) as u16
}

/// D-232: a RAR 4 file header with the comment flag, and an old auxiliary
/// block, are checked like every other header: a wrong CRC is not carved, the
/// full-header CRC and (for the comment flag) the RAR 2.x prefix CRC are.
#[test]
fn d232_rar4_comment_and_auxiliary_headers_are_crc_checked() {
    let original = fixture("d142_rar4.rar");
    let file_header = 20usize;
    let size = usize::from(u16::from_le_bytes([
        original[file_header + 5],
        original[file_header + 6],
    ]));
    let with_comment_flag = |crc: Option<u16>, prefix: bool| {
        let mut data = original.clone();
        let header = &mut data[file_header..file_header + size];
        header[3..5].copy_from_slice(&0x8008u16.to_le_bytes());
        let name_len = usize::from(u16::from_le_bytes([header[26], header[27]]));
        let covered = if prefix { 32 + name_len } else { size };
        let crc = crc.unwrap_or_else(|| rar4_crc(&header[2..covered]));
        header[0..2].copy_from_slice(&crc.to_le_bytes());
        data
    };
    let with_auxiliary = |kind: u8, crc: Option<u16>| {
        let mut block = vec![0, 0, kind];
        block.extend_from_slice(&0x8000u16.to_le_bytes());
        block.extend_from_slice(&11u16.to_le_bytes());
        block.extend_from_slice(&4u32.to_le_bytes());
        let crc = crc.unwrap_or_else(|| rar4_crc(&block[2..]));
        block[0..2].copy_from_slice(&crc.to_le_bytes());
        block.extend_from_slice(b"ABCD");
        let mut data = original[..file_header].to_vec();
        data.extend_from_slice(&block);
        data.extend_from_slice(&original[file_header..]);
        data
    };
    let cases = [
        (
            "comment flag, zero CRC",
            with_comment_flag(Some(0), false),
            false,
        ),
        (
            "comment flag, full CRC",
            with_comment_flag(None, false),
            true,
        ),
        (
            "comment flag, prefix CRC",
            with_comment_flag(None, true),
            true,
        ),
        (
            "old comment block, zero CRC",
            with_auxiliary(0x75, Some(0)),
            false,
        ),
        (
            "auxiliary block, wrong CRC",
            with_auxiliary(0x77, Some(0xBEEF)),
            false,
        ),
        (
            "auxiliary block, right CRC",
            with_auxiliary(0x77, None),
            true,
        ),
    ];
    for (name, data, carved) in cases {
        let report = scan(&image(&[data]), &["--types", "rar", "--validate", "decode"]);
        let verified = files(&report).iter().any(|f| f["validity"] == "verified");
        assert_eq!(verified, carved, "{name}: {report:#}");
    }
}
