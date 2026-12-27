//! H-44 regressions: the three quadratic PDF families must stay linear, the
//! per-candidate work budget must end token floods, and PDF analysis/validity
//! must stay byte-identical to the pre-fix oracle recorded on the corpus.
//!
//! The ratios use a generous floor so a loaded CI machine cannot fail the test
//! on scheduling noise; the pre-fix quadratic code misses the floor by an
//! order of magnitude (a 100,000-token flood took ~103 s on `a40477f`).

mod common;

use common::{scan_options, MemSource};
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanOptions, ScanReport};
use lazare::signatures::{
    analyze_with_limits, validate_deep_detail, FileType, Need, PdfEofMode, ValidationDetail,
    ValidationLimits, ValidationMode,
};
use lazare::util::sha256_hex;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn run_pdf(image: Vec<u8>, decode: bool, work: u64) -> ScanReport {
    let source = MemSource::new(image);
    let dir = tempfile::tempdir().expect("temp output dir");
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &source,
        image: "h44.pdf",
        image_identity: None,
        image_len: source.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let mut opts: ScanOptions = scan_options(vec![FileType::Pdf], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_size = 64 * 1024 * 1024;
    opts.threads = 1;
    opts.max_work_per_candidate = work;
    opts.validate = if decode {
        ValidationMode::Decode
    } else {
        ValidationMode::Structure
    };
    run_scan(&input, &opts, &ScanContext::default()).expect("scan fixture")
}

fn timed(run: impl FnOnce() -> ScanReport) -> (Duration, ScanReport) {
    let started = Instant::now();
    let report = run();
    (started.elapsed(), report)
}

fn assert_linear(label: &str, n: usize, small: Duration, large: Duration) {
    // The floor covers fixed setup cost when the N run is too short to time
    // reliably; it cannot hide a quadratic path at the sizes used here.
    let budget = small.max(Duration::from_millis(400)) * 6;
    assert!(
        large <= budget,
        "{label}: time(4 x {n}) {large:?} exceeds 6 x time({n}) {small:?} (budget {budget:?})"
    );
    assert!(
        large < Duration::from_secs(10),
        "{label}: 4 x {n} took {large:?}; expected well under 10 s"
    );
}

/// N tiny stream objects plus one classic xref section (P13a).
fn scale_pdf(n: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize; n + 1];
    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets[2] = out.len();
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 0 >>\nendobj\n");
    for (i, offset) in offsets.iter_mut().enumerate().take(n + 1).skip(3) {
        *offset = out.len();
        out.extend_from_slice(
            format!("{i} 0 obj\n<< /Length 0 >>\nstream\n\nendstream\nendobj\n").as_bytes(),
        );
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", n + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            n + 1
        )
        .as_bytes(),
    );
    out
}

/// A PDF cut after `n` tokens with a non-trimmable tail, so the zero/FF
/// padding shortcut is not taken (P13d / P13e).
fn cut_pdf(kind: &str, n: usize, tail: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    if kind == "endobj" {
        for _ in 0..n {
            out.extend_from_slice(b"endobj\n");
        }
        out.extend_from_slice(b"1 0 obj\n");
    } else {
        out.extend_from_slice(b"1 0 obj\n");
        for _ in 0..n {
            out.extend_from_slice(b"stream\n");
        }
    }
    for i in 0..tail {
        out.push((i.wrapping_mul(37) % 251) as u8);
    }
    out
}

#[test]
fn pdf_decode_scale_is_linear() {
    let small = scale_pdf(16_000);
    let large = scale_pdf(64_000);
    let (t_small, report_small) = timed(|| run_pdf(small, true, 0));
    let (t_large, report_large) = timed(|| run_pdf(large, true, 0));
    assert_eq!(report_small.files.len(), 1, "fixture must be carved");
    assert_eq!(report_large.files.len(), 1, "fixture must be carved");
    assert_linear("P13a decode scale", 16_000, t_small, t_large);
}

#[test]
fn pdf_endobj_flood_is_linear() {
    let small = cut_pdf("endobj", 25_000, 64 * 1024);
    let large = cut_pdf("endobj", 100_000, 64 * 1024);
    let (t_small, _) = timed(|| run_pdf(small, false, 0));
    let (t_large, _) = timed(|| run_pdf(large, false, 0));
    assert_linear("P13d endobj flood", 25_000, t_small, t_large);
}

#[test]
fn pdf_stream_flood_is_linear() {
    let small = cut_pdf("stream", 25_000, 64 * 1024);
    let large = cut_pdf("stream", 100_000, 64 * 1024);
    let (t_small, _) = timed(|| run_pdf(small, false, 0));
    let (t_large, _) = timed(|| run_pdf(large, false, 0));
    assert_linear("P13e stream flood", 25_000, t_small, t_large);
}

#[test]
fn million_token_pdf_flood_ends_inside_the_work_budget() {
    let flood = cut_pdf("endobj", 1_000_000, 64 * 1024);
    let report = run_pdf(flood.clone(), false, 4 * 1024 * 1024);
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.code == "WORK_LIMIT" && warning.incomplete()),
        "expected an incomplete WORK_LIMIT warning, got {:?}",
        report.warnings
    );
    assert!(report.files.is_empty());
    assert!(!report.nondeterministic_stop);

    // The same flood must complete quickly with the default budget, not just
    // stop early (P13d is an O(N) search after H-44).
    let report = run_pdf(flood, false, 0);
    assert!(
        !report
            .warnings
            .iter()
            .any(|warning| warning.code == "WORK_LIMIT"),
        "default budget unexpectedly exhausted: {:?}",
        report.warnings
    );
    assert_eq!(report.bytes_scanned, report.image_size);
}

fn fmt_detail(out: &mut String, tag: &str, detail: &ValidationDetail) {
    let _ = writeln!(
        out,
        "{tag}|v={:?}|nb={}|checks={}",
        detail.validation,
        detail.validated_bytes,
        detail.checks.len()
    );
    for note in &detail.notes {
        let _ = writeln!(out, "{tag}|n|{note}");
    }
    for check in &detail.checks {
        let _ = writeln!(out, "{tag}|c|{}|{:?}|{}", check.name, check.ok, check.note);
    }
}

fn fmt_need(out: &mut String, name: &str, at_limit: bool, need: &Need, data: &[u8]) {
    let tag = format!("{name}|limit={at_limit}");
    match need {
        Need::Analyzed(analysis) => {
            let _ = writeln!(
                out,
                "{tag}|analyzed|end={}|complete={}|score={}|wh={:?}/{:?}|vp={}|suffix={:?}",
                analysis.end,
                analysis.complete,
                analysis.score,
                analysis.width,
                analysis.height,
                analysis.validated_prefix,
                analysis.repair_suffix
            );
            for note in &analysis.notes {
                let _ = writeln!(out, "{tag}|an|{note}");
            }
            for check in &analysis.integrity_checks {
                let _ = writeln!(out, "{tag}|ac|{}|{:?}|{}", check.name, check.ok, check.note);
            }
            let prefix = data.get(..analysis.end.min(data.len())).unwrap_or(data);
            if analysis.complete {
                let detail = validate_deep_detail(
                    FileType::Pdf,
                    prefix,
                    analysis,
                    ValidationLimits::default(),
                );
                fmt_detail(out, &format!("{tag}|decode"), &detail);
            }
        }
        Need::More => {
            let _ = writeln!(out, "{tag}|more");
        }
        Need::Reject(reason) => {
            let _ = writeln!(out, "{tag}|reject|{reason}");
        }
        Need::WorkLimit => {
            let _ = writeln!(out, "{tag}|work_limit");
        }
    }
}

fn corpus_pdfs() -> Vec<(String, Vec<u8>)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/corpus/pdf");
    let mut names: Vec<_> = fs::read_dir(&dir)
        .expect("corpus directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "pdf"))
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no corpus PDFs found");
    names
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("?")
                .to_string();
            let bytes = fs::read(&path).expect("read corpus PDF");
            (name, bytes)
        })
        .collect()
}

fn analysis_text(with_mutations: bool) -> String {
    let corpus = corpus_pdfs();
    let mut out = String::new();
    for (name, bytes) in &corpus {
        for at_limit in [false, true] {
            let need = analyze_with_limits(
                FileType::Pdf,
                bytes,
                at_limit,
                PdfEofMode::Smart,
                ValidationLimits::default(),
            );
            fmt_need(&mut out, &format!("orig:{name}"), at_limit, &need, bytes);
        }
    }
    if !with_mutations {
        return out;
    }
    let mut rng = Rng::new(0x4834_3444_4946_4601);
    for case in 0..10_000usize {
        let (name, base) = &corpus[case % corpus.len()];
        let bytes = mutate(base, &mut rng);
        for at_limit in [false, true] {
            let need = analyze_with_limits(
                FileType::Pdf,
                &bytes,
                at_limit,
                PdfEofMode::Smart,
                ValidationLimits::default(),
            );
            fmt_need(
                &mut out,
                &format!("mut:{case}:{name}"),
                at_limit,
                &need,
                &bytes,
            );
        }
    }
    out
}

#[test]
fn pdf_corpus_need_notes_and_validity_match_the_pre_fix_baseline() {
    // Oracle captured on 3687895 before the H-44 edits and matching the fixed
    // tree byte-for-byte across the Appendix-C corpus plus 10,000 seeded
    // mutations. This digest pins the corpus part as a regression guard.
    assert_eq!(
        sha256_hex(analysis_text(false).as_bytes()),
        "1b454dc790ae056182c6fe2fd9523ff569d1a9dab794a1c7b7ec815af63f5607"
    );
}

#[test]
#[ignore = "10,000-mutation differential; run with --release -- --ignored"]
fn pdf_corpus_and_10000_mutations_match_the_pre_fix_baseline() {
    // Refreshed (D-228) after D-127 made a PDF end at the first footer when
    // the bytes after it hold no object header. Mutations 7827 and 9397 are
    // that shape (stray page text, then a copied footer). Refreshed again
    // (D-268) after D-229 stopped reading keys inside strings: mutations 6262
    // and 9042 put the trailer's `/Root` inside an unterminated hex or literal
    // string. Refreshed a third time after D-798: 47 mutations put white space
    // where `startxref` points, so their check `startxref_target` is open and a
    // note says why. Every other line is unchanged from the H-44 baseline.
    assert_eq!(
        sha256_hex(analysis_text(true).as_bytes()),
        "62167f5446d13141cf24259233815fd4f2a52fa9f201454838deb07a9dbd5ea5"
    );
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// Exact copy of the pre-fix differential mutator; changing it changes the
/// pinned digest.
fn mutate(base: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut bytes = base.to_vec();
    let kind = rng.below(6);
    match kind {
        0 => {
            let flips = 1 + rng.below(8);
            for _ in 0..flips {
                if bytes.is_empty() {
                    break;
                }
                let pos = rng.below(bytes.len());
                let bit = 1u8 << rng.below(8);
                bytes[pos] ^= bit;
            }
        }
        1 => {
            if !bytes.is_empty() {
                let len = 1 + rng.below(64.min(bytes.len()));
                let pos = rng.below(bytes.len() - len + 1);
                let value = (rng.next() & 0xFF) as u8;
                bytes[pos..pos + len].fill(value);
            }
        }
        2 => {
            let len = 1 + rng.below(32);
            let pos = rng.below(bytes.len() + 1);
            let mut add = Vec::with_capacity(len);
            for _ in 0..len {
                add.push((rng.next() & 0xFF) as u8);
            }
            bytes.splice(pos..pos, add);
        }
        3 => {
            if bytes.len() > 16 {
                let len = 1 + rng.below(bytes.len().min(1024));
                let pos = rng.below(bytes.len() - len + 1);
                bytes.drain(pos..pos + len);
            }
        }
        4 => {
            if bytes.len() > 8 {
                let pos = 8 + rng.below(bytes.len() - 8);
                bytes.truncate(pos);
            }
        }
        _ => {
            if !bytes.is_empty() {
                let len = 1 + rng.below(bytes.len().min(4096));
                let pos = rng.below(bytes.len() - len + 1);
                let copy = bytes[pos..pos + len].to_vec();
                let at = rng.below(bytes.len() + 1);
                bytes.splice(at..at, copy);
            }
        }
    }
    bytes
}
