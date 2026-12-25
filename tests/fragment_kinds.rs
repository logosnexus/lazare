//! D-152: B-06 fragment recovery for the formats that are not JPEG, PNG or PDF.
//!
//! Each fixture is cut at a cluster boundary inside the file, a gap of zero
//! clusters is left where the cut was and the tail follows, so a contiguous
//! carve cannot recover the file and only a stitch can. Clusters are 512 bytes
//! so the fixtures stay small.

mod common;

use common::{
    assert_one_file_per_header, fat32_first_free_offset_spc, fat32_with_pieces, scan_options,
    MemSource,
};
use lazare::fs;
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanOptions, ScanReport};
use lazare::signatures::{FileType, Status, Validation, Validity};
use std::path::Path;
use std::sync::{Arc, Mutex};

const SPC: u8 = 1;
const CLUSTER: usize = 512;
const SECTORS: u32 = 4096;
/// Clusters of filler between the head and the tail.
const GAP: usize = 3;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

fn scan_image(image: Vec<u8>, kind: FileType) -> ScanReport {
    scan_with(image, kind, |_| {})
}

fn scan_with(image: Vec<u8>, kind: FileType, tweak: impl FnOnce(&mut ScanOptions)) -> ScanReport {
    let source = MemSource::new(image);
    let volume = fs::detect(&source, source.len(), None, None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ctx = ScanContext {
        argv: vec!["fragment-kinds-test".to_string()],
        ..Default::default()
    };
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &source,
        image: "d152.img",
        image_identity: None,
        image_len: source.len(),
        volumes: std::slice::from_ref(&volume),
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let mut opts = scan_options(vec![kind], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    tweak(&mut opts);
    let report = run_scan(&input, &opts, &ctx).unwrap();
    assert_one_file_per_header(dir.path(), &report);
    report
}

/// `file` cut after `cut` clusters: the head, `GAP` zero clusters, then the
/// tail without its first `lost` clusters. `None` when the cut does not fall
/// between two clusters that hold data: a cluster of zeros cannot be told from
/// the gap, so there is nothing to recover from.
fn try_split_image(file: &[u8], cut: usize, lost: usize) -> Option<Vec<u8>> {
    let (head, tail) = file.split_at(cut * CLUSTER);
    let tail = tail.get(lost * CLUSTER..)?;
    let holds_data = |cluster: Option<&[u8]>| cluster.is_some_and(|c| c.iter().any(|&b| b != 0));
    if !holds_data(head.get(head.len().checked_sub(CLUSTER)?..))
        || !holds_data(tail.get(..CLUSTER.min(tail.len())))
    {
        return None;
    }
    Some(fat32_with_pieces(
        SECTORS,
        SPC,
        &[(0, head), (cut + GAP, tail)],
    ))
}

fn split_image(file: &[u8], cut: usize, lost: usize) -> Vec<u8> {
    try_split_image(file, cut, lost).expect("the cut falls between two clusters that hold data")
}

fn stitched(report: &ScanReport) -> Vec<&lazare::scan::CarvedFile> {
    report
        .files
        .iter()
        .filter(|f| f.source == "joined")
        .collect()
}

/// The file is recovered exactly by one stitch with the expected labels.
fn assert_stitched(name: &str, file: &[u8], cut: usize, report: &ScanReport, label: Validity) {
    let rows = stitched(report);
    assert_eq!(rows.len(), 1, "{name}: {:#?}", report.files);
    let row = rows[0];
    assert_eq!(
        row.sha256,
        lazare::util::sha256_hex(file),
        "{name}: the stitch is not the original file"
    );
    assert_eq!(row.status, Status::Complete, "{name}");
    assert_eq!(row.validity, label, "{name}: {:?}", row.notes);
    let decoded = if label == Validity::Verified {
        Validation::Decoded
    } else {
        Validation::Unverified
    };
    assert_eq!(row.validation, decoded, "{name}");
    assert_eq!(row.fragments.len(), 2, "{name}");
    assert_eq!(row.fragments[0].len, (cut * CLUSTER) as u64, "{name}");
    assert_eq!(
        row.fragments[0].len + row.fragments[1].len,
        file.len() as u64,
        "{name}"
    );
    assert!(
        row.notes.iter().any(|n| n.contains("fragment recovery")),
        "{name}"
    );
    // The carve of the head alone is replaced by the stitch. Rows that the
    // carver finds elsewhere, such as an interior ZIP entry, are not B-06's.
    assert!(
        report
            .files
            .iter()
            .all(|f| f.offset != row.offset || f.source == "joined"),
        "{name}: the carved prefix must be replaced: {:#?}",
        report.files
    );
}

/// With one cluster of the tail missing no stitch can be right: nothing may be
/// emitted from B-06, and the original file must not appear.
fn assert_not_stitched(name: &str, file: &[u8], report: &ScanReport) {
    assert!(
        stitched(report).is_empty(),
        "{name}: a stitch was accepted although a cluster is missing: {:#?}",
        report.files
    );
    let original = lazare::util::sha256_hex(file);
    assert!(
        report.files.iter().all(|f| f.sha256 != original),
        "{name}: the original file cannot be present"
    );
}

/// The ZIP family: the end is the end-of-central-directory record, comment
/// included, and every entry is checked by its CRC-32.
const ZIP_FAMILY: [(&str, FileType, &str, usize); 4] = [
    ("zip", FileType::Zip, "d142_deflate.zip", 3),
    ("docx", FileType::Docx, "d137_libreoffice.docx", 5),
    ("xlsx", FileType::Xlsx, "d137_openpyxl.xlsx", 10),
    ("pptx", FileType::Pptx, "d142_pptx.pptx", 20),
];

#[test]
fn d152_zip_family_split_files_are_stitched_and_verified() {
    for (name, kind, file, cut) in ZIP_FAMILY {
        let file = fixture(file);
        let report = scan_image(split_image(&file, cut, 0), kind);
        assert_stitched(name, &file, cut, &report, Validity::Verified);
    }
}

#[test]
fn d152_zip_family_with_a_missing_cluster_is_not_stitched() {
    for (name, kind, file, cut) in ZIP_FAMILY {
        let file = fixture(file);
        let report = scan_image(split_image(&file, cut, 1), kind);
        assert_not_stitched(name, &file, &report);
    }
}

/// RAR: the end is the end-of-archive block, found by its header CRC; only
/// archives of stored files can be proven (their CRC-32 covers the data).
const RAR: [(&str, &str, usize); 2] = [("rar4", "d142_rar4.rar", 4), ("rar5", "d142_rar5.rar", 4)];

#[test]
fn d152_rar_split_archives_are_stitched_and_verified() {
    for (name, file, cut) in RAR {
        let file = fixture(file);
        let report = scan_image(split_image(&file, cut, 0), FileType::Rar);
        assert_stitched(name, &file, cut, &report, Validity::Verified);
    }
}

#[test]
fn d152_rar_with_a_missing_cluster_is_not_stitched() {
    for (name, file, cut) in RAR {
        let file = fixture(file);
        let report = scan_image(split_image(&file, cut, 1), FileType::Rar);
        assert_not_stitched(name, &file, &report);
    }
}

/// Cuts of `d137_autovac.sqlite` with a b-tree page on both sides of the
/// junction, the only junctions D-152 accepts for SQLite: 113 lies inside page
/// 57, the others on the boundary between two b-tree pages (57|58, 60|61,
/// 85|86). Pages are 1 KiB and clusters 512 bytes. Most of the other pages of
/// this fixture are overflow pages, whose payload nothing in the file checks.
const SQLITE_CUTS: [usize; 4] = [113, 114, 120, 170];

/// SQLite: the length is `page_size * page_count` from the header, so the
/// geometry of a split is fixed by the head alone.
#[test]
fn d152_sqlite_split_database_is_stitched_and_verified() {
    let file = fixture("d137_autovac.sqlite");
    for cut in SQLITE_CUTS {
        let report = scan_image(split_image(&file, cut, 0), FileType::Sqlite);
        assert_stitched(
            &format!("sqlite cut {cut}"),
            &file,
            cut,
            &report,
            Validity::Verified,
        );
    }
}

#[test]
fn d152_sqlite_with_a_missing_cluster_is_not_stitched() {
    let file = fixture("d137_autovac.sqlite");
    for cut in SQLITE_CUTS {
        let report = scan_image(split_image(&file, cut, 1), FileType::Sqlite);
        assert_not_stitched(&format!("sqlite cut {cut}"), &file, &report);
    }
}

/// The top-level boxes of an MP4 file: type, start and end.
/// D-805: a split database is complete by its page count, and a split MP4 by
/// its boxes, so the carve could write them at once. With `--recover index`
/// they wait, and the reassembled file takes the place.
#[test]
fn d805_a_complete_carve_waits_for_index_reassembly() {
    for (name, kind, cut) in [
        ("d137_wal.sqlite", FileType::Sqlite, 8),
        ("d142_h264.mp4", FileType::Mp4, 10),
    ] {
        let file = fixture(name);
        let image = split_image(&file, cut, 0);
        let run = |index: bool| {
            let mut report = scan_with(image.clone(), kind, |opts| {
                opts.fragment_recovery = false;
                opts.index_reassembly = index;
            });
            assert_eq!(report.files.len(), 1, "{name}: {:#?}", report.files);
            report.files.remove(0)
        };
        let carved = run(false);
        assert_eq!(carved.status, Status::Complete, "{name}");
        let joined = run(true);
        assert_eq!(joined.path, carved.path, "{name}");
        assert_eq!(joined.sha256, lazare::util::sha256_hex(&file), "{name}");
    }
}

fn mp4_boxes(data: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut boxes = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
        if size < 8 || pos + size > data.len() {
            break;
        }
        boxes.push((kind, pos, pos + size));
        pos += size;
    }
    boxes
}

/// A cut about 1 KiB into the media data, so the junction lies inside a video
/// sample and video samples follow it.
fn mp4_cut(data: &[u8]) -> usize {
    let (_, start, _) = *mp4_boxes(data)
        .iter()
        .find(|(kind, _, _)| kind == b"mdat")
        .unwrap();
    (start + 1024).div_ceil(CLUSTER)
}

/// MP4 has no checksum and Lazare does not decode video, so a stitch stays
/// `structural` and is accepted only because H.264/H.265 samples that follow
/// the junction walk as exact NAL units.
#[test]
fn d152_mp4_split_files_are_stitched_as_structural() {
    // `moov` before `mdat`: the head fixes the length. `moov` after `mdat`:
    // the end is the end of the `moov` box.
    for (name, file) in [
        ("faststart", "d142_h264.mp4"),
        ("moov-last", "d142_h265.mp4"),
    ] {
        let file = fixture(file);
        let cut = mp4_cut(&file);
        let report = scan_image(split_image(&file, cut, 0), FileType::Mp4);
        assert_stitched(name, &file, cut, &report, Validity::Structural);
    }
}

#[test]
fn d152_mp4_with_a_missing_cluster_is_not_stitched() {
    for (name, file) in [
        ("faststart", "d142_h264.mp4"),
        ("moov-last", "d142_h265.mp4"),
    ] {
        let file = fixture(file);
        let cut = mp4_cut(&file);
        let report = scan_image(split_image(&file, cut, 1), FileType::Mp4);
        assert_not_stitched(name, &file, &report);
    }
}

/// A complete file with nothing between its clusters is the ordinary carve and
/// stays one: B-06 must not touch it, and must not replace it with a stitch.
#[test]
fn d152_contiguous_files_are_not_replaced_by_a_stitch() {
    let cases: Vec<(&str, FileType, &str)> = vec![
        ("zip", FileType::Zip, "d142_deflate.zip"),
        ("docx", FileType::Docx, "d137_libreoffice.docx"),
        ("rar4", FileType::Rar, "d142_rar4.rar"),
        ("sqlite", FileType::Sqlite, "d137_autovac.sqlite"),
        ("mp4", FileType::Mp4, "d142_h264.mp4"),
        ("mp4 moov-last", FileType::Mp4, "d142_h265.mp4"),
    ];
    for (name, kind, file) in cases {
        let file = fixture(file);
        let image = fat32_with_pieces(SECTORS, SPC, &[(0, &file)]);
        let report = scan_image(image, kind);
        assert!(stitched(&report).is_empty(), "{name}: {:#?}", report.files);
        let original = lazare::util::sha256_hex(&file);
        let carved: Vec<_> = report
            .files
            .iter()
            .filter(|f| f.sha256 == original && f.source == "carve")
            .collect();
        assert_eq!(carved.len(), 1, "{name}: {:#?}", report.files);
    }
}

/// `[A1][X1][A2][X2]`: the first `cut_a` clusters of `a`, the first `cut_x`
/// of another file, the rest of `a`, the rest of the other file. The gap in
/// front of `a`'s tail is `x`'s first clusters, the way two files fragment
/// into each other on a real volume.
fn interleaved_image(a: &[u8], cut_a: usize, x: &[u8], cut_x: usize) -> Vec<u8> {
    let (a1, a2) = a.split_at(cut_a * CLUSTER);
    let (x1, x2) = x.split_at(cut_x * CLUSTER);
    let a2_at = cut_a + cut_x;
    let x2_at = a2_at + a2.len().div_ceil(CLUSTER);
    fat32_with_pieces(
        SECTORS,
        SPC,
        &[(0, a1), (cut_a, x1), (a2_at, a2), (x2_at, x2)],
    )
}

/// `a` is recovered exactly from an image in which another file's clusters
/// lie in the gap, and nothing else B-06 emits is wrong: every stitch is one
/// of the two files.
#[test]
fn d152_interleaved_files_are_stitched_exactly() {
    // The gap clusters of the types that declare their length have to be
    // filler or start another file, so those cases leave one cluster of the
    // other file in the gap; the types that search for a footer rank a gap of
    // other data lower and take two (more than that is B-06's usual limit:
    // only the best 32 joins of a head are tried).
    let cases: [(&str, FileType, &str, usize, &str, usize, Validity); 8] = [
        (
            "docx",
            FileType::Docx,
            "d137_libreoffice.docx",
            5,
            "d137_pydocx.docx",
            2,
            Validity::Verified,
        ),
        (
            "xlsx",
            FileType::Xlsx,
            "d137_openpyxl.xlsx",
            10,
            "d142_pptx.pptx",
            1,
            Validity::Verified,
        ),
        (
            "pptx",
            FileType::Pptx,
            "d142_pptx.pptx",
            20,
            "d137_libreoffice.docx",
            2,
            Validity::Verified,
        ),
        (
            "zip",
            FileType::Zip,
            "d142_deflate.zip",
            3,
            "d142_rar4.rar",
            1,
            Validity::Verified,
        ),
        (
            "rar4",
            FileType::Rar,
            "d142_rar4.rar",
            4,
            "d142_deflate.zip",
            1,
            Validity::Verified,
        ),
        (
            "sqlite",
            FileType::Sqlite,
            "d137_autovac.sqlite",
            113,
            "d137_wal.sqlite",
            1,
            Validity::Verified,
        ),
        (
            "mp4 index first",
            FileType::Mp4,
            "d142_h264.mp4",
            6,
            "d142_h265.mp4",
            1,
            Validity::Structural,
        ),
        (
            "mp4 index last",
            FileType::Mp4,
            "d142_h265.mp4",
            3,
            "d142_h264.mp4",
            1,
            Validity::Structural,
        ),
    ];
    for (name, kind, a, cut_a, x, cut_x, label) in cases {
        let (a, x) = (fixture(a), fixture(x));
        let report = scan_image(interleaved_image(&a, cut_a, &x, cut_x), kind);
        let rows = stitched(&report);
        let expected = lazare::util::sha256_hex(&a);
        let other = lazare::util::sha256_hex(&x);
        assert!(
            rows.iter()
                .any(|f| f.sha256 == expected && f.validity == label),
            "{name}: the file was not stitched exactly: {:#?}",
            report.files
        );
        assert!(
            rows.iter()
                .all(|f| f.sha256 == expected || f.sha256 == other),
            "{name}: a stitch is neither file: {:#?}",
            report.files
        );
    }
}

/// SQLite and MP4 stitches say what proved them.
#[test]
fn d152_sqlite_and_mp4_stitches_carry_their_evidence() {
    let first = fat32_first_free_offset_spc(SECTORS, SPC) as u64;
    // The published schema has to allow what the scanner emits.
    let schema: serde_json::Value = serde_json::from_slice(
        &std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/report.schema.json"))
            .unwrap(),
    )
    .unwrap();
    let methods = schema
        .pointer("/$defs/join_evidence/properties/method/enum")
        .and_then(|methods| methods.as_array())
        .expect("the schema lists the join methods");
    let cases = [
        (
            "sqlite_page_walk",
            FileType::Sqlite,
            "d137_autovac.sqlite",
            113,
        ),
        ("mp4_nal_walk", FileType::Mp4, "d142_h264.mp4", 6),
        ("mp4_nal_walk", FileType::Mp4, "d142_h265.mp4", 3),
    ];
    for (method, kind, file, cut) in cases {
        let file = fixture(file);
        let report = scan_image(split_image(&file, cut, 0), kind);
        let rows = stitched(&report);
        assert_eq!(rows.len(), 1, "{method}: {:#?}", report.files);
        let evidence = rows[0]
            .join
            .as_ref()
            .expect("a stitch of this type has evidence");
        assert_eq!(evidence.method, method);
        assert!(
            methods.iter().any(|allowed| allowed == method),
            "{method} is not in the report schema"
        );
        assert!(evidence.unique, "{method}: only one stitch passes");
        assert_eq!(evidence.cut, first + (cut * CLUSTER) as u64);
        assert_eq!(evidence.gap_clusters, GAP as u64);
        assert_eq!(evidence.tail_start, evidence.cut + (GAP * CLUSTER) as u64);
        assert!(rows[0].join_alternatives.is_none());
    }
}

/// What cannot be proven is not stitched. Lazare does not decode video or
/// decompress RAR data, so a stitched MP4 needs a checked video sample behind
/// the junction, and an archive needs a CRC over every entry.
#[test]
fn d152_stitches_that_cannot_be_proven_are_not_emitted() {
    // The cut lies in the last video sample of the file: nothing after the
    // junction is checked.
    let mp4 = fixture("d142_h264.mp4");
    let last_sample_cluster = 32;
    let report = scan_image(split_image(&mp4, last_sample_cluster, 0), FileType::Mp4);
    assert_not_stitched("mp4 junction in the last sample", &mp4, &report);

    // Archives with entries that are not checked: bzip2 in a ZIP file,
    // compressed data in a RAR file.
    let cases = [
        ("bzip2 zip", FileType::Zip, "d142_bzip2.zip", 2),
        ("packed rar", FileType::Rar, "d142_rar5_packed.rar", 4),
    ];
    for (name, kind, file, cut) in cases {
        let file = fixture(file);
        let report = scan_image(split_image(&file, cut, 0), kind);
        assert_not_stitched(name, &file, &report);
    }
}

/// Cuts of `d137_autovac.sqlite` at which, with one cluster of the tail
/// missing, a stitch passed the page walk and was labelled `verified` before
/// D-152 asked for checked pages at the junction: the swallowed gap or the
/// skipped cluster fell inside overflow pages, whose payload no walk reads.
const SQLITE_FALSE_STITCHES: [usize; 23] = [
    24, 25, 26, 27, 29, 31, 55, 56, 77, 78, 83, 85, 87, 89, 91, 94, 95, 96, 97, 99, 101, 162, 167,
];

#[test]
fn d152_sqlite_junctions_against_unchecked_pages_are_not_stitched() {
    let file = fixture("d137_autovac.sqlite");
    for cut in SQLITE_FALSE_STITCHES {
        let image = try_split_image(&file, cut, 1).expect("data on both sides");
        let report = scan_image(image, FileType::Sqlite);
        assert_not_stitched(&format!("sqlite cut {cut}"), &file, &report);
    }
    // Page 56 is an overflow page: with the tail whole the junction is right,
    // but nothing proves it, so the database stays a partial carve.
    let report = scan_image(split_image(&file, 112, 0), FileType::Sqlite);
    assert_not_stitched("sqlite cut 112", &file, &report);
}

/// What B-06 may never do is stitch the wrong bytes. Every fixture is cut at
/// cluster boundaries. With the tail whole, whatever is stitched has to be the
/// original file; with the first cluster of the tail missing, no stitch can be
/// right and none may be emitted. Recall may be partial, precision may not.
fn assert_precise(name: &str, kind: FileType, file: &[u8], stride: usize) -> usize {
    let original = lazare::util::sha256_hex(file);
    let mut scans = 0;
    for cut in (1..file.len().div_ceil(CLUSTER)).step_by(stride) {
        if let Some(image) = try_split_image(file, cut, 0) {
            scans += 1;
            let report = scan_image(image, kind);
            for row in stitched(&report) {
                assert_eq!(
                    row.sha256, original,
                    "{name} cut {cut}: a stitch that is not the file: {:#?}",
                    report.files
                );
            }
        }
        if let Some(image) = try_split_image(file, cut, 1) {
            scans += 1;
            let report = scan_image(image, kind);
            assert!(
                stitched(&report).is_empty(),
                "{name} cut {cut}: stitched although a cluster is missing: {:#?}",
                report.files
            );
        }
    }
    scans
}

/// Every fixture B-06 stitches, and the step between the cuts of the default
/// sweep (the full one takes every cut).
const SWEEP: [(&str, FileType, &str, usize); 14] = [
    ("zip", FileType::Zip, "d142_deflate.zip", 1),
    ("bzip2 zip", FileType::Zip, "d142_bzip2.zip", 1),
    ("docx", FileType::Docx, "d137_libreoffice.docx", 1),
    ("pydocx", FileType::Docx, "d137_pydocx.docx", 1),
    ("xlsx", FileType::Xlsx, "d137_openpyxl.xlsx", 2),
    ("pptx", FileType::Pptx, "d142_pptx.pptx", 4),
    ("rar4", FileType::Rar, "d142_rar4.rar", 1),
    ("rar5", FileType::Rar, "d142_rar5.rar", 1),
    ("packed rar5", FileType::Rar, "d142_rar5_packed.rar", 2),
    ("autovacuum", FileType::Sqlite, "d137_autovac.sqlite", 3),
    ("wal", FileType::Sqlite, "d137_wal.sqlite", 3),
    ("b-tree", FileType::Sqlite, "d152_btree.sqlite", 3),
    ("h264", FileType::Mp4, "d142_h264.mp4", 2),
    ("h265", FileType::Mp4, "d142_h265.mp4", 2),
];

/// Scans every fixture of `kinds` and returns how many scans that took, so
/// that a sweep which found no fixture cannot pass for a precise one.
fn sweep(kinds: &[FileType], every_cut: bool) -> usize {
    SWEEP
        .iter()
        .filter(|(_, kind, _, _)| kinds.contains(kind))
        .map(|&(name, kind, file, stride)| {
            assert_precise(
                name,
                kind,
                &fixture(file),
                if every_cut { 1 } else { stride },
            )
        })
        .sum()
}

#[test]
fn d152_zip_family_stitches_are_never_wrong() {
    let scans = sweep(
        &[
            FileType::Docx,
            FileType::Xlsx,
            FileType::Pptx,
            FileType::Zip,
        ],
        false,
    );
    assert!(scans >= 200, "{scans} scans");
}

#[test]
fn d152_rar_stitches_are_never_wrong() {
    let scans = sweep(&[FileType::Rar], false);
    assert!(scans >= 30, "{scans} scans");
}

#[test]
fn d152_sqlite_stitches_are_never_wrong() {
    let scans = sweep(&[FileType::Sqlite], false);
    assert!(scans >= 200, "{scans} scans");
}

#[test]
fn d152_mp4_stitches_are_never_wrong() {
    let scans = sweep(&[FileType::Mp4], false);
    assert!(scans >= 50, "{scans} scans");
}

/// The sweeps above on every cut of every fixture (about a minute).
#[test]
#[ignore = "scans every cut of every fixture; run with --ignored"]
fn d152_every_cut_of_every_fixture_is_precise() {
    let scans = sweep(&FileType::all(), true);
    assert!(scans >= 1200, "{scans} scans");
}

/// `--verified-only` keeps what B-06 stitches to the same standard as what it
/// carves (D-152): an MP4 stitch is `structural` and a stitch with a rival is
/// `suspect`, so neither is written.
#[test]
fn d152_verified_only_withholds_stitches_that_are_not_verified() {
    let mp4 = fixture("d142_h264.mp4");
    let image = split_image(&mp4, mp4_cut(&mp4), 0);
    let all = scan_image(image.clone(), FileType::Mp4);
    assert_eq!(stitched(&all).len(), 1, "{:#?}", all.files);
    let report = scan_with(image.clone(), FileType::Mp4, |opts| {
        opts.verified_only = true;
    });
    assert!(stitched(&report).is_empty(), "{:#?}", report.files);
    // The carved prefix is withheld, and so is the stitch that replaces it.
    let carve_only = scan_with(image, FileType::Mp4, |opts| {
        opts.verified_only = true;
        opts.fragment_recovery = false;
    });
    assert_eq!(
        report.stats.skipped_verified_only,
        carve_only.stats.skipped_verified_only + 1
    );

    // A stitch that is verified stays.
    let docx = fixture("d137_libreoffice.docx");
    let report = scan_with(split_image(&docx, 5, 0), FileType::Docx, |opts| {
        opts.verified_only = true;
    });
    assert_eq!(stitched(&report).len(), 1, "{:#?}", report.files);
    assert_eq!(report.stats.skipped_verified_only, 0);
}

/// The D-137 databases are mostly overflow pages, which a stitch cannot be
/// proven against. An ordinary database, whose pages are b-tree pages, is
/// stitched at nearly every cut (all but the first few clusters, which are
/// shorter than a head can be).
#[test]
fn d152_an_ordinary_database_is_stitched_at_almost_every_cut() {
    let file = fixture("d152_btree.sqlite");
    let original = lazare::util::sha256_hex(&file);
    let (mut cuts, mut exact) = (0, 0);
    for cut in (5..file.len().div_ceil(CLUSTER)).step_by(3) {
        let Some(image) = try_split_image(&file, cut, 0) else {
            continue;
        };
        cuts += 1;
        let report = scan_image(image, FileType::Sqlite);
        if stitched(&report).iter().any(|row| row.sha256 == original) {
            exact += 1;
        }
    }
    assert!(cuts >= 40, "{cuts} cuts");
    assert!(exact * 10 >= cuts * 9, "{exact} of {cuts} cuts stitched");
}
