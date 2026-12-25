//! D-411: the custom-signature pass (`--signatures FILE`, B-10).
//!
//! User-defined signatures are carved by a pass of their own, after the
//! built-in carve and the split-file stages, over the same planned extents.
//! Each carve is one contiguous run of the extent, from the header (minus
//! `header-offset`) to the end of the footer, or, when no footer is declared
//! or found, a prefix cut at `max-size`, `--max-size` and
//! `--max-truncated-size`. Nothing is parsed or decoded, so no carve is
//! `verified`. Reading is streamed through two fixed buffers charged to
//! `--max-memory`; a header that falls inside an earlier carve of the same
//! signature is not carved again, and the stretch already searched for a
//! footer is not searched again, so each signature reads an extent about once
//! for headers and once for footers and hashes.

use super::*;
use crate::signatures::custom::{CustomSignature, CustomSignatures};

/// Bytes searched per read, for headers and for footers.
const WINDOW: usize = 1 << 20;
/// Score of every custom carve; there is no validator to grade it, and
/// `--min-score` does not apply.
pub(super) const CUSTOM_SCORE: u8 = 50;

/// Which definition produced a carve and why it carries its validity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CustomCarve {
    /// Definition name, recorded as the file's `signature`.
    pub(super) name: String,
    /// Extension of the output file.
    pub(super) extension: String,
    /// Machine-readable `validity_reason`.
    pub(super) reason: &'static str,
}

/// What the pass needs from `run_scan`: the split-file stage's context, whose
/// `candidates` are the headers the built-in discovery already counted
/// against `--max-candidates`.
pub(super) type CustomRun<'a> = FragmentRecoveryCtx<'a>;

/// Per-definition state over one extent.
#[derive(Default, Clone, Copy)]
struct Cursor {
    /// No new carve of this signature starts before here.
    next_free: u64,
    /// No footer of this signature starts before here (already searched).
    footer_clear: u64,
    /// D-620 (review R14): the first footer at or after `footer_clear`, once
    /// a search has seen it, also when it lay past that search's limit.
    next_footer: Option<u64>,
}

/// The two read buffers of the pass.
struct Buffers {
    scan: Vec<u8>,
    work: Vec<u8>,
}

/// Run the pass; returns the carves to publish after the built-in ones.
pub(super) fn carve_custom(
    run: &CustomRun<'_>,
    records: &mut HeldCharge,
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
) -> Result<Vec<CarvedData>> {
    let Some(sigs) = run.opts.custom_signatures.as_deref() else {
        return Ok(Vec::new());
    };
    if run.opts.verified_only {
        warnings.push(Warning::new(
            "CUSTOM_SIGNATURES_SKIPPED",
            "--verified-only keeps no custom-signature carve: custom signatures have no validator",
        ));
        return Ok(Vec::new());
    }
    let overlap = sigs
        .defs
        .iter()
        .map(|d| d.header.len().saturating_sub(1))
        .max()
        .unwrap_or(0);
    let scan_len = WINDOW + overlap;
    let charge = (scan_len + WINDOW + 64) as u64;
    // D-340: the wait for memory ends at a stop; the stop is reported by
    // the run's own warnings.
    let Some(_guard) = BudgetGuard::reserve_or_stop(
        run.budget,
        charge,
        "custom-signature read buffers",
        run.stop,
    )?
    else {
        return Ok(Vec::new());
    };
    let mut buffers = Buffers {
        scan: vec![0u8; scan_len],
        work: vec![0u8; WINDOW + 64],
    };
    crate::ui::info(format_args!(
        "searching {} custom signature(s) from {}",
        sigs.defs.len(),
        sigs.path
    ));
    let status = crate::ui::status(crate::ui::PhaseSpec {
        label: "Custom",
        unit: crate::ui::Unit::Bytes,
        total: run.extents.iter().map(|e| e.len).sum(),
        hits_label: Some("carves"),
    });
    let max = usize::try_from(effective_max_candidates(run.opts)).unwrap_or(usize::MAX);
    let mut pass = Pass {
        run,
        sigs,
        overlap,
        remaining: max.saturating_sub(run.candidates.len()),
        hits: 0,
        limit_hit: false,
        memory_hit: false,
        records,
        done: 0,
        out: Vec::new(),
        status: &status,
    };
    for (extent_id, extent) in run.extents.iter().enumerate() {
        if run.stop.check() || pass.limit_hit || pass.memory_hit {
            break;
        }
        pass.extent(extent_id, extent, &mut buffers, stats)?;
    }
    stats.candidates = stats.candidates.saturating_add(pass.hits);
    if pass.limit_hit {
        warnings.push(Warning::new(
            "CANDIDATE_LIMIT",
            format!(
                "the custom-signature pass stopped at the --max-candidates limit ({max} header \
                 candidates in all); raise --max-candidates to search the rest"
            ),
        ));
    }
    if pass.memory_hit {
        warnings.push(Warning::new(
            "CANDIDATE_LIMIT",
            format!(
                "--max-memory holds {} custom-signature carve(s); the pass stopped there \
                 (raise --max-memory to search the rest)",
                pass.out.len()
            ),
        ));
    }
    crate::ui::info(format_args!(
        "custom signatures: {} header match(es), {} carve(s) kept",
        pass.hits,
        pass.out.len()
    ));
    Ok(pass.out)
}

struct Pass<'a, 'r> {
    run: &'a CustomRun<'r>,
    sigs: &'a CustomSignatures,
    overlap: usize,
    remaining: usize,
    hits: usize,
    limit_hit: bool,
    /// D-499: a kept record did not fit in `--max-memory`.
    memory_hit: bool,
    records: &'a mut HeldCharge,
    done: u64,
    out: Vec<CarvedData>,
    status: &'a crate::ui::StatusHandle,
}

impl Pass<'_, '_> {
    fn extent(
        &mut self,
        extent_id: usize,
        extent: &Extent,
        buffers: &mut Buffers,
        stats: &mut ScanStats,
    ) -> Result<()> {
        let mut cursors = vec![Cursor::default(); self.sigs.defs.len()];
        let end = extent.end();
        let mut pos = extent.offset;
        let Buffers { scan, work } = buffers;
        while pos < end {
            if self.run.stop.check() || self.limit_hit {
                return Ok(());
            }
            let left = end - pos;
            let step = usize::try_from(left.min(WINDOW as u64)).unwrap_or(WINDOW);
            let read = usize::try_from(left.min((WINDOW + self.overlap) as u64)).unwrap_or(step);
            let Some(window) = scan.get_mut(..read) else {
                bail!("custom-signature scan buffer is too small");
            };
            read_exact_at(self.run.source, window, pos)
                .with_context(|| format!("cannot read the image at offset {pos}"))?;
            let window: &[u8] = window;
            for (index, def) in self.sigs.defs.iter().enumerate() {
                let Some(cursor) = cursors.get_mut(index) else {
                    continue;
                };
                let finder = memchr::memmem::Finder::new(&def.anchor);
                // D-498: every anchor is tried, overlapping ones included
                // (`41 41` occurs at every byte of a run of `41`), and the
                // hits are walked one by one instead of being collected.
                let mut from = 0usize;
                while let Some(rel) = window
                    .get(from..)
                    .and_then(|rest| finder.find(rest))
                    .map(|found| found + from)
                {
                    if rel >= step {
                        break;
                    }
                    from = rel + 1;
                    if !window
                        .get(rel..)
                        .is_some_and(|bytes| def.header_matches(bytes))
                    {
                        continue;
                    }
                    let at = pos + rel as u64;
                    let Some(start) = at.checked_sub(def.header_offset) else {
                        continue;
                    };
                    if start < extent.offset || start < cursor.next_free {
                        continue;
                    }
                    // D-498: `--align` applies to where a custom file starts.
                    if !aligned(start, self.run.opts.align, self.run.volumes) {
                        continue;
                    }
                    if self.run.stop.check() {
                        return Ok(());
                    }
                    if self.remaining == 0 {
                        self.limit_hit = true;
                        return Ok(());
                    }
                    self.remaining -= 1;
                    self.hits += 1;
                    let hit = Hit {
                        def,
                        start,
                        at,
                        extent_id,
                        extent_end: end,
                    };
                    match carve_one(self.run, &hit, cursor, work, stats)? {
                        Carve::Kept(data) => {
                            if !self.keep(*data)? {
                                return Ok(());
                            }
                        }
                        Carve::Dropped => {}
                        Carve::Stopped => return Ok(()),
                    }
                }
            }
            pos += step as u64;
            self.done = self.done.saturating_add(step as u64);
            self.status.update_status(self.done, self.out.len() as u64);
        }
        Ok(())
    }

    /// D-499: charge one kept carve record to `--max-memory` for the rest of
    /// the scan, as the built-in carve records are. `false` when it does not
    /// fit: the pass stops there and says so.
    fn keep(&mut self, data: CarvedData) -> Result<bool> {
        let bytes = (std::mem::size_of::<CarvedData>() as u64)
            .saturating_add(super::carve::record_heap_bytes(&data));
        if !self
            .records
            .try_grow(bytes, "keeping custom-signature carves")?
        {
            self.memory_hit = true;
            return Ok(false);
        }
        self.out.push(data);
        Ok(true)
    }
}

/// What [`carve_one`] decided for one header.
enum Carve {
    Kept(Box<CarvedData>),
    /// Not kept: no required footer, too small, `--complete-only`, or a
    /// size limit shorter than the header.
    Dropped,
    /// A Ctrl-C or the time budget ended a footer search or a hash.
    Stopped,
}

/// One header match.
struct Hit<'a> {
    def: &'a CustomSignature,
    /// First byte of the file.
    start: u64,
    /// First byte of the header.
    at: u64,
    extent_id: usize,
    extent_end: u64,
}

/// Decide the end of one carve and hash it.
fn carve_one(
    run: &CustomRun<'_>,
    hit: &Hit<'_>,
    cursor: &mut Cursor,
    work: &mut [u8],
    stats: &mut ScanStats,
) -> Result<Carve> {
    let def = hit.def;
    let opts = run.opts;
    let longest = def.max_size.min(opts.max_size.max(1));
    let limit = hit.start.saturating_add(longest).min(hit.extent_end);
    let header_end = hit.at.saturating_add(def.header.len() as u64);
    if header_end > limit {
        // D-498: a size limit (`--max-size`, or the end of the region) that
        // does not hold the whole header leaves no file to carve.
        stats.rejected = stats.rejected.saturating_add(1);
        return Ok(Carve::Dropped);
    }
    let footer_end = match &def.footer {
        Some(footer) => {
            let search = FooterQuery {
                from: header_end,
                limit,
                extent_end: hit.extent_end,
            };
            let found = match find_footer(run, footer, &search, cursor, work)? {
                FooterSearch::Found(at) => Some(at),
                FooterSearch::Absent => None,
                FooterSearch::Stopped => return Ok(Carve::Stopped),
            };
            found.map(|at| at.saturating_add(footer.len() as u64))
        }
        None => None,
    };
    let (end, complete, reason) = match footer_end {
        Some(end) => (end, true, "custom_footer_found"),
        None if def.require_footer => {
            stats.rejected = stats.rejected.saturating_add(1);
            return Ok(Carve::Dropped);
        }
        None => {
            let cut = hit
                .start
                .saturating_add(opts.max_truncated_size.max(1))
                .min(limit)
                .max(header_end);
            let reason = if def.footer.is_some() {
                "custom_footer_not_found"
            } else {
                "custom_no_footer"
            };
            (cut, false, reason)
        }
    };
    cursor.next_free = end;
    let len = end.saturating_sub(hit.start);
    if len < opts.size_floor(complete) {
        stats.below_min_size = stats.below_min_size.saturating_add(1);
        return Ok(Carve::Dropped);
    }
    if opts.complete_only && !complete {
        stats.skipped_complete_only = stats.skipped_complete_only.saturating_add(1);
        return Ok(Carve::Dropped);
    }
    let Some(sha256) = hash_range(run, hit.start, len, work)? else {
        return Ok(Carve::Stopped);
    };
    Ok(Carve::Kept(Box::new(carved_data(
        hit, len, complete, reason, sha256,
    ))))
}

/// The outcome of [`find_footer`].
enum FooterSearch {
    Found(u64),
    Absent,
    /// The run's stop (Ctrl-C or the time budget) ended the search.
    Stopped,
}

/// One footer search: the first footer that starts in
/// `[from, limit - footer.len()]` of a carve that may not run past
/// `extent_end`.
struct FooterQuery {
    from: u64,
    limit: u64,
    extent_end: u64,
}

/// The first footer that starts in `[from, limit - footer.len()]`, read in
/// windows that overlap by one byte less than the footer. D-498: the run's
/// stop is polled between windows.
///
/// D-620 (review R14): what a search learns is kept in `cursor`, so the
/// headers that follow read nothing again: every window is read whole, up to
/// the extent's end, even past the carve's limit; a window without a footer
/// moves `footer_clear` to its end, and the first footer seen is remembered
/// in `next_footer` until a header passes it. A run of headers whose footer
/// never comes costs one read per window, not one per header.
fn find_footer(
    run: &CustomRun<'_>,
    footer: &[u8],
    query: &FooterQuery,
    cursor: &mut Cursor,
    work: &mut [u8],
) -> Result<FooterSearch> {
    let flen = footer.len() as u64;
    let answer = |at: u64| {
        if at.saturating_add(flen) <= query.limit {
            FooterSearch::Found(at)
        } else {
            FooterSearch::Absent
        }
    };
    let from = query.from.max(cursor.footer_clear);
    match cursor.next_footer {
        // No footer starts in `[footer_clear, at)`, so `at` is the first one
        // from `from` on.
        Some(at) if at >= from => return Ok(answer(at)),
        Some(_) => cursor.next_footer = None,
        None => {}
    }
    let step = (work.len() as u64).saturating_sub(flen).max(1);
    let mut pos = from;
    while pos.saturating_add(flen) <= query.limit {
        if run.stop.check() {
            return Ok(FooterSearch::Stopped);
        }
        let read = usize::try_from(
            query
                .extent_end
                .max(query.limit)
                .saturating_sub(pos)
                .min(work.len() as u64),
        )
        .unwrap_or(0);
        let Some(window) = work.get_mut(..read) else {
            bail!("custom-signature footer buffer is too small");
        };
        read_exact_at(run.source, window, pos)
            .with_context(|| format!("cannot read the image at offset {pos}"))?;
        if let Some(rel) = memchr::memmem::find(window, footer) {
            let at = pos + rel as u64;
            cursor.footer_clear = cursor.footer_clear.max(pos);
            cursor.next_footer = Some(at);
            return Ok(answer(at));
        }
        // Every footer start below this point was searched.
        let window_end = pos.saturating_add(read as u64);
        cursor.footer_clear = cursor
            .footer_clear
            .max(window_end.saturating_sub(flen).saturating_add(1));
        if (read as u64) < work.len() as u64 {
            break;
        }
        pos = pos.saturating_add(step);
    }
    Ok(FooterSearch::Absent)
}

/// SHA-256 of `len` bytes from `start`; `None` when the run's stop ended
/// the read (D-498).
fn hash_range(
    run: &CustomRun<'_>,
    start: u64,
    len: u64,
    work: &mut [u8],
) -> Result<Option<String>> {
    let mut hasher = sha2::Sha256::new();
    let mut at = start;
    let mut left = len;
    while left > 0 {
        if run.stop.check() {
            return Ok(None);
        }
        let take = usize::try_from(left.min(work.len() as u64)).unwrap_or(work.len());
        let Some(chunk) = work.get_mut(..take) else {
            bail!("custom-signature hash buffer is empty");
        };
        if chunk.is_empty() {
            bail!("custom-signature hash buffer is empty");
        }
        read_exact_at(run.source, chunk, at)
            .with_context(|| format!("cannot read the image at offset {at}"))?;
        hasher.update(&*chunk);
        at = at.saturating_add(take as u64);
        left -= take as u64;
    }
    Ok(Some(hex(&hasher.finalize())))
}

fn carved_data(
    hit: &Hit<'_>,
    len: u64,
    complete: bool,
    reason: &'static str,
    sha256: String,
) -> CarvedData {
    let def = hit.def;
    let footer_check = match (&def.footer, complete) {
        (Some(_), true) => ValidationCheck::new("footer", Some(true), "custom footer found"),
        (Some(_), false) => ValidationCheck::new(
            "footer",
            Some(false),
            "custom footer not found; the carve is a prefix cut at the size limit",
        ),
        (None, _) => ValidationCheck::new(
            "footer",
            None,
            "no footer is defined; the carve is a prefix cut at the size limit",
        ),
    };
    let checks = vec![
        footer_check,
        ValidationCheck::new(
            "content_check",
            None,
            "custom signature: only the header and footer bytes were matched",
        ),
    ];
    let note = format!("custom signature `{}`", def.name);
    let validity = if complete {
        Validity::Structural
    } else {
        Validity::Partial
    };
    CarvedData {
        candidate: Candidate {
            offset: hit.start,
            extent_end: hit.extent_end,
            extent_id: hit.extent_id,
            kind: FileType::Custom,
        },
        payload: PayloadSpec::Range {
            offset: hit.start,
            len,
        },
        output_len: len,
        analysis: Analysis {
            end: usize::try_from(len).unwrap_or(usize::MAX),
            complete,
            score: CUSTOM_SCORE,
            width: None,
            height: None,
            notes: vec![note],
            repair_suffix: &[],
            integrity_checks: Vec::new(),
            validated_prefix: 0,
        },
        sha256,
        sha256_original: None,
        repaired: false,
        repair_suffix: Vec::new(),
        crop_repair: None,
        recovered_rows: None,
        total_rows: None,
        validation: Validation::Unverified,
        validity,
        tail_trimmed_bytes: 0,
        validation_notes: Vec::new(),
        validated_bytes: 0,
        validation_checks: checks,
        fragments: Vec::new(),
        checks: None,
        confidence: None,
        alternatives: None,
        join: None,
        join_alternatives: None,
        custom: Some(CustomCarve {
            name: def.name.clone(),
            extension: def.extension.clone(),
            reason,
        }),
    }
}

/// D-509 (review P-S5): hidden fuzz entry point for the custom-signature
/// pass. `text` is a signature file and `image` one extent of an image, so
/// the anchor walk, the footer search, the size limits and the hashing all
/// see hostile definitions and bytes. The first image byte picks
/// `--max-size` and `--max-truncated-size`, so short limits are reached too.
/// Returns the number of carves kept.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub fn fuzz_custom_signatures(text: &str, image: &[u8]) -> usize {
    use crate::image::fuzz_support::{MemSource, MAX_FUZZ_PAYLOAD};
    use crate::signatures::custom::parse;

    let image = image.get(..MAX_FUZZ_PAYLOAD).unwrap_or(image);
    let (Ok(defs), Some(&knob)) = (parse(text, "fuzz.toml"), image.first()) else {
        return 0;
    };
    let len = image.len() as u64;
    let opts = ScanOptions {
        min_size: 1,
        max_size: 1u64 << (u32::from(knob % 24) + 1),
        max_truncated_size: 1u64 << (u32::from(knob / 24 % 24) + 1),
        custom_signatures: Some(Arc::new(CustomSignatures {
            defs,
            path: "fuzz.toml".into(),
            sha256: String::new(),
        })),
        ..ScanOptions::default()
    };
    let source = MemSource::new(image.to_vec());
    let extents = [Extent { offset: 0, len }];
    let budget = Arc::new(MemoryBudget::new(64 * 1024 * 1024));
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let run = CustomRun {
        source: &source,
        candidates: &[],
        extents: &extents,
        volumes: &[],
        opts: &opts,
        budget: &budget,
        stop: &stop,
        signs: &SignsByHead::new(),
    };
    let mut records = HeldCharge::new(&budget);
    let carves = carve_custom(
        &run,
        &mut records,
        &mut ScanStats::default(),
        &mut Vec::new(),
    )
    .unwrap_or_else(|error| panic!("the custom-signature pass failed: {error:#}"));
    for carve in &carves {
        let end = carve.candidate.offset.saturating_add(carve.output_len);
        assert!(
            end <= len && carve.output_len > 0,
            "a custom carve leaves the image"
        );
    }
    drop(records);
    assert_eq!(
        *budget
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        0,
        "the custom-signature pass leaks --max-memory"
    );
    carves.len()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CountingSource {
        data: Vec<u8>,
        reads: AtomicU64,
    }

    impl ImageSource for CountingSource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if start >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    /// The carves (offset, length) of one pass over `image`, and its reads.
    fn custom_pass(sigs: &str, image: Vec<u8>) -> (Vec<(u64, u64)>, u64) {
        let len = image.len() as u64;
        let opts = ScanOptions {
            min_size: 1,
            custom_signatures: Some(Arc::new(CustomSignatures {
                defs: crate::signatures::custom::parse(sigs, "test.toml").unwrap(),
                path: "test.toml".into(),
                sha256: String::new(),
            })),
            ..ScanOptions::default()
        };
        let source = CountingSource {
            data: image,
            reads: AtomicU64::new(0),
        };
        let extents = [Extent { offset: 0, len }];
        let budget = Arc::new(MemoryBudget::new(64 * 1024 * 1024));
        let stop = Stop::never();
        let run = CustomRun {
            source: &source,
            candidates: &[],
            extents: &extents,
            volumes: &[],
            opts: &opts,
            budget: &budget,
            stop: &stop,
            signs: &SignsByHead::new(),
        };
        let mut records = HeldCharge::new(&budget);
        let carves = carve_custom(
            &run,
            &mut records,
            &mut ScanStats::default(),
            &mut Vec::new(),
        )
        .unwrap();
        let carves = carves
            .iter()
            .map(|carve| (carve.candidate.offset, carve.output_len))
            .collect();
        (carves, source.reads.load(Ordering::SeqCst))
    }

    /// D-620 (review R14): a run of headers whose required footer never
    /// comes reads the image about once, not once per header, and a footer
    /// past one carve's limit is still found for the next header that
    /// reaches it.
    #[test]
    fn d620_footer_search_reads_each_window_once() {
        let sigs = "[[signature]]\nname = \"aa\"\nextension = \"bin\"\nheader = \"41 41\"\n\
                    footer = \"42 42\"\nrequire-footer = true\nmax-size = \"64\"\n";
        // 20 000 overlapping headers and no footer.
        let (carves, reads) = custom_pass(sigs, vec![0x41; 20_000]);
        assert!(carves.is_empty());
        assert!(reads < 100, "{reads} reads for 20 000 headers");

        // Headers every 100 bytes; the footer behind the last one is past
        // the 64-byte limit of every header but the last.
        let mut image = vec![0u8; 1000];
        for at in (0..1000).step_by(100) {
            image[at..at + 2].copy_from_slice(b"AA");
        }
        image[950..952].copy_from_slice(b"BB");
        let (carves, reads) = custom_pass(sigs, image);
        assert_eq!(carves, vec![(900, 52)]);
        assert!(reads < 10, "{reads} reads");
    }

    /// D-509: the fuzz entry point runs the pass over overlapping anchors,
    /// a footer that never comes, a header at the very end and tiny limits.
    #[test]
    fn d509_custom_pass_fuzz_entry_carves_inside_the_image() {
        let sigs = "[[signature]]\nname = \"aa\"\nextension = \"bin\"\nheader = \"41 41\"\n\
                    footer = \"42 42\"\nmax-size = \"1K\"\n\n[[signature]]\nname = \"end\"\nextension = \"e\"\n\
                    header = \"43 44\"\nheader-offset = 3\nrequire-footer = true\n\
                    footer = \"45 46\"\nmax-size = \"64\"\n";
        let mut kept = 0;
        for knob in [0u8, 7, 23, 100, 255] {
            let mut image = vec![knob];
            image.extend_from_slice(&[0x41; 300]);
            image.extend_from_slice(b"BBxyzCDEF");
            image.extend_from_slice(&[0x00; 50]);
            image.extend_from_slice(b"CD");
            kept += fuzz_custom_signatures(sigs, &image);
        }
        assert!(kept > 0);
        assert_eq!(fuzz_custom_signatures("not toml", &[1, 2, 3]), 0);
        assert_eq!(fuzz_custom_signatures(sigs, &[]), 0);
    }
}
