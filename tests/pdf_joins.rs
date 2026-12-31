//! Fragment recovery of split PDFs: where the join is made, which revision it
//! ends at, and that a whole PDF is never replaced by a join.

mod common;

use common::{fat32_with_pieces, scan_options, MemSource};
use lazare::fs;
use lazare::io::ImageSource;
use lazare::scan::{file_source, run_scan, ScanContext, ScanInput, ScanMode, ScanReport};
use lazare::signatures::{FileType, ValidationMode, Validity};
use lazare::util::sha256_hex;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const CLUSTER: usize = 4096;

fn scan(image: Vec<u8>) -> (TempDir, ScanReport) {
    let mut opts = scan_options(vec![FileType::Pdf], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    opts.validate = ValidationMode::Decode;
    let src = MemSource::new(image);
    let fs_info = fs::detect(&src, src.len(), None, None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ctx = ScanContext {
        argv: vec!["pdf-join-test".to_string()],
        ..Default::default()
    };
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &src,
        image: "pdf.img",
        image_identity: None,
        image_len: src.len(),
        volumes: std::slice::from_ref(&fs_info),
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let report = run_scan(&input, &opts, &ctx).unwrap();
    (dir, report)
}

/// Bytes that do not compress, so a stream of them is as long as they are.
fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect()
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut packed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut packed, data).unwrap();
    packed.finish().unwrap()
}

/// A PDF whose third object is a Flate stream of `stream` bytes, and the
/// offset of its cross-reference table.
fn pdf_with_stream(stream: usize, seed: u32) -> (Vec<u8>, usize) {
    let mut out = b"%PDF-1.5\n".to_vec();
    let mut offsets = Vec::new();
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n");
    offsets.push(out.len());
    let packed = deflate(&noise(stream, seed));
    out.extend_from_slice(
        format!(
            "3 0 obj\n<< /Length {} /Filter /FlateDecode >>\nstream\n",
            packed.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&packed);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 4\n0000000000 65535 f \n");
    for at in offsets {
        out.extend_from_slice(format!("{at:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(b"trailer\n<< /Size 4 /Root 1 0 R >>\n");
    out.extend_from_slice(format!("startxref\n{xref}\n%%EOF\n").as_bytes());
    (out, xref)
}

/// `pdf` with an incremental update: a new object 4 and a table that points
/// back to the old one.
fn updated(mut pdf: Vec<u8>, prev: usize) -> Vec<u8> {
    let at = pdf.len();
    pdf.extend_from_slice(b"4 0 obj\n<< /Producer (an update) >>\nendobj\n");
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n4 1\n{at:010} 00000 n \n").as_bytes());
    pdf.extend_from_slice(
        format!("trailer\n<< /Size 5 /Root 1 0 R /Prev {prev} >>\nstartxref\n{xref}\n%%EOF\n")
            .as_bytes(),
    );
    pdf
}

fn clusters(bytes: &[u8]) -> usize {
    bytes.len().div_ceil(CLUSTER)
}

/// D-839, D-842: a PDF split by two clusters of another file, the first of
/// them its header. The join that cuts one cluster early has the right length
/// and kept every object header, but takes a cluster of the other file into
/// the stream that crosses the junction. Only the right join passes.
#[test]
fn d839_a_split_pdf_is_joined_where_its_stream_still_inflates() {
    let (pdf, _) = pdf_with_stream(14_000, 7);
    let cut = 2 * CLUSTER;
    let mut foreign = b"PK\x03\x04".to_vec();
    foreign.extend(noise(2 * CLUSTER - 4, 99));
    let image = fat32_with_pieces(
        8192,
        8,
        &[(0, &pdf[..cut]), (2, &foreign), (4, &pdf[cut..])],
    );
    let (_dir, report) = scan(image);
    let joined: Vec<_> = report
        .files
        .iter()
        .filter(|f| f.source == file_source::JOINED)
        .collect();
    assert_eq!(joined.len(), 1, "{:#?}", report.files);
    assert_eq!(joined[0].sha256, sha256_hex(&pdf));
    assert_eq!(joined[0].validity, Validity::Verified);
    assert!(joined[0]
        .validation_checks
        .iter()
        .any(|check| check.name == "junction_stream" && check.ok == Some(true)));
}

/// D-841: a whole PDF with an update, followed by another whole PDF whose
/// objects sit where the first one has them. A stitch of the first one's head
/// and the second one's tail passes, but the whole first file stays.
#[test]
fn d841_a_whole_pdf_is_not_replaced_by_a_join() {
    let base = |fill: u8| {
        let mut out = b"%PDF-1.4\n%".to_vec();
        out.extend(std::iter::repeat_n(fill, CLUSTER + 8));
        out.push(b'\n');
        let o1 = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let o2 = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n");
        let xref = out.len();
        out.extend_from_slice(b"xref\n0 3\n0000000000 65535 f \n");
        out.extend_from_slice(format!("{o1:010} 00000 n \n{o2:010} 00000 n \n").as_bytes());
        out.extend_from_slice(b"trailer\n<< /Size 3 /Root 1 0 R >>\n");
        out.extend_from_slice(format!("startxref\n{xref}\n%%EOF\n").as_bytes());
        (out, xref)
    };
    let (first, prev) = base(b'A');
    let first = updated(first, prev);
    let (second, _) = base(b'B');
    let at = clusters(&first) + 1;
    let image = fat32_with_pieces(8192, 8, &[(0, &first), (at, &second)]);
    let (_dir, report) = scan(image);
    let row = report
        .files
        .iter()
        .find(|f| f.sha256 == sha256_hex(&first))
        .unwrap_or_else(|| panic!("the whole file is missing: {:#?}", report.files));
    assert_eq!(row.source, file_source::CARVE);
    assert_eq!(row.validity, Validity::Verified);
    for joined in report
        .files
        .iter()
        .filter(|f| f.offset == row.offset && f.seq != row.seq)
    {
        assert_eq!(joined.validity, Validity::Suspect, "{joined:#?}");
        assert!(joined
            .validation_checks
            .iter()
            .any(|check| check.name == "pdf_join_beside_whole_file"));
    }
}

/// D-840: a split PDF with an update ends at its last revision, not at the
/// first `%%EOF` behind the junction.
#[test]
fn d840_a_joined_pdf_ends_at_its_last_revision() {
    let (pdf, xref) = pdf_with_stream(10_000, 3);
    let pdf = updated(pdf, xref);
    let cut = CLUSTER;
    let zeros = vec![0u8; CLUSTER];
    let image = fat32_with_pieces(8192, 8, &[(0, &pdf[..cut]), (1, &zeros), (2, &pdf[cut..])]);
    let (_dir, report) = scan(image);
    let joined: Vec<_> = report
        .files
        .iter()
        .filter(|f| f.source == file_source::JOINED)
        .collect();
    assert_eq!(joined.len(), 1, "{:#?}", report.files);
    assert_eq!(joined[0].sha256, sha256_hex(&pdf), "{:#?}", joined[0]);
    assert_eq!(joined[0].size, pdf.len() as u64);
}
