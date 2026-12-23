//! D-440 to D-445: continue a copy that stopped.
//!
//! A copy writes to `<output>.lazare-partial` and, every
//! [`DEFAULT_CHECKPOINT`] bytes (or two minutes) and when it is stopped, saves
//! `<output>.lazare-resume.json`: how far the partial file is good, the
//! SHA-256 of the media up to there, the ranges found unreadable and, for an
//! E01, where its groups and tables are. `--resume` continues only after:
//!
//! * the state matches this run (source length and container, output
//!   format, `--sparse`, the size and time of every backing file);
//! * the partial file reads back to exactly the state's SHA-256 (an E01 is
//!   decoded chunk by chunk, every checksum checked);
//! * the source still returns the same bytes: sixteen 1 MiB windows spread
//!   over the copied part, the last one ending where the copy stopped, or
//!   every byte with `--resume-check full`. Ranges the first run could not
//!   read, and ranges that cannot be read now, are not compared; when nothing
//!   could be compared the resume is refused. A range the state records as
//!   unreadable must start in the copied part and hold the zeroes the copy
//!   wrote there (D-781), so an edited range list cannot hide copied bytes
//!   from the comparison or mark them unreadable in the map.
//!
//! The hashes of the finished image are then those of a single run: the
//! read-back recomputes them over the kept bytes before the copy goes on.
//! `<output>.lazare-lock` is held for the whole run so two runs never write
//! the same partial file.

use super::{ImageSpec, OutputFormat};
use crate::ewf_write::{self, EwfCheckpoint, Replayed};
use crate::image::{RegionLog, SourceFile, UnreadableRegion};
use crate::io::{read_exact_at, ImageSource};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `format` of a resume state file.
pub const STATE_FORMAT: &str = "lazare-image-resume";
/// Layout version of a resume state file.
pub const STATE_VERSION: u32 = 1;
/// Bytes copied between two checkpoints by default.
pub const DEFAULT_CHECKPOINT: u64 = 1 << 30;
/// Longest time between two checkpoints.
pub const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(120);
/// Windows compared with the source by `--resume-check sample`.
pub const SAMPLE_WINDOWS: u64 = 16;
/// Length of one compared window.
pub const WINDOW: u64 = 1 << 20;
/// D-526: the largest resume state read. A state is a few KiB unless the
/// source had many unreadable ranges; even [`super::MAX_REGIONS`] of them fit.
pub const MAX_STATE_BYTES: u64 = 256 << 20;
/// D-526: the longest copying time a state may record (100 years); a larger,
/// negative or non-numeric value is damage and counts as no time.
const MAX_ELAPSED: Duration = Duration::from_secs(100 * 365 * 24 * 3600);

/// How a copy starts (D-440).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// A new copy. A partial copy left by an earlier run is refused unless
    /// `force` is set, which discards it.
    Fresh,
    /// Continue the partial copy after the checks above.
    Continue(ResumeCheck),
}

/// How much of the copied part is compared with the source before a resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ResumeCheck {
    /// Sixteen 1 MiB windows, the last one ending where the copy stopped.
    Sample,
    /// Every copied byte (reads the copied part of the source again).
    Full,
}

/// The source as a resume state records it.
#[derive(Debug, Clone, Copy)]
pub struct ResumeSpec<'a> {
    /// New copy or continuation.
    pub mode: Resume,
    /// Bytes between checkpoints; 0 for [`DEFAULT_CHECKPOINT`].
    pub every: u64,
    /// The source as the user named it.
    pub source_name: &'a str,
    /// Container format of the source.
    pub source_format: &'a str,
    /// The files backing the source, as observed when it was opened.
    pub source_files: &'a [SourceFile],
    /// Save checkpoints and keep an interrupted copy; false for a source
    /// that cannot be read again, such as stdin.
    pub keep: bool,
    /// D-643: the most memory a resume state may take (`--max-memory`); 0 or
    /// more than `MAX_STATE_BYTES` means `MAX_STATE_BYTES`.
    pub max_state_bytes: u64,
}

impl ResumeSpec<'static> {
    /// A new copy of an unnamed source with the default checkpoints.
    pub const fn fresh() -> Self {
        Self {
            mode: Resume::Fresh,
            every: 0,
            source_name: "",
            source_format: "raw",
            source_files: &[],
            keep: true,
            max_state_bytes: MAX_STATE_BYTES,
        }
    }
}

/// The three files beside the output.
#[derive(Debug, Clone)]
pub struct ResumePaths {
    /// The image being written.
    pub partial: PathBuf,
    /// Its resume state.
    pub state: PathBuf,
    /// Held while a run writes the partial file.
    pub lock: PathBuf,
}

/// The files a copy to `output` uses until it is published.
pub fn resume_paths(output: &Path) -> ResumePaths {
    let with = |suffix: &str| {
        let mut name = output.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    ResumePaths {
        partial: with(".lazare-partial"),
        state: with(".lazare-resume.json"),
        lock: with(".lazare-lock"),
    }
}

/// Size and time of one backing file, as compared on resume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    /// Size in bytes.
    pub size: u64,
    /// Modification time (Unix seconds); not compared for a device.
    pub modified_unix: Option<u64>,
    /// A regular file (its time is compared).
    pub regular: bool,
    /// D-528: the device and inode of the file (Unix), compared when both
    /// runs recorded them, so a copy with the same size and time is not
    /// taken for the original.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub device: Option<u64>,
    /// See `device`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub inode: Option<u64>,
}

impl FileStamp {
    /// Whether `self` (now) is the file `then` recorded.
    fn same_file(&self, then: &Self) -> bool {
        let identity = |a: Option<u64>, b: Option<u64>| a.zip(b).is_none_or(|(a, b)| a == b);
        self.size == then.size
            && (!(self.regular && then.regular) || self.modified_unix == then.modified_unix)
            && identity(self.device, then.device)
            && identity(self.inode, then.inode)
    }
}

/// What `<output>.lazare-resume.json` holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeState {
    /// Always `lazare-image-resume`.
    pub format: String,
    /// Always 1 (this version of the format).
    pub version: u32,
    /// Tool and version that wrote it.
    pub tool: String,
    /// The source as first named (informational).
    pub source: String,
    /// Container format of the source.
    pub source_format: String,
    /// Length of the source.
    pub size: u64,
    /// The backing files of the source.
    pub source_files: Vec<FileStamp>,
    /// `raw` or `e01`.
    pub output_format: String,
    /// `--sparse` was given.
    pub sparse: bool,
    /// Media bytes the partial file holds, all good.
    pub done: u64,
    /// SHA-256 of those bytes, hex.
    pub sha256: String,
    /// Ranges found unreadable so far.
    pub unreadable: Vec<UnreadableRegion>,
    /// Seconds spent copying so far.
    pub elapsed_secs: f64,
    /// Earlier resumes.
    pub resumes: u32,
    /// Where the E01 file stands.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub e01: Option<EwfCheckpoint>,
}

impl ResumeState {
    /// Read a state file. D-526: it sits beside the output, maybe in a
    /// shared directory, so only a regular file that is not a link is read,
    /// and no more than `MAX_STATE_BYTES` of it. D-643: nor more than
    /// `max_bytes` (`--max-memory`; 0 for no limit but `MAX_STATE_BYTES`),
    /// since the parsed state is held for the whole copy.
    pub fn load(path: &Path, max_bytes: u64) -> Result<Self> {
        let cannot = || format!("cannot read the resume state '{}'", path.display());
        let file = crate::util::open_regular_file(path, false).with_context(cannot)?;
        let size = file.metadata().with_context(cannot)?.len();
        ensure!(
            size <= MAX_STATE_BYTES,
            "the resume state '{}' is {size} bytes, more than the {MAX_STATE_BYTES} a state can \
             be; start again with --force",
            path.display()
        );
        let limit = state_limit(max_bytes);
        ensure!(
            size <= limit,
            "the resume state '{}' is {}, more than --max-memory {} allows; raise --max-memory \
             or start again with --force",
            path.display(),
            crate::util::human_size(size),
            crate::util::human_size(limit)
        );
        Self::parse(BufReader::new(file.take(limit)), path)
    }

    /// Parse a state from `reader` (at most what the caller lets it read);
    /// `path` names it in messages. D-657: also the `resume_state` fuzz
    /// target's entry.
    pub fn parse(reader: impl Read, path: &Path) -> Result<Self> {
        let state: Self = serde_json::from_reader(reader)
            .with_context(|| format!("the resume state '{}' is damaged", path.display()))?;
        ensure!(
            state.format == STATE_FORMAT && state.version == STATE_VERSION,
            "'{}' is not a lazare image resume state of version {STATE_VERSION}",
            path.display()
        );
        Ok(state)
    }

    /// Write it atomically and flush it, with its directory entry.
    pub fn save(&self, path: &Path) -> Result<()> {
        let (temp, mut file) = crate::util::create_private_temp(path)?;
        let written = serde_json::to_writer(&mut file, self)
            .map_err(anyhow::Error::from)
            .and_then(|()| file.write_all(b"\n").map_err(anyhow::Error::from))
            .and_then(|()| file.sync_all().map_err(anyhow::Error::from));
        drop(file);
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(error).with_context(|| format!("cannot write '{}'", temp.display()));
        }
        if let Err(error) = std::fs::rename(&temp, path) {
            let _ = std::fs::remove_file(&temp);
            return Err(error).with_context(|| format!("cannot replace '{}'", path.display()));
        }
        super::sync_parent(path)
    }
}

/// The stamps of the backing files, for the state.
pub fn stamps(files: &[SourceFile]) -> Vec<FileStamp> {
    files
        .iter()
        .map(|file| {
            let meta = std::fs::metadata(&file.path).ok();
            let (device, inode) = meta.as_ref().map_or((None, None), file_id);
            FileStamp {
                size: file.size,
                modified_unix: file.modified_unix,
                regular: meta.as_ref().is_some_and(std::fs::Metadata::is_file),
                device,
                inode,
            }
        })
        .collect()
}

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> (Option<u64>, Option<u64>) {
    use std::os::unix::fs::MetadataExt;
    (Some(meta.dev()), Some(meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> (Option<u64>, Option<u64>) {
    (None, None)
}

/// Where a copy starts.
pub(super) struct Start {
    /// The partial file, open for writing.
    pub file: File,
    /// Media bytes already in it.
    pub offset: u64,
    /// The hashes of those bytes.
    pub hasher: super::Digests,
    /// Time spent by earlier runs.
    pub elapsed: Duration,
    /// Earlier resumes, this one included.
    pub resumes: u32,
    /// For an E01: the checkpoint and what the read-back found.
    pub e01: Option<(EwfCheckpoint, Replayed)>,
}

/// D-443: one exclusive lock per output, held for the whole run.
pub(super) struct Lock {
    path: PathBuf,
    file: Option<File>,
}

impl Lock {
    /// Take the lock, or say that another run holds it.
    pub fn acquire(path: &Path) -> Result<Self> {
        for _ in 0..4 {
            let file = open_lock_file(path)?;
            if still_named(&file, path)? {
                return Ok(Self {
                    path: path.to_path_buf(),
                    file: Some(file),
                });
            }
        }
        bail!(in_use(path))
    }
}

/// Lock `file` and say whether `path` still names it. The previous holder
/// may have removed the name while this run waited for it; then the caller
/// locks the file the name now points at.
#[cfg(unix)]
fn still_named(file: &File, path: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    match rustix::fs::flock(file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => bail!(in_use(path)),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot lock '{}'", path.display()));
        }
    }
    let held = file.metadata()?;
    Ok(matches!(std::fs::metadata(path),
        Ok(now) if now.dev() == held.dev() && now.ino() == held.ino()))
}

/// On Windows the open itself is the lock (no sharing), so the name is
/// always the file just opened.
#[cfg(windows)]
fn still_named(_file: &File, _path: &Path) -> Result<bool> {
    Ok(true)
}

fn in_use(path: &Path) -> String {
    format!(
        "another 'lazare image' run is writing this output (it holds '{}'); wait for it to end",
        path.display()
    )
}

#[cfg(unix)]
fn open_lock_file(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(crate::util::OUTPUT_FILE_MODE)
        .open(path)
        .with_context(|| format!("cannot create the lock file '{}'", path.display()))
}

#[cfg(windows)]
fn open_lock_file(path: &Path) -> Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // No sharing: a second open fails while this handle lives.
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
    {
        Ok(file) => Ok(file),
        Err(error) if error.raw_os_error() == Some(32) => bail!(in_use(path)),
        Err(error) => {
            Err(error).with_context(|| format!("cannot create the lock file '{}'", path.display()))
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn open_lock_file(path: &Path) -> Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("cannot create the lock file '{}'", path.display()))
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Unix: remove the name while the lock is held (see `acquire`).
        // Windows: a file open without sharing cannot be removed.
        if cfg!(windows) {
            drop(self.file.take());
            let _ = std::fs::remove_file(&self.path);
        } else {
            let _ = std::fs::remove_file(&self.path);
            drop(self.file.take());
        }
    }
}

/// Prepare the partial file: a new one, or the checked continuation of the
/// one an earlier run left.
pub(super) fn start(
    spec: &ImageSpec<'_>,
    format: &OutputFormat,
    paths: &ResumePaths,
) -> Result<Start> {
    match spec.resume.mode {
        Resume::Fresh => start_fresh(spec, paths),
        Resume::Continue(check) => {
            let state = load_for(paths, spec.resume.max_state_bytes)?;
            check_matches(spec, format, &state)?;
            continue_partial(spec, paths, &state, check)
        }
    }
}

/// D-643: the largest resume state `--max-memory` lets a run read.
pub fn state_limit(max_memory: u64) -> u64 {
    if max_memory == 0 {
        MAX_STATE_BYTES
    } else {
        max_memory.min(MAX_STATE_BYTES)
    }
}

fn load_for(paths: &ResumePaths, max_state_bytes: u64) -> Result<ResumeState> {
    if std::fs::symlink_metadata(&paths.state).is_err() {
        bail!(
            "there is no interrupted copy to continue ('{}' does not exist); run without --resume",
            paths.state.display()
        );
    }
    ResumeState::load(&paths.state, max_state_bytes)
}

fn start_fresh(spec: &ImageSpec<'_>, paths: &ResumePaths) -> Result<Start> {
    if std::fs::symlink_metadata(&paths.state).is_ok() {
        ensure!(
            spec.force,
            "an interrupted copy to '{}' can be continued: add --resume to continue it, or \
             --force to discard it and start again",
            spec.output.display()
        );
        std::fs::remove_file(&paths.state)
            .with_context(|| format!("cannot remove '{}'", paths.state.display()))?;
    }
    // Without a state the partial file is the leftover of a run that ended
    // before its first checkpoint; the lock says no run uses it.
    if std::fs::symlink_metadata(&paths.partial).is_ok() {
        std::fs::remove_file(&paths.partial)
            .with_context(|| format!("cannot remove '{}'", paths.partial.display()))?;
    }
    let file = crate::util::create_private_file(&paths.partial)?;
    Ok(Start {
        file,
        offset: 0,
        hasher: super::Digests::new(spec.md5_sha1),
        elapsed: Duration::ZERO,
        resumes: 0,
        e01: None,
    })
}

/// D-442: the state must describe this run.
fn check_matches(spec: &ImageSpec<'_>, format: &OutputFormat, state: &ResumeState) -> Result<()> {
    let refuse = |what: &str| -> Result<()> {
        bail!(
            "the interrupted copy cannot be continued: {what}. Start again with --force \
             (without --resume)"
        )
    };
    if state.size != spec.len {
        return refuse(&format!(
            "the source is {} bytes now and was {} bytes",
            spec.len, state.size
        ));
    }
    if state.source_format != spec.resume.source_format {
        return refuse(&format!(
            "the source is read as {} now and was read as {}",
            spec.resume.source_format, state.source_format
        ));
    }
    if state.output_format != format.as_str() {
        return refuse(&format!(
            "the output is {} now and was {}",
            format.as_str(),
            state.output_format
        ));
    }
    if state.sparse != spec.sparse {
        return refuse("--sparse differs from the first run");
    }
    let now = stamps(spec.resume.source_files);
    let same_files = now.len() == state.source_files.len()
        && now
            .iter()
            .zip(&state.source_files)
            .all(|(now, then)| now.same_file(then));
    if !same_files {
        return refuse(
            "the source files changed size, modification time or identity since the first run",
        );
    }
    ensure!(
        state.done < spec.len
            && (state.e01.is_some() == matches!(format, OutputFormat::E01 { .. })),
        "the resume state '{}' is inconsistent",
        state.source
    );
    // D-526: the unreadable ranges are copied into this run's log; a state
    // may only list as many as a copy keeps, each inside the source.
    // D-781: and each starts in the part already copied, because a range is
    // logged by a read of that part; one that starts later would be written
    // to the map although this run reads those bytes itself.
    ensure!(
        state.unreadable.len() <= spec.max_regions
            && state.unreadable.iter().all(|region| {
                region.offset < state.done
                    && region
                        .offset
                        .checked_add(region.len)
                        .is_some_and(|end| end <= spec.len)
            }),
        "the resume state '{}' lists unreadable ranges that do not fit the source",
        state.source
    );
    Ok(())
}

/// D-526: the time a state records, within [`MAX_ELAPSED`].
fn recorded_elapsed(secs: f64) -> Duration {
    Duration::try_from_secs_f64(secs)
        .ok()
        .filter(|elapsed| *elapsed <= MAX_ELAPSED)
        .unwrap_or(Duration::ZERO)
}

fn continue_partial(
    spec: &ImageSpec<'_>,
    paths: &ResumePaths,
    state: &ResumeState,
    check: ResumeCheck,
) -> Result<Start> {
    let mut file = open_partial(&paths.partial)?;
    let file_len = state
        .e01
        .as_ref()
        .map_or(state.done, |point| point.file_len);
    let actual = file.metadata()?.len();
    ensure!(
        actual >= file_len,
        "the partial copy '{}' is {actual} bytes, shorter than the {file_len} bytes its state \
         records; start again with --force",
        paths.partial.display()
    );
    let mut checker = SourceCheck::new(spec, state, check);
    let mut hasher = super::Digests::new(spec.md5_sha1);
    let e01 = {
        let mut feed = |data: &[u8]| -> Result<()> {
            hasher.update(data);
            checker.feed(data)
        };
        let mut reader = BufReader::with_capacity(1 << 20, &mut file);
        match &state.e01 {
            None => {
                replay_raw(&mut reader, state.done, &mut feed)?;
                None
            }
            Some(point) => {
                let replayed = ewf_write::replay(&mut reader, point, &mut feed)?;
                ensure!(
                    replayed.bytes == state.done,
                    "the partial E01 file holds {} media bytes, its state {}",
                    replayed.bytes,
                    state.done
                );
                Some((point.clone(), replayed))
            }
        }
    };
    checker.finish()?;
    ensure!(
        crate::util::hex(&hasher.sha256.clone().finalize()) == state.sha256,
        "the partial copy '{}' does not read back to the hash its state records; start again \
         with --force",
        paths.partial.display()
    );
    // A crash may have left bytes after the checkpoint.
    file.set_len(file_len)
        .context("cannot cut the partial copy back to its checkpoint")?;
    file.seek(SeekFrom::Start(file_len))?;
    if let Ok(mut log) = spec.regions.lock() {
        log.clone_from(&state.unreadable);
    }
    Ok(Start {
        file,
        offset: state.done,
        hasher,
        elapsed: recorded_elapsed(state.elapsed_secs),
        resumes: state.resumes.saturating_add(1),
        e01,
    })
}

/// F11/D-526: the partial copy is written in place, so it must be the
/// regular file an earlier run left, not a link to another file (on Unix the
/// open itself refuses a link).
fn open_partial(path: &Path) -> Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let nofollow = rustix::fs::OFlags::NOFOLLOW.bits();
        options.custom_flags(i32::try_from(nofollow).unwrap_or(0));
    }
    let link = || std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let refused = || {
        anyhow::anyhow!(
            "the partial copy '{}' is not a regular file; start again with --force",
            path.display()
        )
    };
    if cfg!(not(unix)) && link() {
        return Err(refused());
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(_) if link() => return Err(refused()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "the partial copy '{}' is missing; start again with --force",
                    path.display()
                )
            })
        }
    };
    if !file.metadata()?.is_file() {
        return Err(refused());
    }
    Ok(file)
}

fn replay_raw<R: Read>(
    reader: &mut R,
    done: u64,
    feed: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    let mut left = done;
    while left > 0 {
        let want = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        let block = buf.get_mut(..want).context("read-back buffer")?;
        reader
            .read_exact(block)
            .context("cannot read the partial copy back")?;
        feed(block)?;
        left -= want as u64;
    }
    Ok(())
}

/// D-444: compares the read-back with the source.
struct SourceCheck<'a> {
    source: &'a dyn ImageSource,
    log: &'a RegionLog,
    /// Ranges the first run could not read, sorted.
    known_bad: Vec<(u64, u64)>,
    /// Ranges to compare, sorted; `None` compares everything.
    windows: Option<Vec<(u64, u64)>>,
    at: u64,
    compared: u64,
    buf: Vec<u8>,
    saved_log: Vec<UnreadableRegion>,
}

impl<'a> SourceCheck<'a> {
    fn new(spec: &'a ImageSpec<'_>, state: &ResumeState, check: ResumeCheck) -> Self {
        let mut ranges: Vec<(u64, u64)> = state
            .unreadable
            .iter()
            .filter(|r| r.len > 0)
            .map(|r| (r.offset, r.offset.saturating_add(r.len)))
            .collect();
        ranges.sort_unstable();
        // D-529: merged into disjoint ranges, so a compared block is split
        // at them in one pass.
        let mut known_bad: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
        for (lo, hi) in ranges {
            match known_bad.last_mut() {
                Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
                _ => known_bad.push((lo, hi)),
            }
        }
        let windows = match check {
            ResumeCheck::Full => None,
            ResumeCheck::Sample => Some(sample_windows(state.done)),
        };
        let saved_log = spec
            .regions
            .lock()
            .map(|log| log.clone())
            .unwrap_or_default();
        Self {
            source: spec.source,
            log: spec.regions,
            known_bad,
            windows,
            at: 0,
            compared: 0,
            buf: Vec::new(),
            saved_log,
        }
    }

    /// The next `data.len()` bytes of the read-back.
    fn feed(&mut self, data: &[u8]) -> Result<()> {
        let start = self.at;
        let end = start + data.len() as u64;
        self.at = end;
        self.check_known_bad(start, data)?;
        let ranges: Vec<(u64, u64)> = match &self.windows {
            None => vec![(start, end)],
            Some(windows) => windows
                .iter()
                .map(|&(lo, hi)| (lo.max(start), hi.min(end)))
                .filter(|(lo, hi)| lo < hi)
                .collect(),
        };
        for (lo, hi) in ranges {
            let from = usize::try_from(lo - start)?;
            let to = usize::try_from(hi - start)?;
            self.compare(lo, data.get(from..to).context("read-back range")?)?;
        }
        Ok(())
    }

    /// D-781: a range the state records as unreadable was zero-filled when
    /// it was copied, so the partial copy must hold zeroes there. Bytes that
    /// are not zero mean the range list does not belong to this copy (an
    /// edited or damaged state): it would skip those bytes in the comparison
    /// with the source and mark copied data unreadable in the map, so the
    /// resume is refused. Every recorded range is checked, whatever
    /// `--resume-check` compares with the source.
    fn check_known_bad(&self, start: u64, data: &[u8]) -> Result<()> {
        let end = start + data.len() as u64;
        let first = self.known_bad.partition_point(|&(_, hi)| hi <= start);
        for &(lo, hi) in self.known_bad.iter().skip(first) {
            if lo >= end {
                break;
            }
            let from = usize::try_from(lo.max(start) - start)?;
            let to = usize::try_from(hi.min(end) - start)?;
            let part = data.get(from..to).context("read-back range")?;
            if let Some(index) = part.iter().position(|&b| b != 0) {
                let at = lo.max(start) + index as u64;
                bail!(
                    "the resume state records byte {at} as unreadable, but the partial copy \
                     holds data there, so the state does not belong to this copy; start again \
                     with --force"
                );
            }
        }
        Ok(())
    }

    fn compare(&mut self, offset: u64, kept: &[u8]) -> Result<()> {
        self.buf.resize(kept.len(), 0);
        let before = log_mark(self.log);
        let read = read_exact_at(self.source, &mut self.buf, offset);
        if read.is_err() || log_mark(self.log) != before {
            // Unreadable now: no claim either way.
            return Ok(());
        }
        let end = offset + kept.len() as u64;
        // D-529: compare the parts between the ranges the first run could not
        // read, each as one slice; `known_bad` is sorted and disjoint.
        let first_bad = self.known_bad.partition_point(|&(_, hi)| hi <= offset);
        let mut at = offset;
        for &(lo, hi) in self.known_bad.iter().skip(first_bad) {
            if at >= end {
                break;
            }
            self.compared += compare_part(&self.buf, offset, kept, at, lo.clamp(at, end))?;
            at = at.max(hi);
        }
        if at < end {
            self.compared += compare_part(&self.buf, offset, kept, at, end)?;
        }
        Ok(())
    }

    fn finish(self) -> Result<()> {
        if let Ok(mut log) = self.log.lock() {
            *log = self.saved_log;
        }
        ensure!(
            self.compared > 0 || self.at == 0,
            "no part of the copied range could be read again to confirm the source is the \
             same, so the copy cannot be continued; start again with --force"
        );
        Ok(())
    }
}

/// Compare bytes `[from, to)` of the block that starts at `offset`, as read
/// back (`kept`) and from the source (`now`); the bytes compared.
fn compare_part(now: &[u8], offset: u64, kept: &[u8], from: u64, to: u64) -> Result<u64> {
    if from >= to {
        return Ok(0);
    }
    let range = usize::try_from(from - offset)?..usize::try_from(to - offset)?;
    let ours = kept.get(range.clone()).context("read-back range")?;
    let theirs = now.get(range).context("read-back range")?;
    if let Some(index) = ours.iter().zip(theirs).position(|(a, b)| a != b) {
        let at = from + index as u64;
        bail!(
            "the source no longer matches the partial copy at byte {at}, so the copy \
             cannot be continued; start again with --force (without --resume)"
        );
    }
    Ok(to - from)
}

/// `(entries, length of the last)`: changes when the reader logs a range.
fn log_mark(log: &RegionLog) -> (usize, u64) {
    log.lock()
        .map(|regions| (regions.len(), regions.last().map_or(0, |r| r.len)))
        .unwrap_or_default()
}

/// [`SAMPLE_WINDOWS`] windows of [`WINDOW`] bytes spread over `[0, done)`,
/// the first at 0 and the last ending at `done`.
pub(crate) fn sample_windows(done: u64) -> Vec<(u64, u64)> {
    if done <= WINDOW * SAMPLE_WINDOWS {
        return vec![(0, done)];
    }
    let span = done - WINDOW;
    let mut out: Vec<(u64, u64)> = (0..SAMPLE_WINDOWS)
        .map(|i| {
            let lo = span / (SAMPLE_WINDOWS - 1) * i;
            let lo = if i == SAMPLE_WINDOWS - 1 { span } else { lo };
            (lo, lo + WINDOW)
        })
        .collect();
    out.dedup();
    out
}

/// D-657: the partial E01 file the `resume_state` fuzz target reads back,
/// three whole chunks with a checkpoint, and the media it holds.
#[cfg(feature = "fuzzing")]
fn fuzz_partial() -> Option<&'static (Vec<u8>, EwfCheckpoint, Vec<u8>)> {
    use crate::ewf_write::{EwfCompression, EwfMetadata, EwfSpec, EwfWriter, CHUNK_SIZE};
    type Partial = (Vec<u8>, EwfCheckpoint, Vec<u8>);
    static PARTIAL: std::sync::OnceLock<Option<Partial>> = std::sync::OnceLock::new();
    PARTIAL
        .get_or_init(|| {
            let media: Vec<u8> = (0..CHUNK_SIZE * 3).map(|i| (i % 251) as u8).collect();
            let spec = EwfSpec {
                len: (CHUNK_SIZE * 4) as u64,
                compression: EwfCompression::Fast,
                metadata: EwfMetadata::default(),
                acquired: 1_797_244_931,
                set_id: [7; 16],
            };
            let mut writer = EwfWriter::new(std::io::Cursor::new(Vec::new()), spec).ok()?;
            writer.write(&media).ok()?;
            let point = writer.checkpoint().ok()?;
            Some((writer.out_mut().get_ref().clone(), point, media))
        })
        .as_ref()
}

/// D-657: fuzz entry for the `resume_state` target: parse `data` as a
/// resume state and, when it names an E01 checkpoint, read the fixed partial
/// file back against it as a resumed run does. Returns whether it replayed.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub fn resume_state_fuzz(data: &[u8]) -> bool {
    let Ok(state) = ResumeState::parse(data.take(MAX_STATE_BYTES), Path::new("fuzz.json")) else {
        return false;
    };
    let Some(point) = &state.e01 else {
        return false;
    };
    let Some((file, _, _)) = fuzz_partial() else {
        return false;
    };
    let mut reader = std::io::Cursor::new(file.as_slice());
    ewf_write::replay(&mut reader, point, &mut |_: &[u8]| Ok(()))
        .is_ok_and(|replayed| replayed.bytes == state.done)
}

/// D-657: the seed of the `resume_state` corpus: the state a run would save
/// for the partial file of [`resume_state_fuzz`].
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub fn resume_state_fuzz_seed() -> Vec<u8> {
    let Some((_, point, media)) = fuzz_partial() else {
        return Vec::new();
    };
    let state = ResumeState {
        format: STATE_FORMAT.to_string(),
        version: STATE_VERSION,
        tool: "lazare".to_string(),
        source: "disk.img".to_string(),
        source_format: "raw".to_string(),
        size: media.len() as u64,
        source_files: Vec::new(),
        output_format: "e01".to_string(),
        sparse: false,
        done: media.len() as u64,
        sha256: crate::util::sha256_hex(media),
        unreadable: Vec::new(),
        elapsed_secs: 0.0,
        resumes: 0,
        e01: Some(point.clone()),
    };
    serde_json::to_vec(&state).unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn sample_windows_cover_both_ends() {
        assert_eq!(sample_windows(0), vec![(0, 0)]);
        assert_eq!(sample_windows(5 << 20), vec![(0, 5 << 20)]);
        let done = 10_000 * WINDOW + 123;
        let windows = sample_windows(done);
        assert_eq!(windows.len(), SAMPLE_WINDOWS as usize);
        assert_eq!(windows[0], (0, WINDOW));
        assert_eq!(windows.last().unwrap().1, done);
        assert!(windows.windows(2).all(|w| w[0].1 <= w[1].0));
    }

    /// D-657: the `resume_state` fuzz seed reads the partial file back, and
    /// cut or altered states are refused without a panic.
    #[cfg(feature = "fuzzing")]
    #[test]
    fn d657_the_resume_state_fuzz_seed_replays() {
        let seed = resume_state_fuzz_seed();
        assert!(resume_state_fuzz(&seed), "the seed must reach the replay");
        for cut in [0, 1, seed.len() / 2, seed.len() - 1] {
            assert!(!resume_state_fuzz(&seed[..cut]));
        }
        let text = String::from_utf8(seed).unwrap();
        let altered = text.replacen("\"chunks\":3", "\"chunks\":4", 1);
        assert_ne!(altered, text);
        assert!(!resume_state_fuzz(altered.as_bytes()));
        // The second corpus seed: a closed group whose table lies before its
        // descriptor (the arithmetic D-641 checks).
        let closed = text.replacen(
            "\"closed\":[]",
            "\"closed\":[{\"descriptor\":1625,\"base\":1701,\"table\":5,\"chunks\":2}]",
            1,
        );
        assert_ne!(closed, text);
        assert!(!resume_state_fuzz(closed.as_bytes()));
    }

    /// D-643: a state larger than `--max-memory` is refused before it is
    /// parsed; the fixed ceiling still holds with no limit.
    #[test]
    fn d643_a_state_larger_than_max_memory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.lazare-resume.json");
        std::fs::write(&path, format!("{{}}{}", " ".repeat(4096))).unwrap();
        let error = format!("{:#}", ResumeState::load(&path, 1024).err().unwrap());
        assert!(error.contains("--max-memory"), "{error}");
        // Within the limit it is read (and refused only as damaged JSON).
        let error = format!("{:#}", ResumeState::load(&path, 1 << 20).err().unwrap());
        assert!(!error.contains("--max-memory"), "{error}");
        assert_eq!(state_limit(0), MAX_STATE_BYTES);
        assert_eq!(state_limit(u64::MAX), MAX_STATE_BYTES);
        assert_eq!(state_limit(1 << 20), 1 << 20);
    }

    #[test]
    fn the_paths_sit_beside_the_output() {
        let paths = resume_paths(Path::new("/x/disk.E01"));
        assert_eq!(paths.partial, Path::new("/x/disk.E01.lazare-partial"));
        assert_eq!(paths.state, Path::new("/x/disk.E01.lazare-resume.json"));
        assert_eq!(paths.lock, Path::new("/x/disk.E01.lazare-lock"));
    }

    #[test]
    fn a_second_lock_is_refused_until_the_first_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.lazare-lock");
        let first = Lock::acquire(&path).unwrap();
        let error = Lock::acquire(&path).err().unwrap().to_string();
        assert!(error.contains("another 'lazare image' run"), "{error}");
        drop(first);
        assert!(!path.exists(), "the lock file is removed");
        drop(Lock::acquire(&path).unwrap());
    }
}
