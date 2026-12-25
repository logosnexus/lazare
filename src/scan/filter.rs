//! Post-filtering of carve outcomes: counters, nested and duplicate suppression,
//! work-limit and `--min-score` warnings.

use super::*;

/// Decides which carved files stay, in image order.
///
/// Whether a file stays depends only on the files that start before it or at
/// the same offset. The outcomes can therefore be added as the carve stage
/// returns them, and each file in front of the next candidate can be decided.
pub(super) struct FileFilter<'a> {
    opts: &'a ScanOptions,
    /// All files carved so far. One that is dropped still holds what is inside
    /// it. Boxed as they come, so a growing list does not copy or reserve
    /// whole records.
    #[allow(clippy::vec_box)]
    files: Vec<Box<CarvedData>>,
    /// Whether each decided file stays; the files after these are not decided.
    keep: Vec<bool>,
    around: Surrounding<'a>,
    /// `--dedupe-hashes`: the number of the first file with each digest.
    seen: HashMap<String, u64>,
    not_verified: usize,
    work_limited: Vec<WorkLimit>,
    low_scored: Vec<LowScored>,
    warnings: Vec<Warning>,
}

impl<'a> FileFilter<'a> {
    pub(super) fn new(source: &'a dyn ImageSource, opts: &'a ScanOptions) -> Self {
        Self {
            opts,
            files: Vec::new(),
            keep: Vec::new(),
            around: Surrounding::new(source),
            seen: HashMap::new(),
            not_verified: 0,
            work_limited: Vec::new(),
            low_scored: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Take the next outcomes, in candidate order.
    pub(super) fn add(
        &mut self,
        outcomes: Vec<CarveOutcome>,
        stats: &mut ScanStats,
        internal_errors: &mut Vec<InternalError>,
    ) {
        let opts = self.opts;
        for outcome in outcomes {
            match outcome {
                CarveOutcome::Carved(data) => self.files.push(data),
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
                    self.warnings.push(Warning::new(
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
                } => self.work_limited.push((offset, kind, examined, limit)),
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
                        crate::ui::negative(format_args!(
                            "below --min-size {}: {size}",
                            opts.min_size
                        ));
                    }
                }
                CarveOutcome::LowScore {
                    offset,
                    kind,
                    score,
                } => {
                    stats.below_min_score += 1;
                    self.low_scored.push((offset, kind, score));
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
                        crate::ui::negative(format_args!(
                            "truncated file skipped (--complete-only)"
                        ));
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
                    self.warnings.push(Warning::for_candidate(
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
    }

    /// Decide the files that start before `next`, the offset of the next
    /// candidate, or all of them when none is left. Returns those of them
    /// that stay.
    pub(super) fn decide(
        &mut self,
        next: Option<u64>,
        stats: &mut ScanStats,
    ) -> impl Iterator<Item = &CarvedData> {
        let first = self.keep.len();
        let end = next.map_or(self.files.len(), |next| {
            self.files
                .partition_point(|file| file.candidate.offset < next)
        });
        let end = end.max(first);
        self.keep.resize(end, true);
        if self.opts.suppress_nested {
            let mut order: Vec<usize> = (first..end).collect();
            order.sort_by_key(|&index| {
                self.files
                    .get(index)
                    .map_or((u64::MAX, std::cmp::Reverse(0)), |file| {
                        (file.candidate.offset, std::cmp::Reverse(file.covered_end()))
                    })
            });
            for index in order {
                if self.around.stores(&self.files, index, self.opts, stats) {
                    self.drop_file(index);
                }
            }
        }
        for index in first..end {
            if self.keep.get(index) != Some(&true) {
                continue;
            }
            if self.is_duplicate(index, stats) {
                self.drop_file(index);
            } else if self.opts.verified_only
                && self
                    .files
                    .get(index)
                    .is_some_and(|file| file.validity != Validity::Verified)
            {
                self.not_verified += 1;
                self.drop_file(index);
            }
        }
        let decided = self.files.iter().zip(&self.keep).skip(first);
        decided.filter(|(_, keep)| **keep).map(|(file, _)| &**file)
    }

    fn drop_file(&mut self, index: usize) {
        if let Some(keep) = self.keep.get_mut(index) {
            *keep = false;
        }
    }

    /// `--dedupe-hashes`: whether an earlier file has the same digest.
    fn is_duplicate(&mut self, index: usize, stats: &mut ScanStats) -> bool {
        let Some(file) = self.files.get(index).filter(|_| self.opts.dedupe_hashes) else {
            return false;
        };
        if let Some(prev) = self.seen.get(&file.sha256) {
            stats.duplicate_hashes += 1;
            if self.opts.verbose {
                crate::ui::negative(format_args!(
                    "duplicate hash of #{prev:05} at offset {}",
                    file.candidate.offset
                ));
            }
            return true;
        }
        let number = self.seen.len() as u64 + 1;
        self.seen.insert(file.sha256.clone(), number);
        false
    }

    /// The files that stay of all that were decided, in image order.
    pub(super) fn finish(
        mut self,
        stats: &mut ScanStats,
        warnings: &mut Vec<Warning>,
    ) -> Vec<CarvedData> {
        warnings.append(&mut self.warnings);
        warnings.extend(self.around.kept_inside.note());
        count_unverified(self.not_verified, stats, self.opts.verbose);
        if let Some(first) = self.work_limited.first() {
            warnings.push(work_limit_warning(first, self.work_limited.len()));
        }
        if !self.low_scored.is_empty() {
            self.low_scored
                .sort_by_key(|(offset, kind, _)| (*offset, *kind as u8));
            warnings.push(low_score_warning(&self.low_scored, self.opts.min_score));
        }
        let mut kept = Vec::with_capacity(self.keep.iter().filter(|&&keep| keep).count());
        let files = self.files.into_iter().zip(self.keep);
        kept.extend(files.filter_map(|(file, keep)| keep.then_some(*file)));
        kept
    }
}

/// The files around the one that is being decided.
struct Surrounding<'a> {
    embedding: Embedding<'a>,
    /// Files that may reach past the current one, by index, outermost first.
    open: Vec<usize>,
    kept_inside: KeptInside,
}

impl<'a> Surrounding<'a> {
    fn new(source: &'a dyn ImageSource) -> Self {
        Self {
            embedding: Embedding::new(source),
            open: Vec::new(),
            kept_inside: KeptInside::default(),
        }
    }

    /// Whether a larger complete file stores the file `index`, which is then
    /// dropped. D-795: the larger file must store it, not only surround it;
    /// files that are only surrounded stay and are counted. Files must come by
    /// offset, the longest first.
    fn stores(
        &mut self,
        files: &[Box<CarvedData>],
        index: usize,
        opts: &ScanOptions,
        stats: &mut ScanStats,
    ) -> bool {
        let Some(child) = files.get(index) else {
            return false;
        };
        let child_start = child.candidate.offset;
        let child_end = child.covered_end();
        while let Some(&top) = self.open.last() {
            let parent_end = files.get(top).map_or(0, |file| file.covered_end());
            if parent_end <= child_start {
                self.open.pop();
            } else {
                break;
            }
        }
        let mut surrounded_by = None;
        let embedding = &mut self.embedding;
        let parent = self.open.iter().rev().copied().find(|&j| {
            let Some(p) = files.get(j) else {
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
        // A dropped file still stores what is inside it, such as the
        // thumbnail of a photo in a PDF.
        self.open.push(index);
        let Some(parent) = parent else {
            if let Some(kind) = surrounded_by {
                self.kept_inside.add(kind);
            }
            return false;
        };
        stats.suppressed_nested += 1;
        if opts.verbose {
            if let Some(parent) = files.get(parent) {
                crate::ui::negative(format_args!(
                    "nested object {} at offset {} suppressed inside {} at offset {}",
                    child.candidate.kind.label(),
                    child_start,
                    parent.candidate.kind.label(),
                    parent.candidate.offset
                ));
            }
        }
        true
    }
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
    count_unverified(before - candidates.len(), stats, verbose);
}

fn count_unverified(skipped: usize, stats: &mut ScanStats, verbose: bool) {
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
