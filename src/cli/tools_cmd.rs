#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! `lazare verify` (D-414), `lazare completions` and `lazare man` (D-416).
//!
//! `verify` re-hashes a scan's carved files and compares each digest with the
//! `SHA256SUMS` manifest and, when given, the JSON report. Paths come from
//! those files, so each one is checked before it is opened: relative, inside
//! the directory, no `..`, and no symbolic link anywhere on the way.

use super::args::Cli;
use crate::ui;
use crate::util::{create_private_temp, hex, publish_file};
use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};

/// Exit code of `lazare verify` when a file is missing, changed or unlisted.
pub(super) const VERIFY_MISMATCH_EXIT: i32 = 5;
/// Longest manifest line read; a Lazare line is about 120 bytes.
const MAX_MANIFEST_LINE: usize = 4096;
/// Deepest directory `--strict` walks (outputs sit at most one level down).
const MAX_WALK_DEPTH: usize = 8;

#[derive(Parser)]
#[command(
    override_usage = "lazare verify <DIR> [--report FILE] [--strict] [OPTIONS]",
    disable_help_flag = true,
    after_help = "Each carved file is hashed again and compared with DIR/SHA256SUMS (written by \
scan --manifest) and, with --report, with the sha256 of every files[] entry of the JSON report. \
When both are read, a path listed in only one of them, or with two different digests, fails.\n\n\
Exit status: 0 every file matches, 5 a file is missing, changed, unlisted (--strict) or listed \
badly, 1 error (for example no manifest and no report).\n\n\
Examples:\n  \
lazare verify recovered\n  \
lazare verify recovered --report report.json --strict\n  \
lazare verify recovered --json > verify.ndjson"
)]
pub(super) struct VerifyArgs {
    /// The scan's output directory (`scan -o DIR`)
    #[arg(value_name = "DIR")]
    dir: PathBuf,
    /// Also check against the files[] of this JSON report
    #[arg(help_heading = "Input", display_order = 100, long, value_name = "FILE")]
    report: Option<PathBuf>,
    /// Do not read DIR/SHA256SUMS even when it exists (needs --report)
    #[arg(help_heading = "Input", display_order = 110, long, requires = "report")]
    no_manifest: bool,
    /// Also fail on files in DIR that no manifest or report lists
    #[arg(help_heading = "Check", display_order = 200, long)]
    strict: bool,
    /// One JSON object per file and a summary object on stdout (NDJSON)
    #[arg(help_heading = "Output", display_order = 300, long)]
    json: bool,
    /// Also list the files that match
    #[arg(help_heading = "Output", display_order = 310, short = 'v', long)]
    verbose: bool,
}

/// The shells `lazare completions` writes a script for.
#[derive(Parser)]
#[command(
    disable_help_flag = true,
    after_help = "Examples:\n  \
lazare completions bash > /etc/bash_completion.d/lazare\n  \
lazare completions zsh > \"${fpath[1]}/_lazare\"\n  \
lazare completions fish > ~/.config/fish/completions/lazare.fish\n  \
lazare completions powershell >> $PROFILE"
)]
pub(super) struct CompletionsArgs {
    /// Shell to write the completion script for
    #[arg(value_enum, value_name = "SHELL")]
    shell: clap_complete::Shell,
}

#[derive(Parser)]
#[command(
    disable_help_flag = true,
    after_help = "Without --output the page of the whole program, lazare(1), is written to \
stdout. With --output DIR, lazare.1 and one page per command (lazare-scan.1, ...) are written \
there; an existing page of the same name is replaced.\n\n\
Examples:\n  \
lazare man | man -l -\n  \
lazare man --output /usr/local/share/man/man1"
)]
pub(super) struct ManArgs {
    /// Write every page into this existing directory instead of stdout
    #[arg(help_heading = "Output", long, short = 'o', value_name = "DIR")]
    output: Option<PathBuf>,
}

/// The whole command tree, as `--help` shows it.
fn root_command() -> clap::Command {
    let mut command = Cli::command();
    command.build();
    command
}

pub(super) fn completions(args: &CompletionsArgs) -> Result<i32> {
    let mut command = root_command();
    let mut script = Vec::new();
    clap_complete::generate(args.shell, &mut command, "lazare", &mut script);
    ui::out_text(&String::from_utf8_lossy(&script));
    Ok(0)
}

pub(super) fn man(args: &ManArgs) -> Result<i32> {
    let command = root_command();
    let Some(dir) = &args.output else {
        let mut page = Vec::new();
        clap_mangen::Man::new(command)
            .render(&mut page)
            .context("cannot render the manual page")?;
        ui::out_text(&String::from_utf8_lossy(&page));
        return Ok(0);
    };
    if !std::fs::metadata(dir).is_ok_and(|m| m.is_dir()) {
        bail!("--output '{}' is not an existing directory", dir.display());
    }
    let mut pages = vec![command.clone()];
    pages.extend(
        command
            .get_subcommands()
            .filter(|s| !s.is_hide_set() && s.get_name() != "help")
            .cloned(),
    );
    for page in pages {
        let man = clap_mangen::Man::new(page);
        let path = dir.join(man.get_filename());
        let mut text = Vec::new();
        man.render(&mut text)
            .with_context(|| format!("cannot render '{}'", path.display()))?;
        write_atomic(&path, &text)?;
        ui::info(format_args!("wrote {}", path.display()));
    }
    Ok(0)
}

/// Write through a private temporary file and rename it into place, so a
/// planted link at the final name is replaced, not followed.
fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let (tmp, mut file) = create_private_temp(path)?;
    let written = file
        .write_all(data)
        .and_then(|()| file.flush())
        .with_context(|| format!("cannot write '{}'", tmp.display()));
    drop(file);
    if let Err(error) = written.and_then(|()| publish_file(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

/// Where each expected digest came from.
#[derive(Default)]
struct Expected {
    manifest: Option<String>,
    report: Option<String>,
}

/// The part of a scan report `verify` reads.
#[derive(Deserialize)]
struct ReportFiles {
    files: Vec<ReportFile>,
}

#[derive(Deserialize)]
struct ReportFile {
    path: String,
    sha256: String,
}

/// The outcome of one listed path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Ok,
    Failed,
    Missing,
    /// The path is unsafe, a link, not a regular file or cannot be read.
    Error,
    /// The manifest and the report disagree, or one of them lacks it.
    Inconsistent,
    /// `--strict`: in the directory but in no list.
    Unlisted,
}

impl Outcome {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Missing => "missing",
            Self::Error => "error",
            Self::Inconsistent => "inconsistent",
            Self::Unlisted => "unlisted",
        }
    }
}

struct Line {
    path: String,
    outcome: Outcome,
    expected: Option<String>,
    actual: Option<String>,
    note: Option<String>,
}

pub(super) fn verify(args: &VerifyArgs) -> Result<i32> {
    if !std::fs::symlink_metadata(&args.dir).is_ok_and(|m| m.is_dir()) {
        bail!("'{}' is not a directory", args.dir.display());
    }
    let mut expected: BTreeMap<String, Expected> = BTreeMap::new();
    let mut lines = Vec::new();
    let manifest_path = args.dir.join("SHA256SUMS");
    let use_manifest = !args.no_manifest && manifest_path.exists();
    if use_manifest {
        read_manifest(&manifest_path, &mut expected, &mut lines)?;
    }
    if let Some(report) = &args.report {
        read_report(report, &mut expected, &mut lines)?;
    }
    if !use_manifest && args.report.is_none() {
        bail!(
            "nothing to verify against: '{}' does not exist (scan --manifest writes it); \
             give --report FILE to use a JSON report",
            manifest_path.display()
        );
    }
    let both = use_manifest && args.report.is_some();
    for (path, want) in &expected {
        lines.push(check_entry(&args.dir, path, want, both));
    }
    if args.strict {
        let listed: BTreeSet<&str> = expected.keys().map(String::as_str).collect();
        let skip = Skip::new(args);
        let mut found = Vec::new();
        walk(&args.dir, &args.dir, 0, &mut found)?;
        for (rel, note) in found {
            if !listed.contains(rel.as_str()) && !skip.contains(&rel) {
                lines.push(Line {
                    path: rel,
                    outcome: Outcome::Unlisted,
                    expected: None,
                    actual: None,
                    note,
                });
            }
        }
    }
    Ok(print_lines(args, &lines))
}

/// `--strict` does not flag the manifest or the report themselves.
struct Skip {
    dir: PathBuf,
    paths: Vec<PathBuf>,
}

impl Skip {
    fn new(args: &VerifyArgs) -> Self {
        let dir = std::fs::canonicalize(&args.dir).unwrap_or_else(|_| args.dir.clone());
        let mut paths = vec![dir.join("SHA256SUMS")];
        if let Some(report) = &args.report {
            paths.push(std::fs::canonicalize(report).unwrap_or_else(|_| report.clone()));
        }
        Self { dir, paths }
    }

    fn contains(&self, rel: &str) -> bool {
        self.paths.contains(&self.dir.join(rel))
    }
}

fn read_manifest(
    path: &Path,
    expected: &mut BTreeMap<String, Expected>,
    lines: &mut Vec<Line>,
) -> Result<()> {
    let file = File::open(path).with_context(|| format!("cannot open '{}'", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut raw = Vec::new();
    let mut number = 0usize;
    loop {
        raw.clear();
        let read = reader
            .by_ref()
            .take(MAX_MANIFEST_LINE as u64 + 1)
            .read_until(b'\n', &mut raw)
            .with_context(|| format!("cannot read '{}'", path.display()))?;
        if read == 0 {
            return Ok(());
        }
        number += 1;
        if raw.len() > MAX_MANIFEST_LINE {
            bail!(
                "'{}', line {number}: longer than {MAX_MANIFEST_LINE} bytes",
                path.display()
            );
        }
        let text = String::from_utf8_lossy(&raw);
        let text = text.trim_end_matches(['\n', '\r']);
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        match parse_manifest_line(text) {
            Some((digest, rel)) => {
                let entry = expected.entry(rel.to_string()).or_default();
                if entry.manifest.as_deref().is_some_and(|d| d != digest) {
                    lines.push(bad_entry(
                        rel,
                        "listed twice in SHA256SUMS with different digests",
                    ));
                }
                entry.manifest = Some(digest);
            }
            None => lines.push(bad_entry(
                &format!("SHA256SUMS line {number}"),
                "not a `<sha256>  <path>` line",
            )),
        }
    }
}

/// `<64 hex>  <path>` or `<64 hex> *<path>`, as `sha256sum` writes.
fn parse_manifest_line(text: &str) -> Option<(String, &str)> {
    let digest = text.get(..64)?;
    if !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rest = text.get(64..)?;
    let rel = rest
        .strip_prefix("  ")
        .or_else(|| rest.strip_prefix(" *"))?;
    (!rel.is_empty()).then(|| (digest.to_ascii_lowercase(), rel))
}

fn read_report(
    path: &Path,
    expected: &mut BTreeMap<String, Expected>,
    lines: &mut Vec<Line>,
) -> Result<()> {
    let file = File::open(path).with_context(|| format!("cannot open '{}'", path.display()))?;
    let report: ReportFiles = serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("'{}' is not a Lazare JSON report", path.display()))?;
    for file in report.files {
        let digest = file.sha256.to_ascii_lowercase();
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            lines.push(bad_entry(
                &file.path,
                "the report's sha256 is not 64 hex digits",
            ));
            continue;
        }
        let entry = expected.entry(file.path.clone()).or_default();
        if entry.report.as_deref().is_some_and(|d| d != digest) {
            lines.push(bad_entry(
                &file.path,
                "listed twice in the report with different digests",
            ));
        }
        entry.report = Some(digest);
    }
    Ok(())
}

fn bad_entry(path: &str, note: &str) -> Line {
    Line {
        path: path.to_string(),
        outcome: Outcome::Error,
        expected: None,
        actual: None,
        note: Some(note.to_string()),
    }
}

fn check_entry(dir: &Path, rel: &str, want: &Expected, both: bool) -> Line {
    let expected = want.manifest.clone().or_else(|| want.report.clone());
    let mut line = Line {
        path: rel.to_string(),
        outcome: Outcome::Ok,
        expected: expected.clone(),
        actual: None,
        note: None,
    };
    if both {
        let note = match (&want.manifest, &want.report) {
            (Some(a), Some(b)) if a != b => {
                Some("SHA256SUMS and the report give different digests")
            }
            (Some(_), None) => Some("listed in SHA256SUMS but not in the report"),
            (None, Some(_)) => Some("listed in the report but not in SHA256SUMS"),
            _ => None,
        };
        if let Some(note) = note {
            line.outcome = Outcome::Inconsistent;
            line.note = Some(note.to_string());
        }
    }
    let path = match safe_path(dir, rel) {
        Ok(path) => path,
        Err((outcome, note)) => {
            line.outcome = outcome;
            line.note = Some(note);
            return line;
        }
    };
    match hash_file(&path) {
        Ok(actual) => {
            if line.outcome == Outcome::Ok && expected.as_deref() != Some(actual.as_str()) {
                line.outcome = Outcome::Failed;
            }
            line.actual = Some(actual);
        }
        Err(error) => {
            line.outcome = Outcome::Error;
            line.note = Some(format!("{error:#}"));
        }
    }
    line
}

/// Resolve a listed path inside `dir`, refusing anything that could leave it.
fn safe_path(dir: &Path, rel: &str) -> std::result::Result<PathBuf, (Outcome, String)> {
    let refuse = |why: &str| (Outcome::Error, why.to_string());
    if rel.contains('\\') || rel.contains('\0') {
        return Err(refuse("the path holds a backslash or NUL"));
    }
    let relative = Path::new(rel);
    let mut path = dir.to_path_buf();
    for component in relative.components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            _ => return Err(refuse("the path is absolute or contains `..`")),
        }
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(refuse("the path goes through a symbolic link"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err((Outcome::Missing, "no such file".to_string()));
            }
            Err(error) => return Err(refuse(&format!("cannot inspect the path: {error}"))),
        }
    }
    if path == dir {
        return Err(refuse("the path is empty"));
    }
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return Err(refuse("not a regular file"));
    }
    Ok(path)
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("cannot open '{}'", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("cannot read '{}'", path.display()))?;
        let Some(chunk) = buf.get(..n).filter(|c| !c.is_empty()) else {
            break;
        };
        hasher.update(chunk);
    }
    Ok(hex(&hasher.finalize()))
}

/// Every regular file and link under `dir`, as paths relative to `root`
/// written with `/`, with a note for a link or an odd entry.
fn walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    found: &mut Vec<(String, Option<String>)>,
) -> Result<()> {
    let entries =
        std::fs::read_dir(dir).with_context(|| format!("cannot list '{}'", dir.display()))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("cannot list '{}'", dir.display()))?;
        names.push(entry.path());
    }
    names.sort();
    for path in names {
        let rel = path.strip_prefix(root).map_or_else(
            |_| path.display().to_string(),
            |p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            },
        );
        let meta = std::fs::symlink_metadata(&path)
            .with_context(|| format!("cannot inspect '{}'", path.display()))?;
        if meta.file_type().is_symlink() {
            found.push((rel, Some("a symbolic link".to_string())));
        } else if meta.is_dir() {
            if depth + 1 >= MAX_WALK_DEPTH {
                found.push((rel, Some("a directory too deep to search".to_string())));
            } else {
                walk(root, &path, depth + 1, found)?;
            }
        } else if meta.is_file() {
            found.push((rel, None));
        } else {
            found.push((rel, Some("not a regular file".to_string())));
        }
    }
    Ok(())
}

fn print_lines(args: &VerifyArgs, lines: &[Line]) -> i32 {
    let count = |outcome| lines.iter().filter(|l| l.outcome == outcome).count();
    let ok = count(Outcome::Ok);
    let bad = lines.len() - ok;
    for line in lines {
        if line.outcome == Outcome::Ok && !args.verbose && !args.json {
            continue;
        }
        if args.json {
            let mut value = serde_json::json!({
                "event": "file",
                "path": line.path,
                "status": line.outcome.label(),
            });
            if let Some(obj) = value.as_object_mut() {
                for (key, field) in [
                    ("expected", &line.expected),
                    ("actual", &line.actual),
                    ("note", &line.note),
                ] {
                    if let Some(text) = field {
                        obj.insert(key.into(), text.clone().into());
                    }
                }
            }
            ui::out_line(format_args!("{value}"));
        } else {
            let label = line.outcome.label().to_ascii_uppercase();
            match &line.note {
                Some(note) => ui::out_line(format_args!("{label}: {} ({note})", line.path)),
                None => ui::out_line(format_args!("{label}: {}", line.path)),
            }
        }
    }
    let summary = [
        ("ok", ok),
        ("failed", count(Outcome::Failed)),
        ("missing", count(Outcome::Missing)),
        ("inconsistent", count(Outcome::Inconsistent)),
        ("unlisted", count(Outcome::Unlisted)),
        ("error", count(Outcome::Error)),
    ];
    if args.json {
        let mut value = serde_json::json!({ "event": "summary", "checked": lines.len() });
        if let Some(obj) = value.as_object_mut() {
            for (key, n) in summary {
                obj.insert(key.into(), n.into());
            }
            obj.insert("match".into(), (bad == 0).into());
        }
        ui::out_line(format_args!("{value}"));
    } else {
        let parts: Vec<String> = summary
            .iter()
            .filter(|(key, n)| *n > 0 || *key == "ok")
            .map(|(key, n)| format!("{n} {key}"))
            .collect();
        let verdict = if bad == 0 {
            "every file matches"
        } else {
            "MISMATCH"
        };
        ui::out_line(format_args!("{verdict}: {}", parts.join(", ")));
    }
    if bad == 0 {
        0
    } else {
        VERIFY_MISMATCH_EXIT
    }
}
