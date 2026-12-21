//! Candidate discovery: the parallel header search over the planned extents and
//! saving or resuming it as a session.

use super::*;

/// H-12b: maximum number of lazy tasks materialised at once. Counting, quota
/// assignment and scanning stay in task order, so batching cannot change the
/// deterministic candidate prefix or the global candidate budget.
const SCAN_TASK_BATCH: usize = 64;

/// The settings that decide which candidates discovery finds.
fn session_discovery(
    opts: &ScanOptions,
    volumes: &[FsInfo],
    plan: &ScanPlan,
) -> crate::session::Discovery {
    let mut types: Vec<String> = opts
        .types
        .iter()
        .map(|kind| crate::session::kind_name(*kind))
        .collect();
    types.sort();
    types.dedup();
    crate::session::Discovery {
        mode: plan.mode.as_str().to_string(),
        types,
        align: format!("{:?}", opts.align),
        chunk_size: opts.chunk_size,
        max_candidates: effective_max_candidates(opts),
        extents: plan.extents.iter().map(|e| (e.offset, e.len)).collect(),
        volumes: volumes
            .iter()
            .map(|v| crate::session::VolumeKey {
                offset: v.offset,
                length: v.length,
                cluster_size: v.cluster_size,
                cluster_base: cluster_base(v),
            })
            .collect(),
    }
}

/// What the discovery stage hands to carving: the candidates and the progress
/// of the header search, which is `None` when the candidates came from a saved
/// session and no image bytes were read to find them.
type Discovered = (Vec<Candidate>, Option<Arc<Progress>>);

/// Everything the discovery stage needs from `run_scan`.
pub(super) struct DiscoveryRun<'a> {
    pub(super) input: &'a ScanInput<'a>,
    pub(super) opts: &'a ScanOptions,
    pub(super) ctx: &'a ScanContext,
    pub(super) plan: &'a ScanPlan,
    pub(super) pool: &'a rayon::ThreadPool,
    pub(super) stop: &'a Stop,
    pub(super) budget: &'a Arc<MemoryBudget>,
}

/// Find the header candidates, or load them from a saved session, and save
/// them when asked. A candidate-limit hit is reported here as a warning.
pub(super) fn discover_candidates(
    run: DiscoveryRun<'_>,
    warnings: &mut Vec<Warning>,
) -> Result<Discovered> {
    let DiscoveryRun {
        input,
        opts,
        ctx,
        plan,
        pool,
        stop,
        budget,
    } = run;
    let discovery = session_discovery(opts, input.volumes, plan);
    let resumed = ctx.session.resume.is_some();
    let (candidates, progress, candidate_limit_hit) = if let Some(path) = &ctx.session.resume {
        let check = || stop.check();
        match crate::session::load_stoppable(
            path,
            input.source,
            input.image_len,
            &discovery,
            &check,
        ) {
            Ok(loaded) => {
                let candidates = resumed_candidates(path, &loaded.candidates);
                warnings.push(resumed_warning(path, candidates.len(), plan));
                (candidates, None, loaded.candidate_limit_hit)
            }
            // D-341: a stop while the session is checked ends discovery with
            // no candidates; the report then says why the scan stopped.
            Err(error) if is_session_stopped(&error) => {
                crate::ui::info(format_args!(
                    "stopped while checking the session {}; no candidates were loaded",
                    path.display()
                ));
                (Vec::new(), None, false)
            }
            Err(error) => return Err(error),
        }
    } else {
        let (candidates, progress, hit) =
            find_scan_candidates(input.source, plan, opts, input.volumes, pool, stop, budget)?;
        (candidates, Some(progress), hit)
    };
    if candidate_limit_hit {
        warnings.push(candidate_limit_warning(opts));
    }
    if let Some(path) = ctx.session.save.as_ref().filter(|_| !resumed) {
        warnings.extend(save_session(
            path,
            SessionSave {
                source: input.source,
                image_len: input.image_len,
                discovery: &discovery,
                candidates: &candidates,
                candidate_limit_hit,
                complete: !stop.check(),
            },
            stop,
        ));
    }
    Ok((candidates, progress))
}

/// The candidates of a validated session, in the order a fresh scan produces.
fn resumed_candidates(path: &Path, saved: &[crate::session::SessionCandidate]) -> Vec<Candidate> {
    let mut candidates: Vec<Candidate> = saved
        .iter()
        .map(|c| Candidate {
            offset: c.offset,
            extent_end: c.extent_end,
            extent_id: c.extent_id,
            kind: c.kind,
        })
        .collect();
    candidates.sort_by_key(|c| (c.offset, c.kind as u8));
    candidates.dedup_by(|a, b| a.offset == b.offset && a.kind == b.kind);
    crate::ui::info(format_args!(
        "resumed {} header candidate(s) from {} (discovery skipped)",
        candidates.len(),
        path.display()
    ));
    announce_signature_matches(&candidates);
    candidates
}

fn resumed_warning(path: &Path, count: usize, plan: &ScanPlan) -> Warning {
    Warning::new(
        "SESSION_RESUMED",
        format!(
            "header discovery was skipped: {count} candidate(s) were loaded from {} and checked against the image; the run that saved them covered {} of planned extents",
            path.display(),
            human_size(plan.bytes_in_extents)
        ),
    )
}

struct SessionSave<'a> {
    source: &'a dyn ImageSource,
    image_len: u64,
    discovery: &'a crate::session::Discovery,
    candidates: &'a [Candidate],
    candidate_limit_hit: bool,
    complete: bool,
}

/// Write the session file; a failure or an unfinished discovery is reported
/// as a warning rather than discarding the scan that already ran.
fn is_session_stopped(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<crate::session::SessionStopped>()
            .is_some()
    })
}

fn save_session(path: &Path, save: SessionSave<'_>, stop: &Stop) -> Option<Warning> {
    if !save.complete {
        return Some(Warning::new(
            "SESSION_NOT_SAVED",
            "header discovery was cut short, so its result is not a complete session and was not saved",
        ));
    }
    let entries: Vec<crate::session::SessionCandidate> = save
        .candidates
        .iter()
        .map(|c| crate::session::SessionCandidate {
            offset: c.offset,
            extent_end: c.extent_end,
            extent_id: c.extent_id,
            kind: c.kind,
        })
        .collect();
    let check = || stop.check();
    match crate::session::save_stoppable(
        path,
        save.source,
        save.image_len,
        (save.discovery, &entries, save.candidate_limit_hit),
        &check,
    ) {
        Ok(()) => {
            crate::ui::info(format_args!(
                "session saved: {} header candidate(s) in {} (resume with --resume)",
                entries.len(),
                path.display()
            ));
            None
        }
        // D-341: a stop while the session is written leaves no file.
        Err(error) if is_session_stopped(&error) => Some(Warning::new(
            "SESSION_NOT_SAVED",
            format!(
                "the run was stopped while the session was being written, so {} was not saved",
                path.display()
            ),
        )),
        Err(error) => Some(Warning::new(
            "SESSION_NOT_SAVED",
            format!("cannot write the session to {}: {error:#}", path.display()),
        )),
    }
}

fn find_scan_candidates(
    source: &dyn ImageSource,
    plan: &ScanPlan,
    opts: &ScanOptions,
    volumes: &[FsInfo],
    pool: &rayon::ThreadPool,
    stop: &Stop,
    budget: &MemoryBudget,
) -> Result<(Vec<Candidate>, Arc<Progress>, bool)> {
    let task_plan = TaskPlan::new(&plan.extents, opts.chunk_size);
    let scan_progress = Arc::new(Progress::new(plan.bytes_in_extents));
    crate::ui::info(format_args!(
        "scanning {} in {} extent(s)",
        human_size(plan.bytes_in_extents),
        plan.extents.len()
    ));
    let scan_phase = track_progress(
        &scan_progress,
        "Scanning",
        crate::ui::Unit::Bytes,
        Some("candidates"),
    );
    let find_ctx = CandidateScanCtx {
        source,
        types: &opts.types,
        opts,
        volumes,
        stop,
    };
    // H-38: the combined count/scan pass keeps at most SCAN_HITS_PER_TASK
    // candidates per task for one batch. Charge the worst-case list memory to
    // the same permit pool as the carve stage (the guard is released before
    // carving starts).
    let hits_reserve =
        (SCAN_TASK_BATCH * SCAN_HITS_PER_TASK * std::mem::size_of::<Candidate>()) as u64;
    // D-340: a stop while waiting ends discovery with no candidates.
    let Some(_hits_guard) =
        BudgetGuard::reserve_or_stop(budget, hits_reserve, "buffering candidate hit lists", stop)?
    else {
        return Ok((Vec::new(), scan_progress, false));
    };
    let (mut candidates, candidate_limit_hit) =
        find_candidates(&find_ctx, task_plan, &scan_progress, pool)?;
    candidates.sort_by_key(|c| (c.offset, c.kind as u8));
    candidates.dedup_by(|a, b| a.offset == b.offset && a.kind == b.kind);
    drop(scan_phase);
    crate::ui::info(format_args!(
        "scan finished: {} header candidate(s)",
        candidates.len()
    ));
    announce_signature_matches(&candidates);
    Ok((candidates, scan_progress, candidate_limit_hit))
}

// H-22: candidate discovery groups its shared worker inputs in `CandidateScanCtx`;
// source reads, quota assignment and warning order are unchanged.
pub(super) fn find_candidates(
    ctx: &CandidateScanCtx<'_>,
    task_plan: TaskPlan<'_>,
    progress: &Progress,
    pool: &rayon::ThreadPool,
) -> Result<(Vec<Candidate>, bool)> {
    if ctx.stop.check() {
        return Ok((Vec::new(), false));
    }
    let max_u64 = effective_max_candidates(ctx.opts);
    let max = usize::try_from(max_u64).unwrap_or(usize::MAX);
    let mut out = Vec::new();
    // Only the initial capacity is capped; the vector still grows to the
    // configured limit if that many candidates really exist.
    out.try_reserve_exact(max.min(SCAN_TASK_BATCH * 64))
        .context("cannot reserve candidate result vector")?;
    let mut total: u64 = 0;
    let mut hit = false;
    let mut remaining = max;
    let mut tasks = task_plan.iter();

    // H-12b: count, allocate quotas and scan one bounded batch at a time. The
    // old all-at-once version materialised one Task per chunk (about 10 MiB of
    // plan per declared TiB) before any budget could be checked. Quotas are
    // still assigned in task order, so the result is byte-for-byte identical.
    loop {
        if ctx.stop.check() {
            break;
        }
        let batch: Vec<Task> = tasks.by_ref().take(SCAN_TASK_BATCH).collect();
        if batch.is_empty() {
            break;
        }
        // H-38: one read per chunk. The combined pass records the plausible
        // header candidates and their count; quotas are still assigned in task
        // order after the parallel pass, so the selection is unchanged. A task
        // whose hit list reached the bounded cap is re-read with `scan_task`
        // after its quota is known (the two-pass fallback).
        let mut combined: Vec<BatchScan> = pool.install(|| {
            batch
                .par_iter()
                .map_init(Vec::<u8>::new, |scratch, task| {
                    let scanned = count_scan_task(ctx, task, scratch);
                    if scanned.as_ref().is_ok_and(|batch| batch.read) {
                        progress.live.fetch_add(task.scan_len, Ordering::Relaxed);
                    }
                    scanned
                })
                .collect::<Result<Vec<_>>>()
        })?;
        if ctx.stop.check() {
            // H-34: the parallel pass joined, so every `read` entry is a
            // finished chunk. Credit those bytes before the partial stop
            // instead of dropping the whole in-flight batch.
            for (task, batch) in batch.iter().zip(&combined) {
                if batch.read {
                    progress.done.fetch_add(task.scan_len, Ordering::Relaxed);
                }
            }
            break;
        }
        let counts: Vec<usize> = combined.iter().map(|batch| batch.count).collect();
        for &count in &counts {
            total = total.saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
            if total > max_u64 {
                hit = true;
            }
        }
        progress.hits.store(total, Ordering::Relaxed);
        let quotas: Vec<usize> = counts
            .iter()
            .map(|&count| {
                let quota = count.min(remaining);
                remaining = remaining.saturating_sub(quota);
                quota
            })
            .collect();

        let mut fallback_scratch: Vec<u8> = Vec::new();
        for (index, ((task, quota), entry)) in batch
            .iter()
            .zip(quotas)
            .zip(combined.iter_mut())
            .enumerate()
        {
            if quota == 0 {
                // H-34: no quota remained, but the chunk read finished in the
                // combined pass, so its bytes count as scanned.
                if entry.read {
                    progress.done.fetch_add(task.scan_len, Ordering::Relaxed);
                }
                continue;
            }
            if entry.hits.len() >= quota {
                entry.hits.truncate(quota);
                progress.done.fetch_add(task.scan_len, Ordering::Relaxed);
                out.append(&mut entry.hits);
            } else if ctx.stop.check() {
                // H-34: the stop arrived after the batch joined. Credit every
                // finished read from here on; none of them is in flight.
                for (task, entry) in batch.iter().zip(combined.iter()).skip(index) {
                    if entry.read {
                        progress.done.fetch_add(task.scan_len, Ordering::Relaxed);
                    }
                }
                break;
            } else {
                let candidates = scan_task(ctx, task, progress, quota, &mut fallback_scratch)?;
                out.extend(candidates);
            }
        }
    }
    Ok((out, hit))
}

/// H-38: one chunk read that both counts plausible headers and keeps their
/// exact candidate prefix. The per-task cap bounds memory for hostile images;
/// `find_candidates` re-reads only a task whose quota exceeds its stored list.
pub(super) const SCAN_HITS_PER_TASK: usize = 4096;

pub(super) struct BatchScan {
    pub(super) count: usize,
    pub(super) hits: Vec<Candidate>,
    /// H-34/H-60: the whole chunk was header-searched. The stop path credits
    /// only these bytes; an aborted walker credits nothing.
    pub(super) read: bool,
}

/// H-50: the maximal runs of non-zero 4 KiB pages of one task buffer. The page
/// scan is shared by every enabled type, so the three header passes do not
/// re-read the same zero-page layout.
pub(super) struct HeaderWalker {
    runs: Vec<(usize, usize)>,
}

impl HeaderWalker {
    pub(super) fn new(buf: &[u8]) -> Self {
        const PAGE: usize = 4096;
        const ZERO_PAGE: [u8; PAGE] = [0; PAGE];
        let is_zero = |start: usize, end: usize| {
            buf.get(start..end)
                .is_some_and(|p| ZERO_PAGE.get(..p.len()) == Some(p))
        };
        let mut runs = Vec::new();
        let mut page = 0usize;
        while page.saturating_mul(PAGE) < buf.len() {
            let start = page * PAGE;
            let end = (start + PAGE).min(buf.len());
            if is_zero(start, end) {
                page += 1;
                continue;
            }
            let run_start = start;
            let mut run_end = end;
            page += 1;
            while page.saturating_mul(PAGE) < buf.len() {
                let s = page * PAGE;
                let e = (s + PAGE).min(buf.len());
                if is_zero(s, e) {
                    break;
                }
                run_end = e;
                page += 1;
            }
            runs.push((run_start, run_end));
        }
        Self { runs }
    }

    /// Visit header matches in ascending offset order. None of the enabled
    /// headers contains a zero byte, so a match cannot start in, cross or
    /// touch an all-zero page; the offsets are the same as a whole-buffer
    /// search. The callback returns false to stop.
    pub(super) fn for_each(&self, buf: &[u8], needle: &[u8], mut visit: impl FnMut(usize) -> bool) {
        let finder = memchr::memmem::Finder::new(needle);
        // Keep the walker correct for a future needle that does contain zero:
        // then a zero page cannot be skipped and the whole buffer is searched.
        if needle.contains(&0) {
            for rel in finder.find_iter(buf) {
                if !visit(rel) {
                    return;
                }
            }
            return;
        }
        for &(run_start, run_end) in &self.runs {
            let run = buf.get(run_start..run_end).unwrap_or_default();
            for rel in finder.find_iter(run) {
                if !visit(run_start + rel) {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) fn for_each_header(buf: &[u8], needle: &[u8], visit: impl FnMut(usize) -> bool) {
    HeaderWalker::new(buf).for_each(buf, needle, visit);
}

// H-22: the counting worker keeps chunk accounting identical; scratch reuse
// is a per-worker allocation optimization (R2-02, ADR-H15).
pub(super) fn count_scan_task(
    ctx: &CandidateScanCtx<'_>,
    task: &Task,
    scratch: &mut Vec<u8>,
) -> Result<BatchScan> {
    if ctx.stop.check() {
        return Ok(BatchScan {
            count: 0,
            hits: Vec::new(),
            read: false,
        });
    }
    scratch.resize(task.read_len as usize, 0);
    read_exact_at(ctx.source, scratch, task.start)
        .with_context(|| format!("cannot read scan chunk at offset {}", task.start))?;
    let mut count = 0usize;
    let mut hits = Vec::new();
    let mut stopped = false;
    let walker = HeaderWalker::new(scratch.as_slice());
    for &kind in ctx.types {
        walker.for_each(scratch.as_slice(), kind.header(), |rel| {
            if ctx.stop.check() {
                stopped = true;
                return false;
            }
            let Some(rel) = candidate_start(kind, rel) else {
                return true;
            };
            if rel as u64 >= task.scan_len || !plausible_header(kind, scratch.as_slice(), rel) {
                return true;
            }
            let offset = task.start + rel as u64;
            if aligned(offset, ctx.opts.align, ctx.volumes) {
                count = count.saturating_add(1);
                if hits.len() < SCAN_HITS_PER_TASK {
                    hits.push(Candidate {
                        offset,
                        extent_end: task.extent_end,
                        extent_id: task.extent_id,
                        kind,
                    });
                }
            }
            true
        });
        if stopped {
            return Ok(BatchScan {
                count,
                hits,
                read: false,
            });
        }
    }
    Ok(BatchScan {
        count,
        hits,
        read: true,
    })
}

// H-22: the scanning worker keeps chunk order and panic containment
// identical; scratch reuse is a per-worker allocation optimization (R2-02).
pub(super) fn scan_task(
    ctx: &CandidateScanCtx<'_>,
    task: &Task,
    progress: &Progress,
    quota: usize,
    scratch: &mut Vec<u8>,
) -> Result<Vec<Candidate>> {
    scratch.resize(task.read_len as usize, 0);
    read_exact_at(ctx.source, scratch, task.start)
        .with_context(|| format!("cannot read scan chunk at offset {}", task.start))?;
    let mut out = Vec::with_capacity(quota);
    let mut examined = task.scan_len;
    let mut stopped = false;
    let mut full = false;
    let walker = HeaderWalker::new(scratch.as_slice());
    'types: for &kind in ctx.types {
        walker.for_each(scratch.as_slice(), kind.header(), |rel| {
            if ctx.stop.check() {
                examined = (rel as u64).min(task.scan_len);
                stopped = true;
                return false;
            }
            let Some(rel) = candidate_start(kind, rel) else {
                return true;
            };
            if rel as u64 >= task.scan_len || !plausible_header(kind, scratch.as_slice(), rel) {
                return true;
            }
            let offset = task.start + rel as u64;
            if !aligned(offset, ctx.opts.align, ctx.volumes) {
                return true;
            }
            if out.len() >= quota {
                full = true;
                return false;
            }
            out.push(Candidate {
                offset,
                extent_end: task.extent_end,
                extent_id: task.extent_id,
                kind,
            });
            true
        });
        if stopped || full {
            break 'types;
        }
    }
    progress.done.fetch_add(examined, Ordering::Relaxed);
    Ok(out)
}

/// Cheap pre-filter applied before the full parser.
fn plausible_header(kind: FileType, buf: &[u8], rel: usize) -> bool {
    match kind {
        FileType::Jpeg => buf
            .get(rel + 3)
            .is_some_and(|&m| (0xC0..=0xFE).contains(&m) && m != 0xD8 && m != 0xD9),
        FileType::Pdf => {
            let Some(v) = buf.get(rel + 5..rel + 8) else {
                return false;
            };
            matches!(v, [a, b, c] if a.is_ascii_digit() && *b == b'.' && c.is_ascii_digit())
        }
        FileType::Png => true,
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip => {
            crate::signatures::zip_plausible_header(kind, buf, rel)
        }
        FileType::Sqlite => crate::signatures::sqlite::plausible_header(buf, rel),
        FileType::Mp4 => crate::signatures::mp4::plausible_header(buf, rel),
        FileType::Rar => crate::signatures::rar::plausible_header(buf, rel),
        // D-410: user-defined signatures are found by their own pass.
        FileType::Custom => false,
    }
}

/// D-142: where a candidate starts, given where its header needle matched.
/// MP4's `ftyp` magic sits four bytes into the file; a match too close to the
/// buffer start belongs to the previous chunk, whose overlap scans it.
fn candidate_start(kind: FileType, needle_at: usize) -> Option<usize> {
    needle_at.checked_sub(kind.header_offset())
}

/// The volume containing `offset`, used for alignment and metadata.
pub(super) fn volume_at(volumes: &[FsInfo], offset: u64) -> Option<&FsInfo> {
    volumes
        .iter()
        .find(|v| offset >= v.offset && offset < v.offset.saturating_add(v.length))
}

pub(super) fn aligned(offset: u64, align: AlignMode, volumes: &[FsInfo]) -> bool {
    match align {
        AlignMode::None => true,
        AlignMode::Sector => offset.is_multiple_of(512),
        AlignMode::Auto => match volume_at(volumes, offset) {
            Some(fs) => is_cluster_boundary(offset, fs),
            None => offset.is_multiple_of(512),
        },
        AlignMode::Cluster => {
            volume_at(volumes, offset).is_some_and(|fs| is_cluster_boundary(offset, fs))
        }
    }
}
