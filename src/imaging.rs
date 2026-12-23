#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! Read-error-tolerant copy of an evidence source to a raw image
//! (`lazare image`, D-132).
//!
//! The source is opened through the same readers as `scan`, so an E01, VHD,
//! VMDK, split raw file or block device is converted to one raw file. A range
//! the reader cannot return is zero-filled and recorded, never silently
//! dropped; the copy keeps going and says so in its exit status and its map.
//!
//! What it is not: a multi-pass recovery tool. There is no reverse or trimming
//! pass. The only retry is the reader's own per-sector retry (`--retries`).
//! A copy that stops can be continued with `--resume` (D-440, see
//! `imaging::resume`).

mod resume;

pub use resume::{
    resume_paths, FileStamp, Resume, ResumeCheck, ResumePaths, ResumeSpec, ResumeState,
    CHECKPOINT_INTERVAL, DEFAULT_CHECKPOINT,
};
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub use resume::{resume_state_fuzz, resume_state_fuzz_seed};

use crate::ewf_write::{self, EwfCompression, EwfMetadata, EwfSpec, EwfSummary, EwfWriter};
use crate::image::{RegionLog, UnreadableRegion};
use crate::io::{read_exact_at, ImageSource};
use crate::scan::Interrupt;
use crate::util::{create_private_temp, hex};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Smallest and largest accepted read size.
pub const MIN_CHUNK: usize = 4096;
/// Largest accepted read size.
pub const MAX_CHUNK: usize = 256 * 1024 * 1024;
/// Default read size.
pub const DEFAULT_CHUNK: usize = 1024 * 1024;
/// Default `--retries`: extra attempts for a sector that fails to read.
pub const DEFAULT_RETRIES: u32 = 2;
/// Most distinct unreadable ranges a copy keeps before it stops. A source
/// this damaged needs a dedicated imager, and the list must not grow without
/// bound.
pub const MAX_REGIONS: usize = 1 << 20;
/// `format` of a map file.
pub const MAP_FORMAT: &str = "lazare-image-map";
/// Layout version of a map file.
pub const MAP_VERSION: u32 = 1;

/// What to copy and how.
pub struct ImageSpec<'a> {
    /// The opened source.
    pub source: &'a dyn ImageSource,
    /// The reader's log of unreadable ranges.
    pub regions: &'a RegionLog,
    /// Logical length of the source.
    pub len: u64,
    /// Final path of the image.
    pub output: &'a Path,
    /// Replace an existing image.
    pub force: bool,
    /// Skip all-zero blocks instead of writing them.
    pub sparse: bool,
    /// Bytes read per request.
    pub chunk_size: usize,
    /// Stop with an error once the reader has logged more than this many
    /// unreadable ranges ([`MAX_REGIONS`] for the CLI).
    pub max_regions: usize,
    /// Cooperative stop request.
    pub interrupt: Option<&'a Interrupt>,
    /// Called after every chunk with `(bytes done, bytes unreadable)`.
    pub progress: Option<&'a dyn Fn(u64, u64)>,
    /// D-440: new copy or continuation, and what the resume state records.
    pub resume: ResumeSpec<'a>,
    /// D-447: also compute the MD5 and SHA-1 of the image (to check the
    /// hashes an E01 source stores, or for `--hash-only`).
    pub md5_sha1: bool,
}

/// The container written by [`image_to_file_as`] (D-138).
#[derive(Debug, Clone)]
pub enum OutputFormat {
    /// One raw file, byte for byte.
    Raw,
    /// One EWF-E01 segment file (see [`crate::ewf_write`]).
    E01 {
        /// Chunk compression.
        compression: EwfCompression,
        /// Case fields for the `header2` and `header` sections.
        metadata: EwfMetadata,
    },
}

impl OutputFormat {
    /// The name used in the map and on the command line.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::E01 { .. } => "e01",
        }
    }
}

/// The result of one copy.
#[derive(Debug)]
pub struct ImageOutcome {
    /// Bytes of the image (the source length), zero-filled ranges included.
    pub bytes: u64,
    /// SHA-256 of the image as written.
    pub sha256: String,
    /// Ranges the reader could not return, in the order it logged them.
    pub unreadable: Vec<UnreadableRegion>,
    /// A stop request ended the copy; no image was published.
    pub interrupted: bool,
    /// Wall-clock time of the copy, earlier runs of a resumed copy included.
    pub elapsed: Duration,
    /// What the E01 writer reports (D-138); `None` for a raw image.
    pub e01: Option<EwfSummary>,
    /// D-440: an interrupted copy kept for `--resume`: the media bytes the
    /// partial file holds. `None` when nothing was kept.
    pub kept: Option<u64>,
    /// D-440: where this run started (0 for a new copy).
    pub resumed_at: u64,
    /// D-440: how many times the copy was continued.
    pub resumes: u32,
    /// D-447: MD5 of the image, when [`ImageSpec::md5_sha1`] asked for it.
    pub md5: Option<[u8; 16]>,
    /// D-447: SHA-1 of the image, when [`ImageSpec::md5_sha1`] asked for it.
    pub sha1: Option<[u8; 20]>,
}

/// D-447: the hashes the copy loop keeps: SHA-256 always, MD5 and SHA-1
/// when asked for.
#[derive(Clone)]
pub(crate) struct Digests {
    pub sha256: Sha256,
    pub md5_sha1: Option<(md5::Md5, sha1::Sha1)>,
}

impl Digests {
    pub(crate) fn new(md5_sha1: bool) -> Self {
        Self {
            sha256: Sha256::new(),
            md5_sha1: md5_sha1.then(|| (md5::Md5::new(), sha1::Sha1::new())),
        }
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        self.sha256.update(data);
        if let Some((md5, sha1)) = &mut self.md5_sha1 {
            md5.update(data);
            sha1.update(data);
        }
    }

    fn finish(self) -> (String, Option<[u8; 16]>, Option<[u8; 20]>) {
        let sha256 = hex(&self.sha256.finalize());
        match self.md5_sha1 {
            Some((md5, sha1)) => (
                sha256,
                Some(md5.finalize().into()),
                Some(sha1.finalize().into()),
            ),
            None => (sha256, None, None),
        }
    }
}

impl ImageOutcome {
    /// Total unreadable bytes.
    pub fn unreadable_bytes(&self) -> u64 {
        self.unreadable.iter().map(|r| r.len).sum()
    }
}

/// What a map file records.
#[derive(serde::Serialize)]
pub struct ImageMap<'a> {
    /// Always [`MAP_FORMAT`].
    pub format: &'static str,
    /// Always [`MAP_VERSION`].
    pub version: u32,
    /// Tool and version.
    pub tool: String,
    /// The source as the user named it.
    pub source: &'a str,
    /// Container format of the source.
    pub source_format: &'a str,
    /// Length of the source.
    pub size: u64,
    /// Container written: `raw` or `e01` (D-138).
    pub output_format: &'a str,
    /// Bytes of media the image holds: `size`, or for an E01 `size` rounded
    /// up to a 512-byte sector. `sha256` (and `md5`) are of these bytes.
    pub image_size: u64,
    /// The image path.
    pub output: &'a str,
    /// The image was written with holes for all-zero blocks.
    pub sparse: bool,
    /// SHA-256 of the image.
    pub sha256: &'a str,
    /// MD5 of the media, as stored in an E01's `hash` section.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md5: Option<&'a str>,
    /// No range was unreadable.
    pub complete: bool,
    /// Total unreadable bytes.
    pub unreadable_bytes: u64,
    /// Unreadable ranges.
    pub unreadable_regions: &'a [UnreadableRegion],
    /// Read size used.
    pub chunk_size: usize,
    /// Extra attempts per unreadable sector.
    pub retries: u32,
    /// Seconds the copy took.
    pub elapsed_secs: f64,
    /// D-440: how many times the copy was continued with `--resume`.
    #[serde(skip_serializing_if = "is_zero")]
    pub resumes: u32,
    /// SHA-1 of the image: the one an E01 output stores in its `digest`
    /// section (D-446), or the one computed to check an E01 source (D-447).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha1: Option<&'a str>,
    /// D-447: the hashes an E01 source stores, checked against its data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_stored_hashes: Option<&'a StoredCheck>,
}

/// D-447: an E01 source's stored hashes against the data read from it.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StoredCheck {
    /// The stored MD5, hex.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
    /// Whether the data read has that MD5.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md5_matches: Option<bool>,
    /// The stored SHA-1, hex.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    /// Whether the data read has that SHA-1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha1_matches: Option<bool>,
    /// Why a stored hash could not be checked (a damaged hash section).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl StoredCheck {
    /// Compare what `stored` holds with the hashes of `outcome`; `None` when
    /// the source stores nothing to check.
    pub fn of(stored: &crate::image::StoredHashes, outcome: &ImageOutcome) -> Option<Self> {
        if !stored.any() && stored.problem.is_none() {
            return None;
        }
        Some(Self {
            md5: stored.md5.map(|v| hex(&v)),
            md5_matches: stored.md5.zip(outcome.md5).map(|(a, b)| a == b),
            sha1: stored.sha1.map(|v| hex(&v)),
            sha1_matches: stored.sha1.zip(outcome.sha1).map(|(a, b)| a == b),
            problem: stored.problem.clone(),
        })
    }

    /// True when a stored hash was compared and differs.
    pub fn differs(&self) -> bool {
        self.md5_matches == Some(false) || self.sha1_matches == Some(false)
    }

    /// True when every stored hash was compared and matches.
    pub fn verified(&self) -> bool {
        !self.differs() && (self.md5_matches.is_some() || self.sha1_matches.is_some())
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Refuse a destination that is, or resolves to, one of the `others` (the
/// source's backing files, or the image when the destination is the map).
/// `label` names what `others` are in the message.
pub fn refuse_same_file(others: &[PathBuf], destination: &Path, label: &str) -> Result<()> {
    let target = resolve_for_compare(destination);
    for other in others {
        let same_name = resolve_for_compare(other) == target;
        #[cfg(unix)]
        let same_file = same_inode(other, destination);
        #[cfg(not(unix))]
        let same_file = false;
        if same_name || same_file {
            bail!(
                "the {label} '{}' and the destination '{}' are the same file; \
                 choose another path",
                other.display(),
                destination.display()
            );
        }
    }
    Ok(())
}

/// A comparable absolute form of `path`, even when it does not exist yet.
///
/// D-296: the longest leading part of the path that exists is canonicalized,
/// and `.` and `..` in the rest are removed by name, so `sf/../sf/r.json`
/// and `sf/r.json` compare equal while `sf` does not exist yet.
pub(crate) fn resolve_for_compare(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let components: Vec<std::path::Component<'_>> = absolute.components().collect();
    // The longest prefix that canonicalizes; the root always does.
    let mut split = components.len();
    let mut base = None;
    while split > 0 {
        let prefix: PathBuf = components.iter().take(split).collect();
        if let Ok(real) = prefix.canonicalize() {
            base = Some(real);
            break;
        }
        split -= 1;
    }
    let mut out = base.unwrap_or_default();
    for component in components.iter().skip(split) {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(unix)]
fn same_inode(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// Running total of the reader's log. The reader only appends an entry or
/// lengthens the last one, so the entry count and the last length are enough
/// to find what one chunk added without scanning the whole log.
#[derive(Default)]
struct Tally {
    entries: usize,
    last_len: u64,
    bytes: u64,
}

impl Tally {
    /// Fold in what the reader logged since the last call.
    fn update(&mut self, log: &RegionLog) {
        let Ok(regions) = log.lock() else {
            return;
        };
        if let Some(last) = self.entries.checked_sub(1).and_then(|i| regions.get(i)) {
            self.bytes = self
                .bytes
                .saturating_add(last.len.saturating_sub(self.last_len));
        }
        let added: u64 = regions.iter().skip(self.entries).map(|r| r.len).sum();
        self.bytes = self.bytes.saturating_add(added);
        self.entries = regions.len();
        self.last_len = regions.last().map_or(0, |r| r.len);
    }
}

fn snapshot(log: &RegionLog) -> Vec<UnreadableRegion> {
    log.lock()
        .map(|regions| regions.clone())
        .unwrap_or_default()
}

/// Copy the source into `spec.output` as one raw file.
///
/// The image is written to `<output>.lazare-partial` and published only when
/// the copy finished, so a failed or interrupted run never leaves a partial
/// image under the output name nor replaces one. D-440: once a checkpoint was
/// saved, a stopped or failed run keeps the partial file and its state for
/// `--resume`; otherwise it removes them.
pub fn image_to_file(spec: &ImageSpec<'_>) -> Result<ImageOutcome> {
    image_to_file_as(spec, &OutputFormat::Raw)
}

/// D-448: read the whole source and hash it (SHA-256, MD5 and SHA-1),
/// writing nothing: `lazare image --hash-only`. `spec.output`, `force`,
/// `sparse` and `resume` are not used. A stop request ends it with
/// [`ImageOutcome::interrupted`] set.
pub fn hash_source(spec: &ImageSpec<'_>) -> Result<ImageOutcome> {
    ensure!(
        (MIN_CHUNK..=MAX_CHUNK).contains(&spec.chunk_size),
        "the read size must be between {MIN_CHUNK} and {MAX_CHUNK} bytes"
    );
    let plan = CopyPlan {
        offset: 0,
        hasher: Digests::new(true),
        elapsed: Duration::ZERO,
        pad_to: spec.len,
        align: 1,
        every: u64::MAX,
    };
    let done = copy_chunks(spec, plan, &mut |_| Ok(()), &mut |_, _| Ok(()))?;
    Ok(ImageOutcome {
        bytes: done.as_ref().map_or(0, |d| d.bytes),
        sha256: done.as_ref().map(|d| d.sha256.clone()).unwrap_or_default(),
        unreadable: snapshot(spec.regions),
        interrupted: done.is_none(),
        elapsed: done.as_ref().map_or(Duration::ZERO, |d| d.elapsed),
        e01: None,
        kept: None,
        resumed_at: 0,
        resumes: 0,
        md5: done.as_ref().and_then(|d| d.md5),
        sha1: done.as_ref().and_then(|d| d.sha1),
    })
}

/// Copy the source into `spec.output` in `format`, with the same partial
/// file and publish rules as [`image_to_file`].
pub fn image_to_file_as(spec: &ImageSpec<'_>, format: &OutputFormat) -> Result<ImageOutcome> {
    ensure!(
        (MIN_CHUNK..=MAX_CHUNK).contains(&spec.chunk_size),
        "the read size must be between {MIN_CHUNK} and {MAX_CHUNK} bytes"
    );
    if let OutputFormat::E01 { metadata, .. } = format {
        ensure!(!spec.sparse, "--sparse applies to a raw image only");
        ewf_write::check_output_name(spec.output)?;
        metadata.validate()?;
    }
    check_destination(spec.output, spec.force)?;
    make_parent(spec.output)?;
    let paths = resume_paths(spec.output);
    refuse_aux_over_source(spec, &paths)?;
    let _lock = resume::Lock::acquire(&paths.lock)?;
    let start = resume::start(spec, format, &paths)?;
    let resumed_at = start.offset;
    let resumes = start.resumes;
    let saver = StateSaver::new(spec, format, &paths, &start);
    let written = match format {
        OutputFormat::Raw => write_raw(spec, start, &saver),
        OutputFormat::E01 {
            compression,
            metadata,
        } => write_e01(spec, start, &saver, *compression, metadata),
    };
    let outcome = |done: Option<&Copied>, e01, kept| ImageOutcome {
        bytes: done.map_or(0, |d| d.bytes),
        sha256: done.map(|d| d.sha256.clone()).unwrap_or_default(),
        unreadable: snapshot(spec.regions),
        interrupted: done.is_none(),
        elapsed: done.map_or(Duration::ZERO, |d| d.elapsed),
        e01,
        kept,
        resumed_at,
        resumes,
        md5: done.and_then(|d| d.md5),
        sha1: done.and_then(|d| d.sha1),
    };
    match written {
        Ok(Copy::Done(done, e01)) => {
            publish(&paths.partial, spec.output, spec.force)
                .inspect_err(|_| saver.discard_if_unsaved())?;
            let _ = std::fs::remove_file(&paths.state);
            Ok(outcome(Some(&done), e01, None))
        }
        Ok(Copy::Stopped) => Ok(outcome(None, None, saver.keep_or_discard())),
        Err(error) => match saver.keep_or_discard() {
            Some(kept) => Err(error.context(format!(
                "the first {kept} bytes are kept in '{}'; run the same command with --resume \
                 to continue",
                paths.partial.display()
            ))),
            None => Err(error),
        },
    }
}

/// D-527 (P-I2): the partial copy, its state and the lock are created,
/// written, truncated or removed by a run, so none may be one of the source's
/// files (`lazare image out.lazare-partial -o out` would delete its source).
fn refuse_aux_over_source(spec: &ImageSpec<'_>, paths: &ResumePaths) -> Result<()> {
    let sources: Vec<PathBuf> = spec
        .resume
        .source_files
        .iter()
        .map(|file| file.path.clone())
        .collect();
    for aux in [&paths.partial, &paths.state, &paths.lock] {
        refuse_same_file(&sources, aux, "source").with_context(|| {
            format!(
                "the output '{}' keeps its unfinished copy in '{}'",
                spec.output.display(),
                aux.display()
            )
        })?;
    }
    Ok(())
}

/// How a copy loop ended.
enum Copy {
    /// Finished, with what the E01 writer reports.
    Done(Copied, Option<EwfSummary>),
    /// A stop request ended it.
    Stopped,
}

/// D-440: saves the resume state at each checkpoint and decides what an
/// unfinished run leaves behind.
struct StateSaver<'a> {
    paths: &'a ResumePaths,
    base: ResumeState,
    every: u64,
    keep: bool,
    started: Instant,
    earlier: Duration,
    /// Media bytes of the last saved state, if any (this run or earlier).
    saved: std::cell::Cell<Option<u64>>,
}

impl<'a> StateSaver<'a> {
    fn new(
        spec: &ImageSpec<'_>,
        format: &OutputFormat,
        paths: &'a ResumePaths,
        start: &resume::Start,
    ) -> Self {
        let base = ResumeState {
            format: resume::STATE_FORMAT.to_string(),
            version: resume::STATE_VERSION,
            tool: format!("lazare {}", env!("CARGO_PKG_VERSION")),
            source: spec.resume.source_name.to_string(),
            source_format: spec.resume.source_format.to_string(),
            size: spec.len,
            source_files: resume::stamps(spec.resume.source_files),
            output_format: format.as_str().to_string(),
            sparse: spec.sparse,
            done: 0,
            sha256: String::new(),
            unreadable: Vec::new(),
            elapsed_secs: 0.0,
            resumes: start.resumes,
            e01: None,
        };
        let every = if spec.resume.every == 0 {
            DEFAULT_CHECKPOINT
        } else {
            spec.resume.every
        };
        Self {
            paths,
            base,
            every,
            keep: spec.resume.keep,
            started: Instant::now(),
            earlier: start.elapsed,
            saved: std::cell::Cell::new((start.offset > 0).then_some(start.offset)),
        }
    }

    /// Save the state for `done` media bytes, already flushed to disk.
    fn save(
        &self,
        done: u64,
        hasher: &Sha256,
        regions: &RegionLog,
        e01: Option<ewf_write::EwfCheckpoint>,
    ) -> Result<()> {
        if !self.keep {
            return Ok(());
        }
        let mut state = self.base.clone();
        state.done = done;
        state.sha256 = hex(&hasher.clone().finalize());
        state.unreadable = snapshot(regions);
        // P-I1/D-526: saturating, whatever the earlier run recorded.
        state.elapsed_secs = self
            .earlier
            .saturating_add(self.started.elapsed())
            .as_secs_f64();
        state.e01 = e01;
        state.save(&self.paths.state)?;
        self.saved.set(Some(done));
        Ok(())
    }

    /// Keep the partial file when a state describes it, else remove it.
    fn keep_or_discard(&self) -> Option<u64> {
        let kept = self.saved.get().filter(|_| self.paths.state.exists());
        if kept.is_none() {
            let _ = std::fs::remove_file(&self.paths.partial);
            let _ = std::fs::remove_file(&self.paths.state);
        }
        kept
    }

    fn discard_if_unsaved(&self) {
        let _ = self.keep_or_discard();
    }
}

/// The raw copy (D-132), from `start`.
fn write_raw(spec: &ImageSpec<'_>, start: resume::Start, saver: &StateSaver<'_>) -> Result<Copy> {
    let sparse = spec.sparse;
    let file = std::cell::RefCell::new(start.file);
    let plan = CopyPlan {
        offset: start.offset,
        hasher: start.hasher,
        elapsed: start.elapsed,
        pad_to: spec.len,
        align: 1,
        every: saver.every,
    };
    let copied = copy_chunks(
        spec,
        plan,
        &mut |chunk: &[u8]| {
            write_chunk(&mut file.borrow_mut(), chunk, sparse).map_err(anyhow::Error::from)
        },
        &mut |done: u64, hasher: &Sha256| {
            finish_file(&mut file.borrow_mut(), spec, done)?;
            saver.save(done, hasher, spec.regions, None)
        },
    )?;
    match copied {
        Some(done) => {
            finish_file(&mut file.borrow_mut(), spec, done.bytes)?;
            Ok(Copy::Done(done, None))
        }
        None => Ok(Copy::Stopped),
    }
}

/// The E01 copy (D-138): the source padded to a whole sector, chunked and
/// compressed by [`EwfWriter`], from `start`.
fn write_e01(
    spec: &ImageSpec<'_>,
    start: resume::Start,
    saver: &StateSaver<'_>,
    compression: EwfCompression,
    metadata: &EwfMetadata,
) -> Result<Copy> {
    let out = BufWriter::with_capacity(1 << 20, start.file);
    let writer = match start.e01 {
        Some((point, replayed)) => EwfWriter::resume(out, &point, spec.len, replayed)?,
        None => {
            let salt = spec.output.as_os_str().as_encoded_bytes();
            let ewf = EwfSpec {
                len: spec.len,
                compression,
                metadata: metadata.clone(),
                acquired: crate::util::unix_timestamp(),
                set_id: ewf_write::set_identifier(salt),
            };
            EwfWriter::new(out, ewf)?
        }
    };
    let writer = std::cell::RefCell::new(writer);
    let plan = CopyPlan {
        offset: start.offset,
        hasher: start.hasher,
        elapsed: start.elapsed,
        pad_to: ewf_write::media_len(spec.len),
        align: ewf_write::CHUNK_SIZE as u64,
        every: saver.every,
    };
    let copied = copy_chunks(
        spec,
        plan,
        &mut |chunk: &[u8]| writer.borrow_mut().write(chunk),
        &mut |done: u64, hasher: &Sha256| {
            let mut writer = writer.borrow_mut();
            let point = writer.checkpoint()?;
            writer
                .out_mut()
                .get_ref()
                .sync_data()
                .context("cannot flush the image to disk")?;
            saver.save(done, hasher, spec.regions, Some(point))
        },
    )?;
    let Some(done) = copied else {
        return Ok(Copy::Stopped);
    };
    let (out, summary) = writer.into_inner().finish(&snapshot(spec.regions))?;
    let file = out
        .into_inner()
        .map_err(std::io::IntoInnerError::into_error)
        .context("cannot flush the E01 image")?;
    file.sync_all().context("cannot flush the image to disk")?;
    Ok(Copy::Done(done, Some(summary)))
}

/// Create the missing directories above `path` (mode 0700, like the scan's
/// output directory).
fn make_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::util::create_output_dir_all(parent)
            .with_context(|| format!("cannot create '{}'", parent.display()))?;
    }
    Ok(())
}

fn check_destination(output: &Path, force: bool) -> Result<()> {
    match std::fs::symlink_metadata(output) {
        Ok(meta) if meta.is_dir() => bail!("the output '{}' is a directory", output.display()),
        Ok(_) if !force => bail!(
            "the output '{}' exists; use --force to replace it",
            output.display()
        ),
        Ok(_) | Err(_) => Ok(()),
    }
}

struct Copied {
    bytes: u64,
    sha256: String,
    md5: Option<[u8; 16]>,
    sha1: Option<[u8; 20]>,
    elapsed: Duration,
}

/// Where the copy loop starts and how it checkpoints.
struct CopyPlan {
    /// Media bytes already done (a resumed copy).
    offset: u64,
    /// The hashes of those bytes.
    hasher: Digests,
    /// Time spent by earlier runs.
    elapsed: Duration,
    /// Zero padding up to here at the end (an E01 holds whole sectors).
    pad_to: u64,
    /// A checkpoint or a stop happens only at a multiple of this (an E01
    /// chunk: the writer keeps a partly filled chunk in memory).
    align: u64,
    /// Bytes between checkpoints.
    every: u64,
}

/// The copy loop: read the source, hash it and hand every chunk to `sink`,
/// save a checkpoint now and then, then add zeroes up to `pad_to`.
/// `Ok(None)` means a stop request ended it, after a last checkpoint.
fn copy_chunks(
    spec: &ImageSpec<'_>,
    plan: CopyPlan,
    sink: &mut dyn FnMut(&[u8]) -> Result<()>,
    checkpoint: &mut dyn FnMut(u64, &Sha256) -> Result<()>,
) -> Result<Option<Copied>> {
    let started = Instant::now();
    let CopyPlan {
        mut offset,
        mut hasher,
        ..
    } = plan;
    let mut buf = vec![0u8; spec.chunk_size];
    let mut tally = Tally::default();
    let mut last = (offset, Instant::now());
    while offset < spec.len {
        let stop = spec.interrupt.is_some_and(Interrupt::requested);
        let due = offset - last.0 >= plan.every || last.1.elapsed() >= CHECKPOINT_INTERVAL;
        let aligned = offset % plan.align == 0;
        if aligned && (stop || due) && offset > last.0 {
            checkpoint(offset, &hasher.sha256)?;
            last = (offset, Instant::now());
        }
        if stop && aligned {
            return Ok(None);
        }
        let mut want = usize::try_from(spec.len - offset)
            .unwrap_or(usize::MAX)
            .min(spec.chunk_size);
        if (stop || due) && !aligned {
            // Read only up to the boundary where a checkpoint can be taken.
            let to_boundary = plan.align - offset % plan.align;
            want = want.min(usize::try_from(to_boundary).unwrap_or(usize::MAX));
        }
        let chunk = buf
            .get_mut(..want)
            .context("the read buffer is smaller than the chunk")?;
        read_exact_at(spec.source, chunk, offset)
            .with_context(|| format!("cannot read the source at byte {offset}"))?;
        tally.update(spec.regions);
        ensure!(
            tally.entries <= spec.max_regions,
            "more than {} unreadable ranges by byte {offset}; this source is too damaged for \
             a single pass, use a dedicated imager such as ddrescue first",
            spec.max_regions
        );
        hasher.update(chunk);
        sink(chunk).with_context(|| format!("cannot write the image at byte {offset}"))?;
        offset += want as u64;
        if let Some(progress) = spec.progress {
            progress(offset, tally.bytes);
        }
    }
    if plan.pad_to > offset {
        let padding = vec![0u8; usize::try_from(plan.pad_to - offset).context("image padding")?];
        hasher.update(&padding);
        sink(&padding).context("cannot pad the image")?;
        offset = plan.pad_to;
    }
    let (sha256, md5, sha1) = hasher.finish();
    Ok(Some(Copied {
        bytes: offset,
        sha256,
        md5,
        sha1,
        elapsed: plan.elapsed.saturating_add(started.elapsed()),
    }))
}

fn write_chunk(file: &mut File, chunk: &[u8], sparse: bool) -> std::io::Result<()> {
    if sparse && chunk.iter().all(|&byte| byte == 0) {
        let skip = i64::try_from(chunk.len()).unwrap_or(i64::MAX);
        file.seek(SeekFrom::Current(skip)).map(|_| ())
    } else {
        file.write_all(chunk)
    }
}

fn finish_file(file: &mut File, spec: &ImageSpec<'_>, bytes: u64) -> Result<()> {
    if spec.sparse {
        // A trailing hole leaves the cursor past the data: fix the length.
        file.set_len(bytes).context("cannot set the image length")?;
    }
    file.sync_all().context("cannot flush the image to disk")
}

/// Move the finished temporary file to its name. Without `--force` the name
/// is taken with a hard link, which fails if it exists, so two runs cannot
/// both succeed; a file system without hard links falls back to a check.
fn publish(temp: &Path, output: &Path, force: bool) -> Result<()> {
    if !force {
        match std::fs::hard_link(temp, output) {
            Ok(()) => {
                let _ = std::fs::remove_file(temp);
                return sync_parent(output);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                bail!("the output '{}' appeared during the copy", output.display())
            }
            // D-533 (N-I4): no hard links here (FAT, exFAT, some network
            // file systems); an exclusive rename still never replaces a file.
            Err(_) => return rename_no_replace(temp, output),
        }
    }
    if cfg!(windows) && output.exists() {
        std::fs::remove_file(output)
            .with_context(|| format!("cannot replace '{}'", output.display()))?;
    }
    std::fs::rename(temp, output)
        .with_context(|| format!("cannot move the image to '{}'", output.display()))?;
    sync_parent(output)
}

/// D-533: move `temp` to `output` only if `output` does not exist, in one
/// step where the system has one (`renameat2(RENAME_NOREPLACE)` on Linux,
/// `RENAME_EXCL` on macOS). Elsewhere, or where the file system refuses the
/// flag, the name is checked first, which leaves a short race.
fn rename_no_replace(temp: &Path, output: &Path) -> Result<()> {
    let appeared = || anyhow::anyhow!("the output '{}' appeared during the copy", output.display());
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        match renameat_with(CWD, temp, CWD, output, RenameFlags::NOREPLACE) {
            Ok(()) => return sync_parent(output),
            Err(rustix::io::Errno::EXIST) => return Err(appeared()),
            Err(error) if no_replace_unsupported(error) => {}
            Err(error) => {
                return Err(std::io::Error::from(error))
                    .with_context(|| format!("cannot move the image to '{}'", output.display()))
            }
        }
    }
    if std::fs::symlink_metadata(output).is_ok() {
        return Err(appeared());
    }
    std::fs::rename(temp, output)
        .with_context(|| format!("cannot move the image to '{}'", output.display()))?;
    sync_parent(output)
}

/// D-642: the answers that mean the system or the file system has no
/// exclusive rename (rather than that this rename failed): an unknown flag
/// (`EINVAL`), no such call (`ENOSYS`), or a file system that refuses the flag
/// (`EOPNOTSUPP`/`ENOTSUP`, the same number on Linux, two on macOS).
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
))]
fn no_replace_unsupported(error: rustix::io::Errno) -> bool {
    use rustix::io::Errno;
    [Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP, Errno::NOTSUP].contains(&error)
}

#[cfg(unix)]
pub(crate) fn sync_parent(path: &Path) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(dir)
        .and_then(|handle| handle.sync_all())
        .with_context(|| format!("cannot flush the directory '{}'", dir.display()))
}

#[cfg(not(unix))]
pub(crate) fn sync_parent(_path: &Path) -> Result<()> {
    Ok(())
}

/// Write a map file atomically.
pub fn write_map(path: &Path, map: &ImageMap<'_>) -> Result<()> {
    make_parent(path)?;
    let (temp, mut file) = create_private_temp(path)?;
    let written = serde_json::to_writer_pretty(&mut file, map)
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
    // D-205: flush the directory so the new map name survives a crash.
    sync_parent(path)
}

/// Refuse a map path that would fail or clobber, before a long copy starts.
pub fn check_map_path(path: &Path, force: bool) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => bail!("the map path '{}' is a directory", path.display()),
        Ok(_) if !force => bail!(
            "the map '{}' exists; use --force to replace it",
            path.display()
        ),
        _ => {}
    }
    // D-787: a parent that is missing or is not a directory is refused here
    // too; it used to skip the probe, so the copy ran to the end and only the
    // map then failed.
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        match std::fs::metadata(dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => bail!(
                "the map path '{}' is inside '{}', which is not a directory",
                path.display(),
                dir.display()
            ),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot use '{}', the directory of the map path",
                        dir.display()
                    )
                })
            }
        }
    }
    // Prove now that the directory takes a new file, not after hours of copying.
    let (temp, file) = create_private_temp(path)?;
    drop(file);
    let _ = std::fs::remove_file(&temp);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// D-642: a file system that refuses `RENAME_NOREPLACE` with
    /// `EOPNOTSUPP` takes the checked fallback instead of failing the publish.
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))]
    #[test]
    fn d642_a_refused_exclusive_rename_falls_back() {
        use rustix::io::Errno;
        for errno in [Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP, Errno::NOTSUP] {
            assert!(no_replace_unsupported(errno), "{errno:?}");
        }
        for errno in [Errno::EXIST, Errno::ACCESS, Errno::IO, Errno::XDEV] {
            assert!(!no_replace_unsupported(errno), "{errno:?}");
        }
    }

    #[test]
    fn d533_the_fallback_rename_never_replaces_an_output() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("t.partial");
        let output = dir.path().join("t.raw");
        std::fs::write(&temp, b"new").unwrap();
        std::fs::write(&output, b"someone else's").unwrap();
        let error = rename_no_replace(&temp, &output).unwrap_err().to_string();
        assert!(error.contains("appeared during the copy"), "{error}");
        assert_eq!(std::fs::read(&output).unwrap(), b"someone else's");
        std::fs::remove_file(&output).unwrap();
        rename_no_replace(&temp, &output).unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), b"new");
        assert!(!temp.exists());
    }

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

    fn log() -> RegionLog {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn region(offset: u64, len: u64) -> UnreadableRegion {
        UnreadableRegion {
            offset,
            len,
            reason: "read error (Other)".into(),
            detail: None,
        }
    }

    fn spec<'a>(
        source: &'a dyn ImageSource,
        regions: &'a RegionLog,
        out: &'a Path,
    ) -> ImageSpec<'a> {
        ImageSpec {
            source,
            regions,
            len: source.len(),
            output: out,
            force: false,
            sparse: false,
            chunk_size: MIN_CHUNK,
            max_regions: MAX_REGIONS,
            interrupt: None,
            progress: None,
            resume: ResumeSpec::fresh(),
            md5_sha1: false,
        }
    }

    #[test]
    fn the_tally_follows_appends_and_merges_into_the_last_entry() {
        let regions = log();
        let mut tally = Tally::default();
        tally.update(&regions);
        assert_eq!((tally.entries, tally.bytes), (0, 0));
        regions.lock().unwrap().push(region(0, 512));
        tally.update(&regions);
        assert_eq!((tally.entries, tally.bytes), (1, 512));
        // The reader lengthens the last entry and appends another.
        regions.lock().unwrap()[0].len = 1024;
        regions.lock().unwrap().push(region(8192, 512));
        tally.update(&regions);
        assert_eq!((tally.entries, tally.bytes), (2, 1024 + 512));
        tally.update(&regions);
        assert_eq!(
            tally.bytes,
            1024 + 512,
            "an update with nothing new adds nothing"
        );
        let total: u64 = regions.lock().unwrap().iter().map(|r| r.len).sum();
        assert_eq!(tally.bytes, total);
    }

    #[test]
    fn a_plain_copy_is_identical_and_hashed() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let out = dir.path().join("sub/image.raw");
        let regions = log();
        let source = Mem(data.clone());
        let outcome = image_to_file(&spec(&source, &regions, &out)).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data);
        assert_eq!(outcome.sha256, crate::util::sha256_hex(&data));
        assert_eq!(outcome.bytes, data.len() as u64);
        assert!(outcome.unreadable.is_empty() && !outcome.interrupted);
        let again = image_to_file(&spec(&source, &regions, &out))
            .unwrap_err()
            .to_string();
        assert!(again.contains("--force"), "{again}");
        assert_eq!(std::fs::read_dir(out.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn a_stop_request_publishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("image.raw");
        let interrupt = Interrupt::new();
        interrupt.request();
        let source = Mem(vec![7u8; 100_000]);
        let regions = log();
        let outcome = image_to_file(&ImageSpec {
            interrupt: Some(&interrupt),
            ..spec(&source, &regions, &out)
        })
        .unwrap();
        assert!(outcome.interrupted);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// A source that behaves like the real reader for a bad range: it
    /// zero-fills the overlap and logs it, as `PolicySource` does.
    struct Damaged {
        data: Vec<u8>,
        bad: std::ops::Range<usize>,
        regions: RegionLog,
    }

    impl ImageSource for Damaged {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let start = usize::try_from(offset).unwrap();
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            let (lo, hi) = (self.bad.start.max(start), self.bad.end.min(start + n));
            if lo < hi {
                buf[lo - start..hi - start].fill(0);
                crate::image::record_unreadable_detail(
                    &self.regions,
                    lo as u64,
                    (hi - lo) as u64,
                    "read error (Other)",
                    None,
                );
            }
            Ok(n)
        }
    }

    fn damaged(bad: std::ops::Range<usize>) -> (Damaged, Vec<u8>) {
        let data: Vec<u8> = (0..40_000u32).map(|i| (i % 239) as u8 | 1).collect();
        let source = Damaged {
            data: data.clone(),
            bad,
            regions: log(),
        };
        (source, data)
    }

    #[test]
    fn a_damaged_range_is_zero_filled_listed_once_and_hashed_as_written() {
        let dir = tempfile::tempdir().unwrap();
        // The range crosses a chunk boundary (8192), so two reads log it.
        let (source, data) = damaged(7_680..9_216);
        let out = dir.path().join("image.raw");
        let seen = std::cell::Cell::new((0u64, 0u64));
        let progress = |done: u64, bad: u64| seen.set((done, bad));
        let outcome = image_to_file(&ImageSpec {
            progress: Some(&progress),
            ..spec(&source, &source.regions, &out)
        })
        .unwrap();
        let image = std::fs::read(&out).unwrap();
        let mut expected = data;
        expected[7_680..9_216].fill(0);
        assert_eq!(image, expected);
        assert_eq!(outcome.unreadable.len(), 1, "{:?}", outcome.unreadable);
        assert_eq!(
            (outcome.unreadable[0].offset, outcome.unreadable[0].len),
            (7_680, 1_536)
        );
        assert_eq!(outcome.unreadable_bytes(), 1_536);
        assert_eq!(outcome.sha256, crate::util::sha256_hex(&image));
        assert_eq!(seen.get(), (40_000, 1_536), "the last progress call");
    }

    #[test]
    fn too_many_unreadable_ranges_stop_the_copy_and_publish_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // One range per chunk read: 4 ranges, cap 3.
        struct Scattered(Damaged);
        impl ImageSource for Scattered {
            fn len(&self) -> u64 {
                self.0.len()
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
                crate::image::record_unreadable_detail(
                    &self.0.regions,
                    offset,
                    1,
                    &format!("bad at {offset}"),
                    None,
                );
                self.0.read_at(offset, buf)
            }
        }
        let (inner, _) = damaged(0..0);
        let source = Scattered(inner);
        let out = dir.path().join("image.raw");
        let error = image_to_file(&ImageSpec {
            len: 4 * MIN_CHUNK as u64,
            max_regions: 3,
            ..spec(&source, &source.0.regions, &out)
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("too damaged"), "{error}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
