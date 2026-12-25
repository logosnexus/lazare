//! Terminal presentation contract: what a run prints on a pipe, which streams
//! carry what, colour policy, verbosity, the log file, `--json`, a closed
//! stdout, error hints and the grouped `--help`.
//!
//! These tests read only the console; the engine's behaviour (files, report,
//! exit codes) is covered by the other test files, which must pass unchanged.

mod common;

use common::mixed_raw_image;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lazare")
}

fn image_file(dir: &Path) -> PathBuf {
    let path = dir.join("source.img");
    fs::write(&path, mixed_raw_image()).unwrap();
    path
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Arguments of a raw scan of the mixed image that carves three files.
fn base_args(dir: &Path, image: &Path) -> Vec<String> {
    [
        "scan",
        image.to_str().unwrap(),
        "-o",
        dir.join("out").to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--min-size",
        "1",
    ]
    .iter()
    .map(ToString::to_string)
    .collect()
}

fn run_scan(extra: &[&str]) -> (Output, tempfile::TempDir) {
    run_scan_env(extra, &[])
}

fn run_scan_env(extra: &[&str], env: &[(&str, &str)]) -> (Output, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let mut command = Command::new(bin());
    command.args(base_args(dir.path(), &image)).args(extra);
    // The harness may run under a terminal that sets these.
    command
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR")
        .env_remove("TERM");
    for (key, value) in env {
        command.env(key, value);
    }
    (command.output().unwrap(), dir)
}

fn has_ansi(text: &str) -> bool {
    text.contains('\u{1b}')
}

/// Lines that are findings: `[+] ` in column 0.
fn finding_lines(text: &str) -> Vec<&str> {
    text.lines().filter(|l| l.starts_with("[+] ")).collect()
}

/// `[HH:MM:SS] [x] ` log prefix.
fn is_log_line(line: &str) -> bool {
    let b = line.as_bytes();
    b.len() > 11
        && b[0] == b'['
        && b[3] == b':'
        && b[6] == b':'
        && b[9] == b']'
        && b[10] == b' '
        && b[1..3].iter().all(u8::is_ascii_digit)
        && b[4..6].iter().all(u8::is_ascii_digit)
        && b[7..9].iter().all(u8::is_ascii_digit)
}

#[test]
fn a_pipe_gets_the_plain_layout_without_banner_or_colour() {
    let (o, _dir) = run_scan(&[]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", err(&o));
    let e = err(&o);
    assert!(!has_ansi(&e), "no colour on a pipe: {e:?}");
    assert!(
        !e.contains("authorized forensic"),
        "no banner on a pipe: {e}"
    );
    assert!(e.contains("-- Run configuration"), "{e}");
    for key in [
        "Version",
        "Input",
        "Size",
        "Signatures",
        "Mode",
        "Output",
        "Threads",
        "Started",
    ] {
        assert!(e.contains(&format!("  {key}")), "config row {key}: {e}");
    }
    // The old one-line header carried the version on every run; a pipe has no
    // banner, so the configuration block must.
    assert!(
        e.contains(&format!("Version    : {}", env!("CARGO_PKG_VERSION"))),
        "{e}"
    );
    assert!(
        e.lines().any(|l| is_log_line(l) && l.contains("[*]")),
        "{e}"
    );
    assert!(e.contains("-- Results"), "{e}");
    assert!(e.contains("-- Summary"), "{e}");
    assert!(e.contains("[*] ending @ "), "{e}");
    assert!(e.contains("content not checked"), "legend: {e}");
    assert!(!e.contains("COMPLETE"), "{e}");
    assert_eq!(finding_lines(&e).len(), 3, "{e}");
    assert!(out(&o).is_empty(), "stdout is for data only: {:?}", out(&o));
}

#[test]
fn finding_lines_carry_type_offset_size_validity_and_name() {
    let (o, _dir) = run_scan(&[]);
    let e = err(&o);
    let jpeg = finding_lines(&e)
        .into_iter()
        .find(|l| l.contains("JPEG"))
        .unwrap_or_default();
    assert!(jpeg.starts_with("[+] JPEG  0x"), "{jpeg}");
    assert!(jpeg.contains(" (") && jpeg.contains("structural"), "{jpeg}");
    assert!(jpeg.contains("_jpg_") && jpeg.ends_with(".jpg"), "{jpeg}");
    assert!(!is_log_line(jpeg), "findings carry no timestamp: {jpeg}");
}

#[test]
fn colour_follows_the_flags_and_no_color_env() {
    let always = run_scan(&["--color", "always"]).0;
    assert!(has_ansi(&err(&always)), "--color always colours a pipe");
    assert!(
        err(&always).contains("authorized forensic"),
        "forced colour also shows the banner"
    );

    let never = run_scan(&["--color", "never"]).0;
    assert!(!has_ansi(&err(&never)));

    let flag = run_scan(&["--color", "always", "--no-color"]).0;
    assert!(!has_ansi(&err(&flag)), "--no-color wins");

    let env = run_scan_env(&[], &[("NO_COLOR", "1")]).0;
    assert!(!has_ansi(&err(&env)));

    let forced = run_scan_env(&["--color", "always"], &[("NO_COLOR", "1")]).0;
    assert!(
        has_ansi(&err(&forced)),
        "an explicit --color always overrides NO_COLOR"
    );

    let usage = run_scan(&["--color", "sometimes"]).0;
    assert_eq!(usage.status.code(), Some(2));
}

#[test]
fn no_banner_removes_the_logo_even_when_colour_is_forced() {
    let o = run_scan(&["--color", "always", "--no-banner"]).0;
    let e = err(&o);
    assert!(!e.contains("authorized forensic"), "{e}");
    assert!(e.contains("Run configuration"), "{e}");
}

#[test]
fn quiet_keeps_findings_warnings_and_errors_only() {
    // No `--no-fs`: the raw scan of an image that holds an unsupported
    // filesystem (an ext4 signature) warns.
    let dir = tempfile::tempdir().unwrap();
    let mut data = mixed_raw_image();
    data[1080..1082].copy_from_slice(&0xEF53u16.to_le_bytes());
    let image = dir.path().join("ext.img");
    fs::write(&image, data).unwrap();
    let o = Command::new(bin())
        .args([
            "scan",
            image.to_str().unwrap(),
            "-o",
            dir.path().join("out").to_str().unwrap(),
            "--mode",
            "raw",
            "--min-size",
            "1",
            "-q",
        ])
        .output()
        .unwrap();
    let e = err(&o);
    assert_eq!(o.status.code(), Some(3), "{e}");
    assert_eq!(finding_lines(&e).len(), 3, "{e}");
    assert!(e.contains("warning[FS_DETECTION_FAILED]"), "{e}");
    assert!(
        e.lines().any(|l| is_log_line(l) && l.contains("[!]")),
        "{e}"
    );
    for hidden in [
        "Run configuration",
        "-- Results",
        "-- Summary",
        "ending @",
        "scanning ",
    ] {
        assert!(!e.contains(hidden), "{hidden:?} printed under -q: {e}");
    }
}

#[test]
fn quiet_and_verbose_conflict() {
    let o = run_scan(&["-q", "-v"]).0;
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn verbosity_adds_rejections_then_signature_matches() {
    // --min-size 256 rejects the tiny fixtures.
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let run = |extra: &[&str]| {
        let out_dir = tempfile::tempdir().unwrap();
        let o = Command::new(bin())
            .args(["scan", image.to_str().unwrap(), "-o"])
            .arg(out_dir.path().join("o"))
            .args(["--mode", "raw", "--no-fs", "--min-size", "256"])
            .args(extra)
            .output()
            .unwrap();
        err(&o)
    };
    let normal = run(&[]);
    assert!(!normal.contains("[-]"), "{normal}");
    assert!(!normal.contains("[DEBUG]"), "{normal}");

    let verbose = run(&["-v"]);
    assert!(
        verbose
            .lines()
            .any(|l| is_log_line(l) && l.contains("[-] below --min-size")),
        "{verbose}"
    );
    assert!(!verbose.contains("[DEBUG]"), "{verbose}");

    let debug = run(&["-vv"]);
    assert!(
        debug.lines().any(|l| is_log_line(l) && l.contains("[DEBUG] signature match: JPEG header at offset")),
        "{debug}"
    );
    assert!(
        debug.contains("[-] below --min-size"),
        "-vv includes -v: {debug}"
    );
}

#[test]
fn the_log_file_is_plain_text_and_appends() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let log = dir.path().join("run.log");
    let run = |n: usize| {
        let out_dir = dir.path().join(format!("out{n}"));
        Command::new(bin())
            .args(["scan", image.to_str().unwrap(), "-o"])
            .arg(&out_dir)
            .args([
                "--mode",
                "raw",
                "--no-fs",
                "--min-size",
                "1",
                "--color",
                "always",
            ])
            .arg("--log-file")
            .arg(&log)
            .output()
            .unwrap()
    };
    let first = run(1);
    assert_eq!(first.status.code(), Some(0), "{}", err(&first));
    assert!(has_ansi(&err(&first)), "the terminal copy is coloured");
    let text = fs::read_to_string(&log).unwrap();
    assert!(
        !has_ansi(&text),
        "the log file never holds escape sequences: {text:?}"
    );
    assert!(text.starts_with("# Lazare v"), "{text}");
    assert!(text.contains("-- Run configuration"), "{text}");
    assert_eq!(finding_lines(&text).len(), 3, "{text}");
    assert!(text.contains("ending @"), "{text}");
    assert!(
        !text.contains("authorized forensic"),
        "the banner art is not logged: {text}"
    );

    run(2);
    let twice = fs::read_to_string(&log).unwrap();
    assert_eq!(
        twice.matches("# Lazare v").count(),
        2,
        "appended, not replaced"
    );
    assert_eq!(finding_lines(&twice).len(), 6);
}

#[test]
fn an_unwritable_log_file_is_an_error_with_a_hint() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let o = Command::new(bin())
        .args(base_args(dir.path(), &image))
        .arg("--log-file")
        .arg(dir.path().join("no-such-dir").join("run.log"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    let e = err(&o);
    assert!(
        e.contains("[ERROR]") && e.contains("cannot open log file"),
        "{e}"
    );
    assert!(e.contains("hint:"), "{e}");
}

#[test]
fn json_prints_one_object_per_finding_and_matches_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let report_path = dir.path().join("report.json");
    let o = Command::new(bin())
        .args(base_args(dir.path(), &image))
        .args(["--json", "--json-report"])
        .arg(&report_path)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let lines: Vec<serde_json::Value> = out(&o)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l:?}: {e}")))
        .collect();
    let findings: Vec<&serde_json::Value> =
        lines.iter().filter(|v| v["event"] == "finding").collect();
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
    let files = report["files"].as_array().unwrap();
    assert_eq!(findings.len(), files.len());
    assert_eq!(files.len(), 3);
    let from_stdout: BTreeSet<&str> = findings
        .iter()
        .map(|v| v["sha256"].as_str().unwrap())
        .collect();
    let from_report: BTreeSet<&str> = files
        .iter()
        .map(|v| v["sha256"].as_str().unwrap())
        .collect();
    assert_eq!(from_stdout, from_report, "NDJSON equals the report");
    let summary = lines.last().unwrap();
    assert_eq!(summary["event"], "summary");
    assert_eq!(summary["files"], 3);
    for f in &findings {
        assert!(f["validity"].is_string() && f["offset"].is_u64() && f["path"].is_string());
    }
    // The human display stays on stderr.
    assert!(err(&o).contains("-- Run configuration"));
    assert_eq!(finding_lines(&err(&o)).len(), 3);
}

#[cfg(unix)]
#[test]
fn a_closed_stdout_is_ignored_and_the_exit_status_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let args = base_args(dir.path(), &image).join(" ");
    // `true` exits at once without reading, so later writes to the pipe hit
    // EPIPE (BSD `head`, as on macOS, rejects `-c 0`, so it is not used).
    let script = format!(
        "'{bin}' {args} --json 2>\"$ERR\" | true; exit ${{PIPESTATUS[0]}}",
        bin = bin()
    );
    let err_file = dir.path().join("stderr.txt");
    let status = Command::new("bash")
        .arg("-c")
        .arg(&script)
        .env("ERR", &err_file)
        .status()
        .unwrap();
    let e = fs::read_to_string(&err_file).unwrap();
    assert_eq!(status.code(), Some(0), "stderr: {e}");
    for bad in ["panicked", "Broken pipe", "failed printing"] {
        assert!(!e.contains(bad), "{bad:?} in {e}");
    }
    assert_eq!(finding_lines(&e).len(), 3, "the scan still finished: {e}");

    let sig = Command::new("bash")
        .arg("-c")
        .arg(format!(
            "'{}' signatures | true; exit ${{PIPESTATUS[0]}}",
            bin()
        ))
        .output()
        .unwrap();
    assert_eq!(sig.status.code(), Some(0), "{}", err(&sig));
    assert!(err(&sig).is_empty(), "{}", err(&sig));
}

#[test]
fn errors_are_short_with_a_hint_and_debug_shows_the_chain() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.img");
    let run = |extra: &[&str]| {
        Command::new(bin())
            .args(["scan", missing.to_str().unwrap(), "-o"])
            .arg(dir.path().join("out"))
            .args(extra)
            .output()
            .unwrap()
    };
    let o = run(&[]);
    assert_eq!(o.status.code(), Some(1));
    let e = err(&o);
    assert!(
        e.lines().any(|l| is_log_line(l) && l.contains("[ERROR]")),
        "{e}"
    );
    assert!(e.contains("missing.img"), "{e}");
    assert!(e.contains("hint: "), "{e}");
    assert!(
        !e.contains("panicked") && !e.contains("stack backtrace"),
        "{e}"
    );
    assert!(!e.contains("[DEBUG]"), "no chain without --debug: {e}");

    let d = run(&["--debug"]);
    assert_eq!(d.status.code(), Some(1));
    assert!(err(&d).contains("[DEBUG]"), "{}", err(&d));
}

#[test]
fn a_non_empty_output_directory_names_the_fix() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let out_dir = dir.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    fs::write(out_dir.join("keep.txt"), b"x").unwrap();
    let o = Command::new(bin())
        .args(base_args(dir.path(), &image))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    let e = err(&o);
    assert!(e.contains("is not empty"), "{e}");
    assert!(e.contains("hint: ") && e.contains("--force"), "{e}");
}

#[cfg(unix)]
#[test]
fn control_characters_in_names_never_reach_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let evil = dir.path().join("evil\u{1b}[31mname.img");
    fs::write(&evil, mixed_raw_image()).unwrap();
    let o = Command::new(bin())
        .args(["scan"])
        .arg(&evil)
        .arg("-o")
        .arg(dir.path().join("out"))
        .args([
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--color",
            "never",
        ])
        .output()
        .unwrap();
    let e = err(&o);
    assert_eq!(o.status.code(), Some(0), "{e}");
    assert!(!has_ansi(&e), "raw ESC byte reached stderr: {e:?}");
    assert!(e.contains("\\x1b[31mname.img"), "escaped, not dropped: {e}");
}

#[test]
fn scan_help_is_grouped_and_ends_with_examples() {
    let o = Command::new(bin())
        .args(["scan", "--help"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    let help = out(&o);
    // D-157: the sections follow the order a scan runs in.
    let headings = [
        "Input:",
        "Volumes:",
        "Find:",
        "Keep:",
        "Recovery:",
        "Output:",
        "Reports:",
        "Limits:",
        "Display:",
        "Misc:",
    ];
    let found: Vec<&str> = help
        .lines()
        .map(str::trim_end)
        .filter(|l| headings.contains(l))
        .collect();
    assert_eq!(found, headings, "sections out of order in\n{help}");
    let usage = help
        .lines()
        .find(|l| l.starts_with("Usage:"))
        .unwrap_or_default();
    assert!(usage.len() < 80, "short usage line: {usage}");
    let tail = help.rsplit("Examples:").next().unwrap_or_default();
    let examples = tail
        .lines()
        .filter(|l| l.trim_start().starts_with("lazare "))
        .count();
    assert!(
        (3..=5).contains(&examples),
        "{examples} examples in\n{help}"
    );
    for flag in [
        "--no-banner",
        "--color",
        "--json",
        "--log-file",
        "--quiet",
        "--verbose",
        "--debug",
    ] {
        assert!(help.contains(flag), "{flag} missing from help");
    }
}

#[test]
fn display_flags_are_global_and_info_keeps_its_data_on_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("fat.img");
    fs::write(&image, common::fat32_volume()).unwrap();
    let o = Command::new(bin())
        .args(["info", image.to_str().unwrap(), "--color", "never"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).contains("Filesystem     : FAT32"), "{}", out(&o));
    assert!(
        err(&o).is_empty(),
        "info prints nothing on stderr: {}",
        err(&o)
    );
    let sig = Command::new(bin()).args(["signatures"]).output().unwrap();
    assert!(out(&sig).contains("JPEG"));
}

/// D-780: `--json` output stays valid JSON when a path holds a character
/// that reorders text or a C1/DEL control: those are written as JSON escapes,
/// never raw and never as the terminal's `\xNN` / `\u{NNNN}` forms, which
/// JSON does not have.
#[cfg(unix)]
#[test]
fn d780_json_output_stays_valid_json_for_hostile_paths() {
    let dir = tempfile::tempdir().unwrap();
    let hostile = "disk\u{202e}gmi\u{85}\u{7f}";
    let image = dir.path().join(format!("{hostile}.img"));
    fs::write(&image, common::fat32_volume()).unwrap();
    let image_arg = image.to_str().unwrap();
    let copy = dir.path().join("copy.raw");
    let scan_out = dir.path().join(format!("out{hostile}"));
    let runs: [Vec<&str>; 3] = [
        vec!["info", image_arg, "--json"],
        vec!["image", image_arg, "-o", copy.to_str().unwrap(), "--json"],
        vec![
            "scan",
            image_arg,
            "-o",
            scan_out.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--json",
            "-q",
        ],
    ];
    for args in runs {
        let o = Command::new(bin()).args(&args).output().unwrap();
        assert!(
            o.status.code().is_some_and(|c| c == 0 || c == 3),
            "{args:?}: {}",
            err(&o)
        );
        let text = out(&o);
        for c in ['\u{202e}', '\u{85}', '\u{7f}'] {
            assert!(!text.contains(c), "{args:?} printed {c:?} raw: {text:?}");
        }
        let docs: Vec<serde_json::Value> = if args[0] == "scan" {
            text.lines()
                .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l:?}: {e}")))
                .collect()
        } else {
            vec![serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}: {text}"))]
        };
        let all = docs.iter().map(ToString::to_string).collect::<String>();
        assert!(all.contains("\u{202e}gmi\u{85}\u{7f}"), "{args:?}: {all}");
    }
}

/// Remove ANSI colour/cursor sequences (`ESC [ ... letter`).
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// What a terminal would show: `\r` returns to column 0 and later text
/// overwrites earlier text, `\n` ends the row. Trailing blanks are dropped.
fn replay(text: &str) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row: Vec<char> = Vec::new();
    let mut col = 0usize;
    for c in text.chars() {
        match c {
            '\r' => col = 0,
            '\n' => {
                rows.push(row.iter().collect::<String>().trim_end().to_string());
                row.clear();
                col = 0;
            }
            _ => {
                if col < row.len() {
                    row[col] = c;
                } else {
                    row.push(c);
                }
                col += 1;
            }
        }
    }
    if !row.is_empty() {
        rows.push(row.iter().collect::<String>().trim_end().to_string());
    }
    rows
}

#[test]
fn the_terminal_model_overwrites_like_a_carriage_return() {
    assert_eq!(replay("abc\rX\r\n"), vec!["Xbc".to_string()]);
    assert_eq!(
        replay("status 50%\r          \rdone\n"),
        vec!["done".to_string()]
    );
    assert_eq!(strip_ansi("\u{1b}[1;32mok\u{1b}[0m"), "ok");
}

/// Runs under a pseudo-terminal, which needs util-linux `script`.
#[cfg(target_os = "linux")]
mod pty {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;

    fn quote(arg: &str) -> String {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }

    /// The raw terminal transcript and the exit code of `lazare <args>` run
    /// on a terminal `cols` columns wide; `None` when `script` is missing.
    pub fn run(cols: u32, args: &[&str], env: &[(&str, &str)]) -> Option<(String, i32)> {
        let probe = Command::new("script")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !probe.is_ok_and(|status| status.success()) {
            eprintln!("skipped: util-linux `script` is not installed");
            return None;
        }
        let mut shell = format!("stty cols {cols} rows 40; exec {}", quote(bin()));
        for arg in args {
            shell.push(' ');
            shell.push_str(&quote(arg));
        }
        let mut command = Command::new("script");
        command
            .args(["-qec", &shell, "/dev/null"])
            .stdin(Stdio::null())
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR")
            .env_remove("COLUMNS")
            .env("TERM", "xterm-256color");
        for (key, value) in env {
            command.env(key, value);
        }
        let out = command.output().ok()?;
        let code = out
            .status
            .code()
            .unwrap_or_else(|| 128 + out.status.signal().unwrap_or(0));
        Some((String::from_utf8_lossy(&out.stdout).into_owned(), code))
    }

    /// `scan` arguments for the mixed raw image in `dir`.
    pub fn scan_args(dir: &Path, image: &Path) -> Vec<String> {
        base_args(dir, image)
    }

    pub fn as_strs(args: &[String]) -> Vec<&str> {
        args.iter().map(String::as_str).collect()
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_terminal_gets_colour_and_a_banner_and_every_row_fits_60_columns() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let args = pty::scan_args(dir.path(), &image);
    let Some((raw, code)) = pty::run(60, &pty::as_strs(&args), &[]) else {
        return;
    };
    assert_eq!(code, 0, "{raw}");
    assert!(has_ansi(&raw), "a terminal gets colour by default");
    let rows = replay(&strip_ansi(&raw));
    let widest = rows.iter().map(|r| r.chars().count()).max().unwrap_or(0);
    assert!(
        widest <= 60,
        "a row is {widest} columns wide:\n{}",
        rows.join("\n")
    );
    let text = rows.join("\n");
    assert!(
        text.contains("authorized forensic"),
        "banner missing:\n{text}"
    );
    assert!(text.contains("-- Run configuration"), "{text}");
    assert!(text.contains("Status     : finished"), "{text}");
    assert_eq!(finding_lines(&text).len(), 3, "{text}");
    assert!(text.contains("[*] ending @ "), "{text}");
    // 60 columns is too narrow for the boxed table: one block per type, with
    // every non-zero validity class spelled out and nothing cut off.
    assert!(text.contains("JPEG: 1 file(s), 634 B"), "{text}");
    assert!(text.contains("ALL: 3 file(s)"), "{text}");
    assert!(text.contains("structural 3"), "{text}");
    assert!(
        !rows.iter().any(|r| r.starts_with('+')),
        "no boxed table:\n{text}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn an_80_column_terminal_gets_the_boxed_results_table() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let args = pty::scan_args(dir.path(), &image);
    let Some((raw, code)) = pty::run(80, &pty::as_strs(&args), &[]) else {
        return;
    };
    assert_eq!(code, 0, "{raw}");
    let rows = replay(&strip_ansi(&raw));
    assert!(
        rows.iter()
            .any(|r| r.starts_with("+--") && r.ends_with("--+")),
        "{}",
        rows.join("\n")
    );
    let widest = rows.iter().map(|r| r.chars().count()).max().unwrap_or(0);
    assert!(
        widest <= 80,
        "a row is {widest} columns wide:\n{}",
        rows.join("\n")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_status_line_redraws_in_place_and_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    // A sparse 4 GiB image of zeros read by one thread keeps the scan busy for
    // much longer than the 100 ms redraw interval. Measured here: a debug
    // build (what `cargo test` runs) takes about 1.5 s, a release build about
    // 0.5 s, so even a runner several times faster still draws a few frames.
    let image = dir.path().join("sparse.img");
    fs::File::create(&image)
        .unwrap()
        .set_len(4 * 1024 * 1024 * 1024)
        .unwrap();
    let out_dir = dir.path().join("out");
    let args = [
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--mode",
        "raw",
        "--no-fs",
        "--threads",
        "1",
        "--no-banner",
    ];
    let Some((raw, code)) = pty::run(60, &args, &[]) else {
        return;
    };
    assert_eq!(code, 0, "{raw}");
    let plain = strip_ansi(&raw);
    let frames: Vec<&str> = plain
        .split(['\r', '\n'])
        .filter(|segment| segment.contains("Scanning") && segment.contains('%'))
        .collect();
    assert!(
        frames.len() >= 3,
        "expected several status frames, got {}:\n{plain}",
        frames.len()
    );
    for frame in &frames {
        assert!(frame.is_ascii(), "status frames are ASCII: {frame:?}");
        assert!(frame.trim_end().len() <= 59, "frame too wide: {frame:?}");
    }
    assert!(
        frames.iter().any(|f| !f.contains(" 0.0%")),
        "the percentage never moved:\n{plain}"
    );
    // Replayed like a terminal, no frame survives and nothing is split by one.
    let rows = replay(&plain);
    for row in &rows {
        assert!(
            !(row.contains("Scanning") && row.contains('%')),
            "status text left on screen: {row:?}\n{}",
            rows.join("\n")
        );
        assert!(row.chars().count() <= 60, "{row:?}");
    }
    assert!(rows.iter().any(|r| r.contains("scan finished")), "{rows:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn no_color_and_dumb_terminals_and_quiet_each_drop_what_they_should() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let args = pty::scan_args(dir.path(), &image);
    let run = |extra: &[&str], env: &[(&str, &str)], n: usize| {
        let mut all = args.clone();
        // A fresh output directory per run.
        let out = all
            .iter()
            .position(|a| a == "-o")
            .map(|i| i + 1)
            .unwrap_or_default();
        all[out] = dir.path().join(format!("out{n}")).display().to_string();
        let mut list: Vec<&str> = all.iter().map(String::as_str).collect();
        list.extend_from_slice(extra);
        pty::run(80, &list, env)
    };

    let Some((no_color, code)) = run(&[], &[("NO_COLOR", "1")], 1) else {
        return;
    };
    assert_eq!(code, 0);
    assert!(
        !has_ansi(&no_color),
        "NO_COLOR removes colour: {no_color:?}"
    );
    assert!(
        no_color.contains("authorized forensic"),
        "a terminal still gets the banner without colour"
    );

    let (dumb, code) = run(&[], &[("TERM", "dumb")], 2).unwrap();
    assert_eq!(code, 0);
    assert!(!has_ansi(&dumb), "{dumb:?}");
    assert!(
        !dumb.contains("authorized forensic"),
        "no banner on a dumb terminal"
    );
    assert!(
        !dumb.contains('\r') || !dumb.contains("Scanning"),
        "no status line"
    );

    let (quiet, code) = run(&["-q"], &[], 3).unwrap();
    assert_eq!(code, 0);
    assert!(
        !quiet.contains("authorized forensic"),
        "-q hides the banner"
    );
    assert!(!quiet.contains("Run configuration"), "{quiet}");
    assert_eq!(
        finding_lines(&replay(&strip_ansi(&quiet)).join("\n")).len(),
        3
    );

    let (plain, _) = run(&["--no-banner", "--color", "never"], &[], 4).unwrap();
    assert!(
        !plain.contains("authorized forensic"),
        "--no-banner on a terminal"
    );
    assert!(!has_ansi(&plain), "--color never on a terminal");
}

/// The first SIGINT stops the scan cleanly: partial summary, exit status 4.
#[cfg(target_os = "linux")]
#[test]
fn the_first_sigint_ends_with_a_partial_summary_and_exit_4() {
    use std::io::Read;
    use std::process::Stdio;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    struct Guard(std::process::Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    /// `SigCgt` has bit 1 (SIGINT) once the handler is installed.
    fn handler_installed(pid: u32) -> bool {
        fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("SigCgt:").map(str::to_string))
            })
            .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
            .is_some_and(|mask| mask & (1 << 1) != 0)
    }

    let dir = tempfile::tempdir().unwrap();
    // Sparse and far larger than any machine scans in the few hundred
    // milliseconds before the signal lands (a 4 GiB image of zeros takes only
    // about 1.5 s with a debug build here), so the scan is always still
    // running; the interrupt stops it early, so the size costs no time.
    let image = dir.path().join("sparse.img");
    fs::File::create(&image)
        .unwrap()
        .set_len(64 * 1024 * 1024 * 1024)
        .unwrap();
    let mut child = Command::new(bin())
        .args(["scan", image.to_str().unwrap(), "-o"])
        .arg(dir.path().join("out"))
        .args(["--mode", "raw", "--no-fs", "--threads", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut stderr = child.stderr.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut guard = Guard(child);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !handler_installed(pid) {
        assert!(Instant::now() < deadline, "no SIGINT handler");
        sleep(Duration::from_millis(20));
    }
    sleep(Duration::from_millis(300));
    let sent = Command::new("kill")
        .args(["-s", "INT", &pid.to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let status = loop {
        if let Some(status) = guard.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline + Duration::from_secs(60),
            "no exit"
        );
        sleep(Duration::from_millis(20));
    };
    let mut text = String::new();
    stderr.read_to_string(&mut text).unwrap();
    let mut data = String::new();
    stdout.read_to_string(&mut data).unwrap();
    assert_eq!(status.code(), Some(4), "{text}");
    assert!(text.contains("warning[INTERRUPTED]"), "{text}");
    assert!(text.contains("Status     : interrupted"), "{text}");
    assert!(text.contains("-- Summary"), "{text}");
    assert!(
        text.contains("ending @"),
        "the footer still closes the run: {text}"
    );
    assert!(
        !text.contains("second interrupt"),
        "one signal prints no escalation notice: {text}"
    );
    assert!(
        data.is_empty(),
        "stdout stays empty without --json: {data:?}"
    );
}

// ---------------------------------------------------------------------------
// D-134: the window banner, the designed layout and the character-set rules.
// ---------------------------------------------------------------------------

/// The non-ASCII characters the window banner may use: box drawing, block
/// elements and the middle dot.
#[cfg(target_os = "linux")]
fn is_banner_glyph(c: char) -> bool {
    matches!(c, '\u{2500}'..='\u{259f}' | '\u{b7}')
}

/// The first row of the wordmark, without its indent.
#[cfg(target_os = "linux")]
const WORDMARK_FIRST_ROW: &str = "██╗      █████╗ ███████╗ █████╗ ██████╗ ███████╗";

#[test]
fn a_pipe_never_gets_a_non_ascii_byte_even_when_everything_else_says_unicode() {
    // Every variable a terminal or a locale could set to ask for Unicode, on
    // a stream that is a pipe: a reader may decode it with a legacy code
    // page, so the pipe gets the ASCII banner and the plain layout, on every
    // operating system.
    let env = [
        ("LC_ALL", "C.UTF-8"),
        ("LANG", "en_US.UTF-8"),
        ("TERM", "xterm-256color"),
        ("TERM_PROGRAM", "iTerm.app"),
        ("WT_SESSION", "1"),
        ("ConEmuPID", "1"),
    ];
    let log_dir = tempfile::tempdir().unwrap();
    let log = log_dir.path().join("run.log");
    let log_arg = log.to_str().unwrap().to_string();
    let (o, _dir) = run_scan_env(&["--color", "always", "--log-file", &log_arg], &env);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", err(&o));
    let raw = err(&o);
    let odd: String = raw.chars().filter(|c| !c.is_ascii()).collect();
    assert!(odd.is_empty(), "non-ASCII {odd:?} on a pipe:\n{raw}");
    assert!(has_ansi(&raw), "--color always still colours it");
    let e = strip_ansi(&raw);
    assert!(
        e.contains("authorized forensic") && e.contains("L   A   Z   A   R   E"),
        "forced colour shows the ASCII banner:\n{e}"
    );
    // The plain layout that scripts read.
    assert!(
        e.contains(&format!("Version    : {}", env!("CARGO_PKG_VERSION"))),
        "{e}"
    );
    assert!(e.contains("  Started"), "{e}");
    assert!(!e.contains("OFFSET"), "no finding header on a pipe: {e}");
    assert!(
        e.lines().any(|l| l == "-".repeat(60)),
        "the closing rule of a pipe is 60 columns:\n{e}"
    );
    let logged = fs::read_to_string(&log).unwrap();
    assert!(logged.is_ascii(), "the log file is ASCII: {logged:?}");
    assert!(!has_ansi(&logged), "{logged:?}");
}

#[test]
fn a_pipe_keeps_its_plain_layout_without_the_designed_parts() {
    let (o, _dir) = run_scan(&[]);
    let e = err(&o);
    assert!(!e.contains("TYPE  OFFSET"), "{e}");
    let lines: Vec<&str> = e.lines().collect();
    let config = lines
        .iter()
        .position(|l| l.starts_with("-- Run configuration -"))
        .unwrap();
    assert_eq!(lines[config].chars().count(), 60, "{e}");
    let closing = lines[config..]
        .iter()
        .position(|l| !l.is_empty() && l.chars().all(|c| c == '-'))
        .expect("a closing rule");
    assert_eq!(lines[config + closing].chars().count(), 60, "{e}");
    let results = lines
        .iter()
        .position(|l| l.starts_with("-- Results -"))
        .unwrap();
    assert_ne!(
        lines[results - 1],
        "",
        "no blank line before the table: {e}"
    );
}

/// A run on a terminal `cols` wide: what the screen shows, the raw
/// transcript and the exit status. `None` when `script` is missing.
#[cfg(target_os = "linux")]
fn on_terminal(
    cols: u32,
    extra: &[&str],
    env: &[(&str, &str)],
) -> Option<(Vec<String>, String, i32)> {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let args = pty::scan_args(dir.path(), &image);
    let mut list: Vec<&str> = pty::as_strs(&args);
    list.extend_from_slice(extra);
    let (raw, code) = pty::run(cols, &list, env)?;
    let rows = replay(&strip_ansi(&raw));
    Some((rows, raw, code))
}

#[cfg(target_os = "linux")]
const UTF8: [(&str, &str); 1] = [("LC_ALL", "C.UTF-8")];

#[cfg(target_os = "linux")]
#[test]
fn a_utf8_terminal_gets_the_window_banner_and_the_designed_layout() {
    let Some((rows, raw, code)) = on_terminal(100, &[], &UTF8) else {
        return;
    };
    let text = rows.join("\n");
    assert_eq!(code, 0, "{text}");

    // The window banner, in the order of the design.
    let top = rows
        .iter()
        .position(|r| r.starts_with("┌── FF D8 FF ") && r.ends_with(" 0x0000A000 ──┐"))
        .unwrap_or_else(|| panic!("no top frame:\n{text}"));
    assert_eq!(rows[top].chars().count(), 58, "{text}");
    assert_eq!(rows[top - 1], "", "a blank row above the frame");
    assert_eq!(rows[top + 1], "");
    for (n, row) in rows[top + 2..top + 8].iter().enumerate() {
        assert!(row.starts_with("    "), "wordmark row {n}: {row:?}");
        assert!(
            row.chars().skip(4).all(|c| c == ' ' || is_banner_glyph(c)),
            "{row:?}"
        );
    }
    assert_eq!(rows[top + 2].trim_start(), WORDMARK_FIRST_ROW);
    let bottom = top + 9;
    assert!(
        rows[bottom].starts_with("└── 0x0000D133 ") && rows[bottom].ends_with(" FF D9 ──┘"),
        "{text}"
    );
    assert_eq!(rows[bottom].chars().count(), 58, "{text}");
    assert!(
        rows[bottom + 1].starts_with("    Lazare, veni foras"),
        "{text}"
    );
    assert!(rows[bottom + 1].ends_with("multi-format"), "{text}");
    assert!(
        rows[bottom + 2].starts_with(&format!("    v{}", env!("CARGO_PKG_VERSION"))),
        "{text}"
    );
    assert!(
        rows[bottom + 2].ends_with("FAT/exFAT · NTFS · ext · XFS"),
        "{text}"
    );
    assert_eq!(
        rows[bottom + 5],
        "For authorized forensic and educational use only. Always work on a copy."
    );

    // The configuration block: no Version/Started (the banner and the closing
    // line carry them), and a blank row instead of a closing rule.
    let config = rows
        .iter()
        .position(|r| r.starts_with("-- Run configuration -"))
        .unwrap_or_else(|| panic!("no configuration block:\n{text}"));
    assert_eq!(rows[config].chars().count(), 78, "{text}");
    let body: Vec<&String> = rows[config + 1..]
        .iter()
        .take_while(|r| r.starts_with("  "))
        .collect();
    assert!(body.iter().any(|r| r.starts_with("  Input ")), "{text}");
    assert!(
        !body
            .iter()
            .any(|r| r.starts_with("  Version") || r.starts_with("  Started")),
        "{text}"
    );
    assert_eq!(rows[config + 1 + body.len()], "", "a blank row closes it");
    assert!(
        rows[config + 2 + body.len()].starts_with('['),
        "the log follows the blank row:\n{text}"
    );

    // The column header sits above the first finding, after a blank row.
    let first = rows.iter().position(|r| r.starts_with("[+] ")).unwrap();
    assert_eq!(
        rows[first - 1].trim_end(),
        "    TYPE  OFFSET                         SIZE  VALIDITY    FILE"
    );
    assert_eq!(rows[first - 2], "");
    assert_eq!(finding_lines(&text).len(), 3, "{text}");

    // The table and the summary: green rules as wide as the table, a blank
    // row before the table, a closing rule after the summary.
    let results = rows
        .iter()
        .position(|r| r.starts_with("-- Results -"))
        .unwrap();
    assert_eq!(rows[results].chars().count(), 78, "{text}");
    assert_eq!(rows[results - 1], "", "a blank row before the table");
    let summary = rows
        .iter()
        .position(|r| r.starts_with("-- Summary -"))
        .unwrap();
    assert_eq!(rows[summary].chars().count(), 78, "{text}");
    assert!(
        rows.iter()
            .any(|r| r.starts_with("  Status     : finished")),
        "{text}"
    );
    let ending = rows
        .iter()
        .position(|r| r.starts_with("[*] ending @ "))
        .unwrap();
    assert_eq!(rows[ending - 1], "-".repeat(78), "{text}");
    assert!(rows.iter().all(|r| r.chars().count() <= 100), "{text}");

    // The colours that matter end to end: green status, gray frame, green
    // heading, no 256-colour or true-colour sequence anywhere.
    assert!(
        raw.contains("\u{1b}[32mfinished"),
        "a finished run is green: {raw:?}"
    );
    assert!(raw.contains("\u{1b}[90m"), "gray is used");
    assert!(raw.contains("\u{1b}[32m-- Summary"), "headings are green");
    assert!(!raw.contains("\u{1b}[38;"), "only the 16 basic colours");
    assert!(!raw.contains("\u{1b}[48;"), "only the 16 basic colours");
}

#[cfg(target_os = "linux")]
#[test]
fn a_non_utf8_terminal_gets_the_ascii_banner_in_the_same_layout() {
    for locale in ["C", "POSIX", "en_US.ISO-8859-1"] {
        let Some((rows, raw, code)) = on_terminal(100, &[], &[("LC_ALL", locale)]) else {
            return;
        };
        let text = rows.join("\n");
        assert_eq!(code, 0, "{text}");
        assert!(
            strip_ansi(&raw).is_ascii(),
            "LC_ALL={locale}: not ASCII:\n{text}"
        );
        assert!(
            text.contains("L   A   Z   A   R   E"),
            "LC_ALL={locale}:\n{text}"
        );
        assert!(!text.contains("FF D8 FF"), "LC_ALL={locale}:\n{text}");
        assert!(text.contains("authorized forensic"), "{text}");
        // The layout does not depend on the banner: the header, the blank
        // rows and the missing Version row are the same.
        assert!(text.contains("    TYPE  OFFSET"), "{text}");
        assert!(!text.contains("  Version"), "{text}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_east_asian_locale_gets_the_ascii_banner() {
    // Box-drawing characters are often drawn two columns wide there.
    for locale in ["ja_JP.UTF-8", "zh_CN.UTF-8", "ko_KR.UTF-8"] {
        // The shell that `script` starts inherits the variable too and may
        // print an ASCII `setlocale` warning for a locale that is not
        // installed; nothing below depends on the first rows being clean.
        let Some((rows, raw, code)) = on_terminal(100, &[], &[("LC_ALL", locale)]) else {
            return;
        };
        let text = rows.join("\n");
        assert_eq!(code, 0, "{text}");
        let odd: String = strip_ansi(&raw).chars().filter(|c| !c.is_ascii()).collect();
        assert!(odd.is_empty(), "LC_ALL={locale}: {odd:?}\n{text}");
        assert!(text.contains("L   A   Z   A   R   E"), "{text}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn no_color_strips_the_colour_but_keeps_the_window_banner_glyphs() {
    let env = [("LC_ALL", "C.UTF-8"), ("NO_COLOR", "1")];
    let Some((rows, raw, code)) = on_terminal(100, &[], &env) else {
        return;
    };
    let text = rows.join("\n");
    assert_eq!(code, 0, "{text}");
    assert!(!has_ansi(&raw), "NO_COLOR removes every sequence: {raw:?}");
    assert!(
        rows.iter().any(|r| r.trim_start() == WORDMARK_FIRST_ROW),
        "the stripper must not mangle multi-byte characters:\n{text}"
    );
    assert!(
        rows.iter().any(|r| r.starts_with("┌── FF D8 FF ")),
        "{text}"
    );
    assert!(text.contains("Lazare, veni foras"), "{text}");
}

#[cfg(target_os = "linux")]
#[test]
fn the_window_banner_needs_59_columns_and_never_wraps() {
    for cols in [59u32, 60, 64] {
        let Some((rows, _, code)) = on_terminal(cols, &[], &UTF8) else {
            return;
        };
        let text = rows.join("\n");
        assert_eq!(code, 0, "{text}");
        assert!(
            rows.iter().any(|r| r.starts_with("┌── FF D8 FF ")),
            "{cols}:\n{text}"
        );
        let widest = rows.iter().map(|r| r.chars().count()).max().unwrap_or(0);
        assert!(
            widest <= cols as usize,
            "{cols}: a row is {widest} wide:\n{text}"
        );
        // The notice is wrapped, not cut: its rows read as the whole sentence.
        let notice: Vec<&str> = rows
            .iter()
            .map(String::as_str)
            .skip_while(|r| !r.starts_with("For authorized"))
            .take_while(|r| !r.is_empty())
            .collect();
        assert_eq!(
            notice.join(" "),
            "For authorized forensic and educational use only. Always work on a copy.",
            "{cols}:\n{text}"
        );
        let banner_end = rows
            .iter()
            .position(|r| r.starts_with("-- Run configuration"))
            .unwrap();
        assert!(
            rows[..banner_end].iter().all(|r| r.chars().count() < cols as usize),
            "{cols}: no banner row reaches the last column (a legacy console would wrap it):\n{text}"
        );
    }
    // One column fewer than the frame needs: the title-only banner, in ASCII.
    let Some((rows, raw, code)) = on_terminal(58, &[], &UTF8) else {
        return;
    };
    let text = rows.join("\n");
    assert_eq!(code, 0, "{text}");
    assert!(strip_ansi(&raw).is_ascii(), "{text}");
    assert!(text.contains("Lazare v"), "{text}");
    assert!(!text.contains("FF D8 FF"), "{text}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_dumb_terminal_no_banner_and_quiet_stay_ascii_in_a_utf8_locale() {
    let dumb = [("LC_ALL", "C.UTF-8"), ("TERM", "dumb")];
    let Some((rows, raw, _)) = on_terminal(100, &[], &dumb) else {
        return;
    };
    assert!(strip_ansi(&raw).is_ascii(), "dumb:\n{}", rows.join("\n"));
    assert!(
        rows.iter().any(|r| r.starts_with("  Version")),
        "no banner, so the version row stays"
    );

    let (rows, raw, _) = on_terminal(100, &["--no-banner"], &UTF8).unwrap();
    let text = rows.join("\n");
    assert!(
        strip_ansi(&raw).is_ascii(),
        "--no-banner leaves no glyph:\n{text}"
    );
    assert!(rows.iter().any(|r| r.starts_with("  Version")), "{text}");
    assert!(rows.iter().any(|r| r.starts_with("  Started")), "{text}");
    assert!(
        text.contains("    TYPE  OFFSET"),
        "the designed layout stays:\n{text}"
    );

    let (rows, raw, _) = on_terminal(100, &["-q"], &UTF8).unwrap();
    let text = rows.join("\n");
    assert!(strip_ansi(&raw).is_ascii(), "-q:\n{text}");
    assert!(
        !text.contains("OFFSET"),
        "-q prints no column header:\n{text}"
    );
    assert_eq!(finding_lines(&text).len(), 3, "{text}");
}

/// Review request (D-138): `lazare image` and `lazare info` on a terminal show
/// the same banner as `scan`, and `--no-banner` removes it.
#[cfg(target_os = "linux")]
#[test]
fn image_on_a_terminal_shows_the_banner_and_no_banner_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let source = image.to_str().unwrap().to_string();
    for (name, extra, wanted) in [
        ("with.raw", None, true),
        ("without.raw", Some("--no-banner"), false),
    ] {
        let output = dir.path().join(name).to_str().unwrap().to_string();
        let mut args = vec!["image", source.as_str(), "-o", output.as_str()];
        args.extend(extra);
        let Some((raw, code)) = pty::run(80, &args, &[]) else {
            return;
        };
        assert_eq!(code, 0, "{raw}");
        let text = replay(&strip_ansi(&raw)).join("\n");
        assert_eq!(
            text.contains("authorized forensic"),
            wanted,
            "{extra:?}:\n{text}"
        );
        assert!(text.contains("Imaging "), "{text}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn info_on_a_terminal_shows_the_banner_and_no_banner_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let source = image.to_str().unwrap();
    for (extra, wanted) in [(None, true), (Some("--no-banner"), false)] {
        let mut args = vec!["info", source];
        args.extend(extra);
        // The mixed image has no file system, so `info` ends with an error;
        // the banner comes first either way.
        let Some((raw, _code)) = pty::run(80, &args, &[]) else {
            return;
        };
        let text = replay(&strip_ansi(&raw)).join("\n");
        assert_eq!(
            text.contains("authorized forensic"),
            wanted,
            "{extra:?}:\n{text}"
        );
    }
}

/// D-169: `info` and `image` take `-q`, `-v` and `--log-file` like `scan`.
#[test]
fn d169_info_and_image_write_a_log_file() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("fat.img");
    fs::write(&image, common::fat32_volume()).unwrap();

    let info_log = dir.path().join("info.log");
    let o = Command::new(bin())
        .args(["info", image.to_str().unwrap(), "-v", "--log-file"])
        .arg(&info_log)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).contains("FAT32"), "{}", out(&o));
    assert!(fs::metadata(&info_log).is_ok(), "no info log written");

    let image_log = dir.path().join("image.log");
    let copy = dir.path().join("copy.raw");
    let o = Command::new(bin())
        .args(["image", image.to_str().unwrap(), "-o"])
        .arg(&copy)
        .arg("--log-file")
        .arg(&image_log)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(err(&o).contains("Imaging"), "{}", err(&o));
    let log = fs::read_to_string(&image_log).unwrap();
    assert!(log.contains("Imaging"), "{log}");

    let o = Command::new(bin())
        .args(["image", image.to_str().unwrap(), "-q", "-o"])
        .arg(dir.path().join("quiet.raw"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        !err(&o).contains("Imaging"),
        "-q still printed progress: {}",
        err(&o)
    );
}

/// D-169: a log file that names the evidence or the image being written is
/// refused before anything is opened, so the evidence is never appended to.
#[test]
fn d169_log_file_over_the_source_or_output_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("fat.img");
    let data = common::fat32_volume();
    fs::write(&image, &data).unwrap();

    let o = Command::new(bin())
        .args(["info", image.to_str().unwrap(), "--log-file"])
        .arg(&image)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    assert!(err(&o).contains("--log-file"), "{}", err(&o));

    let copy = dir.path().join("copy.raw");
    for log in [&image, &copy] {
        let o = Command::new(bin())
            .args(["image", image.to_str().unwrap(), "-o"])
            .arg(&copy)
            .arg("--log-file")
            .arg(log)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(1), "{}", err(&o));
        assert!(err(&o).contains("--log-file"), "{}", err(&o));
    }
    assert_eq!(fs::read(&image).unwrap(), data, "the evidence changed");
    assert!(!copy.exists());
}

/// D-169: 0 for these two limits means the default, unlike the limits where
/// it means unlimited; it still works but is warned about.
#[test]
fn d169_zero_meaning_default_is_deprecated() {
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let o = Command::new(bin())
        .args([
            "scan",
            image.to_str().unwrap(),
            "-o",
            dir.path().join("out").to_str().unwrap(),
            "--no-fs",
            "--mode",
            "raw",
            "--min-size",
            "1",
            "--max-candidates",
            "0",
            "--max-validator-memory",
            "0",
        ])
        .output()
        .unwrap();
    let e = err(&o);
    assert_eq!(o.status.code(), Some(0), "{e}");
    assert_eq!(finding_lines(&e).len(), 3, "{e}");
    for flag in ["--max-candidates 0", "--max-validator-memory 0"] {
        assert!(
            e.lines()
                .any(|l| l.contains("warning[DEPRECATED_OPTION]") && l.contains(flag)),
            "{flag}: {e}"
        );
    }
}

/// D-170: a directory given as the image is named in the error.
#[test]
fn d170_a_directory_input_is_named_in_the_error() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["info".to_string()],
        vec![
            "scan".to_string(),
            "-o".to_string(),
            dir.path().join("out").to_str().unwrap().to_string(),
        ],
    ] {
        let o = Command::new(bin())
            .args(&args)
            .arg(dir.path())
            .output()
            .unwrap();
        let e = err(&o);
        assert_eq!(o.status.code(), Some(1), "{e}");
        assert!(
            e.contains("is a directory; give a disk image file or a device"),
            "{e}"
        );
        assert!(e.contains(dir.path().to_str().unwrap()), "{e}");
    }
}

#[cfg(unix)]
#[test]
fn d523_a_new_log_is_owner_only_and_a_link_is_not_followed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let image = image_file(dir.path());
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    // The normal path (the log is released once the image is checked).
    let log = dir.path().join("run.log");
    let o = Command::new(bin())
        .args([
            "image",
            image.to_str().unwrap(),
            "--hash-only",
            "--log-file",
        ])
        .arg(&log)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(mode(&log), 0o600);
    // A run that fails before the image is checked creates the held log at
    // shutdown: owner-only as well.
    let early = dir.path().join("early.log");
    let o = Command::new(bin())
        .args(["scan", "/nonexistent/lazare.img", "-o"])
        .arg(dir.path().join("out"))
        .arg("--log-file")
        .arg(&early)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    assert!(early.exists(), "the error is logged");
    assert_eq!(mode(&early), 0o600);
    // A link at the log path is refused, and its target is left alone.
    let target = dir.path().join("target.txt");
    fs::write(&target, b"keep\n").unwrap();
    let link = dir.path().join("link.log");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    for command in ["info", "image"] {
        let mut cmd = Command::new(bin());
        cmd.args([command, image.to_str().unwrap(), "--log-file"])
            .arg(&link);
        if command == "image" {
            cmd.arg("--hash-only");
        }
        let o = cmd.output().unwrap();
        assert_eq!(o.status.code(), Some(1), "{command}: {}", err(&o));
        assert!(err(&o).contains("symbolic link"), "{command}: {}", err(&o));
    }
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep\n");
}
