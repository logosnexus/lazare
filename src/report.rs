use crate::fs::FsInfo;
use crate::scan::{CarvedFile, ScanReport, SyncMode};
use crate::util::{create_private_temp, publish_file, sync_parent};
use anyhow::{Context, Result};
use serde::ser::{Error as _, SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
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
    let value = ReportJson::new(report, schema)
        .with_context(|| format!("cannot serialize JSON report '{}'", path.display()))?;
    write_json_atomic(path, &value, sync)
}

/// The report as one JSON object, its keys sorted as in a [`Value`].
///
/// D-814: the lists that can be long are written row by row. The [`Value`] of
/// a whole report took more than 5 KiB per file, outside `--max-memory`.
struct ReportJson<'a> {
    report: &'a ScanReport,
    /// The report with these lists empty.
    head: Map<String, Value>,
    schema: u8,
}

impl<'a> ReportJson<'a> {
    fn new(report: &'a ScanReport, schema: u8) -> serde_json::Result<Self> {
        let mut head = object(&without_rows(report))?;
        if schema == 1 {
            strip_v2_fields(&mut head);
        }
        Ok(Self {
            report,
            head,
            schema,
        })
    }
}

impl Serialize for ReportJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let report = self.report;
        let as_is: fn(&mut Map<String, Value>) = |_| {};
        let strip: fn(&mut Map<String, Value>) = match self.schema {
            1 => strip_v2_file_fields,
            _ => as_is,
        };
        let mut map = serializer.serialize_map(Some(self.head.len()))?;
        for (key, value) in &self.head {
            match (key.as_str(), value, &report.filesystem) {
                ("files", ..) => map.serialize_entry(key, &Rows(&report.files, strip))?,
                ("regions", ..) => map.serialize_entry(key, &Rows(&report.regions, as_is))?,
                ("unreadable_regions", ..) => {
                    map.serialize_entry(key, &Rows(&report.unreadable_regions, as_is))?;
                }
                ("filesystem", Value::Object(head), Some(volume)) => {
                    map.serialize_entry(key, &VolumeJson { volume, head })?;
                }
                _ => map.serialize_entry(key, value)?,
            }
        }
        map.end()
    }
}

/// The report's volume, its free extents written row by row (D-814).
struct VolumeJson<'a> {
    volume: &'a FsInfo,
    head: &'a Map<String, Value>,
}

impl Serialize for VolumeJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.head.len()))?;
        for (key, value) in self.head {
            if key == "free_extents" {
                map.serialize_entry(key, &Rows(&self.volume.free_extents, |_| {}))?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

/// A list written one row at a time, each changed by the function first.
struct Rows<'a, T>(&'a [T], fn(&mut Map<String, Value>));

impl<T: Serialize> Serialize for Rows<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let Self(rows, change) = self;
        let mut list = serializer.serialize_seq(Some(rows.len()))?;
        for row in *rows {
            let mut row = object(row).map_err(S::Error::custom)?;
            change(&mut row);
            list.serialize_element(&row)?;
        }
        list.end()
    }
}

/// `item`, a struct, with its keys sorted.
fn object(item: &impl Serialize) -> serde_json::Result<Map<String, Value>> {
    match serde_json::to_value(item)? {
        Value::Object(map) => Ok(map),
        other => Err(serde_json::Error::custom(format!(
            "expected an object, got {other}"
        ))),
    }
}

/// A copy of `report` with the lists empty that [`ReportJson`] writes row by
/// row. Every field is named, so that a new one cannot be forgotten.
fn without_rows(report: &ScanReport) -> ScanReport {
    let volume = |fs: &FsInfo| FsInfo {
        free_extents: Vec::new(),
        fat_cache: None,
        kind: fs.kind,
        offset: fs.offset,
        length: fs.length,
        bytes_per_sector: fs.bytes_per_sector,
        sectors_per_cluster: fs.sectors_per_cluster,
        cluster_size: fs.cluster_size,
        data_start: fs.data_start,
        total_clusters: fs.total_clusters,
        free_clusters: fs.free_clusters,
        partition_index: fs.partition_index,
        partition_type: fs.partition_type.clone(),
        label: fs.label.clone(),
        details: fs.details.clone(),
        boot_at: fs.boot_at,
    };
    ScanReport {
        files: Vec::new(),
        regions: Vec::new(),
        unreadable_regions: Vec::new(),
        filesystem: report.filesystem.as_ref().map(volume),
        schema_version: report.schema_version,
        tool: report.tool.clone(),
        tool_info: report.tool_info.clone(),
        image: report.image.clone(),
        input: report.input.clone(),
        image_size: report.image_size,
        mode: report.mode.clone(),
        output_dir: report.output_dir.clone(),
        argv: report.argv.clone(),
        options: report.options.clone(),
        case_id: report.case_id.clone(),
        examiner: report.examiner.clone(),
        started_at: report.started_at.clone(),
        started_at_unix: report.started_at_unix,
        duration_ms: report.duration_ms,
        bytes_scanned: report.bytes_scanned,
        throughput_mib_s: report.throughput_mib_s,
        stats: report.stats.clone(),
        volumes: report.volumes.clone(),
        warnings: report.warnings.clone(),
        internal_errors: report.internal_errors.clone(),
        nondeterministic_stop: report.nondeterministic_stop,
        interrupted: report.interrupted,
    }
}

/// Take what schema 2 added to the report out of it, the file rows aside.
fn strip_v2_fields(report: &mut Map<String, Value>) {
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
        report.remove(key);
    }
    if let Some(stats) = report.get_mut("stats").and_then(|v| v.as_object_mut()) {
        stats.remove("internal_errors");
        stats.remove("skipped_verified_only");
        stats.remove("too_large_truncated");
        stats.remove("cleanup_failed");
        stats.remove("suppressed_zip_parts");
    }
}

/// Take what schema 2 added to a file row out of it.
fn strip_v2_file_fields(file: &mut Map<String, Value>) {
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
fn write_json_atomic(path: &Path, value: &impl Serialize, sync: SyncMode) -> Result<()> {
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
mod tests {
    use super::csv_escape;

    #[test]
    fn d206_schema_1_drops_the_confidence_score() {
        let mut row = serde_json::json!({"offset": 0, "confidence": 80, "alternatives": 2});
        if let Some(row) = row.as_object_mut() {
            super::strip_v2_file_fields(row);
        }
        assert_eq!(row, serde_json::json!({"offset": 0}));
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
