//! H-19 stage 2: `decode` validation must check the PDF cross-reference table,
//! trailer and catalog instead of only checking the selected footer lexically.
//!
//! Red first: all three fixtures currently report `unverified`/`structural`,
//! including the valid minimal PDF and the two broken files.

mod common;

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn scan(name: &str, dir: &Path) -> (Value, Vec<u8>) {
    scan_with_args(name, dir, &[])
}

fn scan_with_args(name: &str, dir: &Path, extra: &[&str]) -> (Value, Vec<u8>) {
    let source = fs::read(fixture(name)).unwrap();
    scan_bytes(name, &source, dir, extra)
}

fn scan_bytes(name: &str, source: &[u8], dir: &Path, extra: &[&str]) -> (Value, Vec<u8>) {
    let image = dir.join(format!("{name}.img"));
    let mut bytes = vec![0u8; 4096];
    bytes.extend_from_slice(source);
    bytes.extend_from_slice(&[0u8; 4096]);
    fs::write(&image, bytes).unwrap();
    let out = dir.join(format!("out-{name}"));
    let report_path = dir.join(format!("report-{name}.json"));
    let proc = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--types",
            "pdf",
            "--validate",
            "decode",
            "--min-score",
            "0",
            "--min-size",
            "1",
            "--quiet",
            "--json-report",
            report_path.to_str().unwrap(),
        ])
        .args(extra)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&proc.stderr).into_owned();
    assert_eq!(proc.status.code(), Some(0), "stderr: {stderr}");
    let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "report: {report:#}");
    let path = out.join(files[0]["path"].as_str().unwrap());
    let carved = fs::read(&path).unwrap();
    (files[0].clone(), carved)
}

fn check(file: &Value, name: &str) -> Value {
    file["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == name)
        .unwrap_or_else(|| panic!("missing {name} check in {file:#}"))
        .clone()
}

#[test]
fn valid_minimal_pdf_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let (file, carved) = scan("pdf_minimal.pdf", dir.path());
    let source = fs::read(fixture("pdf_minimal.pdf")).unwrap();
    assert_eq!(carved, source, "output bytes must be unchanged");
    assert_eq!(file["validation"], "decoded");
    assert_eq!(file["validity"], "verified");
    assert_eq!(check(&file, "xref_entries")["ok"], true);
    assert_eq!(check(&file, "root_catalog")["ok"], true);
    assert_eq!(check(&file, "xref_size")["ok"], true);
}

#[test]
fn bad_xref_offset_is_suspect_and_still_written() {
    let dir = tempfile::tempdir().unwrap();
    let (file, carved) = scan("pdf_bad_xref.pdf", dir.path());
    let source = fs::read(fixture("pdf_bad_xref.pdf")).unwrap();
    assert_eq!(
        carved, source,
        "suspect PDF must still be written unchanged"
    );
    assert_eq!(file["status"], "complete");
    assert_eq!(file["validation"], "partial");
    assert_eq!(file["validity"], "suspect");
    assert_eq!(check(&file, "xref_entries")["ok"], false);
}

#[test]
fn inconsistent_xref_stream_length_is_suspect() {
    let dir = tempfile::tempdir().unwrap();
    let (file, carved) = scan("pdf_bad_stream_length.pdf", dir.path());
    let source = fs::read(fixture("pdf_bad_stream_length.pdf")).unwrap();
    assert_eq!(carved, source);
    assert_eq!(file["validation"], "partial");
    assert_eq!(file["validity"], "suspect");
    assert_eq!(check(&file, "stream_length")["ok"], false);
}

#[test]
fn prev_cycle_is_suspect() {
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = scan("pdf_prev_cycle.pdf", dir.path());
    assert_eq!(file["validation"], "partial");
    assert_eq!(file["validity"], "suspect");
    assert_eq!(check(&file, "prev_chain")["ok"], false);
}

#[test]
fn root_pointing_at_a_missing_object_is_suspect() {
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = scan("pdf_bad_root.pdf", dir.path());
    assert_eq!(file["validation"], "partial");
    assert_eq!(file["validity"], "suspect");
    assert_eq!(check(&file, "root_catalog")["ok"], false);
}

#[test]
fn compressed_root_catalog_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let (file, carved) = scan("pdf_object_stream.pdf", dir.path());
    let source = fs::read(fixture("pdf_object_stream.pdf")).unwrap();
    assert_eq!(carved, source, "output bytes must be unchanged");
    assert_eq!(file["validation"], "decoded");
    assert_eq!(file["validity"], "verified");
    assert_eq!(check(&file, "root_catalog")["ok"], true);
    assert!(check(&file, "xref_entries")["note"]
        .as_str()
        .is_some_and(|note| note.contains("object streams")));
}

#[test]
fn pdf_verified_reason_names_the_object_graph() {
    // H-40/Q16: `verified` for PDF means the object graph, xref and page tree
    // verified; the content stream was not rendered. Say so in the report.
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = scan("pdf_minimal.pdf", dir.path());
    assert_eq!(file["validation"], "decoded");
    assert_eq!(file["validity"], "verified");
    assert_eq!(file["validity_reason"], "decoded_object_graph");
    assert!(file["notes"].as_array().unwrap().iter().any(|note| note
        .as_str()
        .is_some_and(|note| note.contains("page content was not rendered"))));
}

#[test]
fn tiny_validator_budget_is_unverified_not_suspect() {
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = scan_with_args(
        "pdf_xref_stream.pdf",
        dir.path(),
        &["--max-validator-memory", "1"],
    );
    assert_eq!(file["validation"], "unverified");
    assert_eq!(file["validity"], "structural");
    assert_eq!(check(&file, "xref_stream")["ok"], serde_json::Value::Null);
}

#[test]
fn zero_width_xref_type_defaults_to_one() {
    // H-43: PDF 32000-1 7.5.8.2 says /W[0] = 0 means every entry is type 1.
    // Oracle: qpdf --check accepts the file (with unrelated page warnings).
    let dir = tempfile::tempdir().unwrap();
    let (file, carved) = scan("pdf_xref_stream_w0.pdf", dir.path());
    let source = fs::read(fixture("pdf_xref_stream_w0.pdf")).unwrap();
    assert_eq!(carved, source, "output bytes must be unchanged");
    assert_eq!(file["validation"], "decoded");
    assert_eq!(file["validity"], "verified");
    assert_eq!(check(&file, "xref_entries")["ok"], true);
    assert_eq!(check(&file, "root_catalog")["ok"], true);
}

#[test]
fn short_xref_stream_payload_is_suspect() {
    // H-43: a payload shorter than entries x stride used to read type 0 past
    // the end and pass. Oracle: qpdf reports the wrong xref stream size.
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = scan("pdf_xref_stream_short.pdf", dir.path());
    assert_eq!(file["validation"], "partial");
    assert_eq!(file["validity"], "suspect");
    let xref = check(&file, "xref_entries");
    assert_eq!(xref["ok"], false);
    let note = xref["note"].as_str().unwrap_or_default();
    assert!(note.contains("payload"), "unexpected note: {note}");
}

#[test]
fn bounded_xref_stream_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let (file, carved) = scan("pdf_xref_stream.pdf", dir.path());
    let source = fs::read(fixture("pdf_xref_stream.pdf")).unwrap();
    assert_eq!(carved, source, "output bytes must be unchanged");
    assert_eq!(file["validation"], "decoded");
    assert_eq!(file["validity"], "verified");
    assert_eq!(check(&file, "xref_stream")["ok"], true);
    assert_eq!(check(&file, "stream_length")["ok"], true);
    assert_eq!(check(&file, "root_catalog")["ok"], true);
}

/// A PDF whose objects are given as `(number, body)` pairs, with a classic
/// xref table and `/Root 1 0 R`.  Each body is written as `N 0 obj` + body.
fn pdf_from_objects(objects: &[(u64, &str)]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (number, body) in objects {
        offsets.push((*number, out.len()));
        out.extend_from_slice(format!("{number} 0 obj{body}").as_bytes());
    }
    let size = objects.iter().map(|(n, _)| *n).max().unwrap() + 1;
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for number in 1..size {
        let at = offsets.iter().find(|(n, _)| *n == number).unwrap().1;
        out.extend_from_slice(format!("{at:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

/// D-173 (H2): a `/Root` object with no body of its own must not be read as
/// the next object's catalog, so the file is not `verified`.
#[test]
fn d173_dangling_root_is_not_verified() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = pdf_from_objects(&[
        (1, "\n"),
        (2, "\n<< /Type /Catalog /Pages 3 0 R >>\nendobj\n"),
        (3, "\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n"),
    ]);
    let (file, _) = scan_bytes("d173_dangling_root.pdf", &pdf, dir.path(), &[]);
    assert_ne!(file["validity"], "verified", "{file:#}");
    assert_eq!(check(&file, "root_catalog")["ok"], false);
}

/// D-173: the same layout with a real catalog in object 1 stays verified, so
/// the cut at the next header does not reject well-formed files.
#[test]
fn d173_well_formed_twin_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = pdf_from_objects(&[
        (1, "\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"),
        (2, "\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n"),
    ]);
    let (file, _) = scan_bytes("d173_twin.pdf", &pdf, dir.path(), &[]);
    assert_eq!(file["validity"], "verified", "{file:#}");
}

/// D-798: the hint tables of a linearized PDF are not checked, so the file is
/// not `verified`, and the reason names them. A reader ignores the hint tables
/// when `/L` is not the length of the file, as after an incremental update;
/// such a file is judged like any other.
#[test]
fn d798_linearized_pdf_is_not_verified_until_its_hint_tables_are_checked() {
    let linearized = |length: usize| {
        let first = format!(
            "\n<< /Linearized 1 /L {length:010} /H [ 9 9 ] /O 1 /E 9 /N 1 /T 9 >>\nendobj\n"
        );
        pdf_from_objects(&[
            (3, &first),
            (1, "\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"),
            (2, PAGES),
        ])
    };
    let length = linearized(0).len();
    let dir = tempfile::tempdir().unwrap();

    let (file, _) = scan_bytes("d798_linear.pdf", &linearized(length), dir.path(), &[]);
    assert_eq!(file["validation"], "decoded", "{file:#}");
    assert_eq!(file["validity"], "structural", "{file:#}");
    assert_eq!(file["validity_reason"], "not_checked:linearization");
    assert_eq!(check(&file, "linearization")["ok"], Value::Null);

    let updated = linearized(length - 1);
    let (file, _) = scan_bytes("d798_updated.pdf", &updated, dir.path(), &[]);
    assert_eq!(file["validity"], "verified", "{file:#}");
}

/// D-798: `startxref` has to name the first byte of the section. Not every
/// reader accepts white space there, so such a file is not `verified`.
#[test]
fn d798_white_space_before_the_xref_section_is_not_verified() {
    let pdf = pdf_from_objects(&[
        (1, "\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"),
        (2, PAGES),
    ]);
    let text = String::from_utf8(pdf).unwrap();
    let at = text.find("\nxref").unwrap() + 1;
    let early = text.replace(
        &format!("startxref\n{at}\n"),
        &format!("startxref\n{}\n", at - 1),
    );
    assert_ne!(early, text);
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = scan_bytes("d798_space.pdf", early.as_bytes(), dir.path(), &[]);
    assert_eq!(file["validation"], "decoded", "{file:#}");
    assert_eq!(file["validity"], "structural", "{file:#}");
    assert_eq!(file["validity_reason"], "not_checked:startxref_target");
}

/// D-813: a deleted object that is listed as one in use at offset 0 is a
/// common mistake of PDF writers, and readers handle it. The file used to be
/// `suspect`; it is not `verified` either, because it may need the object.
#[test]
fn d813_an_object_at_offset_zero_does_not_make_a_pdf_suspect() {
    let pdf = pdf_from_objects(&[
        (1, "\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"),
        (2, PAGES),
        (3, "\n<< >>\nendobj\n"),
    ]);
    let text = String::from_utf8(pdf).unwrap();
    let entry = format!("{:010} 00000 n", text.find("3 0 obj").unwrap());
    let deleted = text.replace(&entry, "0000000000 00000 n");
    assert_ne!(deleted, text);
    let dir = tempfile::tempdir().unwrap();
    let (file, _) = scan_bytes("d813_zero.pdf", deleted.as_bytes(), dir.path(), &[]);
    assert_eq!(file["validation"], "decoded", "{file:#}");
    assert_eq!(file["validity"], "structural", "{file:#}");
    assert_eq!(file["validity_reason"], "not_checked:xref_entries");
}

/// A classic PDF whose trailer dictionary is `trailer`.
fn pdf_with_trailer(objects: &[(u64, &str)], trailer: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (number, body) in objects {
        offsets.push(out.len());
        out.extend_from_slice(format!("{number} 0 obj{body}").as_bytes());
    }
    let size = objects.len() + 1;
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for at in offsets {
        out.extend_from_slice(format!("{at:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n{trailer}\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

const PAGES: &str = "\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n";

fn deflate(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// A PDF 1.5 file whose catalog and page tree are in an object stream with
/// `inner` bytes of other data before them, indexed by an xref stream. With
/// `predictor`, the xref stream is written with the PNG Up predictor;
/// `filter` is the xref stream's `/Filter` value.
fn object_stream_pdf(inner: usize, predictor: bool, filter: &str) -> Vec<u8> {
    let catalog = b"<< /Type /Catalog /Pages 2 0 R >>";
    let pages = b"<< /Type /Pages /Kids [] /Count 0 >>";
    let junk: Vec<u8> = (0..inner).map(|i| ((i * 7919 + 13) % 251) as u8).collect();
    let header = format!("1 {} 2 {} ", junk.len(), junk.len() + catalog.len() + 1);
    let mut payload = header.clone().into_bytes();
    payload.extend_from_slice(&junk);
    payload.extend_from_slice(catalog);
    payload.push(b' ');
    payload.extend_from_slice(pages);
    let stream = deflate(&payload);
    let mut out = b"%PDF-1.5\n".to_vec();
    let at3 = out.len();
    out.extend_from_slice(
        format!(
            "3 0 obj\n<< /Type /ObjStm /N 2 /First {} /Filter /FlateDecode /Length {} >>\nstream\n",
            header.len(),
            stream.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&stream);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    let at4 = out.len();
    let rows: [(u8, u32, u8); 5] = [
        (0, 0, 255),
        (2, 3, 0),
        (2, 3, 1),
        (1, at3 as u32, 0),
        (1, at4 as u32, 0),
    ];
    let mut raw = Vec::new();
    for (kind, field, index) in rows {
        raw.push(kind);
        raw.extend_from_slice(&field.to_be_bytes());
        raw.push(index);
    }
    let (data, parms) = if predictor {
        let mut data = Vec::new();
        let mut previous = [0u8; 6];
        for row in raw.chunks(6) {
            data.push(2);
            for (byte, above) in row.iter().zip(previous) {
                data.push(byte.wrapping_sub(above));
            }
            previous.copy_from_slice(row);
        }
        (data, " /DecodeParms << /Columns 6 /Predictor 12 >>")
    } else {
        (raw, "")
    };
    let xref = deflate(&data);
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Type /XRef /Size 5 /W [1 4 1] /Root 1 0 R /Filter {filter}{parms} /Length {} >>\nstream\n",
            xref.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&xref);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{at4}\n%%EOF\n").as_bytes());
    out
}

/// D-229: an object header, `endobj` or `startxref` inside a string or a
/// comment does not end an object, and keys need no space before them.
#[test]
fn d229_keywords_inside_strings_and_comments_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let cases: [(&str, Vec<u8>); 6] = [
        (
            "header_in_string",
            pdf_from_objects(&[
                (
                    1,
                    "\n<< /Title (1 0 obj) /Type /Catalog /Pages 2 0 R >>\nendobj\n",
                ),
                (2, PAGES),
            ]),
        ),
        (
            "endobj_in_string",
            pdf_from_objects(&[
                (
                    1,
                    "\n<< /Title (endobj) /Type /Catalog /Pages 2 0 R >>\nendobj\n",
                ),
                (2, PAGES),
            ]),
        ),
        (
            "endobj_in_comment",
            pdf_from_objects(&[
                (1, "\n% endobj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"),
                (2, PAGES),
            ]),
        ),
        (
            "startxref_in_string",
            pdf_with_trailer(
                &[
                    (1, "\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"),
                    (2, PAGES),
                ],
                "<< /Title (startxref) /Size 3 /Root 1 0 R >>",
            ),
        ),
        (
            "no_space_before_keys",
            pdf_with_trailer(
                &[
                    (1, "<</Type/Catalog/Pages 2 0 R>>\nendobj\n"),
                    (2, "<</Type/Pages/Kids[]/Count 0>>\nendobj\n"),
                ],
                "<</Size 3/Root 1 0 R>>",
            ),
        ),
        (
            "object_stream_past_64_kib",
            object_stream_pdf(70 * 1024, false, "/FlateDecode"),
        ),
    ];
    for (name, pdf) in cases {
        let (file, _) = scan_bytes(name, &pdf, dir.path(), &[]);
        assert_eq!(file["validity"], "verified", "{name}: {file:#}");
    }
}

/// D-229: `/Root` written inside a string is not a catalog reference.
#[test]
fn d229_root_inside_a_string_is_not_verified() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = pdf_with_trailer(
        &[
            (1, "\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"),
            (2, PAGES),
        ],
        "<< /Size 3 /X (/Root 1 0 R) >>",
    );
    let (file, _) = scan_bytes("root_in_string", &pdf, dir.path(), &[]);
    assert_ne!(file["validity"], "verified", "{file:#}");
}

/// D-230 and D-231: a PNG-predicted xref stream, and one whose filter is a
/// one-element array, are read.
#[test]
fn d230_d231_predicted_and_array_filtered_xref_streams_are_read() {
    let dir = tempfile::tempdir().unwrap();
    for (name, pdf) in [
        (
            "png_up_predictor",
            object_stream_pdf(0, true, "/FlateDecode"),
        ),
        (
            "filter_array",
            object_stream_pdf(0, false, "[/FlateDecode]"),
        ),
    ] {
        let (file, _) = scan_bytes(name, &pdf, dir.path(), &[]);
        assert_eq!(file["validity"], "verified", "{name}: {file:#}");
    }
}
