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
}

/// The two read buffers of the pass.
struct Buffers {
    scan: Vec<u8>,
    work: Vec<u8>,
}

/// Run the pass; returns the carves to publish after the built-in ones.
pub(super) fn carve_custom(
    run: &CustomRun<'_>,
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
        done: 0,
        out: Vec::new(),
        status: &status,
    };
    for (extent_id, extent) in run.extents.iter().enumerate() {
        if run.stop.check() || pass.limit_hit {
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
        while pos < end {
            if self.run.stop.check() || self.limit_hit {
                return Ok(());
            }
            let left = end - pos;
            let step = usize::try_from(left.min(WINDOW as u64)).unwrap_or(WINDOW);
            let read = usize::try_from(left.min((WINDOW + self.overlap) as u64)).unwrap_or(step);
            let Some(window) = buffers.scan.get_mut(..read) else {
                bail!("custom-signature scan buffer is too small");
            };
            read_exact_at(self.run.source, window, pos)
                .with_context(|| format!("cannot read the image at offset {pos}"))?;
            for (index, def) in self.sigs.defs.iter().enumerate() {
                let starts: Vec<usize> = buffers
                    .scan
                    .get(..read)
                    .map(|w| {
                        memchr::memmem::find_iter(w, &def.anchor)
                            .take_while(|rel| *rel < step)
                            .collect()
                    })
                    .unwrap_or_default();
                for rel in starts {
                    let header_ok = buffers
                        .scan
                        .get(rel..read)
                        .is_some_and(|bytes| def.header_matches(bytes));
                    if !header_ok {
                        continue;
                    }
                    let at = pos + rel as u64;
                    let Some(start) = at.checked_sub(def.header_offset) else {
                        continue;
                    };
                    let Some(cursor) = cursors.get_mut(index) else {
                        continue;
                    };
                    if start < extent.offset || start < cursor.next_free {
                        continue;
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
                    if let Some(data) = carve_one(self.run, &hit, cursor, &mut buffers.work, stats)?
                    {
                        self.out.push(data);
                    }
                }
            }
            pos += step as u64;
            self.done = self.done.saturating_add(step as u64);
            self.status.update_status(self.done, self.out.len() as u64);
        }
        Ok(())
    }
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

/// Decide the end of one carve and hash it. `None` when the carve is not
/// kept (no required footer, too small, `--complete-only`).
fn carve_one(
    run: &CustomRun<'_>,
    hit: &Hit<'_>,
    cursor: &mut Cursor,
    work: &mut [u8],
    stats: &mut ScanStats,
) -> Result<Option<CarvedData>> {
    let def = hit.def;
    let opts = run.opts;
    let longest = def.max_size.min(opts.max_size.max(1));
    let limit = hit.start.saturating_add(longest).min(hit.extent_end);
    let header_end = hit.at.saturating_add(def.header.len() as u64);
    let footer_end = match &def.footer {
        Some(footer) => {
            let from = header_end.max(cursor.footer_clear);
            let found = find_footer(run.source, footer, from, limit, work)?;
            if found.is_none() {
                // Every footer start below this point was searched.
                cursor.footer_clear = limit
                    .saturating_sub(footer.len() as u64)
                    .saturating_add(1)
                    .max(cursor.footer_clear);
            }
            found.map(|at| at.saturating_add(footer.len() as u64))
        }
        None => None,
    };
    let (end, complete, reason) = match footer_end {
        Some(end) => (end, true, "custom_footer_found"),
        None if def.require_footer => {
            stats.rejected = stats.rejected.saturating_add(1);
            return Ok(None);
        }
        None => {
            let cut = hit
                .start
                .saturating_add(opts.max_truncated_size.max(1))
                .min(limit)
                .max(header_end.min(limit));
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
    if len < opts.min_size {
        stats.below_min_size = stats.below_min_size.saturating_add(1);
        return Ok(None);
    }
    if opts.complete_only && !complete {
        stats.skipped_complete_only = stats.skipped_complete_only.saturating_add(1);
        return Ok(None);
    }
    let sha256 = hash_range(run.source, hit.start, len, work)?;
    Ok(Some(carved_data(hit, len, complete, reason, sha256)))
}

/// The first footer that starts in `[from, limit - footer.len()]`, read in
/// windows that overlap by one byte less than the footer.
fn find_footer(
    source: &dyn ImageSource,
    footer: &[u8],
    from: u64,
    limit: u64,
    work: &mut [u8],
) -> Result<Option<u64>> {
    let flen = footer.len() as u64;
    let step = (work.len() as u64).saturating_sub(flen).max(1);
    let mut pos = from;
    while pos.saturating_add(flen) <= limit {
        let read = usize::try_from((limit - pos).min(work.len() as u64)).unwrap_or(0);
        let Some(window) = work.get_mut(..read) else {
            bail!("custom-signature footer buffer is too small");
        };
        read_exact_at(source, window, pos)
            .with_context(|| format!("cannot read the image at offset {pos}"))?;
        if let Some(rel) = memchr::memmem::find(window, footer) {
            return Ok(Some(pos + rel as u64));
        }
        if (read as u64) < work.len() as u64 {
            break;
        }
        pos = pos.saturating_add(step);
    }
    Ok(None)
}

fn hash_range(source: &dyn ImageSource, start: u64, len: u64, work: &mut [u8]) -> Result<String> {
    let mut hasher = sha2::Sha256::new();
    let mut at = start;
    let mut left = len;
    while left > 0 {
        let take = usize::try_from(left.min(work.len() as u64)).unwrap_or(work.len());
        let Some(chunk) = work.get_mut(..take) else {
            bail!("custom-signature hash buffer is empty");
        };
        if chunk.is_empty() {
            bail!("custom-signature hash buffer is empty");
        }
        read_exact_at(source, chunk, at)
            .with_context(|| format!("cannot read the image at offset {at}"))?;
        hasher.update(&*chunk);
        at = at.saturating_add(take as u64);
        left -= take as u64;
    }
    Ok(hex(&hasher.finalize()))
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
        repair_replacement: None,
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
