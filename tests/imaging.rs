//! D-132: `lazare image`, a read-error-tolerant raw copy.
//!
//! Three kinds of evidence:
//! * a clean copy is byte-identical and its SHA-256 is the hash of the file
//!   (checked with the library's own hash and, in the benchmark notes, with an
//!   independent decoder for a real E01);
//! * unreadable ranges are real: an E01 whose chunk fails its checksum, and on
//!   Linux `strace -e inject=pread64:error=EIO` against the actual reader, so
//!   the zero-fill, the sector retry and the map are checked end to end;
//! * the destination rules: nothing is replaced without `--force`, the image
//!   can never be written over its own source, and a failed or refused run
//!   leaves neither a partial image nor a temporary file.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use lazare::image::RegionLog;
use lazare::imaging::{image_to_file, ImageSpec, ResumeSpec, MIN_CHUNK};
use lazare::io::ImageSource;
use lazare::util::sha256_hex;
use proptest::prelude::*;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lazare")
}

fn run(args: &[&str]) -> Output {
    Command::new(bin())
        .args(args)
        .arg("--no-color")
        .output()
        .expect("run lazare")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn path(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// Deterministic, non-repeating bytes with no all-zero block.
fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            u8::try_from((state >> 33) & 0xFF).unwrap() | 1
        })
        .collect()
}

fn map_of(p: &Path) -> Value {
    serde_json::from_slice(&fs::read(p).expect("read map")).expect("map is JSON")
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("list dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

// ---- a clean copy ----

#[test]
fn a_clean_copy_is_identical_hashed_and_mapped() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    // An odd length, so the last chunk is short.
    let data = pattern(700_001, 7);
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("out/image.raw");
    let map = dir.path().join("image.map.json");

    let o = run(&[
        "image",
        path(&source),
        "-o",
        path(&out),
        "--map",
        path(&map),
        "--chunk-size",
        "64K",
        "--json",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(&out).unwrap(), data);

    let doc = map_of(&map);
    assert_eq!(doc["format"], "lazare-image-map");
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["size"], 700_001);
    assert_eq!(doc["complete"], true);
    assert_eq!(doc["unreadable_bytes"], 0);
    assert_eq!(doc["unreadable_regions"], Value::Array(Vec::new()));
    assert_eq!(doc["sha256"], sha256_hex(&data));
    assert_eq!(doc["chunk_size"], 65_536);
    // `--json` prints the same document the map file holds.
    let printed: Value = serde_json::from_slice(&o.stdout).expect("stdout is JSON");
    assert_eq!(printed, doc);
    // The source and its directory hold nothing new.
    assert_eq!(fs::read(&source).unwrap(), data);
    assert_eq!(entries(&dir.path().join("out")), ["image.raw"]);
}

#[test]
fn stdin_can_be_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("image.raw");
    let data = pattern(100_000, 3);
    let mut child = Command::new(bin())
        .args(["image", "-", "-o", path(&out), "--no-color"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&data).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!(fs::read(&out).unwrap(), data);
}

#[test]
fn the_options_are_range_checked() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    fs::write(&source, pattern(10_000, 1)).unwrap();
    let out = dir.path().join("image.raw");
    for extra in [
        ["--chunk-size", "100"].as_slice(),
        ["--chunk-size", "512M"].as_slice(),
        ["--retries", "17"].as_slice(),
        ["--on-read-error", "skip"].as_slice(),
    ] {
        let mut args = vec!["image", path(&source), "-o", path(&out)];
        args.extend_from_slice(extra);
        let o = run(&args);
        assert_eq!(o.status.code(), Some(2), "{extra:?}: {}", text(&o.stderr));
    }
    assert!(!out.exists(), "a refused command line wrote an image");
}

// ---- destination rules ----

#[test]
fn nothing_is_replaced_without_force() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    let data = pattern(50_000, 9);
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("image.raw");
    fs::write(&out, b"precious").unwrap();

    let o = run(&["image", path(&source), "-o", path(&out)]);
    assert_eq!(o.status.code(), Some(1));
    // The refusal comes first, before the source is read: the message is the
    // early one, not the late "appeared during the copy" of the publish step.
    assert!(
        text(&o.stderr).contains("exists; use --force to replace it"),
        "{}",
        text(&o.stderr)
    );
    assert_eq!(fs::read(&out).unwrap(), b"precious");
    assert_eq!(entries(dir.path()), ["image.raw", "source.raw"], "no temp");

    let o = run(&["image", path(&source), "-o", path(&out), "--force"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(&out).unwrap(), data);
    assert_eq!(entries(dir.path()), ["image.raw", "source.raw"], "no temp");
}

/// Paths that name `source` (or, on Unix, its inode) in another way.
#[cfg(unix)]
fn alias_paths(dir: &Path, source: &Path) -> Vec<PathBuf> {
    let link = dir.join("symlink.raw");
    std::os::unix::fs::symlink(source, &link).unwrap();
    let hard = dir.join("hardlink.raw");
    fs::hard_link(source, &hard).unwrap();
    vec![source.to_path_buf(), dir.join("./source.raw"), link, hard]
}

/// Paths that name `source` in another way (no links are made here).
#[cfg(not(unix))]
fn alias_paths(dir: &Path, source: &Path) -> Vec<PathBuf> {
    vec![source.to_path_buf(), dir.join("./source.raw")]
}

#[test]
fn the_image_never_goes_over_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    let data = pattern(50_000, 11);
    fs::write(&source, &data).unwrap();

    let aliases = alias_paths(dir.path(), &source);
    for alias in aliases {
        for force in [false, true] {
            let mut args = vec!["image", path(&source), "-o", path(&alias)];
            if force {
                args.push("--force");
            }
            let o = run(&args);
            assert_eq!(o.status.code(), Some(1), "{alias:?} force={force}");
            assert_eq!(fs::read(&source).unwrap(), data, "{alias:?} force={force}");
        }
    }
    assert!(
        entries(dir.path()).iter().all(|n| !n.contains(".tmp")),
        "{:?}",
        entries(dir.path())
    );
}

#[test]
fn the_map_follows_the_same_rules_and_fails_before_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    let data = pattern(50_000, 13);
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("image.raw");
    let map = dir.path().join("image.map.json");
    fs::write(&map, b"old map").unwrap();

    // An existing map stops the run before any image is written.
    let o = run(&[
        "image",
        path(&source),
        "-o",
        path(&out),
        "--map",
        path(&map),
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        !out.exists(),
        "the copy started although the map was refused"
    );
    assert_eq!(fs::read(&map).unwrap(), b"old map");

    // A map over the source or over the image is refused with or without --force.
    for target in [&source, &out] {
        let o = run(&[
            "image",
            path(&source),
            "-o",
            path(&out),
            "--map",
            path(target),
            "--force",
        ]);
        assert_eq!(o.status.code(), Some(1), "{target:?}");
        assert_eq!(fs::read(&source).unwrap(), data);
        assert!(!out.exists());
    }

    // A directory is no map.
    let o = run(&[
        "image",
        path(&source),
        "-o",
        path(&out),
        "--map",
        path(dir.path()),
    ]);
    assert_eq!(o.status.code(), Some(1));

    let o = run(&[
        "image",
        path(&source),
        "-o",
        path(&out),
        "--map",
        path(&map),
        "--force",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(map_of(&map)["complete"], true);
}

/// D-787: a map path whose directory is a file, or is missing, is refused
/// before the copy, not after it.
#[test]
fn d787_a_map_under_a_file_or_a_missing_directory_fails_before_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    fs::write(&source, pattern(50_000, 17)).unwrap();
    let out = dir.path().join("image.raw");
    let blocker = dir.path().join("blocker");
    fs::write(&blocker, b"a file").unwrap();
    for (map, says) in [
        (blocker.join("map.json"), "not a directory"),
        (
            dir.path().join("missing").join("map.json"),
            "directory of the map path",
        ),
    ] {
        let o = run(&[
            "image",
            path(&source),
            "-o",
            path(&out),
            "--map",
            path(&map),
            "--force",
        ]);
        assert_eq!(o.status.code(), Some(1), "{map:?}: {}", text(&o.stderr));
        assert!(
            text(&o.stderr).contains(says),
            "{map:?}: {}",
            text(&o.stderr)
        );
        assert!(!out.exists(), "the copy ran for {map:?}");
        assert!(
            !dir.path().join("image.raw.lazare-partial").exists(),
            "{map:?}"
        );
    }
    assert_eq!(fs::read(&blocker).unwrap(), b"a file");
}

#[cfg(unix)]
#[test]
fn a_sparse_copy_is_logically_identical_and_uses_fewer_blocks() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    // 1 MiB of zeroes with data at both ends and in the middle.
    let mut data = vec![0u8; 1 << 20];
    data[..5000].copy_from_slice(&pattern(5000, 5));
    data[500_000..501_000].copy_from_slice(&pattern(1000, 6));
    let tail = data.len() - 3000;
    data[tail..].copy_from_slice(&pattern(3000, 8));
    let source = dir.path().join("source.raw");
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("image.raw");

    let o = run(&[
        "image",
        path(&source),
        "-o",
        path(&out),
        "--sparse",
        "--chunk-size",
        "4K",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(&out).unwrap(), data);

    // Control: does this file system keep a hole made the way `--sparse`
    // makes one, by seeking past the end between two writes? A file extended
    // by truncate alone is not enough: APFS (macOS) keeps that as a hole but
    // allocated the whole 1 MiB for this copy in CI, both before and after
    // the review fixes.
    let control = dir.path().join("control");
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = fs::File::create(&control).unwrap();
        file.write_all(&[1u8; 4096]).unwrap();
        file.seek(SeekFrom::Start((1 << 20) - 4096)).unwrap();
        file.write_all(&[1u8; 4096]).unwrap();
        file.sync_all().unwrap();
    }
    if fs::metadata(&control).unwrap().blocks() * 512 < (1 << 20) / 2 {
        let meta = fs::metadata(&out).unwrap();
        assert!(
            meta.blocks() * 512 < meta.len() / 2,
            "{} blocks for {} bytes",
            meta.blocks(),
            meta.len()
        );
    } else {
        eprintln!("SKIP the allocation check: this file system fills a gap left by a seek");
    }
}

// ---- an E01 with a bad chunk ----

const CHUNK: usize = 4096;

fn le32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn le64(buf: &mut [u8], off: usize, value: u64) {
    buf[off..off + 8].copy_from_slice(&value.to_le_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn descriptor(out: &mut Vec<u8>, name: &str) -> usize {
    let pos = out.len();
    let mut desc = [0u8; 76];
    desc[..name.len()].copy_from_slice(name.as_bytes());
    out.extend_from_slice(&desc);
    pos
}

fn patch(out: &mut [u8], pos: usize, next: u64, size: u64) {
    out[pos + 16..pos + 24].copy_from_slice(&next.to_le_bytes());
    out[pos + 24..pos + 32].copy_from_slice(&size.to_le_bytes());
}

/// An EWF v1 file with one volume, one sectors and one table section.
/// `payloads` are whole chunks (the last one may be shorter, sector aligned).
/// Returns the file bytes and the offset of each chunk's data in them.
fn build_e01(payloads: &[Vec<u8>], compressed: bool) -> (Vec<u8>, Vec<usize>) {
    let total: usize = payloads.iter().map(Vec::len).sum();
    assert_eq!(total % 512, 0);
    let mut out = Vec::new();
    out.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");
    let volume_desc = descriptor(&mut out, "volume");
    let mut volume = vec![0u8; 1052];
    le32(&mut volume, 8, u32::try_from(CHUNK / 512).unwrap());
    le32(&mut volume, 12, 512);
    le64(&mut volume, 16, (total / 512) as u64);
    out.extend_from_slice(&volume);
    let next = out.len() as u64;
    patch(&mut out, volume_desc, next, 76 + volume.len() as u64);

    let sectors_desc = descriptor(&mut out, "sectors");
    let sectors_data = out.len();
    let mut offsets = Vec::new();
    for payload in payloads {
        offsets.push(out.len());
        if compressed {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
            encoder.write_all(payload).unwrap();
            out.extend_from_slice(&encoder.finish().unwrap());
        } else {
            out.extend_from_slice(payload);
            out.extend_from_slice(&adler32(payload).to_le_bytes());
        }
    }
    let sectors_end = out.len();
    patch(
        &mut out,
        sectors_desc,
        sectors_end as u64,
        (sectors_end - sectors_data) as u64,
    );

    let table_desc = descriptor(&mut out, "table");
    let table_data = out.len();
    out.extend_from_slice(&u32::try_from(payloads.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&[0u8; 20]);
    for offset in &offsets {
        let entry = if compressed {
            0x8000_0000 | u32::try_from(*offset).unwrap()
        } else {
            u32::try_from(*offset).unwrap()
        };
        out.extend_from_slice(&entry.to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 4]);
    let table_end = out.len();
    patch(
        &mut out,
        table_desc,
        table_end as u64,
        (table_end - table_data) as u64,
    );
    let done_desc = descriptor(&mut out, "done");
    patch(&mut out, done_desc, done_desc as u64, 0);
    (out, offsets)
}

fn e01_payloads() -> Vec<Vec<u8>> {
    (0..6u64)
        .map(|i| pattern(if i == 5 { 1024 } else { CHUNK }, 100 + i))
        .collect()
}

#[test]
fn an_e01_converts_to_the_same_bytes_whether_chunks_are_stored_or_compressed() {
    for compressed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let payloads = e01_payloads();
        let (file, _) = build_e01(&payloads, compressed);
        let e01 = dir.path().join("evidence.E01");
        fs::write(&e01, &file).unwrap();
        let out = dir.path().join("evidence.raw");
        let map = dir.path().join("evidence.map.json");
        let o = run(&["image", path(&e01), "-o", path(&out), "--map", path(&map)]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
        let raw = payloads.concat();
        assert_eq!(fs::read(&out).unwrap(), raw, "compressed={compressed}");
        let doc = map_of(&map);
        assert_eq!(doc["source_format"], "e01");
        assert_eq!(doc["sha256"], sha256_hex(&raw));
    }
}

#[test]
fn an_e01_chunk_that_fails_its_checksum_is_zero_filled_and_listed() {
    let dir = tempfile::tempdir().unwrap();
    let payloads = e01_payloads();
    let (mut file, offsets) = build_e01(&payloads, false);
    // Damage one byte in the middle of chunk 2 (a stored chunk is checksummed).
    file[offsets[2] + 700] ^= 0xFF;
    let e01 = dir.path().join("evidence.E01");
    fs::write(&e01, &file).unwrap();
    let out = dir.path().join("evidence.raw");
    let map = dir.path().join("evidence.map.json");

    let o = run(&["image", path(&e01), "-o", path(&out), "--map", path(&map)]);
    assert_eq!(o.status.code(), Some(3), "{}", text(&o.stderr));
    assert!(
        text(&o.stderr).contains("IMAGE_UNREADABLE_RANGES"),
        "{}",
        text(&o.stderr)
    );

    let mut expected = payloads.concat();
    expected[2 * CHUNK..3 * CHUNK].fill(0);
    let image = fs::read(&out).unwrap();
    assert_eq!(image, expected, "only the failed chunk may differ");

    let doc = map_of(&map);
    assert_eq!(doc["complete"], false);
    assert_eq!(doc["unreadable_bytes"], CHUNK);
    let regions = doc["unreadable_regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "{regions:?}");
    assert_eq!(regions[0]["offset"], 2 * CHUNK);
    assert_eq!(regions[0]["len"], CHUNK);
    assert!(regions[0]["reason"].as_str().unwrap().contains("checksum"));
    assert_eq!(
        doc["sha256"],
        sha256_hex(&image),
        "the hash is of the image"
    );
}

#[test]
fn abort_publishes_nothing_and_leaves_no_temporary_file() {
    let dir = tempfile::tempdir().unwrap();
    let payloads = e01_payloads();
    let (mut file, offsets) = build_e01(&payloads, false);
    file[offsets[4] + 10] ^= 0x55;
    let e01 = dir.path().join("evidence.E01");
    fs::write(&e01, &file).unwrap();
    let out = dir.path().join("evidence.raw");
    let map = dir.path().join("evidence.map.json");

    let o = run(&[
        "image",
        path(&e01),
        "-o",
        path(&out),
        "--map",
        path(&map),
        "--on-read-error",
        "abort",
    ]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o.stderr));
    assert_eq!(entries(dir.path()), ["evidence.E01"]);
}

// ---- real read errors, injected under the actual reader ----

/// Run `lazare image` under `strace`, failing the `pread64` calls selected by
/// `when` (strace's `when=` syntax). `None` when strace is unavailable or may
/// not trace here; `LAZARE_REQUIRE_STRACE=1` turns that into a failure.
#[cfg(target_os = "linux")]
fn run_with_eio(when: &str, args: &[&str]) -> Option<(Output, String)> {
    let probe = Command::new("strace")
        .args(["-qq", "-e", "trace=none", "true"])
        .output();
    if !matches!(&probe, Ok(o) if o.status.success()) {
        assert!(
            std::env::var_os("LAZARE_REQUIRE_STRACE").is_none(),
            "LAZARE_REQUIRE_STRACE is set but strace cannot trace here"
        );
        eprintln!("SKIP: strace is missing or may not trace (set LAZARE_REQUIRE_STRACE=1 to fail)");
        return None;
    }
    let log = tempfile::NamedTempFile::new().unwrap();
    let inject = format!("inject=pread64:error=EIO:when={when}");
    let out = Command::new("strace")
        .args(["-f", "-qq", "-o", path(log.path()), "-e", "trace=pread64"])
        .args(["-e", &inject])
        .arg(bin())
        .args(args)
        .arg("--no-color")
        .output()
        .expect("run strace");
    Some((out, fs::read_to_string(log.path()).unwrap()))
}

#[cfg(target_os = "linux")]
fn injected(log: &str) -> usize {
    log.lines().filter(|l| l.contains("(INJECTED)")).count()
}

/// Every byte of `image` is the source byte, or lies in a listed range as zero.
#[cfg(target_os = "linux")]
fn check_against_map(source: &[u8], image: &[u8], doc: &Value) {
    assert_eq!(image.len(), source.len());
    let mut listed = vec![false; source.len()];
    for region in doc["unreadable_regions"].as_array().unwrap() {
        let offset = usize::try_from(region["offset"].as_u64().unwrap()).unwrap();
        let len = usize::try_from(region["len"].as_u64().unwrap()).unwrap();
        assert_eq!(offset % 512, 0, "ranges are whole sectors: {region}");
        for flag in &mut listed[offset..offset + len] {
            *flag = true;
        }
    }
    for (i, (&got, &want)) in image.iter().zip(source).enumerate() {
        if listed[i] {
            assert_eq!(got, 0, "listed byte {i} is not zero");
        } else {
            assert_eq!(got, want, "unlisted byte {i} differs from the source");
        }
    }
    let unreadable = listed.iter().filter(|&&flag| flag).count();
    assert_eq!(
        usize::try_from(doc["unreadable_bytes"].as_u64().unwrap()).unwrap(),
        unreadable
    );
    assert_eq!(doc["sha256"], sha256_hex(image));
}

#[cfg(target_os = "linux")]
#[test]
fn a_transient_read_error_is_retried_away() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    let data = pattern(1 << 20, 21);
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("image.raw");
    let map = dir.path().join("image.map.json");
    // Two consecutive failures: a chunk read and its first sector retry.
    let Some((o, log)) = run_with_eio(
        "100..101",
        &[
            "image",
            path(&source),
            "-o",
            path(&out),
            "--map",
            path(&map),
            "--chunk-size",
            "4096",
        ],
    ) else {
        return;
    };
    assert!(injected(&log) >= 2, "nothing was injected:\n{log}");
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(&out).unwrap(), data, "the retry must repair it");
    let doc = map_of(&map);
    assert_eq!(doc["complete"], true);
    assert_eq!(doc["unreadable_regions"], Value::Array(Vec::new()));
}

#[cfg(target_os = "linux")]
#[test]
fn without_retries_the_same_error_is_listed_and_the_exit_is_3() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    let data = pattern(1 << 20, 22);
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("image.raw");
    let map = dir.path().join("image.map.json");
    let Some((o, log)) = run_with_eio(
        "100..101",
        &[
            "image",
            path(&source),
            "-o",
            path(&out),
            "--map",
            path(&map),
            "--chunk-size",
            "4096",
            "--retries",
            "0",
        ],
    ) else {
        return;
    };
    assert!(injected(&log) >= 2, "nothing was injected:\n{log}");
    assert_eq!(o.status.code(), Some(3), "{}", text(&o.stderr));
    let doc = map_of(&map);
    assert_eq!(doc["complete"], false);
    assert_eq!(doc["unreadable_bytes"], 512, "{doc}");
    check_against_map(&data, &fs::read(&out).unwrap(), &doc);
}

#[cfg(target_os = "linux")]
#[test]
fn a_source_that_fails_from_some_point_on_is_one_zero_filled_range() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    let data = pattern(1 << 20, 23);
    fs::write(&source, &data).unwrap();
    let out = dir.path().join("image.raw");
    let map = dir.path().join("image.map.json");
    let Some((o, log)) = run_with_eio(
        "100+",
        &[
            "image",
            path(&source),
            "-o",
            path(&out),
            "--map",
            path(&map),
            "--chunk-size",
            "4096",
        ],
    ) else {
        return;
    };
    assert!(injected(&log) > 10, "nothing was injected:\n{log}");
    assert_eq!(o.status.code(), Some(3), "{}", text(&o.stderr));
    let doc = map_of(&map);
    let regions = doc["unreadable_regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "consecutive failures merge: {regions:?}");
    let end = regions[0]["offset"].as_u64().unwrap() + regions[0]["len"].as_u64().unwrap();
    assert_eq!(end, 1 << 20, "the range runs to the end of the source");
    assert!(
        regions[0]["offset"].as_u64().unwrap() > 0,
        "the start was readable"
    );
    check_against_map(&data, &fs::read(&out).unwrap(), &doc);
}

#[cfg(target_os = "linux")]
#[test]
fn abort_on_a_real_read_error_publishes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    fs::write(&source, pattern(1 << 20, 24)).unwrap();
    let out = dir.path().join("image.raw");
    let Some((o, log)) = run_with_eio(
        "100+",
        &[
            "image",
            path(&source),
            "-o",
            path(&out),
            "--chunk-size",
            "4096",
            "--on-read-error",
            "abort",
        ],
    ) else {
        return;
    };
    assert!(injected(&log) >= 1, "nothing was injected:\n{log}");
    assert_eq!(o.status.code(), Some(1), "{}", text(&o.stderr));
    assert_eq!(entries(dir.path()), ["source.raw"], "no image, no temp");
}

// ---- a file that appears while the copy runs ----

#[test]
fn an_output_that_appears_during_the_copy_is_never_replaced_without_force() {
    for force in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("image.raw");
        let data = pattern(100_000, 31);
        let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
        let intrude = |_done: u64, _bad: u64| {
            // Another process creates the destination mid-copy.
            if !out.exists() {
                fs::write(&out, b"intruder").unwrap();
            }
        };
        let result = image_to_file(&ImageSpec {
            source: &Mem(data.clone()),
            regions: &regions,
            len: data.len() as u64,
            output: &out,
            force,
            sparse: false,
            chunk_size: MIN_CHUNK,
            max_regions: lazare::imaging::MAX_REGIONS,
            interrupt: None,
            progress: Some(&intrude),
            resume: ResumeSpec::fresh(),
            md5_sha1: false,
        });
        if force {
            result.expect("--force replaces whatever is there");
            assert_eq!(fs::read(&out).unwrap(), data);
        } else {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("appeared during the copy"), "{error}");
            assert_eq!(fs::read(&out).unwrap(), b"intruder", "must not be replaced");
        }
        assert_eq!(entries(dir.path()), ["image.raw"], "force={force}: no temp");
    }
}

// ---- the copy loop, over random shapes ----

struct Mem(Vec<u8>);

impl ImageSource for Mem {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let start = usize::try_from(offset).unwrap().min(self.0.len());
        let n = buf.len().min(self.0.len() - start);
        buf[..n].copy_from_slice(&self.0[start..start + n]);
        Ok(n)
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, .. ProptestConfig::default() })]

    /// Any length, chunk size and sparseness gives the same bytes and hash.
    #[test]
    fn the_copy_is_exact_for_any_shape(
        len in 1usize..120_000,
        chunk_blocks in 1usize..20,
        sparse in any::<bool>(),
        zero_runs in proptest::collection::vec((0usize..120_000, 0usize..30_000), 0..4),
        seed in any::<u64>(),
    ) {
        let mut data = pattern(len, seed);
        for (start, run) in zero_runs {
            let start = start.min(len);
            let end = (start + run).min(len);
            data[start..end].fill(0);
        }
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("image.raw");
        let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
        let outcome = image_to_file(&ImageSpec {
            source: &Mem(data.clone()),
            regions: &regions,
            len: len as u64,
            output: &out,
            force: false,
            sparse,
            chunk_size: MIN_CHUNK * chunk_blocks,
            max_regions: lazare::imaging::MAX_REGIONS,
            interrupt: None,
            progress: None,
            resume: ResumeSpec::fresh(),
            md5_sha1: false,
        })
        .unwrap();
        prop_assert_eq!(fs::read(&out).unwrap(), data.clone());
        prop_assert_eq!(outcome.sha256, sha256_hex(&data));
        prop_assert_eq!(outcome.bytes, len as u64);
        prop_assert!(outcome.unreadable.is_empty());
    }
}
