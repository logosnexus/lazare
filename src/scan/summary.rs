//! Console presentation of a finished scan through `crate::ui`.

use super::*;

/// `-vv`: one line per header hit, from the sorted candidate list after the
/// scan, never from inside the parallel loop.
pub(super) fn announce_signature_matches(candidates: &[Candidate]) {
    if !crate::ui::debug_enabled() {
        return;
    }
    for candidate in candidates {
        crate::ui::debug(format_args!(
            "signature match: {} header at offset {} (0x{:x})",
            candidate.kind.label(),
            candidate.offset,
            candidate.offset
        ));
    }
}

/// The UI's view of one published file.
pub(super) fn ui_finding(record: &CarvedFile) -> crate::ui::Finding {
    crate::ui::Finding {
        kind: record.file_type.label().to_string(),
        offset: record.offset,
        size: record.size,
        validity: record.validity.as_str().to_string(),
        path: record.path.clone(),
    }
}

/// One row of the results table: the files of `kind` by validity class.
fn type_row(report: &ScanReport, kind: FileType) -> Option<crate::ui::TypeRow> {
    let files: Vec<&CarvedFile> = report
        .files
        .iter()
        .filter(|f| f.file_type == kind)
        .collect();
    if files.is_empty() {
        return None;
    }
    let count = |validity| files.iter().filter(|f| f.validity == validity).count();
    Some(crate::ui::TypeRow {
        kind: kind.label().to_string(),
        files: files.len(),
        verified: count(Validity::Verified),
        structural: count(Validity::Structural),
        suspect: count(Validity::Suspect),
        partial: count(Validity::Partial),
        repaired: count(Validity::Repaired),
        // D-744 (review N19): a metadata row's size is the declared size a
        // crafted image controls; a plain sum overflows (and panics with
        // overflow checks on) before the reports are written.
        bytes: total_size(files.iter().copied()),
    })
}

/// Show the results table (one row per file type) and its legend on stderr.
/// Prints nothing until the UI is initialised (the CLI does that).
pub fn print_results(report: &ScanReport) {
    if report.files.is_empty() {
        crate::ui::info(format_args!("No files were carved."));
        return;
    }
    let rows: Vec<crate::ui::TypeRow> = FileType::all()
        .into_iter()
        .chain([FileType::Custom])
        .filter_map(|kind| type_row(report, kind))
        .collect();
    crate::ui::results_table(rows);
}

/// The rows of the closing block: elapsed time, bytes scanned, files
/// recovered, output path (and the candidate accounting).
fn footer_rows(report: &ScanReport) -> Vec<crate::ui::Row> {
    use crate::ui::{Row, Tone};
    let stats = &report.stats;
    let (status, tone) = if report.interrupted {
        ("interrupted (Ctrl+C): the report is partial", Tone::Warn)
    } else if report.warnings.iter().any(Warning::incomplete) {
        (
            "incomplete: evidence may be missing (see the warnings)",
            Tone::Warn,
        )
    } else {
        ("finished", Tone::Good)
    };
    let mut rows = vec![
        Row::new("Status", status).toned(tone),
        Row::new(
            "Elapsed",
            crate::util::human_duration(u128::from(report.duration_ms)),
        ),
        Row::new(
            "Scanned",
            format!(
                "{} in {} extent(s) [{}] at {:.1} MiB/s",
                human_size(report.bytes_scanned),
                stats.extents,
                report.mode,
                report.throughput_mib_s
            ),
        ),
        Row::new(
            "Candidates",
            format!(
                "{} examined | {} carved | {} rejected",
                stats.candidates, stats.carved, stats.rejected
            ),
        ),
    ];
    // Only the filters that removed something; zeros are noise.
    let filtered: Vec<String> = [
        ("min-size", stats.below_min_size),
        ("min-score", stats.below_min_score),
        ("complete-only", stats.skipped_complete_only),
        ("verified-only", stats.skipped_verified_only),
        ("too-large-truncated", stats.too_large_truncated),
        ("duplicate-hash", stats.duplicate_hashes),
        ("nested", stats.suppressed_nested),
        ("zip-parts", stats.suppressed_zip_parts),
    ]
    .iter()
    .filter(|(_, count)| *count > 0)
    .map(|(name, count)| format!("{name}={count}"))
    .collect();
    if !filtered.is_empty() {
        rows.push(Row::new("Filtered", filtered.join(" ")));
    }
    let bytes = total_size(report.files.iter());
    let recovered = Row::new(
        "Recovered",
        format!("{} file(s), {}", report.files.len(), human_size(bytes)),
    );
    rows.push(if report.files.is_empty() {
        recovered
    } else {
        recovered.toned(Tone::Good)
    });
    rows.push(Row::new("Output", report.output_dir.clone()));
    rows
}

/// Show the closing block and the `ending @` line on stderr.
pub fn print_footer(report: &ScanReport) {
    crate::ui::footer(footer_rows(report));
}

/// Print the results table followed by the closing block.
///
/// The CLI calls [`print_results`] and [`print_footer`] separately so the
/// report lines can sit between them; this is the two in one call. The output
/// goes to stderr through [`crate::ui`] and appears only once that is
/// initialised.
pub fn print_summary(report: &ScanReport) {
    print_results(report);
    print_footer(report);
}

/// Show every file of `report` that was not announced while it was written
/// (merged free-stream results, metadata recoveries), so the list of `[+]`
/// lines always equals the report.
pub fn announce_remaining_findings(report: &ScanReport) {
    let all: Vec<crate::ui::Finding> = report.files.iter().map(ui_finding).collect();
    crate::ui::findings_not_shown(&all);
}

/// D-744 (review N19): the bytes of `files`, saturating at `u64::MAX`.
pub(super) fn total_size<'a>(files: impl Iterator<Item = &'a CarvedFile>) -> u64 {
    files.fold(0u64, |sum, file| sum.saturating_add(file.size))
}
