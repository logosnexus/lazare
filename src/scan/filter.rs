//! Post-filtering of carve outcomes: counters, nested and duplicate suppression,
//! work-limit and `--min-score` warnings.

use super::*;

fn collect_outcomes(
    outcomes: Vec<CarveOutcome>,
    opts: &ScanOptions,
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> (Vec<CarvedData>, Vec<WorkLimit>, Vec<LowScored>) {
    let mut candidates: Vec<CarvedData> = Vec::new();
    let mut work_limited: Vec<WorkLimit> = Vec::new();
    let mut low_scored: Vec<LowScored> = Vec::new();
    for outcome in outcomes {
        match outcome {
            CarveOutcome::Carved(data) => candidates.push(*data),
            CarveOutcome::InternalError {
                offset,
                kind,
                message,
            } => internal_errors.push(InternalError {
                offset,
                file_type: kind,
                message,
            }),
            CarveOutcome::SkippedBudget {
                offset,
                kind,
                needed,
            } => {
                warnings.push(Warning::new(
                    "CANDIDATE_SKIPPED_BUDGET",
                    format!(
                        "candidate at byte {} ({}) needs {} which exceeds --max-memory",
                        offset,
                        kind.label(),
                        human_size(needed)
                    ),
                ));
            }
            CarveOutcome::WorkLimit {
                offset,
                kind,
                examined,
                limit,
            } => work_limited.push((offset, kind, examined, limit)),
            CarveOutcome::TimeLimit => {}
            CarveOutcome::Rejected(reason) => {
                stats.rejected += 1;
                if opts.verbose {
                    crate::ui::negative(format_args!("reject: {reason}"));
                }
            }
            CarveOutcome::TooSmall(size) => {
                stats.below_min_size += 1;
                if opts.verbose {
                    crate::ui::negative(format_args!("below --min-size {}: {size}", opts.min_size));
                }
            }
            CarveOutcome::LowScore {
                offset,
                kind,
                score,
            } => {
                stats.below_min_score += 1;
                low_scored.push((offset, kind, score));
                if opts.verbose {
                    crate::ui::negative(format_args!(
                        "below --min-score {}: {score} at byte {offset} ({})",
                        opts.min_score,
                        kind.label()
                    ));
                }
            }
            CarveOutcome::ZipPart(offset) => {
                stats.suppressed_zip_parts += 1;
                if opts.verbose {
                    crate::ui::negative(format_args!(
                        "entry at byte {offset} is part of a cut ZIP that is carved already"
                    ));
                }
            }
            CarveOutcome::NotComplete => {
                stats.skipped_complete_only += 1;
                if opts.verbose {
                    crate::ui::negative(format_args!("truncated file skipped (--complete-only)"));
                }
            }
            CarveOutcome::TooLargeTruncated {
                offset,
                kind,
                size,
                note,
            } => {
                stats.too_large_truncated += 1;
                let note = note.map_or_else(String::new, |note| format!("; {note}"));
                warnings.push(Warning::for_candidate(
                    "TRUNCATED_TOO_LARGE",
                    format!(
                        "truncated {} at byte {offset} is {size} byte(s), exceeding --max-truncated-size {}{note}",
                        kind.label(),
                        opts.max_truncated_size
                    ),
                    kind,
                    offset,
                    size,
                ));
                if opts.verbose {
                    crate::ui::negative(format_args!(
                        "truncated file {size} at byte {offset} exceeds --max-truncated-size {}",
                        opts.max_truncated_size
                    ));
                }
            }
        }
    }
    (candidates, work_limited, low_scored)
}

/// D-151: a partial carve whose bytes run to the last byte of its free extent
/// is how a fragmented or oversized deleted file ends. The deleted directory
/// entry, when it survives, lists the clusters that continue it, so say that
/// `--metadata` can follow them. Informational: it never changes the exit
/// status. Only carves the analyzer consumed to the extent end count, so a
/// file that stopped earlier for another reason is not blamed on its extent.
pub(super) fn extent_end_hint(
    kept: &[CarvedData],
    opts: &ScanOptions,
    volumes: &[FsInfo],
) -> Option<Warning> {
    if opts.metadata || volumes.is_empty() || opts.mode == ScanMode::Raw {
        return None;
    }
    let mut cut = kept.iter().filter(|data| match data.payload {
        PayloadSpec::Range { offset, len } => {
            let end = offset
                .saturating_add(len)
                .saturating_add(data.tail_trimmed_bytes);
            !data.analysis.complete && end >= data.candidate.extent_end
        }
        PayloadSpec::Join { .. } => false,
    });
    let first = cut.next()?;
    let mut warning = Warning::for_candidate(
        "PARTIAL_AT_EXTENT_END",
        "partial file(s) run to the end of their free extent, which is how a fragmented or \
         oversized deleted file ends; if the file system still lists them, re-run with \
         --recover metadata to follow their run lists",
        first.candidate.kind,
        first.candidate.offset,
        first.output_len,
    );
    let total = 1 + cut.count() as u64;
    if total > 1 {
        warning.count = Some(total);
    }
    Some(warning)
}

/// Which candidates stay: a file stored in a larger complete one is dropped.
/// D-795: the larger file must store it, not only surround it; files that are
/// only surrounded stay and are counted.
fn suppressed_flags(
    source: &dyn ImageSource,
    candidates: &[CarvedData],
    stats: &mut ScanStats,
    opts: &ScanOptions,
) -> (Vec<bool>, KeptInside) {
    let mut embedding = Embedding::new(source);
    let mut kept_inside = KeptInside::default();
    let mut keep = vec![true; candidates.len()];
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by_key(|&i| {
        candidates
            .get(i)
            .map_or((u64::MAX, std::cmp::Reverse(0)), |c| {
                (c.candidate.offset, std::cmp::Reverse(c.covered_end()))
            })
    });
    let mut stack: Vec<usize> = Vec::new();
    for i in order {
        let Some(child) = candidates.get(i) else {
            continue;
        };
        let child_start = child.candidate.offset;
        let child_end = child.covered_end();
        while let Some(&top) = stack.last() {
            let parent_end = candidates.get(top).map_or(0, CarvedData::covered_end);
            if parent_end <= child_start {
                stack.pop();
            } else {
                break;
            }
        }
        let mut surrounded_by = None;
        let parent = stack.iter().rev().copied().find(|&j| {
            let Some(p) = candidates.get(j) else {
                return false;
            };
            let p_start = p.candidate.offset;
            let p_end = p.covered_end();
            let surrounds = p.analysis.complete
                && p_end.saturating_sub(p_start) > child_end.saturating_sub(child_start)
                && p_start <= child_start
                && p_end >= child_end;
            if !surrounds {
                return false;
            }
            surrounded_by.get_or_insert(p.candidate.kind);
            embedding.holds(j, p, child_start)
        });
        if let Some(j) = parent {
            if let Some(slot) = keep.get_mut(i) {
                *slot = false;
            }
            stats.suppressed_nested += 1;
            if opts.verbose {
                if let Some(parent) = candidates.get(j) {
                    crate::ui::negative(format_args!(
                        "nested object {} at offset {} suppressed inside {} at offset {}",
                        child.candidate.kind.label(),
                        child_start,
                        parent.candidate.kind.label(),
                        parent.candidate.offset
                    ));
                }
            }
        } else if let Some(kind) = surrounded_by {
            kept_inside.add(kind);
        }
        // A dropped file still stores what is inside it, such as the
        // thumbnail of a photo in a PDF.
        stack.push(i);
    }
    (keep, kept_inside)
}

fn dedupe_candidates(
    candidates: Vec<CarvedData>,
    stats: &mut ScanStats,
    opts: &ScanOptions,
) -> Vec<CarvedData> {
    let mut seen: HashMap<String, u64> = HashMap::new();
    let mut kept = Vec::with_capacity(candidates.len());
    for data in candidates {
        if let Some(prev) = seen.get(&data.sha256) {
            stats.duplicate_hashes += 1;
            if opts.verbose {
                crate::ui::negative(format_args!(
                    "duplicate hash of #{prev:05} at offset {}",
                    data.candidate.offset
                ));
            }
        } else {
            let seq = kept.len() as u64 + 1;
            seen.insert(data.sha256.clone(), seq);
            kept.push(data);
        }
    }
    kept
}

fn work_limit_warning(first: &WorkLimit, count: usize) -> Warning {
    let (offset, kind, examined, limit) = *first;
    Warning::new(
        "WORK_LIMIT",
        format!(
            "{} candidate(s) exceeded --max-work-per-candidate {} bytes; first at byte {} ({}) examined {} bytes",
            count,
            limit,
            offset,
            kind.label(),
            examined
        ),
    )
}

/// H-02: a low score must never silently discard evidence. This warning is
/// deliberately not in `Warning::incomplete()`: the run still finished, and
/// the default `--min-score` semantics stay unchanged (§9 Q3).
fn low_score_warning(low: &[LowScored], min_score: u8) -> Warning {
    let offsets: Vec<String> = low
        .iter()
        .take(3)
        .map(|(offset, kind, score)| format!("{offset} ({} score {score})", kind.label()))
        .collect();
    Warning::new(
        "BELOW_MIN_SCORE",
        format!(
            "{} candidate(s) scored below --min-score {min_score} and were not written; first offsets: {}",
            low.len(),
            offsets.join(", ")
        ),
    )
}

/// `--verified-only`: keep the rows labelled `verified` and count the rest.
/// B-06 runs it again on its stitches (D-152): an MP4 stitch is `structural`
/// and a stitch with a rival is `suspect`.
pub(super) fn retain_verified(
    candidates: &mut Vec<CarvedData>,
    stats: &mut ScanStats,
    verbose: bool,
) {
    let before = candidates.len();
    candidates.retain(|data| data.validity == Validity::Verified);
    let skipped = before - candidates.len();
    stats.skipped_verified_only += skipped;
    if verbose && skipped > 0 {
        crate::ui::negative(format_args!(
            "{skipped} candidate(s) skipped (--verified-only)"
        ));
    }
}

/// D-178 (M5): under `--verified-only`, drop each result that is not
/// verified but would replace a verified file in `kept`. `--verified-only`
/// drops that result later, and the verified file it replaced went with it.
/// `same_kind` says whether a result's kind replaces a kept file's kind at
/// the same offset.
pub(super) fn drop_unverified_replacements(
    kept: &[CarvedData],
    results: &mut Vec<CarvedData>,
    same_kind: impl Fn(FileType, FileType) -> bool,
) {
    let mut verified: HashMap<u64, Vec<FileType>> = HashMap::new();
    for f in kept.iter().filter(|f| f.validity == Validity::Verified) {
        verified
            .entry(f.candidate.offset)
            .or_default()
            .push(f.candidate.kind);
    }
    results.retain(|r| {
        r.validity == Validity::Verified
            || !verified
                .get(&r.candidate.offset)
                .is_some_and(|kinds| kinds.iter().any(|&k| same_kind(k, r.candidate.kind)))
    });
}

pub(super) fn postfilter(
    source: &dyn ImageSource,
    outcomes: Vec<CarveOutcome>,
    opts: &ScanOptions,
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> Vec<CarvedData> {
    let (mut candidates, work_limited, mut low_scored) =
        collect_outcomes(outcomes, opts, stats, warnings, internal_errors);
    if opts.suppress_nested && candidates.len() > 1 {
        let (keep, kept_inside) = suppressed_flags(source, &candidates, stats, opts);
        warnings.extend(kept_inside.note());
        let mut idx = 0usize;
        candidates.retain(|_c| {
            let keep_this = keep.get(idx).copied().unwrap_or(false);
            idx += 1;
            keep_this
        });
    }
    if opts.dedupe_hashes {
        candidates = dedupe_candidates(candidates, stats, opts);
    }
    if opts.verified_only {
        retain_verified(&mut candidates, stats, opts.verbose);
    }
    if let Some(first) = work_limited.first() {
        warnings.push(work_limit_warning(first, work_limited.len()));
    }
    if !low_scored.is_empty() {
        low_scored.sort_by_key(|(offset, kind, _)| (*offset, *kind as u8));
        warnings.push(low_score_warning(&low_scored, opts.min_score));
    }
    candidates
}
