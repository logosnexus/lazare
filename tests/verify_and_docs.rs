//! D-414..D-416: `lazare verify`, `lazare completions` and `lazare man`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lazare")
}

fn run(args: &[&str]) -> Output {
    Command::new(bin()).args(args).output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// An output directory as `scan --manifest --json-report` leaves it.
fn scan_dir(root: &Path) -> (PathBuf, PathBuf) {
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    fs::create_dir(out.join("part1")).unwrap();
    let files = [
        ("00001_jpg_0000000000000000.jpg", b"first file".as_slice()),
        (
            "part1/00002_png_0000000000001000.png",
            b"second file".as_slice(),
        ),
    ];
    let mut manifest = String::new();
    let mut entries = Vec::new();
    for (path, data) in files {
        fs::write(out.join(path), data).unwrap();
        manifest.push_str(&format!("# {path} validity=structural\n"));
        manifest.push_str(&format!("{}  {path}\n", sha256(data)));
        entries.push(serde_json::json!({ "path": path, "sha256": sha256(data), "seq": 1 }));
    }
    fs::write(out.join("SHA256SUMS"), manifest).unwrap();
    let report = root.join("report.json");
    fs::write(
        &report,
        serde_json::json!({ "schema_version": 2, "files": entries }).to_string(),
    )
    .unwrap();
    (out, report)
}

#[test]
fn d414_an_untouched_directory_matches() {
    let dir = tempfile::tempdir().unwrap();
    let (out, report) = scan_dir(dir.path());
    let result = run(&["verify", out.to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(0), "{}", stdout(&result));
    assert!(stdout(&result).contains("every file matches: 2 ok"));
    let both = run(&[
        "verify",
        out.to_str().unwrap(),
        "--report",
        report.to_str().unwrap(),
        "--strict",
    ]);
    assert_eq!(both.status.code(), Some(0), "{}", stdout(&both));
    let only_report = run(&[
        "verify",
        out.to_str().unwrap(),
        "--report",
        report.to_str().unwrap(),
        "--no-manifest",
    ]);
    assert_eq!(
        only_report.status.code(),
        Some(0),
        "{}",
        stdout(&only_report)
    );
}

#[test]
fn d414_a_changed_missing_or_unlisted_file_fails_with_exit_5() {
    let dir = tempfile::tempdir().unwrap();
    let (out, report) = scan_dir(dir.path());
    fs::write(out.join("00001_jpg_0000000000000000.jpg"), b"changed").unwrap();
    fs::remove_file(out.join("part1/00002_png_0000000000001000.png")).unwrap();
    fs::write(out.join("stray.bin"), b"?").unwrap();
    let result = run(&[
        "verify",
        out.to_str().unwrap(),
        "--report",
        report.to_str().unwrap(),
        "--strict",
        "--json",
    ]);
    assert_eq!(result.status.code(), Some(5), "{}", stdout(&result));
    let lines: Vec<serde_json::Value> = stdout(&result)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let status = |path: &str| {
        lines
            .iter()
            .find(|l| l["path"] == path)
            .map(|l| l["status"].as_str().unwrap().to_string())
    };
    assert_eq!(
        status("00001_jpg_0000000000000000.jpg").as_deref(),
        Some("failed")
    );
    assert_eq!(
        status("part1/00002_png_0000000000001000.png").as_deref(),
        Some("missing")
    );
    assert_eq!(status("stray.bin").as_deref(), Some("unlisted"));
    let summary = lines.last().unwrap();
    assert_eq!(summary["event"], "summary");
    assert_eq!(summary["match"], false);
}

#[test]
fn d414_listed_paths_cannot_leave_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = scan_dir(dir.path());
    let secret = dir.path().join("secret");
    fs::write(&secret, b"outside").unwrap();
    let mut manifest = fs::read_to_string(out.join("SHA256SUMS")).unwrap();
    manifest.push_str(&format!("{}  ../secret\n", sha256(b"outside")));
    manifest.push_str(&format!("{}  {}\n", sha256(b"outside"), secret.display()));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, out.join("link")).unwrap();
        manifest.push_str(&format!("{}  link\n", sha256(b"outside")));
    }
    fs::write(out.join("SHA256SUMS"), manifest).unwrap();
    let result = run(&["verify", out.to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(5), "{}", stdout(&result));
    let text = stdout(&result);
    assert!(text.contains("ERROR: ../secret"), "{text}");
    assert!(!text.contains("OK: ../secret"), "{text}");
    #[cfg(unix)]
    assert!(
        text.contains("ERROR: link (the path goes through a symbolic link)"),
        "{text}"
    );
}

#[test]
fn d414_manifest_and_report_must_agree() {
    let dir = tempfile::tempdir().unwrap();
    let (out, report) = scan_dir(dir.path());
    let text = fs::read_to_string(&report)
        .unwrap()
        .replace(&sha256(b"first file"), &sha256(b"other"));
    fs::write(&report, text).unwrap();
    let result = run(&[
        "verify",
        out.to_str().unwrap(),
        "--report",
        report.to_str().unwrap(),
    ]);
    assert_eq!(result.status.code(), Some(5), "{}", stdout(&result));
    assert!(
        stdout(&result).contains("INCONSISTENT: 00001_jpg"),
        "{}",
        stdout(&result)
    );
}

#[test]
fn d414_nothing_to_compare_with_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = run(&["verify", dir.path().to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("SHA256SUMS"));
    let usage = run(&["verify", dir.path().to_str().unwrap(), "--no-manifest"]);
    assert_eq!(usage.status.code(), Some(2), "--no-manifest needs --report");
}

#[test]
fn d416_completion_scripts_for_every_shell() {
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        let result = run(&["completions", shell]);
        assert_eq!(result.status.code(), Some(0), "{shell}");
        let script = stdout(&result);
        assert!(
            script.contains("lazare") && script.contains("signatures"),
            "{shell}"
        );
        assert!(result.stderr.is_empty(), "{shell}: no banner on stderr");
    }
    assert_eq!(run(&["completions", "tcsh"]).status.code(), Some(2));
}

#[test]
fn d416_manual_pages() {
    let page = run(&["man"]);
    assert_eq!(page.status.code(), Some(0));
    let text = stdout(&page);
    assert!(
        text.contains(".TH lazare 1"),
        "{}",
        &text[..200.min(text.len())]
    );
    assert!(text.contains("verify"));

    let dir = tempfile::tempdir().unwrap();
    let result = run(&["man", "--output", dir.path().to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(0));
    let mut names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "lazare-completions.1",
            "lazare-image.1",
            "lazare-info.1",
            "lazare-man.1",
            "lazare-scan.1",
            "lazare-signatures.1",
            "lazare-verify.1",
            "lazare.1",
        ]
    );
    let scan = fs::read_to_string(dir.path().join("lazare-scan.1")).unwrap();
    assert!(
        scan.contains("\\-\\-signatures"),
        "the scan page lists every option"
    );
    #[cfg(unix)]
    {
        // D-524: manual pages are for every user of the system.
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.path().join("lazare.1"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644, "{mode:o}");
    }
    let missing = run(&["man", "--output", dir.path().join("nope").to_str().unwrap()]);
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn d520_lists_that_name_nothing_fail_and_bad_lines_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = scan_dir(dir.path());
    let stderr = |o: &Output| String::from_utf8_lossy(&o.stderr).into_owned();
    // An empty or comment-only manifest names nothing: exit 1.
    for text in ["", "# only a comment\n\n"] {
        fs::write(out.join("SHA256SUMS"), text).unwrap();
        let result = run(&["verify", out.to_str().unwrap()]);
        assert_eq!(
            result.status.code(),
            Some(1),
            "{text:?}: {}",
            stdout(&result)
        );
        assert!(
            stderr(&result).contains("lists no file"),
            "{}",
            stderr(&result)
        );
    }
    // So does a report whose files[] is empty.
    let empty = dir.path().join("empty.json");
    fs::write(&empty, r#"{"files":[]}"#).unwrap();
    let result = run(&[
        "verify",
        out.to_str().unwrap(),
        "--report",
        empty.to_str().unwrap(),
        "--no-manifest",
    ]);
    assert_eq!(result.status.code(), Some(1), "{}", stdout(&result));
    // A manifest of malformed lines only is reported line by line: exit 5.
    fs::write(out.join("SHA256SUMS"), "not a manifest line\n").unwrap();
    for json in [false, true] {
        let mut args = vec!["verify", out.to_str().unwrap()];
        if json {
            args.push("--json");
        }
        let result = run(&args);
        assert_eq!(result.status.code(), Some(5), "{}", stdout(&result));
        assert!(
            stdout(&result).contains("SHA256SUMS line 1"),
            "{}",
            stdout(&result)
        );
    }
    // An overlong line is one bad line; the other lines are still checked.
    let good = format!(
        "{}  00001_jpg_0000000000000000.jpg\n",
        sha256(b"first file")
    );
    let long = format!("{}  {}\n", sha256(b"x"), "a".repeat(20_000));
    fs::write(out.join("SHA256SUMS"), format!("{long}{good}")).unwrap();
    let result = run(&["verify", out.to_str().unwrap(), "-v"]);
    assert_eq!(result.status.code(), Some(5), "{}", stdout(&result));
    let text = stdout(&result);
    assert!(
        text.contains("ERROR: SHA256SUMS line 1 (longer than"),
        "{text}"
    );
    assert!(
        text.contains("OK: 00001_jpg_0000000000000000.jpg"),
        "{text}"
    );
}

/// D-807: the report of a scan that recovered nothing is no broken list. It
/// says that there are no files, and that holds or it does not.
#[test]
fn d807_the_report_of_a_scan_that_found_nothing_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    let (image, out, report) = (path("blank.img"), path("out"), path("report.json"));
    fs::write(&image, vec![0u8; 1 << 20]).unwrap();
    let scan = ["scan", &image, "-o", &out, "--quiet", "--manifest"];
    let scanned = run(&[&scan[..], &["--json-report", &report]].concat());
    assert_eq!(scanned.status.code(), Some(0), "{scanned:?}");

    // The empty manifest next to it agrees with the report.
    let with_report = ["verify", &out, "--report", &report, "--strict"];
    for more in [&[][..], &["--no-manifest"]] {
        let result = run(&[&with_report[..], more].concat());
        let text = stdout(&result);
        assert_eq!(result.status.code(), Some(0), "{more:?}: {result:?}");
        assert!(text.contains("nothing to check"), "{more:?}: {text}");
    }
    let json = run(&[&with_report[..], &["--json"]].concat());
    let summary: serde_json::Value = serde_json::from_str(stdout(&json).trim()).unwrap();
    assert_eq!(summary["checked"], 0, "{summary}");
    assert_eq!(summary["match"], true, "{summary}");

    // Another program's empty list says nothing about a scan.
    let other = path("other.json");
    fs::write(&other, r#"{"tool":"hasher 1.0","files":[]}"#).unwrap();
    let refused = run(&["verify", &out, "--report", &other]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    // By itself the empty manifest could as well be one that was cut short.
    let alone = run(&["verify", &out]);
    assert_eq!(alone.status.code(), Some(1), "{alone:?}");
    // A file that the scan did not write is still found.
    fs::write(dir.path().join("out/stray.bin"), b"?").unwrap();
    let stray = run(&with_report);
    assert_eq!(stray.status.code(), Some(5), "{stray:?}");
    assert!(stdout(&stray).contains("UNLISTED: stray.bin"), "{stray:?}");
}

#[cfg(unix)]
#[test]
fn d520_a_list_that_is_not_a_regular_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = scan_dir(dir.path());
    fs::remove_file(out.join("SHA256SUMS")).unwrap();
    let fifo = out.join("SHA256SUMS");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let started = std::time::Instant::now();
    let result = run(&["verify", out.to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(1));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "the FIFO blocked"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("not a regular file"), "{stderr}");
    // The manifest inside DIR is not followed through a link.
    fs::remove_file(&fifo).unwrap();
    let real = dir.path().join("elsewhere.sums");
    fs::write(
        &real,
        format!(
            "{}  00001_jpg_0000000000000000.jpg\n",
            sha256(b"first file")
        ),
    )
    .unwrap();
    std::os::unix::fs::symlink(&real, &fifo).unwrap();
    let result = run(&["verify", out.to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(1));
    // A directory named through a link is accepted.
    fs::remove_file(&fifo).unwrap();
    fs::rename(&real, &fifo).unwrap();
    let link = dir.path().join("out-link");
    std::os::unix::fs::symlink(&out, &link).unwrap();
    let result = run(&["verify", link.to_str().unwrap()]);
    assert_eq!(result.status.code(), Some(0), "{}", stdout(&result));
}

#[test]
fn d521_dot_paths_match_under_strict() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = scan_dir(dir.path());
    let manifest = fs::read_to_string(out.join("SHA256SUMS"))
        .unwrap()
        .replace("  00001_jpg", "  ./00001_jpg")
        .replace("  part1/", "  ./part1/./");
    fs::write(out.join("SHA256SUMS"), manifest).unwrap();
    let result = run(&["verify", out.to_str().unwrap(), "--strict"]);
    assert_eq!(result.status.code(), Some(0), "{}", stdout(&result));
}

#[cfg(unix)]
#[test]
fn d521_sha256sum_escaped_and_raw_byte_names() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("back\\slash.txt"), b"one").unwrap();
    fs::write(out.join("line\nbreak.txt"), b"two").unwrap();
    // macOS file systems refuse a name that is not UTF-8 (EILSEQ, 92); there
    // only the escaped names are checked. Any other error fails the test.
    let raw = std::ffi::OsStr::from_bytes(b"raw\xffname.bin");
    let raw_ok = match fs::write(out.join(raw), b"three") {
        Ok(()) => true,
        Err(e) if cfg!(target_os = "macos") && e.raw_os_error() == Some(92) => false,
        Err(e) => panic!("create a non-UTF-8 name: {e}"),
    };
    let mut manifest = format!("\\{}  back\\\\slash.txt\n", sha256(b"one"));
    manifest.push_str(&format!("\\{}  line\\nbreak.txt\n", sha256(b"two")));
    let mut bytes = manifest.into_bytes();
    if raw_ok {
        bytes.extend_from_slice(format!("{}  raw", sha256(b"three")).as_bytes());
        bytes.extend_from_slice(b"\xffname.bin\n");
    }
    fs::write(out.join("SHA256SUMS"), bytes).unwrap();
    let result = run(&["verify", out.to_str().unwrap(), "--strict", "-v"]);
    assert_eq!(result.status.code(), Some(0), "{}", stdout(&result));
    let text = stdout(&result);
    let expected = if raw_ok { 3 } else { 2 };
    assert!(
        text.contains(&format!("every file matches: {expected} ok")),
        "{text}"
    );
    assert!(text.contains("OK: line\\nbreak.txt"), "{text}");
}

/// D-645: a report string longer than the reader's cap is refused while it
/// is read, before it is held whole.
#[test]
fn d645_a_report_with_an_overlong_string_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (out, _) = scan_dir(dir.path());
    let report = dir.path().join("huge.json");
    let long = "a".repeat(2 << 20);
    fs::write(
        &report,
        format!(
            r#"{{"files":[{{"path":"{long}","sha256":"{}"}}]}}"#,
            sha256(b"x")
        ),
    )
    .unwrap();
    let result = run(&[
        "verify",
        out.to_str().unwrap(),
        "--report",
        report.to_str().unwrap(),
        "--no-manifest",
    ]);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("a string in the report is longer than"),
        "{stderr}"
    );
}
