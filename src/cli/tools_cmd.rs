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
use anyhow::{bail, ensure, Context, Result};
use clap::{CommandFactory, Parser};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

/// Exit code of `lazare verify` when a file is missing, changed or unlisted.
pub(super) const VERIFY_MISMATCH_EXIT: i32 = 5;
/// Longest manifest line read, without its line break; a Lazare line is
/// about 120 bytes, and an escaped 4 KiB path fits.
const MAX_MANIFEST_LINE: usize = 16 * 1024;
/// Deepest directory `--strict` walks (outputs sit at most one level down).
const MAX_WALK_DEPTH: usize = 8;

#[derive(Parser)]
#[command(
    override_usage = "lazare verify <DIR> [--report FILE] [--strict] [OPTIONS]",
    disable_help_flag = true,
    after_help = "Each carved file is hashed again and compared with DIR/SHA256SUMS (written by \
scan --manifest) and, with --report, with the sha256 of every files[] entry of the JSON report. \
When both are read, a path listed in only one of them, or with two different digests, fails.\n\n\
Exit status: 0 every file matches, or the report is of a scan that recovered none; 5 a file is \
missing, changed, unlisted (--strict) or listed badly; 1 error (for example no manifest and no \
report).\n\n\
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
/// planted link at the final name is replaced, not followed. D-524: a manual
/// page is published world-readable (0644), as `man` and other users need.
fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let (tmp, mut file) = create_private_temp(path)?;
    let written = file
        .write_all(data)
        .and_then(|()| file.flush())
        .and_then(|()| make_readable(&file))
        .with_context(|| format!("cannot write '{}'", tmp.display()));
    drop(file);
    if let Err(error) = written.and_then(|()| publish_file(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

/// D-520: what one verify run keeps of its lists, about 1 GiB: each listed
/// path with its digests, plus the lines that could not be used.
const MAX_KEPT_BYTES: usize = 1 << 30;
/// D-520: the estimated cost of one kept entry besides its path bytes.
const ENTRY_OVERHEAD: usize = 128;

#[cfg(unix)]
fn make_readable(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(MAN_PAGE_MODE))
}

#[cfg(not(unix))]
fn make_readable(_file: &File) -> std::io::Result<()> {
    Ok(())
}

/// D-524: the mode of a written manual page.
#[cfg(unix)]
const MAN_PAGE_MODE: u32 = 0o644;

/// Where each expected digest came from.
#[derive(Default)]
struct Expected {
    manifest: Option<[u8; 32]>,
    report: Option<[u8; 32]>,
}

/// The part of a report `files[]` entry `verify` reads.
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
    const ALL: [Self; 6] = [
        Self::Ok,
        Self::Failed,
        Self::Missing,
        Self::Inconsistent,
        Self::Unlisted,
        Self::Error,
    ];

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
    /// The path as listed (raw bytes: a `sha256sum` manifest may hold any).
    path: Vec<u8>,
    outcome: Outcome,
    expected: Option<[u8; 32]>,
    actual: Option<[u8; 32]>,
    note: Option<String>,
}

impl Line {
    fn new(path: &[u8], outcome: Outcome, note: Option<String>) -> Self {
        Self {
            path: path.to_vec(),
            outcome,
            expected: None,
            actual: None,
            note,
        }
    }
}

/// D-520: the expected digests of every listed path and the list lines that
/// could not be used, within [`MAX_KEPT_BYTES`].
#[derive(Default)]
struct Lists {
    /// Keyed by the path's normal form (D-521), so `./a` and `a` are one.
    entries: BTreeMap<Vec<u8>, Expected>,
    problems: Vec<Line>,
    /// Lines that listed something, usable or not.
    recorded: usize,
    /// The report names Lazare as the tool that wrote it.
    from_scan: bool,
    kept_bytes: usize,
}

/// Which list a line came from.
#[derive(Clone, Copy)]
enum Source {
    Manifest,
    Report,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Manifest => "SHA256SUMS",
            Self::Report => "the report",
        }
    }
}

impl Lists {
    fn charge(&mut self, path_len: usize) -> Result<()> {
        self.kept_bytes = self
            .kept_bytes
            .saturating_add(path_len)
            .saturating_add(ENTRY_OVERHEAD);
        ensure!(
            self.kept_bytes <= MAX_KEPT_BYTES,
            "the lists name more files than one verify run holds (about {} of paths and \
             digests); verify the directory in smaller parts",
            crate::util::human_size(MAX_KEPT_BYTES as u64)
        );
        Ok(())
    }

    fn problem(&mut self, path: &[u8], note: String) -> Result<()> {
        self.recorded += 1;
        self.charge(path.len())?;
        self.problems
            .push(Line::new(path, Outcome::Error, Some(note)));
        Ok(())
    }

    /// One listed `path` with its `digest`.
    fn add(&mut self, path: &[u8], digest: [u8; 32], from: Source) -> Result<()> {
        let key = match listed_form(path) {
            Ok(key) => key,
            Err(why) => return self.problem(path, why.to_string()),
        };
        self.recorded += 1;
        let entry = match self.entries.get_mut(&key) {
            Some(entry) => entry,
            None => {
                self.charge(key.len())?;
                self.entries.entry(key).or_default()
            }
        };
        let slot = match from {
            Source::Manifest => &mut entry.manifest,
            Source::Report => &mut entry.report,
        };
        let twice = slot.is_some_and(|d| d != digest);
        *slot = Some(digest);
        if twice {
            let note = format!("listed twice in {} with different digests", from.name());
            self.charge(path.len())?;
            self.problems
                .push(Line::new(path, Outcome::Error, Some(note)));
        }
        Ok(())
    }
}

/// D-657: fuzz entry for the `verify_lists` target: the first byte picks
/// the reader (even: `SHA256SUMS`, odd: a JSON report), the rest is the
/// list. Returns whether it was read.
#[cfg(feature = "fuzzing")]
pub(crate) fn verify_lists_fuzz(data: &[u8]) -> bool {
    let Some((&pick, list)) = data.split_first() else {
        return false;
    };
    let mut lists = Lists::default();
    let read = if pick % 2 == 0 {
        read_manifest_from(list, Path::new("SHA256SUMS"), &mut lists)
    } else {
        read_report_from(list, Path::new("report.json"), &mut lists)
    };
    // What a run does next with the lists, without opening any file.
    let _ = (lists.entries.len(), lists.problems.len(), lists.recorded);
    read.is_ok()
}

pub(super) fn verify(args: &VerifyArgs) -> Result<i32> {
    // F5: the directory the user names may be a link to one; the paths
    // listed inside it may not (see `open_listed`).
    if !std::fs::metadata(&args.dir).is_ok_and(|m| m.is_dir()) {
        bail!("'{}' is not a directory", args.dir.display());
    }
    let manifest_path = args.dir.join("SHA256SUMS");
    // A dangling link still counts as there, and is then refused as a link.
    let use_manifest = !args.no_manifest && std::fs::symlink_metadata(&manifest_path).is_ok();
    if !use_manifest && args.report.is_none() {
        bail!(
            "nothing to verify against: '{}' does not exist (scan --manifest writes it); \
             give --report FILE to use a JSON report",
            manifest_path.display()
        );
    }
    let mut lists = Lists::default();
    if use_manifest {
        read_manifest(&manifest_path, &mut lists)?;
    }
    if let Some(report) = &args.report {
        read_report(report, &mut lists)?;
    }
    // D-520: a list that names nothing gives nothing to compare with; a
    // list whose every line is unusable is reported line by line below.
    // D-807: a scan that recovered nothing leaves a report without files.
    if lists.recorded == 0 && !lists.from_scan {
        bail!(
            "nothing to verify: {}",
            match (use_manifest, &args.report) {
                (true, Some(report)) => format!(
                    "neither '{}' nor '{}' lists a file",
                    manifest_path.display(),
                    report.display()
                ),
                (true, None) => format!("'{}' lists no file", manifest_path.display()),
                (false, Some(report)) => format!("'{}' lists no file", report.display()),
                (false, None) => String::new(),
            }
        );
    }
    let both = use_manifest && args.report.is_some();
    let mut out = Printer::new(args);
    let Lists {
        entries, problems, ..
    } = lists;
    for line in problems {
        out.print(&line);
    }
    let root = Root::open(&args.dir)?;
    for (path, want) in &entries {
        out.print(&check_entry(&root, path, want, both));
    }
    if args.strict {
        let skip = Skip::new(args);
        let mut found = Vec::new();
        walk(&args.dir, &[], 0, &mut found);
        for item in found {
            match item {
                Walked::Entry(rel, note) => {
                    if !entries.contains_key(&rel) && !skip.contains(&rel) {
                        out.print(&Line::new(&rel, Outcome::Unlisted, note));
                    }
                }
                Walked::Unreadable(rel, note) => {
                    out.print(&Line::new(&rel, Outcome::Error, Some(note)));
                }
            }
        }
    }
    Ok(out.finish())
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

    fn contains(&self, rel: &[u8]) -> bool {
        let mut path = self.dir.clone();
        for part in rel.split(|&b| b == b'/') {
            match os_part(part) {
                Some(part) => path.push(part),
                None => return false,
            }
        }
        self.paths.contains(&path)
    }
}

/// D-520: open a list for reading only if it is a regular file. The
/// manifest inside DIR is untrusted like the paths it lists, so a link there
/// is not followed; the report the user named may be a link.
fn open_list(path: &Path, follow_link: bool) -> Result<File> {
    crate::util::open_regular_file(path, follow_link)
        .with_context(|| format!("cannot read '{}'", path.display()))
}

fn read_manifest(path: &Path, lists: &mut Lists) -> Result<()> {
    let file = open_list(path, false)?;
    read_manifest_from(BufReader::new(file), path, lists)
}

/// The manifest lines of `reader`; `path` names it in messages.
fn read_manifest_from(mut reader: impl BufRead, path: &Path, lists: &mut Lists) -> Result<()> {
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
        let label = format!("SHA256SUMS line {number}");
        let text = match raw.strip_suffix(b"\n") {
            Some(text) => text,
            None if raw.len() > MAX_MANIFEST_LINE => {
                // D-520 (P-V5): one overlong line is one bad line.
                reader
                    .skip_until(b'\n')
                    .with_context(|| format!("cannot read '{}'", path.display()))?;
                lists.problem(
                    label.as_bytes(),
                    format!("longer than {MAX_MANIFEST_LINE} bytes"),
                )?;
                continue;
            }
            None => raw.as_slice(),
        };
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        if text.is_empty() || text.starts_with(b"#") {
            continue;
        }
        match parse_manifest_line(text) {
            Some((digest, rel)) => lists.add(&rel, digest, Source::Manifest)?,
            None => lists.problem(
                label.as_bytes(),
                "not a `<sha256>  <path>` line".to_string(),
            )?,
        }
    }
}

/// `<64 hex>  <path>` or `<64 hex> *<path>`, as `sha256sum` writes. D-521:
/// a line that starts with `\` holds an escaped name (`\\`, `\n`, `\r`), as
/// GNU coreutils writes for a name with a backslash or a line break.
fn parse_manifest_line(text: &[u8]) -> Option<([u8; 32], Vec<u8>)> {
    let (escaped, text) = match text.strip_prefix(b"\\") {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let digest = std::str::from_utf8(text.get(..64)?).ok()?;
    let digest = crate::util::unhex::<32>(digest).ok()?;
    let rest = text.get(64..)?;
    let name = rest
        .strip_prefix(b"  ")
        .or_else(|| rest.strip_prefix(b" *"))?;
    if name.is_empty() {
        return None;
    }
    let name = if escaped {
        unescape_name(name)?
    } else {
        name.to_vec()
    };
    Some((digest, name))
}

/// The name of an escaped `sha256sum` line; `None` for an unknown escape.
fn unescape_name(name: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(name.len());
    let mut bytes = name.iter();
    while let Some(&byte) = bytes.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        out.push(match bytes.next()? {
            b'\\' => b'\\',
            b'n' => b'\n',
            b'r' => b'\r',
            _ => return None,
        });
    }
    Some(out)
}

fn read_report(path: &Path, lists: &mut Lists) -> Result<()> {
    let file = open_list(path, true)?;
    read_report_from(file, path, lists)
}

/// The `files[]` entries of the report `reader` holds; `path` names it in
/// messages.
fn read_report_from(file: impl Read, path: &Path, lists: &mut Lists) -> Result<()> {
    let mut reader = serde_json::Deserializer::from_reader(BufReader::new(StringCap::new(
        file,
        MAX_REPORT_STRING_BYTES,
    )));
    serde::de::DeserializeSeed::deserialize(ReportSink { lists }, &mut reader)
        .and_then(|()| reader.end())
        .with_context(|| format!("'{}' is not a Lazare JSON report", path.display()))
}

/// D-645: the longest string a report may hold, as it stands in the JSON
/// text (escapes included). The JSON reader keeps each key and kept value
/// whole before [`Lists`] can charge it, so without this one multi-GiB
/// string would be held before the lists' bound could refuse it. A report
/// path is a carved file's relative name, far shorter.
const MAX_REPORT_STRING_BYTES: usize = 1 << 20;

/// D-645: a reader that fails as soon as one JSON string in what it passes on
/// is longer than `limit` bytes. It follows only quotes and backslashes, which
/// is enough: outside a string a quote can only open one.
struct StringCap<R> {
    inner: R,
    limit: usize,
    in_string: bool,
    escaped: bool,
    run: usize,
}

impl<R> StringCap<R> {
    fn new(inner: R, limit: usize) -> Self {
        Self {
            inner,
            limit,
            in_string: false,
            escaped: false,
            run: 0,
        }
    }
}

impl<R: Read> Read for StringCap<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        for &byte in buf.get(..n).unwrap_or_default() {
            if !self.in_string {
                if byte == b'"' {
                    self.in_string = true;
                    self.run = 0;
                }
                continue;
            }
            if self.escaped {
                self.escaped = false;
            } else if byte == b'\\' {
                self.escaped = true;
            } else if byte == b'"' {
                self.in_string = false;
                continue;
            }
            self.run += 1;
            if self.run > self.limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "a string in the report is longer than {}",
                        crate::util::human_size(self.limit as u64)
                    ),
                ));
            }
        }
        Ok(n)
    }
}

/// D-520: the report's `files[]` entries go into the lists one at a time,
/// within the same bound, instead of a second full copy of the array.
struct ReportSink<'a> {
    lists: &'a mut Lists,
}

impl<'de> serde::de::DeserializeSeed<'de> for ReportSink<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for ReportSink<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON object with a files array")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut files = false;
        while let Some(key) = map.next_key::<String>()? {
            if key == "files" && !files {
                map.next_value_seed(FilesSink {
                    lists: &mut *self.lists,
                })?;
                files = true;
            } else if key == "tool" {
                self.lists.from_scan = map.next_value::<String>()?.starts_with("Lazare ");
            } else {
                map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        if files {
            Ok(())
        } else {
            Err(serde::de::Error::missing_field("files"))
        }
    }
}

struct FilesSink<'a> {
    lists: &'a mut Lists,
}

impl<'de> serde::de::DeserializeSeed<'de> for FilesSink<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for FilesSink<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an array of files")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(file) = seq.next_element::<ReportFile>()? {
            let added = match crate::util::unhex::<32>(&file.sha256) {
                Ok(digest) => self.lists.add(file.path.as_bytes(), digest, Source::Report),
                Err(_) => self.lists.problem(
                    file.path.as_bytes(),
                    "the report's sha256 is not 64 hex digits".to_string(),
                ),
            };
            added.map_err(|error| serde::de::Error::custom(format!("{error:#}")))?;
        }
        Ok(())
    }
}

/// D-521: the normal form of a listed path, `/`-separated with no `.`
/// parts, as `--strict` compares it with the walked directory; `Err` names
/// why it can never be inside DIR. An entry that is refused here never
/// becomes a key, so it cannot hide a real file from `--strict` either.
fn listed_form(path: &[u8]) -> std::result::Result<Vec<u8>, &'static str> {
    if path.contains(&0) {
        return Err("the path holds a NUL byte");
    }
    if cfg!(not(unix)) && path.contains(&b'\\') {
        return Err("the path holds a backslash");
    }
    if cfg!(not(unix)) && std::str::from_utf8(path).is_err() {
        return Err("the path is not UTF-8");
    }
    if path.starts_with(b"/") {
        return Err("the path is absolute or contains `..`");
    }
    let mut out = Vec::with_capacity(path.len());
    for part in path.split(|&b| b == b'/') {
        match part {
            b"" | b"." => continue,
            b".." => return Err("the path is absolute or contains `..`"),
            _ if cfg!(windows) && part.contains(&b':') => {
                return Err("the path names a drive or a stream");
            }
            _ => {}
        }
        if !out.is_empty() {
            out.push(b'/');
        }
        out.extend_from_slice(part);
    }
    if out.is_empty() {
        return Err("the path is empty");
    }
    Ok(out)
}

/// One part of a listed or walked path as a file name.
#[cfg(unix)]
fn os_part(part: &[u8]) -> Option<&std::ffi::OsStr> {
    use std::os::unix::ffi::OsStrExt;
    Some(std::ffi::OsStr::from_bytes(part))
}

#[cfg(not(unix))]
fn os_part(part: &[u8]) -> Option<&std::ffi::OsStr> {
    std::str::from_utf8(part).ok().map(std::ffi::OsStr::new)
}

/// A walked name as bytes.
#[cfg(unix)]
fn name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    name.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    name.to_string_lossy().into_owned().into_bytes()
}

fn check_entry(root: &Root, rel: &[u8], want: &Expected, both: bool) -> Line {
    let expected = want.manifest.or(want.report);
    let mut line = Line::new(rel, Outcome::Ok, None);
    line.expected = expected;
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
    let file = match root.open_listed(rel) {
        Ok(file) => file,
        Err((outcome, note)) => {
            line.outcome = outcome;
            line.note = Some(note);
            return line;
        }
    };
    match hash_file(file) {
        Ok(actual) => {
            if line.outcome == Outcome::Ok && expected != Some(actual) {
                line.outcome = Outcome::Failed;
            }
            line.actual = Some(actual);
        }
        Err(error) => {
            line.outcome = Outcome::Error;
            line.note = Some(format!("cannot read the file: {error}"));
        }
    }
    line
}

type Refusal = (Outcome, String);

fn refuse(why: &str) -> Refusal {
    (Outcome::Error, why.to_string())
}

/// D-522: DIR, from which every listed path is opened.
struct Root {
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
    #[cfg(not(unix))]
    dir: PathBuf,
}

#[cfg(unix)]
impl Root {
    fn open(dir: &Path) -> Result<Self> {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("cannot open '{}'", dir.display()))?;
        Ok(Self { fd })
    }

    /// D-522 (P-V4): open `rel` one component at a time from DIR, each
    /// without following a link, and check the opened file itself: there is
    /// no window between a check and the open in which a link swapped in
    /// could lead outside DIR.
    fn open_listed(&self, rel: &[u8]) -> std::result::Result<File, Refusal> {
        use rustix::fs::{Mode, OFlags};
        let parts: Vec<&[u8]> = rel.split(|&b| b == b'/').collect();
        let Some((last, dirs)) = parts.split_last() else {
            return Err(refuse("the path is empty"));
        };
        let mut owned: Option<std::os::fd::OwnedFd> = None;
        for part in dirs {
            let at = owned.as_ref().unwrap_or(&self.fd);
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            match rustix::fs::openat(at, *part, flags, Mode::empty()) {
                Ok(fd) => owned = Some(fd),
                Err(error) => return Err(Self::why(at, part, error)),
            }
        }
        let at = owned.as_ref().unwrap_or(&self.fd);
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = match rustix::fs::openat(at, *last, flags, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(error) => return Err(Self::why(at, last, error)),
        };
        match file.metadata() {
            Ok(meta) if meta.is_file() => Ok(file),
            Ok(_) => Err(refuse("not a regular file")),
            Err(error) => Err(refuse(&format!("cannot inspect the path: {error}"))),
        }
    }

    /// Why `part` under `at` could not be opened.
    fn why(at: &std::os::fd::OwnedFd, part: &[u8], error: rustix::io::Errno) -> Refusal {
        use rustix::fs::{AtFlags, FileType};
        if error == rustix::io::Errno::NOENT {
            return (Outcome::Missing, "no such file".to_string());
        }
        match rustix::fs::statat(at, part, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
                refuse("the path goes through a symbolic link")
            }
            Ok(_) if error == rustix::io::Errno::NOTDIR => refuse("not a regular file"),
            _ => refuse(&format!(
                "cannot open the path: {}",
                std::io::Error::from(error)
            )),
        }
    }
}

#[cfg(not(unix))]
impl Root {
    fn open(dir: &Path) -> Result<Self> {
        Ok(Self {
            dir: dir.to_path_buf(),
        })
    }

    /// Each component is checked not to be a link before the file is
    /// opened; without `openat` a link swapped in between is not detected.
    fn open_listed(&self, rel: &[u8]) -> std::result::Result<File, Refusal> {
        let mut path = self.dir.clone();
        for part in rel.split(|&b| b == b'/') {
            path.push(os_part(part).ok_or_else(|| refuse("the path is not UTF-8"))?);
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
        crate::util::open_regular_file(&path, false)
            .map_err(|error| refuse(&format!("cannot open the path: {error}")))
    }
}

fn hash_file(mut file: File) -> std::io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        let Some(chunk) = buf.get(..n).filter(|c| !c.is_empty()) else {
            break;
        };
        hasher.update(chunk);
    }
    Ok(hasher.finalize().into())
}

/// What `--strict` found in DIR.
enum Walked {
    /// A path relative to DIR (`/`-separated), with a note for a link, a
    /// directory too deep to search or anything else that is not a regular
    /// file: every entry no list names fails `--strict`, not only files.
    Entry(Vec<u8>, Option<String>),
    /// A directory that could not be listed (D-522: reported, and the walk
    /// goes on, so the lines already found are still printed).
    Unreadable(Vec<u8>, String),
}

fn walk(dir: &Path, rel: &[u8], depth: usize, found: &mut Vec<Walked>) {
    let shown = if rel.is_empty() { b"." } else { rel };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            found.push(Walked::Unreadable(
                shown.to_vec(),
                format!("cannot list the directory: {error}"),
            ));
            return;
        }
    };
    let mut names = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => names.push(entry.file_name()),
            Err(error) => {
                found.push(Walked::Unreadable(
                    shown.to_vec(),
                    format!("cannot list the directory: {error}"),
                ));
                return;
            }
        }
    }
    names.sort();
    for name in names {
        let path = dir.join(&name);
        let mut child = rel.to_vec();
        if !child.is_empty() {
            child.push(b'/');
        }
        child.extend_from_slice(&name_bytes(&name));
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) => {
                found.push(Walked::Unreadable(
                    child,
                    format!("cannot inspect the path: {error}"),
                ));
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            found.push(Walked::Entry(child, Some("a symbolic link".to_string())));
        } else if meta.is_dir() {
            if depth + 1 >= MAX_WALK_DEPTH {
                found.push(Walked::Entry(
                    child,
                    Some("a directory too deep to search".to_string()),
                ));
            } else {
                walk(&path, &child, depth + 1, found);
            }
        } else if meta.is_file() {
            found.push(Walked::Entry(child, None));
        } else {
            found.push(Walked::Entry(child, Some("not a regular file".to_string())));
        }
    }
}

/// D-520: prints each line as it is decided and counts the outcomes, so no
/// list of every result is kept.
struct Printer {
    json: bool,
    verbose: bool,
    counts: [usize; Outcome::ALL.len()],
}

impl Printer {
    fn new(args: &VerifyArgs) -> Self {
        Self {
            json: args.json,
            verbose: args.verbose,
            counts: [0; Outcome::ALL.len()],
        }
    }

    fn count(&self, outcome: Outcome) -> usize {
        Outcome::ALL
            .iter()
            .position(|o| *o == outcome)
            .and_then(|i| self.counts.get(i).copied())
            .unwrap_or(0)
    }

    fn print(&mut self, line: &Line) {
        if let Some(slot) = Outcome::ALL
            .iter()
            .position(|o| *o == line.outcome)
            .and_then(|i| self.counts.get_mut(i))
        {
            *slot += 1;
        }
        if line.outcome == Outcome::Ok && !self.verbose && !self.json {
            return;
        }
        if self.json {
            let mut value = serde_json::json!({
                "event": "file",
                "path": String::from_utf8_lossy(&line.path),
                "status": line.outcome.label(),
            });
            if let Some(obj) = value.as_object_mut() {
                for (key, digest) in [("expected", &line.expected), ("actual", &line.actual)] {
                    if let Some(digest) = digest {
                        obj.insert(key.into(), hex(digest).into());
                    }
                }
                if let Some(note) = &line.note {
                    obj.insert("note".into(), note.clone().into());
                }
            }
            ui::out_json(&value.to_string());
        } else {
            let label = line.outcome.label().to_ascii_uppercase();
            let path = shown_path(&line.path);
            match &line.note {
                Some(note) => ui::out_line(format_args!("{label}: {path} ({note})")),
                None => ui::out_line(format_args!("{label}: {path}")),
            }
        }
    }

    fn finish(self) -> i32 {
        let ok = self.count(Outcome::Ok);
        let checked: usize = self.counts.iter().sum();
        let bad = checked - ok;
        if self.json {
            let mut value = serde_json::json!({ "event": "summary", "checked": checked });
            if let Some(obj) = value.as_object_mut() {
                for outcome in Outcome::ALL {
                    obj.insert(outcome.label().into(), self.count(outcome).into());
                }
                obj.insert("match".into(), (bad == 0).into());
            }
            ui::out_json(&value.to_string());
        } else {
            let parts: Vec<String> = Outcome::ALL
                .iter()
                .map(|&o| (o, self.count(o)))
                .filter(|&(o, n)| n > 0 || o == Outcome::Ok)
                .map(|(o, n)| format!("{n} {}", o.label()))
                .collect();
            let verdict = if checked == 0 {
                "the report lists no file, nothing to check"
            } else if bad == 0 {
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
}

/// A path for a text line: escaped like `sha256sum` (`\\`, `\n`, `\r`) when
/// it holds one of those, so one file is always one line; other bytes that
/// are not UTF-8 show as U+FFFD.
fn shown_path(path: &[u8]) -> String {
    let text = String::from_utf8_lossy(path);
    if !text.contains(['\\', '\n', '\r']) {
        return text.into_owned();
    }
    let mut out = String::with_capacity(text.len() + 4);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// D-657: the `verify_lists` fuzz entry reads both kinds of list.
    #[cfg(feature = "fuzzing")]
    #[test]
    fn d657_the_verify_lists_fuzz_entry_reads_both_lists() {
        let digest = "0".repeat(64);
        let manifest = format!("\0{digest}  a.jpg\n# comment\nbad line\n");
        assert!(verify_lists_fuzz(manifest.as_bytes()));
        let report = format!("\u{1}{{\"files\":[{{\"path\":\"a.jpg\",\"sha256\":\"{digest}\"}}]}}");
        assert!(verify_lists_fuzz(report.as_bytes()));
        assert!(!verify_lists_fuzz(b"\x01{\"files\":"));
        assert!(!verify_lists_fuzz(b""));
    }

    /// D-645: a string longer than the cap fails the read; escaped quotes
    /// stay inside the string, and strings within the cap pass whole.
    #[test]
    fn d645_the_report_reader_refuses_an_overlong_string() {
        let read = |text: &str, limit: usize| {
            let mut out = Vec::new();
            StringCap::new(text.as_bytes(), limit)
                .read_to_end(&mut out)
                .map(|_| out)
        };
        let ok = r#"{"files":[{"path":"abcd","sha256":"0123"}],"x":"a\"b"}"#;
        assert_eq!(read(ok, 6).unwrap(), ok.as_bytes());
        assert!(read(r#"{"path":"abcde"}"#, 4).is_err());
        // The escaped quote does not end the string, so it is 6 bytes long.
        assert!(read(r#"{"k":"ab\"cd"}"#, 5).is_err());
        assert!(read(r#"{"k":"ab\"cd"}"#, 6).is_ok());
    }

    #[test]
    fn d521_listed_form_is_relative_and_normal() {
        assert_eq!(listed_form(b"./a/./b").unwrap(), b"a/b");
        assert_eq!(listed_form(b"a//b/").unwrap(), b"a/b");
        for bad in [&b"/etc/passwd"[..], b"../x", b"a/../b", b".", b"", b"a\0b"] {
            assert!(listed_form(bad).is_err(), "{bad:?}");
        }
        if cfg!(windows) {
            assert!(listed_form(b"C:evil.bin").is_err());
            assert!(listed_form(b"a\\b").is_err());
        } else {
            assert_eq!(listed_form(b"back\\slash").unwrap(), b"back\\slash");
            assert_eq!(listed_form(b"C:evil.bin").unwrap(), b"C:evil.bin");
        }
    }

    #[test]
    fn d521_gnu_escaped_lines_are_decoded() {
        let digest = "ab".repeat(32);
        let line = format!("\\{digest}  back\\\\slash\\nname");
        let (_, name) = parse_manifest_line(line.as_bytes()).unwrap();
        assert_eq!(name, b"back\\slash\nname");
        let plain = format!("{digest}  back\\slash");
        assert_eq!(
            parse_manifest_line(plain.as_bytes()).unwrap().1,
            b"back\\slash"
        );
        let unknown = format!("\\{digest}  bad\\tescape");
        assert!(parse_manifest_line(unknown.as_bytes()).is_none());
        assert_eq!(shown_path(b"a\\b\nc"), "a\\\\b\\nc");
    }

    #[test]
    fn d522_an_unlistable_directory_is_one_error_line() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plain");
        std::fs::write(&file, b"x").unwrap();
        let mut found = Vec::new();
        walk(&file, b"sub", 0, &mut found);
        assert!(matches!(&found[..], [Walked::Unreadable(rel, _)] if rel == b"sub"));
    }
}
