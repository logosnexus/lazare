//! D-156: reassembly guided by a file's own index. Where B-06 joins two
//! pieces across a gap it can bound, a file whose format lists where its
//! parts lie can be followed through any number of pieces placed anywhere in
//! a volume's free space: an MP4 sample table, a ZIP central directory, the
//! pages of a SQLite b-tree. Every placement is checked by the format's own
//! proof, the assembled file is deep-validated, and a result that more than
//! one placement explains is `suspect`.

use super::*;
use crate::signatures::WorkExhausted;
use std::collections::BTreeMap;

mod mp4;
mod space;
mod sqlite;
mod walk;
mod zip;

use space::{fragments_of, read_file, Run, Space};
use walk::{Clock, Miss, Placed, Plan, Walker};

/// Wall-clock budget for the whole stage.
const STAGE_TIME: Duration = Duration::from_secs(120);
/// Wall-clock budget for one head.
const HEAD_TIME: Duration = Duration::from_secs(30);

/// Kinds whose index D-156 follows.
pub(super) const KINDS: [FileType; 6] = [
    FileType::Mp4,
    FileType::Zip,
    FileType::Docx,
    FileType::Xlsx,
    FileType::Pptx,
    FileType::Sqlite,
];

#[derive(Clone, Copy)]
pub(super) struct ReassembleCtx<'a> {
    pub(super) source: &'a dyn ImageSource,
    pub(super) candidates: &'a [Candidate],
    pub(super) volumes: &'a [FsInfo],
    pub(super) opts: &'a ScanOptions,
    pub(super) budget: &'a Arc<MemoryBudget>,
    pub(super) stop: &'a Stop,
}

/// Counts reported in the stage's summary warning.
#[derive(Default)]
struct Tally {
    heads: usize,
    placed: usize,
    accepted: usize,
    suspect: usize,
    rejected: usize,
    missed: usize,
    /// Why walks stopped, by reason.
    reasons: BTreeMap<&'static str, usize>,
    timed_out: bool,
}

impl Tally {
    fn miss(&mut self, why: &'static str) {
        self.missed += 1;
        *self.reasons.entry(why).or_default() += 1;
    }
}

/// The format plan a head is followed with.
enum AnyPlan {
    Mp4(mp4::Mp4Plan),
    Zip(zip::ZipPlan),
    Sqlite(sqlite::SqlitePlan),
}

impl AnyPlan {
    fn walk(&self, space: &Space<'_>, head: u64, clock: Clock<'_>) -> Result<Placed, Miss> {
        match self {
            Self::Mp4(p) => Walker {
                space,
                plan: p,
                clock,
            }
            .walk(head),
            Self::Zip(p) => Walker {
                space,
                plan: p,
                clock,
            }
            .walk(head),
            // D-721 (review N1): the placer polls the stop too.
            Self::Sqlite(p) => p.place(space, head, clock),
        }
    }

    fn len(&self) -> u64 {
        match self {
            Self::Mp4(p) => p.len(),
            Self::Zip(p) => p.len(),
            Self::Sqlite(p) => p.len(),
        }
    }

    fn ambiguous_index(&self) -> bool {
        match self {
            Self::Mp4(p) => p.ambiguous_index,
            Self::Zip(p) => p.ambiguous_index,
            Self::Sqlite(_) => false,
        }
    }

    fn method(&self) -> &'static str {
        match self {
            Self::Mp4(_) => "index_mp4_sample_table",
            Self::Zip(_) => "index_zip_central_directory",
            Self::Sqlite(_) => "index_sqlite_btree",
        }
    }
}

/// One volume's free space and the ZIP directories found in it.
struct VolumeState<'a> {
    space: Space<'a>,
    zips: Option<zip::ZipIndex>,
}

/// The heads to follow: candidates of the indexed kinds that start a cluster
/// inside a volume's free space, one per offset for the ZIP family, and not
/// already joined by B-06.
fn heads<'c>(ctx: &ReassembleCtx<'c>, kept: &[CarvedData]) -> Vec<(usize, Vec<&'c Candidate>)> {
    let joined: HashSet<u64> = kept
        .iter()
        .filter(|f| f.join.is_some())
        .map(|f| f.candidate.offset)
        .collect();
    let mut by_offset: BTreeMap<u64, (usize, Vec<&Candidate>)> = BTreeMap::new();
    for cand in ctx.candidates {
        if !KINDS.contains(&cand.kind) || !ctx.opts.types.contains(&cand.kind) {
            continue;
        }
        let Some(vol) = ctx.volumes.iter().position(|v| {
            cand.offset >= v.offset && cand.offset < v.offset.saturating_add(v.length)
        }) else {
            continue;
        };
        let Some(fs) = ctx.volumes.get(vol) else {
            continue;
        };
        if !is_cluster_boundary(cand.offset, fs) || joined.contains(&cand.offset) {
            continue;
        }
        by_offset
            .entry(cand.offset)
            .or_insert_with(|| (vol, Vec::new()))
            .1
            .push(cand);
    }
    by_offset.into_values().collect()
}

pub(super) fn reassemble_by_index(
    ctx: &ReassembleCtx<'_>,
    mut kept: Vec<CarvedData>,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> Result<(Vec<CarvedData>, bool)> {
    if ctx.volumes.is_empty() {
        warnings.push(Warning::new(
            "INDEX_REASSEMBLY_SKIPPED",
            "index-guided reassembly needs a detected volume with free-space extents; no reassembly attempted",
        ));
        return Ok((kept, false));
    }
    let started = Instant::now();
    let stage_deadline = started + STAGE_TIME;
    let mut tally = Tally::default();
    // D-312: each volume's copy of its free space is held for the stage.
    let mut spaces = HeldCharge::new(ctx.budget);
    let mut volumes: HashMap<usize, Option<VolumeState<'_>>> = HashMap::new();
    let mut results: Vec<CarvedData> = Vec::new();
    for (vol, cands) in heads(ctx, &kept) {
        if ctx.stop.check() {
            break;
        }
        if Instant::now() >= stage_deadline {
            tally.timed_out = true;
            break;
        }
        let Some(fs) = ctx.volumes.get(vol) else {
            continue;
        };
        let state = match volumes.entry(vol) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(volume_state(ctx.source, fs, &mut spaces, &mut tally)?)
            }
        };
        let Some(state) = state.as_mut() else {
            continue;
        };
        let Some(&first) = cands.first() else {
            continue;
        };
        if state.space.extent_of(first.offset).is_none() {
            continue;
        }
        tally.heads += 1;
        let clock = Clock {
            deadline: (Instant::now() + HEAD_TIME).min(stage_deadline),
            stop: ctx.stop,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            follow_head(ctx, state, &cands, clock, &mut tally)
        }));
        match outcome {
            Ok(Ok(Some(data))) => results.push(data),
            Ok(Ok(None)) => {}
            Ok(Err(e)) => {
                if super::budget::is_fatal(&e) {
                    return Err(e);
                }
            }
            Err(payload) => internal_errors.push(InternalError {
                offset: first.offset,
                file_type: first.kind,
                message: panic_message(payload.as_ref()),
            }),
        }
    }
    if ctx.opts.verified_only {
        super::filter::drop_unverified_replacements(&kept, &mut results, |a, b| {
            a == b || (zip::ZIP_KINDS.contains(&a) && zip::ZIP_KINDS.contains(&b))
        });
    }
    for data in &results {
        let zip_family = zip::ZIP_KINDS.contains(&data.candidate.kind);
        kept.retain(|f| {
            f.candidate.offset != data.candidate.offset
                || !(f.candidate.kind == data.candidate.kind
                    || (zip_family && zip::ZIP_KINDS.contains(&f.candidate.kind)))
        });
    }
    kept.extend(results);
    kept.sort_by_key(|f| (f.candidate.offset, f.candidate.kind as u8));
    warnings.push(Warning::new(
        "INDEX_REASSEMBLY",
        format!(
            "index-guided reassembly followed {} heads: {} placed in more than one piece, {} emitted ({} suspect), {} rejected by deep validation, {} not reassembled{}{}",
            tally.heads,
            tally.placed,
            tally.accepted,
            tally.suspect,
            tally.rejected,
            tally.missed,
            if tally.reasons.is_empty() {
                String::new()
            } else {
                let parts: Vec<String> =
                    tally.reasons.iter().map(|(why, n)| format!("{n} {why}")).collect();
                format!(" ({})", parts.join(", "))
            },
            if tally.timed_out { "; stage time limit reached" } else { "" }
        ),
    ));
    // D-208 (Low 3): a wall-clock stop makes the result depend on the machine.
    Ok((kept, tally.timed_out))
}

/// The free space of one volume, charged to `spaces` for the stage (D-312).
fn volume_state<'a>(
    source: &'a dyn ImageSource,
    fs: &FsInfo,
    spaces: &mut HeldCharge,
    tally: &mut Tally,
) -> Result<Option<VolumeState<'a>>> {
    let Some(space) = Space::new(source, fs) else {
        return Ok(None);
    };
    let bytes = (space.extents.capacity() * std::mem::size_of::<Extent>()) as u64;
    if !spaces.try_grow(bytes, "copying a volume's free space for reassembly")? {
        tally.miss("over --max-memory");
        return Ok(None);
    }
    Ok(Some(VolumeState { space, zips: None }))
}

/// D-312: what one head may hold while it is planned and walked, sized from
/// the stage's pool so the window is reserved before anything is read.
#[derive(Debug, Clone, Copy)]
struct WorkCaps {
    index: mp4::IndexCaps,
    sqlite_cache: usize,
    /// D-720: bytes of index records the SQLite placer may keep.
    sqlite_keys: usize,
}

impl WorkCaps {
    fn for_pool(limit: u64) -> Self {
        // A sixteenth each for the MP4 index and its samples (held twice), and
        // for the SQLite page cache: at most a quarter of the pool together.
        // D-720: and a sixteenth for the SQLite index records (a SQLite head
        // holds its cache and its records, an eighth).
        let part = limit / 16;
        let sample = std::mem::size_of::<crate::signatures::mp4::SampleAt>() as u64;
        Self {
            index: mp4::IndexCaps {
                moov: mp4::MAX_MOOV.min(part),
                samples: usize::try_from(part / sample)
                    .unwrap_or(usize::MAX)
                    .min(mp4::MAX_SAMPLES),
            },
            sqlite_cache: usize::try_from(part)
                .unwrap_or(usize::MAX)
                .min(sqlite::MAX_CACHED_BYTES),
            sqlite_keys: usize::try_from(part)
                .unwrap_or(usize::MAX)
                .min(sqlite::MAX_KEY_BYTES),
        }
    }

    /// Bytes reserved for planning and walking a head of `kind` in clusters
    /// of `cs` bytes: one free-space sweep read, and the kind's own state.
    fn window(self, kind: FileType, cs: u64) -> u64 {
        let sweep = space::SWEEP_CHUNK + space::SWEEP_WINDOW as u64 + cs;
        let own = match kind {
            FileType::Mp4 => self.index.held_bytes(),
            FileType::Sqlite => (self.sqlite_cache as u64).saturating_add(self.sqlite_keys as u64),
            _ => zip::splice_window(cs),
        };
        sweep.saturating_add(own)
    }
}

/// Build the plan for one head offset. D-721 (review N1): planning ends at
/// the head's deadline or the run's stop.
fn plan_for(
    ctx: &ReassembleCtx<'_>,
    state: &mut VolumeState<'_>,
    cands: &[&Candidate],
    (clock, caps): (Clock<'_>, WorkCaps),
) -> Option<AnyPlan> {
    let first = cands.first()?;
    let head = first.offset;
    match first.kind {
        FileType::Mp4 => mp4::plan(&state.space, head, clock, caps.index).map(AnyPlan::Mp4),
        FileType::Sqlite => {
            let header = state
                .space
                .read(head, crate::signatures::sqlite::HEADER_LEN)?;
            let mut plan = sqlite::SqlitePlan::new(&header)?;
            plan.cache_bytes = caps.sqlite_cache;
            plan.key_bytes = caps.sqlite_keys;
            // Page 1 has to be in the head's own run.
            let extent = state.space.extent_of(head)?;
            (extent.end() - head >= plan.head_proven()).then_some(AnyPlan::Sqlite(plan))
        }
        _ => {
            let space = &state.space;
            let index = state
                .zips
                .get_or_insert_with(|| zip::ZipIndex::new(space, clock, ctx.budget));
            index
                .plan(space, head, ctx.opts.max_size, clock)
                .map(AnyPlan::Zip)
        }
    }
}

fn follow_head(
    ctx: &ReassembleCtx<'_>,
    state: &mut VolumeState<'_>,
    cands: &[&Candidate],
    clock: Clock<'_>,
    tally: &mut Tally,
) -> Result<Option<CarvedData>> {
    let Some(&first) = cands.first() else {
        return Ok(None);
    };
    // D-312: the planning and walking window is reserved first; the stage is
    // serial, so a window that does not fit now never will.
    let caps = WorkCaps::for_pool(ctx.budget.limit());
    let window = caps.window(first.kind, state.space.cs);
    if !ctx
        .budget
        .try_reserve(window, "planning an index-guided reassembly")?
    {
        tally.miss("over --max-memory");
        return Ok(None);
    }
    let mut window_guard = BudgetGuard::assume(ctx.budget, window);
    let plan = plan_for(ctx, state, cands, (clock, caps));
    // D-722 (review P8): a ZIP index the clock cut short is kept for the
    // volume (rebuilding it would spend each later head's time on the same
    // search), but what it plans depends on how far the search got: every
    // head planned against it marks the stage timed out.
    if zip::ZIP_KINDS.contains(&first.kind)
        && state
            .zips
            .as_ref()
            .is_some_and(|z| matches!(z.cut(), Some(Miss::Deadline)))
    {
        tally.timed_out = true;
    }
    let Some(plan) = plan else {
        // D-628: a plan cut short by the head's deadline is out of time,
        // as a walk that the deadline ends is. D-721: one the run's stop
        // ends is named as such, and the run reports the stop itself.
        match clock.ended() {
            Some(end) => {
                tally.timed_out |= matches!(end, Miss::Deadline);
                tally.miss(end.reason());
            }
            None => tally.miss("with no usable index"),
        }
        return Ok(None);
    };
    let len = plan.len();
    if len == 0 || len > ctx.opts.max_size {
        tally.miss("longer than --max-size");
        return Ok(None);
    }
    // The walk reads whole entries and pages of the file, so the file's own
    // buffer is held from here; it is the one the assembled bytes use.
    // D-506 (review N-S1): the stage is serial and the window is still held,
    // so a buffer that does not fit beside it now never will. Waiting for it
    // (as before) could block until Ctrl-C; the head is a miss instead.
    if !ctx
        .budget
        .try_reserve(len, "allocating an index-guided reassembly buffer")
        .unwrap_or(false)
    {
        tally.miss("over --max-memory");
        return Ok(None);
    }
    let _guard = BudgetGuard::assume(ctx.budget, len);
    let placed = match plan.walk(&state.space, first.offset, clock) {
        Ok(placed) => placed,
        Err(miss) => {
            tally.timed_out |= matches!(miss, Miss::Deadline);
            tally.miss(miss.reason());
            return Ok(None);
        }
    };
    let cs = state.space.cs;
    let fragments = fragments_of(&placed.runs, len, cs);
    if fragments.len() < 2 {
        // One contiguous run: the carve already has these bytes.
        tally.miss("found in one piece");
        return Ok(None);
    }
    tally.placed += 1;
    // The walk is over; its window is no longer needed.
    window_guard.release();
    let Some(bytes) = usize::try_from(len)
        .ok()
        .and_then(|n| read_file(&state.space, &placed.runs, 0, n))
    else {
        tally.miss("unreadable");
        return Ok(None);
    };
    let ambiguous = plan.ambiguous_index() || !placed.ambiguous.is_empty();
    let kinds: Vec<FileType> = match first.kind {
        FileType::Mp4 | FileType::Sqlite => vec![first.kind],
        _ => zip::ZIP_KINDS
            .iter()
            .copied()
            .filter(|k| cands.iter().any(|c| c.kind == *k))
            .collect(),
    };
    for kind in kinds {
        let Some(cand) = cands.iter().find(|c| c.kind == kind) else {
            continue;
        };
        let job = Assembled {
            cand,
            bytes: &bytes,
            fragments: &fragments,
            placed: &placed,
            runs: &placed.runs,
            method: plan.method(),
            ambiguous,
            cs,
        };
        let verdict = match judge(ctx, &job) {
            Ok(verdict) => verdict,
            Err(WorkExhausted) => {
                tally.miss("over --max-work-per-candidate");
                return Ok(None);
            }
        };
        if let Some(data) = verdict {
            tally.accepted += 1;
            if data.validity == Validity::Suspect {
                tally.suspect += 1;
            }
            return Ok(Some(data));
        }
    }
    tally.rejected += 1;
    Ok(None)
}

struct Assembled<'a> {
    cand: &'a Candidate,
    bytes: &'a [u8],
    fragments: &'a [Fragment],
    placed: &'a Placed,
    runs: &'a [Run],
    method: &'static str,
    ambiguous: bool,
    cs: u64,
}

/// Deep-validate the assembled bytes and label them. `Err` means that
/// `--max-work-per-candidate` ended the check (D-302).
fn judge(
    ctx: &ReassembleCtx<'_>,
    job: &Assembled<'_>,
) -> Result<Option<CarvedData>, WorkExhausted> {
    let opts = ctx.opts;
    let kind = job.cand.kind;
    let limits = ValidationLimits::new(opts.max_validator_memory.min(ctx.budget.limit()));
    // D-302: one per-candidate meter covers the analysis, the decode check
    // and the SQLite junction rule, like a contiguous carve's.
    let meter = WorkMeter::new(effective_max_work(opts));
    meter.charge_len(job.bytes.len())?;
    let mut analysis = match analyze_with_limits_meter(
        kind,
        job.bytes,
        true,
        opts.pdf_eof,
        limits,
        Some(&meter),
    ) {
        Need::Analyzed(analysis) => analysis,
        Need::WorkLimit => return Err(WorkExhausted),
        _ => return Ok(None),
    };
    if !analysis.complete || analysis.end != job.bytes.len() || analysis.score < opts.min_score {
        return Ok(None);
    }
    let detail = validate_deep_detail_meter(kind, job.bytes, &analysis, limits, Some(&meter))?;
    let status = analysis.status(false);
    let validation = detail.validation;
    let wanted = if kind == FileType::Mp4 {
        Validity::Structural
    } else {
        Validity::Verified
    };
    if Validity::from_legacy(validation, status) != wanted {
        return Ok(None);
    }
    // D-798: a part that was not checked lowers the label, not the proof.
    let mut validity = Validity::from_checks(validation, status, &detail.checks);
    let mut notes = vec![format!(
        "index-guided reassembly placed {} fragments by {}; {} index checkpoints passed",
        job.fragments.len(),
        job.method,
        job.placed.checked
    )];
    if job.placed.unchecked_bytes > 0 {
        notes.push(format!(
            "{} bytes lie outside every index checkpoint and were placed by contiguity",
            job.placed.unchecked_bytes
        ));
    }
    if job.placed.bridged > 0 {
        notes.push(format!(
            "{} deflated entries crossed more than one break and were followed by their inflater; each entry's CRC-32 proves its pieces",
            job.placed.bridged
        ));
    }
    if kind == FileType::Sqlite && !sqlite_junctions_proven(job, limits, &meter)? {
        validity = Validity::Suspect;
        notes.push(
            "a junction lies next to a cluster whose place nothing proves: only freelist \
             leaves or last pages of overflow chains"
                .into(),
        );
    }
    if job.ambiguous {
        validity = Validity::Suspect;
        notes.extend(job.placed.ambiguous.iter().cloned());
        notes.push("more than one placement explains the index; labelled suspect".into());
    }
    analysis.notes.extend(notes);
    Ok(Some(carved(
        job, analysis, detail, validation, status, validity,
    )))
}

/// D-156's junction rule (D-152's, by cluster, with followed overflow links
/// as proof) at every junction of a reassembled database.
fn sqlite_junctions_proven(
    job: &Assembled<'_>,
    limits: ValidationLimits,
    meter: &WorkMeter,
) -> Result<bool, WorkExhausted> {
    let cuts: Vec<u64> = job.runs.iter().skip(1).map(|run| run.fc * job.cs).collect();
    crate::signatures::sqlite::index_junctions_proven(job.bytes, &cuts, job.cs, limits, Some(meter))
}

fn carved(
    job: &Assembled<'_>,
    analysis: Analysis,
    detail: ValidationDetail,
    validation: Validation,
    status: Status,
    validity: Validity,
) -> CarvedData {
    let confidence = analysis.score;
    let ValidationDetail {
        notes: validation_notes,
        checks: detail_checks,
        validated_bytes,
        ..
    } = detail;
    let mut validation_checks =
        base_validity_checks(job.cand.kind, validation, status, &validation_notes);
    validation_checks.extend(detail_checks);
    let first = job.fragments.first().map_or(0, |f| f.offset + f.len);
    let second = job.fragments.get(1).map_or(0, |f| f.offset);
    let join = JoinEvidence {
        method: job.method.to_string(),
        cut: first,
        tail_start: second,
        // Pieces may lie in any order; the field is at least one.
        gap_clusters: (first.abs_diff(second) / job.cs.max(1)).max(1),
        unique: !job.ambiguous,
    };
    CarvedData {
        candidate: job.cand.clone(),
        tail_trimmed_bytes: 0,
        payload: PayloadSpec::Join {
            fragments: job.fragments.to_vec(),
        },
        output_len: job.bytes.len() as u64,
        sha256: sha256_hex(job.bytes),
        analysis,
        sha256_original: None,
        repaired: false,
        repair_suffix: Vec::new(),
        crop_repair: None,
        recovered_rows: None,
        total_rows: None,
        validation,
        validity,
        validation_notes,
        validated_bytes,
        validation_checks,
        fragments: job.fragments.to_vec(),
        checks: None,
        confidence: Some(confidence),
        alternatives: None,
        join: Some(join),
        join_alternatives: None,
        custom: None,
    }
}

/// Hidden fuzz entry point for D-156: the input is a one-volume image whose
/// every cluster is free, followed from offset 0 as each kind whose index
/// D-156 reads, so the ZIP directory reader, the SQLite page checks, the MP4
/// sample table and the walkers that follow them all see hostile bytes.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub fn fuzz_index_reassembly(data: &[u8]) {
    use crate::image::fuzz_support::MAX_FUZZ_PAYLOAD;

    let data = data.get(..MAX_FUZZ_PAYLOAD).unwrap_or(data);
    let Some((&shift, _)) = data.split_first() else {
        return;
    };
    let cluster_size = 512u64 << (shift % 4);
    let heads: Vec<(u64, FileType)> = KINDS.iter().map(|&kind| (0, kind)).collect();
    let (_, internal_errors) = reassemble_in_memory(data, cluster_size, &heads);
    assert!(
        internal_errors.is_empty(),
        "index-guided reassembly panicked: {:?}",
        internal_errors.first().map(|e| &e.message)
    );
}

/// Run the stage over `data` as one volume whose every whole cluster is
/// free, with a candidate at each of `heads`.
#[cfg(any(test, feature = "fuzzing"))]
fn reassemble_in_memory(
    data: &[u8],
    cluster_size: u64,
    heads: &[(u64, FileType)],
) -> (Vec<CarvedData>, Vec<InternalError>) {
    reassemble_in_memory_with(data, cluster_size, heads, 64 * 1024 * 1024)
}

/// [`reassemble_in_memory`] under a `--max-memory` of `max_memory`.
#[cfg(any(test, feature = "fuzzing"))]
fn reassemble_in_memory_with(
    data: &[u8],
    cluster_size: u64,
    heads: &[(u64, FileType)],
    max_memory: u64,
) -> (Vec<CarvedData>, Vec<InternalError>) {
    let (rows, errors, _) =
        reassemble_in_memory_limits(data, cluster_size, heads, max_memory, 64 * 1024 * 1024);
    (rows, errors)
}

/// [`reassemble_in_memory_with`] that also takes `--max-work-per-candidate`
/// and returns the stage's warnings.
#[cfg(any(test, feature = "fuzzing"))]
fn reassemble_in_memory_limits(
    data: &[u8],
    cluster_size: u64,
    heads: &[(u64, FileType)],
    max_memory: u64,
    max_work: u64,
) -> (Vec<CarvedData>, Vec<InternalError>, Vec<Warning>) {
    use crate::image::fuzz_support::MemSource;

    let len = data.len() as u64 / cluster_size * cluster_size;
    if len == 0 {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let source = MemSource::new(data.to_vec());
    let fs = FsInfo {
        kind: crate::fs::FsKind::Fat32,
        offset: 0,
        length: len,
        bytes_per_sector: 512,
        sectors_per_cluster: u32::try_from(cluster_size / 512).unwrap_or(1),
        cluster_size,
        data_start: 0,
        total_clusters: len / cluster_size,
        free_clusters: len / cluster_size,
        free_extents: vec![Extent { offset: 0, len }],
        partition_index: None,
        partition_type: None,
        label: None,
        details: BTreeMap::new(),
        fat_cache: None,
        boot_at: None,
    };
    let candidates: Vec<Candidate> = heads
        .iter()
        .enumerate()
        .map(|(extent_id, &(offset, kind))| Candidate {
            offset,
            extent_end: len,
            extent_id,
            kind,
        })
        .collect();
    let opts = ScanOptions {
        types: FileType::all().to_vec(),
        index_reassembly: true,
        max_size: len,
        max_work_per_candidate: max_work,
        max_memory,
        ..ScanOptions::default()
    };
    let budget = Arc::new(MemoryBudget::new(opts.max_memory));
    let stop = Stop::new(Instant::now(), Duration::from_secs(60), None);
    let ctx = ReassembleCtx {
        source: &source,
        candidates: &candidates,
        volumes: std::slice::from_ref(&fs),
        opts: &opts,
        budget: &budget,
        stop: &stop,
    };
    let mut warnings = Vec::new();
    let mut internal_errors = Vec::new();
    let (rows, _) = reassemble_by_index(&ctx, Vec::new(), &mut warnings, &mut internal_errors)
        .unwrap_or_default();
    (rows, internal_errors, warnings)
}

#[cfg(test)]
mod tests;
