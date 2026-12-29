//! D-156 unit tests: fixtures cut into pieces, shuffled, with noise between
//! them, in a volume whose every cluster is free.

#![allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::*;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// Deterministic noise that no index check accepts.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// `file` cut at the cluster numbers in `cuts` (the first is 0), its pieces
/// laid out in `order` with `gap` clusters of noise (or zeros) before each.
/// Returns the image and the image offset of the first piece.
fn scatter_with(
    file: &[u8],
    cs: usize,
    cuts: &[usize],
    order: &[usize],
    gap: usize,
    zeroed: bool,
) -> (Vec<u8>, u64) {
    let clusters = file.len().div_ceil(cs);
    let mut padded = file.to_vec();
    padded.resize(clusters * cs, 0);
    let mut bounds = cuts.to_vec();
    bounds.push(clusters);
    let mut image = Vec::new();
    let mut head = 0;
    for (n, &piece) in order.iter().enumerate() {
        if zeroed {
            image.extend(vec![0u8; gap * cs]);
        } else {
            image.extend(noise(gap * cs, 0x9e37_79b9 + n as u64));
        }
        if piece == 0 {
            head = image.len() as u64;
        }
        image.extend_from_slice(&padded[bounds[piece] * cs..bounds[piece + 1] * cs]);
    }
    image.extend(noise(gap * cs, 0x5151));
    (image, head)
}

fn scatter(file: &[u8], cs: usize, cuts: &[usize], order: &[usize], gap: usize) -> (Vec<u8>, u64) {
    scatter_with(file, cs, cuts, order, gap, false)
}

/// The row D-156 wrote for `head`, if any.
fn row_at(rows: &[CarvedData], head: u64) -> Option<&CarvedData> {
    rows.iter()
        .find(|r| r.candidate.offset == head && r.join.is_some())
}

#[test]
fn d156_docx_in_five_shuffled_pieces_is_verified() {
    let file = fixture("d137_pydocx.docx");
    let (image, head) = scatter(&file, 512, &[0, 14, 29, 45, 61], &[3, 0, 4, 1, 2], 3);
    let (rows, errors) = reassemble_in_memory(&image, 512, &[(head, FileType::Docx)]);
    assert!(errors.is_empty());
    let row = row_at(&rows, head).expect("the docx is reassembled");
    assert_eq!(row.sha256, sha256_hex(&file));
    assert_eq!(row.validity, Validity::Verified);
    assert_eq!(
        row.join.as_ref().map(|j| j.method.as_str()),
        Some("index_zip_central_directory")
    );
}

/// D-260: the central directories kept for the ZIP heads count against
/// `--max-memory`; with no room for them the package is not placed, and the
/// stage still ends cleanly.
#[test]
fn d260_zip_directories_are_charged_to_the_memory_budget() {
    let file = fixture("d137_pydocx.docx");
    let (image, head) = scatter(&file, 512, &[0, 14, 29, 45, 61], &[3, 0, 4, 1, 2], 3);
    let (rows, errors) = reassemble_in_memory_with(&image, 512, &[(head, FileType::Docx)], 1024);
    assert!(errors.is_empty());
    assert!(row_at(&rows, head).is_none());
}

/// D-302: the reassembled bytes are judged under `--max-work-per-candidate`;
/// a budget smaller than the checks needs leaves the file unplaced and is
/// named in the stage's warning.
#[test]
fn d302_the_judge_is_charged_to_the_work_budget() {
    let file = fixture("d137_pydocx.docx");
    let (image, head) = scatter(&file, 512, &[0, 14, 29, 45, 61], &[3, 0, 4, 1, 2], 3);
    let work = file.len() as u64 + 16;
    let (rows, errors, warnings) =
        reassemble_in_memory_limits(&image, 512, &[(head, FileType::Docx)], 64 << 20, work);
    assert!(errors.is_empty());
    assert!(row_at(&rows, head).is_none());
    assert!(
        warnings
            .iter()
            .any(|w| format!("{w:?}").contains("--max-work-per-candidate")),
        "{warnings:?}"
    );
}

/// D-506 (review N-S1): a pool that holds the planning window and the
/// file buffer one at a time, but not both, makes the head a miss. Before,
/// the stage waited for the buffer while it held the window itself, which
/// no release could ever end.
#[test]
fn d506_a_buffer_that_cannot_fit_beside_the_window_is_a_miss() {
    let file = fixture("d137_pydocx.docx");
    let (image, head) = scatter(&file, 512, &[0, 14, 29, 45, 61], &[3, 0, 4, 1, 2], 3);
    let window = WorkCaps::for_pool(64 << 20).window(FileType::Docx, 512);
    // Room for the window, the central directory and all but a few bytes
    // of the file: the file's buffer does not fit beside them.
    let pool = window + file.len() as u64;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(reassemble_in_memory_with(
            &image,
            512,
            &[(head, FileType::Docx)],
            pool,
        ));
    });
    let (rows, errors) = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the stage ends instead of waiting for memory it holds itself");
    assert!(errors.is_empty());
    assert!(row_at(&rows, head).is_none());
}

#[test]
fn d156_docx_with_zeroed_gaps_is_verified() {
    // A zeroed gap inflates as one literal repeated: the stream has to stop
    // at it, not several clusters later.
    let file = fixture("d137_pydocx.docx");
    let (image, head) = scatter_with(&file, 512, &[0, 14, 29, 45, 61], &[3, 0, 4, 1, 2], 3, true);
    let (rows, errors) = reassemble_in_memory(&image, 512, &[(head, FileType::Docx)]);
    assert!(errors.is_empty());
    let row = row_at(&rows, head).expect("the docx is reassembled");
    assert_eq!(row.sha256, sha256_hex(&file));
    assert_eq!(row.validity, Validity::Verified);
}

#[test]
fn d156_zip_with_a_lost_piece_is_not_written() {
    let file = fixture("d137_pydocx.docx");
    let clusters = file.len().div_ceil(512);
    let mut damaged = file;
    // Piece 2 of 4 is overwritten where it lay.
    let lost = 30 * 512..(40 * 512).min(damaged.len());
    damaged[lost.clone()].copy_from_slice(&noise(lost.len(), 7));
    let (image, head) = scatter(&damaged, 512, &[0, 15, 30, 40], &[0, 2, 1, 3], 2);
    let (rows, errors) = reassemble_in_memory(&image, 512, &[(head, FileType::Docx)]);
    assert!(errors.is_empty());
    assert!(clusters > 40);
    assert!(
        row_at(&rows, head).is_none(),
        "nothing can prove the lost piece"
    );
}

#[test]
fn d156_sqlite_in_four_pieces_has_the_exact_bytes() {
    let file = fixture("d152_btree.sqlite");
    let (image, head) = scatter(&file, 1024, &[0, 20, 41, 58], &[0, 2, 1, 3], 2);
    let (rows, errors) = reassemble_in_memory(&image, 1024, &[(head, FileType::Sqlite)]);
    assert!(errors.is_empty());
    let row = row_at(&rows, head).expect("the database is reassembled");
    assert_eq!(row.sha256, sha256_hex(&file));
    assert!(matches!(
        row.validity,
        Validity::Verified | Validity::Suspect
    ));
}

#[test]
fn d156_mp4_in_three_pieces_is_structural_at_best() {
    let file = fixture("d142_h264.mp4");
    let (image, head) = scatter(&file, 512, &[0, 11, 22], &[0, 2, 1], 2);
    let (rows, errors) = reassemble_in_memory(&image, 512, &[(head, FileType::Mp4)]);
    assert!(errors.is_empty());
    if let Some(row) = row_at(&rows, head) {
        assert_ne!(
            row.validity,
            Validity::Verified,
            "nothing decodes the video"
        );
        if row.validity == Validity::Structural {
            assert_eq!(row.sha256, sha256_hex(&file));
        }
    }
}

#[test]
fn d156_noise_never_panics() {
    for seed in 0..32u64 {
        let mut data = noise(64 * 1024, seed);
        // Plant signatures where the readers look for them.
        data[..4].copy_from_slice(b"PK\x03\x04");
        data[1000..1004].copy_from_slice(b"PK\x05\x06");
        data[4096..4112].copy_from_slice(b"SQLite format 3\0");
        fuzz_index_reassembly(&data);
    }
}

/// One FAT32 volume of `len` bytes whose every cluster is free.
fn free_volume(len: u64, cluster_size: u64) -> FsInfo {
    FsInfo {
        kind: crate::fs::FsKind::Fat32,
        offset: 0,
        length: len,
        bytes_per_sector: 512,
        sectors_per_cluster: u32::try_from(cluster_size / 512).unwrap_or(1),
        cluster_size,
        data_start: 0,
        total_clusters: len / cluster_size,
        free_clusters: len / cluster_size,
        free_extents: vec![Extent { offset: 0, len }],
        partition_index: None,
        partition_type: None,
        label: None,
        details: BTreeMap::new(),
        fat_cache: None,
        boot_at: None,
    }
}

/// D-722 (review P8): a ZIP index whose search the deadline cut short is
/// reused by the volume's later heads, so a head planned against it marks
/// the stage timed out (before, it was "with no usable index" and the run
/// stayed deterministic). A complete index places the same head.
#[test]
fn d722_a_head_planned_against_a_cut_zip_index_marks_the_stage_timed_out() {
    use crate::image::fuzz_support::MemSource;

    let file = fixture("d137_pydocx.docx");
    let (mut image, head) = scatter(&file, 512, &[0, 14, 29, 45, 61], &[3, 0, 4, 1, 2], 3);
    image.truncate(image.len() / 512 * 512);
    let len = image.len() as u64;
    let source = MemSource::new(image);
    let fs = free_volume(len, 512);
    let cand = Candidate {
        offset: head,
        extent_end: len,
        extent_id: 0,
        kind: FileType::Docx,
    };
    let opts = ScanOptions {
        types: FileType::all().to_vec(),
        index_reassembly: true,
        max_size: len,
        ..ScanOptions::default()
    };
    let budget = Arc::new(MemoryBudget::new(64 << 20));
    let never = Stop::never();
    let ctx = ReassembleCtx {
        source: &source,
        candidates: std::slice::from_ref(&cand),
        volumes: std::slice::from_ref(&fs),
        opts: &opts,
        budget: &budget,
        stop: &never,
    };
    let live = Clock {
        deadline: Instant::now() + Duration::from_secs(60),
        stop: &never,
    };
    let follow = |zips: Option<zip::ZipIndex>| {
        let space = Space::new(&source, &fs).unwrap();
        let mut state = VolumeState { space, zips };
        let mut tally = Tally::default();
        let row = follow_head(&ctx, &mut state, &[&cand], live, &mut tally).unwrap();
        (row.is_some(), tally.timed_out)
    };
    assert_eq!(follow(None), (true, false));
    let space = Space::new(&source, &fs).unwrap();
    let expired = Clock {
        deadline: Instant::now(),
        stop: &never,
    };
    let cut = zip::ZipIndex::new(&space, expired, &budget);
    assert!(matches!(cut.cut(), Some(Miss::Deadline)));
    assert_eq!(follow(Some(cut)), (false, true));
}

/// D-832: `--fragment-time-limit` ends the index stage as well. A stop at it
/// depends on the machine and marks the run so.
#[test]
fn d832_the_index_stage_has_the_time_limit_of_the_option() {
    use crate::image::fuzz_support::MemSource;

    let file = fixture("d137_pydocx.docx");
    let (mut image, head) = scatter(&file, 512, &[0, 14, 29, 45, 61], &[3, 0, 4, 1, 2], 3);
    image.truncate(image.len() / 512 * 512);
    let len = image.len() as u64;
    let source = MemSource::new(image);
    let fs = free_volume(len, 512);
    let cand = Candidate {
        offset: head,
        extent_end: len,
        extent_id: 0,
        kind: FileType::Docx,
    };
    let budget = Arc::new(MemoryBudget::new(64 << 20));
    let never = Stop::never();
    let run = |frag_time_limit: Duration| {
        let opts = ScanOptions {
            types: FileType::all().to_vec(),
            index_reassembly: true,
            max_size: len,
            frag_time_limit,
            ..ScanOptions::default()
        };
        let ctx = ReassembleCtx {
            source: &source,
            candidates: std::slice::from_ref(&cand),
            volumes: std::slice::from_ref(&fs),
            opts: &opts,
            budget: &budget,
            stop: &never,
        };
        let mut warnings = Vec::new();
        let (rows, timed_out) =
            reassemble_by_index(&ctx, Vec::new(), &mut warnings, &mut Vec::new()).unwrap();
        let text = warnings.pop().unwrap().message;
        (rows.len(), timed_out, text.contains("time limit reached"))
    };
    assert_eq!(run(Duration::from_secs(60)), (1, false, false));
    assert_eq!(run(Duration::ZERO), (0, true, true));
}
