//! Repair planning and revalidation for `--repair` (H-21, external H-04).
//!
//! A truncated candidate is only labelled `repaired` after the reconstructed
//! bytes pass the deep validator in both `--validate` modes. PDF repair rebuilds
//! a classic xref table and trailer from the object headers and catalog found
//! in the salvaged prefix. PNG and JPEG repair crop the payload to the rows
//! actually present in the prefix, so no pixel is invented by a decoder.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{
    analyze_with_limits_meter,
    repair_image::{crop_jpeg, crop_png},
    validate_deep_detail_meter, validate_pdf_repair_detail_meter, Analysis, FileType, Need,
    PdfEofMode, Validation, ValidationDetail, ValidationLimits, WorkExhausted, WorkMeter,
};
use std::collections::HashMap;

const MAX_REPAIR_OBJECTS: usize = 1_000_000;
const MAX_OBJECT_BODY: usize = 64 * 1024;
const MAX_XREF_OFFSET: u64 = 9_999_999_999;

/// Why a repair plan or revalidation did not produce a repaired file.
pub(crate) enum RepairError {
    /// No honest repair is possible; the caller keeps the truncated bytes.
    Rejected(String),
    /// The per-candidate work budget ended the attempt (H-44). The scanner
    /// reports `WORK_LIMIT`, not a silent repair failure.
    WorkExhausted,
}

impl From<String> for RepairError {
    fn from(reason: String) -> Self {
        Self::Rejected(reason)
    }
}

impl From<&str> for RepairError {
    fn from(reason: &str) -> Self {
        Self::Rejected(reason.to_string())
    }
}

impl From<WorkExhausted> for RepairError {
    fn from(_: WorkExhausted) -> Self {
        Self::WorkExhausted
    }
}

/// The bytes a repair will emit and the row coverage it claims.
#[derive(Debug)]
pub(crate) struct RepairPlan {
    /// Bytes appended to the carved prefix (PDF only).
    pub suffix: Vec<u8>,
    /// Complete replacement bytes for a PNG/JPEG crop; `None` for PDF.
    pub replacement: Option<Vec<u8>>,
    /// Rows kept by a PNG/JPEG crop, reported only for a successful repair.
    pub recovered_rows: Option<u32>,
    /// Row count declared by the original header (PNG height or JPEG MCU rows).
    pub total_rows: Option<u32>,
}

/// The result of a repair that passed its revalidation checks.
#[derive(Debug)]
pub(crate) struct ValidatedRepair {
    pub analysis: Analysis,
    pub detail: ValidationDetail,
    pub note: String,
}

/// Build the repair for `data`.
///
/// An `Err` means no honest repair is possible; the caller keeps the original
/// truncated bytes and records `repair attempted, not validated`.
pub(crate) fn build_plan(
    kind: FileType,
    data: &[u8],
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<RepairPlan, RepairError> {
    match kind {
        FileType::Jpeg => {
            let crop = crop_jpeg(data, limits).map_err(RepairError::Rejected)?;
            Ok(RepairPlan {
                suffix: Vec::new(),
                replacement: Some(crop.output),
                recovered_rows: Some(crop.recovered_rows),
                total_rows: Some(crop.total_rows),
            })
        }
        FileType::Png => {
            let crop = crop_png(data, limits).map_err(RepairError::Rejected)?;
            Ok(RepairPlan {
                suffix: Vec::new(),
                replacement: Some(crop.output),
                recovered_rows: Some(crop.recovered_rows),
                total_rows: Some(crop.total_rows),
            })
        }
        FileType::Pdf => Ok(RepairPlan {
            suffix: build_pdf_suffix(data, limits, work)?,
            replacement: None,
            recovered_rows: None,
            total_rows: None,
        }),
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip => {
            let rebuilt = super::zip::build_repair(kind, data, limits, work)??;
            Ok(RepairPlan {
                suffix: Vec::new(),
                replacement: Some(rebuilt),
                recovered_rows: None,
                total_rows: None,
            })
        }
        // D-137: a cut database is missing pages that its b-trees point at;
        // there is nothing honest to append.
        FileType::Sqlite => Err(RepairError::Rejected(
            "SQLite repair is not supported: missing pages cannot be rebuilt".into(),
        )),
        // D-142: a cut MP4 loses the sample index or media it points at, and
        // Lazare cannot decompress RAR data to rebuild an archive honestly.
        FileType::Mp4 => Err(RepairError::Rejected(
            "MP4 repair is not supported: the sample index cannot be rebuilt".into(),
        )),
        FileType::Rar => Err(RepairError::Rejected("RAR repair is not supported".into())),
        FileType::Custom => Err(RepairError::Rejected(
            "custom signatures are not repaired".into(),
        )),
    }
}

/// Analyze a reconstructed file with the caller's validator budget.
fn analyze_repair(
    kind: FileType,
    data: &[u8],
    pdf_mode: PdfEofMode,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<Need, WorkExhausted> {
    // The repair analysis step must use the caller's decode budget too; the
    // deep revalidation below already does (H-40/L9).
    Ok(analyze_with_limits_meter(
        kind, data, true, pdf_mode, limits, work,
    ))
}

/// Validate a reconstructed file. The caller supplies the complete bytes;
/// `data` is never written unless this succeeds.
pub(crate) fn validate(
    kind: FileType,
    data: &[u8],
    limits: ValidationLimits,
    pdf_mode: PdfEofMode,
    rows: Option<(u32, u32)>,
    work: Option<&WorkMeter>,
) -> Result<ValidatedRepair, RepairError> {
    let analysis = match analyze_repair(kind, data, pdf_mode, limits, work)? {
        Need::Analyzed(analysis) if analysis.complete && analysis.end == data.len() => analysis,
        Need::Analyzed(analysis) => {
            return Err(RepairError::Rejected(format!(
                "repaired file parsed only {}/{} byte(s)",
                analysis.end,
                data.len()
            )))
        }
        Need::More => {
            return Err(RepairError::Rejected(
                "repaired file still needs more bytes".into(),
            ))
        }
        Need::Reject(reason) => {
            return Err(RepairError::Rejected(format!(
                "repaired file rejected: {reason}"
            )))
        }
        Need::WorkLimit => return Err(RepairError::WorkExhausted),
    };
    // External harness H-04 item 0: a repair changes output bytes, so both
    // validation modes require the same deep proof. `Unverified` is not a
    // proof: a mid-stream JPEG can decode with grey MCU rows invented by the
    // decoder, and the structural parser cannot see that.
    let detail = if kind == FileType::Pdf {
        // H-04 R2: a rebuilt xref/trailer is not a proof of repair when the
        // page tree was cut away. The stricter check is repair-only so the
        // ordinary validator's structural contract stays unchanged.
        validate_pdf_repair_detail_meter(data, &analysis, limits, work)?
    } else {
        validate_deep_detail_meter(kind, data, &analysis, limits, work)?
    };
    let accepted = detail.validation == Validation::Decoded;
    if !accepted {
        return Err(RepairError::Rejected(format!(
            "repaired file revalidated as {:?}",
            detail.validation
        )));
    }
    let note = match kind {
        FileType::Pdf => "repair rebuilt the xref/trailer and revalidated".to_string(),
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip => {
            "repair rebuilt the ZIP central directory from verified entries and revalidated"
                .to_string()
        }
        FileType::Sqlite | FileType::Mp4 | FileType::Rar | FileType::Custom => {
            "repair revalidated".to_string()
        }
        FileType::Jpeg | FileType::Png => match rows {
            Some((recovered, total)) => {
                format!("repair cropped to {recovered} of {total} rows")
            }
            None => "repair revalidated".to_string(),
        },
    };
    Ok(ValidatedRepair {
        analysis,
        detail,
        note,
    })
}

fn budget_objects(limits: ValidationLimits) -> usize {
    usize::try_from(limits.max_validator_memory)
        .unwrap_or(usize::MAX)
        .clamp(1, MAX_REPAIR_OBJECTS)
}

fn build_pdf_suffix(
    data: &[u8],
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<Vec<u8>, RepairError> {
    let max_objects = budget_objects(limits);
    let mut objects: HashMap<u64, (u16, usize)> = HashMap::new();
    for marker in memchr::memmem::find_iter(data, b" obj") {
        if let Some(meter) = work {
            meter.charge(16)?;
        }
        let Some((number, generation, offset)) = object_header(data, marker) else {
            continue;
        };
        if number == 0 {
            continue;
        }
        if !objects.contains_key(&number) && objects.len() >= max_objects {
            return Err("too many PDF objects to repair within the validator budget".into());
        }
        // Later headers win, matching incremental-update semantics.
        objects.insert(number, (generation, offset));
    }
    if objects.is_empty() {
        return Err("no PDF object headers in the salvaged prefix".into());
    }

    let mut ordered: Vec<(u64, u16, usize)> = objects
        .iter()
        .map(|(number, (generation, offset))| (*number, *generation, *offset))
        .collect();
    ordered.sort_unstable_by_key(|(number, _, _)| *number);

    let root = root_reference(data)
        .filter(|(number, _)| objects.contains_key(number))
        .or_else(|| catalog_object(data, &ordered))
        .ok_or_else(|| "no resolvable /Root or /Type /Catalog object".to_string())?;
    let max_object = ordered
        .last()
        .map(|(number, _, _)| *number)
        .unwrap_or_default();
    let size = max_object.max(root.0).saturating_add(1);
    if size > u64::try_from(max_objects.saturating_add(1)).unwrap_or(u64::MAX) {
        return Err("PDF /Size would exceed the validator budget".into());
    }
    let xref_offset = u64::try_from(data.len())
        .map_err(|_| "PDF prefix is too large to rebuild an xref".to_string())?;
    if xref_offset > MAX_XREF_OFFSET {
        return Err("PDF xref offset does not fit a classic xref entry".into());
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"xref\n0 ");
    out.extend_from_slice(size.to_string().as_bytes());
    out.extend_from_slice(b"\n0000000000 65535 f \n");
    for number in 1..size {
        match objects.get(&number) {
            Some((generation, offset)) => {
                let offset = u64::try_from(*offset).map_err(|_| {
                    "PDF object offset does not fit a classic xref entry".to_string()
                })?;
                if offset > MAX_XREF_OFFSET {
                    return Err("PDF object offset does not fit a classic xref entry".into());
                }
                out.extend_from_slice(format!("{offset:010} {generation:05} n \n").as_bytes());
            }
            None => out.extend_from_slice(b"0000000000 65535 f \n"),
        }
    }
    out.extend_from_slice(b"trailer\n<< /Size ");
    out.extend_from_slice(size.to_string().as_bytes());
    out.extend_from_slice(b" /Root ");
    out.extend_from_slice(format!("{} {} R", root.0, root.1).as_bytes());
    out.extend_from_slice(b" >>\nstartxref\n");
    out.extend_from_slice(format!("{xref_offset}\n%%EOF\n").as_bytes());
    if out.len() > max_objects.saturating_mul(24).saturating_add(1024) {
        return Err("rebuilt xref exceeds the validator budget".into());
    }
    Ok(out)
}

/// Parse `N G obj` where `marker` is the byte offset of b" obj".
fn object_header(data: &[u8], marker: usize) -> Option<(u64, u16, usize)> {
    let mut pos = marker;
    while pos > 0 && data.get(pos - 1).is_some_and(u8::is_ascii_whitespace) {
        pos -= 1;
    }
    let generation_end = pos;
    while pos > 0 && data.get(pos - 1).is_some_and(u8::is_ascii_digit) {
        pos -= 1;
    }
    if pos == generation_end {
        return None;
    }
    let generation = std::str::from_utf8(data.get(pos..generation_end)?)
        .ok()?
        .parse::<u16>()
        .ok()?;
    while pos > 0 && data.get(pos - 1).is_some_and(u8::is_ascii_whitespace) {
        pos -= 1;
    }
    let number_end = pos;
    while pos > 0 && data.get(pos - 1).is_some_and(u8::is_ascii_digit) {
        pos -= 1;
    }
    if pos == number_end || (pos > 0 && !data.get(pos - 1).is_some_and(u8::is_ascii_whitespace)) {
        return None;
    }
    let number = std::str::from_utf8(data.get(pos..number_end)?)
        .ok()?
        .parse::<u64>()
        .ok()?;
    Some((number, generation, pos))
}

/// Prefer a `/Root` already present in a surviving trailer.
fn root_reference(data: &[u8]) -> Option<(u64, u16)> {
    let mut found = None;
    for rel in memchr::memmem::find_iter(data, b"/Root") {
        let mut pos = skip_ws(data, rel + b"/Root".len());
        let Some((number, next)) = parse_uint(data, pos) else {
            continue;
        };
        pos = skip_ws(data, next);
        let Some((generation, next)) = parse_uint(data, pos) else {
            continue;
        };
        pos = skip_ws(data, next);
        if data.get(pos) == Some(&b'R') {
            if let Ok(generation) = u16::try_from(generation) {
                found = Some((number, generation));
            }
        }
    }
    found
}

fn catalog_object(data: &[u8], objects: &[(u64, u16, usize)]) -> Option<(u64, u16)> {
    let mut offsets: Vec<usize> = objects.iter().map(|(_, _, offset)| *offset).collect();
    // P13c: `ordered` is sorted by object number, not by offset, so sort the
    // offsets once and binary-search the next header. The old linear `find`
    // per object was quadratic when no /Root survived.
    offsets.sort_unstable();
    for (number, generation, offset) in objects {
        let next = offsets
            .get(offsets.partition_point(|candidate| candidate <= offset))
            .copied()
            .unwrap_or(data.len());
        let end = next
            .min(data.len())
            .min(offset.saturating_add(MAX_OBJECT_BODY));
        let body = data.get(*offset..end)?;
        if memchr::memmem::find(body, b"/Type /Catalog").is_some() {
            return Some((*number, *generation));
        }
    }
    None
}

fn skip_ws(data: &[u8], mut pos: usize) -> usize {
    while data.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }
    pos
}

fn parse_uint(data: &[u8], start: usize) -> Option<(u64, usize)> {
    let mut pos = start;
    while data.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
    }
    if pos == start {
        return None;
    }
    let value = std::str::from_utf8(data.get(start..pos)?)
        .ok()?
        .parse::<u64>()
        .ok()?;
    Some((value, pos))
}

#[cfg(test)]
// Test fixtures use fixed slices and expect valid layouts; the production
// repair path above remains subject to the deny list.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;

    fn chunk(typ: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(typ);
        out.extend_from_slice(data);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(typ);
        hasher.update(data);
        out.extend_from_slice(&hasher.finalize().to_be_bytes());
        out
    }

    /// A 1-pixel-wide RGBA PNG cut in the middle of a multi-row IDAT payload.
    fn truncated_png(rows: u32) -> Vec<u8> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&rows.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut raw = Vec::new();
        for row in 0..rows {
            raw.push(0);
            for column in 0..4u32 {
                raw.push((row.wrapping_mul(37) ^ column.wrapping_mul(11)) as u8);
            }
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&raw).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend_from_slice(&chunk(b"IHDR", &ihdr));
        out.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
        out.extend_from_slice(b"IDAT");
        out.extend_from_slice(&compressed[..compressed.len() * 3 / 4]);
        out
    }

    fn need_key(need: &Need) -> String {
        match need {
            Need::Analyzed(analysis) => {
                format!(
                    "analyzed end={} complete={}",
                    analysis.end, analysis.complete
                )
            }
            Need::More => "more".to_string(),
            Need::Reject(reason) => format!("reject {reason}"),
            Need::WorkLimit => "work_limit".to_string(),
        }
    }

    fn repaired_key(need: Result<Need, WorkExhausted>) -> String {
        match need {
            Ok(need) => need_key(&need),
            Err(WorkExhausted) => "work_limit".to_string(),
        }
    }

    #[test]
    fn repair_revalidation_uses_the_configured_validator_budget() {
        let data = truncated_png(1000);
        let small = ValidationLimits::new(256);
        let default = super::super::analyze(
            FileType::Png,
            &data,
            super::super::AnalyzeOptions::new(true, PdfEofMode::Smart),
        );
        let limited =
            super::super::analyze_with_limits(FileType::Png, &data, true, PdfEofMode::Smart, small);
        assert_ne!(
            need_key(&default),
            need_key(&limited),
            "fixture must make the default and the configured budget differ"
        );
        assert_eq!(
            repaired_key(analyze_repair(
                FileType::Png,
                &data,
                PdfEofMode::Smart,
                small,
                None
            )),
            need_key(&limited)
        );
    }
}
