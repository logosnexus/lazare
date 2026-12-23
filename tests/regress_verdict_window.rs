//! H-47 regressions: a final parser verdict must not depend on how far the
//! carve window was allowed to grow.
//!
//! `Need::More` is only sound when an extension of the buffer could still
//! change the verdict. These tests prove the two halves of that contract:
//!
//! (a) **Soundness.** For inputs built from the corpus plus mutations, take
//! every prefix `p` (small inputs) or a seeded sample (mutated inputs). If
//! `analyze(prefix, at_limit = false)` already returns a final verdict, then
//! `analyze(full, at_limit = true)` must return the same analysis. Bytes
//! beyond `p` may only be relevant when the prefix itself asks for more.
//! (c) **Differential.** The corpus plus 10,000 mutations analysed at the read
//! limit must reproduce the pre-H-47 analysis oracle. The H-47 edits only
//! change *when* a final verdict is emitted, never its value.
//! (d) **Revision rule (D-127).** The one exception to "never its value": a
//! `%%EOF` that follows 64 or more bytes which are no revision is not reached
//! by the smart selection any more, in a short window or in a long one. The
//! corpus and the 10,000 mutations of (c) do not contain that shape, so (c)
//! still holds for them unchanged.

use lazare::signatures::{
    analyze_with_limits, Analysis, FileType, Need, PdfEofMode, ValidationLimits,
};
use lazare::util::sha256_hex;
use proptest::prelude::*;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

const EXHAUSTIVE_HEAD: usize = 2048;
const MUTATION_HEAD: usize = 8 * 1024;

/// The H-47 corpus covers the classic analyzers; DOCX/XLSX/SQLite were added
/// later (D-137) and are exercised by their own tests. Kept explicit so the
/// default set can grow (D-141) without changing what this oracle pins.
const H47_KINDS: [FileType; 3] = [FileType::Jpeg, FileType::Png, FileType::Pdf];

struct CorpusSet {
    jpeg: Vec<(String, Vec<u8>)>,
    png: Vec<(String, Vec<u8>)>,
    pdf: Vec<(String, Vec<u8>)>,
}

fn load_dir(name: &str, ext: &str) -> Vec<(String, Vec<u8>)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("bench/corpus")
        .join(name);
    let mut files: Vec<_> = fs::read_dir(&dir)
        .expect("corpus directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == ext))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no corpus files in {}", dir.display());
    files
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("?")
                .to_string();
            let bytes = fs::read(&path).expect("read corpus file");
            (name, bytes)
        })
        .collect()
}

fn corpus() -> &'static CorpusSet {
    static CORPUS: OnceLock<CorpusSet> = OnceLock::new();
    CORPUS.get_or_init(|| CorpusSet {
        jpeg: load_dir("jpeg", "jpg"),
        png: load_dir("png", "png"),
        pdf: load_dir("pdf", "pdf"),
    })
}

fn files_for(kind: FileType) -> &'static [(String, Vec<u8>)] {
    match kind {
        FileType::Jpeg => &corpus().jpeg,
        FileType::Png => &corpus().png,
        FileType::Pdf => &corpus().pdf,
        // D-137 and D-142 formats have no H-47 corpus; tests/office_sqlite.rs
        // and tests/archives_media.rs check their prefix verdicts.
        FileType::Docx
        | FileType::Xlsx
        | FileType::Sqlite
        | FileType::Pptx
        | FileType::Mp4
        | FileType::Zip
        | FileType::Rar
        | FileType::Custom => &[],
    }
}

fn analyze_kind(kind: FileType, data: &[u8], at_limit: bool) -> Need {
    analyze_with_limits(
        kind,
        data,
        at_limit,
        PdfEofMode::Smart,
        ValidationLimits::default(),
    )
}

fn fmt_analysis(out: &mut String, analysis: &Analysis) {
    let _ = writeln!(
        out,
        "end={}|complete={}|score={}|wh={:?}/{:?}|status={:?}|vp={}|suffix={:?}",
        analysis.end,
        analysis.complete,
        analysis.score,
        analysis.width,
        analysis.height,
        analysis.status(false),
        analysis.validated_prefix,
        analysis.repair_suffix
    );
    for note in &analysis.notes {
        let _ = writeln!(out, "note|{note}");
    }
    for check in &analysis.integrity_checks {
        let _ = writeln!(out, "check|{}|{:?}|{}", check.name, check.ok, check.note);
    }
}

fn fmt_need(out: &mut String, kind: FileType, tag: &str, need: &Need) {
    let _ = writeln!(out, "{kind:?}|{tag}");
    match need {
        Need::Analyzed(analysis) => {
            let _ = writeln!(out, "analyzed");
            fmt_analysis(out, analysis);
        }
        Need::More => {
            let _ = writeln!(out, "more");
        }
        Need::Reject(reason) => {
            let _ = writeln!(out, "reject|{reason}");
        }
        Need::WorkLimit => {
            let _ = writeln!(out, "work_limit");
        }
    }
}

fn analysis_eq(left: &Analysis, right: &Analysis) -> bool {
    let mut a = String::new();
    let mut b = String::new();
    fmt_analysis(&mut a, left);
    fmt_analysis(&mut b, right);
    a == b
}

fn describe(need: &Need) -> String {
    let mut out = String::new();
    fmt_need(&mut out, FileType::Jpeg, "describe", need);
    out
}

/// The H-47 property for one prefix. `full` is the input the scanner would
/// reach after growing the window to its hard limit.
fn check_prefix(kind: FileType, tag: &str, full: &[u8], prefix_len: usize) {
    let Some(prefix) = full.get(..prefix_len) else {
        panic!("{tag}: prefix {prefix_len} beyond {} bytes", full.len());
    };
    let early = analyze_kind(kind, prefix, false);
    if matches!(early, Need::More) {
        return;
    }
    let late = analyze_kind(kind, full, true);
    match (&early, &late) {
        // The work budget is not a structural verdict; it is only reachable
        // through the metered scanner path, not `analyze_with_limits`.
        (Need::WorkLimit, _) => {}
        (Need::Analyzed(a), Need::Analyzed(b)) if analysis_eq(a, b) => {}
        (Need::Reject(a), Need::Reject(b)) if a == b => {}
        _ => panic!(
            "{tag}: final verdict at prefix {prefix_len}/{} changed when the window grew\n\
             prefix: {}\nfull:   {}",
            full.len(),
            describe(&early),
            describe(&late),
        ),
    }
}

fn check_every_prefix(kind: FileType, tag: &str, full: &[u8]) {
    for prefix_len in 0..=full.len() {
        check_prefix(kind, tag, full, prefix_len);
    }
}

fn deterministic_tail(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

/// Small deterministic inputs whose every prefix is checked. Heads are short
/// enough to reach the interesting regions (JPEG SOS at ~230-811 bytes, PNG
/// IDAT at ~37-250 bytes) while keeping the exhaustive loop cheap.
fn exhaustive_inputs(kind: FileType) -> Vec<(String, Vec<u8>)> {
    let files = files_for(kind);
    let representatives = [0usize, files.len() / 2, files.len() - 1];
    let mut out = Vec::new();
    for (index, file_index) in representatives.into_iter().enumerate() {
        let Some((name, base)) = files.get(file_index) else {
            continue;
        };
        let head = base.get(..base.len().min(EXHAUSTIVE_HEAD)).unwrap_or(base);
        out.push((format!("{name}:head"), head.to_vec()));
        for (cut_index, cut) in [head.len() / 4, head.len() / 2, head.len() * 3 / 4]
            .into_iter()
            .enumerate()
        {
            let Some(prefix) = head.get(..cut) else {
                continue;
            };
            out.push((format!("{name}:cut{cut_index}"), prefix.to_vec()));

            let mut ff = prefix.to_vec();
            ff.extend(std::iter::repeat_n(0xFF, 3));
            out.push((format!("{name}:cut{cut_index}:ff3"), ff));

            let mut junk = prefix.to_vec();
            junk.extend_from_slice(&deterministic_tail(0x4700 + index as u64, 32));
            out.push((format!("{name}:cut{cut_index}:junk"), junk));

            // A splice of another corpus head directly after the cut.
            if let Some((other_name, other)) = files.get((file_index + 1) % files.len()) {
                let other_head = other.get(..other.len().min(512)).unwrap_or(other);
                let mut spliced = prefix.to_vec();
                spliced.extend_from_slice(other_head);
                out.push((
                    format!("{name}:cut{cut_index}:splice:{other_name}"),
                    spliced,
                ));
            }
        }
    }
    out
}

/// Seeded builder for the proptest layer: a corpus head plus the mutation
/// families named by the harness (truncate, flip, splice, append FF runs and
/// random bytes).
fn mutated_input(kind: FileType, seed: u64) -> Vec<u8> {
    let files = files_for(kind);
    let mut rng = Rng::new(seed ^ 0x4834_3700_0000_0001);
    let base = &files[rng.below(files.len())].1;
    let cap = base
        .len()
        .min(1024 + rng.below(MUTATION_HEAD.saturating_sub(1024)));
    let mut bytes = base.get(..cap).unwrap_or(base).to_vec();
    for _ in 0..=rng.below(3) {
        mutate(&mut bytes, &mut rng, files);
    }
    if rng.below(2) == 0 {
        let run = 1 + rng.below(8);
        bytes.extend(std::iter::repeat_n(0xFF, run));
    } else {
        let len = 1 + rng.below(64);
        bytes.extend_from_slice(&deterministic_tail(rng.next(), len));
    }
    bytes
}

fn mutate(bytes: &mut Vec<u8>, rng: &mut Rng, files: &[(String, Vec<u8>)]) {
    match rng.below(6) {
        0 => {
            for _ in 0..=rng.below(8) {
                if bytes.is_empty() {
                    break;
                }
                let pos = rng.below(bytes.len());
                bytes[pos] ^= 1u8 << rng.below(8);
            }
        }
        1 => {
            if !bytes.is_empty() {
                let len = 1 + rng.below(32.min(bytes.len()));
                let pos = rng.below(bytes.len() - len + 1);
                bytes[pos..pos + len].fill((rng.next() & 0xFF) as u8);
            }
        }
        2 => {
            let len = 1 + rng.below(32);
            let pos = rng.below(bytes.len() + 1);
            let add = deterministic_tail(rng.next(), len);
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
            let other = &files[rng.below(files.len())].1;
            let len = 1 + rng.below(other.len().min(1024));
            let pos = rng.below(other.len() - len + 1);
            let at = rng.below(bytes.len() + 1);
            bytes.splice(at..at, other[pos..pos + len].iter().copied());
        }
    }
}

#[test]
fn every_final_prefix_verdict_is_stable_across_all_three_formats() {
    for kind in H47_KINDS {
        for (tag, input) in exhaustive_inputs(kind) {
            check_every_prefix(kind, &format!("{kind:?}:{tag}"), &input);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// Sampled prefixes of corpus-derived mutations. The deterministic test
    /// above exhausts every prefix of the small heads; this one explores
    /// deeper buffers and arbitrary cut points.
    #[test]
    fn sampled_final_prefix_verdicts_are_stable(
        kind_index in 0usize..3,
        seed in any::<u64>(),
        fraction in 0u64..=1000,
        second in 0usize..4,
    ) {
        let kind = H47_KINDS[kind_index];
        let full = mutated_input(kind, seed);
        if !full.is_empty() {
            let primary = full.len().saturating_mul(fraction as usize) / 1000;
            check_prefix(kind, &format!("{kind:?}:seed={seed}:sampled"), &full, primary);
            for offset in 0..=second {
                let len = (full.len() / 4).saturating_mul(offset.min(3)).min(full.len());
                check_prefix(kind, &format!("{kind:?}:seed={seed}:quarter{offset}"), &full, len);
            }
        }
    }
}

/// End of the first SOS segment (the start of entropy-coded data), or `None`.
fn jpeg_sos_end(data: &[u8]) -> Option<usize> {
    let mut pos = 2usize;
    while pos + 4 <= data.len() {
        if data.get(pos) != Some(&0xFF) {
            return None;
        }
        let marker = *data.get(pos + 1)?;
        let len = usize::from(u16::from_be_bytes([
            *data.get(pos + 2)?,
            *data.get(pos + 3)?,
        ]));
        let end = pos.checked_add(2)?.checked_add(len)?;
        if marker == 0xDA {
            return (end <= data.len()).then_some(end);
        }
        pos = end;
    }
    None
}

/// End of the first complete IDAT chunk (including its CRC), or `None`.
fn png_first_idat_end(data: &[u8]) -> Option<usize> {
    let mut pos = 8usize;
    while pos + 8 <= data.len() {
        let len = usize::try_from(u32::from_be_bytes([
            *data.get(pos)?,
            *data.get(pos + 1)?,
            *data.get(pos + 2)?,
            *data.get(pos + 3)?,
        ]))
        .ok()?;
        let chunk_end = pos.checked_add(12)?.checked_add(len)?;
        if chunk_end > data.len() {
            return None;
        }
        if data.get(pos + 4..pos + 8) == Some(b"IDAT") {
            return Some(chunk_end);
        }
        pos = chunk_end;
    }
    None
}

#[test]
fn jpeg_marker_straddling_the_buffer_end_still_requests_more() {
    let jpeg = &files_for(FileType::Jpeg)[0].1;
    let sos_end = jpeg_sos_end(jpeg).expect("corpus JPEG has SOS");
    let mut data = jpeg.get(..sos_end).expect("SOS end").to_vec();
    data.extend_from_slice(&[0x00, 0x11, 0x22, 0x33]);
    // FF C4 needs a two-byte DHT length; only the high byte is present.
    data.extend_from_slice(&[0xFF, 0xC4, 0x00]);
    assert!(
        matches!(analyze_kind(FileType::Jpeg, &data, false), Need::More),
        "a DHT segment crossing the buffer end must ask for more"
    );
    // Completing the length with a value below 2 decides the verdict.
    data.push(0x00);
    match analyze_kind(FileType::Jpeg, &data, false) {
        Need::Analyzed(analysis) => assert!(!analysis.complete),
        other => panic!("a complete invalid length is final: {}", describe(&other)),
    }

    // A reserved marker is decided in the buffer without any growth.
    let mut reserved = jpeg.get(..sos_end).expect("SOS end").to_vec();
    reserved.extend_from_slice(&[0x00, 0x11, 0xFF, 0x02]);
    assert!(
        matches!(
            analyze_kind(FileType::Jpeg, &reserved, false),
            Need::Analyzed(_)
        ),
        "an invalid continuation that cannot change must be final"
    );
}

#[test]
fn png_chunk_type_and_length_are_decided_only_when_present() {
    let png = &files_for(FileType::Png)[0].1;
    let idat_end = png_first_idat_end(png).expect("corpus PNG has a complete IDAT");
    // Complete alphabetic type, declared payload far beyond the buffer: not
    // an invalid type, so the parser must ask for more.
    let mut truncated_payload = png.get(..idat_end).expect("IDAT end").to_vec();
    truncated_payload.extend_from_slice(&1000u32.to_be_bytes());
    truncated_payload.extend_from_slice(b"tEXt");
    assert!(
        matches!(
            analyze_kind(FileType::Png, &truncated_payload, false),
            Need::More
        ),
        "a complete type with a short payload must ask for more"
    );
    // A type that is already non-alphabetic is final even before at_limit.
    let mut bad_type = png.get(..idat_end).expect("IDAT end").to_vec();
    bad_type.extend_from_slice(&0u32.to_be_bytes());
    bad_type.extend_from_slice(&[0x00, 0x01, 0x02, 0x03]);
    match analyze_kind(FileType::Png, &bad_type, false) {
        Need::Analyzed(analysis) => assert!(!analysis.complete),
        other => panic!(
            "invalid chunk type after IDAT is final: {}",
            describe(&other)
        ),
    }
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

/// Exact copy of the H-44 differential mutator; changing it changes the
/// pinned digests.
fn differential_mutate(base: &[u8], rng: &mut Rng) -> Vec<u8> {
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

/// The analysis text at the read limit. The H-47 edits only make a final
/// verdict arrive earlier; at `at_limit = true` the old and new parsers must
/// produce the same `Analysis` values (and the same `Reject` reasons).
pub fn analysis_text(with_mutations: bool) -> String {
    let mut out = String::new();
    let mut all = Vec::new();
    for kind in H47_KINDS {
        for (name, bytes) in files_for(kind) {
            let need = analyze_kind(kind, bytes, true);
            fmt_need(&mut out, kind, &format!("orig:{name}"), &need);
            all.push((kind, name.clone(), bytes.clone()));
        }
    }
    if !with_mutations {
        return out;
    }
    let mut rng = Rng::new(0x4834_3747_4834_3747);
    for case in 0..10_000usize {
        let (kind, name, base) = &all[case % all.len()];
        let bytes = differential_mutate(base, &mut rng);
        let need = analyze_kind(*kind, &bytes, true);
        fmt_need(&mut out, *kind, &format!("mut:{case}:{name}"), &need);
    }
    out
}

#[test]
fn corpus_analysis_at_limit_matches_the_pre_h47_oracle() {
    // Oracle: the complete corpus analysed by the 8d98a3c parsers at
    // `at_limit = true`. Pins the corpus part as a fast regression guard.
    assert_eq!(
        sha256_hex(analysis_text(false).as_bytes()),
        "2372da9fc490d803e155294d2cda84abea68f49e417a6fb03b950f46d59f4564"
    );
}

#[test]
#[ignore = "10,000-mutation differential; run with --release -- --ignored"]
fn corpus_and_10000_mutations_match_the_pre_h47_oracle() {
    // D-790: re-pinned after D-275. Three mutated PNGs differ from the
    // 8d98a3c text, all by that decision: two chunk lengths between 256 MiB
    // and 2^31-1 are now cut chunks (truncated, not refused), and one above
    // 2^31-1 is refused with the new reason. Every other line is unchanged.
    assert_eq!(
        sha256_hex(analysis_text(true).as_bytes()),
        "e7ebefc3291b2ab984aaa28439e6bb212e5cb1175331b005fdad86469ed597d0"
    );
}

/// D-127: inputs whose final prefix verdict used to differ from the verdict of
/// the whole input. Every prefix of each one is checked, not a sample.
#[test]
fn d127_every_prefix_of_the_known_violating_pdf_inputs_is_stable() {
    const SEEDS: [(u64, &str); 4] = [
        (
            3_753_486_133_321_194_020,
            "CI run 48972752296: 227 stray bytes, then an update with its own footer",
        ),
        (
            66_920_225_152_164_658,
            "stray text of 80 bytes before the revision marker",
        ),
        (
            60_913_420_958_372_658,
            "marker inside 64 bytes of the footer, window cut before it",
        ),
        (
            10_595_458_534_430_886_781,
            "first revision without objects, update follows",
        ),
    ];
    for (seed, shape) in SEEDS {
        let full = mutated_input(FileType::Pdf, seed);
        check_every_prefix(FileType::Pdf, &format!("Pdf:seed={seed}:{shape}"), &full);
    }
}
