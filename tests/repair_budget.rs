//! H-53 follow-up (L1, D-116/D-120): a `--repair` whose rebuilt file cannot fit
//! `--max-memory` declines the repair, still carves the file unrepaired with a
//! reason note, and must keep its carve permit consistent so the scan goes on.
//!
//! Kept in its own test binary: the fixture is 16 MiB and `memory_budget.rs`
//! asserts on the process-wide peak RSS, so sharing a process made that
//! assertion depend on test scheduling.

mod common;

use common::{scan_options, MemSource};
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode};
use lazare::signatures::FileType;
use std::sync::{Arc, Mutex};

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
        image: "near-budget.img",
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

/// H-53 follow-up (L1): every object is complete but the file has no
/// xref/trailer, so `--repair` has to append one. `total` is the exact size.
///
/// `extra` small objects come before the stream, so the rebuilt xref (one
/// 20-byte row per object) is that many rows longer.
fn pdf_without_trailer(total: usize, extra: usize) -> Vec<u8> {
    let mut objects = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
          2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
          3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n"
        .to_vec();
    for number in 0..extra {
        objects.extend_from_slice(format!("{} 0 obj\nnull\nendobj\n", number + 5).as_bytes());
    }
    let objects = objects.as_slice();
    let tail: &[u8] = b"\nendstream\nendobj\n";
    let header = |length: usize| format!("4 0 obj\n<< /Length {length} >>\nstream\n");
    // The header grows with the number of digits in /Length: iterate to the
    // fixed point (two rounds for any realistic size).
    let mut length = total - objects.len() - tail.len() - header(0).len();
    for _ in 0..4 {
        length = total - objects.len() - tail.len() - header(length).len();
    }
    let line = b"BT /F1 12 Tf 72 720 Td (hello) Tj ET\n";
    let mut out = objects.to_vec();
    out.extend_from_slice(header(length).as_bytes());
    let body_start = out.len();
    while out.len() < body_start + length {
        out.extend_from_slice(line);
    }
    out.truncate(body_start + length);
    out.extend_from_slice(tail);
    assert_eq!(out.len(), total, "fixture must have the requested size");
    out
}

/// A small complete PDF (xref, trailer and `%%EOF`) that needs no repair.
fn small_complete_pdf() -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let o1 = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let o2 = out.len();
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [1 0 R] /Count 0 >>\nendobj\n");
    let xref = out.len();
    out.extend_from_slice(
        format!(
            "xref\n0 3\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n\
             trailer\n<< /Size 3 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    out
}

#[test]
fn repair_that_cannot_fit_the_budget_keeps_the_file_and_does_not_hang() {
    // The carve buffer fills the whole 16 MiB budget and the rebuilt file
    // (original + appended trailer) is a few hundred bytes larger than the
    // budget itself, so the repair can never run. D-104 skipped the candidate;
    // `attempt_repair` also disarmed the carve guard on that path although
    // nothing had been exchanged, so the 16 MiB permit was never given back
    // and the next reservation waited for ever (`--time-budget` and SIGINT
    // cannot end the untimed ones). D-116 fixed the leak; D-120 declines the
    // repair instead of the file, as every other repair failure does. A small
    // complete PDF follows the large one: it is only carved if the permit is
    // still consistent.
    // D-307/D-309: the scan plan and the candidate list are charged before
    // the working pool, so --max-memory has 4 KiB of headroom over the 16 MiB
    // carve window, and 800 extra objects make the rebuilt xref (about
    // 16 KiB) larger than that headroom.
    let big = pdf_without_trailer(16 * 1024 * 1024 - 16, 800);
    let small = small_complete_pdf();
    let small_offset = big.len() as u64;
    let mut image = big;
    image.extend_from_slice(&small);
    let mut opts = scan_options(vec![FileType::Pdf], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_size = 32 * 1024 * 1024;
    opts.max_truncated_size = 32 * 1024 * 1024;
    opts.max_memory = 16 * 1024 * 1024 + 4 * 1024;
    opts.threads = 1;
    opts.repair = true;
    opts.min_score = 0;

    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _ = tx.send(run_raw(image, &opts));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(20)) {
        Ok(Ok(report)) => {
            assert!(
                report
                    .warnings
                    .iter()
                    .all(|w| w.code != "CANDIDATE_SKIPPED_BUDGET"),
                "the repair is declined, the candidate is not skipped: {:?}",
                report.warnings
            );
            assert_eq!(report.files.len(), 2, "warnings: {:?}", report.warnings);
            let large = report
                .files
                .iter()
                .find(|file| file.offset == 0)
                .expect("the large PDF must still be carved");
            assert!(!large.repaired && !large.repair_validated);
            assert!(
                large
                    .notes
                    .iter()
                    .any(|note| note == "repair attempted, not validated"),
                "notes: {:?}",
                large.notes
            );
            assert!(
                large
                    .notes
                    .iter()
                    .any(|note| note.starts_with("repair reason:")
                        && note.contains("exceeds --max-memory")),
                "the note must say why the repair did not run: {:?}",
                large.notes
            );
            assert!(
                report.files.iter().any(|file| file.offset == small_offset),
                "the file after the large one must still be carved"
            );
            handle.join().unwrap();
        }
        Ok(Err(error)) => panic!("scan failed: {error:#}"),
        // The worker is wedged on a leaked permit; do not join it.
        Err(error) => panic!("scan did not finish (leaked budget permit): {error}"),
    }
}
