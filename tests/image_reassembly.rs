//! D-155: `--image-reassembly` joins JPEG and PNG files whose fragments are
//! separated by other data, by how well the picture continues across each
//! cluster boundary.

mod common;

use common::{assert_one_file_per_header, fat32_with_pieces, scan_options, MemSource};
use lazare::fs;
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanOptions, ScanReport};
use lazare::signatures::{FileType, ValidationMode, Validity};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const SPC: u8 = 8;
const CLUSTER: usize = 4096;
const SECTORS: u32 = 4096;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// Deterministic noise, standing in for compressed or encrypted data.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

/// Cuts `file` after each cluster count in `cuts` and lays the pieces out with
/// `gaps[i]` clusters of `filler` between piece `i` and piece `i + 1`.
fn scatter<'a>(
    file: &'a [u8],
    cuts: &[usize],
    gaps: &[usize],
    filler: &'a [u8],
) -> Vec<(usize, &'a [u8])> {
    assert_eq!(cuts.len(), gaps.len());
    let mut pieces = Vec::new();
    let mut at = 0;
    let mut start = 0;
    for (i, end) in cuts
        .iter()
        .map(|c| c * CLUSTER)
        .chain([file.len()])
        .enumerate()
    {
        let piece = &file[start..end];
        pieces.push((at, piece));
        at += piece.len().div_ceil(CLUSTER);
        if let Some(gap) = gaps.get(i) {
            let fill = &filler[..gap * CLUSTER];
            pieces.push((at, fill));
            at += gap;
        }
        start = end;
    }
    pieces
}

fn scan(image: Vec<u8>, opts: &ScanOptions) -> (TempDir, ScanReport) {
    let src = MemSource::new(image);
    let fs_info = fs::detect(&src, src.len(), None, None).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ctx = ScanContext {
        argv: vec!["image-reassembly-test".to_string()],
        ..Default::default()
    };
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &src,
        image: "d155.img",
        image_identity: None,
        image_len: src.len(),
        volumes: std::slice::from_ref(&fs_info),
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let report = run_scan(&input, opts, &ctx).unwrap();
    assert_one_file_per_header(dir.path(), &report);
    (dir, report)
}

fn options(kind: FileType, reassembly: bool) -> ScanOptions {
    let mut opts = scan_options(vec![kind], ScanMode::Auto);
    opts.min_size = 1;
    opts.fragment_recovery = true;
    opts.image_reassembly = reassembly;
    opts.max_fragments = 8;
    opts.validate = ValidationMode::Decode;
    opts
}

fn recovered<'a>(report: &'a ScanReport, file: &[u8]) -> Option<&'a lazare::scan::CarvedFile> {
    let want = lazare::util::sha256_hex(file);
    report.files.iter().find(|f| f.sha256 == want)
}

#[test]
fn d155_jpeg_fragments_far_apart_are_joined_and_labelled_suspect() {
    let filler = noise(16 * CLUSTER, 155);
    // Entropy-coded data of another JPEG, repeated to fill the gaps.
    let other = fixture("d155_other.jpg")[CLUSTER..].repeat(4);
    for name in ["d155_baseline.jpg", "d155_progressive.jpg"] {
        let file = fixture(name);
        // Two pieces eight clusters apart, then three pieces with the data
        // of another JPEG between them.
        let layouts: [(&[usize], &[usize], &[u8]); 2] =
            [(&[1], &[8], &filler), (&[1, 2], &[2, 1], &other)];
        for (cuts, gaps, fill) in layouts {
            let pieces = scatter(&file, cuts, gaps, fill);
            let image = fat32_with_pieces(SECTORS, SPC, &pieces);

            let (_dir, plain) = scan(image.clone(), &options(FileType::Jpeg, false));
            assert!(
                recovered(&plain, &file).is_none(),
                "{name} {cuts:?}: B-06 alone was not expected to join this layout"
            );

            let (_dir, report) = scan(image, &options(FileType::Jpeg, true));
            let entry = recovered(&report, &file)
                .unwrap_or_else(|| panic!("{name} {cuts:?}: not reassembled: {:#?}", report.files));
            assert_eq!(entry.validity, Validity::Suspect, "{name} {cuts:?}");
            assert_eq!(entry.fragments.len(), cuts.len() + 1, "{name} {cuts:?}");
            let join = entry.join.as_ref().unwrap();
            assert_eq!(join.method, "jpeg_boundary_match");
            assert!(!join.unique, "a JPEG join is never proved unique");
            assert!(entry.notes.iter().any(|n| n.contains("image reassembly")));
        }
    }
}

#[test]
fn d155_png_fragments_are_joined_and_proved_by_chunk_crcs() {
    let file = fixture("d155_photo.png");
    let filler = noise(16 * CLUSTER, 255);
    let pieces = scatter(&file, &[2, 5], &[6, 3], &filler);
    let image = fat32_with_pieces(SECTORS, SPC, &pieces);
    let (_dir, report) = scan(image, &options(FileType::Png, true));
    let entry = recovered(&report, &file)
        .unwrap_or_else(|| panic!("PNG not reassembled: {:#?}", report.files));
    assert_eq!(entry.validity, Validity::Verified);
    assert_eq!(entry.fragments.len(), 3);
    assert_eq!(entry.join.as_ref().unwrap().method, "png_boundary_match");
}

#[test]
fn d155_the_default_scan_is_unchanged_without_the_flag() {
    let file = fixture("d155_baseline.jpg");
    let filler = noise(16 * CLUSTER, 7);
    let pieces = scatter(&file, &[1], &[8], &filler);
    let image = fat32_with_pieces(SECTORS, SPC, &pieces);
    let (_dir, report) = scan(image, &options(FileType::Jpeg, false));
    assert!(report.files.iter().all(|f| f
        .join
        .as_ref()
        .is_none_or(|j| j.method != "jpeg_boundary_match")));
    assert!(report
        .files
        .iter()
        .all(|f| f.notes.iter().all(|n| !n.contains("image reassembly"))));
}

#[test]
fn d155_filler_of_one_repeated_byte_is_never_joined() {
    // Zero-filled clusters decode as a flat picture; they must not be taken
    // as the next fragment.
    let file = fixture("d155_baseline.jpg");
    let zeros = vec![0u8; 16 * CLUSTER];
    let pieces = scatter(&file, &[1], &[3], &zeros);
    let image = fat32_with_pieces(SECTORS, SPC, &pieces);
    let (_dir, report) = scan(image, &options(FileType::Jpeg, true));
    let entry = recovered(&report, &file)
        .unwrap_or_else(|| panic!("not reassembled across zeros: {:#?}", report.files));
    assert_eq!(entry.fragments.len(), 2);
    let tail = entry.fragments[1].offset;
    let head_end = entry.fragments[0].offset + entry.fragments[0].len;
    assert_eq!(tail - head_end, 3 * CLUSTER as u64);
}

#[test]
fn d157_recover_images_implies_fragments() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("empty.img");
    std::fs::write(&image, vec![0u8; 64 * 1024]).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "-o",
            dir.path().join("out").to_str().unwrap(),
            "--recover=images",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(matches!(out.status.code(), Some(0 | 3)), "{stderr}");
}

/// D-185 (B1): with a memory budget small enough that the decoder's
/// reservation takes all of it, building the reassembled file must not wait
/// for that reservation to be released.
#[test]
fn d185_small_budget_does_not_deadlock() {
    // 2048x1024 4:2:0: the decoder needs about 6.5 MiB, so its reservation
    // (three times that, capped) takes all of the 16 MiB minimum budget.
    let file = fixture("d185_large.jpg");
    let filler = noise(16 * CLUSTER, 185);
    let pieces = scatter(&file, &[1], &[8], &filler);
    let image = fat32_with_pieces(SECTORS, SPC, &pieces);
    let mut opts = options(FileType::Jpeg, true);
    opts.max_memory = 16 << 20;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (_dir, report) = scan(image, &opts);
        let _ = tx.send(report.files.len());
    });
    rx.recv_timeout(std::time::Duration::from_secs(120))
        .expect("the scan finishes under a small --max-memory");
}
