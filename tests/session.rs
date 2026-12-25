//! `--save-session` / `--resume`: a resumed scan carves exactly what a fresh
//! scan with the same settings carves, and a session that does not belong to
//! the image or the settings is refused instead of trusted.

mod common;

use common::{png_1x1, scan_options, MemSource, JPEG_1X1};
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanReport};
use lazare::session::SessionSpec;
use lazare::signatures::FileType;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Files and decoys at 4 KiB boundaries: three JPEGs, two PNGs, a header with
/// no body (a candidate that never carves) and a PNG signature on its own.
fn image() -> Vec<u8> {
    let mut image = vec![0u8; 4096];
    let mut put = |payload: &[u8]| {
        image.extend_from_slice(payload);
        let pad = 4096 - payload.len() % 4096 + 4096;
        image.extend(std::iter::repeat_n(0u8, pad));
    };
    put(JPEG_1X1);
    put(&png_1x1());
    put(&JPEG_1X1[..20]);
    put(JPEG_1X1);
    put(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    put(&png_1x1());
    put(JPEG_1X1);
    image
}

fn run(
    image: &[u8],
    out: &Path,
    types: Vec<FileType>,
    session: SessionSpec,
    tweak: impl FnOnce(&mut lazare::scan::ScanOptions),
) -> anyhow::Result<ScanReport> {
    let source = MemSource::new(image.to_vec());
    let mut opts = scan_options(types, ScanMode::Raw);
    opts.min_size = 1;
    tweak(&mut opts);
    let regions = Default::default();
    let input = ScanInput {
        source: &source,
        image: "case/card.img",
        image_identity: None,
        image_len: u64::try_from(image.len()).unwrap(),
        volumes: &[],
        extra_extents: &[],
        out_dir: out,
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let ctx = ScanContext {
        session,
        ..ScanContext::default()
    };
    run_scan(&input, &opts, &ctx)
}

fn save_to(path: &Path) -> SessionSpec {
    SessionSpec {
        save: Some(path.to_path_buf()),
        resume: None,
    }
}

fn resume_from(path: &Path) -> SessionSpec {
    SessionSpec {
        save: None,
        resume: Some(path.to_path_buf()),
    }
}

fn files(report: &ScanReport) -> serde_json::Value {
    serde_json::to_value(&report.files).unwrap()
}

fn codes(report: &ScanReport) -> Vec<&str> {
    report.warnings.iter().map(|w| w.code.as_str()).collect()
}

fn both() -> Vec<FileType> {
    vec![FileType::Jpeg, FileType::Png]
}

#[test]
fn a_resumed_scan_carves_exactly_what_a_fresh_scan_carves() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("nested/dir/card.session");
    let image = image();
    let first = run(
        &image,
        &dir.path().join("first"),
        both(),
        save_to(&session),
        |_| {},
    )
    .unwrap();
    assert_eq!(first.files.len(), 5, "{:?}", first.warnings);
    assert!(session.is_file(), "the session is written, parents created");
    assert!(
        std::fs::read_dir(session.parent().unwrap())
            .unwrap()
            .all(|e| !e.unwrap().file_name().to_string_lossy().contains("tmp")),
        "no temporary file stays next to the session"
    );
    assert!(!codes(&first).contains(&"SESSION_RESUMED"));

    let resumed = run(
        &image,
        &dir.path().join("second"),
        both(),
        resume_from(&session),
        |_| {},
    )
    .unwrap();
    assert_eq!(files(&first), files(&resumed));
    assert_eq!(first.stats.candidates, resumed.stats.candidates);
    assert!(codes(&resumed).contains(&"SESSION_RESUMED"));
    assert_eq!(
        resumed.bytes_scanned, 0,
        "a resumed run reads no image to search"
    );
    for file in &resumed.files {
        let a = std::fs::read(Path::new(&first.output_dir).join(&file.path)).unwrap();
        let b = std::fs::read(Path::new(&resumed.output_dir).join(&file.path)).unwrap();
        assert_eq!(a, b, "{}", file.path);
    }
}

#[test]
fn a_resume_with_other_second_stage_settings_equals_a_fresh_scan_with_them() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("card.session");
    let image = image();
    run(
        &image,
        &dir.path().join("saved"),
        both(),
        save_to(&session),
        |_| {},
    )
    .unwrap();
    let png_len = u64::try_from(png_1x1().len()).unwrap();
    let jpeg_len = u64::try_from(JPEG_1X1.len()).unwrap();
    assert_ne!(
        png_len, jpeg_len,
        "the fixture sizes must tell the types apart"
    );
    // Dropping everything smaller than the larger fixture removes one type.
    let larger = png_len.max(jpeg_len);
    type Tweak = Box<dyn Fn(&mut lazare::scan::ScanOptions)>;
    let variants: Vec<(&str, Tweak)> = vec![
        ("default", Box::new(|_| {})),
        (
            "drop the smaller type",
            Box::new(move |o| (o.min_size, o.min_complete_size) = (larger, larger)),
        ),
        (
            "lower score and repair",
            Box::new(|o| {
                o.min_score = 0;
                o.repair = true;
            }),
        ),
    ];
    let mut distinct = std::collections::BTreeSet::new();
    for (name, tweak) in &variants {
        let fresh = run(
            &image,
            &dir.path().join(format!("fresh-{name}")),
            both(),
            SessionSpec::default(),
            |o| tweak(o),
        )
        .unwrap();
        let resumed = run(
            &image,
            &dir.path().join(format!("resumed-{name}")),
            both(),
            resume_from(&session),
            |o| tweak(o),
        )
        .unwrap();
        assert_eq!(files(&fresh), files(&resumed), "{name}");
        distinct.insert(fresh.files.len());
    }
    assert!(
        distinct.len() > 1,
        "the variants must change the result, or the comparison proves nothing: {distinct:?}"
    );
}

#[test]
fn a_resume_for_a_subset_of_the_types_equals_a_fresh_scan_of_that_subset() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("card.session");
    let image = image();
    run(
        &image,
        &dir.path().join("saved"),
        both(),
        save_to(&session),
        |_| {},
    )
    .unwrap();
    for subset in [vec![FileType::Png], vec![FileType::Jpeg]] {
        let label = subset[0].label();
        let fresh = run(
            &image,
            &dir.path().join(format!("fresh-{label}")),
            subset.clone(),
            SessionSpec::default(),
            |_| {},
        )
        .unwrap();
        let resumed = run(
            &image,
            &dir.path().join(format!("resumed-{label}")),
            subset,
            resume_from(&session),
            |_| {},
        )
        .unwrap();
        assert!(!fresh.files.is_empty());
        assert_eq!(files(&fresh), files(&resumed), "{label}");
        assert_eq!(fresh.stats.candidates, resumed.stats.candidates, "{label}");
    }
    // A type the session did not search for cannot be answered from it.
    let error = run(
        &image,
        &dir.path().join("pdf"),
        vec![FileType::Pdf],
        resume_from(&session),
        |_| {},
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("every requested type"),
        "{error:#}"
    );
}

#[test]
fn a_session_that_stopped_at_the_candidate_limit_reproduces_that_limit() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("card.session");
    let image = image();
    let limited = |o: &mut lazare::scan::ScanOptions| o.max_candidates = 3;
    let fresh = run(
        &image,
        &dir.path().join("fresh"),
        both(),
        save_to(&session),
        limited,
    )
    .unwrap();
    assert!(
        codes(&fresh).contains(&"CANDIDATE_LIMIT"),
        "{:?}",
        fresh.warnings
    );
    let resumed = run(
        &image,
        &dir.path().join("resumed"),
        both(),
        resume_from(&session),
        limited,
    )
    .unwrap();
    assert!(codes(&resumed).contains(&"CANDIDATE_LIMIT"));
    assert_eq!(files(&fresh), files(&resumed));
    // A different limit or type set would have found other candidates.
    let error = run(
        &image,
        &dir.path().join("wider"),
        both(),
        resume_from(&session),
        |o| o.max_candidates = 50,
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("candidate limit"),
        "{error:#}"
    );
}

/// D-135 (review bug 4): a session saved below its limit cannot answer a run
/// with a lower limit.  A fresh run stops at that limit with
/// `CANDIDATE_LIMIT`, so the resume must not quietly carve everything.
#[test]
fn a_resume_with_a_lower_candidate_limit_than_the_session_holds_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("card.session");
    let image = image();
    let saved = run(
        &image,
        &dir.path().join("saved"),
        both(),
        save_to(&session),
        |o| o.max_candidates = 50,
    )
    .unwrap();
    assert!(!codes(&saved).contains(&"CANDIDATE_LIMIT"));
    let fresh = run(
        &image,
        &dir.path().join("fresh"),
        both(),
        SessionSpec::default(),
        |o| o.max_candidates = 2,
    )
    .unwrap();
    assert!(codes(&fresh).contains(&"CANDIDATE_LIMIT"));
    let error = run(
        &image,
        &dir.path().join("resumed"),
        both(),
        resume_from(&session),
        |o| o.max_candidates = 2,
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("candidate limit of 2"),
        "{error:#}"
    );
    // A limit at least as large as the saved list still resumes.
    let resumed = run(
        &image,
        &dir.path().join("resumed-wide"),
        both(),
        resume_from(&session),
        |o| o.max_candidates = 20,
    )
    .unwrap();
    assert_eq!(files(&saved), files(&resumed));
}

#[test]
fn a_session_for_another_image_or_other_discovery_settings_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("card.session");
    let image = image();
    run(
        &image,
        &dir.path().join("saved"),
        both(),
        save_to(&session),
        |_| {},
    )
    .unwrap();
    let refused = |image: &[u8], name: &str, tweak: &dyn Fn(&mut lazare::scan::ScanOptions)| {
        let error = run(
            image,
            &dir.path().join(name),
            both(),
            resume_from(&session),
            |o| tweak(o),
        )
        .unwrap_err();
        format!("{error:#}")
    };
    // Same length, one byte changed in the first block.
    let mut other = image.clone();
    other[10] ^= 1;
    assert!(refused(&other, "content", &|_| {}).contains("fingerprint"));
    // Shorter image.
    let shorter = &image[..image.len() - 4096];
    assert!(refused(shorter, "length", &|_| {}).contains("bytes"));
    // Another chunk size or alignment changes which headers are found.
    assert!(refused(&image, "chunk", &|o| o.chunk_size = 256 * 1024).contains("chunk"));
    assert!(refused(&image, "align", &|o| o.align =
        lazare::scan::AlignMode::Sector)
    .contains("alignment"));
    // A session is not a way around an unreadable file.
    let missing = run(
        &image,
        &dir.path().join("missing"),
        both(),
        resume_from(&dir.path().join("absent.session")),
        |_| {},
    )
    .unwrap_err();
    assert!(format!("{missing:#}").contains("cannot open session"));
}

#[test]
fn a_damaged_or_hostile_session_file_is_an_error_not_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("card.session");
    let image = image();
    run(
        &image,
        &dir.path().join("saved"),
        both(),
        save_to(&session),
        |_| {},
    )
    .unwrap();
    let text = std::fs::read_to_string(&session).unwrap();
    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("truncated", text.as_bytes()[..text.len() / 2].to_vec()),
        ("not json", b"\x00\x01\x02garbage".to_vec()),
        ("wrong shape", b"{\"format\":\"lazare-session\"}".to_vec()),
        (
            "array",
            b"[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[".to_vec(),
        ),
    ];
    // A candidate that points far outside the image.
    cases.push((
        "offset beyond the image",
        text.replacen(
            "\"candidates\":[[",
            "\"candidates\":[[18446744073709551615,0,0,\"jpeg\",\"ffd8ffe000104a46\"],[",
            1,
        )
        .into_bytes(),
    ));
    // A list longer than the session's own limit.
    cases.push((
        "more candidates than the limit",
        text.replacen("\"max_candidates\":1000000", "\"max_candidates\":1", 1)
            .into_bytes(),
    ));
    for (name, bytes) in cases {
        let broken = dir.path().join("broken.session");
        std::fs::write(&broken, &bytes).unwrap();
        let result = run(
            &image,
            &dir.path().join(format!("out-{}", name.replace(' ', "-"))),
            both(),
            resume_from(&broken),
            |_| {},
        );
        assert!(result.is_err(), "{name} was accepted");
    }
}

#[test]
fn discovery_cut_short_saves_no_session() {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("card.session");
    let report = run(
        &image(),
        &dir.path().join("out"),
        both(),
        save_to(&session),
        |o| o.time_budget = Duration::from_nanos(1),
    )
    .unwrap();
    assert!(
        !session.exists(),
        "an unfinished discovery must not be saved"
    );
    assert!(
        codes(&report).contains(&"SESSION_NOT_SAVED"),
        "{:?}",
        report.warnings
    );
}

#[test]
fn a_session_that_cannot_be_written_is_a_warning_and_the_scan_still_completes() {
    let dir = tempfile::tempdir().unwrap();
    // A directory sits where the session file should go.
    let session = dir.path().join("occupied");
    std::fs::create_dir(&session).unwrap();
    let report = run(
        &image(),
        &dir.path().join("out"),
        both(),
        save_to(&session),
        |_| {},
    )
    .unwrap();
    assert_eq!(report.files.len(), 5);
    assert!(codes(&report).contains(&"SESSION_NOT_SAVED"));
    assert!(session.is_dir());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

fn lazare(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn json_files(path: &Path) -> serde_json::Value {
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    report["files"].clone()
}

#[test]
fn the_cli_saves_and_resumes_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let img: PathBuf = dir.path().join("card.img");
    std::fs::write(&img, image()).unwrap();
    let img = img.to_str().unwrap();
    let common = ["--no-fs", "--min-size", "1", "--quiet"];
    let run = |name: &str, extra: &[&str]| {
        let mut args = vec!["scan", img, "-o", name, "--json-report"];
        let json = format!("{name}.json");
        args.push(&json);
        args.extend(common);
        args.extend(extra);
        let result = lazare(dir.path(), &args);
        (result, dir.path().join(&json))
    };

    let ((code, _, err), fresh_json) = run("o1", &["--save-session", "card.session"]);
    assert_eq!(code, 0, "{err}");
    assert!(dir.path().join("card.session").is_file());

    let ((code, _, err), resumed_json) = run("o2", &["--resume", "card.session"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(json_files(&fresh_json), json_files(&resumed_json));
    assert_eq!(json_files(&fresh_json).as_array().unwrap().len(), 5);
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&resumed_json).unwrap()).unwrap();
    let resumed_codes: Vec<&str> = report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert!(
        resumed_codes.contains(&"SESSION_RESUMED"),
        "{resumed_codes:?}"
    );

    // The two flags exclude each other.
    let ((code, _, err), _) = run("o3", &["--save-session", "a", "--resume", "b"]);
    assert_eq!(code, 2, "{err}");

    // A refused resume is an error exit, and the same output directory can be
    // used again afterwards.
    std::fs::write(dir.path().join("bad.session"), b"{}").unwrap();
    let ((code, _, err), _) = run("o4", &["--resume", "bad.session"]);
    assert_ne!(code, 0);
    assert!(err.contains("session"), "{err}");
    let ((code, _, err), _) = run("o4", &["--save-session", "again.session"]);
    assert_eq!(code, 0, "{err}");
}

#[cfg(unix)]
#[test]
fn d525_a_fifo_session_or_config_is_refused_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("card.img"), image()).unwrap();
    for name in ["s.fifo", "c.fifo"] {
        assert!(Command::new("mkfifo")
            .arg(dir.path().join(name))
            .status()
            .unwrap()
            .success());
    }
    // D-647: each run is killed and the test fails at the bound, instead of
    // the elapsed time being checked only after a blocked run returned.
    let limit = Duration::from_secs(30);
    let (code, _, err) = common::lazare_within(
        dir.path(),
        &[
            "scan", "card.img", "-o", "o1", "--no-fs", "--resume", "s.fifo",
        ],
        limit,
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("not a regular file"), "{err}");
    let (code, _, err) = common::lazare_within(
        dir.path(),
        &["scan", "card.img", "-o", "o2", "--config", "c.fifo"],
        limit,
    );
    assert_ne!(code, 0, "{err}");
    assert!(err.contains("not a regular file"), "{err}");
}
