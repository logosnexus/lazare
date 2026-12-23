//! Internal record identifiers (decision, review and finding numbers such as
//! the ones `docs/DECISIONS.md` and `docs/PROGRESS.md` use) belong in source
//! comments only. They mean nothing to a user, so they must never reach a log
//! line, a warning, an error, `--help`, a report or a user-facing document.
//!
//! Two checks keep them out: every string literal in the crate's source is
//! read outside comments, and the binary is run with every recovery method on
//! so its terminal output and all three report formats can be searched.

mod common;

use common::{fat32_interleaved, jpeg_with_cluster_split, mixed_raw_image};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Cluster size of the fragmented fixture.
const CLUSTER: usize = 4096;

/// Prefixes of the internal identifier families.
const FAMILIES: &[&str] = &["A", "B", "C", "D", "F", "H", "N", "R", "LZ"];

/// The first internal identifier in `text`, or a `§` section mark, which in
/// program output can only point into the development records.
fn internal_id(text: &str) -> Option<String> {
    match text.find('§') {
        Some(at) => Some(text[at..].chars().take(8).collect()),
        None => record_id(text),
    }
}

/// The first record identifier in `text`: a family prefix, a hyphen and one
/// to three digits, standing alone as a word. `SHA-256` or `UTF-8` are not
/// families, so they pass.
fn record_id(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for (start, _) in text.char_indices() {
        if start > 0 && is_word(bytes[start - 1]) {
            continue;
        }
        for family in FAMILIES {
            let rest = &bytes[start..];
            if !rest.starts_with(family.as_bytes()) || rest.get(family.len()) != Some(&b'-') {
                continue;
            }
            let digits = rest[family.len() + 1..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            let after = rest.get(family.len() + 1 + digits).copied();
            if (1..=3).contains(&digits) && !after.is_some_and(is_word) {
                return Some(text[start..start + family.len() + 1 + digits].to_string());
            }
        }
    }
    None
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[test]
fn the_pattern_finds_internal_ids_only() {
    for hit in ["B-06 stopped", "(D-155)", "see H-28/H-29", "LZ-16.", "§4"] {
        assert!(internal_id(hit).is_some(), "{hit}");
    }
    for miss in [
        "SHA-256", "UTF-8", "CRC-32", "CASE-7", "E01", "x-1", "ADB-06", "D-1000",
    ] {
        assert_eq!(internal_id(miss), None, "{miss}");
    }
}

/// The string literals of a Rust source file, with their line numbers, read
/// outside line, doc and block comments.
fn string_literals(src: &str) -> Vec<(usize, String)> {
    let b = src.as_bytes();
    let (mut i, mut line, mut out) = (0, 1, Vec::new());
    let prev_is_word = |i: usize| i > 0 && is_word(b[i - 1]);
    while i < b.len() {
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            let mut depth = 0;
            loop {
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    line += usize::from(b[i] == b'\n');
                    i += 1;
                }
            }
        } else if !prev_is_word(i) && raw_string_start(&b[i..]).is_some() {
            let (prefix, hashes) = raw_string_start(&b[i..]).unwrap();
            let start = i + prefix;
            let mut close = vec![b'"'];
            close.extend(std::iter::repeat_n(b'#', hashes));
            let len = b[start..]
                .windows(close.len())
                .position(|w| w == close.as_slice())
                .expect("unterminated raw string");
            let text = &src[start..start + len];
            out.push((line, text.to_string()));
            line += text.matches('\n').count();
            i = start + len + close.len();
        } else if b[i] == b'"' || (b[i] == b'b' && b.get(i + 1) == Some(&b'"') && !prev_is_word(i))
        {
            i += if b[i] == b'b' { 2 } else { 1 };
            let (start, first_line) = (i, line);
            while b[i] != b'"' {
                if b[i] == b'\\' {
                    line += usize::from(b[i + 1] == b'\n');
                    i += 2;
                } else {
                    line += usize::from(b[i] == b'\n');
                    i += 1;
                }
            }
            out.push((first_line, src[start..i].to_string()));
            i += 1;
        } else if b[i] == b'\'' {
            // A char literal ('"', '\'', '\u{..}') or a lifetime.
            let end = match (b.get(i + 1), b.get(i + 2)) {
                (Some(b'\\'), _) => b[i + 2..]
                    .iter()
                    .position(|&c| c == b'\'')
                    .map(|p| i + 3 + p),
                (Some(_), _) => {
                    let width = src[i + 1..].chars().next().map_or(1, char::len_utf8);
                    (b.get(i + 1 + width) == Some(&b'\'')).then_some(i + 2 + width)
                }
                _ => None,
            };
            i = end.unwrap_or(i + 1);
        } else {
            line += usize::from(b[i] == b'\n');
            i += 1;
        }
    }
    out
}

/// `r"`, `r#"`, `br##"` and so on: the length of the opening and its `#` count.
fn raw_string_start(b: &[u8]) -> Option<(usize, usize)> {
    let r = usize::from(b.first() == Some(&b'b'));
    if b.get(r) != Some(&b'r') {
        return None;
    }
    let hashes = b[r + 1..].iter().take_while(|&&c| c == b'#').count();
    (b.get(r + 1 + hashes) == Some(&b'"')).then_some((r + 2 + hashes, hashes))
}

#[test]
fn the_lexer_skips_comments_and_reads_literals() {
    let src = "// \"B-01\"\n/* \"B-02\" /* \"B-03\" */ */\nlet a = \"one\";\nlet c = '\"';\n\
               let b = r#\"two \"x\"\"#; let d = b\"three\"; fn f<'a>(x: &'a str) {}\n";
    let found: Vec<String> = string_literals(src).into_iter().map(|(_, s)| s).collect();
    assert_eq!(found, ["one", "two \"x\"", "three"]);
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn source_strings_carry_no_internal_ids() {
    let root = root();
    let mut files = vec![root.join("build.rs")];
    rust_files(&root.join("src"), &mut files);
    rust_files(&root.join("crates"), &mut files);
    let mut hits = Vec::new();
    for file in &files {
        let src = fs::read_to_string(file).unwrap();
        for (line, text) in string_literals(&src) {
            if let Some(id) = internal_id(&text) {
                let rel = file.strip_prefix(&root).unwrap().display();
                hits.push(format!("{rel}:{line}: {id} in {text:?}"));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "internal ids belong in comments only; reword these strings:\n{}",
        hits.join("\n")
    );
}

/// The documents written for people who use Lazare, as opposed to the
/// development records (`DECISIONS.md`, `PROGRESS.md` and the like) that
/// define the ids.
const USER_DOCS: &[&str] = &[
    "README.md",
    "CHANGELOG.md",
    "SECURITY.md",
    "docs/README.md",
    "docs/QUICKSTART.md",
    "docs/INSTALL.md",
    "docs/USAGE.md",
    "docs/FAQ.md",
    "docs/HOW_IT_WORKS.md",
    "docs/LIMITATIONS.md",
    "docs/REPORTS.md",
    "docs/REPORT.md",
    "docs/report.schema.json",
    "docs/examples/lazare.toml",
    // D-574: the user reference and how-to pages the documentation map links.
    "docs/UI.md",
    "docs/DEPENDENCIES.md",
    "docs/BENCHMARK.md",
    "docs/CFREDS.md",
];

/// D-574: the documents for contributors and auditors, which may cite
/// decision and finding numbers: the records that define them, the
/// development rules that point to them, and the frozen evidence and
/// measurement logs that name the finding each run answered.
const DEVELOPER_DOCS: &[&str] = &[
    "CONTRIBUTING.md",
    "docs/ARCHITECTURE.md",
    "docs/BENCHMARK_PROTOCOL.md",
    "docs/DECISIONS.md",
    "docs/PERFORMANCE.md",
    "docs/PROGRESS.md",
    "docs/REVIEW_RESPONSE.md",
    "docs/STYLE.md",
    "docs/VALIDATION.md",
];

/// D-678: the Markdown documents at the root and in `docs/` that the
/// repository holds. In a git checkout that is git's file list, so a
/// transient file such as a working review left at the root does not fail
/// the check; outside one (a source package, git missing) it is the
/// directory listing.
///
/// D-784: whether `root` is a checkout is decided by its `.git` entry, not by
/// whether git listed anything: git failing in a checkout is an error of the
/// test, not a reason to check another set of files, and a checkout that
/// tracks no document lists none.
fn markdown_documents(root: &Path) -> Vec<String> {
    let in_scope = |name: &str| {
        let Some(stem) = name.strip_suffix(".md") else {
            return false;
        };
        let stem = stem.strip_prefix("docs/").unwrap_or(stem);
        !stem.is_empty() && !stem.contains('/')
    };
    let checkout = root.join(".git").exists();
    let tracked = if checkout {
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "-z", "--", "*.md"])
            .output()
            .ok()
            .map(|out| {
                assert!(
                    out.status.success(),
                    "git ls-files failed in the checkout {}: {}",
                    root.display(),
                    String::from_utf8_lossy(&out.stderr)
                );
                String::from_utf8_lossy(&out.stdout)
                    .split('\0')
                    .filter(|name| in_scope(name) && root.join(name).is_file())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
    } else {
        None
    };
    let mut found = tracked.unwrap_or_else(|| {
        let mut listed = Vec::new();
        for dir in ["", "docs"] {
            let Ok(entries) = fs::read_dir(root.join(dir)) else {
                continue;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_file() && path.extension().is_some_and(|e| e == "md") {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    listed.push(if dir.is_empty() {
                        name
                    } else {
                        format!("{dir}/{name}")
                    });
                }
            }
        }
        listed
    });
    found.sort();
    found
}

/// D-574: every Markdown document at the root and in `docs/` is in exactly
/// one of the two lists, so a new page is never left out of the check.
#[test]
fn d574_every_document_is_a_user_or_developer_document() {
    let found = markdown_documents(&root());
    // D-784: an empty list would check nothing.
    assert!(found.iter().any(|doc| doc == "README.md"), "{found:?}");
    let mut problems = Vec::new();
    for doc in &found {
        let user = USER_DOCS.contains(&doc.as_str());
        let developer = DEVELOPER_DOCS.contains(&doc.as_str());
        if user == developer {
            problems.push(format!(
                "{doc}: list it in exactly one of USER_DOCS and DEVELOPER_DOCS"
            ));
        }
    }
    for doc in USER_DOCS.iter().chain(DEVELOPER_DOCS) {
        assert!(root().join(doc).is_file(), "{doc} is listed but missing");
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// D-678: an untracked Markdown file at the root is not a repository
/// document; outside a git checkout every file is.
#[test]
fn d678_document_list_follows_git_and_falls_back_to_the_directory() {
    let git_works = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    let dir = std::env::temp_dir().join(format!("lazare-d678-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("docs/deep")).unwrap();
    for name in [
        "A.md",
        "review.md",
        "docs/B.md",
        "docs/deep/C.md",
        "notes.txt",
    ] {
        fs::write(dir.join(name), "x").unwrap();
    }
    // Not a checkout yet: the directory listing.
    assert_eq!(
        markdown_documents(&dir),
        ["A.md", "docs/B.md", "review.md"],
        "outside git"
    );
    if git_works {
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        // D-784: a checkout that tracks nothing yet lists nothing; it does not
        // fall back to the directory.
        assert!(markdown_documents(&dir).is_empty(), "empty checkout");
        git(&["add", "A.md", "docs/B.md", "docs/deep/C.md"]);
        assert_eq!(markdown_documents(&dir), ["A.md", "docs/B.md"], "in git");
    }
    // D-784: git failing in a checkout (here a broken `.git`) is an error,
    // not the directory listing.
    let _ = fs::remove_dir_all(dir.join(".git"));
    fs::write(dir.join(".git"), "gitdir: /nonexistent/lazare-d784\n").unwrap();
    if git_works {
        let listed = std::panic::catch_unwind(|| markdown_documents(&dir));
        assert!(listed.is_err(), "a failing git was taken for an empty list");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn user_documents_carry_no_internal_ids() {
    let mut hits = Vec::new();
    for doc in USER_DOCS {
        let text = fs::read_to_string(root().join(doc)).unwrap();
        for (n, line) in text.lines().enumerate() {
            // A document may point to a section of another with `§`.
            if let Some(id) = record_id(line) {
                hits.push(format!("{doc}:{}: {id}", n + 1));
            }
        }
    }
    assert!(hits.is_empty(), "{}", hits.join("\n"));
}

/// Runs the binary and returns its stdout and stderr together.
fn run(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(args)
        .env_remove("NO_COLOR")
        .output()
        .unwrap();
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    text
}

fn assert_clean(what: &str, text: &str) {
    if let Some(id) = internal_id(text) {
        panic!("{what} shows the internal id {id}:\n{text}");
    }
}

/// One scan with the recovery `methods` on, verbose, with the three reports
/// and a log file.
fn scan_everything(dir: &Path, name: &str, image: &[u8], methods: &str, extra: &[&str]) {
    let image_path = dir.join(format!("{name}.img"));
    fs::write(&image_path, image).unwrap();
    let path = |suffix: &str| dir.join(format!("{name}{suffix}"));
    let reports = [".json", ".csv", ".html", ".log"].map(path);
    let out_dir = path("-out");
    let mut args: Vec<&str> = vec!["--color", "never", "scan", image_path.to_str().unwrap()];
    args.extend(["-o", out_dir.to_str().unwrap(), "-vv", "--min-size", "1"]);
    args.extend(["--recover", methods]);
    for (flag, report) in [
        "--json-report",
        "--csv-report",
        "--html-report",
        "--log-file",
    ]
    .into_iter()
    .zip(&reports)
    {
        args.extend([flag, report.to_str().unwrap()]);
    }
    args.extend_from_slice(extra);
    let terminal = run(&args);
    assert_clean(&format!("{name}: the terminal output"), &terminal);
    for report in &reports {
        let text = fs::read_to_string(report)
            .unwrap_or_else(|e| panic!("{name}: no {}: {e}\n{terminal}", report.display()));
        assert_clean(&format!("{name}: {}", report.display()), &text);
    }
}

#[test]
fn scan_output_and_reports_carry_no_internal_ids() {
    let dir = tempfile::tempdir().unwrap();
    let file = jpeg_with_cluster_split(CLUSTER);
    let fragmented = fat32_interleaved(&file, &file, CLUSTER);
    // Joins, notes and the per-method summaries.
    let every = "metadata,fragments,images,index";
    scan_everything(dir.path(), "fragmented", &fragmented, every, &[]);
    // The fragment work limit warning.
    scan_everything(
        dir.path(),
        "limited",
        &fragmented,
        every,
        &["--fragment-max-candidates", "1", "--threads", "1"],
    );
    // No volume: the methods that need one say so.
    scan_everything(
        dir.path(),
        "raw",
        &mixed_raw_image(),
        "fragments,images,index",
        &["--mode", "raw"],
    );
}

#[test]
fn help_info_and_errors_carry_no_internal_ids() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("fragmented.img");
    let file = jpeg_with_cluster_split(CLUSTER);
    fs::write(&image, fat32_interleaved(&file, &file, CLUSTER)).unwrap();
    let image = image.to_str().unwrap();
    let config = dir.path().join("bad.toml");
    fs::write(&config, "[scan]\nno_such_option = 1\n").unwrap();
    let config = config.to_str().unwrap();
    let out = dir.path().join("out");
    let out = out.to_str().unwrap();
    let runs: &[&[&str]] = &[
        &["--help"],
        &["scan", "--help"],
        &["info", "--help"],
        &["image", "--help"],
        &["signatures", "--help"],
        &["signatures"],
        &["--version"],
        &["info", image],
        &["scan", image, "-o", out, "--config", config],
        &["scan", image, "-o", out, "--fragment-max-gap", "0"],
        &["scan", image, "-o", out, "--recover", "nonsense"],
        // An old option name prints a notice that names the new one.
        &[
            "scan",
            image,
            "-o",
            out,
            "--fragment-recovery",
            "--min-size",
            "1",
        ],
    ];
    for args in runs {
        assert_clean(&args.join(" "), &run(args));
    }
}
