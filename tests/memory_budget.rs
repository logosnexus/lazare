//! R-01: `--max-memory` and candidate bounds must be enforced before unbounded
//! retention/growth, not only as a post-hoc sum of kept outputs.

mod common;

use common::{jpeg_with_cluster_split, scan_options, MemSource, JPEG_1X1};
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, DEFAULT_MAX_CANDIDATES};
use lazare::signatures::FileType;
use std::fs;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn vm_hwm_kib() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kib = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())?;
            return Some(kib);
        }
    }
    None
}

/// Returns correct bytes for the discovery and carving reads, then corrupted
/// bytes for the write stage's re-read (the third full-source read after the
/// H-38 one-pass discovery), exercising H-08's `SOURCE_CHANGED` path.
struct SecondReadChanges {
    data: Vec<u8>,
    full_reads: Arc<AtomicUsize>,
}

impl ImageSource for SecondReadChanges {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= self.data.len() {
            return Ok(0);
        }
        let count = self.full_reads.fetch_add(1, Ordering::SeqCst) + 1;
        let source = if start == 0 && buf.len() >= self.data.len() && count == 3 {
            let mut changed = self.data.clone();
            if let Some(last) = changed.last_mut() {
                *last ^= 0x01;
            }
            changed
        } else {
            self.data.clone()
        };
        let available = source.len().saturating_sub(start);
        let n = buf.len().min(available);
        buf[..n].copy_from_slice(&source[start..start + n]);
        Ok(n)
    }
}

fn run_raw(
    image: Vec<u8>,
    opts: &lazare::scan::ScanOptions,
) -> anyhow::Result<lazare::scan::ScanReport> {
    let src = MemSource::new(image);
    let dir = tempfile::tempdir()?;
    let ctx = ScanContext::default();
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &src,
        image: "dense.img",
        image_identity: None,
        image_len: src.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    run_scan(&input, opts, &ctx)
}

#[test]
fn dense_successful_carves_complete_within_a_working_memory_budget() {
    // H-08: total carved output may exceed --max-memory. The budget bounds
    // concurrent working buffers; results are re-read and written at the end.
    let count = 300usize;
    let file = jpeg_with_cluster_split(60 * 1024);
    let stride = file.len() + 512;
    let mut image = vec![0u8; count * stride];
    for i in 0..count {
        let start = i * stride;
        image[start..start + file.len()].copy_from_slice(&file);
    }
    assert!(count * file.len() > 16 * 1024 * 1024);

    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_size = 64 * 1024;
    opts.max_truncated_size = 64 * 1024;
    opts.max_memory = 16 * 1024 * 1024;
    opts.max_candidates = count as u64;

    let before = vm_hwm_kib().unwrap_or(0);
    let report = run_raw(image, &opts).expect("bounded scan must complete");
    let after = vm_hwm_kib().unwrap_or(before);
    assert_eq!(report.files.len(), count, "all candidates must be written");
    assert!(
        report.warnings.iter().all(|w| !w.incomplete()),
        "unexpected incomplete warning: {:?}",
        report.warnings
    );

    // VmHWM is process-wide and monotonic. Allow headroom for the test harness
    // but stay far below retention of the whole carved output.
    if before > 0 && after >= before {
        let delta_kib = after - before;
        assert!(
            delta_kib <= 64 * 1024,
            "peak RSS grew by {delta_kib} KiB during bounded scan (before={before}, after={after})"
        );
    }
}

#[test]
fn changed_source_is_detected_before_a_file_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let source = SecondReadChanges {
        data: JPEG_1X1.to_vec(),
        full_reads: Arc::new(AtomicUsize::new(0)),
    };
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &source,
        image: "changing.img",
        image_identity: None,
        image_len: source.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.threads = 1;
    let report = run_scan(&input, &opts, &ScanContext::default()).unwrap();

    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.code == "SOURCE_CHANGED" && w.incomplete()),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        report.files.is_empty(),
        "mismatched output must not be reported"
    );
    assert_eq!(
        fs::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("jpg"))
            .count(),
        0
    );
}

#[test]
fn candidate_count_is_bounded_before_carving() {
    // H-09: many plausible JPEG headers with a tiny deterministic cap must
    // produce a partial report, not exit 1 with no output.
    let count = 4096usize;
    let mut image = vec![0u8; count * 512 + 64];
    for i in 0..count {
        let off = i * 512;
        image[off..off + 4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    }
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_candidates = 128;
    // Keep memory ample so the candidate bound is the enforced limit.
    opts.max_memory = 256 * 1024 * 1024;

    let report = run_raw(image, &opts).expect("candidate bound must complete");
    assert_eq!(report.stats.candidates, 128);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.code == "CANDIDATE_LIMIT" && w.incomplete()),
        "warnings: {:?}",
        report.warnings
    );
    assert!(!report.nondeterministic_stop);
}

#[test]
fn default_candidate_limit_is_finite() {
    assert_eq!(DEFAULT_MAX_CANDIDATES, 1_000_000);
}

/// H-53: a 7 MB PDF whose xref/trailer is missing, so `--repair` must rebuild
/// it. Two of these under a 16 MiB budget exceed what two carve buffers plus
/// one repair buffer can hold at once.
fn big_truncated_pdf() -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    out.extend_from_slice(
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
          2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
          3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n\
          4 0 obj\n<< /Length 7000000 >>\nstream\n",
    );
    let line = b"BT /F1 12 Tf 72 720 Td (hello) Tj ET\n";
    while out.len() < 7_000_000 {
        out.extend_from_slice(line);
    }
    out.truncate(7_000_000);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    out
}

#[test]
fn repair_with_tight_budget_does_not_deadlock() {
    // H-53: two workers, each holding its carve buffer while the repair stage
    // asks for another permit, is hold-and-wait. Before the fix the scan never
    // returns at 16/20/24 MiB; after the fix every fitting request eventually
    // succeeds and both files are repaired.
    let one = big_truncated_pdf();
    let stride = one.len().div_ceil(1 << 20) * (1 << 20) + (1 << 20);
    let mut image = vec![0u8; stride * 2];
    image[..one.len()].copy_from_slice(&one);
    image[stride..stride + one.len()].copy_from_slice(&one);

    let mut opts = scan_options(vec![FileType::Pdf], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_size = 16 * 1024 * 1024;
    opts.max_truncated_size = 16 * 1024 * 1024;
    // D-307/D-309: the scan plan and the candidate list are charged before
    // the working pool, so the 16 MiB carve window needs a little headroom.
    opts.max_memory = 16 * 1024 * 1024 + 64 * 1024;
    opts.threads = 2;
    opts.repair = true;
    opts.min_score = 0;

    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _ = tx.send(run_raw(image, &opts));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(20)) {
        Ok(Ok(report)) => {
            assert_eq!(
                report.files.len(),
                2,
                "both candidates must be carved: {:?}",
                report.warnings
            );
            assert!(
                report.files.iter().all(|file| file.repaired),
                "both files must be repaired at a fitting budget"
            );
        }
        Ok(Err(error)) => panic!("scan failed: {error:#}"),
        Err(error) => panic!("scan did not finish (deadlock): {error}"),
    }
    handle.join().unwrap();
}

/// A source that reports a large container index, as a big E01 chunk table
/// does.
struct HeavyIndex(MemSource);

impl ImageSource for HeavyIndex {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read_at(offset, buf)
    }

    fn retained_bytes(&self, readers: usize) -> u64 {
        14 * 1024 * 1024 + readers as u64 * 1024
    }
}

/// D-307: what the source keeps for the whole scan comes out of
/// `--max-memory`; a limit it leaves too little of is refused up front, with
/// the figures named, instead of the scan taking more than it was given.
#[test]
fn d307_source_index_is_charged_before_the_pool() {
    let src = HeavyIndex(MemSource::new(vec![0u8; 64 * 1024]));
    let dir = tempfile::tempdir().unwrap();
    let ctx = ScanContext::default();
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &src,
        image: "heavy.img",
        image_identity: None,
        image_len: src.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.max_memory = 16 * 1024 * 1024;
    let err = run_scan(&input, &opts, &ctx).unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("--max-memory"), "{text}");
    assert!(text.contains("image index"), "{text}");

    opts.max_memory = 64 * 1024 * 1024;
    run_scan(&input, &opts, &ctx).expect("a larger limit leaves room for the pool");
}

#[test]
fn d309_carve_results_are_charged_and_bounded() {
    // D-309: every carve result is kept until the write stage. Twenty thousand
    // tiny PNGs make more result records than half of a 16 MiB pool holds, so
    // carving stops with a CANDIDATE_LIMIT warning instead of growing the
    // result list past --max-memory.
    let png = common::png_1x1();
    assert!(png.len() < 128);
    let count = 20_000usize;
    let mut image = Vec::with_capacity(png.len() * count);
    for _ in 0..count {
        image.extend_from_slice(&png);
    }
    let mut opts = scan_options(vec![FileType::Png], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_memory = 16 * 1024 * 1024;
    opts.threads = 2;
    let report = run_raw(image, &opts).expect("scan");
    let limit = report
        .warnings
        .iter()
        .find(|w| w.code == "CANDIDATE_LIMIT")
        .expect("the result records must hit the limit");
    assert!(
        limit.message.contains("carved candidate"),
        "{}",
        limit.message
    );
    let examined = report.stats.carved
        + report.stats.duplicate_hashes
        + report.stats.suppressed_nested
        + report.stats.rejected;
    assert!(examined < count, "{examined} of {count} carved");
}

#[test]
fn d313_image_refuses_a_chunk_larger_than_max_memory() {
    // D-313: `lazare image` holds one --chunk-size buffer on top of the
    // source's index; a buffer larger than --max-memory is refused before
    // the output is created.
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    fs::write(&source, vec![7u8; 1 << 20]).unwrap();
    let output = dir.path().join("copy.raw");
    let run = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .arg("image")
        .arg(&source)
        .arg("-o")
        .arg(&output)
        .args(["--chunk-size", "64M", "--max-memory", "32M", "--no-color"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(!run.status.success(), "{stderr}");
    assert!(stderr.contains("--max-memory"), "{stderr}");
    assert!(!output.exists());
}
