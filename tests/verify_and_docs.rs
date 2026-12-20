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
    let missing = run(&["man", "--output", dir.path().join("nope").to_str().unwrap()]);
    assert_eq!(missing.status.code(), Some(1));
}
