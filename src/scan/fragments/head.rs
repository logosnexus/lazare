//! B-06 head validation and one join attempt (`try_fragment_join`).

use super::*;

/// Deep-validation result for a candidate before it is used as a B-06 head.
///
/// H-29 makes the work-unit budget authoritative, so head selection is a
/// counted work item like a join attempt. The probe never changes the normal
/// carve output; it only decides whether the contiguous bytes already decode.
#[derive(Debug)]
pub(in crate::scan) struct HeadProbe {
    pub(in crate::scan) deep_valid: bool,
    pub(in crate::scan) skipped_budget: Option<(u64, u64)>,
    pub(in crate::scan) work_limit: Option<WorkLimit>,
}

fn head_probe_miss() -> HeadProbe {
    HeadProbe {
        deep_valid: false,
        skipped_budget: None,
        work_limit: None,
    }
}

fn head_probe_skipped_budget(offset: u64, needed: u64) -> HeadProbe {
    HeadProbe {
        deep_valid: false,
        skipped_budget: Some((offset, needed)),
        work_limit: None,
    }
}

fn head_probe_work_limit(cand: &Candidate, examined: u64, limit: u64) -> HeadProbe {
    HeadProbe {
        deep_valid: false,
        skipped_budget: None,
        work_limit: Some((cand.offset, cand.kind, examined, limit)),
    }
}

fn head_quality_ok(analysis: &Analysis, bytes_len: usize, opts: &ScanOptions) -> bool {
    analysis.end != 0
        && analysis.end <= bytes_len
        && analysis.complete
        && analysis.score >= opts.min_score
        && (analysis.end as u64) >= opts.size_floor(true)
}

/// H-30: a PNG head split inside a chunk fails deep validation but still has a
/// strong candidate oracle. Read up to `PNG_ORACLE_HEAD_CAP` bytes of the head
/// again (D-204: this is a fresh read, not bytes already in memory); a
/// matching gap marks this head as requiring a join attempt instead of being
/// discarded as an ordinary truncated carve.
///
/// D-314: `head` is the one buffer the classification charged, of `cap`
/// bytes ([`png_oracle_cap`]); each probe reuses it.
pub(super) fn png_head_needs_crc_join(
    source: &dyn ImageSource,
    cand: &Candidate,
    opts: &ScanOptions,
    (head, cap): (&mut Vec<u8>, u64),
) -> bool {
    if !opts.fragment_recovery
        || cand.kind != FileType::Png
        || opts.validate != ValidationMode::Decode
    {
        return false;
    }
    let available = cand.extent_end.saturating_sub(cand.offset);
    // D-217 (Low 13): a head in fewer than 16 bytes of its extent cannot hold
    // a PNG signature and IHDR; do not read past the extent to look.
    if available < 16 {
        return false;
    }
    let span = available.min(opts.max_size).clamp(16, cap.max(16));
    let Ok(len) = usize::try_from(span) else {
        return false;
    };
    if len > head.capacity() {
        return false;
    }
    head.clear();
    head.resize(len, 0u8);
    if read_exact_at(source, head, cand.offset).is_err() {
        return false;
    }
    matches!(
        png_first_crc_gap(head, len),
        Some(PngCrcGap::Broken { .. }) | Some(PngCrcGap::Boundary { .. })
    )
}

/// Successful B-06 head analysis: quality gate, cache lookup and deep
/// validation. Grouped to keep `deep_validate_head` below the A-10 limit.
struct HeadValidationCtx<'a, 'b> {
    cand: &'a Candidate,
    opts: &'a ScanOptions,
    budget: &'b MemoryBudget,
    work: &'a mut WorkCounter,
    work_limit: u64,
    validated_heads: &'a mut HashMap<(FileType, String), bool>,
    known_hash: Option<&'a str>,
    bytes: &'a [u8],
    analysis: &'a Analysis,
}

fn finish_head_validation(ctx: HeadValidationCtx<'_, '_>) -> Result<HeadProbe> {
    let HeadValidationCtx {
        cand,
        opts,
        budget,
        work,
        work_limit,
        validated_heads,
        known_hash,
        bytes,
        analysis,
    } = ctx;
    if !head_quality_ok(analysis, bytes.len(), opts) {
        return Ok(head_probe_miss());
    }
    let Some(carved) = bytes.get(..analysis.end) else {
        return Ok(head_probe_miss());
    };
    let validated = analysis.end as u64;
    let digest = known_hash.map_or_else(|| sha256_hex(carved), str::to_string);
    if let Some(&deep_valid) = validated_heads.get(&(cand.kind, digest.clone())) {
        return Ok(HeadProbe {
            deep_valid,
            skipped_budget: None,
            work_limit: None,
        });
    }
    if !work.add(validated) {
        return Ok(head_probe_work_limit(
            cand,
            work.used().saturating_add(validated),
            work_limit,
        ));
    }
    let limits = ValidationLimits::new(opts.max_validator_memory.min(budget.limit()));
    test_panic_probe(cand.offset, "bgc_head_validate");
    let meter = work.meter();
    let detail = validate_deep_detail_meter(cand.kind, carved, analysis, limits, Some(&meter));
    work.absorb(&meter);
    let Ok(detail) = detail else {
        return Ok(head_probe_work_limit(cand, work.used(), work_limit));
    };
    let deep_valid = carve_is_valid(cand.kind, detail.validation, analysis);
    validated_heads.insert((cand.kind, digest), deep_valid);
    Ok(HeadProbe {
        deep_valid,
        skipped_budget: None,
        work_limit: None,
    })
}

/// How [`grow_head_buffer`] grew a fragment head buffer.
enum Grown {
    /// The bytes read so far are still at the front of the buffer.
    Kept,
    /// The buffer is new and has to be read again from the head.
    Fresh,
    Interrupted,
    TooLarge,
}

/// D-503 (review F1): grow the head buffer to `next` bytes. When the pool
/// has room for the old and the new buffer at once, the bytes already read
/// are copied over and kept. Otherwise the old buffer is given back before
/// the new one is waited for (H-53: no hold-and-wait) and the head is read
/// again.
fn grow_head_buffer<'b>(
    budget: &'b MemoryBudget,
    stop: &Stop,
    (bytes, guard): (&mut Vec<u8>, &mut BudgetGuard<'b>),
    next: u64,
) -> Result<Grown> {
    let next_len = usize::try_from(next).unwrap_or(usize::MAX);
    if budget
        .try_reserve(next, "growing a fragment head buffer")
        .unwrap_or(false)
    {
        let new_guard = BudgetGuard::assume(budget, next);
        let mut grown = Vec::new();
        if grown.try_reserve_exact(next_len).is_err() {
            return Err(AllocationFailed("cannot grow a fragment head buffer".into()).into());
        }
        grown.extend_from_slice(bytes);
        grown.resize(next_len, 0u8);
        // The old buffer goes first, then its charge.
        *bytes = grown;
        *guard = new_guard;
        return Ok(Grown::Kept);
    }
    *bytes = Vec::new();
    guard.release();
    *guard = match BudgetGuard::reserve_interruptible(
        budget,
        next,
        "growing a fragment head buffer",
        stop,
    ) {
        Ok(guard) => guard,
        Err(BudgetWaitError::Interrupted) => return Ok(Grown::Interrupted),
        Err(BudgetWaitError::TooLarge(_)) => return Ok(Grown::TooLarge),
        Err(error) => return Err(error.into()),
    };
    if bytes.try_reserve_exact(next_len).is_err() {
        return Err(AllocationFailed("cannot grow a fragment head buffer".into()).into());
    }
    bytes.resize(next_len, 0u8);
    Ok(Grown::Fresh)
}

pub(in crate::scan) fn deep_validate_head(
    source: &dyn ImageSource,
    cand: &Candidate,
    opts: &ScanOptions,
    budget: &MemoryBudget,
    stop: &Stop,
    validated_heads: &mut HashMap<(FileType, String), bool>,
    known_hash: Option<&str>,
) -> Result<HeadProbe> {
    let available = cand.extent_end.saturating_sub(cand.offset);
    let hard_limit = available.min(opts.max_size);
    if hard_limit < 16 {
        return Ok(head_probe_miss());
    }
    let work_limit = effective_max_work(opts);
    let mut work = WorkCounter::new(work_limit);
    let limits = ValidationLimits::new(opts.max_validator_memory.min(budget.limit()));
    let mut buf_len = hard_limit.min(64 * 1024);
    let mut guard = match BudgetGuard::reserve_interruptible(
        budget,
        buf_len,
        "deep-validating a fragment head",
        stop,
    ) {
        Ok(guard) => guard,
        Err(BudgetWaitError::Interrupted) => return Ok(head_probe_miss()),
        Err(BudgetWaitError::TooLarge(_)) => {
            return Ok(head_probe_skipped_budget(cand.offset, buf_len));
        }
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    let len = usize::try_from(buf_len).unwrap_or(usize::MAX);
    // D-346 (review R4): the permit is held, so a failed allocation is the
    // system running out of memory below --max-memory. It ends the scan
    // (D-186) instead of passing the head over without a word.
    if bytes.try_reserve_exact(len).is_err() {
        return Err(AllocationFailed("cannot allocate a fragment head buffer".into()).into());
    }
    bytes.resize(len, 0u8);
    // D-503 (review F1): the bytes read so far. A growth step that keeps them
    // reads only the new tail, so a head costs its own length in reads and
    // work instead of about twice that.
    let mut read_from = 0u64;

    loop {
        if stop.check() {
            return Ok(head_probe_miss());
        }
        let Some(dst) = bytes.get_mut(read_from as usize..buf_len as usize) else {
            return Ok(head_probe_miss());
        };
        let at = cand.offset.saturating_add(read_from);
        read_exact_at(source, dst, at)
            .with_context(|| format!("cannot read the fragment head at {at}"))?;
        let read_len = buf_len - read_from;
        read_from = buf_len;
        if !work.add(read_len) {
            return Ok(head_probe_work_limit(
                cand,
                work.used().saturating_add(read_len),
                work_limit,
            ));
        }
        let at_limit = buf_len >= hard_limit;
        test_panic_probe(cand.offset, "bgc_head_analyze");
        let meter = work.meter();
        let need = match bytes.get(..buf_len as usize) {
            Some(read_bytes) => analyze_with_limits_meter(
                cand.kind,
                read_bytes,
                at_limit,
                opts.pdf_eof,
                limits,
                Some(&meter),
            ),
            None => return Ok(head_probe_miss()),
        };
        work.absorb(&meter);
        match need {
            Need::Reject(_) => return Ok(head_probe_miss()),
            Need::WorkLimit => {
                return Ok(head_probe_work_limit(cand, work.used(), work_limit));
            }
            Need::More => {
                if at_limit {
                    return Ok(head_probe_miss());
                }
                let next = buf_len.saturating_mul(2).min(hard_limit);
                if next <= buf_len {
                    return Ok(head_probe_miss());
                }
                if next > budget.limit() {
                    return Ok(head_probe_skipped_budget(cand.offset, next));
                }
                match grow_head_buffer(budget, stop, (&mut bytes, &mut guard), next)? {
                    Grown::Kept => {}
                    Grown::Fresh => read_from = 0,
                    Grown::Interrupted => return Ok(head_probe_miss()),
                    Grown::TooLarge => {
                        return Ok(head_probe_skipped_budget(cand.offset, next));
                    }
                }
                buf_len = next;
            }
            Need::Analyzed(analysis) => {
                return finish_head_validation(HeadValidationCtx {
                    cand,
                    opts,
                    budget,
                    work: &mut work,
                    work_limit,
                    validated_heads,
                    known_hash,
                    bytes: &bytes,
                    analysis: &analysis,
                });
            }
        }
    }
}

pub(in crate::scan) fn join_none() -> JoinAttempt {
    JoinAttempt {
        data: None,
        deep_checked: false,
        skipped_budget: None,
        work_limit: None,
    }
}

/// A stitch that a deep check looked at and refused.
fn join_refused() -> JoinAttempt {
    JoinAttempt {
        deep_checked: true,
        ..join_none()
    }
}

pub(in crate::scan) fn join_skipped_budget(offset: u64, total: u64) -> JoinAttempt {
    JoinAttempt {
        data: None,
        deep_checked: false,
        skipped_budget: Some((offset, total)),
        work_limit: None,
    }
}

pub(in crate::scan) fn join_work_limit(
    cand: &Candidate,
    examined: u64,
    limit: u64,
    deep_checked: bool,
) -> JoinAttempt {
    JoinAttempt {
        data: None,
        deep_checked,
        skipped_budget: None,
        work_limit: Some((cand.offset, cand.kind, examined, limit)),
    }
}

fn junction_analysis(
    analysis: &Analysis,
    bytes_len: usize,
    tail_len: u64,
    min_score: u8,
    head_len: u64,
) -> Option<(usize, u64)> {
    if !analysis.complete || analysis.end == 0 || analysis.end > bytes_len {
        return None;
    }
    if analysis.score < min_score {
        return None;
    }
    match analysis.end.checked_sub(head_len as usize) {
        Some(v) if v > 0 && v as u64 <= tail_len => Some((analysis.end, v as u64)),
        _ => None,
    }
}

/// Inputs to one B-06 stitch record, grouped for H-22 without changing the
/// order in which fragment notes, hashes and validation checks are assembled.
struct JoinedCarvedSpec<'a> {
    cand: &'a Candidate,
    join: &'a FragmentJoin,
    analysis: Analysis,
    bytes: &'a [u8],
    detail: ValidationDetail,
    validation: Validation,
    status: Status,
    validity: Validity,
    head_len: u64,
    used_tail: u64,
}

fn joined_carved_data(spec: JoinedCarvedSpec<'_>) -> CarvedData {
    let JoinedCarvedSpec {
        cand,
        join,
        mut analysis,
        bytes,
        detail,
        validation,
        status,
        validity,
        head_len,
        used_tail,
    } = spec;
    analysis.notes.push(format!(
        "fragment recovery deep-validated 2 fragments with a {} cluster gap",
        join.gap_clusters
    ));
    let confidence = analysis.score;
    let sha256 = sha256_hex(bytes);
    let fragments = vec![
        Fragment {
            offset: cand.offset,
            len: head_len,
        },
        Fragment {
            offset: join.tail_start,
            len: used_tail,
        },
    ];
    let output_len = analysis.end as u64;
    let ValidationDetail {
        notes: validation_notes,
        checks: detail_checks,
        validated_bytes,
        ..
    } = detail;
    let mut validation_checks =
        base_validity_checks(cand.kind, validation, status, &validation_notes);
    validation_checks.extend(detail_checks);
    CarvedData {
        candidate: cand.clone(),
        tail_trimmed_bytes: 0,
        payload: PayloadSpec::Join {
            fragments: fragments.clone(),
        },
        output_len,
        analysis,
        sha256,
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
        fragments,
        checks: None,
        confidence: Some(confidence),
        alternatives: None,
        join: None,
        join_alternatives: None,
        custom: None,
    }
}

/// Reserves the memory of a stitch buffer. The inner `Err` is the outcome of
/// a join that cannot run: it was interrupted, or the buffer is larger than
/// the whole budget.
fn reserve_stitch<'a>(
    budget: &'a MemoryBudget,
    cand: &Candidate,
    total: u64,
    stop: Option<&Stop>,
) -> Result<std::result::Result<BudgetGuard<'a>, JoinAttempt>> {
    const WHAT: &str = "allocating a fragment stitch buffer";
    // D-340: with no scan stop (the fuzz entry), the wait still goes through
    // the interruptible path, with a stop that never fires.
    let never = Stop::never();
    let guard =
        match BudgetGuard::reserve_interruptible(budget, total, WHAT, stop.unwrap_or(&never)) {
            Ok(guard) => guard,
            Err(BudgetWaitError::Interrupted) => return Ok(Err(join_none())),
            Err(BudgetWaitError::TooLarge(_)) => {
                return Ok(Err(join_skipped_budget(cand.offset, total)));
            }
            Err(error) => return Err(error.into()),
        };
    Ok(Ok(guard))
}

/// D-839: the cross-reference walk of a PDF does not look inside streams, so
/// the junction itself is checked; `None` is a stitch whose tail the document
/// never reads, or whose stream across the junction does not inflate.
fn pdf_junction(
    bytes: &[u8],
    head_len: u64,
    limits: ValidationLimits,
    work: &mut WorkCounter,
) -> Result<Option<Vec<crate::signatures::ValidationCheck>>, crate::signatures::WorkExhausted> {
    let meter = work.meter();
    let head = usize::try_from(head_len).unwrap_or(usize::MAX);
    let junction = crate::signatures::pdf_junction_checks(bytes, head, limits, Some(&meter));
    work.absorb(&meter);
    junction
}

pub(in crate::scan) fn try_fragment_join(
    source: &dyn ImageSource,
    cand: &Candidate,
    join: &FragmentJoin,
    opts: &ScanOptions,
    budget: &MemoryBudget,
    stop: Option<&Stop>,
) -> Result<JoinAttempt> {
    let head_len = join.cut.saturating_sub(cand.offset);
    let tail_len = join.footer_end.saturating_sub(join.tail_start);
    if head_len == 0 || tail_len == 0 {
        return Ok(join_none());
    }
    let total = match head_len.checked_add(tail_len) {
        Some(v) if v <= opts.max_size => v,
        _ => return Ok(join_none()),
    };
    let _guard = match reserve_stitch(budget, cand, total, stop)? {
        Ok(guard) => guard,
        Err(attempt) => return Ok(attempt),
    };
    let work_limit = effective_max_work(opts);
    let mut work = WorkCounter::new(work_limit);
    let limits = ValidationLimits::new(opts.max_validator_memory.min(budget.limit()));
    if !work.add(total) {
        return Ok(join_work_limit(
            cand,
            work.used().saturating_add(total),
            work_limit,
            false,
        ));
    }
    let capacity = usize::try_from(total).unwrap_or(usize::MAX);
    let mut bytes = vec![0u8; capacity];
    let Some(head_buf) = bytes.get_mut(..head_len as usize) else {
        return Ok(join_none());
    };
    read_exact_at(source, head_buf, cand.offset)
        .with_context(|| format!("cannot read the fragment head at {}", cand.offset))?;
    let Some(tail_buf) = bytes.get_mut(head_len as usize..total as usize) else {
        return Ok(join_none());
    };
    read_exact_at(source, tail_buf, join.tail_start)
        .with_context(|| format!("cannot read the fragment tail at {}", join.tail_start))?;

    let meter = work.meter();
    let need =
        analyze_with_limits_meter(cand.kind, &bytes, true, opts.pdf_eof, limits, Some(&meter));
    work.absorb(&meter);
    let analysis = match need {
        Need::Analyzed(analysis) => analysis,
        Need::WorkLimit => {
            return Ok(join_work_limit(cand, work.used(), work_limit, false));
        }
        _ => return Ok(join_none()),
    };
    let Some((end, used_tail)) =
        junction_analysis(&analysis, bytes.len(), tail_len, opts.min_score, head_len)
    else {
        return Ok(join_none());
    };
    bytes.truncate(end);
    let validated = end as u64;
    if !work.add(validated) {
        return Ok(join_work_limit(
            cand,
            work.used().saturating_add(validated),
            work_limit,
            true,
        ));
    }
    let limits = ValidationLimits::new(opts.max_validator_memory.min(budget.limit()));
    let meter = work.meter();
    let detail = validate_deep_detail_meter(cand.kind, &bytes, &analysis, limits, Some(&meter));
    work.absorb(&meter);
    let Ok(detail) = detail else {
        return Ok(join_work_limit(cand, work.used(), work_limit, true));
    };
    // H-29 supersedes the stage-1 PDF exception from E-1 for B-06: a stitch
    // is emitted only when every deep check that ran passed (`verified`).
    // MP4 (D-152) can never be `verified`; its stitch is `structural` and is
    // emitted only with the proof `accepts_stitch` asks for.
    let status = analysis.status(false);
    let validation = detail.validation;
    let validity = Validity::from_legacy(validation, status);
    let meter = work.meter();
    let accepted = accepts_stitch(
        cand.kind,
        validity,
        &bytes,
        join,
        head_len,
        limits,
        Some(&meter),
    );
    work.absorb(&meter);
    match accepted {
        Ok(true) => {}
        Ok(false) => {
            return Ok(join_refused());
        }
        Err(_) => return Ok(join_work_limit(cand, work.used(), work_limit, true)),
    }
    let mut detail = detail;
    if cand.kind == FileType::Pdf {
        match pdf_junction(&bytes, head_len, limits, &mut work) {
            Ok(Some(checks)) => detail.checks.extend(checks),
            Ok(None) => return Ok(join_refused()),
            Err(_) => return Ok(join_work_limit(cand, work.used(), work_limit, true)),
        }
    }
    // D-798: a part that was not checked lowers the label, not the proof that
    // the pieces belong together.
    let validity = Validity::from_checks(validation, status, &detail.checks);
    let data = joined_carved_data(JoinedCarvedSpec {
        cand,
        join,
        analysis,
        bytes: &bytes,
        detail,
        validation,
        status,
        validity,
        head_len,
        used_tail,
    });
    Ok(JoinAttempt {
        data: Some(data),
        deep_checked: true,
        skipped_budget: None,
        work_limit: None,
    })
}
