#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use crate::fs::{
    self as fsx, FsInfo, HistorySources, MetadataLimits, MetadataPieceKind, MetadataReads,
    MetadataStop, VolumeCtx, DEFAULT_METADATA_LIMITS,
};
use crate::io::{read_exact_at, ImageSource, RegionLog, UnreadableRegion};
#[cfg(any(test, feature = "fuzzing"))]
use crate::signatures::png::png_split_chunk_crc_ok;
use crate::signatures::png::{png_chunk_header_plausible, png_first_crc_gap, PngCrcGap};
use crate::signatures::{
    analyze_with_limits_meter, base_validity_checks, build_plan, validate_deep_detail_meter,
    validate_repair, Analysis, FileType, Need, PdfEofMode, RepairError, RepairPlan, Status,
    ValidatedRepair, Validation, ValidationCheck, ValidationDetail, ValidationLimits,
    ValidationMode, Validity, WorkMeter,
};
use crate::util::{
    complement_extents, create_private_temp, hex, human_size, merge_extents, publish_file,
    sha256_hex, sha256_hex_with_suffix, subtract_extents, sync_directory, unix_timestamp, Extent,
};
use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use crc32fast::Hasher;
use rayon::prelude::*;
use serde::Serialize;
use sha2::Digest;
use std::any::Any;
use std::cell::RefCell;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type WorkLimit = (u64, FileType, u64, u64);
/// Offset, type and score of a candidate withheld by `--min-score` (H-02).
type LowScored = (u64, FileType, u8);

/// Test-only panic injection target. It exists only in builds with the
/// non-default `test-hooks` feature (D-143, LZ-11), so a release binary has no
/// way to inject a panic, from the library or from the environment.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub static TEST_PANIC_AT_OFFSET: AtomicU64 = AtomicU64::new(u64::MAX);

/// Enable the hidden panic seam for one candidate offset. Passing `u64::MAX`
/// disables it.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn set_test_panic_at_offset(offset: u64) {
    TEST_PANIC_AT_OFFSET.store(offset, Ordering::SeqCst);
}

#[cfg(feature = "test-hooks")]
fn test_panic_probe(offset: u64, stage: &str) {
    if TEST_PANIC_AT_OFFSET.load(Ordering::SeqCst) == offset {
        panic!("test-only panic injected at offset {offset} during {stage}");
    }
}

#[cfg(not(feature = "test-hooks"))]
#[inline(always)]
fn test_panic_probe(_offset: u64, _stage: &str) {}

/// D-805: `LAZARE_TEST_FAIL_AT_OFFSET=N` makes the candidate at byte N end the
/// scan, as a failed allocation would.
#[cfg(feature = "test-hooks")]
fn test_failure_probe(offset: u64) -> Result<()> {
    let at = std::env::var("LAZARE_TEST_FAIL_AT_OFFSET").ok();
    if at.and_then(|at| at.parse::<u64>().ok()) == Some(offset) {
        return Err(AllocationFailed("test-only failure".into()).into());
    }
    Ok(())
}

#[cfg(not(feature = "test-hooks"))]
#[inline(always)]
fn test_failure_probe(_offset: u64) -> Result<()> {
    Ok(())
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

mod budget;
mod candidates;
mod carve;
mod custom;
mod filter;
mod fragments;
mod interrupt;
mod metadata;
mod model;
mod nested;
mod options;
mod output;
mod plan;
mod png_chain;
mod prob_images;
mod publish;
mod reassemble;
mod repair;
mod summary;
mod zip_runs;

// LZ-13: the scan stages live in the submodules below. Their public items keep
// their `crate::scan::` paths through these re-exports; the stage-internal
// items are `pub(super)` so the stages and the tests here can share them.
use budget::*;
use candidates::*;
use carve::*;
#[cfg(any(test, feature = "fuzzing"))]
pub use custom::fuzz_custom_signatures;
use filter::*;
use fragments::*;
#[cfg(any(test, feature = "fuzzing"))]
pub use fragments::{fuzz_fragment_footers, fuzz_fragment_join, fuzz_png_crc_oracle};
pub use interrupt::{install_interrupt_handler, Interrupt};
pub use metadata::*;
pub use model::*;
use nested::*;
pub use options::*;
pub use output::*;
pub use plan::*;
#[cfg(any(test, feature = "fuzzing"))]
pub use prob_images::fuzz_image_reassembly;
use publish::*;
#[cfg(any(test, feature = "fuzzing"))]
pub use reassemble::fuzz_index_reassembly;
use repair::*;
pub use summary::*;
use zip_runs::*;

/// A contained panic in one candidate or fragment-join attempt.
#[derive(Debug, Clone, Serialize)]
pub struct InternalError {
    /// Byte offset in the source image.
    pub offset: u64,
    /// Detected file type.
    #[serde(rename = "type")]
    pub file_type: FileType,
    /// Human-readable message.
    pub message: String,
}

#[derive(Debug, Clone)]
struct Candidate {
    offset: u64,
    extent_end: u64,
    extent_id: usize,
    kind: FileType,
}

#[derive(Debug, Clone)]
struct Task {
    start: u64,
    scan_len: u64,
    read_len: u64,
    extent_end: u64,
    extent_id: usize,
}

struct Progress {
    total: u64,
    done: AtomicU64,
    /// Header hits found so far; shown on the status line, never read by the
    /// scan itself.
    hits: AtomicU64,
    /// Bytes of finished chunk reads, credited as each chunk completes. `done`
    /// is only credited once per batch, so a short image would sit at 0 until
    /// the end. Display only: it never feeds `bytes_scanned`.
    live: AtomicU64,
}

impl Progress {
    fn new(total: u64) -> Self {
        Self {
            total,
            done: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            live: AtomicU64::new(0),
        }
    }

    /// What the status line shows as done.
    fn shown(&self) -> u64 {
        self.done
            .load(Ordering::Relaxed)
            .max(self.live.load(Ordering::Relaxed))
    }
}

/// Show `progress` on the status line until the returned guard is dropped.
/// The renderer reads the same atomics the scan already credits; nothing is
/// formatted or locked on the scan's side.
fn track_progress(
    progress: &Arc<Progress>,
    label: &'static str,
    unit: crate::ui::Unit,
    hits_label: Option<&'static str>,
) -> crate::ui::PhaseGuard {
    let probe = Arc::clone(progress);
    crate::ui::phase(
        crate::ui::PhaseSpec {
            label,
            unit,
            total: progress.total,
            hits_label,
        },
        move || crate::ui::Counters {
            done: probe.shown(),
            hits: probe.hits.load(Ordering::Relaxed),
        },
    )
}

/// How the write stage reconstructs one output from the read-only source.
#[derive(Debug, Clone)]
enum PayloadSpec {
    /// One contiguous carved range, optionally with a repair suffix appended.
    Range { offset: u64, len: u64 },
    /// A B-06 stitch: read and hash each fragment in order.
    Join { fragments: Vec<Fragment> },
}

impl PayloadSpec {
    fn ranges(&self) -> Vec<(u64, u64)> {
        match self {
            Self::Range { offset, len } => vec![(*offset, *len)],
            Self::Join { fragments } => fragments.iter().map(|f| (f.offset, f.len)).collect(),
        }
    }
}

/// Metadata for one output. H-08: no carved bytes are retained; the write
/// stage re-reads `payload` from the source and verifies the recorded digest.
#[derive(Clone)]
struct CarvedData {
    candidate: Candidate,
    payload: PayloadSpec,
    output_len: u64,
    analysis: Analysis,
    sha256: String,
    sha256_original: Option<String>,
    repaired: bool,
    /// Dynamic repair bytes appended by the write stage (empty when unchanged).
    repair_suffix: Vec<u8>,
    /// The output is a repair that replaces the carved bytes. D-310: its
    /// bytes are not kept; the write stage rebuilds them from the source
    /// prefix (the repair is deterministic) and the recorded digest proves
    /// the rebuild matches.
    crop_repair: Option<CropRepair>,
    /// Row coverage of a successful crop repair.
    recovered_rows: Option<u32>,
    total_rows: Option<u32>,
    validation: Validation,
    validity: Validity,
    /// Trailing zero bytes removed from the salvaged prefix.
    tail_trimmed_bytes: u64,
    validation_notes: Vec<String>,
    /// Contiguous bytes from offset zero whose content was actually checked.
    validated_bytes: u64,
    validation_checks: Vec<ValidationCheck>,
    /// Set only for B-06 stitched output (also used for reporting).
    fragments: Vec<Fragment>,
    checks: Option<u64>,
    confidence: Option<u8>,
    alternatives: Option<u64>,
    /// H-30: filled only for a PNG CRC-guided stitch.
    join: Option<JoinEvidence>,
    join_alternatives: Option<Vec<JoinAlternative>>,
    /// D-411: set only for a carve from a user-defined signature.
    custom: Option<custom::CustomCarve>,
}

/// A PNG, JPEG or ZIP repair that replaces the carved bytes.
#[derive(Debug, Clone, Copy)]
struct CropRepair {
    /// D-741 (review N16): the limits it was built under, so the rebuild
    /// uses the same ones and not the smaller pool left at write time.
    limits: ValidationLimits,
    /// D-800: for a ZIP, how many of the carved bytes it holds. It ends
    /// before the first damaged entry; what follows is not in the output.
    kept: Option<u64>,
}

impl CarvedData {
    /// D-800: where the part of the image that the output holds ends.
    fn covered_end(&self) -> u64 {
        let len = self
            .crop_repair
            .and_then(|repair| repair.kept)
            .unwrap_or(self.analysis.end as u64);
        self.candidate.offset.saturating_add(len)
    }
}

/// Result of the optional B-06 stage (H-29).
struct FragmentResult {
    files: Vec<CarvedData>,
    /// True only when the wall-clock safety net truncated the stage; the
    /// deterministic work-unit budget does not make a run nondeterministic.
    nondeterministic_stop: bool,
}

enum CarveOutcome {
    Carved(Box<CarvedData>),
    InternalError {
        offset: u64,
        kind: FileType,
        message: String,
    },
    Rejected(String),
    SkippedBudget {
        offset: u64,
        kind: FileType,
        needed: u64,
    },
    WorkLimit {
        offset: u64,
        kind: FileType,
        examined: u64,
        limit: u64,
    },
    TimeLimit,
    TooSmall(u64),
    LowScore {
        offset: u64,
        kind: FileType,
        score: u8,
    },
    NotComplete,
    /// D-801: an entry, at this offset, of a cut ZIP that is already in the
    /// file carved from an earlier entry.
    ZipPart(u64),
    TooLargeTruncated {
        offset: u64,
        kind: FileType,
        size: u64,
        /// More to say about the file, for the warning.
        note: Option<String>,
    },
}

#[cfg(not(feature = "test-hooks"))]
#[inline(always)]
fn apply_test_panic_offset() {}

#[cfg(feature = "test-hooks")]
fn apply_test_panic_offset() {
    if let Ok(value) = std::env::var("LAZARE_TEST_PANIC_AT_OFFSET") {
        if let Ok(offset) = value.parse::<u64>() {
            set_test_panic_at_offset(offset);
        }
    }
}

/// Output directory, plan, worker pool and memory budget of one scan.
struct ScanSetup {
    plan: ScanPlan,
    thread_count: usize,
    pool: rayon::ThreadPool,
    budget: Arc<MemoryBudget>,
}

/// Prepare everything a scan needs before it reads the image.
fn setup_scan(
    input: &ScanInput<'_>,
    opts: &ScanOptions,
    warnings: &mut Vec<Warning>,
) -> Result<ScanSetup> {
    prepare_output_dir(input.out_dir, opts.force)?;
    if let Some(warning) = insecure_output_dir_warning(input.out_dir) {
        warnings.push(warning);
    }
    let plan = prepare_scan_plan(opts, input.volumes, input.extra_extents, input.image_len)?;
    let (thread_count, pool) = worker_pool(opts.threads)?;
    // H-49/Q21: container readers may retain decoded chunks; size that cache
    // from the worker count and charge the applied bytes to `--max-memory`
    // before the working-memory pool exists.
    input
        .source
        .set_cache_bytes(container_cache_bytes(thread_count, opts.max_memory));
    // D-307: the container index, per-reader buffers, volume maps and plan
    // are held for the whole scan; the pool gets what they leave. Every
    // rayon worker plus the calling thread may read the source at once.
    let fixed = FixedCharge::measure(
        input.source,
        input.volumes,
        (&plan.extents, input.extra_extents),
        thread_count.saturating_add(1),
    );
    let budget = Arc::new(MemoryBudget::new(fixed.working_pool(opts.max_memory)?));
    Ok(ScanSetup {
        plan,
        thread_count,
        pool,
        budget,
    })
}

fn snapshot_unreadable_regions(regions: &RegionLog) -> Vec<UnreadableRegion> {
    match regions.lock() {
        Ok(regions) => regions.clone(),
        Err(_) => Vec::new(),
    }
}

/// Unreadable regions sorted by offset, with the running maximum end offset.
///
/// `RegionLog` records ranges in read-completion order, so the snapshot can be
/// unsorted and overlapping. A prefix maximum makes "does any region overlap
/// this span?" a binary search even when a long earlier region is followed by
/// a short later one (H-42/P17).
struct UnreadableIndex {
    regions: Vec<UnreadableRegion>,
    prefix_max_end: Vec<u64>,
}

impl UnreadableIndex {
    fn new(regions: &[UnreadableRegion]) -> Self {
        let mut regions = regions.to_vec();
        regions.sort_unstable_by_key(|region| (region.offset, region.len));
        let mut prefix_max_end = Vec::with_capacity(regions.len());
        let mut max_end = 0u64;
        for region in &regions {
            max_end = max_end.max(region.offset.saturating_add(region.len));
            prefix_max_end.push(max_end);
        }
        Self {
            regions,
            prefix_max_end,
        }
    }

    /// A region that a range of `file` intersects, or `None`.
    fn within(&self, file: &CarvedData) -> Option<&UnreadableRegion> {
        file.payload
            .ranges()
            .iter()
            .find_map(|&(start, len)| self.overlapping(start, start.saturating_add(len)))
    }

    /// Return one region that intersects `[start, end)`, or `None`.
    fn overlapping(&self, start: u64, end: u64) -> Option<&UnreadableRegion> {
        if start >= end {
            return None;
        }
        // First index whose prefix maximum end is past `start`. All earlier
        // regions end at or before `start`; a later region cannot start before
        // this one ends. That makes the check below sufficient.
        let index = self.prefix_max_end.partition_point(|&max| max <= start);
        let region = self.regions.get(index)?;
        (region.offset < end).then_some(region)
    }
}

/// D-625 (review R19): [`apply_unreadable_regions`] adds a check and a note
/// to every output it flags, so the kept records' charge follows it, as it
/// follows every earlier stage that changes them. Files that are `written`
/// were checked before that.
fn flag_unreadable_outputs(
    (kept, records): (&mut Vec<CarvedData>, &mut HeldCharge),
    unreadable_snapshot: &[UnreadableRegion],
    (skip_unreadable, written): (bool, impl Fn(&CarvedData) -> bool),
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
) -> Result<()> {
    if unreadable_snapshot.is_empty() {
        return Ok(());
    }
    apply_unreadable_regions(
        kept,
        unreadable_snapshot,
        (skip_unreadable, written),
        stats,
        warnings,
    );
    recharge_records(records, kept, "the unreadable-region check", warnings)
}

/// Label a file that holds bytes the source could not read.
fn flag_unreadable(data: &mut CarvedData, region: &UnreadableRegion) {
    let note = format!(
        "output overlaps unreadable region at byte {} ({} bytes): not verified",
        region.offset, region.len
    );
    data.validation = Validation::Partial;
    // D-743 (review N18): a repaired row keeps `repaired` from its status,
    // but its bytes now fail this check, so it is labelled as a complete row
    // that fails one: `suspect`.
    data.validity =
        match Validity::from_legacy(data.validation, data.analysis.status(data.repaired)) {
            Validity::Repaired => Validity::Suspect,
            other => other,
        };
    data.validated_bytes = 0;
    data.validation_checks.push(ValidationCheck::new(
        "overlaps_unreadable_region",
        Some(false),
        note.clone(),
    ));
    data.validation_notes.push(note);
}

fn apply_unreadable_regions(
    kept: &mut Vec<CarvedData>,
    unreadable_snapshot: &[UnreadableRegion],
    (skip_unreadable, written): (bool, impl Fn(&CarvedData) -> bool),
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
) {
    // H-22: zero-filled bytes are not evidence.  Mark (or, under `skip`, drop)
    // every output that intersects a region the source could not read.
    if unreadable_snapshot.is_empty() {
        return;
    }
    let index = UnreadableIndex::new(unreadable_snapshot);
    let mut skipped = Vec::new();
    for (idx, data) in kept.iter_mut().enumerate() {
        if let Some(region) = index.within(data).filter(|_| !written(data)) {
            if skip_unreadable {
                skipped.push(idx);
            } else {
                flag_unreadable(data, region);
            }
        }
    }
    if !skip_unreadable || skipped.is_empty() {
        return;
    }
    let count = skipped.len();
    for idx in skipped.into_iter().rev() {
        let removed = kept.remove(idx);
        stats.rejected = stats.rejected.saturating_add(1);
        warnings.push(Warning::new(
            "CANDIDATE_SKIPPED_UNREADABLE",
            format!(
                "candidate at byte {} was skipped because it overlaps an unreadable region",
                removed.candidate.offset
            ),
        ));
    }
    if count > 0 {
        // Keep the warning list deterministic: one warning per skipped
        // candidate is useful in verbose runs but noisy otherwise.
        warnings.dedup_by(|a, b| a.code == b.code && a.message == b.message);
    }
}

fn update_output_stats(stats: &mut ScanStats, files: &[CarvedFile]) {
    stats.carved = files.len();
    stats.truncated = files
        .iter()
        .filter(|f| f.status != Status::Complete)
        .count();
    stats.repaired = files.iter().filter(|f| f.repaired).count();
    stats.bytes_written = files.iter().map(|f| f.size).sum();
}

fn finish_scan_warnings(
    stop: &Stop,
    fragment_nondeterministic: bool,
    internal_errors: &[InternalError],
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
) -> (bool, bool) {
    // The write stage has already said so when it lost carved files.
    for warning in stop_warnings(stop, (0, 0)) {
        if !warnings.iter().any(|w| w.code == warning.code) {
            warnings.push(warning);
        }
    }
    let interrupted = stop.interrupted();
    let nondeterministic_stop =
        fragment_nondeterministic || warnings.iter().any(|w| w.code == "TIME_LIMIT");
    stats.internal_errors = internal_errors.len();
    if !internal_errors.is_empty() {
        warnings.push(Warning::new(
            "CANDIDATE_PANIC",
            format!(
                "{} candidate or fragment-join panic(s) were contained; affected work items were skipped",
                internal_errors.len()
            ),
        ));
    }
    (interrupted, nondeterministic_stop)
}

fn scan_throughput(
    t0: Instant,
    stop: &Stop,
    scan_progress: Option<&Progress>,
    total_to_scan: u64,
) -> (Duration, u64, f64) {
    let elapsed = t0.elapsed();
    let Some(scan_progress) = scan_progress else {
        // A resumed run read no image bytes to find its candidates; the
        // SESSION_RESUMED warning says where its coverage came from.
        return (elapsed, 0, 0.0);
    };
    // A SIGINT or an expired wall-clock budget can stop the scan pass. Report
    // only finished scan tasks in that case; an in-flight chunk is a lower
    // bound rather than claiming the whole image was read (H-34). A run that
    // completes the scan pass still reports full coverage even if a later
    // stage (carving, fragment recovery, writing) is cut short.
    let stopped_early = stop.interrupted() || stop.expired();
    let bytes_scanned = if stopped_early {
        scan_progress
            .done
            .load(Ordering::Relaxed)
            .min(total_to_scan)
    } else {
        total_to_scan
    };
    let throughput = if elapsed.as_secs_f64() > 0.0 {
        bytes_scanned as f64 / elapsed.as_secs_f64() / (1024.0 * 1024.0)
    } else {
        0.0
    };
    (elapsed, bytes_scanned, throughput)
}

/// Inputs to the final report assembly, grouped for H-22 without changing the
/// order in which report fields and warnings are produced.
struct ScanReportAssembly<'a> {
    started: u64,
    elapsed: Duration,
    bytes_scanned: u64,
    throughput: f64,
    image: &'a str,
    image_len: u64,
    input: InputInfo,
    mode: ScanMode,
    out_dir: &'a Path,
    ctx: &'a ScanContext,
    opts: &'a ScanOptions,
    volumes: &'a [FsInfo],
    unreadable_snapshot: Vec<UnreadableRegion>,
    warnings: Vec<Warning>,
    internal_errors: Vec<InternalError>,
    nondeterministic_stop: bool,
    interrupted: bool,
    files: Vec<CarvedFile>,
    stats: ScanStats,
}

fn assemble_scan_report(assembly: ScanReportAssembly<'_>) -> ScanReport {
    let ScanReportAssembly {
        started,
        elapsed,
        bytes_scanned,
        throughput,
        image,
        image_len,
        input,
        mode,
        out_dir,
        ctx,
        opts,
        volumes,
        unreadable_snapshot,
        warnings,
        internal_errors,
        nondeterministic_stop,
        interrupted,
        files,
        stats,
    } = assembly;
    ScanReport {
        schema_version: SCHEMA_VERSION,
        tool: format!("Lazare {}", env!("CARGO_PKG_VERSION")),
        tool_info: ToolInfo::current(),
        image: image.to_string(),
        input,
        image_size: image_len,
        filesystem: volumes.first().cloned(),
        mode: mode.as_str().to_string(),
        output_dir: out_dir.display().to_string(),
        argv: ctx.argv.clone(),
        options: opts.report_options(),
        case_id: ctx.case_id.clone(),
        examiner: ctx.examiner.clone(),
        started_at: crate::util::iso8601_utc(started),
        started_at_unix: started,
        duration_ms: elapsed.as_millis() as u64,
        bytes_scanned,
        throughput_mib_s: throughput,
        stats,
        volumes: volumes
            .iter()
            .enumerate()
            .map(|(i, fs)| VolumeSummary::from_fs(i + 1, fs, true))
            .collect(),
        regions: Vec::new(),
        unreadable_regions: unreadable_snapshot,
        warnings: aggregate_warnings(warnings),
        internal_errors,
        nondeterministic_stop,
        interrupted,
        files,
    }
}

/// The stages that put split files back together after the carve: B-06
/// fragment recovery (D-127, D-152) and index-guided reassembly (D-156),
/// then the custom-signature pass (D-411), whose carves are added last.
/// Returns the kept files and whether B-06 stopped nondeterministically.
fn rejoin_split_files(
    ctx: &FragmentRecoveryCtx<'_>,
    (mut kept, records): (Vec<CarvedData>, &mut HeldCharge),
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> Result<(Vec<CarvedData>, bool)> {
    let opts = ctx.opts;
    let mut fragment_nondeterministic = false;
    if opts.fragment_recovery {
        let fragments = recover_fragments(ctx, kept, warnings, internal_errors)?;
        kept = fragments.files;
        fragment_nondeterministic = fragments.nondeterministic_stop;
        // D-152: stitches are not all `verified`; `--verified-only` holds them
        // to the standard it holds carves to.
        if opts.verified_only {
            retain_verified(&mut kept, stats, opts.verbose);
        }
        recharge_records(records, &kept, "fragment recovery", warnings)?;
    }
    if opts.index_reassembly {
        let reassemble_ctx = reassemble::ReassembleCtx {
            source: ctx.source,
            candidates: ctx.candidates,
            volumes: ctx.volumes,
            opts,
            budget: ctx.budget,
            stop: ctx.stop,
        };
        let (reassembled, timed_out) =
            reassemble::reassemble_by_index(&reassemble_ctx, kept, warnings, internal_errors)?;
        kept = reassembled;
        // D-208 (Low 3): the reassembly stage stops on a wall-clock limit.
        fragment_nondeterministic |= timed_out;
        // D-156: MP4 results are `structural` and ambiguous ones `suspect`.
        if opts.verified_only {
            retain_verified(&mut kept, stats, opts.verbose);
        }
        recharge_records(records, &kept, "index-guided reassembly", warnings)?;
    }
    kept.extend(custom::carve_custom(ctx, records, stats, warnings)?);
    recharge_records(records, &kept, "the custom-signature pass", warnings)?;
    Ok((kept, fragment_nondeterministic))
}

/// D-499: the kept records stay until the write stage, so after each stage
/// that replaces or adds records the charge follows what is kept. A growth
/// that no longer fits is reported: the records exist already, and the run
/// held more than `--max-memory` allows.
///
/// D-626: the list's capacity is charged too, so it takes the `Vec`.
#[allow(clippy::ptr_arg)]
fn recharge_records(
    records: &mut HeldCharge,
    kept: &Vec<CarvedData>,
    stage: &str,
    warnings: &mut Vec<Warning>,
) -> Result<()> {
    let want = kept_record_bytes(kept, kept.capacity());
    let held = records.held();
    if want <= held {
        records.shrink_to(want);
        return Ok(());
    }
    if !records.try_grow(want - held, "keeping the recovered files")? {
        warnings.push(Warning::new(
            "CANDIDATE_LIMIT",
            format!(
                "the files {stage} kept need {} more bytes of results than --max-memory has \
                 left; raise --max-memory",
                want - held
            ),
        ));
    }
    Ok(())
}

/// What the stages after header discovery work with.
struct CarveRun<'a> {
    input: &'a ScanInput<'a>,
    opts: &'a ScanOptions,
    plan: &'a ScanPlan,
    candidates: &'a [Candidate],
    thread_count: usize,
    pool: &'a rayon::ThreadPool,
    stop: &'a Stop,
    budget: &'a Arc<MemoryBudget>,
}

/// What the stages after header discovery count and report.
#[derive(Default)]
struct Findings {
    stats: ScanStats,
    warnings: Vec<Warning>,
    internal_errors: Vec<InternalError>,
}

/// From the candidates to the files on disk: carve, filter, join split files,
/// check the result against the unreadable regions, write. Returns whether
/// fragment recovery stopped on the clock. `files` are those in place, also
/// when an error ends the scan.
fn carve_and_write(
    run: &CarveRun<'_>,
    found: &mut Findings,
    files: &mut Vec<CarvedFile>,
) -> Result<bool> {
    let CarveRun { input, budget, .. } = *run;
    let write_ctx = WriteCtx {
        source: input.source,
        out_dir: input.out_dir,
        volumes: input.volumes,
        mode: run.plan.mode,
        opts: run.opts,
        budget,
        stop: run.stop,
        pool: run.pool,
    };
    let mut output = Publisher::new(write_ctx, input.unreadable_regions, input.skip_unreadable);
    let kept = carve_and_join(run, &mut output, found);
    let Findings {
        stats, warnings, ..
    } = found;
    match kept {
        Ok((kept, fragment_nondeterministic)) => {
            *files = output.finish(&kept, stats, warnings);
            Ok(fragment_nondeterministic)
        }
        Err(error) => {
            *files = output.abandon(stats, warnings);
            Err(error)
        }
    }
}

/// The stages up to the final list of files. `output` gets each carved file
/// when it is decided (D-805).
fn carve_and_join(
    run: &CarveRun<'_>,
    output: &mut Publisher<'_>,
    found: &mut Findings,
) -> Result<(Vec<CarvedData>, bool)> {
    let CarveRun {
        input,
        opts,
        budget,
        ..
    } = *run;
    let Findings {
        stats,
        warnings,
        internal_errors,
    } = found;
    // D-740 (review N5): the kept records leave the write buffer free.
    let mut records = HeldCharge::keeping(budget, WRITE_BUF_LEN);
    // The filter works on descriptors only; no carved bytes are retained.
    let mut filter = FileFilter::new(input.source, opts);
    carve_candidates(run, &mut records, warnings, |outcomes, next| {
        filter.add(outcomes, stats, internal_errors);
        output.take(filter.decide(next, stats), stats);
    })?;
    // A stop leaves the last files undecided.
    output.take(filter.decide(None, stats), stats);
    let kept = filter.finish(stats, warnings);
    // D-309: only the kept records stay charged until the write stage.
    records.shrink_to(kept_record_bytes(&kept, kept.capacity()));
    let fragment_ctx = FragmentRecoveryCtx {
        source: input.source,
        candidates: run.candidates,
        extents: &run.plan.extents,
        volumes: input.volumes,
        opts,
        budget,
        stop: run.stop,
        signs: output.head_signs(),
    };
    let (mut kept, fragment_nondeterministic) = rejoin_split_files(
        &fragment_ctx,
        (kept, &mut records),
        stats,
        warnings,
        internal_errors,
    )?;
    let unreadable_snapshot = snapshot_unreadable_regions(input.unreadable_regions);
    flag_unreadable_outputs(
        (&mut kept, &mut records),
        &unreadable_snapshot,
        (input.skip_unreadable, |file: &CarvedData| output.has(file)),
        stats,
        warnings,
    )?;
    Ok((kept, fragment_nondeterministic))
}

/// D-805: what a scan did before an error ended it. [`run_scan`] attaches it
/// to its error when files are in place by then, so that a caller can still
/// write the report that lists them.
#[derive(Debug)]
pub struct FailedScan {
    files: usize,
    report: Option<Box<ScanReport>>,
}

impl FailedScan {
    fn new(report: ScanReport) -> Self {
        Self {
            files: report.files.len(),
            report: Some(Box::new(report)),
        }
    }

    /// The report of the files that are in place. It is given once.
    pub fn take_report(&mut self) -> Option<ScanReport> {
        self.report.take().map(|report| *report)
    }
}

impl std::fmt::Display for FailedScan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the scan failed after writing {} file(s)", self.files)
    }
}

impl ScanReport {
    /// D-805: say that `error` ended the run. The files listed are in place.
    pub fn note_failure(&mut self, error: &anyhow::Error) {
        self.warnings.push(Warning::new(
            "SCAN_FAILED",
            format!(
                "an error ended the scan after {} file(s) were written; the report lists only \
                 those: {error:#}",
                self.files.len()
            ),
        ));
    }
}

/// Scan an image and write carved files plus a report.
///
/// `input.volumes` are the selected filesystem volumes to scan (empty when the
/// scan is not filesystem-aware); `input.extra_extents` are additional raw
/// ranges (gaps / unsupported partitions added by `--include-gaps`).
///
/// An error that ends the scan after files were written carries a
/// [`FailedScan`] with the report of those files.
pub fn run_scan(
    input: &ScanInput<'_>,
    opts: &ScanOptions,
    ctx: &ScanContext,
) -> Result<ScanReport> {
    validate_scan_options(opts)?;
    let interrupt = input.interrupt.clone();
    let ScanInput {
        image,
        image_identity,
        image_len,
        volumes,
        out_dir,
        unreadable_regions,
        ..
    } = *input;
    let started = unix_timestamp();
    let t0 = Instant::now();
    let stop = Stop::new(t0, opts.time_budget, interrupt);
    let mut warnings = Vec::new();
    apply_test_panic_offset();
    let ScanSetup {
        plan,
        thread_count,
        pool,
        budget,
    } = setup_scan(input, opts, &mut warnings)?;
    let (candidates, scan_progress, _candidate_charge) = discover_candidates(
        DiscoveryRun {
            input,
            opts,
            ctx,
            plan: &plan,
            pool: &pool,
            stop: &stop,
            budget: &budget,
        },
        &mut warnings,
    )?;
    let mut found = Findings {
        stats: ScanStats::for_plan(&plan, candidates.len()),
        warnings,
        internal_errors: Vec::new(),
    };
    let run = CarveRun {
        input,
        opts,
        plan: &plan,
        candidates: &candidates,
        thread_count,
        pool: &pool,
        stop: &stop,
        budget: &budget,
    };
    let mut files = Vec::new();
    let written = carve_and_write(&run, &mut found, &mut files);
    let Findings {
        mut stats,
        mut warnings,
        internal_errors,
    } = found;
    let (fragment_nondeterministic, failure) = match written {
        Ok(nondeterministic) => (nondeterministic, None),
        Err(error) if files.is_empty() => return Err(error),
        Err(error) => (false, Some(error)),
    };
    // D-193 (B8): writing re-reads the source, so the report takes the log
    // again; the earlier snapshot only decided which carves to flag.
    let unreadable_snapshot = snapshot_unreadable_regions(unreadable_regions);
    let (interrupted, nondeterministic_stop) = finish_scan_warnings(
        &stop,
        fragment_nondeterministic,
        &internal_errors,
        &mut stats,
        &mut warnings,
    );
    let (elapsed, bytes_scanned, throughput) =
        scan_throughput(t0, &stop, scan_progress.as_deref(), plan.bytes_in_extents);
    let input_info = build_input_info(image, image_len, image_identity, ctx);
    push_input_warnings(&input_info, &mut warnings);
    let mut report = assemble_scan_report(ScanReportAssembly {
        started,
        elapsed,
        bytes_scanned,
        throughput,
        image,
        image_len,
        input: input_info,
        mode: plan.mode,
        out_dir,
        ctx,
        opts,
        volumes,
        unreadable_snapshot,
        warnings,
        internal_errors,
        nondeterministic_stop,
        interrupted,
        files,
        stats,
    });
    match failure {
        None => Ok(report),
        Some(error) => {
            report.note_failure(&error);
            Err(error.context(FailedScan::new(report)))
        }
    }
}

/// Build the schema-valid report left behind when a read-error `abort` stops
/// the scan. It intentionally contains no carved files: work stopped before a
/// complete candidate set could be produced.
pub fn partial_report(
    input: &ScanInput<'_>,
    opts: &ScanOptions,
    ctx: &ScanContext,
    warnings: Vec<Warning>,
) -> ScanReport {
    let started = unix_timestamp();
    let unreadable_regions = match input.unreadable_regions.lock() {
        Ok(regions) => regions.clone(),
        Err(_) => Vec::new(),
    };
    let mut warnings = warnings;
    let interrupted = input.interrupt.as_ref().is_some_and(Interrupt::requested);
    if interrupted && !warnings.iter().any(|w| w.code == "INTERRUPTED") {
        warnings.push(Warning::new(
            "INTERRUPTED",
            "SIGINT requested a cooperative stop; the report is partial",
        ));
    }
    let input_info = build_input_info(input.image, input.image_len, input.image_identity, ctx);
    if input_info.unchanged == Some(false) {
        warnings.push(Warning::new(
            "IMAGE_MODIFIED",
            "source image size or mtime changed during the scan",
        ));
    }
    // D-216 (Low 16): resolve `auto` as the plan does, so a partial report
    // names the mode the run used, never `auto`.
    let mode = match opts.mode {
        ScanMode::Auto if input.volumes.is_empty() => ScanMode::Raw,
        ScanMode::Auto => ScanMode::Unallocated,
        other => other,
    };
    ScanReport {
        schema_version: SCHEMA_VERSION,
        tool: format!("Lazare {}", env!("CARGO_PKG_VERSION")),
        tool_info: ToolInfo::current(),
        image: input.image.to_string(),
        input: input_info,
        image_size: input.image_len,
        filesystem: input.volumes.first().cloned(),
        mode: mode.as_str().to_string(),
        output_dir: input.out_dir.display().to_string(),
        argv: ctx.argv.clone(),
        options: opts.report_options(),
        case_id: ctx.case_id.clone(),
        examiner: ctx.examiner.clone(),
        started_at: crate::util::iso8601_utc(started),
        started_at_unix: started,
        duration_ms: 0,
        bytes_scanned: 0,
        throughput_mib_s: 0.0,
        stats: ScanStats::default(),
        volumes: input
            .volumes
            .iter()
            .enumerate()
            .map(|(i, fs)| VolumeSummary::from_fs(i + 1, fs, true))
            .collect(),
        regions: Vec::new(),
        unreadable_regions,
        warnings,
        internal_errors: Vec::new(),
        nondeterministic_stop: false,
        interrupted,
        files: Vec::new(),
    }
}

/// H-39, D-143, D-144: fragment recovery defaults and B-06 windows.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "scan/tests/fragments.rs"]
mod fragments_tests;

/// H-38: single-pass header discovery, interrupts and cleanup.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "scan/tests/single_pass.rs"]
mod single_pass_tests;

/// H-42: unreadable regions, warnings and the memory budget.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "scan/tests/budget.rs"]
mod budget_tests;

/// D-805: files written while the carve goes on.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "scan/tests/publish.rs"]
mod publish_tests;

/// D-152: the per-type profile of B-06 fragment joining.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "scan/tests/fragment_kinds.rs"]
mod fragment_kinds_tests;

/// H-50: the zero-page header walk.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "scan/tests/header_walk.rs"]
mod header_walk_tests;

/// D-121: the output-directory warning follows any group or world write bit
/// again, and a directory the run creates is never wider than `0o700` (D-196).
#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
#[path = "scan/tests/output_dir_mode.rs"]
mod output_dir_mode_tests;

/// D-151: the deleted-metadata pass reads an entry up to the same per-file
/// bound as the normal carve.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "scan/tests/metadata_limits.rs"]
mod metadata_limits_tests;

/// D-127: B-06 looks past a PDF carve for another footer.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "scan/tests/pdf_footer_reach.rs"]
mod pdf_footer_reach_tests;
