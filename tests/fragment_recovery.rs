//! B-06 acceptance coverage for the S12 interleaved-fragment scenario.

mod common;

use common::{
    assert_one_file_per_header, chunk, fat32_first_free_offset_spc, fat32_interleaved,
    fat32_volume_sectors_spc, fat32_with_pieces, jpeg_with_cluster_split, pdf_with_cluster_split,
    png_1x1, png_with_cluster_split, scan_options, MemSource,
};
use lazare::fs;
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode};
use lazare::signatures::{FileType, Status, Validation, ValidationMode, Validity};
use std::collections::HashSet;
use std::fs as std_fs;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;

const CLUSTER: usize = 4096;

fn run_bgc(
    image: Vec<u8>,
    opts: &lazare::scan::ScanOptions,
) -> (TempDir, lazare::scan::ScanReport) {
    let src = MemSource::new(image);
    let fs_info = fs::detect(&src, src.len(), None, None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ctx = ScanContext {
        argv: vec!["fragment-recovery-test".to_string()],
        ..Default::default()
    };
    let volumes = std::slice::from_ref(&fs_info);
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &src,
        image: "s12.img",
        image_identity: None,
        image_len: src.len(),
        volumes,
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let report = run_scan(&input, opts, &ctx).unwrap();
    (dir, report)
}

// H-34: this scenario intentionally keeps all S12 assertions together; test-only length is outside A-10.
#[test]
#[allow(clippy::too_many_lines)]
fn s12_interleaved_fragments_are_recovered_exactly() {
    let cases = [
        ("jpeg", FileType::Jpeg, jpeg_with_cluster_split(CLUSTER)),
        ("png", FileType::Png, png_with_cluster_split(CLUSTER)),
        ("pdf", FileType::Pdf, pdf_with_cluster_split(CLUSTER)),
    ];

    for (name, kind, file_a) in cases {
        // Use a second, distinct file of the same type so a splice can be
        // detected by hash.  The fixtures differ only in filler bytes.
        let file_b = match kind {
            FileType::Jpeg => {
                let mut b = file_a.clone();
                b[10] = b'X';
                b
            }
            FileType::Png => {
                let mut b = file_a.clone();
                // Change a tEXt filler byte, leaving chunk CRCs to be fixed.
                let pos = b.windows(7).position(|w| w == b"Comment").unwrap() + 7;
                b[pos] = b'B';
                let len = u32::from_be_bytes(b[33..37].try_into().unwrap()) as usize;
                let mut hasher = crc32fast::Hasher::new();
                hasher.update(&b[37..41]);
                hasher.update(&b[41..41 + len]);
                let crc = hasher.finalize().to_be_bytes();
                b[41 + len..45 + len].copy_from_slice(&crc);
                b
            }
            FileType::Pdf => {
                let mut b = file_a.clone();
                b[20] = b'X';
                b
            }
            // The other types have their own B-06 coverage in `fragment_kinds.rs`
            // (D-152); the S12 fixtures here are the two-cluster JPEG/PNG/PDF files.
            FileType::Docx
            | FileType::Xlsx
            | FileType::Sqlite
            | FileType::Pptx
            | FileType::Mp4
            | FileType::Zip
            | FileType::Rar
            | FileType::Custom => unreachable!(),
        };
        assert_ne!(
            file_a, file_b,
            "{name}: fixtures must be distinct for splice detection"
        );

        let image = fat32_interleaved(&file_a, &file_b, CLUSTER);
        let mut opts = scan_options(vec![kind], ScanMode::Auto);
        opts.min_size = 1;
        opts.fragment_recovery = true;
        // B-06 always deep-validates its stitches; this setting only controls
        // ordinary contiguous carves.
        opts.validate = ValidationMode::Structure;
        let (_dir, report) = run_bgc(image, &opts);

        let hashes: HashSet<_> = report.files.iter().map(|f| f.sha256.clone()).collect();
        let expected_a = lazare::util::sha256_hex(&file_a);
        let expected_b = lazare::util::sha256_hex(&file_b);
        assert!(
            hashes.contains(&expected_a),
            "{name}: file A not recovered exactly: {:#?}",
            report.files
        );
        assert!(
            hashes.contains(&expected_b),
            "{name}: file B not recovered exactly: {:#?}",
            report.files
        );

        // H-29: A always needs stitching. For PDF, B's contiguous carve also
        // contains A's trailer, so its multiple-EOF signal forces a B-06 join
        // even though the legacy deep validator accepts that splice.
        let stitched: Vec<_> = report
            .files
            .iter()
            .filter(|f| f.source == lazare::scan::file_source::JOINED)
            .collect();
        let expected_stitched = if kind == FileType::Pdf { 2 } else { 1 };
        assert_eq!(
            stitched.len(),
            expected_stitched,
            "{name}: unexpected stitched outputs: {:#?}",
            report.files
        );
        assert!(
            stitched
                .iter()
                .all(|f| f.sha256 == expected_a || f.sha256 == expected_b),
            "{name}: a stitch did not reproduce an original file"
        );
        for file in stitched {
            assert_eq!(file.status, Status::Complete);
            // H-29 supersedes the stage-1 PDF lexical exception: a stitch is
            // only emitted when the authoritative label is `verified`.
            assert_eq!(file.validity, Validity::Verified);
            // H-19 stage 2: a complete stitched PDF passes the bounded
            // xref/trailer/catalog checks and is Decoded; B-06 still requires
            // deep validation for every type.
            assert_eq!(
                file.validation,
                Validation::Decoded,
                "{name}: unexpected validation for B-06 stitch"
            );
            if kind == FileType::Pdf {
                assert!(
                    file.notes.iter().any(|n| n
                        .contains("PDF cross-reference, trailer, size and catalog checks passed")),
                    "{name}: PDF B-06 stitch missing structural validation note: {:?}",
                    file.notes
                );
            }
            assert_eq!(file.fragments.len(), 2);
            assert!(file.fragments[0].len > 0);
            assert!(file.fragments[1].len > 0);
            assert!(file.checks.unwrap_or(0) > 0, "{name}: missing check count");
            assert!(
                file.alternatives.unwrap_or(0) > 0,
                "{name}: missing alternatives count"
            );
            assert!(
                file.confidence.unwrap_or(0) > 0,
                "{name}: missing confidence"
            );
            assert!(
                file.notes.iter().any(|n| n.contains("fragment recovery")),
                "{name}: B-06 note missing"
            );
        }

        if kind != FileType::Pdf {
            let contiguous = report
                .files
                .iter()
                .find(|f| f.sha256 == expected_b)
                .unwrap_or_else(|| panic!("{name}: file B missing from report"));
            assert_eq!(
                contiguous.source, "carve",
                "{name}: file B should not be stitched"
            );
            assert!(contiguous.fragments.is_empty());
            assert_eq!(contiguous.validity, Validity::Structural);
        }
        assert!(
            report
                .files
                .iter()
                .all(|f| f.validation != Validation::Decoded
                    || f.source == lazare::scan::file_source::JOINED),
            "{name}: only stitched files may claim decode validation"
        );
    }
}

/// D-798: a part that was not checked lowers the label of a joined file. It
/// says nothing against the join, so the file is still recovered.
#[test]
fn d798_split_linearized_pdf_is_joined_and_structural() {
    let mut file = pdf_with_cluster_split(CLUSTER);
    let first = format!(
        "\n3 0 obj\n<< /Linearized 1 /L {} /N 1 >>\nendobj\n%",
        file.len()
    );
    // Inside the comment that fills the first cluster.
    file[12..12 + first.len()].copy_from_slice(first.as_bytes());
    let mut other = pdf_with_cluster_split(CLUSTER);
    other[20] = b'X';

    let mut opts = scan_options(vec![FileType::Pdf], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    let (_dir, report) = run_bgc(fat32_interleaved(&file, &other, CLUSTER), &opts);
    let label = |bytes: &[u8]| {
        let sha256 = lazare::util::sha256_hex(bytes);
        let row = report.files.iter().find(|f| f.sha256 == sha256);
        let row = row.unwrap_or_else(|| panic!("not recovered: {:#?}", report.files));
        assert_eq!(row.source, lazare::scan::file_source::JOINED);
        (row.validity, row.validity_reason.clone())
    };
    assert_eq!(
        label(&file),
        (Validity::Structural, "not_checked:linearization".into())
    );
    assert_eq!(label(&other).0, Validity::Verified);
}

/// D-805: files are written during the carve, but not one that a join may
/// still replace: the join gets its number, and no other file is left.
#[test]
fn d805_a_join_takes_the_place_of_the_carve_it_replaces() {
    let whole = corpus_png("png_05_1bit_400x300.png");
    let jpeg = jpeg_with_cluster_split(CLUSTER);
    let png = png_with_cluster_split(CLUSTER);
    let mut damaged = whole[CLUSTER..].to_vec();
    damaged[1] ^= 1;
    // Two whole files around two split ones, each with a cluster of zeros
    // in the middle. The JPEG is "complete" up to its end marker even so. The
    // last PNG is complete too, but a chunk checksum is wrong; the right
    // rest of it follows.
    let image = fat32_with_pieces(
        8192,
        8,
        &[
            (0, &whole),
            (10, &jpeg[..CLUSTER]),
            (12, &jpeg[CLUSTER..]),
            (20, &png[..CLUSTER]),
            (22, &png[CLUSTER..]),
            (30, &whole),
            (40, &whole[..CLUSTER]),
            (41, &damaged),
            (44, &whole[CLUSTER..]),
        ],
    );
    let first = fat32_first_free_offset_spc(8192, 8) as u64;
    let run = |join: bool, complete_only: bool| {
        let mut opts = scan_options(vec![FileType::Jpeg, FileType::Png], ScanMode::Auto);
        opts.min_size = 1;
        opts.fragment_recovery = join;
        opts.complete_only = complete_only;
        opts.validate = ValidationMode::Decode;
        let (dir, report) = run_bgc(image.clone(), &opts);
        assert_one_file_per_header(dir.path(), &report);
        let rows = report.files.iter().map(|f| {
            let cluster = (f.offset - first) / CLUSTER as u64;
            (f.seq, cluster, !f.fragments.is_empty())
        });
        rows.collect::<Vec<_>>()
    };
    let carved = run(false, false);
    let expected = [
        (1, 0, false),
        (2, 10, false),
        (3, 20, false),
        (4, 30, false),
        (5, 40, false),
    ];
    assert_eq!(carved, expected);
    let joined = run(true, false);
    let expected = [
        (1, 0, false),
        (2, 10, true),
        (3, 20, true),
        (4, 30, false),
        (5, 40, true),
    ];
    assert_eq!(joined, expected);
    // The truncated head of the first PNG is not kept, so its join has no
    // number to take and comes after the others.
    let added = run(true, true);
    let expected = [
        (1, 0, false),
        (2, 10, true),
        (3, 30, false),
        (4, 40, true),
        (5, 20, true),
    ];
    assert_eq!(added, expected);
}

#[test]
fn invalid_bgc_limits_are_rejected() {
    let file = jpeg_with_cluster_split(CLUSTER);
    let image = fat32_interleaved(&file, &file, CLUSTER);
    let src = MemSource::new(image);
    let fs_info = fs::detect(&src, src.len(), None, None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let volumes = std::slice::from_ref(&fs_info);
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &src,
        image: "s12.img",
        image_identity: None,
        image_len: src.len(),
        volumes,
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    opts.max_gap = 0;
    assert!(run_scan(&input, &opts, &ScanContext::default()).is_err());
}

fn assert_incomplete(report: &lazare::scan::ScanReport, code: &str) {
    let warning = report
        .warnings
        .iter()
        .find(|w| w.code == code)
        .unwrap_or_else(|| panic!("expected {code}, got {:?}", report.warnings));
    assert!(
        warning.incomplete(),
        "{code} must be an incomplete-work warning"
    );
}

#[test]
fn h29_work_unit_limit_is_authoritative_and_deterministic() {
    let file = jpeg_with_cluster_split(CLUSTER);
    let image = fat32_interleaved(&file, &file, CLUSTER);
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    opts.validate = ValidationMode::Structure;
    opts.max_frag_candidates = 1;
    opts.threads = 1;

    let (_dir, report) = run_bgc(image, &opts);
    assert_incomplete(&report, "FRAGMENT_CANDIDATE_LIMIT");
    assert!(!report.nondeterministic_stop);
}

#[test]
fn h29_wall_clock_safety_net_is_flagged_as_nondeterministic() {
    let file = jpeg_with_cluster_split(CLUSTER);
    let image = fat32_interleaved(&file, &file, CLUSTER);
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    opts.validate = ValidationMode::Structure;
    opts.frag_time_limit = Duration::from_nanos(1);
    opts.threads = 1;

    let (_dir, report) = run_bgc(image, &opts);
    assert_incomplete(&report, "FRAGMENT_TIME_LIMIT");
    assert!(report.nondeterministic_stop);
}

#[test]
fn h29_fragment_work_limit_exits_three() {
    let file = jpeg_with_cluster_split(CLUSTER);
    let image = fat32_interleaved(&file, &file, CLUSTER);
    let dir = tempfile::tempdir().unwrap();
    let image_path = dir.path().join("fragment.img");
    let report_path = dir.path().join("report.json");
    std_fs::write(&image_path, image).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image_path.to_str().unwrap(),
            "-o",
            dir.path().join("out").to_str().unwrap(),
            "--quiet",
            "--types",
            "jpeg",
            "--min-size",
            "1",
            "--recover=fragments",
            "--fragment-max-candidates",
            "1",
            "--threads",
            "1",
            "--json-report",
            report_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(3),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&std_fs::read(&report_path).unwrap()).unwrap();
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "FRAGMENT_CANDIDATE_LIMIT"));
    assert_eq!(report["nondeterministic_stop"], false);
}

/// H-17 residual: the S-B06 fixtures stop before either B-06 budget binds, so
/// use a hostile layout with many distinct heads and valid footers instead.
fn hostile_fragment_image(heads: usize) -> Vec<u8> {
    const HEADS: usize = 64;
    const SPC: u8 = 8;
    assert!(heads <= HEADS);
    let mut image = fat32_volume_sectors_spc(2048, SPC);
    let fat_sectors = (2048u64 * 4 + 1024).div_ceil(512) as usize;
    let first_free = (1 + fat_sectors) * 512 + CLUSTER;
    let file = jpeg_with_cluster_split(CLUSTER);
    let tail = &file[CLUSTER..];
    assert!(tail.len() <= CLUSTER);
    let mut offset = first_free;
    for index in 0..heads {
        let mut head = file[..CLUSTER].to_vec();
        head[6] = (index + 1) as u8;
        image[offset..offset + CLUSTER].copy_from_slice(&head);
        offset += CLUSTER;
        offset += CLUSTER; // the gap remains zero-filled
        image[offset..offset + tail.len()].copy_from_slice(tail);
        offset += CLUSTER;
    }
    assert!(offset <= image.len());
    image
}

/// D-811: the end marker of a file may begin in the gap in front of its tail,
/// when the gap ends in the same bytes. The four zero bytes at the start of a
/// PNG `IEND` chunk are split here, and the gap is filled with zeros.
#[test]
fn d811_an_end_marker_split_by_a_zero_gap_is_found() {
    let base = png_1x1();
    let mut text = b"Comment\0".to_vec();
    text.resize(CLUSTER - 1 - base.len(), b'P');
    let mut file = base[..33].to_vec();
    file.extend(chunk(b"tEXt", &text));
    file.extend(&base[33..]);
    let (head, tail) = file.split_at(CLUSTER);
    assert_eq!(tail, b"\0\0\0IEND\xAE\x42\x60\x82");
    let mut opts = scan_options(vec![FileType::Png], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    let image = fat32_with_pieces(2048, 8, &[(0, head), (2, tail)]);
    let (_dir, report) = run_bgc(image, &opts);
    let hashes: Vec<_> = report.files.iter().map(|f| f.sha256.as_str()).collect();
    assert_eq!(hashes, [lazare::util::sha256_hex(&file)]);
}

/// D-811: the units are spent on one head after the other, in image order. All
/// heads used to be probed first, and a limit below their number joined none.
#[test]
fn d811_a_work_limit_joins_the_first_head() {
    let file = jpeg_with_cluster_split(CLUSTER);
    let (head, tail) = file.split_at(CLUSTER);
    // The first cluster of a JPEG that is cut there.
    let mut cut: Vec<u8> = (0..CLUSTER).map(|i| (i * 37 % 251) as u8).collect();
    cut[..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    let mut pieces = vec![(0, head), (1, cut.as_slice()), (2, tail)];
    pieces.extend((3..60).map(|index| (index, cut.as_slice())));
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    opts.max_frag_candidates = 40;
    opts.frag_time_limit = Duration::from_secs(60);
    let (_dir, report) = run_bgc(fat32_with_pieces(2048, 8, &pieces), &opts);
    assert_incomplete(&report, "FRAGMENT_CANDIDATE_LIMIT");
    assert!(!report.nondeterministic_stop);
    let joined = report.files.iter().filter(|f| f.fragments.len() == 2);
    let hashes: Vec<_> = joined.map(|f| f.sha256.as_str()).collect();
    assert_eq!(hashes, [lazare::util::sha256_hex(&file)]);
}

#[test]
fn h17_fragment_limits_bind_on_a_hostile_layout() {
    let image = hostile_fragment_image(64);
    let mut capped = scan_options(vec![FileType::Jpeg], ScanMode::Auto);
    capped.min_size = 1;
    capped.fragment_recovery = true;
    capped.validate = ValidationMode::Structure;
    capped.max_frag_candidates = 1;
    capped.frag_time_limit = Duration::from_secs(60);
    capped.threads = 1;
    let (_dir, report) = run_bgc(image.clone(), &capped);
    assert_incomplete(&report, "FRAGMENT_CANDIDATE_LIMIT");
    assert!(!report.nondeterministic_stop);

    let mut timed = scan_options(vec![FileType::Jpeg], ScanMode::Auto);
    timed.min_size = 1;
    timed.fragment_recovery = true;
    timed.validate = ValidationMode::Structure;
    timed.max_frag_candidates = 10_000;
    timed.frag_time_limit = Duration::from_nanos(1);
    timed.threads = 1;
    let (_dir, report) = run_bgc(image.clone(), &timed);
    assert_incomplete(&report, "FRAGMENT_TIME_LIMIT");
    assert!(report.nondeterministic_stop);

    let mut roomy = scan_options(vec![FileType::Jpeg], ScanMode::Auto);
    roomy.min_size = 1;
    roomy.fragment_recovery = true;
    roomy.validate = ValidationMode::Structure;
    roomy.max_frag_candidates = 10_000;
    roomy.frag_time_limit = Duration::from_secs(60);
    roomy.threads = 1;
    let (_dir, report) = run_bgc(image, &roomy);
    assert!(
        !report
            .warnings
            .iter()
            .any(|w| w.code.starts_with("FRAGMENT_")),
        "raised limits should not truncate the hostile scan: {:?}",
        report.warnings
    );
}

/// H-30: plant a PNG in two forward fragments, with `gap` free clusters
/// between them. The split falls inside an IDAT chunk and the gap bytes are
/// caller-supplied; the head ends at a cluster boundary.
fn fat32_png_bifragment(
    data: &[u8],
    split: usize,
    gap: usize,
    island: &[u8],
    live: bool,
) -> Vec<u8> {
    const TOTAL_SECTORS: u32 = 8192;
    let mut image = fat32_volume_sectors_spc(TOTAL_SECTORS, 8);
    let first = fat32_first_free_offset_spc(TOTAL_SECTORS, 8);
    let tail_offset = first + split * CLUSTER + gap * CLUSTER;
    assert!(island.len() >= gap * CLUSTER);
    image[first..first + split * CLUSTER].copy_from_slice(&data[..split * CLUSTER]);
    image[first + split * CLUSTER..tail_offset].copy_from_slice(&island[..gap * CLUSTER]);
    let tail = &data[split * CLUSTER..];
    image[tail_offset..tail_offset + tail.len()].copy_from_slice(tail);
    if live {
        // FAT starts after the one reserved sector in this fixture builder.
        let fat = 512;
        for i in 0..gap {
            let cluster = first / CLUSTER + split + i;
            let next = cluster + 1;
            image[fat + cluster * 4..fat + cluster * 4 + 4]
                .copy_from_slice(&(next as u32).to_le_bytes());
        }
    }
    image
}

fn h30_opts() -> lazare::scan::ScanOptions {
    let mut opts = scan_options(vec![FileType::Png], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    opts.validate = ValidationMode::Decode;
    opts
}

fn corpus_png(name: &str) -> Vec<u8> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/corpus/png");
    std_fs::read(root.join(name)).unwrap_or_else(|e| panic!("missing corpus fixture {name}: {e}"))
}

#[test]
fn h30_png_crc_join_recovers_random_and_other_png_gaps() {
    let cases = [
        ("png_03_grayscale_512x512.png", 9usize, 5usize),
        ("png_04_palette_600x400.png", 2, 16),
        ("png_01_rgba_640x480.png", 17, 3),
    ];
    let other = corpus_png("png_06_large_1200x800.png");
    for (name, split, gap) in cases {
        let data = corpus_png(name);
        for (kind, island) in [
            ("random", vec![0xA5u8; gap * CLUSTER]),
            ("other PNG", other[CLUSTER..(gap + 1) * CLUSTER].to_vec()),
        ] {
            let image = fat32_png_bifragment(&data, split, gap, &island, false);
            let (_dir, report) = run_bgc(image, &h30_opts());
            let joined = report
                .files
                .iter()
                .find(|f| f.source == lazare::scan::file_source::JOINED)
                .unwrap_or_else(|| panic!("{name}/{kind}: no B-06 join: {:#?}", report.files));
            assert_eq!(joined.sha256, lazare::util::sha256_hex(&data));
            assert_eq!(joined.validity, Validity::Verified);
            assert_eq!(joined.validation, Validation::Decoded);
            assert_eq!(joined.fragments.len(), 2);
            let join = joined.join.as_ref().expect("H-30 join evidence");
            assert_eq!(join.method, "png_chunk_crc");
            assert!(join.unique, "{name}/{kind}: expected one unique join");
            assert_eq!(join.gap_clusters, gap as u64);
            assert!(joined.join_alternatives.is_none());
        }
    }
}

#[test]
fn h30_controls_leave_intact_and_missing_pngs_unchanged() {
    let data = corpus_png("png_03_grayscale_512x512.png");
    let total = 8192u32;
    let first = fat32_first_free_offset_spc(total, 8);
    let mut intact = fat32_volume_sectors_spc(total, 8);
    intact[first..first + data.len()].copy_from_slice(&data);
    let (_dir, report) = run_bgc(intact, &h30_opts());
    assert!(
        report
            .files
            .iter()
            .all(|f| f.source != lazare::scan::file_source::JOINED),
        "intact PNG must not be joined"
    );

    let mut missing = fat32_volume_sectors_spc(total, 8);
    let head = 9 * CLUSTER;
    missing[first..first + head].copy_from_slice(&data[..head]);
    let (_dir, report) = run_bgc(missing, &h30_opts());
    assert!(
        report
            .files
            .iter()
            .all(|f| f.source != lazare::scan::file_source::JOINED
                || f.validity != Validity::Verified),
        "a missing tail must never be verified"
    );
    assert!(data.len() > 9 * CLUSTER);
}

/// D-631 (review S22): an allocated island between a PNG's head and its
/// tail is never read, and the PNG is not joined across it, in unallocated
/// mode. The old predicate tested `allocated`, which unallocated mode sets to
/// `false` for every row, so it could not fail; the test now checks the
/// bytes each row was cut from and the original's hash, against two
/// controls that show the PNG is joined when the island is free or when a
/// raw scan selects it.
#[test]
fn h30_live_island_is_not_read_in_unallocated_mode() {
    let data = corpus_png("png_03_grayscale_512x512.png");
    let want = lazare::util::sha256_hex(&data);
    let (split, gap) = (9usize, 5usize);
    let first = fat32_first_free_offset_spc(8192, 8) as u64;
    let island = first + (split * CLUSTER) as u64..first + ((split + gap) * CLUSTER) as u64;
    let reads_island = |file: &lazare::scan::CarvedFile| {
        let ranges: Vec<(u64, u64)> = if file.fragments.is_empty() {
            vec![(file.offset, file.offset + file.carved_size)]
        } else {
            file.fragments
                .iter()
                .map(|f| (f.offset, f.offset + f.len))
                .collect()
        };
        ranges
            .iter()
            .any(|&(start, end)| start < island.end && end > island.start)
    };
    let filler = vec![0x5Au8; gap * CLUSTER];

    // Controls: the PNG is joined across a free island, and across the
    // allocated one when a raw scan selects it.
    let free = fat32_png_bifragment(&data, split, gap, &filler, false);
    let (_dir, report) = run_bgc(free, &h30_opts());
    assert!(
        report.files.iter().any(|f| f.sha256 == want),
        "control: joined across a free island: {:#?}",
        report.files
    );
    let live = fat32_png_bifragment(&data, split, gap, &filler, true);
    let mut raw = h30_opts();
    raw.mode = ScanMode::Raw;
    let (_dir, report) = run_bgc(live.clone(), &raw);
    assert!(
        report.files.iter().any(|f| f.sha256 == want),
        "control: a raw scan joins it: {:#?}",
        report.files
    );

    let (_dir, report) = run_bgc(live, &h30_opts());
    for file in &report.files {
        assert!(
            !reads_island(file),
            "unallocated mode read the allocated island: {file:#?}"
        );
    }
    assert!(
        report.files.iter().all(|f| f.sha256 != want),
        "unallocated mode joined across an allocated island: {:#?}",
        report.files
    );
}

/// D-258 (tested by D-304): a CRC join's tail must lie in free space up to
/// its footer. With a cluster in the middle of the tail allocated, an
/// unallocated scan does not join it, though the tail's start and its footer
/// are both free.
#[test]
fn d258_png_crc_join_tail_must_be_free_up_to_its_footer() {
    let data = corpus_png("png_03_grayscale_512x512.png");
    let (split, gap) = (9usize, 5usize);
    let mut image = fat32_png_bifragment(&data, split, gap, &vec![0xA5u8; gap * CLUSTER], false);
    let (_dir, report) = run_bgc(image.clone(), &h30_opts());
    let want = lazare::util::sha256_hex(&data);
    assert!(
        report.files.iter().any(|f| f.sha256 == want),
        "control: the free tail is joined"
    );
    let first = fat32_first_free_offset_spc(8192, 8);
    let tail_start = first + (split + gap) * CLUSTER;
    let tail_end = tail_start + (data.len() - split * CLUSTER);
    // The first free cluster is cluster 3, one cluster after the data start.
    let data_start = first - CLUSTER;
    let middle = ((tail_start + tail_end) / 2 - data_start) / CLUSTER + 2;
    assert!(middle > (tail_start - data_start) / CLUSTER + 2);
    assert!(middle < (tail_end - 1 - data_start) / CLUSTER + 2);
    // FAT starts after the one reserved sector in this fixture builder.
    let fat = 512;
    image[fat + middle * 4..fat + middle * 4 + 4].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    let (_dir, report) = run_bgc(image, &h30_opts());
    assert!(
        report.files.iter().all(|f| f.sha256 != want),
        "a tail whose footer is allocated must not be joined: {:#?}",
        report.files
    );
}

/// D-624 (review R18): a chunk whose missing bytes appear twice yields two
/// CRC-valid geometries, but both give the original's bytes, so they are one
/// solution: one `verified` row with a unique join, not a `suspect` one with
/// two identical alternatives (as H-30 reported it before). Stitches with
/// other bytes still make the row `suspect` with every alternative listed;
/// the library test `d624_png_oracle_stitches_with_the_same_bytes_are_one_solution`
/// checks both, since no PNG gives two decodable stitches with other bytes.
#[test]
fn d624_png_crc_joins_with_the_same_bytes_are_one_verified_row() {
    let data = corpus_png("png_05_1bit_400x300.png");
    let split = 1;
    let gap = 1;
    let mut island = vec![0u8; gap * CLUSTER];
    let missing_len = (41 + 14992 + 4 - split * CLUSTER).min(CLUSTER);
    island[..missing_len].copy_from_slice(&data[split * CLUSTER..split * CLUSTER + missing_len]);
    let image = fat32_png_bifragment(&data, split, gap, &island, false);
    let (_dir, report) = run_bgc(image, &h30_opts());
    let joined = report
        .files
        .iter()
        .find(|f| f.source == lazare::scan::file_source::JOINED)
        .expect("the splice is reported");
    assert_eq!(joined.sha256, lazare::util::sha256_hex(&data));
    assert_eq!(joined.validity, Validity::Verified, "{joined:#?}");
    assert!(joined.join.as_ref().expect("join evidence").unique);
    assert!(joined.join_alternatives.is_none(), "{joined:#?}");
}

/// D-576: the shared PNG fixture refuses a cluster it cannot fill instead of
/// underflowing (clusters 57 to 64 used to pass its checked chain).
#[test]
#[should_panic(expected = "cluster is large enough for the PNG fixture")]
fn d576_png_split_fixture_refuses_a_cluster_below_65() {
    let _ = png_with_cluster_split(60);
}

#[test]
fn d576_png_split_fixture_accepts_its_smallest_cluster() {
    let png = png_with_cluster_split(65);
    assert!(png.len() > 65 + 16);
}

#[cfg(feature = "fuzzing")]
#[test]
fn h30_fuzz_helpers_are_smoke_tested() {
    lazare::scan::fuzz_png_crc_oracle(b"");
    lazare::scan::fuzz_png_crc_oracle(b"\x89PNG\r\n\x1a\nnot a PNG");
    let data = corpus_png("png_03_grayscale_512x512.png");
    lazare::scan::fuzz_png_crc_oracle(&data[..data.len().min(4096)]);
    lazare::scan::fuzz_fragment_join(&data[..data.len().min(4096)]);
}
