//! Carving one candidate: buffer growth, analysis, validation and the final
//! carved-data record.

use super::*;

/// Carve the candidates in order. `take` gets the outcomes of each batch and
/// the offset of the first candidate after it.
pub(super) fn carve_candidates(
    run: &CarveRun<'_>,
    records: &mut HeldCharge,
    warnings: &mut Vec<Warning>,
    mut take: impl FnMut(Vec<CarveOutcome>, Option<u64>),
) -> Result<()> {
    let CarveRun {
        input,
        opts,
        candidates,
        pool,
        stop,
        budget,
        ..
    } = *run;
    let source = input.source;
    let carve_progress = Arc::new(Progress::new(candidates.len() as u64));
    crate::ui::info(format_args!("carving {} candidate(s)", candidates.len()));
    let carve_phase = track_progress(&carve_progress, "Carving", crate::ui::Unit::Items, None);
    // Batching is only a scheduling aid now: the budget itself bounds
    // concurrent buffers. A fixed multiple of the thread count keeps result
    // order deterministic (`par_iter().collect()` preserves input order).
    let batch_size = run.thread_count.max(1).saturating_mul(4);
    let mut tally = KeptTally::default();
    // Results may pin at most half the pool, so the carve buffers of the
    // candidates still to come keep room to work.
    let records_cap = budget.limit() / 2;
    // The regions whose files are left out, under `--on-read-error skip`.
    let unreadable = input.skip_unreadable.then_some(input.unreadable_regions);
    // D-801: entries of one ZIP archive are not walked again one by one.
    let mut runs = ZipRuns::follow((source, candidates), (opts, unreadable), pool, stop, budget)?;
    let mut rest = candidates;
    while !rest.is_empty() && !stop.check() {
        let batch = runs.batch(rest, batch_size);
        rest = rest.get(batch.len..).unwrap_or(&[]);
        let carve = &batch.carve;
        let carved = carve_batch(source, carve, opts, budget, pool, &carve_progress, stop)?;
        carve_progress
            .done
            .fetch_add(batch.settled() as u64, Ordering::Relaxed);
        let batch_out = runs.finish(batch, carved);
        // D-309: the results stay until the scan ends, so they are charged
        // for the rest of it. When they no longer fit, the candidates left
        // are not carved and the run says so.
        let mut outcomes = Vec::new();
        let kept = keep_carve_batch(batch_out, (records, records_cap), &mut outcomes, &mut tally)?;
        take(outcomes, rest.first().map(|next| next.offset));
        if !kept {
            warnings.push(carve_results_limit_warning(&tally, rest.len()));
            break;
        }
    }
    drop(carve_phase);
    Ok(())
}

/// D-746 (review N26): what the carve stage kept, for its `CANDIDATE_LIMIT`
/// message.
#[derive(Debug, Default)]
pub(super) struct KeptTally {
    /// Candidates whose outcomes were kept, carved or not.
    pub(super) examined: usize,
    /// Kept outcomes that are carved files.
    pub(super) carved: usize,
    /// Files carved in the batch that did not fit and were let go.
    pub(super) discarded: usize,
}

/// D-309, D-746: charge one batch of carve outcomes to the kept records and
/// keep it, or, when it does not fit, let its carved files go and keep its
/// other outcomes (rejections, contained panics, limits), which are small,
/// so the statistics and warnings still count them. `false` means the batch
/// did not fit and the stage stops.
pub(super) fn keep_carve_batch(
    mut batch_out: Vec<CarveOutcome>,
    (records, records_cap): (&mut HeldCharge, u64),
    outcomes: &mut Vec<CarveOutcome>,
    tally: &mut KeptTally,
) -> Result<bool> {
    let bytes = outcomes_bytes(&batch_out);
    if records.held().saturating_add(bytes) <= records_cap
        && records.try_grow(bytes, "keeping carve results")?
    {
        tally.examined = tally.examined.saturating_add(batch_out.len());
        tally.carved = tally.carved.saturating_add(carved_count(&batch_out));
        outcomes.append(&mut batch_out);
        return Ok(true);
    }
    tally.discarded = carved_count(&batch_out);
    batch_out.retain(|outcome| !matches!(outcome, CarveOutcome::Carved(_)));
    if records.try_grow(outcomes_bytes(&batch_out), "keeping carve results")? {
        outcomes.append(&mut batch_out);
    }
    Ok(false)
}

fn carved_count(batch: &[CarveOutcome]) -> usize {
    batch
        .iter()
        .filter(|outcome| matches!(outcome, CarveOutcome::Carved(_)))
        .count()
}

fn outcomes_bytes(batch: &[CarveOutcome]) -> u64 {
    batch.iter().fold(0u64, |sum, outcome| {
        sum.saturating_add(outcome_bytes(outcome))
    })
}

/// D-746 (review N26): the carve stage stopped because its results filled
/// the share of `--max-memory` they may hold.
pub(super) fn carve_results_limit_warning(tally: &KeptTally, not_carved: usize) -> Warning {
    Warning::new(
        "CANDIDATE_LIMIT",
        format!(
            "--max-memory holds the results of {} carved file(s); {} file(s) carved after them \
             were discarded and {not_carved} candidate(s) were not carved (raise --max-memory \
             to keep them)",
            tally.carved, tally.discarded
        ),
    )
}

/// D-309: what one carve outcome keeps on the heap until the write stage.
fn outcome_bytes(outcome: &CarveOutcome) -> u64 {
    let own = std::mem::size_of::<CarveOutcome>() as u64;
    let extra = match outcome {
        CarveOutcome::Carved(data) => {
            std::mem::size_of::<CarvedData>() as u64 + record_heap_bytes(data)
        }
        CarveOutcome::InternalError { message, .. }
        | CarveOutcome::Rejected(message)
        | CarveOutcome::TooLargeTruncated {
            note: Some(message),
            ..
        } => message.capacity() as u64,
        _ => 0,
    };
    own.saturating_add(extra)
}

/// D-309: what the kept records hold from the filter to the write stage.
///
/// D-626 (review R20): the list's own allocation is counted by its capacity,
/// not its length: a list that grew by doubling holds up to twice the
/// records it has. `capacity` is the capacity of the `Vec` behind `kept`.
pub(super) fn kept_record_bytes(kept: &[CarvedData], capacity: usize) -> u64 {
    let own =
        (capacity.max(kept.len()) as u64).saturating_mul(std::mem::size_of::<CarvedData>() as u64);
    kept.iter()
        .fold(own, |sum, data| sum.saturating_add(record_heap_bytes(data)))
}

/// D-309: heap bytes behind one [`CarvedData`] record.
pub(super) fn record_heap_bytes(data: &CarvedData) -> u64 {
    fn strings(list: &[String], capacity: usize) -> u64 {
        let own = (capacity * std::mem::size_of::<String>()) as u64;
        list.iter()
            .fold(own, |sum, text| sum.saturating_add(text.capacity() as u64))
    }
    fn checks(list: &[ValidationCheck], capacity: usize) -> u64 {
        let own = (capacity * std::mem::size_of::<ValidationCheck>()) as u64;
        list.iter().fold(own, |sum, check| {
            sum.saturating_add((check.name.capacity() + check.note.capacity()) as u64)
        })
    }
    let fragments =
        |list: &Vec<Fragment>| (list.capacity() * std::mem::size_of::<Fragment>()) as u64;
    let payload = match &data.payload {
        PayloadSpec::Join { fragments: list } => fragments(list),
        PayloadSpec::Range { .. } => 0,
    };
    let joins = data.join_alternatives.as_ref().map_or(0, |list| {
        let own = (list.capacity() * std::mem::size_of::<JoinAlternative>()) as u64;
        list.iter().fold(own, |sum, alt| {
            sum.saturating_add(alt.sha256.capacity() as u64)
        })
    });
    let join = data
        .join
        .as_ref()
        .map_or(0, |join| join.method.capacity() as u64);
    // D-626 (review R20): a custom-signature carve also holds its
    // definition's name and extension.
    let custom = data.custom.as_ref().map_or(0, |custom| {
        (custom.name.capacity() + custom.extension.capacity()) as u64
    });
    [
        strings(&data.analysis.notes, data.analysis.notes.capacity()),
        checks(
            &data.analysis.integrity_checks,
            data.analysis.integrity_checks.capacity(),
        ),
        data.sha256.capacity() as u64,
        data.sha256_original
            .as_ref()
            .map_or(0, |s| s.capacity() as u64),
        data.repair_suffix.capacity() as u64,
        strings(&data.validation_notes, data.validation_notes.capacity()),
        checks(&data.validation_checks, data.validation_checks.capacity()),
        fragments(&data.fragments),
        payload,
        joins,
        join,
        custom,
    ]
    .iter()
    .fold(0u64, |sum, part| sum.saturating_add(*part))
}

fn carve_batch(
    source: &dyn ImageSource,
    batch: &[&Candidate],
    opts: &ScanOptions,
    budget: &MemoryBudget,
    pool: &rayon::ThreadPool,
    progress: &Progress,
    stop: &Stop,
) -> Result<Vec<CarveOutcome>> {
    pool.install(|| {
        batch
            .par_iter()
            .map_init(Vec::<u8>::new, |scratch, cand| {
                if stop.check() {
                    return Ok(CarveOutcome::TimeLimit);
                }
                test_failure_probe(cand.offset)?;
                let out = match catch_unwind(AssertUnwindSafe(|| {
                    carve_one(source, cand, opts, budget, stop, scratch)
                })) {
                    Ok(result) => result?,
                    Err(payload) => CarveOutcome::InternalError {
                        offset: cand.offset,
                        kind: cand.kind,
                        message: panic_message(payload.as_ref()),
                    },
                };
                progress.done.fetch_add(1, Ordering::Relaxed);
                Ok(out)
            })
            .collect()
    })
}

pub(super) fn work_limit_outcome(cand: &Candidate, examined: u64, limit: u64) -> CarveOutcome {
    CarveOutcome::WorkLimit {
        offset: cand.offset,
        kind: cand.kind,
        examined,
        limit,
    }
}

fn prepare_analysis(
    cand: &Candidate,
    prefix: &[u8],
    analysis: &mut Analysis,
    opts: &ScanOptions,
) -> Result<u64, CarveOutcome> {
    if analysis.end == 0 || analysis.end > prefix.len() {
        return Err(CarveOutcome::Rejected("invalid carved length".into()));
    }
    let mut tail_trimmed_bytes = 0;
    if !analysis.complete {
        let Some(carved) = prefix.get(..analysis.end) else {
            return Err(CarveOutcome::Rejected("invalid carved length".into()));
        };
        let (trimmed, notes) = trim_incomplete_tail(carved);
        if trimmed < analysis.end {
            tail_trimmed_bytes = (analysis.end - trimmed) as u64;
            analysis.notes.extend(notes);
            analysis.end = trimmed;
        }
    }
    let end = analysis.end;
    if !analysis.complete && (end as u64) > opts.max_truncated_size {
        return Err(CarveOutcome::TooLargeTruncated {
            offset: cand.offset,
            kind: cand.kind,
            size: end as u64,
            note: None,
        });
    }
    if analysis.score < opts.min_score {
        // §9 Q13: with repair enabled, judge the candidate again after a
        // validated repair (the default; --no-repair-rescore keeps the legacy
        // gate). If the repair does not validate, finalize_analyzed_candidate
        // re-applies this same score.
        if !opts.repair || !opts.score_repaired || analysis.complete {
            return Err(CarveOutcome::LowScore {
                offset: cand.offset,
                kind: cand.kind,
                score: analysis.score,
            });
        }
    }
    if opts.complete_only && !analysis.complete {
        return Err(CarveOutcome::NotComplete);
    }
    Ok(tail_trimmed_bytes)
}

/// Inputs to the final carved-data assembly, grouped for H-22 without
/// changing validation labels, notes or output lengths.
struct CarveFinalize<'a> {
    cand: &'a Candidate,
    analysis: Analysis,
    detail: ValidationDetail,
    repair: RepairState,
    prefix: &'a [u8],
    end: usize,
    output_len: u64,
    tail_trimmed_bytes: u64,
    opts: &'a ScanOptions,
    /// D-741: the validator limits the repair was built under.
    limits: ValidationLimits,
}

fn finalize_carved(ctx: CarveFinalize<'_>) -> Result<CarvedData, CarveOutcome> {
    let CarveFinalize {
        cand,
        mut analysis,
        detail,
        repair,
        prefix,
        end,
        output_len,
        tail_trimmed_bytes,
        opts,
        limits,
    } = ctx;
    let Some(prefix) = prefix.get(..end) else {
        return Err(CarveOutcome::Rejected("invalid carved length".into()));
    };
    let ValidationDetail {
        validation,
        notes: mut validation_notes,
        checks: detail_checks,
        validated_bytes,
    } = detail;
    // `carved_size` describes bytes read; a crop repair emits fewer bytes than
    // the carved prefix, so it must not claim more checked bytes than it wrote.
    let checked_len = repair
        .replacement
        .as_ref()
        .map_or(end as u64, |v: &Vec<u8>| v.len() as u64);
    let validated_bytes = validated_bytes.min(checked_len);
    let status = analysis.status(repair.repaired);
    let validity = Validity::from_checks(validation, status, &detail_checks);
    let mut validation_checks =
        base_validity_checks(cand.kind, validation, status, &validation_notes);
    validation_checks.extend(detail_checks);
    if repair.attempted {
        let (ok, note) = if repair.repaired {
            (
                Some(true),
                repair
                    .note
                    .unwrap_or_else(|| "repair revalidated".to_string()),
            )
        } else {
            (
                Some(false),
                repair
                    .reason
                    .unwrap_or_else(|| "repair attempted, not validated".to_string()),
            )
        };
        validation_checks.push(ValidationCheck::new("repair", ok, note));
    }
    if analysis.complete && validation == Validation::Partial {
        if opts.validate == ValidationMode::Decode {
            analysis.score = analysis.score.saturating_sub(20);
        }
        analysis.notes.append(&mut validation_notes);
        if analysis.score < opts.min_score {
            return Err(CarveOutcome::LowScore {
                offset: cand.offset,
                kind: cand.kind,
                score: analysis.score,
            });
        }
    }
    let sha256 = match repair.sha256_output.clone() {
        Some(digest) => digest,
        None => sha256_hex_with_suffix(prefix, &repair.suffix),
    };
    let replacement_len = repair.replacement.as_ref().map(|v| v.len() as u64);
    let output_len = replacement_len.unwrap_or(output_len);
    Ok(CarvedData {
        candidate: cand.clone(),
        tail_trimmed_bytes,
        payload: PayloadSpec::Range {
            offset: cand.offset,
            len: end as u64,
        },
        output_len,
        analysis,
        sha256,
        sha256_original: repair.sha256_original,
        repaired: repair.repaired,
        repair_suffix: repair.suffix,
        crop_repair: repair.replacement.as_deref().map(|rebuilt| CropRepair {
            limits,
            kept: if cand.kind.is_zip_container() {
                crate::signatures::zip::repaired_prefix(rebuilt)
            } else {
                None
            },
        }),
        recovered_rows: repair.recovered_rows,
        total_rows: repair.total_rows,
        validation,
        validity,
        validation_notes,
        validated_bytes,
        validation_checks,
        fragments: Vec::new(),
        checks: None,
        confidence: None,
        alternatives: None,
        join: None,
        join_alternatives: None,
        custom: None,
    })
}

const CARVE_SCRATCH_RETAIN: usize = 1024 * 1024;

fn cap_carve_scratch(scratch: &mut Vec<u8>) {
    if scratch.capacity() > CARVE_SCRATCH_RETAIN {
        *scratch = Vec::new();
    } else {
        scratch.clear();
    }
}

/// H-48: the first window by kind. The benchmark and corpus histogram puts
/// 134 of 149 carved PNGs at or below 16 KiB (median 1.7 KiB); JPEG and PDF
/// keep the historical 64 KiB, which the measured 128/256 KiB JPEG windows
/// only step past with a delta read.
fn initial_carve_len(kind: FileType, hard_limit: u64) -> u64 {
    let preferred = match kind {
        FileType::Png => 16 * 1024,
        FileType::Jpeg
        | FileType::Pdf
        | FileType::Docx
        | FileType::Xlsx
        | FileType::Sqlite
        | FileType::Pptx
        | FileType::Mp4
        | FileType::Zip
        | FileType::Rar
        | FileType::Custom => 64 * 1024,
    };
    hard_limit.min(preferred)
}

/// H-53: immutable inputs for one carve-buffer growth step. Grouped to keep
/// the helper below the A-10 argument limit without an `allow`.
struct CarveGrowth<'a, 'b> {
    hard_limit: u64,
    /// D-818: take the room for `hard_limit` once instead of growing by moves.
    one_room: bool,
    budget: &'a MemoryBudget,
    cand: &'b Candidate,
    stop: &'b Stop,
}

/// D-818: whether the allocator copies a large block to make it larger. glibc
/// moves its pages; mimalloc, the allocator of the static Linux builds (see
/// `main.rs`), copies them.
const GROWTH_COPIES: bool = cfg!(target_env = "musl");

/// D-818: a carve buffer past this size takes the room for the longest file at
/// once, where growing would copy it.
const CARVE_ROOM_FROM: u64 = 16 * 1024 * 1024;

/// D-818: take the room up to `most` bytes before a buffer grows to `next`.
///
/// An allocator that copies holds the old and the new block together, and the
/// budget counts only one. With the room taken beforehand nothing moves. Pages
/// that nothing was written to take no memory, so the budget still counts what
/// the buffer holds. They do take address space, so builds that need no room
/// do without. If the room is refused, the buffer grows step by step.
fn take_carve_room(scratch: &mut Vec<u8>, next: u64, most: u64) {
    if next <= CARVE_ROOM_FROM || scratch.capacity() as u64 >= next {
        return;
    }
    let more = most.saturating_sub(scratch.len() as u64);
    if let Ok(more) = usize::try_from(more) {
        // A refusal leaves the vector as it was.
        let _ = scratch.try_reserve_exact(more);
    }
}

fn grow_carve_buffer<'a>(
    scratch: &mut Vec<u8>,
    guard: &mut BudgetGuard<'a>,
    buf_len: &mut u64,
    read_from: &mut u64,
    growth: CarveGrowth<'a, '_>,
) -> Result<Option<CarveOutcome>> {
    let CarveGrowth {
        hard_limit,
        one_room,
        budget,
        cand,
        stop,
    } = growth;
    if *buf_len >= hard_limit {
        return Ok(Some(CarveOutcome::Rejected(
            "parser requested more data at the carve limit".into(),
        )));
    }
    let next = buf_len.saturating_mul(2).min(hard_limit);
    if next <= *buf_len {
        return Ok(Some(CarveOutcome::Rejected(
            "carve buffer cannot grow".into(),
        )));
    }
    if next > budget.limit() {
        return Ok(Some(CarveOutcome::SkippedBudget {
            offset: cand.offset,
            kind: cand.kind,
            needed: next,
        }));
    }
    // H-48: first try to reserve only the additional bytes and keep the
    // already-read prefix. This is a non-blocking probe; on contention fall
    // back to dropping the buffer and its permit before the blocking reserve,
    // so a waiter never holds a permit (ADR-H15/R2-02).
    let delta = next - *buf_len;
    if !scratch.is_empty() && budget.try_reserve(delta, "growing a carve buffer")? {
        guard.absorb(delta);
        if one_room {
            take_carve_room(scratch, next, hard_limit.min(budget.limit()));
        }
        scratch.resize(next as usize, 0);
        *buf_len = next;
        return Ok(None);
    }
    *scratch = Vec::new();
    guard.release();
    *read_from = 0;
    // A reserve failure here is an authoritative --max-memory error and is
    // propagated to the caller exactly as before the refactor. L4 (review)
    // observed that, after the `next > budget.limit()` pre-check above, the
    // remaining failure paths are unreachable unless the u64 accounting
    // addition overflows (which requires an absurd --max-memory). Do not map
    // that error to a skip: it is still a real, reportable budget failure.
    // H-53: the wait honours `Stop`; the old buffer and its permit are already
    // gone, so the waiter holds nothing while it sleeps.
    *guard = match BudgetGuard::reserve_interruptible(budget, next, "growing a carve buffer", stop)
    {
        Ok(guard) => guard,
        Err(BudgetWaitError::Interrupted) => return Ok(Some(CarveOutcome::TimeLimit)),
        Err(error) => return Err(error.into()),
    };
    if one_room {
        take_carve_room(scratch, next, hard_limit.min(budget.limit()));
    }
    scratch.resize(next as usize, 0);
    *buf_len = next;
    Ok(None)
}

/// Inputs to the repair/validate/finalize stage after a candidate has been
/// fully analyzed. Kept separate so `carve_one_with_scratch` stays within the
/// A-10 line limit without changing the order of work accounting or probes.
struct AnalyzedCandidateCtx<'a, 'b> {
    cand: &'a Candidate,
    analysis: Analysis,
    prefix: &'a [u8],
    tail_trimmed_bytes: u64,
    opts: &'a ScanOptions,
    limits: ValidationLimits,
    budget: &'b MemoryBudget,
    stop: &'a Stop,
    work: &'a mut WorkCounter,
    work_limit: u64,
}

fn finalize_analyzed_candidate<'a, 'b>(
    ctx: AnalyzedCandidateCtx<'a, 'b>,
    carve_guard: &mut BudgetGuard<'b>,
) -> Result<CarveOutcome> {
    let AnalyzedCandidateCtx {
        cand,
        mut analysis,
        prefix,
        tail_trimmed_bytes,
        opts,
        limits,
        budget,
        stop,
        work,
        work_limit,
    } = ctx;
    let end = analysis.end;
    // Validator scratch is bounded by its own flag and, for this scan, can
    // never raise the shared working-memory ceiling.
    let repair_attempted = opts.repair && !analysis.complete;
    let mut repair = match attempt_repair(RepairAttempt {
        cand,
        analysis: &mut analysis,
        prefix,
        end,
        opts,
        limits,
        budget,
        carve_guard,
        stop,
        work: &mut *work,
        work_limit,
        attempted: repair_attempted,
    }) {
        Ok(state) => state,
        Err(outcome) => return Ok(outcome),
    };

    // §9 Q13: the default path defers the first score gate; apply it here to
    // the validated repair, or to the original score when no repair passed.
    if opts.repair && opts.score_repaired {
        let score = if repair.repaired {
            repair.post_repair_score.unwrap_or(analysis.score)
        } else {
            analysis.score
        };
        if score < opts.min_score {
            return Ok(CarveOutcome::LowScore {
                offset: cand.offset,
                kind: cand.kind,
                score,
            });
        }
    }

    let output_len = repair.replacement.as_ref().map_or_else(
        || (end as u64).saturating_add(repair.suffix.len() as u64),
        |bytes| bytes.len() as u64,
    );
    if output_len < opts.size_floor(analysis.complete) {
        return Ok(CarveOutcome::TooSmall(output_len));
    }

    let validate_bytes = if repair.detail.is_none()
        && opts.validate == ValidationMode::Decode
        && analysis.complete
    {
        end as u64
    } else {
        0
    };
    test_panic_probe(cand.offset, "validate");
    if validate_bytes > 0 && !work.add(validate_bytes) {
        return Ok(work_limit_outcome(
            cand,
            work.used().saturating_add(validate_bytes),
            work_limit,
        ));
    }
    let detail = match validation_detail_for(
        DetailInputs {
            cand,
            analysis: &analysis,
            prefix,
            end,
            opts,
            limits,
            work_limit,
        },
        &mut repair,
        work,
    ) {
        Ok(detail) => detail,
        Err(outcome) => return Ok(outcome),
    };
    match finalize_carved(CarveFinalize {
        cand,
        analysis,
        detail,
        repair,
        prefix,
        end,
        output_len,
        tail_trimmed_bytes,
        opts,
        limits,
    }) {
        Ok(data) => Ok(CarveOutcome::Carved(Box::new(data))),
        Err(outcome) => Ok(outcome),
    }
}

fn carve_one(
    source: &dyn ImageSource,
    cand: &Candidate,
    opts: &ScanOptions,
    budget: &MemoryBudget,
    stop: &Stop,
    scratch: &mut Vec<u8>,
) -> Result<CarveOutcome> {
    let result = carve_one_with_scratch(source, cand, opts, budget, stop, scratch);
    cap_carve_scratch(scratch);
    result
}

/// H-53: reserve the first carve window or return the caller's outcome. Kept
/// separate so `carve_one_with_scratch` stays below the A-10 line limit.
fn reserve_carve_buffer<'a>(
    budget: &'a MemoryBudget,
    bytes: u64,
    cand: &Candidate,
    stop: &Stop,
) -> std::result::Result<BudgetGuard<'a>, CarveOutcome> {
    match BudgetGuard::reserve_interruptible(budget, bytes, "allocating a carve buffer", stop) {
        Ok(guard) => Ok(guard),
        Err(BudgetWaitError::Interrupted) => Err(CarveOutcome::TimeLimit),
        Err(BudgetWaitError::TooLarge(_)) => Err(CarveOutcome::SkippedBudget {
            offset: cand.offset,
            kind: cand.kind,
            needed: bytes,
        }),
        Err(error) => Err(CarveOutcome::Rejected(error.to_string())),
    }
}

fn carve_one_with_scratch(
    source: &dyn ImageSource,
    cand: &Candidate,
    opts: &ScanOptions,
    budget: &MemoryBudget,
    stop: &Stop,
    scratch: &mut Vec<u8>,
) -> Result<CarveOutcome> {
    if stop.check() {
        return Ok(CarveOutcome::TimeLimit);
    }
    let available = cand.extent_end.saturating_sub(cand.offset);
    let hard_limit = available.min(opts.max_size);
    if hard_limit < 16 {
        return Ok(CarveOutcome::Rejected(
            "file candidate too close to extent end".into(),
        ));
    }
    let initial_len = initial_carve_len(cand.kind, hard_limit);
    let mut guard = match reserve_carve_buffer(budget, initial_len, cand, stop) {
        Ok(guard) => guard,
        Err(outcome) => return Ok(outcome),
    };
    scratch.clear();
    scratch.resize(initial_len as usize, 0);
    let mut buf_len = initial_len;
    let mut read_from = 0u64;
    let work_limit = effective_max_work(opts);
    let mut work = WorkCounter::new(work_limit);
    // H-25: structural truncation detection may inflate a bounded IDAT/Flate
    // prefix, so it shares the same decode budget as deep validation.
    let limits = ValidationLimits::new(opts.max_validator_memory.min(budget.limit()));

    loop {
        if stop.check() {
            return Ok(CarveOutcome::TimeLimit);
        }
        // H-48: a growth that kept its permit reads only the new suffix;
        // the fallback path resets `read_from` after dropping the prefix.
        let read_len = buf_len as usize;
        if read_from < buf_len {
            let start = read_from as usize;
            let Some(dst) = scratch.get_mut(start..read_len) else {
                return Ok(CarveOutcome::Rejected("invalid carve buffer length".into()));
            };
            if let Err(e) = read_exact_at(source, dst, cand.offset + start as u64) {
                return Ok(CarveOutcome::Rejected(format!("read error: {e}")));
            }
            read_from = buf_len;
        }
        let at_limit = buf_len >= hard_limit;
        if !work.add(read_len as u64) {
            return Ok(work_limit_outcome(
                cand,
                work.used().saturating_add(read_len as u64),
                work_limit,
            ));
        }
        test_panic_probe(cand.offset, "analyze");
        let meter = work.meter();
        let need = match scratch.get(..read_len) {
            Some(read_prefix) => analyze_with_limits_meter(
                cand.kind,
                read_prefix,
                at_limit,
                opts.pdf_eof,
                limits,
                Some(&meter),
            ),
            None => {
                return Ok(CarveOutcome::Rejected("invalid carve buffer length".into()));
            }
        };
        work.absorb(&meter);
        match need {
            Need::Analyzed(mut analysis) => {
                let Some(read_prefix) = scratch.get(..read_len) else {
                    return Ok(CarveOutcome::Rejected("invalid carve buffer length".into()));
                };
                let tail_trimmed_bytes =
                    match prepare_analysis(cand, read_prefix, &mut analysis, opts) {
                        Ok(trimmed) => trimmed,
                        Err(outcome) => return Ok(outcome),
                    };
                return finalize_analyzed_candidate(
                    AnalyzedCandidateCtx {
                        cand,
                        analysis,
                        prefix: read_prefix,
                        tail_trimmed_bytes,
                        opts,
                        limits,
                        budget,
                        stop,
                        work: &mut work,
                        work_limit,
                    },
                    &mut guard,
                );
            }
            Need::More => {
                if let Some(outcome) = grow_carve_buffer(
                    scratch,
                    &mut guard,
                    &mut buf_len,
                    &mut read_from,
                    CarveGrowth {
                        hard_limit,
                        one_room: GROWTH_COPIES,
                        budget,
                        cand,
                        stop,
                    },
                )? {
                    return Ok(outcome);
                }
            }
            Need::Reject(reason) => return Ok(CarveOutcome::Rejected(reason)),
            Need::WorkLimit => {
                return Ok(work_limit_outcome(cand, work.used(), work_limit));
            }
        }
    }
}

fn trim_zero_tail(data: &[u8]) -> usize {
    let mut end = data.len();
    while end > 0 && data.get(end - 1) == Some(&0) {
        end -= 1;
    }
    // Keep a short floor so an all-zero candidate does not become empty.
    end.max(16.min(data.len()))
}

/// H-25: trim one repeated byte from the end of an incomplete candidate.
/// Zero trimming keeps its historical behaviour. A long `0xFF` run (a fill
/// pattern, never entropy-coded data because a literal FF is stuffed as FF 00)
/// is trimmed only at the very end, never before a marker or inside entropy
/// data. The zero trim runs first so trailing zero padding cannot hide an
/// adjacent FF run; a short stuffed FF 00 is left alone.
const MIN_FF_TAIL_RUN: usize = 512;

fn trailing_ff_run(data: &[u8], end: usize) -> usize {
    let mut start = end;
    while start > 0 && data.get(start - 1) == Some(&0xFF) {
        start -= 1;
    }
    end - start
}

fn trim_incomplete_tail(data: &[u8]) -> (usize, Vec<String>) {
    let mut notes = Vec::new();
    let zero_end = trim_zero_tail(data);
    if zero_end < data.len() {
        notes.push(format!(
            "trimmed {} trailing zero byte(s)",
            data.len() - zero_end
        ));
    }
    let mut end = zero_end;
    let run = trailing_ff_run(data, end);
    if run >= MIN_FF_TAIL_RUN {
        let floor = 16.min(data.len());
        let trimmed_end = end.saturating_sub(run).max(floor);
        if trimmed_end < end {
            notes.push(format!(
                "trimmed {} trailing 0xFF byte(s)",
                end - trimmed_end
            ));
            end = trimmed_end;
        }
    }
    (end, notes)
}

/// D-818: how a carve buffer grows.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "tests/carve_room.rs"]
mod room_tests;
