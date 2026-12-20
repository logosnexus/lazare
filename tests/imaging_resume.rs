//! D-440 to D-444: `lazare image --resume` continues an interrupted copy, to
//! the same bytes and hashes as one uninterrupted run, and refuses when the
//! partial copy or the source changed.
//!
//! The copies are stopped with the `test-hooks` stop hook
//! (`LAZARE_TEST_IMAGE_STOP_AT`), which asks for a stop as Ctrl-C would.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use md5::{Digest, Md5};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn run(args: &[&str], stop_at: Option<u64>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lazare"));
    command.args(args).arg("--no-color");
    if let Some(at) = stop_at {
        command.env("LAZARE_TEST_IMAGE_STOP_AT", at.to_string());
    }
    command.output().expect("run lazare")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn path(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// Pseudo-random bytes with some zero runs (sparse and compression paths).
fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|i| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            if (i / 65536) % 3 == 0 {
                0
            } else {
                u8::try_from((state >> 33) & 0xFF).unwrap()
            }
        })
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn map_of(p: &Path) -> Value {
    serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
}

struct Case {
    dir: tempfile::TempDir,
    data: Vec<u8>,
}

impl Case {
    fn new(len: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = pattern(len, len as u64);
        fs::write(dir.path().join("source.raw"), &data).unwrap();
        fs::create_dir(dir.path().join("out")).unwrap();
        Self { dir, data }
    }

    fn source(&self) -> std::path::PathBuf {
        self.dir.path().join("source.raw")
    }

    fn out(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join("out").join(name)
    }

    /// `lazare image` with a 64 KiB checkpoint interval.
    fn image(&self, out: &str, extra: &[&str], stop_at: Option<u64>) -> Output {
        let source = self.source();
        let output = self.out(out);
        let map = self.out("map.json");
        let mut args = vec![
            "image",
            path(&source),
            "-o",
            path(&output),
            "--map",
            path(&map),
            "--force",
            "--checkpoint-every",
            "64K",
            "--chunk-size",
            "16K",
        ];
        args.retain(|a| *a != "--force" || extra.contains(&"--force"));
        args.extend(extra.iter().filter(|a| **a != "--force"));
        run(&args, stop_at)
    }
}

const LEN: usize = 1_000_000;

#[test]
fn an_interrupted_raw_copy_resumes_to_the_same_bytes() {
    let case = Case::new(LEN);
    let o = case.image("disk.raw", &[], Some(300_000));
    assert_eq!(o.status.code(), Some(4), "{}", text(&o.stderr));
    let stderr = text(&o.stderr);
    assert!(stderr.contains("--resume to continue"), "{stderr}");
    assert_eq!(
        names(&case.dir.path().join("out")),
        ["disk.raw.lazare-partial", "disk.raw.lazare-resume.json"]
    );

    // A fresh run without --resume or --force is refused, and keeps both.
    let o = case.image("disk.raw", &[], None);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        text(&o.stderr).contains("add --resume"),
        "{}",
        text(&o.stderr)
    );

    let o = case.image("disk.raw", &["--resume"], Some(700_000));
    assert_eq!(o.status.code(), Some(4), "{}", text(&o.stderr));
    let o = case.image("disk.raw", &["--resume", "--resume-check", "full"], None);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("Continuing the interrupted copy"));
    assert_eq!(fs::read(case.out("disk.raw")).unwrap(), case.data);
    let doc = map_of(&case.out("map.json"));
    assert_eq!(doc["sha256"], lazare::util::sha256_hex(&case.data));
    assert_eq!(doc["resumes"], 2);
    assert_eq!(
        names(&case.dir.path().join("out")),
        ["disk.raw", "map.json"]
    );
}

#[test]
fn a_sparse_raw_copy_resumes_to_the_same_bytes() {
    let case = Case::new(LEN);
    let o = case.image("disk.raw", &["--sparse"], Some(400_000));
    assert_eq!(o.status.code(), Some(4), "{}", text(&o.stderr));
    let o = case.image("disk.raw", &["--sparse", "--resume"], None);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(case.out("disk.raw")).unwrap(), case.data);
}

#[test]
fn an_interrupted_e01_resumes_with_the_same_hashes() {
    let case = Case::new(LEN);
    // Stop once in the first table and resume twice.
    let o = case.image("disk.E01", &["--examiner", "J. Doe"], Some(200_000));
    assert_eq!(o.status.code(), Some(4), "{}", text(&o.stderr));

    // The case fields belong to the first run.
    let o = case.image("disk.E01", &["--resume", "--examiner", "X"], None);
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o.stderr).contains("cannot be given with --resume"));

    let o = case.image("disk.E01", &["--resume"], Some(600_000));
    assert_eq!(o.status.code(), Some(4), "{}", text(&o.stderr));
    let o = case.image("disk.E01", &["--resume"], None);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let mut padded = case.data.clone();
    padded.resize(LEN.div_ceil(512) * 512, 0);
    let doc = map_of(&case.out("map.json"));
    assert_eq!(doc["md5"], lazare::util::hex(&Md5::digest(&padded)));
    assert_eq!(doc["sha1"], lazare::util::hex(&sha1::Sha1::digest(&padded)));
    assert_eq!(doc["sha256"], lazare::util::sha256_hex(&padded));
    assert_eq!(doc["resumes"], 2);

    // Lazare reads the resumed E01 back to the same bytes, and its case
    // fields are those of the first run.
    let back = case.dir.path().join("back.raw");
    let e01 = case.out("disk.E01");
    let o = run(&["image", path(&e01), "-o", path(&back)], None);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(&back).unwrap(), padded);
    let header = header_section(&fs::read(&e01).unwrap());
    assert!(header.contains("J. Doe"), "{header}");
}

/// The text of the ASCII `header` section of a single-segment E01.
fn header_section(file: &[u8]) -> String {
    use std::io::Read;
    let mut pos = 13usize;
    loop {
        let d = &file[pos..pos + 76];
        let next = usize::try_from(u64::from_le_bytes(d[16..24].try_into().unwrap())).unwrap();
        let size = usize::try_from(u64::from_le_bytes(d[24..32].try_into().unwrap())).unwrap();
        if d.starts_with(b"header\0") {
            let mut out = String::new();
            flate2::read::ZlibDecoder::new(&file[pos + 76..pos + size])
                .read_to_string(&mut out)
                .unwrap();
            return out;
        }
        assert!(next > pos, "no header section");
        pos = next;
    }
}

#[test]
fn a_changed_partial_copy_is_refused_and_kept() {
    let case = Case::new(LEN);
    let o = case.image("disk.raw", &[], Some(500_000));
    assert_eq!(o.status.code(), Some(4), "{}", text(&o.stderr));
    let partial = case.out("disk.raw.lazare-partial");
    let mut bytes = fs::read(&partial).unwrap();
    bytes[1000] ^= 0xFF;
    fs::write(&partial, &bytes).unwrap();
    let o = case.image("disk.raw", &["--resume"], None);
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o.stderr).contains("partial"), "{}", text(&o.stderr));
    assert!(partial.exists(), "a refusal changes nothing");

    // --force discards it and starts again.
    let o = case.image("disk.raw", &["--force"], None);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(case.out("disk.raw")).unwrap(), case.data);
    assert!(!partial.exists());
}

#[test]
fn a_changed_source_is_refused() {
    let case = Case::new(LEN);
    let o = case.image("disk.raw", &[], Some(500_000));
    assert_eq!(o.status.code(), Some(4), "{}", text(&o.stderr));
    // Same size and modification time, one byte different in the copied part.
    let source = case.source();
    let stamp = fs::metadata(&source).unwrap().modified().unwrap();
    let mut bytes = case.data.clone();
    bytes[123_457] ^= 0x55;
    fs::write(&source, &bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let o = case.image("disk.raw", &["--resume", "--resume-check", "full"], None);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        text(&o.stderr).contains("no longer matches"),
        "{}",
        text(&o.stderr)
    );

    // A different size is refused from the saved state alone.
    fs::write(&source, &case.data[..LEN - 512]).unwrap();
    let o = case.image("disk.raw", &["--resume"], None);
    assert_eq!(o.status.code(), Some(1));
    assert!(case.out("disk.raw.lazare-partial").exists());
}

#[test]
fn resume_without_an_interrupted_copy_is_refused() {
    let case = Case::new(200_000);
    let o = case.image("disk.raw", &["--resume"], None);
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o.stderr).contains("no interrupted copy"));
    assert!(names(&case.dir.path().join("out")).is_empty());
}
