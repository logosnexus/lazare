use crate::scan::{CarvedFile, ScanReport, SyncMode};
use crate::util::{create_private_temp, publish_file, sync_parent};
use anyhow::{Context, Result};
use std::io::{BufWriter, Write};
use std::path::Path;

/// Write the JSON report atomically.
///
/// `schema` 1 removes the additive v2 fields (including all repair fields) so
/// existing consumers keep the exact schema-1 shape; `schema` 2 is the default.
pub fn write_json(report: &ScanReport, path: &Path, schema: u8) -> Result<()> {
    write_json_with_sync(report, path, schema, SyncMode::default())
}

/// Write the JSON report under the `--sync` durability policy (D-144, LZ-15):
/// unless `sync` is [`SyncMode::None`], the file is flushed before the rename
/// and its directory after it.
pub fn write_json_with_sync(
    report: &ScanReport,
    path: &Path,
    schema: u8,
    sync: SyncMode,
) -> Result<()> {
    ensure_parent(path)?;
    let mut value = serde_json::to_value(report)
        .with_context(|| format!("cannot serialize JSON report '{}'", path.display()))?;
    if schema == 1 {
        strip_v2_fields(&mut value);
    }
    write_json_atomic(path, &value, sync)
}

fn strip_v2_fields(value: &mut serde_json::Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    for key in [
        "schema_version",
        "tool_info",
        "input",
        "argv",
        "options",
        "case_id",
        "examiner",
        "started_at",
        "warnings",
        "volumes",
        "regions",
        "unreadable_regions",
        "nondeterministic_stop",
        "interrupted",
        "internal_errors",
    ] {
        obj.remove(key);
    }
    if let Some(stats) = obj.get_mut("stats").and_then(|v| v.as_object_mut()) {
        stats.remove("internal_errors");
        stats.remove("skipped_verified_only");
        stats.remove("too_large_truncated");
        stats.remove("cleanup_failed");
        stats.remove("suppressed_zip_parts");
    }
    if let Some(files) = obj.get_mut("files").and_then(|v| v.as_array_mut()) {
        for file in files {
            let Some(file) = file.as_object_mut() else {
                continue;
            };
            for key in [
                "validation",
                "validity",
                "validity_reason",
                "tail_trimmed_bytes",
                "aligned",
                "nested_in",
                "sha256_output",
                "repair_validated",
                "recovered_rows",
                "total_rows",
                "recovered_fraction",
                "validated_bytes",
                "checks",
                "fragment_checks",
                "lba",
                "cluster",
                "partition_index",
                "extent_id",
                "allocated",
                "source",
                "fragments",
                "sha256_original",
                "alternatives",
                // D-206: a fragment, image or index score is schema 2 only.
                "confidence",
                "join",
                "join_alternatives",
                "original_name",
                "mtime",
                "contiguous_assumed",
                "overwritten_clusters",
                "metadata_notes",
                "sparse_bytes",
                "signature",
            ] {
                file.remove(key);
            }
        }
    }
}

/// One compact JSON object per carved file, then a closing summary object
/// (`scan --json`, NDJSON). The lines come from the final report, so they are
/// exactly its `files[]`, including free-stream and metadata results.
pub fn ndjson_lines(report: &ScanReport) -> Vec<String> {
    let mut lines: Vec<String> = report
        .files
        .iter()
        .map(|file| {
            let mut line = serde_json::json!({
                "event": "finding",
                "seq": file.seq,
                "type": file.file_type.label(),
                "offset": file.offset,
                "size": file.size,
                "sha256": file.sha256,
                "validity": file.validity.as_str(),
                "status": file.status,
                "score": file.score,
                "repaired": file.repaired,
                "path": file.path,
            });
            // D-412: only a custom carve names its signature.
            if let (Some(name), Some(obj)) = (&file.signature, line.as_object_mut()) {
                obj.insert("signature".into(), name.clone().into());
            }
            line.to_string()
        })
        .collect();
    lines.push(
        serde_json::json!({
            "event": "summary",
            "files": report.files.len(),
            "bytes_scanned": report.bytes_scanned,
            "duration_ms": report.duration_ms,
            "interrupted": report.interrupted,
            "output_dir": report.output_dir,
        })
        .to_string(),
    );
    lines
}

/// Write the CSV report.  Existing columns keep their order; new columns are
/// appended so spreadsheets written for schema 1 can still read the prefix.
///
/// D-143 (LZ-06): the report is written to a private temporary file and
/// renamed into place, like the JSON report, so an existing symlink at the
/// report path is replaced rather than followed.
pub fn write_csv(report: &ScanReport, path: &Path) -> Result<()> {
    write_csv_with_sync(report, path, SyncMode::default())
}

/// Write the CSV report under the `--sync` durability policy (D-144, LZ-15).
pub fn write_csv_with_sync(report: &ScanReport, path: &Path, sync: SyncMode) -> Result<()> {
    ensure_parent(path)?;
    let (tmp, file) = create_private_temp(path)?;
    let mut w = BufWriter::new(file);
    let written = write_csv_rows(report, &mut w)
        .and_then(|()| w.flush().map_err(anyhow::Error::from))
        .and_then(|()| flush_report(w.get_ref(), sync))
        .with_context(|| format!("cannot write CSV report '{}'", tmp.display()));
    drop(w);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    publish_report(&tmp, path, sync)
}

/// D-144 (LZ-15): flush a finished report before it is renamed into place.
fn flush_report(file: &std::fs::File, sync: SyncMode) -> Result<()> {
    if sync != SyncMode::None {
        file.sync_all()?;
    }
    Ok(())
}

/// Rename a finished report into place and, under `--sync`, flush its
/// directory so the new name survives a power loss (D-143, D-144).
pub(crate) fn publish_report(tmp: &Path, path: &Path, sync: SyncMode) -> Result<()> {
    if let Err(error) = publish_file(tmp, path) {
        let _ = std::fs::remove_file(tmp);
        return Err(error);
    }
    if sync != SyncMode::None {
        sync_parent(path)?;
    }
    Ok(())
}

fn write_csv_rows(report: &ScanReport, w: &mut impl Write) -> Result<()> {
    writeln!(
        w,
        "seq,type,offset,size,carved_size,sha256,status,score,width,height,repaired,path,notes,\
         validation,validated_bytes,lba,cluster,partition_index,extent_id,allocated,source,fragments,\
         validity,sha256_original,alternatives,signature"
    )?;
    for f in &report.files {
        writeln!(
            w,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            f.seq,
            f.file_type.ext(),
            f.offset,
            f.size,
            f.carved_size,
            f.sha256,
            status_text(f),
            f.score,
            f.width.map(|v| v.to_string()).unwrap_or_default(),
            f.height.map(|v| v.to_string()).unwrap_or_default(),
            f.repaired,
            csv_escape(&f.path),
            csv_escape(&f.notes.join("; ")),
            validation_text(f),
            f.validated_bytes,
            f.lba,
            f.cluster.map(|v| v.to_string()).unwrap_or_default(),
            f.partition_index.map(|v| v.to_string()).unwrap_or_default(),
            f.extent_id,
            f.allocated.map(|v| v.to_string()).unwrap_or_default(),
            csv_escape(&f.source),
            csv_escape(
                &f.fragments
                    .iter()
                    .map(|fr| format!("{}+{}", fr.offset, fr.len))
                    .collect::<Vec<_>>()
                    .join(";")
            ),
            f.validity.as_str(),
            f.sha256_original.as_deref().unwrap_or_default(),
            f.alternatives.map(|v| v.to_string()).unwrap_or_default(),
            csv_escape(f.signature.as_deref().unwrap_or_default())
        )?;
    }
    Ok(())
}

/// Serialize `value` into a temporary file next to `path`, then publish it.
///
/// `serde_json::to_writer_pretty` writes through a small `BufWriter`; the
/// previous `to_vec_pretty` kept a second full copy of a potentially very
/// large report in memory until the write finished (H-42/P16).
fn write_json_atomic(path: &Path, value: &serde_json::Value, sync: SyncMode) -> Result<()> {
    // H-58: the report shares the private temporary-file rule; a planted
    // symlink at a guessed report temp name is never followed.
    let (tmp, file) = create_private_temp(path)?;
    let mut writer = BufWriter::new(file);
    let serialized = serde_json::to_writer_pretty(&mut writer, value)
        .with_context(|| format!("cannot serialize JSON report '{}'", path.display()));
    let flushed = writer
        .flush()
        .map_err(anyhow::Error::from)
        .and_then(|()| flush_report(writer.get_ref(), sync))
        .with_context(|| format!("cannot flush temporary report '{}'", tmp.display()));
    drop(writer);
    if let Err(error) = serialized.and(flushed) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    // D-143 (LZ-07): rename replaces the old report atomically on every
    // platform; removing it first could lose both copies on a crash.
    publish_report(&tmp, path, sync)
}

fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            // D-205: the report directory gets the same owner-only mode as
            // every other directory a run creates.
            crate::util::create_output_dir_all(parent).with_context(|| {
                format!("cannot create report directory '{}'", parent.display())
            })?;
        }
    }
    Ok(())
}

fn status_text(f: &CarvedFile) -> &'static str {
    use crate::signatures::Status;
    match f.status {
        Status::Complete => "complete",
        Status::Truncated => "truncated",
        Status::Repaired => "repaired",
    }
}

fn validation_text(f: &CarvedFile) -> &'static str {
    use crate::signatures::Validation;
    match f.validation {
        Validation::Structure => "structure",
        Validation::Decoded => "decoded",
        Validation::Partial => "partial",
        Validation::Unverified => "unverified",
    }
}

/// Quote a text cell for RFC 4180. D-143/D-144 (LZ-06, LZ-17): a cell that a
/// spreadsheet would read as a formula (it starts with `=`, `+`, `-` or `@`
/// after any leading whitespace, or with a tab or a carriage return) gets a
/// leading `'` and is quoted, the OWASP CSV-injection rule. Numeric columns
/// are written without this function.
fn csv_escape(s: &str) -> String {
    // D-144 (LZ-17): some spreadsheets trim leading whitespace before they
    // decide whether a cell is a formula, so look past it.
    let formula = s
        .trim_start_matches([' ', '\t', '\r', '\n'])
        .starts_with(['=', '+', '-', '@'])
        || s.starts_with(['\t', '\r']);
    if formula {
        format!("\"'{}\"", s.replace('"', "\"\""))
    } else if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::csv_escape;

    #[test]
    fn d206_schema_1_drops_the_confidence_score() {
        let mut value = serde_json::json!({
            "stats": {"candidates": 1},
            "files": [{"offset": 0, "confidence": 80, "alternatives": 2}],
        });
        super::strip_v2_fields(&mut value);
        let file = &value["files"][0];
        assert!(file.get("confidence").is_none(), "{value}");
        assert!(file.get("alternatives").is_none(), "{value}");
        assert_eq!(file["offset"], 0);
    }

    #[test]
    fn d143_csv_cells_that_look_like_formulas_are_neutralised() {
        assert_eq!(
            csv_escape("=HYPERLINK(\"x\")"),
            "\"'=HYPERLINK(\"\"x\"\")\""
        );
        for lead in ["+1", "-1", "@SUM(A1)", "\tx", "\rx"] {
            let cell = csv_escape(lead);
            assert!(cell.starts_with("\"'"), "{lead:?} -> {cell:?}");
        }
        assert_eq!(csv_escape("00001_jpg_0.jpg"), "00001_jpg_0.jpg");
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("RAR =x"), "RAR =x");
    }

    #[test]
    fn d144_csv_formula_check_looks_past_leading_whitespace() {
        for lead in [" =cmd", "\n=cmd", " \t@SUM(A1)", "\r\n+1", "  -1"] {
            let cell = csv_escape(lead);
            assert!(cell.starts_with("\"'"), "{lead:?} -> {cell:?}");
        }
        assert_eq!(csv_escape(" plain"), " plain");
        assert_eq!(csv_escape("\nplain"), "\"\nplain\"");
    }
}
