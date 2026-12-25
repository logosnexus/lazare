//! H-38: output durability policy, one-pass reads and deterministic writes.
//!
//! The default is `--sync batch` after §9 Q14. Every durability setting must
//! produce the same output set and bytes, the scan must read the image once,
//! and an interrupted write stage must leave no temporary file behind.

mod common;

use common::{scan_options, MemSource, JPEG_1X1};
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanOptions, SyncMode};
use lazare::signatures::FileType;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

/// A raw image with `count` complete JPEGs at a fixed spacing.
fn jpeg_grid(count: usize, spacing: usize) -> Vec<u8> {
    let mut image = vec![0u8; count * spacing + JPEG_1X1.len() + 4096];
    for index in 0..count {
        let at = index * spacing;
        image[at..at + JPEG_1X1.len()].copy_from_slice(JPEG_1X1);
    }
    image
}

fn raw_jpeg_options(sync: SyncMode) -> ScanOptions {
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.sync = sync;
    opts.threads = 1;
    opts.manifest = true;
    opts
}

fn run_in_dir(
    image: Vec<u8>,
    opts: &ScanOptions,
    dir: TempDir,
    name: &str,
) -> (TempDir, lazare::scan::ScanReport) {
    let src = MemSource::new(image);
    let ctx = ScanContext {
        argv: vec![name.to_string()],
        ..Default::default()
    };
    let regions = Arc::new(std::sync::Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &src,
        image: name,
        image_identity: None,
        image_len: src.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let report = run_scan(&input, opts, &ctx).unwrap();
    (dir, report)
}

fn run(image: Vec<u8>, opts: &ScanOptions, name: &str) -> (TempDir, lazare::scan::ScanReport) {
    run_in_dir(image, opts, tempfile::tempdir().unwrap(), name)
}

fn collect_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    out
}

fn assert_no_temps(files: &BTreeMap<String, Vec<u8>>) {
    let temps: Vec<&String> = files.keys().filter(|p| p.contains(".tmp")).collect();
    assert!(temps.is_empty(), "temporary files left behind: {temps:?}");
}

/// The output files, their bytes and the manifest must not depend on how the
/// writes are flushed.
#[test]
fn sync_modes_write_identical_outputs_and_manifest() {
    let image = jpeg_grid(300, 4096);
    let mut reference: Option<(serde_json::Value, BTreeMap<String, Vec<u8>>)> = None;
    for mode in [SyncMode::Each, SyncMode::Batch, SyncMode::None] {
        let (dir, report) = run(image.clone(), &raw_jpeg_options(mode), "sync.img");
        assert_eq!(report.files.len(), 300, "{mode:?}: {:#?}", report.files);
        let files = collect_files(dir.path());
        assert_no_temps(&files);
        let manifest = files
            .get("SHA256SUMS")
            .unwrap_or_else(|| panic!("{mode:?}: no SHA256SUMS"));
        assert_eq!(
            manifest.iter().filter(|b| **b == b'\n').count(),
            600,
            "{mode:?}: manifest must carry 300 comment + 300 digest lines"
        );
        let rows = serde_json::to_value(&report.files).unwrap();
        match &reference {
            None => reference = Some((rows, files)),
            Some((want_rows, want_files)) => {
                assert_eq!(&rows, want_rows, "{mode:?}: report rows differ");
                assert_eq!(&files, want_files, "{mode:?}: output bytes differ");
            }
        }
    }
}

/// D-804: more files than one batch holds, on every platform.
#[test]
fn d804_several_batches_write_what_unflushed_output_does() {
    let image = jpeg_grid(1_100, 1024);
    let (batch_dir, batch) = run(image.clone(), &raw_jpeg_options(SyncMode::Batch), "a.img");
    let (none_dir, none) = run(image, &raw_jpeg_options(SyncMode::None), "a.img");
    assert_eq!(batch.files.len(), 1_100);
    assert_eq!(
        serde_json::to_value(&batch.files).unwrap(),
        serde_json::to_value(&none.files).unwrap()
    );
    let written = collect_files(batch_dir.path());
    assert_no_temps(&written);
    assert_eq!(written, collect_files(none_dir.path()));
}

/// `--threads` must not change the selected candidates or the written bytes.
#[test]
fn thread_counts_produce_identical_outputs() {
    let image = jpeg_grid(64, 8192);
    let mut reference: Option<(serde_json::Value, BTreeMap<String, Vec<u8>>)> = None;
    for threads in [1usize, 2, 8] {
        let mut opts = raw_jpeg_options(SyncMode::Each);
        opts.threads = threads;
        let (dir, report) = run(image.clone(), &opts, "threads.img");
        assert_eq!(report.files.len(), 64, "threads={threads}");
        let files = collect_files(dir.path());
        assert_no_temps(&files);
        let rows = serde_json::to_value(&report.files).unwrap();
        match &reference {
            None => reference = Some((rows, files)),
            Some((want_rows, want_files)) => {
                assert_eq!(&rows, want_rows, "threads={threads}: report rows differ");
                assert_eq!(&files, want_files, "threads={threads}: output bytes differ");
            }
        }
    }
}

/// H-38/Q14: `--max-output` must select the same files in every durability
/// mode. Batch staging must not overshoot the limit before the warning is
/// raised just because `written` is only updated at a batch flush.
#[test]
fn output_limit_is_independent_of_sync_mode() {
    let image = jpeg_grid(20, 4096);
    let probe_opts = raw_jpeg_options(SyncMode::Each);
    let (_probe_dir, probe) = run(image.clone(), &probe_opts, "limit-probe.img");
    assert!(
        probe.files.len() >= 4,
        "fixture too small: {}",
        probe.files.len()
    );
    let limit = probe.files[0].carved_size * 3;
    let mut reference: Option<(serde_json::Value, BTreeMap<String, Vec<u8>>)> = None;
    for mode in [SyncMode::Each, SyncMode::Batch, SyncMode::None] {
        let mut opts = raw_jpeg_options(mode);
        opts.max_output = limit;
        let (dir, report) = run(image.clone(), &opts, "limit.img");
        assert_eq!(report.files.len(), 3, "{mode:?}: selected files changed");
        assert_eq!(report.stats.bytes_written, limit, "{mode:?}: bytes written");
        assert!(
            report.warnings.iter().any(|w| w.code == "OUTPUT_LIMIT"),
            "{mode:?}: missing OUTPUT_LIMIT: {:?}",
            report.warnings
        );
        let files = collect_files(dir.path());
        assert_no_temps(&files);
        let rows = serde_json::to_value(&report.files).unwrap();
        match &reference {
            None => reference = Some((rows, files)),
            Some((want_rows, want_files)) => {
                assert_eq!(&rows, want_rows, "{mode:?}: report rows differ");
                assert_eq!(&files, want_files, "{mode:?}: output bytes differ");
            }
        }
    }
}

/// H-38: a scan must read the image once, not once to count and once to scan.
/// This is deliberately sparse on disk so the 256 MiB case stays cheap.
#[cfg(unix)]
mod read_budget {
    use super::*;
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    const IMAGE_LEN: u64 = 256 * 1024 * 1024;

    struct CountingFile {
        file: fs::File,
        bytes: AtomicU64,
    }

    impl CountingFile {
        fn open(path: &Path) -> Self {
            Self {
                file: fs::File::open(path).unwrap(),
                bytes: AtomicU64::new(0),
            }
        }

        fn bytes_read(&self) -> u64 {
            self.bytes.load(Ordering::Relaxed)
        }
    }

    impl ImageSource for CountingFile {
        fn len(&self) -> u64 {
            IMAGE_LEN
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.file.read_at(buf, offset)?;
            self.bytes.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }

    fn sparse_image(dir: &Path) -> PathBuf {
        let path = dir.join("sparse.img");
        let file = fs::File::create(&path).unwrap();
        file.set_len(IMAGE_LEN).unwrap();
        for offset in [4096u64, 65 * 1024 * 1024, 130 * 1024 * 1024] {
            file.write_at(JPEG_1X1, offset).unwrap();
        }
        path
    }

    fn run_counted(path: &Path, max_candidates: u64) -> (u64, usize) {
        let src = CountingFile::open(path);
        let dir = tempfile::tempdir().unwrap();
        let ctx = ScanContext {
            argv: vec!["read-budget".to_string()],
            ..Default::default()
        };
        let regions = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
        opts.min_size = 1;
        opts.threads = 1;
        opts.chunk_size = 4 * 1024 * 1024;
        opts.max_candidates = max_candidates;
        let input = ScanInput {
            source: &src,
            image: "sparse.img",
            image_identity: None,
            image_len: IMAGE_LEN,
            volumes: &[],
            extra_extents: &[],
            out_dir: dir.path(),
            unreadable_regions: &regions,
            skip_unreadable: false,
            interrupt: None,
        };
        let report = run_scan(&input, &opts, &ctx).unwrap();
        (src.bytes_read(), report.files.len())
    }

    #[test]
    fn one_pass_reads_at_most_one_point_one_times_the_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = sparse_image(dir.path());
        for (max_candidates, expected_files) in [(0u64, 3usize), (1, 1)] {
            let (read, files) = run_counted(&path, max_candidates);
            assert_eq!(files, expected_files, "max_candidates={max_candidates}");
            assert!(
                read <= IMAGE_LEN + IMAGE_LEN / 10,
                "max_candidates={max_candidates}: read {read} bytes for a {IMAGE_LEN}-byte image"
            );
        }
    }
}

#[cfg(unix)]
mod interrupted {
    use super::*;
    use std::process::{Command, Stdio};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    fn signal(pid: u32, name: &str) {
        let status = Command::new("kill")
            .args(["-s", name, &pid.to_string()])
            .status()
            .unwrap_or_else(|e| panic!("cannot run kill -s {name}: {e}"));
        assert!(status.success(), "kill -s {name} {pid} failed");
    }

    /// A SIGINT during the serial write stage must finish the current file,
    /// rename it atomically and leave no `.tmp` file behind (H-28/H-38).
    #[test]
    fn sigint_mid_write_leaves_no_temp_files() {
        // Writes go to the real workspace file system (not /tmp) so the
        // per-file fsync window is wide enough to land mid-stage.
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/h38-tmp");
        fs::create_dir_all(&base).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("sigint-")
            .tempdir_in(&base)
            .unwrap();
        let image = dir.path().join("many.img");
        let file = fs::File::create(&image).unwrap();
        let spacing = 32 * 1024u64;
        let count = 3000u64;
        file.set_len(count * spacing + JPEG_1X1.len() as u64 + 4096)
            .unwrap();
        {
            use std::os::unix::fs::FileExt;
            for index in 0..count {
                file.write_at(JPEG_1X1, index * spacing).unwrap();
            }
        }
        drop(file);
        let out = dir.path().join("out");
        let report_path = dir.path().join("report.json");
        let mut child = Command::new(env!("CARGO_BIN_EXE_lazare"))
            .args([
                "scan",
                image.to_str().unwrap(),
                "-o",
                out.to_str().unwrap(),
                "--mode",
                "raw",
                "--no-fs",
                "--types",
                "jpeg",
                "--threads",
                "1",
                "--quiet",
                "--json-report",
                report_path.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn lazare");

        let deadline = Instant::now() + Duration::from_secs(120);
        let mut saw_output = false;
        loop {
            if let Ok(entries) = fs::read_dir(&out) {
                saw_output = entries.flatten().any(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    !name.contains(".tmp")
                });
            }
            if saw_output || child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("lazare produced no output before the deadline");
            }
            sleep(Duration::from_millis(2));
        }
        assert!(saw_output, "lazare exited before writing any output");
        if child.try_wait().unwrap().is_none() {
            signal(child.id(), "INT");
        }
        let status = child.wait().unwrap();
        assert_eq!(
            status.code(),
            Some(4),
            "SIGINT must end with the interrupted exit code"
        );

        let out_files = collect_files(&out);
        assert_no_temps(&out_files);
        assert!(!out_files.is_empty(), "no output was published");
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(report["interrupted"], true, "report: {report}");
        assert!(
            report["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning["code"] == "INTERRUPTED"),
            "report: {report}"
        );
    }
}

#[cfg(target_os = "linux")]
mod strace_order {
    use super::*;
    use std::process::{Command, Stdio};

    fn strace_available() -> bool {
        Command::new("strace")
            .arg("-V")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn record(dir: &Path, sync: SyncMode) -> (String, usize, std::path::PathBuf) {
        let image = dir.join("image.img");
        fs::write(&image, jpeg_grid(6, 8192)).unwrap();
        let out = dir.join(format!("out-{sync:?}"));
        let log = dir.join(format!("trace-{sync:?}.log"));
        let output = Command::new("strace")
            .args([
                "-f",
                "-qq",
                "-o",
                log.to_str().unwrap(),
                "-e",
                "trace=openat,fsync,syncfs,rename",
                env!("CARGO_BIN_EXE_lazare"),
                "scan",
                image.to_str().unwrap(),
                "-o",
                out.to_str().unwrap(),
                "--mode",
                "raw",
                "--no-fs",
                "--types",
                "jpeg",
                "--threads",
                "1",
                "--quiet",
                "--manifest",
                "--sync",
                match sync {
                    SyncMode::Each => "each",
                    SyncMode::Batch => "batch",
                    SyncMode::None => "none",
                },
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{sync:?}: scan failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        (fs::read_to_string(&log).unwrap(), 6, out)
    }

    /// Every data `rename` must follow the durability point of its file: an
    /// `fsync` in `each` mode or one `syncfs` per batch in `batch` mode. The
    /// directory must be flushed after the renames, and `none` must issue no
    /// data flush at all (H-38, H-56/Q22).
    #[test]
    fn data_flush_precedes_rename() {
        if !strace_available() {
            eprintln!("strace not available; skipping the ordering check");
            return;
        }
        for mode in [SyncMode::Each, SyncMode::Batch, SyncMode::None] {
            let dir = tempfile::tempdir().unwrap();
            let (log, outputs, out) = record(dir.path(), mode);
            // File descriptors are process-wide, so the fd→path map ignores
            // the tracer's thread id: batch data flushes run on rayon workers
            // while the openat happened on the writer thread.
            let mut open: BTreeMap<i32, String> = BTreeMap::new();
            let mut flushed: std::collections::HashSet<String> = Default::default();
            let mut renames = 0usize;
            let mut flushes = 0usize;
            let mut syncfs_count = 0usize;
            let mut first_syncfs_line: Option<usize> = None;
            let mut last_rename_line = 0usize;
            let mut dir_flush_after_rename = false;
            for (line_no, line) in log.lines().enumerate() {
                let Some((_pid, rest)) = line.trim_start().split_once(' ') else {
                    continue;
                };
                if _pid.parse::<u32>().is_err() {
                    continue;
                }
                let rest = rest.trim_start();
                if let Some(args) = rest.strip_prefix("openat(") {
                    let Some(first_quote) = args.find('"') else {
                        continue;
                    };
                    let Some(second_quote) = args[first_quote + 1..].find('"') else {
                        continue;
                    };
                    let path = &args[first_quote + 1..first_quote + 1 + second_quote];
                    if let Some(fd) = rest.rsplit_once("= ").and_then(|(_, fd)| fd.parse().ok()) {
                        open.insert(fd, path.to_string());
                    }
                } else if let Some(args) = rest.strip_prefix("syncfs(") {
                    let fd = args.split(')').next().unwrap_or_default();
                    if let Ok(fd) = fd.parse::<i32>() {
                        let path = open.get(&fd).cloned().unwrap_or_default();
                        assert_eq!(
                            path,
                            out.to_str().unwrap(),
                            "{mode:?}: syncfs on an unexpected descriptor: {line}"
                        );
                        syncfs_count += 1;
                        first_syncfs_line.get_or_insert(line_no);
                    }
                } else if let Some(args) = rest.strip_prefix("fsync(") {
                    let fd = args.split(')').next().unwrap_or_default();
                    if let Ok(fd) = fd.parse::<i32>() {
                        if let Some(path) = open.get(&fd) {
                            if path == out.to_str().unwrap() && line_no > last_rename_line {
                                dir_flush_after_rename = true;
                            }
                            flushed.insert(path.clone());
                        }
                        flushes += 1;
                    }
                } else if let Some(args) = rest.strip_prefix("rename(") {
                    let source = args
                        .strip_prefix('"')
                        .and_then(|args| args.split('"').next())
                        .unwrap_or_default()
                        .to_string();
                    let destination = args
                        .find("\", \"")
                        .and_then(|at| args.get(at + 4..))
                        .and_then(|args| args.split('"').next())
                        .unwrap_or_default()
                        .to_string();
                    let manifest = destination.ends_with("SHA256SUMS");
                    match mode {
                        SyncMode::Each => assert!(
                            flushed.remove(&source),
                            "{mode:?}: rename before fsync: {line}"
                        ),
                        SyncMode::Batch if manifest => assert!(
                            flushed.remove(&source),
                            "{mode:?}: manifest rename before fsync: {line}"
                        ),
                        SyncMode::Batch => assert!(
                            first_syncfs_line.is_some_and(|first| first < line_no),
                            "{mode:?}: data rename before syncfs: {line}"
                        ),
                        SyncMode::None => {}
                    }
                    renames += 1;
                    last_rename_line = line_no;
                }
            }
            assert_eq!(renames, outputs + 1, "{mode:?}: missing renames");
            match mode {
                SyncMode::Each => {
                    assert!(flushes > outputs, "{mode:?}: missing data fsyncs");
                    assert_eq!(syncfs_count, 0, "each must not call syncfs");
                }
                SyncMode::Batch => {
                    assert!(syncfs_count >= 1, "batch must call syncfs");
                    assert!(
                        dir_flush_after_rename,
                        "batch must flush the directory after the renames"
                    );
                }
                SyncMode::None => {
                    assert_eq!(flushes, 0, "none must not fsync");
                    assert_eq!(syncfs_count, 0, "none must not syncfs");
                }
            }
        }
    }

    /// D-804: one `syncfs` costs nearly the same for 64 small files as for a
    /// thousand, so a run with many of them must not pay it every 64 files.
    #[cfg(target_os = "linux")]
    #[test]
    fn d804_small_files_share_one_flush() {
        if !strace_available() {
            eprintln!("strace not available; skipping the flush count");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("image.img");
        fs::write(&image, jpeg_grid(300, 1024)).unwrap();
        let log = dir.path().join("trace.log");
        let status = Command::new("strace")
            .args(["-f", "-qq", "-e", "trace=syncfs", "-o"])
            .arg(&log)
            .arg(env!("CARGO_BIN_EXE_lazare"))
            .arg("scan")
            .arg(&image)
            .arg("-o")
            .arg(dir.path().join("out"))
            .args(["--mode", "raw", "--no-fs", "--types", "jpeg", "--quiet"])
            .status()
            .unwrap();
        assert!(status.success(), "{status:?}");
        assert_eq!(collect_files(&dir.path().join("out")).len(), 300);
        let log = fs::read_to_string(&log).unwrap();
        assert_eq!(log.matches("syncfs(").count(), 1, "{log}");
    }

    /// D-144 (LZ-15): the JSON, CSV and HTML reports follow `--sync` like the
    /// carved files: under `each` and `batch` each report is flushed before
    /// its rename and its directory after; under `none` neither happens.
    #[test]
    fn reports_follow_the_sync_policy() {
        if !strace_available() {
            eprintln!("strace not available; skipping the report flush check");
            return;
        }
        for mode in [SyncMode::Each, SyncMode::Batch, SyncMode::None] {
            let dir = tempfile::tempdir().unwrap();
            let image = dir.path().join("image.img");
            fs::write(&image, jpeg_grid(2, 8192)).unwrap();
            let reports = dir.path().join("reports");
            fs::create_dir(&reports).unwrap();
            let log = dir.path().join("trace.log");
            let names = ["report.json", "report.csv", "report.html"];
            let paths: Vec<String> = names
                .iter()
                .map(|name| reports.join(name).to_str().unwrap().to_string())
                .collect();
            let output = Command::new("strace")
                .args(["-f", "-qq", "-o", log.to_str().unwrap()])
                .args(["-e", "trace=openat,fsync,rename"])
                .arg(env!("CARGO_BIN_EXE_lazare"))
                .args(["scan", image.to_str().unwrap(), "-o"])
                .arg(dir.path().join("out"))
                .args(["--mode", "raw", "--no-fs", "--types", "jpeg", "--quiet"])
                .args(["--json-report", &paths[0], "--csv-report", &paths[1]])
                .args(["--html-report", &paths[2], "--sync"])
                .arg(match mode {
                    SyncMode::Each => "each",
                    SyncMode::Batch => "batch",
                    SyncMode::None => "none",
                })
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{mode:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let log = fs::read_to_string(&log).unwrap();
            let reports_dir = reports.to_str().unwrap().to_string();
            let mut open: BTreeMap<i32, String> = BTreeMap::new();
            let mut flushed: std::collections::HashSet<String> = Default::default();
            let mut renamed: Vec<String> = Vec::new();
            let mut dir_flushed_after: usize = 0;
            for line in log.lines() {
                let rest = line.trim_start().split_once(' ').map_or("", |(_, r)| r);
                let rest = rest.trim_start();
                if let Some(args) = rest.strip_prefix("openat(") {
                    let path = args.split('"').nth(1).unwrap_or_default();
                    if let Some(fd) = rest.rsplit_once("= ").and_then(|(_, fd)| fd.parse().ok()) {
                        open.insert(fd, path.to_string());
                    }
                } else if let Some(args) = rest.strip_prefix("fsync(") {
                    let fd = args.split(')').next().unwrap_or_default();
                    if let Some(path) = fd.parse::<i32>().ok().and_then(|fd| open.get(&fd)) {
                        if *path == reports_dir && !renamed.is_empty() {
                            dir_flushed_after = renamed.len();
                        }
                        flushed.insert(path.clone());
                    }
                } else if let Some(args) = rest.strip_prefix("rename(") {
                    let mut parts = args.split('"');
                    let source = parts.nth(1).unwrap_or_default().to_string();
                    let destination = parts.nth(1).unwrap_or_default().to_string();
                    if !paths.contains(&destination) {
                        continue;
                    }
                    let was_flushed = flushed.contains(&source);
                    if mode == SyncMode::None {
                        assert!(!was_flushed, "{mode:?}: report flushed: {line}");
                    } else {
                        assert!(was_flushed, "{mode:?}: report renamed before fsync: {line}");
                    }
                    renamed.push(destination);
                }
            }
            assert_eq!(renamed.len(), 3, "{mode:?}: reports renamed: {renamed:?}");
            if mode == SyncMode::None {
                assert!(
                    !flushed.contains(&reports_dir),
                    "none flushed the report dir"
                );
            } else {
                assert_eq!(
                    dir_flushed_after, 3,
                    "{mode:?}: report dir not flushed last"
                );
            }
        }
    }
}

/// D-804: a batch may hold more files than a process may keep open (1,024 by
/// default on many systems), so a staged file is closed at once.
#[cfg(target_os = "linux")]
#[test]
fn d804_a_batch_does_not_keep_its_files_open() {
    use std::process::Command;

    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("image.img");
    fs::write(&image, jpeg_grid(300, 1024)).unwrap();
    let output = Command::new("sh")
        .args(["-c", "ulimit -n 40 && exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_lazare"))
        .arg("scan")
        .arg(&image)
        .arg("-o")
        .arg(dir.path().join("out"))
        .args(["--mode", "raw", "--no-fs", "--types", "jpeg", "--quiet"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(collect_files(&dir.path().join("out")).len(), 300);
}

/// H-58: the historical temp name was `<final>.tmp<pid>-<seq>`, and
/// `File::create` follows a symlink planted there. The fix must open with
/// `create_new` and an unpredictable suffix: the victim stays untouched and
/// the published output is a regular file.
#[cfg(unix)]
#[test]
fn planted_symlink_at_temp_name_is_never_followed() {
    use std::os::unix::fs::symlink;

    let image = jpeg_grid(1, 4096);
    let mut probe_opts = raw_jpeg_options(SyncMode::None);
    probe_opts.manifest = false;
    let (probe_dir, probe) = run(image.clone(), &probe_opts, "symlink-probe.img");
    assert_eq!(probe.files.len(), 1, "fixture must carve one file");
    let rel = probe.files[0].path.clone();
    let mut probe_files = collect_files(probe_dir.path());
    let carved = probe_files
        .remove(&rel)
        .unwrap_or_else(|| panic!("probe output {rel} missing"));

    let out = tempfile::tempdir().unwrap();
    let victim_dir = tempfile::tempdir().unwrap();
    let victim = victim_dir.path().join("victim.txt");
    let precious: &[u8] = b"PRECIOUS EXAMINER NOTES\n";
    fs::write(&victim, precious).unwrap();

    let final_path = out.path().join(&rel);
    let extension = final_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin");
    let planted = final_path.with_extension(format!("{extension}.tmp{}-1", std::process::id()));
    symlink(&victim, &planted).unwrap();

    let mut opts = raw_jpeg_options(SyncMode::None);
    opts.manifest = false;
    opts.force = true;
    let (out, report) = run_in_dir(image, &opts, out, "symlink.img");
    assert_eq!(report.files.len(), 1);
    assert_eq!(
        fs::read(&victim).unwrap(),
        precious,
        "the planted symlink was followed"
    );
    let published = fs::symlink_metadata(&final_path).unwrap();
    assert!(
        published.file_type().is_file(),
        "the final output must be a regular file, not a symlink"
    );
    assert_eq!(fs::read(&final_path).unwrap(), carved);
    fs::remove_file(&planted).unwrap();
    let files = collect_files(out.path());
    assert_no_temps(&files);
}

/// H-58/Q23: a world-writable output directory is reported (any user can
/// plant names there) but the run still writes the evidence.
#[cfg(unix)]
#[test]
fn world_writable_output_directory_warns_but_runs() {
    use std::os::unix::fs::PermissionsExt;

    let out = tempfile::tempdir().unwrap();
    fs::set_permissions(out.path(), fs::Permissions::from_mode(0o777)).unwrap();
    let mut opts = raw_jpeg_options(SyncMode::None);
    opts.manifest = false;
    let (out, report) = run_in_dir(jpeg_grid(1, 4096), &opts, out, "insecure.img");
    assert_eq!(report.files.len(), 1);
    let warning = report
        .warnings
        .iter()
        .find(|w| w.code == "OUTPUT_DIR_INSECURE")
        .unwrap_or_else(|| panic!("missing OUTPUT_DIR_INSECURE: {:?}", report.warnings));
    assert!(
        !warning.incomplete(),
        "the insecure-directory warning must not change the exit code"
    );
    drop(out);
}

/// D-107 clause 5 (restored by D-121): a group-writable directory the caller
/// chose is reported too; another group member can plant names in it.
#[cfg(unix)]
#[test]
fn group_writable_output_directory_warns() {
    use std::os::unix::fs::PermissionsExt;

    let out = tempfile::tempdir().unwrap();
    fs::set_permissions(out.path(), fs::Permissions::from_mode(0o775)).unwrap();
    let mut opts = raw_jpeg_options(SyncMode::None);
    opts.manifest = false;
    let (out, report) = run_in_dir(jpeg_grid(1, 4096), &opts, out, "group.img");
    assert_eq!(report.files.len(), 1);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.code == "OUTPUT_DIR_INSECURE" && !w.incomplete()),
        "missing non-incomplete OUTPUT_DIR_INSECURE for 0775: {:?}",
        report.warnings
    );
    drop(out);
}

/// D-121/D-196: a directory lazare creates is `0700` at most whatever the umask, so
/// a default run under the user-private-group `umask 002` (Debian, Ubuntu,
/// Kali, Fedora) neither leaves group-writable directories nor warns about its
/// own. The umask is set by a shell around the child: it is process-global and
/// must not be changed inside the test process.
#[cfg(unix)]
mod created_output_directory {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// Returns the output directory and the parsed report of a CLI run under
    /// `umask <umask>` into a directory (and parent) that do not exist yet.
    fn scan_under_umask(umask: &str, root: &Path) -> (PathBuf, serde_json::Value) {
        let image = root.join("image.img");
        fs::write(&image, jpeg_grid(2, 4096)).unwrap();
        let out = root.join("new-parent").join("out");
        let report = root.join("report.json");
        let status = Command::new("sh")
            .arg("-c")
            .arg(format!("umask {umask} && exec \"$0\" \"$@\""))
            .arg(env!("CARGO_BIN_EXE_lazare"))
            .args([
                "scan",
                image.to_str().unwrap(),
                "-o",
                out.to_str().unwrap(),
                "--mode",
                "raw",
                "--no-fs",
                "--types",
                "jpeg",
                "--min-size",
                "1",
                "--threads",
                "1",
                "--sync",
                "none",
                "--quiet",
                "--json-report",
                report.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("spawn sh");
        assert!(
            matches!(status.code(), Some(0 | 3)),
            "lazare failed under umask {umask}: {status:?}"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        (out, report)
    }

    fn warning_codes(report: &serde_json::Value) -> Vec<String> {
        report["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["code"].as_str().map(str::to_owned))
            .collect()
    }

    #[test]
    fn umask_002_does_not_leave_group_writable_directories_or_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let (out, report) = scan_under_umask("002", dir.path());
        assert_eq!(mode_of(&out), 0o700, "the output directory");
        assert_eq!(
            mode_of(out.parent().unwrap()),
            0o700,
            "a parent created on the way"
        );
        assert!(
            !warning_codes(&report).contains(&"OUTPUT_DIR_INSECURE".to_string()),
            "the run warned about a directory it created itself: {report}"
        );
        assert!(!collect_files(&out).is_empty(), "no output was written");
        // D-196 (S4): carved files are owner-only too.
        let mut carved = 0;
        for entry in fs::read_dir(&out).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "jpg") {
                assert_eq!(mode_of(&path), 0o600, "{path:?}");
                carved += 1;
            }
        }
        assert!(carved > 0, "no carved file checked");
    }

    /// D-205: the JSON and HTML report directories are created owner-only
    /// too, like the output directory.
    #[test]
    fn report_directories_are_created_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let image = root.join("image.img");
        fs::write(&image, jpeg_grid(2, 4096)).unwrap();
        let out = root.join("out");
        let json = root.join("json-dir").join("report.json");
        let html = root.join("html-dir").join("report.html");
        let status = Command::new("sh")
            .arg("-c")
            .arg("umask 002 && exec \"$0\" \"$@\"")
            .arg(env!("CARGO_BIN_EXE_lazare"))
            .args([
                "scan",
                image.to_str().unwrap(),
                "-o",
                out.to_str().unwrap(),
                "--mode",
                "raw",
                "--no-fs",
                "--types",
                "jpeg",
                "--min-size",
                "1",
                "--quiet",
                "--json-report",
                json.to_str().unwrap(),
                "--html-report",
                html.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("spawn sh");
        assert!(matches!(status.code(), Some(0 | 3)), "{status:?}");
        assert!(json.exists() && html.exists());
        assert_eq!(
            mode_of(json.parent().unwrap()),
            0o700,
            "JSON report directory"
        );
        assert_eq!(
            mode_of(html.parent().unwrap()),
            0o700,
            "HTML report directory"
        );
    }

    #[test]
    fn a_stricter_umask_still_narrows_the_created_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (out, report) = scan_under_umask("077", dir.path());
        assert_eq!(mode_of(&out), 0o700, "umask 077 must still apply");
        assert!(!warning_codes(&report).contains(&"OUTPUT_DIR_INSECURE".to_string()));
    }
}

/// H-57: a write failure must not discard the index of files already
/// published. The seam fails the named output after the given byte count;
/// the report still lists exactly the files on disk, warns, and exits 3.
#[cfg(unix)]
mod write_failure {
    use super::*;
    use std::process::{Command, Stdio};

    fn run_cli(
        image: &Path,
        out: &Path,
        report: &Path,
        extra: &[&str],
        envs: &[(&str, &str)],
    ) -> std::process::Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lazare"));
        cmd.args([
            "scan",
            image.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--types",
            "jpeg",
            "--threads",
            "1",
            "--quiet",
            "--sync",
            "batch",
            "--json-report",
            report.to_str().unwrap(),
        ]);
        cmd.args(extra);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        cmd.stdout(Stdio::null()).output().unwrap()
    }

    fn report_files(path: &Path) -> Vec<String> {
        let report: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let mut files: Vec<String> = report["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap().to_string())
            .collect();
        files.sort();
        files
    }

    fn probe_names(dir: &Path) -> Vec<String> {
        let image = dir.join("probe.img");
        fs::write(&image, jpeg_grid(6, 8192)).unwrap();
        let out = dir.join("probe-out");
        let report = dir.join("probe.json");
        let output = run_cli(&image, &out, &report, &[], &[]);
        assert!(output.status.success(), "probe failed");
        let names: Vec<String> = collect_files(&out).into_keys().collect();
        assert_eq!(names.len(), 6, "probe: {names:?}");
        names
    }

    // D-143 (LZ-11): the write-failure seam exists only with `test-hooks`.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn streaming_failure_writes_a_partial_report_and_cleans_temps() {
        let dir = tempfile::tempdir().unwrap();
        let names = probe_names(dir.path());
        let image = dir.path().join("image.img");
        fs::write(&image, jpeg_grid(6, 8192)).unwrap();
        let out = dir.path().join("out");
        let report = dir.path().join("report.json");
        let output = run_cli(
            &image,
            &out,
            &report,
            &[],
            &[
                ("LAZARE_TEST_WRITE_FAIL_FILE", &names[3]),
                ("LAZARE_TEST_WRITE_FAIL_AFTER", "512"),
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(3),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        assert!(
            value["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning["code"] == "OUTPUT_WRITE_FAILED"),
            "report: {value}"
        );
        // D-630 (review S16): the write stage publishes the kept files one by
        // one in their numbered order (the names start with that number), so
        // the files before the failing one are exactly the first three
        // names. A failure here prints what the run did, so a repeat of the
        // one unreproduced failure can be told apart from an order change.
        let mut expected = names[..3].to_vec();
        expected.sort();
        let context = format!(
            "probe names: {names:?}\nstderr: {}\nreport: {value}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(report_files(&report), expected, "{context}");
        let disk = collect_files(&out);
        assert_no_temps(&disk);
        assert_eq!(disk.into_keys().collect::<Vec<_>>(), expected, "{context}");
    }

    /// D-805: an error that ends the scan during the carve still exits 1, but
    /// the files written before it are listed in a report and a manifest.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn d805_a_failed_scan_reports_the_files_it_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("image.img");
        fs::write(&image, jpeg_grid(40, 8192)).unwrap();
        let out = dir.path().join("out");
        let report = dir.path().join("report.json");
        let at = (30 * 8192).to_string();
        let args = ["--manifest"];
        let env = [("LAZARE_TEST_FAIL_AT_OFFSET", at.as_str())];
        let output = run_cli(&image, &out, &report, &args, &env);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("test-only failure"), "{stderr}");

        let value: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        let warnings = value["warnings"].as_array().unwrap();
        let failed: Vec<_> = warnings
            .iter()
            .filter(|w| w["code"] == "SCAN_FAILED")
            .collect();
        assert_eq!(failed.len(), 1, "{value}");
        let listed = report_files(&report);
        assert_eq!(listed.len(), 28, "the batches of four before the error");
        assert_eq!(value["stats"]["carved"], 28);
        let mut disk = collect_files(&out);
        assert_no_temps(&disk);
        assert!(disk.remove("SHA256SUMS").is_some());
        assert_eq!(disk.into_keys().collect::<Vec<_>>(), listed);
        let mut verify = Command::new(env!("CARGO_BIN_EXE_lazare"));
        let verified = verify.arg("verify").arg(&out).output().unwrap();
        assert!(verified.status.success(), "{verified:?}");

        // Before the first file there is nothing to list, and the directory
        // stays empty for the next attempt.
        let (out, report) = (dir.path().join("none"), dir.path().join("none.json"));
        let env = [("LAZARE_TEST_FAIL_AT_OFFSET", "0")];
        let output = run_cli(&image, &out, &report, &args, &env);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!report.exists());
        assert!(!out.exists() || collect_files(&out).is_empty());
    }

    #[test]
    fn publish_failure_keeps_earlier_renames_and_writes_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let names = probe_names(dir.path());
        let image = dir.path().join("image.img");
        fs::write(&image, jpeg_grid(6, 8192)).unwrap();
        let out = dir.path().join("out");
        fs::create_dir_all(out.join(&names[1])).unwrap();
        let report = dir.path().join("report.json");
        let output = run_cli(&image, &out, &report, &["--force", "--manifest"], &[]);
        assert_eq!(
            output.status.code(),
            Some(3),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        assert!(
            value["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning["code"] == "OUTPUT_WRITE_FAILED"),
            "report: {value}"
        );
        assert_eq!(report_files(&report), vec![names[0].clone()]);
        let disk = collect_files(&out);
        assert_no_temps(&disk);
        assert_eq!(
            disk.get(&names[0]),
            Some(&fs::read(out.join(&names[0])).unwrap())
        );
        let manifest = String::from_utf8(disk.get("SHA256SUMS").unwrap().clone()).unwrap();
        assert!(manifest.contains(&names[0]), "manifest: {manifest}");
        assert!(!manifest.contains(&names[1]), "manifest: {manifest}");
    }
}

/// H-60: two SIGINTs must still leave the index of evidence. The handler only
/// records `force`; the write stage finishes the current batch, removes its
/// temps and the report is written before the process exits 130 (Q24).
#[cfg(target_os = "linux")]
mod double_sigint {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    fn strace_available() -> bool {
        Command::new("strace")
            .arg("-V")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn signal_group(pgid: u32, name: &str) {
        let status = Command::new("kill")
            .args(["-s", name, "--", &format!("-{pgid}")])
            .status()
            .unwrap_or_else(|e| panic!("cannot run kill -s {name} -- -{pgid}: {e}"));
        assert!(status.success(), "kill -s {name} -- -{pgid} failed");
    }

    fn wait_with_deadline(child: &mut Child, limit: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() >= deadline {
                signal_group(child.id(), "KILL");
                let _ = child.wait();
                panic!("lazare did not exit after two SIGINTs");
            }
            sleep(Duration::from_millis(20));
        }
    }

    /// The pid of the traced lazare among the children of `parent` (strace).
    /// strace forks short-lived helper processes while it starts, and the
    /// tracee is still a copy of strace until its `exec`, so the first child
    /// is not necessarily lazare: choose the child whose executable is.
    fn child_pid(parent: u32) -> Option<u32> {
        let children = fs::read_to_string(format!("/proc/{parent}/task/{parent}/children")).ok()?;
        let lazare = Path::new(env!("CARGO_BIN_EXE_lazare"))
            .file_name()?
            .to_owned();
        children
            .split_whitespace()
            .filter_map(|pid| pid.parse::<u32>().ok())
            .find(|pid| {
                fs::read_link(format!("/proc/{pid}/exe"))
                    .ok()
                    .and_then(|exe| exe.file_name().map(std::ffi::OsStr::to_owned))
                    .is_some_and(|name| name == lazare)
            })
    }

    /// D-123: a second SIGINT that lands after the scan has finished, while
    /// the report is being written, still makes the exit status 130. The exit
    /// status used to follow a single `forced()` sample taken right after the
    /// scan, so these two signals gave 0. `strace` holds the report's rename
    /// (the fourth: the three outputs come first) so that the signals land in
    /// that window deterministically; they go to lazare only, not to strace.
    #[test]
    fn second_sigint_while_the_report_is_written_exits_130() {
        if !strace_available() {
            eprintln!("SKIP late double SIGINT: strace is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("image.img");
        fs::write(&image, jpeg_grid(3, 4096)).unwrap();
        let out = dir.path().join("out");
        let report_path = dir.path().join("report.json");
        let mut cmd = Command::new("strace");
        cmd.args([
            "-f",
            "-o",
            "/dev/null",
            "-e",
            "trace=rename",
            "-e",
            "inject=rename:delay_enter=3000000:when=4+",
            env!("CARGO_BIN_EXE_lazare"),
            "scan",
            image.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--types",
            "jpeg",
            "--min-size",
            "1",
            "--threads",
            "1",
            "--sync",
            "none",
            "--quiet",
            "--json-report",
            report_path.to_str().unwrap(),
        ]);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        cmd.process_group(0);
        let mut child = cmd.spawn().expect("spawn lazare under strace");
        let strace_pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(10);
        let lazare_pid = loop {
            if let Some(pid) = child_pid(strace_pid) {
                break pid;
            }
            assert!(Instant::now() < deadline, "strace never started lazare");
            sleep(Duration::from_millis(10));
        };
        // The scan of this tiny image ends within ~100 ms; from then on the
        // report rename is held for 3 s.
        sleep(Duration::from_millis(1_000));
        for _ in 0..2 {
            let status = Command::new("kill")
                .args(["-s", "INT", &lazare_pid.to_string()])
                .status()
                .expect("run kill");
            assert!(status.success(), "lazare was gone before the second SIGINT");
            sleep(Duration::from_millis(300));
        }
        let status = wait_with_deadline(&mut child, Duration::from_secs(30));
        assert_eq!(
            status.code(),
            Some(130),
            "two SIGINTs before the exit decision must exit 130"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(report["files"].as_array().unwrap().len(), 3, "{report}");
        assert_no_temps(&collect_files(&out));
    }

    #[test]
    fn two_sigints_write_a_report_and_leave_no_temps() {
        if !strace_available() {
            eprintln!("SKIP double SIGINT: strace is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("image.img");
        fs::write(&image, jpeg_grid(24, 16_384)).unwrap();
        let out = dir.path().join("out");
        let report_path = dir.path().join("report.json");
        // Hold the batch durability point long enough to land both signals in
        // it (the D-109 SIGINT probe did the same). With H-56 the batch flush is one
        // syncfs, so that is the syscall to delay.
        let mut cmd = Command::new("strace");
        cmd.args([
            "-f",
            "-o",
            "/dev/null",
            "-e",
            "trace=fsync,syncfs",
            "-e",
            "inject=syncfs:delay_enter=2000000",
            env!("CARGO_BIN_EXE_lazare"),
            "scan",
            image.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--types",
            "jpeg",
            "--threads",
            "1",
            "--sync",
            "batch",
            "--quiet",
            "--json-report",
            report_path.to_str().unwrap(),
        ]);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        cmd.process_group(0);
        let mut child = cmd.spawn().expect("spawn lazare under strace");
        sleep(Duration::from_millis(800));
        signal_group(child.id(), "INT");
        sleep(Duration::from_millis(250));
        signal_group(child.id(), "INT");
        let status = wait_with_deadline(&mut child, Duration::from_secs(30));
        assert_eq!(
            status.code(),
            Some(130),
            "a second SIGINT must exit 130 after the report"
        );

        let disk = collect_files(&out);
        assert_no_temps(&disk);
        assert!(!disk.is_empty(), "no output was published");
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
        assert_eq!(report["interrupted"], true, "report: {report}");
        assert!(
            report["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning["code"] == "INTERRUPTED"),
            "report: {report}"
        );
        let mut listed: Vec<String> = report["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap().to_string())
            .collect();
        listed.sort();
        let mut published: Vec<String> = disk.into_keys().collect();
        published.sort();
        assert_eq!(
            listed, published,
            "the report must index exactly the published files"
        );
    }
}
