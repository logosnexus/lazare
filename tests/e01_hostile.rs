//! H-55: hostile EWF-E01 metadata is bounded and `assign_stored_lengths`
//! stops scanning every section boundary for every chunk.
//!
//! The fixtures follow C.8 `mk_hostile_e01.py`: all table entries point at the
//! last byte of the file, so the pre-H-55 linear boundary search visits every
//! padding descriptor for every chunk.

use lazare::image::{ContainerLimits, E01Image, OnReadError, OpenStopped};
use lazare::io::ImageSource;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SPC: u32 = 64;
const BPS: u32 = 512;
const VOL_LEN: usize = 1052;

fn le32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn le64(buf: &mut [u8], off: usize, value: u64) {
    buf[off..off + 8].copy_from_slice(&value.to_le_bytes());
}

fn descriptor(out: &mut Vec<u8>, name: &[u8], next: u64, size: u64) {
    let mut desc = [0u8; 76];
    desc[..name.len()].copy_from_slice(name);
    desc[16..24].copy_from_slice(&next.to_le_bytes());
    desc[24..32].copy_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&desc);
}

fn hostile_e01(dir: &Path, name: &str, chunks: usize, sections: usize) -> PathBuf {
    let table_len = 24 + 4 * chunks + 4;
    let pos_vol = 13usize;
    let pos_tab = pos_vol + 76 + VOL_LEN;
    let pos_pad = pos_tab + 76 + table_len;
    let pos_done = pos_pad + 76 * sections;
    let total = pos_done + 76;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");
    descriptor(&mut out, b"volume", pos_tab as u64, (76 + VOL_LEN) as u64);
    let mut volume = vec![0u8; VOL_LEN];
    le32(&mut volume, 4, u32::try_from(chunks).unwrap());
    le32(&mut volume, 8, SPC);
    le32(&mut volume, 12, BPS);
    le64(&mut volume, 16, chunks as u64 * u64::from(SPC));
    out.extend_from_slice(&volume);
    descriptor(&mut out, b"table", pos_pad as u64, (76 + table_len) as u64);
    let mut header = vec![0u8; 24];
    le32(&mut header, 0, u32::try_from(chunks).unwrap());
    le64(&mut header, 8, 0);
    out.extend_from_slice(&header);
    for _ in 0..chunks {
        out.extend_from_slice(&u32::try_from(total - 1).unwrap().to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 4]);
    for index in 0..sections {
        let pos = pos_pad + 76 * index;
        descriptor(&mut out, b"pad", (pos + 76) as u64, 76);
    }
    descriptor(&mut out, b"done", pos_done as u64, 76);
    assert_eq!(out.len(), total, "hostile fixture layout");
    let path = dir.join(name);
    fs::write(&path, &out).unwrap();
    path
}

fn tmp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lazare_h55_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn time_open(path: &Path) -> Duration {
    let started = Instant::now();
    let image = E01Image::open(path).expect("open hostile E01");
    assert!(image.len() > 0, "the fixture declares media sectors");
    started.elapsed()
}

/// H-55 red test: with 4x the chunks and 4x the sections the linear scan costs
/// 16x; after `partition_point` it stays near 4x. Pre-H-55 this reports a
/// ratio around 16 and fails the 6x limit.
///
/// The other tests of this file run at the same time, and they can only slow an
/// open down. So the fastest open of each file counts, and a ratio over the
/// limit is measured again until the others are done.
#[test]
fn h55_hostile_open_is_not_quadratic() {
    let dir = tmp_dir("ratio");
    let small = hostile_e01(&dir, "small.E01", 20_000, 2_000);
    let large = hostile_e01(&dir, "large.E01", 80_000, 8_000);
    let (mut t_small, mut t_large) = (Duration::MAX, Duration::MAX);
    let (mut ratio, mut rounds) = (f64::INFINITY, 0);
    let started = Instant::now();
    while rounds < 5 || (ratio > 6.0 && started.elapsed() < Duration::from_secs(10)) {
        t_small = t_small.min(time_open(&small));
        t_large = t_large.min(time_open(&large));
        ratio = t_large.as_secs_f64() / t_small.as_secs_f64().max(0.001);
        rounds += 1;
    }
    eprintln!(
        "H-55 hostile open: small {t_small:?}, large {t_large:?}, ratio {ratio:.2} after {rounds} rounds"
    );
    assert!(
        ratio <= 6.0,
        "hostile E01 open is not linear: {t_small:?} -> {t_large:?} (ratio {ratio:.2})"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn open_error(path: &Path, limits: &ContainerLimits) -> String {
    match E01Image::open_with_limits(
        path,
        OnReadError::ZeroFill,
        Arc::new(Mutex::new(Vec::new())),
        limits,
    ) {
        Ok(_) => panic!("expected the open to fail"),
        Err(err) => format!("{err:#}"),
    }
}

/// H-55: the chunk table is charged to the container budget before it is
/// built, and an explicit section cap is enforced.
#[test]
fn h55_container_limits_reject_oversized_metadata() {
    let dir = tmp_dir("limits");
    let chunks = hostile_e01(&dir, "chunks.E01", 1_000_000, 10);
    let limits = ContainerLimits {
        max_sections: 1 << 20,
        max_bytes: 2 * 1024 * 1024,
        stop: None,
    };
    let text = open_error(&chunks, &limits);
    assert!(
        text.contains("--max-memory"),
        "expected a budget error, got: {text}"
    );

    let sections = hostile_e01(&dir, "sections.E01", 100, 11);
    let limits = ContainerLimits {
        max_sections: 10,
        max_bytes: 0,
        stop: None,
    };
    let text = open_error(&sections, &limits);
    assert!(
        text.contains("more than 10 sections"),
        "expected a section-cap error, got: {text}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// D-803: a disk of 1 TB opens under the default `--max-memory`. Its chunk
/// table was charged 48 bytes per chunk, 1.36 GiB for chunks of 32 KiB, so
/// `scan` and `info` refused the image. The entries are a hole in the file.
#[test]
fn d803_the_table_of_a_1_tb_disk_fits_the_default_memory_limit() {
    let dir = tmp_dir("terabyte");
    let sectors = 1_000_000_000_000u64 / u64::from(BPS);
    let chunks = sectors.div_ceil(u64::from(SPC));
    let table = (13 + 76 + VOL_LEN) as u64;
    let done = table + 76 + 24 + 4 * chunks;
    let mut head = b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00".to_vec();
    descriptor(&mut head, b"volume", table, (76 + VOL_LEN) as u64);
    let mut volume = vec![0u8; VOL_LEN];
    le32(&mut volume, 8, SPC);
    le32(&mut volume, 12, BPS);
    le64(&mut volume, 16, sectors);
    head.extend_from_slice(&volume);
    descriptor(&mut head, b"table", done, done - table);
    let mut header = [0u8; 24];
    le32(&mut header, 0, u32::try_from(chunks).unwrap());
    // Every entry is zero, so every chunk starts at the base offset.
    le64(&mut header, 8, done);
    head.extend_from_slice(&header);
    let mut tail = Vec::new();
    descriptor(&mut tail, b"done", done, 76);
    let path = dir.join("disk.E01");
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(&head).unwrap();
    file.seek(SeekFrom::Start(done)).unwrap();
    file.write_all(&tail).unwrap();
    drop(file);

    let limits = ContainerLimits {
        max_sections: 1 << 20,
        max_bytes: 1 << 30,
        stop: None,
    };
    let log = Arc::new(Mutex::new(Vec::new()));
    let image = E01Image::open_with_limits(&path, OnReadError::ZeroFill, log, &limits)
        .unwrap_or_else(|error| panic!("{error:#}"));
    assert_eq!(image.len(), 1_000_000_000_000);
    // What is left of the limit is for the scan itself.
    let held = image.retained_bytes(4);
    assert!(held < 256 << 20, "the open image holds {held} bytes");
    let _ = fs::remove_dir_all(&dir);
}

/// H-55: opening cooperates with the interrupt/time-budget check.
#[test]
fn h55_container_stop_interrupts_opening() {
    let dir = tmp_dir("stop");
    let path = hostile_e01(&dir, "stop.E01", 80_000, 8_000);
    let limits = ContainerLimits {
        max_sections: 1 << 20,
        max_bytes: 0,
        stop: Some(Box::new(|| true)),
    };
    let started = Instant::now();
    let text = open_error(&path, &limits);
    assert!(text.contains("interrupted"), "unexpected error: {text}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "stop took {:?}",
        started.elapsed()
    );
    let _ = fs::remove_dir_all(&dir);
}

/// L8/D-125: a stopped open is a typed error, so the CLI can tell it from a
/// malformed image; a malformed image is not mistaken for a stop.
#[test]
fn h55_stopped_open_is_a_typed_error() {
    let dir = tmp_dir("typed");
    let path = hostile_e01(&dir, "typed.E01", 80_000, 800);
    let limits = ContainerLimits {
        max_sections: 1 << 20,
        max_bytes: 0,
        stop: Some(Box::new(|| true)),
    };
    let Err(error) = E01Image::open_with_limits(
        &path,
        OnReadError::ZeroFill,
        Arc::new(Mutex::new(Vec::new())),
        &limits,
    ) else {
        panic!("expected the stopped open to fail");
    };
    assert!(
        error.downcast_ref::<OpenStopped>().is_some(),
        "not an OpenStopped: {error:#}"
    );

    let bad = dir.join("bad.E01");
    fs::write(&bad, b"this is not an EWF segment at all").unwrap();
    let Err(error) = E01Image::open_with_limits(
        &bad,
        OnReadError::ZeroFill,
        Arc::new(Mutex::new(Vec::new())),
        &ContainerLimits::default(),
    ) else {
        panic!("expected the malformed image to fail");
    };
    assert!(
        error.downcast_ref::<OpenStopped>().is_none(),
        "a malformed image must not look like a stop: {error:#}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// L8/D-125: end to end. A stop that lands while the image is still opening
/// scans nothing and writes no report, so the status is the one of the stop
/// (4, 3 or 130) instead of the generic runtime error 1 it used to be.
///
/// `strace` holds the image's first `openat` (made by the open phase; `-P`
/// keeps the hold off every other file) for longer than the budget or the
/// SIGINT delay, so the stop is already pending when the parser first polls it,
/// whatever the machine speed or build profile. `strace` and `/proc` are
/// Linux-only, so the module is too; without `strace` the tests skip.
#[cfg(target_os = "linux")]
mod cli_stop_while_opening {
    use super::*;
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    /// How long the image's `openat` is held, in microseconds.
    const HOLD_US: u32 = 1_500_000;

    fn strace_available() -> bool {
        Command::new("strace")
            .arg("-V")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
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

    /// The `ctrlc` handler is installed once `SigCgt` in `/proc/<pid>/status`
    /// has bit 1 (SIGINT) set; an earlier signal would kill the process.
    fn sigint_handler_installed(pid: u32) -> bool {
        let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
            return false;
        };
        status
            .lines()
            .find_map(|line| line.strip_prefix("SigCgt:"))
            .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
            .is_some_and(|mask| mask & (1 << 1) != 0)
    }

    /// The traced run. Dropping it while the run is still alive (a failed
    /// assertion unwinding) kills the whole process group, so that a red test
    /// cannot leave strace and a scanning lazare behind.
    struct Held {
        child: Child,
        done: bool,
    }

    impl Drop for Held {
        fn drop(&mut self) {
            if !self.done {
                let _ = Command::new("kill")
                    .args(["-s", "KILL", "--", &format!("-{}", self.child.id())])
                    .status();
                let _ = self.child.wait();
            }
        }
    }

    fn spawn_held(image: &Path, out: &Path, report: &Path, extra: &[&str]) -> Held {
        let mut cmd = Command::new("strace");
        cmd.args([
            "-f",
            "-o",
            "/dev/null",
            "-P",
            image.to_str().unwrap(),
            "-e",
            "trace=openat",
            "-e",
        ])
        .arg(format!("inject=openat:delay_enter={HOLD_US}"))
        .arg(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--mode",
            "raw",
            "--no-fs",
            "--quiet",
            "--json-report",
            report.to_str().unwrap(),
        ])
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0);
        Held {
            child: cmd.spawn().expect("spawn lazare under strace"),
            done: false,
        }
    }

    fn finish(mut held: Held) -> (Option<i32>, String) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = held.child.try_wait().unwrap() {
                held.done = true;
                break status;
            }
            // Past the deadline `held` is dropped by the panic and kills the run.
            assert!(
                Instant::now() < deadline,
                "lazare did not stop while opening"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut stderr = String::new();
        held.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (status.code(), stderr)
    }

    #[test]
    fn time_budget_while_opening_exits_3_without_a_report() {
        if !strace_available() {
            eprintln!("SKIP stop while opening: strace is not installed");
            return;
        }
        let dir = tmp_dir("cli_budget");
        let image = hostile_e01(&dir, "slow.E01", 400_000, 40_000);
        let report = dir.join("report.json");
        let held = spawn_held(&image, &dir.join("out"), &report, &["--time-budget", "1"]);
        let (code, stderr) = finish(held);
        assert_eq!(code, Some(3), "stderr: {stderr}");
        assert!(
            !report.exists(),
            "an open that never finished has no report"
        );
        assert!(
            stderr.contains("--time-budget of 1 s expired while opening"),
            "stderr: {stderr}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sigint_while_opening_exits_4_without_a_report() {
        if !strace_available() {
            eprintln!("SKIP stop while opening: strace is not installed");
            return;
        }
        let dir = tmp_dir("cli_sigint");
        let image = hostile_e01(&dir, "slow.E01", 400_000, 40_000);
        let report = dir.join("report.json");
        let held = spawn_held(&image, &dir.join("out"), &report, &[]);
        let deadline = Instant::now() + Duration::from_secs(30);
        let lazare_pid = loop {
            if let Some(pid) = child_pid(held.child.id()) {
                break pid;
            }
            assert!(Instant::now() < deadline, "strace never started lazare");
            std::thread::sleep(Duration::from_millis(5));
        };
        while !sigint_handler_installed(lazare_pid) {
            assert!(Instant::now() < deadline, "no SIGINT handler installed");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The `openat` is held for 1.5 s; the signal goes to lazare only and
        // is handled by its `ctrlc` thread well before the hold ends.
        std::thread::sleep(Duration::from_millis(300));
        let status = Command::new("kill")
            .args(["-s", "INT", &lazare_pid.to_string()])
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -s INT {lazare_pid} failed");
        let (code, stderr) = finish(held);
        assert_eq!(code, Some(4), "stderr: {stderr}");
        assert!(
            !report.exists(),
            "an open that never finished has no report"
        );
        assert!(
            stderr.contains("interrupted while opening the image"),
            "stderr: {stderr}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
