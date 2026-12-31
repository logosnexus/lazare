//! Report data model of one scan: `ScanReport`, `CarvedFile`, `Warning`,
//! `ToolInfo`, `InputInfo` and the other serialized rows.

use super::*;

/// Report schema version emitted by this build.
pub const SCHEMA_VERSION: u8 = 2;

pub(super) fn push_input_warnings(input_info: &InputInfo, warnings: &mut Vec<Warning>) {
    if input_info.unchanged == Some(false) {
        warnings.push(Warning::new(
            "IMAGE_MODIFIED",
            "source image size or mtime changed during the scan",
        ));
    }
}

pub(super) fn build_input_info(
    image: &str,
    image_len: u64,
    image_identity: Option<&crate::io::SourceIdentity>,
    ctx: &ScanContext,
) -> InputInfo {
    let (size_after, modified_unix_after, readable) = match image_identity {
        Some(identity) => identity.current(),
        // Stdin has no backing path; the spool is controlled by this process.
        None => (image_len, ctx.image_mtime, true),
    };
    let physical_size = image_identity.map_or(
        ctx.input_physical_size.unwrap_or(image_len),
        crate::io::SourceIdentity::initial_size,
    );
    let physical_size_after = if image_identity.is_some() {
        size_after
    } else {
        physical_size
    };
    // Container logical capacity is fixed when the image is opened. Raw and
    // split sources have no separate physical layer, so their logical size
    // follows the backing files if those change during the run.
    let logical_size_after = if matches!(ctx.input_format.as_str(), "raw" | "split" | "stdin") {
        physical_size_after
    } else {
        image_len
    };
    let unchanged = image_identity.map(|identity| {
        readable
            && size_after == identity.initial_size()
            && modified_unix_after == identity.initial_mtime()
    });
    InputInfo {
        path: image.to_string(),
        size: image_len,
        sha256: ctx.image_sha256.clone(),
        modified_unix: ctx.image_mtime,
        size_after,
        modified_unix_after,
        unchanged,
        logical_size: image_len,
        logical_size_after,
        physical_size,
        physical_size_after,
        format: ctx.input_format.clone(),
        files: image_identity.map_or_else(Vec::new, |identity| identity.files().to_vec()),
    }
}

/// Run-specific metadata that is not a scanning option.
#[derive(Debug, Clone)]
pub struct ScanContext {
    /// Command-line arguments used for the run.
    pub argv: Vec<String>,
    /// Case identifier, if provided.
    pub case_id: Option<String>,
    /// Examiner name, if provided.
    pub examiner: Option<String>,
    /// SHA-256 of the input image before scan.
    pub image_sha256: Option<String>,
    /// Input image mtime (Unix seconds) before scan.
    pub image_mtime: Option<u64>,
    /// Resolved container format emitted in `input.format`.
    pub input_format: String,
    /// Physical backing size for sources without a `SourceIdentity` (stdin).
    pub input_physical_size: Option<u64>,
    /// Optional save/resume of the header-discovery result.
    pub session: crate::session::SessionSpec,
}

impl Default for ScanContext {
    fn default() -> Self {
        Self {
            argv: Vec::new(),
            case_id: None,
            examiner: None,
            image_sha256: None,
            image_mtime: None,
            input_format: "raw".into(),
            input_physical_size: None,
            session: crate::session::SessionSpec::default(),
        }
    }
}

/// Configuration/data structure.
#[derive(Debug, Clone, Serialize)]
pub struct ToolInfo {
    /// Name.
    pub name: String,
    /// Version string.
    pub version: String,
    /// Source commit hash, when known.
    pub commit: String,
    /// Rust compiler version used to build this binary.
    pub rustc: String,
    /// zlib back-end selected by flate2 at build time (H-62).
    pub inflate_backend: String,
}

/// D-144 (LZ-14): the build commit stored in the binary as one marker string,
/// `lazare-build-commit=<commit>`, so it can be read (`grep -a`) from a
/// binary that cannot be run on the host. `black_box` keeps the optimiser from copying
/// the short commit into instructions, which would split the marker.
pub(super) const BUILD_COMMIT_MARKER: &str =
    concat!("lazare-build-commit=", env!("LAZARE_GIT_COMMIT"), "\0");

pub(super) fn build_commit() -> &'static str {
    let marker = std::hint::black_box(BUILD_COMMIT_MARKER);
    marker
        .strip_prefix("lazare-build-commit=")
        .and_then(|rest| rest.strip_suffix('\0'))
        .filter(|commit| !commit.is_empty())
        .unwrap_or("unknown")
}

impl ToolInfo {
    /// H-62: the values are fixed at build time; `inflate_backend` comes from
    /// `Cargo.lock` through `build.rs`, so a report states which decoder made
    /// the corrupt-stream cut decisions.
    pub(super) fn current() -> Self {
        Self {
            name: "Lazare".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            commit: build_commit().into(),
            rustc: env!("LAZARE_RUSTC").into(),
            inflate_backend: format!(
                "miniz_oxide {} (flate2 {})",
                option_env!("LAZARE_MINIZ_OXIDE_VERSION").unwrap_or("unknown"),
                option_env!("LAZARE_FLATE2_VERSION").unwrap_or("unknown")
            ),
        }
    }
}

/// Configuration/data structure.
#[derive(Debug, Clone, Serialize)]
pub struct InputInfo {
    /// Path on disk.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256 digest.
    pub sha256: Option<String>,
    /// Modification time as Unix seconds.
    pub modified_unix: Option<u64>,
    /// Input size after scan, when rechecked.
    pub size_after: u64,
    /// Input mtime after scan, when rechecked.
    pub modified_unix_after: Option<u64>,
    /// Unknown for stdin, which has no stable backing path (H-25).
    pub unchanged: Option<bool>,
    /// Logical image bytes exposed by the container (H-25).
    pub logical_size: u64,
    /// Logical input size after scan, when rechecked.
    pub logical_size_after: u64,
    /// Sum of the physical bytes in the backing files (H-25).
    pub physical_size: u64,
    /// Physical input size after scan, when rechecked.
    pub physical_size_after: u64,
    /// Resolved container format, never `auto` (H-25).
    pub format: String,
    /// Backing files with their observed sizes and mtimes (H-25).
    pub files: Vec<crate::io::SourceFile>,
}

/// Configuration/data structure.
#[derive(Debug, Clone, Serialize)]
pub struct ReportOptions {
    /// File types enabled for this scan.
    pub types: Vec<String>,
    /// Scan mode (raw or filesystem-aware).
    pub mode: String,
    /// Smallest truncated or repaired file to write, in bytes.
    pub min_size: u64,
    /// Smallest complete file to write, in bytes (D-799).
    pub min_complete_size: u64,
    /// Maximum carved file size in bytes.
    pub max_size: u64,
    /// Maximum size for truncated/partial carvings in bytes.
    pub max_truncated_size: u64,
    /// Maximum working memory budget in bytes.
    pub max_memory: u64,
    /// Maximum bytes decoded by validators.
    pub max_decode_bytes: u64,
    /// H-05: authoritative name for the shared decode-validator budget.
    pub max_validator_memory: u64,
    /// Scan chunk size in bytes.
    pub chunk_size: u64,
    /// Number of worker threads (0 = auto).
    pub threads: usize,
    /// Minimum heuristic score to emit.
    pub min_score: u8,
    /// Whether repair attempts are enabled.
    pub repair: bool,
    /// Emit only complete files when true.
    pub complete_only: bool,
    /// Emit only files whose authoritative validity is verified.
    pub verified_only: bool,
    /// PDF EOF handling mode.
    pub pdf_eof: String,
    /// Whether to dedupe by content hash.
    pub dedupe_hashes: bool,
    /// Whether to suppress nested carvings.
    pub suppress_nested: bool,
    /// Validation mode.
    pub validate: ValidationMode,
    /// Alignment requirement in bytes.
    pub align: AlignMode,
    /// Partition selection mode.
    pub partition: String,
    /// Whether to include gaps between partitions.
    pub include_gaps: bool,
    /// Maximum number of candidates to process.
    pub max_candidates: u64,
    /// Maximum work units per candidate.
    pub max_work_per_candidate: u64,
    /// Maximum total output bytes.
    pub max_output: u64,
    /// Wall-clock time budget in milliseconds.
    pub time_budget_ms: u64,
    /// Effective `regions[]` detail cap (0 = unlimited; H-27).
    pub max_regions: u64,
    /// Whether fragment recovery is enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fragment_recovery: Option<bool>,
    /// Maximum fragment gap in bytes/clusters as configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_gap: Option<u64>,
    /// Maximum fragment candidates to consider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_frag_candidates: Option<u64>,
    /// Fragment recovery time limit in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frag_time_limit_ms: Option<u64>,
    /// Most fragments of one PNG chain (omitted unless above 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_fragments: Option<u64>,
    /// D-155 image reassembly was enabled (omitted otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_reassembly: Option<bool>,
    /// H-27 free-space stream pass was enabled (omitted otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_stream: Option<bool>,
    /// H-28/H-29 deleted-metadata pass was enabled (omitted otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<bool>,
    /// D-153 NTFS history sources the metadata pass read (omitted unless set).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata_history: Option<Vec<&'static str>>,
    /// D-828 search of free space for old records was enabled (omitted
    /// otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata_orphans: Option<bool>,
    /// D-156 index-guided reassembly was enabled (omitted otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_reassembly: Option<bool>,
    /// D-412: the `--signatures` file and its definitions (omitted otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_signatures: Option<crate::signatures::custom::CustomSignaturesReport>,
}

/// Configuration/data structure.
#[derive(Debug, Clone, Serialize)]
pub struct Fragment {
    /// Byte offset in the source image.
    pub offset: u64,
    /// Length in bytes.
    pub len: u64,
}

/// A structured report warning: a stable `code` plus a human message.
///
/// Codes that mean "the run did not read part of the image" make the CLI
/// exit with code 3 (finished but incomplete, see `docs/DECISIONS.md`).
#[derive(Debug, Clone, Serialize)]
pub struct Warning {
    /// Warning code.
    pub code: String,
    /// Human-readable message.
    pub message: String,
    /// `"info"` for a note (see [`INFO_CODES`]); omitted for a warning.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<&'static str>,
    /// Detected file type when the warning concerns one candidate (H-25).
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub file_type: Option<FileType>,
    /// Source offset of the candidate when applicable (H-25).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Candidate size when applicable (H-25).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Number of identical `(code, type)` warnings collapsed into this entry
    /// (H-42/P16). Omitted when the warning was not aggregated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
}

/// D-164: codes that summarise what an opt-in recovery method did, (D-168)
/// the note that an image held no filesystem at all, and (D-795) the note that
/// files inside a larger one were kept. They are notes,
/// not problems: shown as `note[CODE]`, written with `"severity": "info"`,
/// and never a reason for exit code 3.
pub const INFO_CODES: &[&str] = &[
    "FREE_STREAM",
    "INDEX_REASSEMBLY",
    "METADATA",
    "METADATA_HISTORY",
    "NESTED_KEPT",
    "NO_FILESYSTEM_FOUND",
];

fn severity_of(code: &str) -> Option<&'static str> {
    INFO_CODES.contains(&code).then_some("info")
}

impl Warning {
    /// The `new` associated function.
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            severity: severity_of(code),
            file_type: None,
            offset: None,
            size: None,
            count: None,
        }
    }

    /// A warning about one specific truncated candidate (H-25).
    pub fn for_candidate(
        code: &str,
        message: impl Into<String>,
        file_type: FileType,
        offset: u64,
        size: u64,
    ) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            severity: severity_of(code),
            file_type: Some(file_type),
            offset: Some(offset),
            size: Some(size),
            count: None,
        }
    }

    /// True for a note that summarises an opt-in stage (D-164).
    pub fn is_info(&self) -> bool {
        self.severity.is_some()
    }

    /// True when the warning means evidence was left unscanned or the run was
    /// degraded; such runs exit with code 3.
    pub fn incomplete(&self) -> bool {
        matches!(
            self.code.as_str(),
            "VOLUME_NOT_SCANNED"
                | "GAP_NOT_SCANNED"
                | "VOLUME_UNSUPPORTED"
                | "VOLUME_PARSE_FAILED"
                // D-600: a volume's allocation map could not be used.
                | "VOLUME_ALLOCATION_UNKNOWN"
                | "FS_DETECTION_FAILED"
                | "IMAGE_MODIFIED"
                | "SPLIT_SEGMENT_GAP"
                | "UNREADABLE_REGION"
                | "READ_ABORTED"
                // D-805: an error ended the scan after files were written.
                | "SCAN_FAILED"
                | "CANDIDATE_SKIPPED_UNREADABLE"
                | "CANDIDATE_SKIPPED_BUDGET"
                | "SOURCE_CHANGED"
                | "CANDIDATE_LIMIT"
                | "FRAGMENT_CANDIDATE_LIMIT"
                | "WORK_LIMIT"
                | "TIME_LIMIT"
                | "FRAGMENT_TIME_LIMIT"
                // D-188 (B5): image reassembly left heads unfinished, and a
                // failed footer scan skipped the whole join pass.
                | "IMAGE_REASSEMBLY_LIMIT"
                | "FRAGMENT_FOOTER_SCAN_FAILED"
                // D-263: a recovery method the user asked for did not run.
                | "FRAGMENT_RECOVERY_SKIPPED"
                | "INDEX_REASSEMBLY_SKIPPED"
                // D-806: the config file asked for a pass that could not run.
                | "METADATA_SKIPPED"
                | "FREE_STREAM_SKIPPED"
                // D-411: `--signatures` was asked for and not searched.
                | "CUSTOM_SIGNATURES_SKIPPED"
                | "OUTPUT_LIMIT"
                | "OUTPUT_WRITE_FAILED"
                | "TRUNCATED_TOO_LARGE"
                | "CANDIDATE_PANIC"
                | "METADATA_TIME_LIMIT"
                | "METADATA_PARSE_FAILED"
                | "METADATA_MEMORY_LIMIT"
                | "METADATA_TRUNCATED_BY_LIMITS"
                | "METADATA_CANDIDATE_LIMIT"
                | "METADATA_MFT_SKIPPED"
                | "METADATA_MFT_LIMIT"
                | "METADATA_HISTORY_LIMIT"
                | "METADATA_HISTORY_UNREADABLE"
                | "METADATA_ORPHAN_LIMIT"
                | "SESSION_NOT_SAVED"
        )
    }
}

/// Collapse repeated warnings with the same `(code, type)` into their first
/// occurrence and record the total in `count` (H-42/P16).
///
/// The scan warns per skipped or oversized candidate. Keeping one entry per
/// candidate makes the report grow with the candidate count even though the
/// messages carry the same actionable information. The first message, offset
/// and size are kept; the `count` field is additive and omitted for a single
/// warning, so reports without duplicates keep their previous shape.
pub(super) fn aggregate_warnings(warnings: Vec<Warning>) -> Vec<Warning> {
    let mut positions: HashMap<(String, Option<FileType>), usize> = HashMap::new();
    let mut out: Vec<Warning> = Vec::new();
    for warning in warnings {
        let key = (warning.code.clone(), warning.file_type);
        match positions.get(&key).copied() {
            Some(index) => {
                if let Some(entry) = out.get_mut(index) {
                    let count = entry.count.unwrap_or(1);
                    entry.count = Some(count.saturating_add(1));
                }
            }
            None => {
                positions.insert(key, out.len());
                out.push(warning);
            }
        }
    }
    out
}

/// Compact summary of one detected volume in `volumes[]` (A-07).
#[derive(Debug, Clone, Serialize)]
pub struct VolumeSummary {
    /// 1-based position among the detected volumes.
    pub index: usize,
    /// Filesystem kind/name.
    pub fs: String,
    /// Byte offset in the source image.
    pub offset: u64,
    /// Length in bytes.
    pub length: u64,
    /// Cluster size in bytes.
    pub cluster_size: u64,
    /// Free bytes in the volume.
    pub free_bytes: u64,
    /// Partition index, when applicable.
    pub partition_index: Option<usize>,
    /// Whether this run reads the volume.
    pub scanned: bool,
}

impl VolumeSummary {
    /// The `from_fs` associated function.
    pub fn from_fs(index: usize, fs: &FsInfo, scanned: bool) -> Self {
        Self {
            index,
            fs: fs.kind.to_string(),
            offset: fs.offset,
            length: fs.length,
            cluster_size: fs.cluster_size,
            free_bytes: fs.free_bytes(),
            partition_index: fs.partition_index,
            scanned,
        }
    }
}

/// H-30, D-152: provenance for a two-fragment join whose geometry was proven
/// by more than a footer: the PNG chunk CRCs, the SQLite page walk, the MP4
/// NAL walk or the PDF cross-reference walk.
#[derive(Debug, Clone, Serialize)]
pub struct JoinEvidence {
    /// What proved the stitch: `png_chunk_crc`, `sqlite_page_walk`,
    /// `mp4_nal_walk` or `pdf_xref_walk`.
    pub method: String,
    /// Physical cluster boundary where the head fragment ends.
    pub cut: u64,
    /// Physical cluster boundary where the tail fragment starts.
    pub tail_start: u64,
    /// Number of clusters skipped between the two fragments.
    pub gap_clusters: u64,
    /// False when more than one `(cut, gap)` deep-validated for this head.
    pub unique: bool,
}

/// H-30, D-152: one deep-validated `(cut, gap)` solution for an ambiguous head.
#[derive(Debug, Clone, Serialize)]
pub struct JoinAlternative {
    /// Physical cluster boundary where the head fragment ends.
    pub cut: u64,
    /// Physical cluster boundary where the tail fragment starts.
    pub tail_start: u64,
    /// Number of clusters skipped between the two fragments.
    pub gap_clusters: u64,
    /// SHA-256 of this deep-validated reconstruction.
    pub sha256: String,
    /// Honesty label of this deep-validated reconstruction.
    pub validity: Validity,
}

/// Configuration/data structure.
#[derive(Debug, Clone, Serialize)]
pub struct CarvedFile {
    /// Sequence number in scan output.
    pub seq: u64,
    /// Detected file type.
    #[serde(rename = "type")]
    pub file_type: FileType,
    /// Byte offset in the source image.
    pub offset: u64,
    /// Size in bytes.
    pub size: u64,
    /// Bytes carved/written for this file.
    pub carved_size: u64,
    /// SHA-256 digest.
    pub sha256: String,
    /// Legacy status label.
    pub status: Status,
    /// Heuristic confidence score (0-100).
    pub score: u8,
    /// Width in pixels, when known.
    pub width: Option<u32>,
    /// Height in pixels, when known.
    pub height: Option<u32>,
    /// Whether repair was applied.
    pub repaired: bool,
    /// Path on disk.
    pub path: String,
    /// Human-readable notes.
    pub notes: Vec<String>,
    /// Legacy validation outcome.
    pub validation: Validation,
    /// Authoritative honesty label; legacy `validation`/`status` are preserved.
    pub validity: Validity,
    /// Short machine-readable reason for `validity`.
    pub validity_reason: String,
    /// Trailing zero bytes removed from a salvaged prefix.
    pub tail_trimmed_bytes: u64,
    /// Whether the candidate offset satisfied the effective alignment mode.
    pub aligned: bool,
    /// Sequence of the innermost complete output around this file, when files
    /// inside a larger one are written.
    pub nested_in: Option<u64>,
    /// Final output digest when repair changed the carved bytes.
    pub sha256_output: Option<String>,
    /// True only when a repair passed the deep validator and changed the output.
    pub repair_validated: bool,
    /// Rows retained by a validated PNG/JPEG crop; null for other files.
    pub recovered_rows: Option<u32>,
    /// Row count declared by the original PNG/JPEG header; null otherwise.
    pub total_rows: Option<u32>,
    /// Ratio of retained rows to declared rows; null for other files.
    pub recovered_fraction: Option<f64>,
    /// Bytes covered by validation.
    pub validated_bytes: u64,
    /// Logical block address, when known.
    pub lba: u64,
    /// Cluster number, when known.
    pub cluster: Option<u64>,
    /// Partition index, when applicable.
    pub partition_index: Option<usize>,
    /// Extent identifier.
    pub extent_id: usize,
    /// Whether the source region was allocated.
    pub allocated: Option<bool>,
    /// How the file was found: one of the [`file_source`] values.
    pub source: String,
    /// Fragment ranges composing the carved file.
    pub fragments: Vec<Fragment>,
    /// Structured checks that were actually performed for this file.
    #[serde(rename = "checks")]
    pub validation_checks: Vec<ValidationCheck>,
    /// Number of deep-validation checks made for a B-06 stitch.
    ///
    /// Rust field name is retained for compatibility with existing tests; the
    /// JSON key is `fragment_checks` so `checks` can be the H-16 check array.
    #[serde(rename = "fragment_checks", skip_serializing_if = "Option::is_none")]
    pub checks: Option<u64>,
    /// Confidence in a B-06 stitch (the structural score of the accepted join).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
    /// Number of joins that deep-validated for one B-06 head (H-29).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alternatives: Option<u64>,
    /// H-30, D-152: what proved the geometry of a PNG, SQLite or MP4 stitch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub join: Option<JoinEvidence>,
    /// H-30, D-152: every deep-validated `(cut, gap)` solution for this head.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub join_alternatives: Option<Vec<JoinAlternative>>,
    /// SHA-256 of the bytes read before a repair changed the output.
    /// Absent whenever output bytes are identical to the source bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256_original: Option<String>,
    /// H-28/H-29: recovered display name. Never used to build output paths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_name: Option<String>,
    /// H-28/H-29: modified time from the deleted metadata, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<String>,
    /// H-28: true when a FAT file was assumed to occupy contiguous clusters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contiguous_assumed: Option<bool>,
    /// H-28/H-29: number of clusters/runs found overwritten after recovery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overwritten_clusters: Option<u64>,
    /// H-28/H-29: stable notes from the metadata parser and validation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata_notes: Option<Vec<String>>,
    /// H-29: zero-filled bytes contributed by sparse runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sparse_bytes: Option<u64>,
    /// D-412: name of the user-defined signature that produced this carve
    /// (`type` is then `custom`); omitted for built-in types.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

pub(super) fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// Configuration/data structure.
#[derive(Debug, Default, Clone, Serialize)]
pub struct ScanStats {
    /// Number of candidates examined.
    pub candidates: usize,
    /// Number of files carved.
    pub carved: usize,
    /// Number of candidate or join panics contained during this scan.
    pub internal_errors: usize,
    /// Number of candidates rejected.
    pub rejected: usize,
    /// Candidates rejected below minimum size.
    pub below_min_size: usize,
    /// Candidates rejected below minimum score.
    pub below_min_score: usize,
    /// Candidates skipped by complete-only mode.
    pub skipped_complete_only: usize,
    /// Candidates skipped by verified-only mode.
    pub skipped_verified_only: usize,
    /// Candidates rejected as too-large truncated outputs.
    pub too_large_truncated: usize,
    /// Duplicate outputs suppressed by hash.
    pub duplicate_hashes: usize,
    /// Nested outputs suppressed.
    pub suppressed_nested: usize,
    /// Entries of a ZIP archive without its end that are already in the file
    /// carved from an earlier entry. Omitted when zero.
    #[serde(skip_serializing_if = "is_zero")]
    pub suppressed_zip_parts: usize,
    /// Number of truncated outputs.
    pub truncated: usize,
    /// Whether repair was applied.
    pub repaired: usize,
    /// Total bytes written to output files.
    pub bytes_written: u64,
    /// Temporary output files that could not be removed (H-45/A3). Omitted
    /// from the report unless nonzero so default output is unchanged.
    #[serde(skip_serializing_if = "is_zero")]
    pub cleanup_failed: usize,
    /// Number of scanned extents.
    pub extents: usize,
    /// Total bytes in scanned extents.
    pub bytes_in_extents: u64,
}

impl ScanStats {
    /// The counters known before any candidate is carved.
    pub(super) fn for_plan(plan: &ScanPlan, candidates: usize) -> Self {
        Self {
            candidates,
            extents: plan.extents.len(),
            bytes_in_extents: plan.bytes_in_extents,
            ..Self::default()
        }
    }
}

/// Configuration/data structure.
#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    /// Report schema version; 2 is the current shape.
    pub schema_version: u8,
    /// Tool name (legacy field).
    pub tool: String,
    /// Tool version/build information.
    pub tool_info: ToolInfo,
    /// Input image path (legacy field).
    pub image: String,
    /// Input image metadata.
    pub input: InputInfo,
    /// Input image size in bytes (legacy field).
    pub image_size: u64,
    /// Detected filesystem summary (legacy field).
    pub filesystem: Option<FsInfo>,
    /// Scan mode (raw or filesystem-aware).
    pub mode: String,
    /// Output directory path.
    pub output_dir: String,
    /// Command-line arguments used for the run.
    pub argv: Vec<String>,
    /// Effective scan options.
    pub options: ReportOptions,
    /// Case identifier, if provided.
    pub case_id: Option<String>,
    /// Examiner name, if provided.
    pub examiner: Option<String>,
    /// ISO-8601 UTC timestamp.
    pub started_at: String,
    /// Scan start time as Unix seconds.
    pub started_at_unix: u64,
    /// Scan duration in milliseconds.
    pub duration_ms: u64,
    /// Bytes scanned.
    pub bytes_scanned: u64,
    /// Scan throughput in MiB/s.
    pub throughput_mib_s: f64,
    /// Aggregate scan statistics.
    pub stats: ScanStats,
    /// Every detected volume with a `scanned` flag (A-07).
    pub volumes: Vec<VolumeSummary>,
    /// Top-level image regions with a `scanned` flag (A-07).
    pub regions: Vec<crate::fs::Region>,
    /// Byte ranges that could not be read from the source (H-22).
    pub unreadable_regions: Vec<UnreadableRegion>,
    /// Warnings emitted during scan.
    pub warnings: Vec<Warning>,
    /// Contained panics, with the source offset and file type of the work item
    /// that caused them. Work on other candidates continues.
    pub internal_errors: Vec<InternalError>,
    /// True when a wall-clock budget stopped the scan; work-unit limits do
    /// not set this flag because their results are deterministic.
    pub nondeterministic_stop: bool,
    /// True when SIGINT/Ctrl-C requested a cooperative stop (H-28).
    pub interrupted: bool,
    /// Carved file records.
    pub files: Vec<CarvedFile>,
}

/// Values of [`CarvedFile::source`] (`files[].source` in the JSON report).
pub mod file_source {
    /// One contiguous run of bytes, found from its header.
    pub const CARVE: &str = "carve";
    /// Two or more fragments joined by fragment recovery or reassembly.
    pub const JOINED: &str = "joined";
    /// Read through a deleted directory entry (`--recover metadata`).
    pub const METADATA: &str = "metadata";
    /// Found in the volume's free space read as one stream
    /// (`--recover free-stream`).
    pub const FREE_STREAM: &str = "free-stream";
}
