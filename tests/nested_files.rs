//! D-795: which files inside a larger complete file are written.
//!
//! A file stored in another one (a photo in a PDF, a thumbnail in a JPEG) is
//! not written on its own. A file that only lies between the pieces of a
//! fragmented one is a file of its own and must be written.

mod common;

use common::{chunk, pdf_with_cluster_split, png_1x1, scan_options, MemSource, JPEG_1X1};
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanReport};
use lazare::signatures::{FileType, Status};
use std::sync::{Arc, Mutex};

const TYPES: [FileType; 4] = [
    FileType::Jpeg,
    FileType::Png,
    FileType::Pdf,
    FileType::Sqlite,
];
/// Where the file under test starts in the image.
const AT: usize = 4096;

/// Scan `file` between two runs of zeros.
fn scan(file: &[u8], keep_nested: bool) -> ScanReport {
    let mut image = vec![0u8; AT];
    image.extend_from_slice(file);
    image.extend_from_slice(&[0u8; 4096]);
    let source = MemSource::new(image);
    let dir = tempfile::tempdir().unwrap();
    let mut opts = scan_options(TYPES.to_vec(), ScanMode::Raw);
    opts.min_size = 1;
    opts.suppress_nested = !keep_nested;
    let input = ScanInput {
        source: &source,
        image: "nested.raw",
        image_identity: None,
        image_len: source.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &Arc::new(Mutex::new(Vec::new())),
        skip_unreadable: false,
        interrupt: None,
    };
    run_scan(&input, &opts, &ScanContext::default()).unwrap()
}

/// `(type, offset in the file under test, SHA-256)` of every output.
fn written(report: &ScanReport) -> Vec<(FileType, usize, String)> {
    report
        .files
        .iter()
        .map(|f| {
            (
                f.file_type,
                usize::try_from(f.offset).unwrap() - AT,
                f.sha256.clone(),
            )
        })
        .collect()
}

fn output(kind: FileType, at: usize, data: &[u8]) -> (FileType, usize, String) {
    (kind, at, lazare::util::sha256_hex(data))
}

/// The message of the note about files kept inside a larger one.
fn kept_note(report: &ScanReport) -> Option<&str> {
    let note = report.warnings.iter().find(|w| w.code == "NESTED_KEPT")?;
    assert_eq!(note.severity, Some("info"));
    assert!(!note.incomplete(), "a note does not change the exit code");
    Some(&note.message)
}

/// `file` cut at `at`, with `other` on sectors of its own in between.
fn split_around(file: &[u8], at: usize, other: &[u8]) -> Vec<u8> {
    let mut out = file[..at].to_vec();
    out.extend_from_slice(other);
    out.resize(at + other.len().next_multiple_of(512), 0);
    out.extend_from_slice(&file[at..]);
    out
}

/// A JPEG with `thumbnail` in an EXIF segment.
fn jpeg_with_thumbnail(thumbnail: &[u8]) -> Vec<u8> {
    let mut out = b"\xff\xd8\xff\xe1".to_vec();
    let len = u16::try_from(2 + 6 + thumbnail.len()).unwrap();
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(thumbnail);
    out.extend_from_slice(&JPEG_1X1[2..]);
    out
}

/// A PDF whose stream object 3 holds `data`, with `eol` after the keyword.
fn pdf_with_stream(data: &[u8], eol: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for body in [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [] /Count 0 >>",
    ] {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", offsets.len()).as_bytes());
    }
    offsets.push(out.len());
    let dict = format!("3 0 obj\n<< /Length {} >>\nstream{eol}", data.len());
    out.extend_from_slice(dict.as_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 4\n0000000000 65535 f \n");
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(b"trailer\n<< /Size 4 /Root 1 0 R >>\n");
    out.extend_from_slice(format!("startxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

/// D-795: the PDF is in two pieces and another file lies between them. The
/// `%%EOF` of the second piece makes the whole range look like one complete
/// PDF, and the file inside it was dropped as an embedded image.
#[test]
fn a_file_between_the_pieces_of_a_pdf_is_written() {
    let file = split_around(&pdf_with_cluster_split(512), 512, JPEG_1X1);
    let report = scan(&file, false);
    assert_eq!(
        written(&report),
        [
            output(FileType::Pdf, 0, &file),
            output(FileType::Jpeg, 512, JPEG_1X1),
        ]
    );
    assert_eq!(report.files[0].status, Status::Complete);
    assert_eq!(report.stats.suppressed_nested, 0);
    let note = kept_note(&report).expect("a note counts the kept file");
    assert!(note.starts_with("1 file"), "{note}");
    assert!(note.contains("1 in PDF"), "{note}");
}

/// D-795: the same for a JPEG cut inside its scan data, where no file is
/// ever stored. The PNG between the pieces has no byte that ends a scan.
#[test]
fn a_file_inside_the_scan_data_of_a_jpeg_is_written() {
    let png = png_1x1();
    assert!(!png.contains(&0xff), "the PNG would end the JPEG's scan");
    let cut = JPEG_1X1.len() - 5;
    let file = split_around(JPEG_1X1, cut, &png);
    let report = scan(&file, false);
    assert_eq!(
        written(&report),
        [
            output(FileType::Jpeg, 0, &file),
            output(FileType::Png, cut, &png),
        ]
    );
    assert_eq!(report.files[0].status, Status::Complete);
    assert!(kept_note(&report).is_some_and(|note| note.contains("1 in JPEG")));
}

/// D-795: what is stored in a file is still not written on its own: the data
/// of a PDF stream, a thumbnail, and the thumbnail of an image in a PDF.
#[test]
fn a_file_stored_in_a_larger_one_is_not_written() {
    let photo = jpeg_with_thumbnail(JPEG_1X1);
    let mut cases = vec![(FileType::Jpeg, photo.clone(), 1)];
    for eol in ["\n", "\r\n", "\r"] {
        cases.push((FileType::Pdf, pdf_with_stream(&photo, eol), 2));
        cases.push((FileType::Pdf, pdf_with_stream(&png_1x1(), eol), 1));
    }
    for (kind, file, nested) in cases {
        let report = scan(&file, false);
        assert_eq!(written(&report), [output(kind, 0, &file)], "{kind:?}");
        assert_eq!(report.stats.suppressed_nested, nested, "{kind:?}");
        assert_eq!(kept_note(&report), None);
        // --keep-nested writes all of them and needs no note.
        let report = scan(&file, true);
        assert_eq!(report.files.len(), 1 + nested, "{kind:?}");
        assert_eq!(kept_note(&report), None);
    }
}

/// D-796: `nested_in` names the innermost complete file around a file, both
/// for a file kept by its position and under `--keep-nested`.
#[test]
fn nested_in_names_the_innermost_complete_file() {
    let photo = jpeg_with_thumbnail(JPEG_1X1);
    let report = scan(&pdf_with_stream(&photo, "\n"), true);
    let links: Vec<_> = report
        .files
        .iter()
        .map(|f| (f.file_type, f.seq, f.nested_in))
        .collect();
    let [(FileType::Pdf, pdf, None), (FileType::Jpeg, jpeg, in_pdf), (FileType::Jpeg, _, in_jpeg)] =
        links[..]
    else {
        panic!("{links:?}");
    };
    assert_eq!((in_pdf, in_jpeg), (Some(pdf), Some(jpeg)));

    let split = split_around(&pdf_with_cluster_split(512), 512, JPEG_1X1);
    let report = scan(&split, false);
    assert_eq!(report.files[0].nested_in, None);
    assert_eq!(report.files[1].nested_in, Some(report.files[0].seq));

    // A cut file has no known end, so nothing is said to be inside it.
    let mut cut = jpeg_with_thumbnail(JPEG_1X1);
    cut.truncate(cut.len() - 2);
    let report = scan(&cut, false);
    assert_eq!(report.files.len(), 2, "{:?}", written(&report));
    assert_ne!(report.files[0].status, Status::Complete);
    assert_eq!(report.files[1].nested_in, None);
}

/// D-795: `endstream` ends an object, so what follows it is not stored data.
#[test]
fn a_file_after_the_end_of_a_pdf_stream_is_written() {
    let mut pdf = pdf_with_stream(b"text", "\n");
    let after = b"\nendstream\n";
    let at = pdf.windows(after.len()).position(|w| w == after).unwrap() + after.len();
    pdf.splice(at..at, JPEG_1X1.iter().copied());
    let report = scan(&pdf, false);
    assert_eq!(
        written(&report),
        [
            output(FileType::Pdf, 0, &pdf),
            output(FileType::Jpeg, at, JPEG_1X1),
        ]
    );
}

/// D-795: a chunk whose CRC matches is whole, so a file in it is stored
/// there; with a wrong CRC the bytes may be another file's.
#[test]
fn a_file_in_a_png_is_dropped_only_when_every_crc_matches() {
    let base = png_1x1();
    let mut png = base[..33].to_vec();
    png.extend_from_slice(&chunk(b"eXIf", JPEG_1X1));
    let crc = png.len() - 1;
    png.extend_from_slice(&base[33..]);
    let report = scan(&png, false);
    assert_eq!(written(&report), [output(FileType::Png, 0, &png)]);

    png[crc] ^= 0x55;
    let report = scan(&png, false);
    assert_eq!(
        written(&report),
        [
            output(FileType::Png, 0, &png),
            output(FileType::Jpeg, 33 + 8, JPEG_1X1),
        ]
    );
    assert!(kept_note(&report).is_some_and(|note| note.contains("1 in PNG")));
}

/// D-795: a stored value never starts a database page (a header or a page
/// number does), so a file that starts one is not part of the database.
#[test]
fn a_file_at_the_start_of_a_database_page_is_written() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let database = std::fs::read(base.join("tests/fixtures/d152_btree.sqlite")).unwrap();
    const PAGE: usize = 1024;
    for (at, kept) in [(40 * PAGE, true), (40 * PAGE + 4, false)] {
        let mut file = database.clone();
        file[at..at + JPEG_1X1.len()].copy_from_slice(JPEG_1X1);
        let report = scan(&file, false);
        let mut expected = vec![output(FileType::Sqlite, 0, &file)];
        expected.extend(kept.then(|| output(FileType::Jpeg, at, JPEG_1X1)));
        assert_eq!(written(&report), expected, "byte {at}");
        assert_eq!(kept_note(&report).is_some(), kept, "byte {at}");
    }
}
