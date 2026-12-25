//! Additional read-only image sources.
//!
//! `Lazare` historically read a single raw file.  This module keeps that path
//! byte-for-byte identical while adding the evidence containers requested by
//! B-04.  Every implementation is an [`ImageSource`], so filesystem detection
//! and carving never need to know which container was opened.

// H-11: hostile container fields must be handled with checked access.
#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

pub(crate) mod e01;
mod free_stream;
mod split;
mod vhd;
mod vmdk;

/// Hidden fixture builders shared by fuzz targets and parser property tests.
// H-11: fixture-only builders use fixed slices and infallible test data; the
// production parsers above remain subject to the deny list.
// D-147: compiled only for tests and the `fuzzing` feature, never in release.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
pub mod fuzz_support;

use crate::io::{read_vec_at, ImageSource, RawFile};
use crate::util::file_identity;
use anyhow::{anyhow, bail, Context, Result};
use clap::ValueEnum;
use serde::Serialize;
use std::any::Any;
use std::io::{self, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
#[cfg(feature = "test-hooks")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::NamedTempFile;

pub(crate) use e01::existing_second_segment;
pub use e01::{E01Image, StoredHashes, MAX_OPEN_SEGMENTS};
pub use free_stream::FreeStreamSource;
pub use split::SplitRaw;
pub use vhd::VhdImage;
pub use vmdk::VmdkImage;

/// Test-only image-open panic seam, present only with the `test-hooks`
/// feature (D-143, LZ-11).
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub static TEST_PANIC_IN_OPEN: AtomicBool = AtomicBool::new(false);

/// Enable or disable the hidden image-open panic seam.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn set_test_panic_in_open(enabled: bool) {
    TEST_PANIC_IN_OPEN.store(enabled, Ordering::SeqCst);
}

fn parser_panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// How to react when a byte range of the image cannot be read (A-08, H-22).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnReadError {
    /// Stop and fail at the first unreadable range.
    Abort,
    /// Treat the unreadable bytes as `0x00` and record the region.
    ZeroFill,
    /// Skip candidates that need the unreadable bytes.
    Skip,
}

#[allow(clippy::derivable_impls)]
impl Default for OnReadError {
    fn default() -> Self {
        Self::ZeroFill
    }
}

/// Whether a dynamic VHD's sector bitmap is honoured (H-36, §9 Q15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VhdSectorBitmap {
    /// Read block data as-is, ignoring the sector bitmap.
    Ignore,
    /// Return zeroes for sectors whose bitmap bit is clear (VHD spec).
    Honour,
}

#[allow(clippy::derivable_impls)]
impl Default for VhdSectorBitmap {
    fn default() -> Self {
        Self::Ignore
    }
}

/// A byte range that could not be read from the source, with the reason.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct UnreadableRegion {
    /// Start offset of the unreadable region.
    pub offset: u64,
    /// Length of the unreadable region in bytes.
    pub len: u64,
    /// Stable failure key, without the request offset (H-36).
    pub reason: String,
    /// First human-readable failure text for this merged region (H-36).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub detail: Option<String>,
}

/// A container-level warning raised while opening an image (H-36).
#[derive(Debug, Clone)]
pub struct OpenWarning {
    /// Stable warning code.
    pub code: String,
    /// Human-readable explanation.
    pub message: String,
}

/// Shared log of unreadable ranges discovered while reading an image.
pub type RegionLog = Arc<Mutex<Vec<UnreadableRegion>>>;

/// Record a failure with a stable key and keep the first full error text.
///
/// Coalescing uses the key, not a formatted offset, so consecutive damaged
/// sectors or chunks merge into one range even when their request offsets
/// differ (H-36). Arithmetic is checked; an overflowing range starts a new
/// entry rather than wrapping.
pub(crate) fn record_unreadable_detail(
    log: &RegionLog,
    offset: u64,
    len: u64,
    reason: &str,
    detail: Option<&str>,
) {
    if let Ok(mut regions) = log.lock() {
        if regions.len() >= MAX_LOGGED_REGIONS {
            if let Some(last) = regions.last_mut() {
                fold_into(last, offset, len);
                return;
            }
        }
        if let Some(last) = regions.last_mut() {
            let contiguous = last
                .offset
                .checked_add(last.len)
                .is_some_and(|end| end == offset);
            if contiguous && last.reason == reason {
                if let Some(total) = last.len.checked_add(len) {
                    last.len = total;
                    if last.detail.is_none() {
                        last.detail = detail.map(str::to_string);
                    }
                    return;
                }
            }
        }
        regions.push(UnreadableRegion {
            offset,
            len,
            reason: reason.to_string(),
            detail: detail.map(str::to_string),
        });
    }
}

/// D-538 (R1): most entries the unreadable-region log holds. Imaging stops
/// past [`crate::imaging::MAX_REGIONS`] ranges, which is one fewer, so it
/// still sees the overflow; a scan, which has no such stop, keeps reading and
/// folds every further range into the last entry instead of growing the log
/// without bound.
pub(crate) const MAX_LOGGED_REGIONS: usize = (1 << 20) + 1;

/// The reason of the entry that further ranges are folded into.
pub(crate) const FOLDED_REASON: &str = "many_unreadable_ranges";

/// Fold one more unreadable range into `last`, which then spans both. The
/// span may include readable bytes between them, so the log errs towards
/// calling bytes unreadable, never the other way. The detail counts the
/// ranges folded in.
fn fold_into(last: &mut UnreadableRegion, offset: u64, len: u64) {
    let folded = if last.reason == FOLDED_REASON {
        last.detail
            .as_deref()
            .and_then(|d| d.split_once(' '))
            .and_then(|(n, _)| n.parse::<u64>().ok())
            .unwrap_or(1)
    } else {
        1
    };
    let start = last.offset.min(offset);
    let end = last
        .offset
        .saturating_add(last.len)
        .max(offset.saturating_add(len));
    last.offset = start;
    last.len = end - start;
    last.reason = FOLDED_REASON.to_string();
    last.detail = Some(format!(
        "{} unreadable ranges folded into this entry, which spans them all, because the log keeps at most {MAX_LOGGED_REGIONS} entries",
        folded.saturating_add(1)
    ));
}

const _: () = assert!(MAX_LOGGED_REGIONS > crate::imaging::MAX_REGIONS);

const READ_ERROR_SECTOR: u64 = 512;
/// Largest sector size a source may report for the re-read loop.
const MAX_READ_ERROR_SECTOR: u64 = 64 * 1024;

/// Applies `--on-read-error` to sources that do not implement it themselves.
///
/// E01 already knows its chunk boundaries, so it is not wrapped. Raw and split
/// sources are retried one sector at a time: good sectors keep their bytes,
/// bad sectors become zeroes (or are recorded and skipped/aborted).
struct PolicySource {
    inner: Box<dyn ImageSource>,
    policy: OnReadError,
    regions: RegionLog,
    /// Extra attempts for a sector that failed to read (D-132); 0 for `scan`
    /// and `info`, which keep the single sector retry.
    retries: u32,
}

impl PolicySource {
    fn new(inner: Box<dyn ImageSource>, policy: OnReadError, regions: RegionLog) -> Self {
        Self {
            inner,
            policy,
            regions,
            retries: 0,
        }
    }

    fn with_retries(mut self, retries: u32) -> Self {
        self.retries = retries;
        self
    }

    /// Read one sector-sized range, trying again up to `retries` more times.
    /// Only a complete read counts; the buffer holds the last attempt.
    fn read_sector(&self, offset: u64, buf: &mut [u8]) -> bool {
        let want = buf.len();
        (0..=self.retries).any(|_| matches!(self.inner.read_at(offset, buf), Ok(n) if n == want))
    }

    /// The re-read granularity: the inner source's sector size (4096 on a
    /// 4Kn disk opened as a device), never less than 512 bytes.
    fn retry_sector(&self) -> u64 {
        let size = self.inner.sector_size();
        if size.is_power_of_two() && (READ_ERROR_SECTOR..=MAX_READ_ERROR_SECTOR).contains(&size) {
            size
        } else {
            READ_ERROR_SECTOR
        }
    }

    fn handle_error(&self, offset: u64, buf: &mut [u8], error: &io::Error) -> io::Result<usize> {
        // H-36: the coalescing key is stable and offset-free; the first full
        // error text is kept separately.
        let key = format!("read error ({:?})", error.kind());
        let detail = format!("read error at byte {offset}: {error}");
        // D-135 (review bug 7): every policy re-reads the failed range one
        // sector at a time, with `--retries` extra attempts per sector, so a
        // transient error is read away under `abort` too.  `abort` then stops
        // at the first sector that stays unreadable and records that sector
        // alone, instead of the whole chunk the first error came from.
        buf.fill(0);
        let sector_size = self.retry_sector();
        let end = offset.saturating_add(buf.len() as u64);
        let mut cursor = offset;
        let mut sector = vec![0u8; usize::try_from(sector_size).unwrap_or(512)];
        while cursor < end {
            let sector_start = cursor / sector_size * sector_size;
            let sector_end = sector_start.saturating_add(sector_size).min(end);
            let lo = cursor.max(sector_start);
            let hi = sector_end;
            let want = (hi - lo) as usize;
            let tmp = sector.get_mut(..want).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "read-error sector slice")
            })?;
            if self.read_sector(lo, tmp) {
                let from = (lo - offset) as usize;
                let end = from.checked_add(want).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "read-error range")
                })?;
                buf.get_mut(from..end)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "read-error destination")
                    })?
                    .copy_from_slice(tmp);
            } else if self.policy == OnReadError::Abort {
                let detail = format!("read error at byte {lo}: {error}");
                record_unreadable_detail(&self.regions, lo, want as u64, &key, Some(&detail));
                return Err(io::Error::new(
                    error.kind(),
                    format!("read aborted: {detail}"),
                ));
            } else {
                record_unreadable_detail(&self.regions, lo, want as u64, &key, Some(&detail));
            }
            cursor = hi;
        }
        Ok(buf.len())
    }
}

impl ImageSource for PolicySource {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn set_cache_bytes(&self, bytes: u64) {
        self.inner.set_cache_bytes(bytes);
    }

    fn cache_bytes(&self) -> u64 {
        self.inner.cache_bytes()
    }

    fn retained_bytes(&self, readers: usize) -> u64 {
        self.inner.retained_bytes(readers)
    }

    fn sector_size(&self) -> u64 {
        self.inner.sector_size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let source_len = self.inner.len();
        match self.inner.read_at(offset, buf) {
            Ok(n) if n == buf.len() => Ok(n),
            Ok(n) => {
                // H-36: a declared-length source that returns a short read
                // before its logical end has an unreadable tail.  A short
                // read that reaches the logical end is a normal EOF.
                let tail_offset = offset.checked_add(n as u64).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "read-error offset")
                })?;
                if tail_offset >= source_len {
                    return Ok(n);
                }
                let tail = buf
                    .get_mut(n..)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "read-error tail"))?;
                let readable = (source_len - tail_offset).min(tail.len() as u64) as usize;
                let tail = tail
                    .get_mut(..readable)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "read-error tail"))?;
                let error = io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!(
                        "source returned {n} of {} bytes before the declared end",
                        n + tail.len()
                    ),
                );
                let filled = self.handle_error(tail_offset, tail, &error)?;
                n.checked_add(filled)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "read-error length"))
            }
            Err(error) => self.handle_error(offset, buf, &error),
        }
    }
}

/// Explicit image container selection for `info` and `scan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InputFormat {
    /// Detect from magic bytes and the file name.
    Auto,
    /// Single raw/DD image.
    Raw,
    /// Concatenated raw segment files (`.001`, `.002`, ...).
    Split,
    /// Expert Witness Compression Format (`.E01`, `.E02`, ...).
    E01,
    /// Virtual Hard Disk, fixed or dynamic.
    Vhd,
    /// `VMware` virtual disk descriptor with flat or sparse extents.
    Vmdk,
    /// Read the image from standard input into a temporary spool file.
    Stdin,
}

impl InputFormat {
    /// Stable report value for this container format.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Raw => "raw",
            Self::Split => "split",
            Self::E01 => "e01",
            Self::Vhd => "vhd",
            Self::Vmdk => "vmdk",
            Self::Stdin => "stdin",
        }
    }
}

/// One physical file backing an image, as recorded in `input.files[]`.
#[derive(Debug, Clone, Serialize)]
pub struct SourceFile {
    /// Source file path.
    pub path: PathBuf,
    /// Source file size in bytes.
    pub size: u64,
    /// Source modification time as Unix seconds.
    pub modified_unix: Option<u64>,
}

/// Size and mtime snapshot of every file backing an opened image.
///
/// Multi-segment containers have a logical length that differs from the size
/// of any one backing file.  The snapshot therefore tracks the backing files,
/// not the logical image length, so `IMAGE_MODIFIED` stays false for a stable
/// E01/VHD/VMDK/split source.
#[derive(Debug, Clone)]
pub struct SourceIdentity {
    paths: Vec<PathBuf>,
    files: Vec<SourceFile>,
    size: u64,
    mtime: Option<u64>,
}

impl SourceIdentity {
    /// Observe all backing files before the scan starts.
    pub fn observe(paths: Vec<PathBuf>) -> Result<Self> {
        if paths.is_empty() {
            bail!("image source has no backing files");
        }
        let files = measure_files(&paths)?;
        let mut size = 0u64;
        let mut mtime = None;
        for file in &files {
            size = size
                .checked_add(file.size)
                .context("backing-file size overflow")?;
            if file.modified_unix > mtime {
                mtime = file.modified_unix;
            }
        }
        Ok(Self {
            paths,
            files,
            size,
            mtime,
        })
    }

    /// Per-file sizes and mtimes recorded when the image was opened.
    pub fn files(&self) -> &[SourceFile] {
        &self.files
    }

    /// Aggregate backing-file size recorded at open time.
    pub fn initial_size(&self) -> u64 {
        self.size
    }

    /// Mtime recorded at open time for the report's `modified_unix` field.
    pub fn initial_mtime(&self) -> Option<u64> {
        self.mtime
    }

    /// Current aggregate size, newest mtime, and whether all files are readable.
    pub fn current(&self) -> (u64, Option<u64>, bool) {
        measure(&self.paths)
    }
}

fn measure(paths: &[PathBuf]) -> (u64, Option<u64>, bool) {
    let mut size = 0u64;
    let mut mtime = None;
    let mut ok = true;
    for path in paths {
        match file_identity(path) {
            Ok((file_size, file_mtime)) => {
                match size.checked_add(file_size) {
                    Some(total) => size = total,
                    None => ok = false,
                }
                if file_mtime > mtime {
                    mtime = file_mtime;
                }
            }
            Err(_) => ok = false,
        }
    }
    (size, mtime, ok)
}

fn measure_files(paths: &[PathBuf]) -> Result<Vec<SourceFile>> {
    paths
        .iter()
        .map(|path| {
            let (size, modified_unix) = file_identity(path)?;
            Ok(SourceFile {
                path: path.clone(),
                size,
                modified_unix,
            })
        })
        .collect()
}

/// An opened image plus the metadata the CLI needs for reporting.
///
/// The temporary file guard is kept alive for stdin even though the scanner
/// only sees the source trait object; dropping it early would unlink the spool
/// underneath an open file handle on some platforms.
pub struct OpenedImage {
    /// Opened image source implementation.
    pub source: Box<dyn ImageSource>,
    /// Logical image length in bytes.
    pub len: u64,
    /// Display name/path for reports.
    pub display: String,
    /// Identity metadata captured at open time.
    pub identity: Option<SourceIdentity>,
    /// Detected container format.
    pub format: InputFormat,
    /// Byte ranges that could not be read (H-22).  Filled by container
    /// readers and copied into the scan report by the CLI.
    pub unreadable_regions: RegionLog,
    /// Container-level warnings raised while opening the image (H-36).
    pub warnings: Vec<OpenWarning>,
    /// D-447: the MD5/SHA-1 an E01 stores for its media (empty otherwise;
    /// boxed to keep this struct small).
    pub stored_hashes: Box<StoredHashes>,
    _temp_guard: Option<NamedTempFile>,
}

/// Open `path` as a read-only image source.
///
/// A path equal to `-` always means stdin.  With [`InputFormat::Auto`] the
/// remaining containers are identified by magic bytes; the file name is only
/// used for split raw and E01 segment discovery.  An explicit format bypasses
/// detection so unusual files can still be opened as raw.
pub fn open_image(path: &Path, format: InputFormat) -> Result<OpenedImage> {
    open_image_with_options(path, format, &OpenOptions::default())
}

/// Default `--max-container-sections`: one million section descriptors per
/// segment is far above a real acquisition and bounds a hostile open (H-55).
pub const DEFAULT_MAX_CONTAINER_SECTIONS: usize = 1 << 20;

/// L8/D-125: opening a container was ended by the caller's
/// [`ContainerLimits::stop`] check (SIGINT or an expired `--time-budget`), not
/// by a malformed image. A typed error lets the CLI answer with the exit
/// status of the stop instead of the generic runtime error (exit 1).
#[derive(Debug)]
pub struct OpenStopped;

impl std::fmt::Display for OpenStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("opening the image was interrupted")
    }
}

impl std::error::Error for OpenStopped {}

/// H-55: hard limits for container metadata parsing. A hostile table can
/// otherwise declare millions of chunks and reserve more memory than the user
/// allowed with `--max-memory`.
pub struct ContainerLimits {
    /// Maximum section descriptors in one container segment (0 = unlimited).
    pub max_sections: usize,
    /// Maximum bytes of container metadata (E01 chunk tables, VHD and VMDK
    /// tables), usually what `--max-memory` leaves. D-789: 0 sets no byte
    /// budget, but it is not unlimited: each reader then applies its own
    /// fixed ceiling (a chunk count for E01, the `fallback` that
    /// `check_metadata` is given for VHD and VMDK).
    pub max_bytes: u64,
    /// Cooperative stop check polled while opening (SIGINT / time budget).
    pub stop: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

impl Default for ContainerLimits {
    fn default() -> Self {
        Self {
            max_sections: DEFAULT_MAX_CONTAINER_SECTIONS,
            max_bytes: 0,
            stop: None,
        }
    }
}

impl ContainerLimits {
    /// True once the caller's cooperative stop check fired.
    pub(crate) fn stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| stop())
    }

    /// D-143 (LZ-01/LZ-02): VHD and VMDK metadata is charged against
    /// `max_bytes` before it is read, as E01 chunk tables are (H-55). With no
    /// byte budget, `fallback` is the absolute ceiling.
    pub(crate) fn check_metadata(&self, what: &str, bytes: u64, fallback: u64) -> Result<()> {
        let (limit, name) = if self.max_bytes == 0 {
            (fallback, "the container metadata limit")
        } else {
            (self.max_bytes, "--max-memory")
        };
        if bytes > limit {
            bail!(
                "{what} needs {} (> {name} {})",
                crate::util::human_size(bytes),
                crate::util::human_size(limit)
            );
        }
        Ok(())
    }
}

/// Options controlling how an image is opened (H-11, H-13, H-22).
pub struct OpenOptions {
    /// Allow container extents that reference external files.
    pub allow_external_extents: bool,
    /// Policy for unreadable sectors/chunks.
    pub on_read_error: OnReadError,
    /// Maximum bytes spooled from stdin; 0 means unlimited.
    pub max_stdin_bytes: u64,
    /// Optional spool directory for container materialization.
    pub spool_dir: Option<PathBuf>,
    /// Dynamic VHD sector-bitmap policy (default: ignore until Q15).
    pub vhd_sector_bitmap: VhdSectorBitmap,
    /// Container metadata limits (H-55).
    pub container: ContainerLimits,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            allow_external_extents: false,
            on_read_error: OnReadError::ZeroFill,
            max_stdin_bytes: 0,
            spool_dir: None,
            vhd_sector_bitmap: VhdSectorBitmap::Ignore,
            container: ContainerLimits::default(),
        }
    }
}

/// Open an image with the supplied options.  The default [`open_image`] never
/// allows external VMDK extents and zero-fills unreadable regions.
pub fn open_image_with_options(
    path: &Path,
    format: InputFormat,
    options: &OpenOptions,
) -> Result<OpenedImage> {
    open_guarded(path, format, options, 0)
}

/// Like [`open_image_with_options`], and a raw, split, VHD or VMDK source
/// tries a sector that fails to read up to `read_retries` more times before it
/// is zero-filled and recorded (`lazare image --retries`, D-132). An E01 chunk
/// that fails its checksum is deterministic and is not retried.
pub fn open_image_with_read_retries(
    path: &Path,
    format: InputFormat,
    options: &OpenOptions,
    read_retries: u32,
) -> Result<OpenedImage> {
    open_guarded(path, format, options, read_retries)
}

fn open_guarded(
    path: &Path,
    format: InputFormat,
    options: &OpenOptions,
    read_retries: u32,
) -> Result<OpenedImage> {
    // D-170: opening a directory fails with a bare OS error that names no
    // path; say which argument was wrong and what is expected instead.
    if path != Path::new("-") && std::fs::metadata(path).is_ok_and(|meta| meta.is_dir()) {
        bail!(
            "'{}' is a directory; give a disk image file or a device",
            path.display()
        );
    }
    // A malformed container must produce a typed error, never an unwind that
    // escapes the CLI. The closure is unwind-safe by construction: it only
    // builds owned values and returns them after all parsers have finished.
    catch_unwind(AssertUnwindSafe(|| {
        open_image_inner(path, format, options, read_retries)
    }))
    .map_err(|payload| {
        anyhow!(
            "image parser panicked: {}",
            parser_panic_message(payload.as_ref())
        )
    })?
}

/// Describe a missing split segment before the first gap (H-36).
fn split_gap_warning(image: &SplitRaw, path: &Path) -> Option<OpenWarning> {
    let missing = image.missing_segments();
    if missing.is_empty() {
        return None;
    }
    let last = image
        .source_paths()
        .last()
        .map_or_else(|| path.display().to_string(), |p| p.display().to_string());
    let join = |numbers: &[u64]| {
        numbers
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    // D-223 (Low 22): segments below the first one present come first.
    let first = image.first_segment();
    let split = missing.partition_point(|&n| n < first);
    let (leading, gaps) = missing.split_at(split);
    let mut parts = Vec::new();
    if !leading.is_empty() {
        parts.push(format!(
            "split image starts at segment {first}; segment number(s) {} before it are \
             missing, so offsets are counted from segment {first}, not from the disk start",
            join(leading)
        ));
    }
    if !gaps.is_empty() {
        parts.push(format!(
            "split image is missing segment number(s) {}; \
             reading segments up to the gap (last: {last}) and \
             ignoring any later segments",
            join(gaps)
        ));
    }
    Some(OpenWarning {
        code: "SPLIT_SEGMENT_GAP".to_string(),
        message: parts.join("; "),
    })
}

fn open_image_inner(
    path: &Path,
    format: InputFormat,
    options: &OpenOptions,
    read_retries: u32,
) -> Result<OpenedImage> {
    #[cfg(feature = "test-hooks")]
    if TEST_PANIC_IN_OPEN.load(Ordering::SeqCst) {
        panic!("test-only panic injected in image open");
    }
    if path == Path::new("-") {
        if !matches!(format, InputFormat::Auto | InputFormat::Stdin) {
            bail!("an explicit container cannot be used with stdin; use auto or stdin");
        }
        return open_stdin(options, format);
    }
    if format == InputFormat::Stdin {
        bail!("--input-format stdin requires the image path '-'");
    }

    let probe = RawFile::open(path)?;
    let len = probe.len();
    let mut notices = Vec::new();
    let chosen = if format == InputFormat::Auto {
        detect_with_policy(path, &probe, len, options.on_read_error, &mut notices)?
    } else {
        format
    };

    let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
    let mut stored_hashes = Box::<StoredHashes>::default();
    let (source, len, paths): (Box<dyn ImageSource>, u64, Vec<PathBuf>) = match chosen {
        InputFormat::Auto => unreachable!("auto was resolved above"),
        InputFormat::Raw => (
            Box::new(
                PolicySource::new(Box::new(probe), options.on_read_error, Arc::clone(&regions))
                    .with_retries(read_retries),
            ),
            len,
            vec![path.to_path_buf()],
        ),
        InputFormat::Split => {
            let image = SplitRaw::open(path)?;
            if let Some(warning) = split_gap_warning(&image, path) {
                notices.push(warning);
            }
            let len = image.len();
            let paths = image.source_paths();
            (
                Box::new(
                    PolicySource::new(Box::new(image), options.on_read_error, Arc::clone(&regions))
                        .with_retries(read_retries),
                ),
                len,
                paths,
            )
        }
        InputFormat::E01 => {
            // E01 applies `--on-read-error` itself at chunk granularity; a
            // second wrapper would record the same failure twice (H-36).
            let image = E01Image::open_with_limits(
                path,
                options.on_read_error,
                Arc::clone(&regions),
                &options.container,
            )?;
            for message in image.warnings() {
                notices.push(OpenWarning {
                    code: "E01_UNNAMED_SEGMENT".to_string(),
                    message: message.clone(),
                });
            }
            let len = image.len();
            let paths = image.source_paths();
            stored_hashes = Box::new(image.stored_hashes().clone());
            (Box::new(image), len, paths)
        }
        InputFormat::Vhd => {
            let image =
                VhdImage::open_with_limits(path, options.vhd_sector_bitmap, &options.container)?;
            let len = image.len();
            let paths = image.source_paths();
            (
                Box::new(
                    PolicySource::new(Box::new(image), options.on_read_error, Arc::clone(&regions))
                        .with_retries(read_retries),
                ),
                len,
                paths,
            )
        }
        InputFormat::Vmdk => {
            let image = VmdkImage::open_with_limits(
                path,
                options.allow_external_extents,
                &options.container,
            )?;
            let len = image.len();
            let paths = image.source_paths();
            (
                Box::new(
                    PolicySource::new(Box::new(image), options.on_read_error, Arc::clone(&regions))
                        .with_retries(read_retries),
                ),
                len,
                paths,
            )
        }
        InputFormat::Stdin => bail!("stdin cannot be opened from a path"),
    };
    let identity = SourceIdentity::observe(paths)?;

    Ok(OpenedImage {
        source,
        len,
        display: path.display().to_string(),
        identity: Some(identity),
        format: chosen,
        unreadable_regions: regions,
        warnings: notices,
        stored_hashes,
        _temp_guard: None,
    })
}

fn open_stdin(options: &OpenOptions, format: InputFormat) -> Result<OpenedImage> {
    let mut temp = match &options.spool_dir {
        Some(dir) => NamedTempFile::new_in(dir).context("cannot create stdin spool file")?,
        None => NamedTempFile::new().context("cannot create stdin spool file")?,
    };
    let mut stdin = io::stdin().lock();
    let copied = if options.max_stdin_bytes > 0 {
        // H-36: `+ 1` is checked so u64::MAX is a typed error, not an
        // overflow panic in the release profile.
        let probe = options.max_stdin_bytes.checked_add(1).with_context(|| {
            format!(
                "--max-stdin-bytes {} is too large to probe",
                options.max_stdin_bytes
            )
        })?;
        let mut limited = stdin.take(probe);
        io::copy(&mut limited, &mut temp).context("cannot read image from stdin")?
    } else {
        io::copy(&mut stdin, &mut temp).context("cannot read image from stdin")?
    };
    if options.max_stdin_bytes > 0 && copied > options.max_stdin_bytes {
        bail!(
            "stdin image exceeds --max-stdin-bytes ({})",
            options.max_stdin_bytes
        );
    }
    temp.flush().context("cannot flush stdin spool file")?;
    let len = temp
        .as_file()
        .metadata()
        .context("cannot stat stdin spool file")?
        .len();
    if len == 0 {
        bail!("stdin image is empty");
    }
    let source = RawFile::open(temp.path())?;
    // D-794: stdin is read as raw data, so a container there is refused too.
    if format == InputFormat::Auto {
        if let Some(found) = detect_container(Path::new("-"), &source, len)? {
            bail!(
                "stdin holds a {} image and a container cannot be read from stdin; save it to a \
                 file and pass its path, or pass --input-format stdin to read its bytes as raw \
                 data",
                found.as_str().to_uppercase()
            );
        }
    }
    Ok(OpenedImage {
        source: Box::new(source),
        len,
        display: "-".to_string(),
        identity: None,
        format: InputFormat::Stdin,
        unreadable_regions: Arc::new(Mutex::new(Vec::new())),
        warnings: Vec::new(),
        stored_hashes: Box::default(),
        _temp_guard: Some(temp),
    })
}

fn vhd_footer_checksum_valid(footer: &[u8]) -> bool {
    if footer.len() < 512 {
        return false;
    }
    let mut sum: u32 = 0;
    for (i, b) in footer.iter().enumerate() {
        if (64..68).contains(&i) {
            continue;
        }
        sum = sum.wrapping_add(u32::from(*b));
    }
    let expected = !sum;
    field::<4>(footer, 64, "VHD footer checksum")
        .is_ok_and(|bytes| u32::from_be_bytes(bytes) == expected)
}

fn looks_like_vmdk_descriptor(prefix: &[u8]) -> bool {
    if !prefix.windows(20).any(|w| w == b"# Extent description") {
        return false;
    }
    // Require additional VMDK descriptor markers to avoid false positives on
    // arbitrary raw data (H-24).
    let has_ver = prefix.windows(8).any(|w| w == b"version=");
    let has_cid = prefix.windows(4).any(|w| w == b"CID=");
    let has_create = prefix.windows(10).any(|w| w == b"createType");
    let has_extent = prefix
        .windows(5)
        .any(|w| w == b"\nRW " || w == b"\nRD " || w == b"\nNOAC");
    has_ver || has_cid || has_create || has_extent
}

/// D-242: the detection reads follow `--on-read-error` too. Under `abort`
/// they read the file directly; under `zero-fill` or `skip` an unreadable
/// sector reads as zeros, the format is guessed from what was read, and a
/// notice says so. The ranges are logged again by the run's own reads.
fn detect_with_policy(
    path: &Path,
    probe: &RawFile,
    len: u64,
    policy: OnReadError,
    notices: &mut Vec<OpenWarning>,
) -> Result<InputFormat> {
    if policy == OnReadError::Abort {
        return detect(path, probe, len);
    }
    let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
    let source = PolicySource::new(
        Box::new(RawFile::open(path)?),
        OnReadError::ZeroFill,
        Arc::clone(&regions),
    );
    let chosen = detect(path, &source, len)?;
    let unreadable = regions.lock().map_or(0, |r| r.len());
    if unreadable > 0 {
        notices.push(OpenWarning {
            code: "FORMAT_DETECTION_UNREADABLE".to_string(),
            message: format!(
                "{unreadable} unreadable range(s) were read as zeros while detecting the input format, which was taken as {}; pass --input-format to choose it",
                chosen.as_str()
            ),
        });
    }
    Ok(chosen)
}

/// D-794: disk-image formats that are recognised but not read: the bytes at a
/// fixed offset, and the name. Their container bytes read as a disk would give
/// partial results at offsets that are not the disk's.
const UNSUPPORTED_CONTAINERS: [(usize, &[u8], &str); 3] = [
    (0, b"vhdxfile", "VHDX"),
    (0, b"QFI\xfb", "QCOW"),
    (0x40, b"\x7f\x10\xda\xbe", "VDI"),
];

/// D-794: a VHD footer judged without its checksum. The cookie alone can be
/// chance bytes at the end of a raw disk (H-24); with format version 1.0 and a
/// known disk type (fixed, dynamic, differencing) it is a footer.
fn looks_like_vhd_footer(sector: &[u8]) -> bool {
    sector.starts_with(b"conectix")
        && be_u32(sector, 12, "VHD format version").is_ok_and(|version| version == 0x0001_0000)
        && be_u32(sector, 60, "VHD disk type").is_ok_and(|kind| (2..=4).contains(&kind))
}

/// The supported container `probe` holds, judged by its content; `None` for
/// raw data. A recognised container that Lazare does not read is an error, so
/// it is never taken for raw data by default (D-794).
fn detect_container(path: &Path, probe: &dyn ImageSource, len: u64) -> Result<Option<InputFormat>> {
    const EWF_MAGIC: &[u8] = b"EVF\x09\x0d\x0a\xff\x00";
    const LVF_MAGIC: &[u8] = b"LVF\x09\x0d\x0a\xff\x00";
    const EWF2_MAGIC: &[u8] = b"EVF2\r\n\x81\x00";
    const LEF2_MAGIC: &[u8] = b"LEF2\r\n\x81\x00";

    // What to pass to have a refused container read as raw data after all.
    let as_raw = if path == Path::new("-") {
        "--input-format stdin"
    } else {
        "--input-format raw"
    };
    let head = read_vec_at(probe, 0, len.min(512) as usize)?;
    if head.starts_with(EWF2_MAGIC) || head.starts_with(LEF2_MAGIC) {
        bail!("EWF2/Ex01 and Lx01 images are not supported");
    }
    if head.starts_with(LVF_MAGIC) {
        bail!("logical evidence files (.L01) are not supported");
    }
    if head.starts_with(EWF_MAGIC) {
        return Ok(Some(InputFormat::E01));
    }
    if head.starts_with(b"KDMV") {
        return Ok(Some(InputFormat::Vmdk));
    }
    for (offset, magic, name) in UNSUPPORTED_CONTAINERS {
        if head
            .get(offset..)
            .is_some_and(|rest| rest.starts_with(magic))
        {
            bail!(
                "'{}' is a {name} image, which is not supported; convert it to a raw image first \
                 (for example with qemu-img convert -O raw), or pass {as_raw} to read its bytes \
                 as raw data",
                path.display()
            );
        }
    }

    if len >= 512 {
        let footer = read_vec_at(probe, len - 512, 512)?;
        if footer.starts_with(b"conectix") && vhd_footer_checksum_valid(&footer) {
            return Ok(Some(InputFormat::Vhd));
        }
        // A dynamic or differencing VHD keeps a copy of its footer in front.
        if looks_like_vhd_footer(&footer) || looks_like_vhd_footer(&head) {
            bail!(
                "'{}' is a VHD image whose footer is damaged or missing, so its layout is not \
                 known; pass {as_raw} to read its bytes as raw data",
                path.display()
            );
        }
    }

    let prefix = read_vec_at(probe, 0, len.min(64 * 1024) as usize)?;
    if looks_like_vmdk_descriptor(&prefix) {
        return Ok(Some(InputFormat::Vmdk));
    }
    Ok(None)
}

fn detect(path: &Path, probe: &dyn ImageSource, len: u64) -> Result<InputFormat> {
    // Content-based detection wins over the numeric-extension heuristic so a
    // container named `disk.001` is not mistaken for a raw segment.
    if let Some(container) = detect_container(path, probe, len)? {
        return Ok(container);
    }
    if split::looks_like_split(path) {
        return Ok(InputFormat::Split);
    }
    Ok(InputFormat::Raw)
}

/// Read a fixed-size byte array with a useful error when a container is cut.
pub(crate) fn field<const N: usize>(buf: &[u8], offset: usize, what: &str) -> Result<[u8; N]> {
    buf.get(offset..offset.saturating_add(N))
        .and_then(|s| s.try_into().ok())
        .with_context(|| format!("truncated {what}"))
}

pub(crate) fn le_u16(buf: &[u8], offset: usize, what: &str) -> Result<u16> {
    Ok(u16::from_le_bytes(field(buf, offset, what)?))
}

pub(crate) fn le_u32(buf: &[u8], offset: usize, what: &str) -> Result<u32> {
    Ok(u32::from_le_bytes(field(buf, offset, what)?))
}

pub(crate) fn le_u64(buf: &[u8], offset: usize, what: &str) -> Result<u64> {
    Ok(u64::from_le_bytes(field(buf, offset, what)?))
}

pub(crate) fn be_u32(buf: &[u8], offset: usize, what: &str) -> Result<u32> {
    Ok(u32::from_be_bytes(field(buf, offset, what)?))
}

pub(crate) fn be_u64(buf: &[u8], offset: usize, what: &str) -> Result<u64> {
    Ok(u64::from_be_bytes(field(buf, offset, what)?))
}

/// Adler-32 used by the uncompressed chunks in EWF-E01 images.
pub(crate) fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a = 1u32;
    let mut b = 0u32;
    for chunk in data.chunks(5552) {
        for byte in chunk {
            a += u32::from(*byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

/// One's-complement checksum used by VHD footers and dynamic headers.
pub(crate) fn ones_complement(buf: &[u8]) -> u32 {
    let sum: u64 = buf.iter().map(|b| u64::from(*b)).sum();
    !(sum as u32)
}

#[cfg(test)]
// Test fixtures use fixed slices and expect valid layouts; the production
// parser above remains subject to the deny list.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn d538_the_region_log_stops_growing_and_counts_what_it_folded() {
        let log: RegionLog = Arc::default();
        let total = MAX_LOGGED_REGIONS + 10;
        for i in 0..total as u64 {
            // Alternating reasons and gaps: nothing coalesces.
            let reason = if i % 2 == 0 { "a" } else { "b" };
            record_unreadable_detail(&log, i * 1024, 512, reason, None);
        }
        let regions = log.lock().unwrap();
        assert_eq!(regions.len(), MAX_LOGGED_REGIONS);
        let last = regions.last().unwrap();
        assert_eq!(last.reason, FOLDED_REASON);
        // The entry that was last before the overflow plus the ten after it.
        assert!(
            last.detail
                .as_deref()
                .unwrap()
                .starts_with("11 unreadable ranges"),
            "{:?}",
            last.detail
        );
        let first_folded = (MAX_LOGGED_REGIONS as u64 - 1) * 1024;
        assert_eq!(last.offset, first_folded);
        assert_eq!(last.offset + last.len, (total as u64 - 1) * 1024 + 512);
        // An earlier range folded in widens the entry backwards.
        drop(regions);
        record_unreadable_detail(&log, 0, 1, "a", Some("x"));
        let regions = log.lock().unwrap();
        assert_eq!(regions.len(), MAX_LOGGED_REGIONS);
        assert_eq!(regions.last().unwrap().offset, 0);
    }

    struct FailingSource {
        data: Vec<u8>,
        fail_at: u64,
    }

    impl ImageSource for FailingSource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            if (offset..offset + buf.len() as u64).contains(&self.fail_at) {
                return Err(io::Error::other("mock read failure"));
            }
            let start = offset as usize;
            let n = buf.len().min(self.data.len().saturating_sub(start));
            if n == 0 {
                return Ok(0);
            }
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    fn source() -> FailingSource {
        FailingSource {
            data: vec![0xA5; READ_ERROR_SECTOR as usize * 3],
            fail_at: READ_ERROR_SECTOR * 2,
        }
    }

    #[test]
    fn raw_read_error_policy_zero_fills_one_sector() {
        let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
        let source = PolicySource::new(
            Box::new(source()),
            OnReadError::ZeroFill,
            Arc::clone(&regions),
        );
        let mut buf = vec![1u8; READ_ERROR_SECTOR as usize];
        assert_eq!(
            source.read_at(READ_ERROR_SECTOR * 2, &mut buf).unwrap(),
            buf.len()
        );
        assert!(buf.iter().all(|b| *b == 0));
        let regions = regions.lock().unwrap();
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].offset, READ_ERROR_SECTOR * 2);
        assert_eq!(regions[0].len, READ_ERROR_SECTOR);
    }

    #[test]
    fn unreadable_regions_merge_on_a_stable_key_and_keep_the_first_detail() {
        let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
        record_unreadable_detail(
            &regions,
            0,
            READ_ERROR_SECTOR,
            "read error (Other)",
            Some("first failure at byte 0"),
        );
        record_unreadable_detail(
            &regions,
            READ_ERROR_SECTOR,
            READ_ERROR_SECTOR,
            "read error (Other)",
            Some("second failure at byte 512"),
        );
        record_unreadable_detail(
            &regions,
            READ_ERROR_SECTOR * 2,
            READ_ERROR_SECTOR,
            "checksum mismatch",
            None,
        );
        // An overflowing end must start a new region instead of wrapping.
        record_unreadable_detail(&regions, u64::MAX - 10, 20, "overflow", None);
        record_unreadable_detail(&regions, 0, READ_ERROR_SECTOR, "overflow", None);

        let regions = regions.lock().unwrap();
        assert_eq!(regions.len(), 4, "regions: {regions:?}");
        assert_eq!(regions[0].offset, 0);
        assert_eq!(regions[0].len, READ_ERROR_SECTOR * 2);
        assert_eq!(regions[0].reason, "read error (Other)");
        assert_eq!(
            regions[0].detail.as_deref(),
            Some("first failure at byte 0")
        );
        assert_eq!(regions[1].offset, READ_ERROR_SECTOR * 2);
        assert_eq!(regions[1].reason, "checksum mismatch");
        assert_eq!(regions[2].offset, u64::MAX - 10);
        assert_eq!(regions[2].reason, "overflow");
        assert_eq!(regions[3].offset, 0);
        assert_eq!(regions[3].reason, "overflow");
    }

    /// A source whose first `failures` reads of the sector at `fail_at` fail,
    /// then work: the initial read counts, so `failures = 2` makes the
    /// sector re-read fail once as well.
    struct FlakySource {
        data: Vec<u8>,
        fail_at: u64,
        failures: std::sync::atomic::AtomicU32,
    }

    impl ImageSource for FlakySource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            use std::sync::atomic::Ordering;
            if (offset..offset + buf.len() as u64).contains(&self.fail_at)
                && self.failures.load(Ordering::SeqCst) > 0
            {
                self.failures.fetch_sub(1, Ordering::SeqCst);
                return Err(io::Error::other("mock transient failure"));
            }
            let start = usize::try_from(offset).unwrap();
            let n = buf.len().min(self.data.len().saturating_sub(start));
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    /// D-132: `--retries` gives a failing sector more attempts before it is
    /// zero-filled; with none, scan's single sector retry is unchanged.
    #[test]
    fn read_retries_give_a_flaky_sector_more_chances() {
        let sector = READ_ERROR_SECTOR;
        let read = |failures: u32, retries: u32| {
            let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
            let source = PolicySource::new(
                Box::new(FlakySource {
                    data: vec![0xA5; usize::try_from(sector).unwrap() * 3],
                    fail_at: sector * 2,
                    failures: std::sync::atomic::AtomicU32::new(failures),
                }),
                OnReadError::ZeroFill,
                Arc::clone(&regions),
            )
            .with_retries(retries);
            let mut buf = vec![1u8; usize::try_from(sector).unwrap()];
            assert_eq!(source.read_at(sector * 2, &mut buf).unwrap(), buf.len());
            let logged = regions.lock().unwrap().len();
            (
                buf.iter().all(|b| *b == 0xA5),
                buf.iter().all(|b| *b == 0),
                logged,
            )
        };
        // One failure: the existing sector re-read already recovers it.
        assert_eq!(read(1, 0), (true, false, 0));
        // Two failures: the re-read fails too. No retries zero-fills it ...
        assert_eq!(read(2, 0), (false, true, 1));
        // ... one retry recovers it ...
        assert_eq!(read(2, 1), (true, false, 0));
        // ... and three failures need two retries.
        assert_eq!(read(3, 1), (false, true, 1));
        assert_eq!(read(3, 2), (true, false, 0));
    }

    /// D-135 (review bug 7): under `abort` a failed chunk is re-read one
    /// sector at a time with `--retries` before giving up, and only the
    /// sector that stays unreadable is recorded.
    #[test]
    fn abort_retries_each_sector_and_records_only_the_bad_one() {
        let sector = READ_ERROR_SECTOR;
        let run = |failures: u32, retries: u32| {
            let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
            let source = PolicySource::new(
                Box::new(FlakySource {
                    data: vec![0xA5; usize::try_from(sector).unwrap() * 4],
                    fail_at: sector * 2,
                    failures: std::sync::atomic::AtomicU32::new(failures),
                }),
                OnReadError::Abort,
                Arc::clone(&regions),
            )
            .with_retries(retries);
            let mut buf = vec![1u8; usize::try_from(sector).unwrap() * 4];
            let result = source.read_at(0, &mut buf);
            let logged = regions.lock().unwrap().clone();
            (result.is_ok(), buf.iter().all(|b| *b == 0xA5), logged)
        };
        // The chunk read and the first sector re-read fail; one retry reads
        // the sector, so nothing is aborted or recorded.
        let (ok, intact, logged) = run(2, 1);
        assert!(ok && intact && logged.is_empty(), "{logged:?}");
        // Without retries the same transient error aborts ...
        let (ok, _, logged) = run(2, 0);
        assert!(!ok);
        // ... and the record names the bad sector, not the whole chunk.
        assert_eq!(logged.len(), 1);
        assert_eq!((logged[0].offset, logged[0].len), (sector * 2, sector));
        assert!(logged[0]
            .detail
            .as_deref()
            .unwrap()
            .contains(&format!("byte {}", sector * 2)));
    }

    /// D-136: a source with larger sectors (a 4Kn device) is re-read in
    /// units of its own sector size.
    #[test]
    fn the_re_read_unit_follows_the_source_sector_size() {
        struct BigSectors(FlakySource);
        impl ImageSource for BigSectors {
            fn len(&self) -> u64 {
                self.0.len()
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
                self.0.read_at(offset, buf)
            }
            fn sector_size(&self) -> u64 {
                4096
            }
        }
        let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
        let source = PolicySource::new(
            Box::new(BigSectors(FlakySource {
                data: vec![0xA5; 4 * 4096],
                fail_at: 4096 + 100,
                failures: std::sync::atomic::AtomicU32::new(u32::MAX),
            })),
            OnReadError::ZeroFill,
            Arc::clone(&regions),
        );
        let mut buf = vec![1u8; 4 * 4096];
        assert_eq!(source.read_at(0, &mut buf).unwrap(), buf.len());
        let logged = regions.lock().unwrap();
        assert_eq!(logged.len(), 1);
        assert_eq!((logged[0].offset, logged[0].len), (4096, 4096));
        assert!(buf[..4096].iter().all(|b| *b == 0xA5));
        assert!(buf[4096..8192].iter().all(|b| *b == 0));
        assert!(buf[8192..].iter().all(|b| *b == 0xA5));
    }

    #[test]
    fn raw_read_error_policy_abort_records_the_region() {
        let regions: RegionLog = Arc::new(Mutex::new(Vec::new()));
        let source =
            PolicySource::new(Box::new(source()), OnReadError::Abort, Arc::clone(&regions));
        let mut buf = vec![0u8; READ_ERROR_SECTOR as usize];
        assert!(source.read_at(READ_ERROR_SECTOR * 2, &mut buf).is_err());
        let regions = regions.lock().unwrap();
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].offset, READ_ERROR_SECTOR * 2);
        assert_eq!(regions[0].len, READ_ERROR_SECTOR);
    }
}
