//! Signature definitions and structural validators.
//!
//! The registry below is the single source of truth for `--types`,
//! `lazare signatures`, header search and extension naming.  Adding a format
//! means adding one [`FormatSpec`] and one validator module.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
/// User-defined signatures from `--signatures FILE` (D-410).
pub mod custom;
/// JPEG signature analysis and validation.
pub mod jpeg;
/// MP4 / ISO base media file analysis and validation (D-142).
pub mod mp4;
/// PDF signature analysis and validation.
pub mod pdf;
mod pdf_validate;
/// PNG signature analysis and validation.
pub mod png;
/// RAR 1.5–4.x and RAR 5 archive analysis and validation (D-142).
pub mod rar;
mod repair;
mod repair_image;
/// SQLite 3 database analysis and validation (D-137).
pub mod sqlite;
pub(crate) mod zip;

pub(crate) use pdf_validate::junction_checks as pdf_junction_checks;
pub(crate) use zip::plausible_header as zip_plausible_header;

pub(crate) use repair::{
    build_plan, validate as validate_repair, RepairError, RepairPlan, ValidatedRepair,
};

use clap::ValueEnum;
use flate2::{Decompress, FlushDecompress, Status as InflateStatus};
use serde::Serialize;
use std::cell::Cell;
use std::fmt;

/// Default upper bound on the decompressed size accepted by PNG decode
/// validation.  The validator streams inflation, so this bounds work and the
/// largest image that `--validate decode` will claim to have validated.
pub const DEFAULT_MAX_PNG_DECODE_BYTES: u64 = 256 * 1024 * 1024;
/// Alias kept for the report field introduced with R-02 (H-05/H-06).
pub const DEFAULT_MAX_VALIDATOR_MEMORY: u64 = DEFAULT_MAX_PNG_DECODE_BYTES;

/// Resource limits for optional deep validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidationLimits {
    /// Maximum working memory a decode validator may claim for one candidate.
    pub max_validator_memory: u64,
    /// Legacy name of the same budget, kept in reports for compatibility.
    pub max_png_decoded_bytes: u64,
}

impl Default for ValidationLimits {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_VALIDATOR_MEMORY)
    }
}

impl ValidationLimits {
    /// Build limits from a configured byte budget.  `0` selects the default
    /// validator budget rather than disabling the guard.
    pub fn new(max_validator_memory: u64) -> Self {
        let effective = if max_validator_memory == 0 {
            DEFAULT_MAX_VALIDATOR_MEMORY
        } else {
            max_validator_memory
        };
        Self {
            max_validator_memory: effective,
            max_png_decoded_bytes: effective,
        }
    }
}

/// The `FileType` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum FileType {
    /// JPEG image data.
    #[value(alias = "jpg", help = "JPEG image data")]
    Jpeg,
    /// PNG image data.
    #[value(alias = "png", help = "PNG image data")]
    Png,
    /// PDF document.
    #[value(alias = "pdf", help = "PDF document")]
    Pdf,
    /// Word document (OOXML ZIP package, D-137).
    #[value(help = "Word document (OOXML: .docx/.docm/.dotx)")]
    Docx,
    /// Excel workbook (OOXML ZIP package, D-137).
    #[value(help = "Excel workbook (OOXML: .xlsx/.xlsm/.xltx)")]
    Xlsx,
    /// SQLite 3 database file (D-137).
    #[value(alias = "sqlite3", help = "SQLite 3 database")]
    Sqlite,
    /// `PowerPoint` presentation (OOXML ZIP package, D-142).
    #[value(help = "PowerPoint presentation (OOXML: .pptx/.pptm/.ppsx/.potx)")]
    Pptx,
    /// MP4 / ISO base media video or audio (D-142).
    #[value(
        alias = "m4v",
        help = "MP4 video/audio (ISO base media: .mp4/.m4v/.m4a/.mov)"
    )]
    Mp4,
    /// ZIP archive that no OOXML type owns (D-142).
    #[value(help = "ZIP archive (not DOCX/XLSX/PPTX)")]
    Zip,
    /// RAR archive, versions 1.5 to 4.x and 5 (D-142).
    #[value(help = "RAR archive (RAR 1.5-4.x and RAR 5)")]
    Rar,
    /// A user-defined signature from `--signatures FILE` (D-410). Never
    /// selected by `--types`; the definition's name is in `files[].signature`.
    #[value(skip)]
    Custom,
}

impl FileType {
    /// Method.
    pub fn ext(self) -> &'static str {
        self.spec().ext
    }

    /// Method.
    pub fn label(self) -> &'static str {
        self.spec().label
    }

    /// Method.
    pub fn header(self) -> &'static [u8] {
        self.spec().header
    }

    /// Byte offset of [`FileType::header`] inside the file: 0 for every
    /// format except MP4, whose `ftyp` box type follows a 4-byte size (D-142).
    pub fn header_offset(self) -> usize {
        self.spec().header_offset
    }

    /// Whether `head` (the first bytes of a file) carries this type's
    /// signature at its offset.
    pub fn matches_head(self, head: &[u8]) -> bool {
        // D-410: `custom` has no header of its own; its pass matches each
        // definition itself.
        self != FileType::Custom
            && head
                .get(self.header_offset()..)
                .is_some_and(|rest| rest.starts_with(self.header()))
    }

    /// The registry entry of this type ([`CUSTOM_SPEC`] for `custom`).
    ///
    /// D-508 (review R3): the entry is found through `registry_slot`,
    /// whose order a compile-time check ties to [`FORMATS`]. Before, a type
    /// missing from the registry silently took the first entry (JPEG).
    pub fn spec(self) -> &'static FormatSpec {
        registry_slot(self)
            .and_then(|slot| FORMATS.get(slot))
            .unwrap_or(&CUSTOM_SPEC)
    }

    /// Every supported format, in registry order. This is also the default
    /// set for `--types` (D-141). The plain `zip` type comes after the OOXML
    /// types so a deleted entry's analysis tries them first (D-142).
    pub fn all() -> [FileType; 10] {
        [
            FileType::Jpeg,
            FileType::Png,
            FileType::Pdf,
            FileType::Docx,
            FileType::Xlsx,
            FileType::Sqlite,
            FileType::Pptx,
            FileType::Mp4,
            FileType::Zip,
            FileType::Rar,
        ]
    }

    /// The types scanned when `--types` is not given: every supported
    /// signature (D-141, superseding the D-137 opt-in default).
    pub fn defaults() -> [FileType; 10] {
        Self::all()
    }

    /// Whether `head` starts like a file of any supported type, the shared ZIP
    /// local-file header included. A deleted directory entry or `$MFT` record
    /// is only worth reporting when its data starts like a file; which type it
    /// is, for the ZIP family, is decided later from the content (D-142,
    /// D-154).
    pub fn head_is_known(head: &[u8]) -> bool {
        Self::all().into_iter().any(|kind| kind.matches_head(head))
    }

    /// The types whose header alone names the format. DOCX, XLSX, PPTX and
    /// plain ZIP share the ZIP local-file header (D-137, D-142), so a deleted
    /// entry's first bytes cannot tell them apart; `SQLite`, MP4 (`ftyp`) and
    /// RAR have their own magic.
    pub fn header_named() -> [FileType; 6] {
        [
            FileType::Jpeg,
            FileType::Png,
            FileType::Pdf,
            FileType::Sqlite,
            FileType::Mp4,
            FileType::Rar,
        ]
    }

    /// The types that share the ZIP local-file header (D-137, D-142).
    pub fn is_zip_container(self) -> bool {
        matches!(
            self,
            FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip
        )
    }

    /// Whether B-06 fragment joining (head, gap, tail) supports this type.
    ///
    /// Every type does (D-152). The end of a split file is found by its
    /// footer (JPEG, PNG, PDF, the ZIP family, RAR, MP4 with its index last)
    /// or declared by its head (SQLite, MP4 with its index first); the match
    /// is exhaustive so that a new type has to be decided here.
    pub fn supports_fragment_join(self) -> bool {
        match self {
            FileType::Jpeg
            | FileType::Png
            | FileType::Pdf
            | FileType::Docx
            | FileType::Xlsx
            | FileType::Pptx
            | FileType::Zip
            | FileType::Sqlite
            | FileType::Mp4
            | FileType::Rar => true,
            // D-410: a custom carve is one contiguous run.
            FileType::Custom => false,
        }
    }
}

impl fmt::Display for FileType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.label())
    }
}

/// One supported format.  This is intentionally data, not code, so the CLI and
/// documentation cannot drift away from the parsers.
pub struct FormatSpec {
    /// File type this spec describes.
    pub file_type: FileType,
    /// Default file extension.
    pub ext: &'static str,
    /// Human-readable format label.
    pub label: &'static str,
    /// Header signature bytes.
    pub header: &'static [u8],
    /// Offset of `header` inside the file (4 for MP4's `ftyp`, else 0).
    pub header_offset: usize,
    /// Footer signature bytes, if any.
    pub footer: &'static str,
    /// Validation depth supported by this format.
    pub validation: &'static str,
}

/// D-508: where a built-in type sits in [`FORMATS`]; `None` for `custom`,
/// which has no registry entry. The match is exhaustive, so a new type must
/// be given a slot, and the check below fails the build when the slot does
/// not hold that type's entry.
const fn registry_slot(kind: FileType) -> Option<usize> {
    Some(match kind {
        FileType::Jpeg => 0,
        FileType::Png => 1,
        FileType::Pdf => 2,
        FileType::Docx => 3,
        FileType::Xlsx => 4,
        FileType::Sqlite => 5,
        FileType::Pptx => 6,
        FileType::Mp4 => 7,
        FileType::Zip => 8,
        FileType::Rar => 9,
        FileType::Custom => return None,
    })
}

// D-508: every registry entry sits at its type's slot.
const _: () = {
    let mut slot = 0;
    let mut rest: &[FormatSpec] = &FORMATS;
    while let [entry, tail @ ..] = rest {
        match registry_slot(entry.file_type) {
            Some(found) if found == slot => {}
            _ => panic!("FORMATS is out of step with registry_slot"),
        }
        slot += 1;
        rest = tail;
    }
};

/// The `FORMATS` constant.
pub const FORMATS: [FormatSpec; 10] = [
    FormatSpec {
        file_type: FileType::Jpeg,
        ext: "jpg",
        label: "JPEG",
        header: &[0xFF, 0xD8, 0xFF],
        header_offset: 0,
        footer: "FF D9",
        validation: "marker/segment walk, SOF, SOS, EOI",
    },
    FormatSpec {
        file_type: FileType::Png,
        ext: "png",
        label: "PNG",
        header: &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A],
        header_offset: 0,
        footer: "49 45 4E 44 AE 42 60 82",
        validation: "chunk walk, IHDR/IDAT/IEND, CRC-32",
    },
    FormatSpec {
        file_type: FileType::Pdf,
        ext: "pdf",
        label: "PDF",
        header: b"%PDF-",
        header_offset: 0,
        footer: "%%EOF",
        validation: "xref/startxref, trailer /Root, revisions",
    },
    FormatSpec {
        file_type: FileType::Docx,
        ext: "docx",
        label: "DOCX",
        header: &[0x50, 0x4B, 0x03, 0x04],
        header_offset: 0,
        footer: "50 4B 05 06 (EOCD)",
        validation: "ZIP entries/central dir, OOXML main part",
    },
    FormatSpec {
        file_type: FileType::Xlsx,
        ext: "xlsx",
        label: "XLSX",
        header: &[0x50, 0x4B, 0x03, 0x04],
        header_offset: 0,
        footer: "50 4B 05 06 (EOCD)",
        validation: "ZIP entries/central dir, OOXML main part",
    },
    FormatSpec {
        file_type: FileType::Sqlite,
        ext: "sqlite",
        label: "SQLite",
        header: sqlite::MAGIC,
        header_offset: 0,
        footer: "none (header page count)",
        validation: "header, page count; decode: page walk",
    },
    FormatSpec {
        file_type: FileType::Pptx,
        ext: "pptx",
        label: "PPTX",
        header: &[0x50, 0x4B, 0x03, 0x04],
        header_offset: 0,
        footer: "50 4B 05 06 (EOCD)",
        validation: "ZIP entries/central dir, OOXML main part",
    },
    FormatSpec {
        file_type: FileType::Mp4,
        ext: "mp4",
        label: "MP4",
        header: b"ftyp",
        header_offset: 4,
        footer: "none (box sizes)",
        validation: "box walk, moov/mdat; decode: sample table, NAL lengths",
    },
    FormatSpec {
        file_type: FileType::Zip,
        ext: "zip",
        label: "ZIP",
        header: &[0x50, 0x4B, 0x03, 0x04],
        header_offset: 0,
        footer: "50 4B 05 06 (EOCD)",
        validation: "ZIP entries/central dir; decode: CRC-32",
    },
    FormatSpec {
        file_type: FileType::Rar,
        ext: "rar",
        label: "RAR",
        header: b"Rar!\x1a\x07",
        header_offset: 0,
        footer: "end-of-archive block",
        validation: "block walk, header CRCs; decode: stored-file CRC",
    },
];

/// What [`FileType::Custom`] reports as its type (D-410). The name and
/// extension of each definition travel with its files instead.
pub const CUSTOM_SPEC: FormatSpec = FormatSpec {
    file_type: FileType::Custom,
    ext: "custom",
    label: "custom",
    header: &[],
    header_offset: 0,
    footer: "as defined",
    validation: "none (header and footer match only)",
};

/// The `PdfEofMode` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ValueEnum, Default)]
#[serde(rename_all = "lowercase")]
pub enum PdfEofMode {
    /// Stop at the first `%%EOF` marker.
    #[value(help = "stop at the first %%EOF marker")]
    First,
    /// Stop at the last `%%EOF` marker.
    #[value(help = "stop at the last %%EOF marker")]
    Last,
    /// Choose per revision when the tail is unambiguous (default).
    #[value(help = "choose per revision when the tail is unambiguous")]
    #[default]
    Smart,
}

impl fmt::Display for PdfEofMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PdfEofMode::First => write!(f, "first"),
            PdfEofMode::Last => write!(f, "last"),
            PdfEofMode::Smart => write!(f, "smart"),
        }
    }
}

/// How much validation the scanner performs before writing a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ValueEnum, Default)]
#[serde(rename_all = "lowercase")]
pub enum ValidationMode {
    /// Structural validation only (fast).
    #[default]
    Structure,
    /// Additionally decode the payload to detect spliced or corrupt files.
    Decode,
}

/// Result of validation, stored in the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Validation {
    /// Structure is complete but payload was not decoded.
    Structure,
    /// The payload decoded successfully.
    Decoded,
    /// Only part of the payload could be validated.
    Partial,
    /// No validator was run.
    Unverified,
}

/// The `Status` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The `Complete` variant of `Status`.
    Complete,
    /// The `Truncated` variant of `Status`.
    Truncated,
    /// The `Repaired` variant of `Status`.
    Repaired,
}

/// Authoritative honesty label for a carved file (ADR-H1).
///
/// The legacy `validation` and `status` fields keep their historical meaning.
/// `validity` is additive and must be preferred by users and summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Validity {
    /// Every mandatory check for the format was implemented and passed.
    Verified,
    /// The structure parses, but payload content was not checked.
    Structural,
    /// The structure is complete, but at least one integrity check failed.
    Suspect,
    /// A truncated or prefix-only salvage.
    Partial,
    /// A repair was applied and re-validated.
    Repaired,
}

impl Validity {
    /// Map the legacy fields onto the authoritative label.
    pub fn from_legacy(validation: Validation, status: Status) -> Self {
        match status {
            Status::Repaired => Self::Repaired,
            Status::Truncated => Self::Partial,
            Status::Complete => match validation {
                Validation::Decoded => Self::Verified,
                Validation::Structure | Validation::Unverified => Self::Structural,
                Validation::Partial => Self::Suspect,
            },
        }
    }

    /// The label with the deep check's own checks in view. D-798: a file with
    /// a part that was not checked is `structural` at most, although every
    /// check that ran passed.
    pub fn from_checks(validation: Validation, status: Status, checks: &[ValidationCheck]) -> Self {
        match Self::from_legacy(validation, status) {
            Self::Verified if checks.iter().any(ValidationCheck::leaves_part_unchecked) => {
                Self::Structural
            }
            label => label,
        }
    }

    /// Short machine-readable name, identical to the JSON serialization.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Structural => "structural",
            Self::Suspect => "suspect",
            Self::Partial => "partial",
            Self::Repaired => "repaired",
        }
    }

    /// Human-readable label used in console lines and manifest comments.
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Structural => "structural (content not checked)",
            Self::Suspect => "suspect (integrity check failed)",
            Self::Partial => "partial (salvaged prefix)",
            Self::Repaired => "repaired (revalidated)",
        }
    }
}

/// One structured validation check attached to a carved file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidationCheck {
    /// Check identifier.
    pub name: String,
    /// `true` = passed, `false` = failed, `null` = not performed/unsupported.
    pub ok: Option<bool>,
    /// Human-readable check detail.
    pub note: String,
}

impl ValidationCheck {
    /// The `new` associated function.
    pub fn new(name: impl Into<String>, ok: Option<bool>, note: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ok,
            note: note.into(),
        }
    }

    /// D-798: whether this check says that a part of the file was not
    /// checked. The search for a seam in a JPEG does not count: it is a
    /// heuristic for images large enough to show one, and a smaller image was
    /// decoded in full without it.
    pub fn leaves_part_unchecked(&self) -> bool {
        self.ok.is_none() && self.name != "content_continuity"
    }
}

/// Detailed result of a decode-validation pass.
///
/// `notes` preserves the historical human-readable result. `checks` and
/// `validated_bytes` carry the H-16/H-17 additions without changing the public
/// tuple API used by older callers.
#[derive(Debug, Clone)]
pub struct ValidationDetail {
    /// Legacy validation outcome.
    pub validation: Validation,
    /// Human-readable validation notes.
    pub notes: Vec<String>,
    /// Structured validation checks.
    pub checks: Vec<ValidationCheck>,
    /// Byte prefix covered by validation.
    pub validated_bytes: u64,
}

impl ValidationDetail {
    /// The `new` associated function.
    pub fn new(validation: Validation, notes: Vec<String>) -> Self {
        Self {
            validation,
            notes,
            checks: Vec::new(),
            validated_bytes: 0,
        }
    }
}

/// Build the checks that were actually performed for a legacy validation
/// result. Later findings append format-specific checks; this baseline never
/// claims a check that the current validator does not implement.
pub fn base_validity_checks(
    kind: FileType,
    validation: Validation,
    status: Status,
    notes: &[String],
) -> Vec<ValidationCheck> {
    let mut checks = match status {
        Status::Complete => vec![ValidationCheck::new(
            "footer",
            Some(true),
            "header and footer structure parsed",
        )],
        Status::Truncated => vec![ValidationCheck::new(
            "footer",
            Some(false),
            "no footer found; file is a salvaged prefix",
        )],
        Status::Repaired => vec![ValidationCheck::new(
            "footer",
            Some(false),
            "footer was absent; a revalidated repair suffix was appended",
        )],
    };

    match validation {
        Validation::Structure => checks.push(ValidationCheck::new(
            "content_check",
            None,
            "content not checked; structure parsed only",
        )),
        Validation::Decoded => checks.push(ValidationCheck::new(
            "content_check",
            Some(true),
            match kind {
                FileType::Pdf => "PDF structure checks passed; page content was not rendered",
                FileType::Docx | FileType::Xlsx | FileType::Pptx => {
                    "every ZIP entry decoded with matching CRC-32; document content was not rendered"
                }
                FileType::Zip => "every ZIP entry decoded with matching CRC-32",
                // Unreachable today: MP4 validation stops at Unverified (D-142).
                FileType::Mp4 => "sample tables checked; frames were not decoded",
                FileType::Rar => {
                    "every file is stored and its data matches its CRC-32"
                }
                FileType::Sqlite => {
                    "every page accounted for by the b-tree walk; row contents were not checked"
                }
                FileType::Jpeg | FileType::Png => "payload decoded successfully",
                FileType::Custom => "content not checked",
            },
        )),
        Validation::Unverified => checks.push(ValidationCheck::new(
            "content_check",
            None,
            "a mandatory content check is unsupported; content not checked",
        )),
        Validation::Partial => {
            let note = notes
                .first()
                .cloned()
                .unwrap_or_else(|| "content validation did not complete".into());
            checks.push(ValidationCheck::new("integrity_check", Some(false), note));
        }
    }
    checks
}

/// Structured check for one PNG chunk CRC mismatch. Used by both the
/// structural parser and decode validator so their notes agree.
pub(crate) fn png_chunk_crc_check(ctype: &[u8], offset: usize) -> ValidationCheck {
    ValidationCheck::new(
        "chunk_crc",
        Some(false),
        format!(
            "PNG chunk {} at byte {offset} has CRC mismatch",
            String::from_utf8_lossy(ctype)
        ),
    )
}

/// Structural analysis result returned by format parsers.
#[derive(Debug, Clone)]
pub struct Analysis {
    /// Number of input bytes that belong to the file (before any repair suffix).
    pub end: usize,
    /// Whether the structure appears complete.
    pub complete: bool,
    /// Heuristic confidence score (0-100).
    pub score: u8,
    /// Image width in pixels, when known.
    pub width: Option<u32>,
    /// Image height in pixels, when known.
    pub height: Option<u32>,
    /// Parser notes and warnings.
    pub notes: Vec<String>,
    /// Appended when --repair is enabled and the file is truncated.
    pub repair_suffix: &'static [u8],
    /// Integrity failures found while parsing (for example PNG chunk CRCs).
    pub integrity_checks: Vec<ValidationCheck>,
    /// Length of the contiguous prefix covered by structural integrity checks.
    pub validated_prefix: u64,
}

impl Analysis {
    /// True when a structural integrity check failed.
    pub fn integrity_failed(&self) -> bool {
        self.integrity_checks
            .iter()
            .any(|check| check.ok == Some(false))
    }

    /// Method.
    pub fn status(&self, repaired: bool) -> Status {
        if repaired {
            Status::Repaired
        } else if self.complete {
            Status::Complete
        } else {
            Status::Truncated
        }
    }
}

/// The `Need` enumeration.
pub enum Need {
    /// The `Analyzed` variant of `Need`.
    Analyzed(Analysis),
    /// More bytes are required because the current buffer cannot decide the
    /// verdict.
    ///
    /// Contract (H-47): an analyzer returns `More` only when some extension of
    /// the buffer could change its verdict — the decision depends on a byte at
    /// or beyond the end of the buffer. Every other outcome is final even when
    /// the caller has not reached its read limit (`at_limit == false`), so the
    /// scanner may stop growing the carve window as soon as a final verdict is
    /// returned. The verdict produced from a prefix is the same one the parser
    /// reaches when the window is allowed to grow to the hard limit.
    More,
    /// The header matched but the structure is invalid (false positive).
    Reject(String),
    /// The parser exhausted the per-candidate work budget (H-44). This is not
    /// a verdict on the candidate: the scanner reports `WORK_LIMIT` and exit 3.
    WorkLimit,
}

/// Per-candidate analyzer/validator work budget (H-44).
///
/// The scanner owns the authoritative counter (`WorkCounter`); a meter is a
/// view over the remaining budget handed to one analyzer/validator call. The
/// counter is absorbed back after the call, so nested loops share the same
/// per-candidate total. `Cell` keeps the plumbing free of `&mut` threading;
/// analyzers run on one candidate per thread.
#[derive(Debug)]
pub struct WorkMeter {
    limit: u64,
    used: Cell<u64>,
}

/// The work budget was exhausted before the loop could finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkExhausted;

impl WorkMeter {
    /// Create a meter for `limit` bytes of work.
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            used: Cell::new(0),
        }
    }

    /// Charge `bytes`; `Err` means the per-candidate budget is exhausted.
    pub fn charge(&self, bytes: u64) -> Result<(), WorkExhausted> {
        match self.used.get().checked_add(bytes) {
            Some(next) if next <= self.limit => {
                self.used.set(next);
                Ok(())
            }
            _ => Err(WorkExhausted),
        }
    }

    /// Charge a slice length.
    pub fn charge_len(&self, bytes: usize) -> Result<(), WorkExhausted> {
        self.charge(bytes as u64)
    }

    /// Bytes charged so far.
    pub fn used(&self) -> u64 {
        self.used.get()
    }

    /// Total budget.
    pub fn limit(&self) -> u64 {
        self.limit
    }
}

/// Options for [`analyze`] (H-45/A5).
///
/// The two flags travel together because every caller has both and a bare
/// `bool` position is easy to transpose at a call site.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnalyzeOptions {
    /// The candidate ends at the scanner's configured size limit.
    pub at_limit: bool,
    /// Which `%%EOF` revision of a PDF is analyzed.
    pub pdf_eof: PdfEofMode,
}

impl AnalyzeOptions {
    /// Build options for one analysis call.
    pub fn new(at_limit: bool, pdf_eof: PdfEofMode) -> Self {
        Self { at_limit, pdf_eof }
    }
}

/// Dispatch to the validator for `kind` with the default decode budget.
pub fn analyze(kind: FileType, data: &[u8], options: AnalyzeOptions) -> Need {
    analyze_with_limits(
        kind,
        data,
        options.at_limit,
        options.pdf_eof,
        ValidationLimits::default(),
    )
}

/// Charge `passes` reads of `bytes` to an optional meter (D-302).
fn charge_passes(work: Option<&WorkMeter>, bytes: usize, passes: u64) -> Result<(), WorkExhausted> {
    match work {
        Some(meter) => meter.charge((bytes as u64).saturating_mul(passes)),
        None => Ok(()),
    }
}

/// Dispatch to the validator for `kind` with an explicit decode budget (H-25).
pub fn analyze_with_limits(
    kind: FileType,
    data: &[u8],
    at_limit: bool,
    pdf_mode: PdfEofMode,
    limits: ValidationLimits,
) -> Need {
    analyze_with_limits_meter(kind, data, at_limit, pdf_mode, limits, None)
}

/// Analyzer entry point with an optional per-candidate work meter (H-44).
/// Without a meter the historical behaviour is unchanged.
pub(crate) fn analyze_with_limits_meter(
    kind: FileType,
    data: &[u8],
    at_limit: bool,
    pdf_mode: PdfEofMode,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Need {
    match kind {
        // D-302: the JPEG walk reads every segment and entropy byte once; the
        // PNG analysis walks the chunks and inflates the IDAT prefix; the
        // SQLite analysis reads only its header. Each is charged up front.
        FileType::Jpeg => match charge_passes(work, data.len(), 1) {
            Ok(()) => jpeg::analyze(data, at_limit),
            Err(WorkExhausted) => Need::WorkLimit,
        },
        FileType::Png => match charge_passes(work, data.len(), 2) {
            Ok(()) => png::analyze_with_limits(data, at_limit, limits),
            Err(WorkExhausted) => Need::WorkLimit,
        },
        FileType::Pdf => pdf::analyze_with_meter(data, at_limit, pdf_mode, limits, work),
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip => {
            zip::analyze(kind, data, at_limit, work)
        }
        FileType::Sqlite => match charge_passes(work, data.len().min(sqlite::HEADER_LEN + 1), 1) {
            Ok(()) => sqlite::analyze(data, at_limit),
            Err(WorkExhausted) => Need::WorkLimit,
        },
        FileType::Mp4 => mp4::analyze(data, at_limit, work),
        FileType::Rar => rar::analyze(data, at_limit, work),
        // D-410: custom signatures are carved by their own pass, not here.
        FileType::Custom => Need::Reject("custom signatures have no analyzer".into()),
    }
}

/// Find the last compressed byte that a bounded zlib stream can consume.
///
/// The slices are consecutive compressed ranges in file order (PNG IDAT
/// payloads, or one PDF stream). The return value is `(slice index, bytes
/// consumed in that slice)`: inflation stops at a provable boundary (an
/// inflate error, an exhausted output budget, or `StreamEnd`) or, when no
/// decision is reached, at the last byte accepted from the last slice. That
/// last case is the cut point for a truncated stream. `None` only means that
/// no bytes were supplied. No complete image is materialized.
/// Like [`zlib_prefix`], but for PNG scanlines. `row_len` is the unfiltered
/// scanline length from IHDR: the last row whose leading filter byte is valid
/// (0–4) is a much tighter cut boundary than the byte where an inflate error
/// finally occurs in arbitrary padding. Output is streamed in row-sized
/// chunks; no complete image is materialized.
pub(crate) fn zlib_prefix_valid_rows(
    slices: &[&[u8]],
    max_decoded: u64,
    row_len: Option<usize>,
) -> Option<(usize, usize)> {
    let Some(row_len) = row_len.filter(|n| *n > 0) else {
        return zlib_prefix(slices, max_decoded);
    };
    let mut ends = Vec::with_capacity(slices.len());
    let mut total = 0usize;
    for slice in slices {
        total = total.checked_add(slice.len())?;
        ends.push(total);
    }
    if total == 0 {
        return None;
    }
    let map_consumed = |global: usize| -> Option<(usize, usize)> {
        for (index, end) in ends.iter().enumerate() {
            if global <= *end {
                let before = if index == 0 { 0 } else { *ends.get(index - 1)? };
                return Some((index, global.saturating_sub(before)));
            }
        }
        Some((slices.len() - 1, slices.last().map_or(0, |s| s.len())))
    };

    let mut inflater = Decompress::new(true);
    let buffer_len = row_len.min(64 * 1024);
    let mut out = vec![0u8; buffer_len];
    let mut produced = 0u64;
    let mut row_pos = 0usize;
    let mut filter = 0u8;
    let mut last_valid_row = 0usize;
    let mut consumed_total = 0usize;

    'outer: for original in slices {
        let mut input = *original;
        while !input.is_empty() {
            // Feed the inflater in small pieces. flate2 has no `unconsumed_tail`
            // accessor, so a large input slice lets zlib buffer bytes beyond
            // the last completed scanline; that lookahead would be mistaken for
            // verified image data when mapping the row boundary back to a file
            // offset. 64 bytes bounds the error well inside the 4 KiB grace.
            let step = input.len().min(64);
            let piece = input.get(..step).unwrap_or(input);
            let before_in = inflater.total_in();
            let before_out = inflater.total_out();
            let result = inflater.decompress(piece, &mut out, FlushDecompress::None);
            let consumed = usize::try_from(inflater.total_in().saturating_sub(before_in))
                .unwrap_or(usize::MAX)
                .min(piece.len());
            let written = usize::try_from(inflater.total_out().saturating_sub(before_out))
                .unwrap_or(usize::MAX)
                .min(out.len());
            consumed_total = consumed_total.saturating_add(consumed);
            produced = produced.saturating_add(written as u64);
            let chunk = out.get(..written).unwrap_or(&[]);
            for byte in chunk {
                if row_pos == 0 {
                    filter = *byte;
                }
                row_pos += 1;
                if row_pos == row_len {
                    if filter <= 4 {
                        last_valid_row = usize::try_from(inflater.total_in())
                            .unwrap_or(consumed_total)
                            .min(consumed_total);
                    }
                    row_pos = 0;
                }
            }
            match result {
                Ok(status) => {
                    if produced > max_decoded
                        || status == InflateStatus::StreamEnd
                        || (consumed == 0 && written == 0)
                    {
                        break 'outer;
                    }
                    input = input.get(consumed..).unwrap_or(&[]);
                }
                Err(_) => break 'outer,
            }
        }
    }
    if last_valid_row > 0 {
        return map_consumed(last_valid_row);
    }
    map_consumed(consumed_total)
}

pub(crate) fn zlib_prefix(slices: &[&[u8]], max_decoded: u64) -> Option<(usize, usize)> {
    if slices.is_empty() {
        return None;
    }
    let mut inflater = Decompress::new(true);
    let mut out = vec![0u8; PNG_INFLATE_BUFFER];
    let mut produced = 0u64;
    for (index, original) in slices.iter().enumerate() {
        let mut input = *original;
        let mut slice_consumed = 0usize;
        while !input.is_empty() {
            let before_in = inflater.total_in();
            let before_out = inflater.total_out();
            let result = inflater.decompress(input, &mut out, FlushDecompress::None);
            let consumed = usize::try_from(inflater.total_in().saturating_sub(before_in))
                .unwrap_or(usize::MAX);
            let written = usize::try_from(inflater.total_out().saturating_sub(before_out))
                .unwrap_or(usize::MAX);
            let consumed = consumed.min(input.len());
            slice_consumed = slice_consumed.saturating_add(consumed);
            match result {
                Ok(status) => {
                    produced = produced.saturating_add(written as u64);
                    if produced > max_decoded {
                        return Some((index, slice_consumed));
                    }
                    input = input.get(consumed..).unwrap_or(&[]);
                    if status == InflateStatus::StreamEnd || (consumed == 0 && written == 0) {
                        return Some((index, slice_consumed));
                    }
                }
                Err(_) => return Some((index, slice_consumed)),
            }
        }
    }
    Some((slices.len() - 1, slices.last().map_or(0, |s| s.len())))
}

/// Run optional decode-level validation.
///
/// This is intentionally separate from `analyze`: structural carving remains
/// fast and predictable, while `--validate decode` pays for a stronger check.
/// A failure is reported as [`Validation::Partial`] rather than silently
/// relabelling the file as complete.
pub fn validate_deep(
    kind: FileType,
    data: &[u8],
    analysis: &Analysis,
) -> (Validation, Vec<String>) {
    validate_deep_with_limits(kind, data, analysis, ValidationLimits::default())
}

/// Run optional decode-level validation with explicit resource limits.
pub fn validate_deep_with_limits(
    kind: FileType,
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
) -> (Validation, Vec<String>) {
    let detail = validate_deep_detail(kind, data, analysis, limits);
    (detail.validation, detail.notes)
}

/// Detailed decode validation, including structured checks and the checked
/// byte prefix. This is the entry point used by the scanner.
pub fn validate_deep_detail(
    kind: FileType,
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
) -> ValidationDetail {
    validate_deep_detail_meter(kind, data, analysis, limits, None).unwrap_or_else(|_| {
        ValidationDetail::new(
            Validation::Partial,
            vec!["validator work budget exhausted".into()],
        )
    })
}

/// Detailed decode validation with an optional per-candidate work meter
/// (H-44). `Err` means the work budget, not the evidence, ended the check.
pub(crate) fn validate_deep_detail_meter(
    kind: FileType,
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    match kind {
        // D-302: a JPEG check reads the entropy data twice (the strict scan
        // and the decoder) and a PNG check twice (the inflate and the CRC
        // scan). Decoded pixels stay bounded by `--max-validator-memory`.
        FileType::Jpeg => {
            charge_passes(work, data.len(), 2)?;
            Ok(validate_jpeg_detail(data, analysis, limits))
        }
        FileType::Png => {
            charge_passes(work, data.len(), 2)?;
            Ok(validate_png_detail(data, analysis, limits))
        }
        FileType::Pdf => pdf_validate::validate_meter(data, analysis, limits, work),
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip => {
            zip::validate_meter(kind, data, analysis, limits, work)
        }
        FileType::Sqlite => sqlite::validate_meter(data, analysis, limits, work),
        FileType::Mp4 => mp4::validate_meter(data, analysis, limits, work),
        FileType::Rar => rar::validate_meter(data, analysis, limits, work),
        FileType::Custom => Ok(ValidationDetail::new(Validation::Unverified, Vec::new())),
    }
}

fn jpeg_frame_preflight(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
) -> Option<ValidationDetail> {
    let claim = jpeg::frame_claim(data)?;
    let samples = u64::from(claim.width)
        .checked_mul(u64::from(claim.height))
        .and_then(|v| v.checked_mul(u64::from(claim.components)))
        .unwrap_or(u64::MAX);
    if samples > limits.max_validator_memory {
        return Some(ValidationDetail {
            validation: Validation::Unverified,
            notes: vec![format!(
                "claimed frame size exceeds validator budget: {samples} samples > {} bytes",
                limits.max_validator_memory
            )],
            checks: Vec::new(),
            validated_bytes: 0,
        });
    }
    // A Huffman-coded 8x8 block needs at least two entropy bits (DC symbol
    // plus EOB), so one byte can justify at most 256 samples.  Reject a
    // claim above twice that optimistic bound; arithmetic-coded frames do
    // not use Huffman tables and are exempt from this check.
    if !claim.arithmetic {
        let plausible = (analysis.end as u64).saturating_mul(512);
        if samples > plausible {
            return Some(ValidationDetail {
                validation: Validation::Unverified,
                notes: vec![format!(
                    "claimed frame size {samples} samples is implausible for {} entropy bytes",
                    analysis.end
                )],
                checks: Vec::new(),
                validated_bytes: 0,
            });
        }
    }
    None
}

fn jpeg_decode_success(
    analysis: &Analysis,
    pixels: Vec<u8>,
    info: Option<jpeg_decoder::ImageInfo>,
    scan: Option<Result<(), String>>,
) -> ValidationDetail {
    let (w, h) = info.map_or((0, 0), |i| (u32::from(i.width), u32::from(i.height)));
    if let (Some(ew), Some(eh)) = (analysis.width, analysis.height) {
        if w != 0 && h != 0 && (w != ew || h != eh) {
            return ValidationDetail {
                validation: Validation::Partial,
                notes: vec![format!(
                    "decoded dimensions {w}x{h} do not match SOF {ew}x{eh}"
                )],
                checks: Vec::new(),
                validated_bytes: 0,
            };
        }
    }
    if pixels.is_empty() {
        return ValidationDetail {
            validation: Validation::Partial,
            notes: vec!["JPEG decoder returned no pixels".into()],
            checks: Vec::new(),
            validated_bytes: 0,
        };
    }
    match scan {
        Some(Err(reason)) => {
            return ValidationDetail {
                validation: Validation::Partial,
                notes: vec![format!("baseline scan does not match the frame: {reason}")],
                checks: Vec::new(),
                validated_bytes: 0,
            };
        }
        Some(Ok(())) => {}
        None => {
            return ValidationDetail {
                validation: Validation::Unverified,
                notes: vec![
                    "JPEG strict scan unsupported for this variant; content not checked".into(),
                ],
                checks: vec![ValidationCheck::new(
                    "content_continuity",
                    None,
                    "not applicable for unsupported JPEG variant",
                )],
                validated_bytes: 0,
            };
        }
    }
    let components = if w > 0 && h > 0 {
        pixels.len() / (w as usize * h as usize)
    } else {
        0
    };
    let mut checks = Vec::new();
    let mut notes = vec![format!("decoded {} bytes of pixel data", pixels.len())];
    let mut validation = Validation::Decoded;
    let mut validated_bytes = analysis.end as u64;
    match jpeg::content_continuity_check(&pixels, w, h, components) {
        Some(Ok(())) => checks.push(ValidationCheck::new(
            "content_continuity",
            Some(true),
            "no extreme seam discontinuity detected",
        )),
        Some(Err(reason)) => {
            validation = Validation::Partial;
            validated_bytes = 0;
            notes.push(reason.clone());
            checks.push(ValidationCheck::new(
                "content_continuity",
                Some(false),
                reason,
            ));
        }
        None => checks.push(ValidationCheck::new(
            "content_continuity",
            None,
            "not applicable for this JPEG/image size",
        )),
    }
    ValidationDetail {
        validation,
        notes,
        checks,
        validated_bytes,
    }
}

fn jpeg_decode_failure(error: impl std::fmt::Display) -> ValidationDetail {
    ValidationDetail {
        validation: Validation::Partial,
        notes: vec![format!("JPEG decode failed: {error}")],
        checks: Vec::new(),
        validated_bytes: 0,
    }
}

/// H-52: the strict scan's post-scan "extra entropy" rejection means every
/// MCU decoded; the pinned decoder's `read_marker` skips trailing bytes up to
/// the next marker (jpeg-decoder 0.3.2, libjpeg compatibility). When that
/// marker is the EOI that the complete analysis already located, the full
/// pixel decode cannot add information: the result is the same Partial note.
/// Any other marker keeps the decode (and its error note) authoritative.
fn trailer_marker_is_eoi(data: &[u8], pos: usize) -> bool {
    let mut i = pos;
    loop {
        let Some(&byte) = data.get(i) else {
            return false;
        };
        i += 1;
        if byte != 0xFF {
            continue;
        }
        loop {
            let Some(&marker) = data.get(i) else {
                return false;
            };
            i += 1;
            if marker == 0xFF {
                continue;
            }
            if marker == 0x00 {
                break;
            }
            return marker == 0xD9;
        }
    }
}

fn validate_jpeg_detail(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
) -> ValidationDetail {
    if let Some(detail) = jpeg_frame_preflight(data, analysis, limits) {
        return detail;
    }
    let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(data));
    // H-52: read the headers once. A header error is exactly the error
    // `decode()` would return, so the note is unchanged.
    if let Err(e) = decoder.read_info() {
        return jpeg_decode_failure(e);
    }
    // Capture the full-resolution metadata before any scaling: every observed
    // note that depends on dimensions uses the header claim, not pixels.
    let info = decoder.info();
    // The strict scan is pure; running it before the pixel decode lets a file
    // rejected by its final post-scan check skip a decode whose only possible
    // results are the same Partial note or a decoder error that cannot occur
    // once the trailer is the analysed EOI.
    let (scan, extra_pos) = jpeg::strict_scan_with_trailer(data);
    if let (Some(Err(reason)), Some(pos)) = (&scan, extra_pos) {
        if reason == "extra entropy data after the last MCU" && trailer_marker_is_eoi(data, pos) {
            return ValidationDetail {
                validation: Validation::Partial,
                notes: vec![format!("baseline scan does not match the frame: {reason}")],
                checks: Vec::new(),
                validated_bytes: 0,
            };
        }
    }
    // H-52: a strict rejection (`Err`) keeps only the reason and a strict
    // `None` keeps only an Unverified note with no continuity check; pixels
    // are never part of either result. Confirm the decoder still succeeds at
    // 1/8 scale, which shares the entropy parse but skips most of the IDCT
    // and colour conversion work. Success and failure are identical; if
    // scaling itself fails, fall back to a fresh full decode.
    if matches!(scan, Some(Err(_)) | None) && decoder.scale(1, 1).is_ok() {
        return match decoder.decode() {
            Ok(pixels) => jpeg_decode_success(analysis, pixels, info, scan),
            Err(e) => jpeg_decode_failure(e),
        };
    }
    let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(data));
    match decoder.decode() {
        Ok(pixels) => jpeg_decode_success(analysis, pixels, decoder.info(), scan),
        Err(e) => jpeg_decode_failure(e),
    }
}

fn png_partial(reason: impl Into<String>) -> (Validation, Vec<String>) {
    (Validation::Partial, vec![reason.into()])
}

struct PngValidationChunk<'a> {
    chunk_end: usize,
    ctype: &'a [u8],
    chunk_data: &'a [u8],
    crc_ok: bool,
}

fn read_validation_png_chunk(data: &[u8], pos: usize) -> Option<PngValidationChunk<'_>> {
    let len_bytes = data.get(pos..pos + 4)?;
    let len = u32::from_be_bytes(<[u8; 4]>::try_from(len_bytes).ok()?) as usize;
    let ctype = data.get(pos + 4..pos + 8)?;
    let chunk_end = pos
        .checked_add(12)?
        .checked_add(len)
        .filter(|&v| v <= data.len())?;
    let chunk_data = data.get(pos + 8..pos + 8 + len)?;
    let stored_crc = data
        .get(pos + 8 + len..pos + 12 + len)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_be_bytes);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(ctype);
    hasher.update(chunk_data);
    Some(PngValidationChunk {
        chunk_end,
        ctype,
        chunk_data,
        crc_ok: stored_crc == Some(hasher.finalize()),
    })
}

fn start_png_inflate(
    w: u32,
    h: u32,
    chunk_data: &[u8],
    max_decoded: u64,
) -> Result<PngInflate, String> {
    let (Some(&depth), Some(&color_type), Some(&interlace)) =
        (chunk_data.get(8), chunk_data.get(9), chunk_data.get(12))
    else {
        return Err("unsupported PNG geometry for decode validation".into());
    };
    let Some(expected) = expected_png_raw_size(w, h, depth, color_type, interlace) else {
        return Err("unsupported PNG geometry for decode validation".into());
    };
    if expected as u64 > max_decoded {
        return Err(format!(
            "PNG decoded size {expected} exceeds the \
             decode-validation budget of {max_decoded} bytes"
        ));
    }
    let Some(bpp) = png_bits_per_pixel(depth, color_type) else {
        return Err("unsupported PNG color type for decode validation".into());
    };
    // The budget is checked before any IDAT byte is inflated and before a row
    // cursor or output buffer is created.
    Ok(PngInflate::new(
        expected,
        PngRowCursor::new(w, h, bpp, interlace),
    ))
}

fn validate_png(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
) -> (Validation, Vec<String>) {
    let Some((w, h)) = analysis.width.zip(analysis.height) else {
        return png_partial("PNG IHDR dimensions are unavailable");
    };
    let max_decoded = limits.max_validator_memory;
    let mut pos = 8usize;
    let mut saw_ihdr = false;
    let mut saw_iend = false;
    let mut bad_crcs: Vec<String> = Vec::new();
    let mut bad_crc_count = 0usize;
    let mut inflate: Option<PngInflate> = None;
    while pos + 12 <= data.len() {
        let Some(chunk) = read_validation_png_chunk(data, pos) else {
            break;
        };
        if !chunk.crc_ok {
            // D-767 (review N12): one note per bad chunk up to the bound the
            // structural parser uses; the rest are counted in one note.
            bad_crc_count += 1;
            if bad_crc_count <= png::MAX_CRC_CHECKS {
                bad_crcs.push(format!(
                    "PNG chunk {} has CRC mismatch",
                    String::from_utf8_lossy(chunk.ctype)
                ));
            }
        }
        match chunk.ctype {
            b"IHDR" if chunk.chunk_data.len() >= 13 => {
                if saw_ihdr {
                    return png_partial("duplicate PNG IHDR during decode validation");
                }
                saw_ihdr = true;
                let (Some(&_depth), Some(&_color_type), Some(&_interlace)) = (
                    chunk.chunk_data.get(8),
                    chunk.chunk_data.get(9),
                    chunk.chunk_data.get(12),
                ) else {
                    break;
                };
                inflate = Some(
                    match start_png_inflate(w, h, chunk.chunk_data, max_decoded) {
                        Ok(state) => state,
                        Err(reason) => return png_partial(reason),
                    },
                );
            }
            b"IDAT" => {
                let Some(state) = inflate.as_mut() else {
                    return png_partial("PNG IDAT appears before IHDR");
                };
                if let Err(reason) = state.feed(chunk.chunk_data) {
                    return png_partial(reason);
                }
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
        pos = chunk.chunk_end;
    }
    if !saw_iend {
        return png_partial("PNG decode stopped before IEND");
    }
    let Some(mut state) = inflate else {
        return png_partial("PNG decode validation found no IDAT data");
    };
    if let Err(reason) = state.finish_and_check() {
        return png_partial(reason);
    }
    if !bad_crcs.is_empty() {
        let mut notes = bad_crcs;
        if bad_crc_count > png::MAX_CRC_CHECKS {
            notes.push(format!(
                "{bad_crc_count} PNG chunks have CRC mismatches; the first {} are listed",
                png::MAX_CRC_CHECKS
            ));
        }
        notes.push(format!(
            "inflated {} bytes of PNG image data but chunk CRCs failed",
            state.expected
        ));
        return (Validation::Partial, notes);
    }
    (
        Validation::Decoded,
        vec![format!(
            "inflated {} bytes of PNG image data",
            state.expected
        )],
    )
}

fn validate_png_detail(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
) -> ValidationDetail {
    let (validation, notes) = validate_png(data, analysis, limits);
    let (checks, crc_prefix) = png_crc_scan(data);
    // A clean decode validates the whole carved image. When an integrity
    // check fails, validated_bytes stops at the last chunk whose CRC passed.
    let validated_bytes = if checks.iter().all(|check| check.ok != Some(false)) {
        if validation == Validation::Decoded {
            analysis.end as u64
        } else {
            0
        }
    } else {
        crc_prefix
    };
    ValidationDetail {
        validation,
        notes,
        checks,
        validated_bytes,
    }
}

/// Recompute every PNG chunk CRC before decode claims success. The scan is
/// bounded by the already-parsed length and materializes no image data.
fn png_crc_scan(data: &[u8]) -> (Vec<ValidationCheck>, u64) {
    let mut checks = Vec::new();
    let mut good_prefix = 8u64;
    let mut crc_failed = false;
    let mut pos = 8usize;
    while pos + 12 <= data.len() {
        let Some(len_bytes) = data.get(pos..pos + 4) else {
            break;
        };
        let Ok(len_arr) = <[u8; 4]>::try_from(len_bytes) else {
            break;
        };
        let len = u32::from_be_bytes(len_arr) as usize;
        let Some(ctype) = data.get(pos + 4..pos + 8) else {
            break;
        };
        let Some(chunk_end) = pos
            .checked_add(12)
            .and_then(|v| v.checked_add(len))
            .filter(|&v| v <= data.len())
        else {
            break;
        };
        let Some(chunk_data) = data.get(pos + 8..pos + 8 + len) else {
            break;
        };
        let stored = data
            .get(pos + 8 + len..pos + 12 + len)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
            .map(u32::from_be_bytes);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(ctype);
        hasher.update(chunk_data);
        let computed = hasher.finalize();
        if stored == Some(computed) {
            if !crc_failed {
                good_prefix = chunk_end as u64;
            }
        } else {
            crc_failed = true;
            // D-767 (review N12): bounded as the structural parser's checks.
            if checks.len() < png::MAX_CRC_CHECKS {
                checks.push(png_chunk_crc_check(ctype, pos));
            }
        }
        pos = chunk_end;
    }
    (checks, good_prefix)
}

const PNG_INFLATE_BUFFER: usize = 64 * 1024;

/// Bounded, incremental PNG inflater.  It never materializes the complete
/// decompressed image: compressed IDAT bytes are consumed chunk by chunk and
/// output is checked against the IHDR row layout in a fixed-size buffer.
struct PngInflate {
    inflater: Decompress,
    rows: PngRowCursor,
    expected: usize,
    produced: u64,
    stream_ended: bool,
    out: Vec<u8>,
}

impl PngInflate {
    fn new(expected: usize, rows: PngRowCursor) -> Self {
        Self {
            inflater: Decompress::new(true),
            rows,
            expected,
            produced: 0,
            stream_ended: false,
            out: vec![0u8; PNG_INFLATE_BUFFER],
        }
    }

    fn feed(&mut self, mut input: &[u8]) -> Result<(), String> {
        while !input.is_empty() {
            if self.stream_ended {
                return Err("PNG has IDAT data after the zlib stream ended".into());
            }
            let before_in = self.inflater.total_in();
            let before_out = self.inflater.total_out();
            let status = self
                .inflater
                .decompress(input, &mut self.out, FlushDecompress::None)
                .map_err(|e| format!("PNG IDAT inflate failed: {e}"))?;
            let consumed =
                usize::try_from(self.inflater.total_in() - before_in).unwrap_or(usize::MAX);
            let written =
                usize::try_from(self.inflater.total_out() - before_out).unwrap_or(usize::MAX);
            input = input.get(consumed..).unwrap_or(&[]);
            self.accept_output(written)?;
            if status == InflateStatus::StreamEnd {
                self.stream_ended = true;
                if !input.is_empty() {
                    return Err("PNG has IDAT data after the zlib stream ended".into());
                }
                break;
            }
            if consumed == 0 && written == 0 {
                return Err("PNG IDAT inflate made no progress".into());
            }
        }
        Ok(())
    }

    fn accept_output(&mut self, written: usize) -> Result<(), String> {
        if written == 0 {
            return Ok(());
        }
        let Some(chunk) = self.out.get(..written) else {
            return Err("PNG inflate produced an invalid output span".into());
        };
        self.rows.consume(chunk)?;
        self.produced = self.produced.saturating_add(written as u64);
        if self.produced > self.expected as u64 {
            return Err(format!(
                "PNG decoded more than the expected {} bytes",
                self.expected
            ));
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.stream_ended {
            return Ok(());
        }
        loop {
            let before_out = self.inflater.total_out();
            let status = self
                .inflater
                .decompress(&[], &mut self.out, FlushDecompress::Finish)
                .map_err(|e| format!("PNG IDAT inflate failed: {e}"))?;
            let written =
                usize::try_from(self.inflater.total_out() - before_out).unwrap_or(usize::MAX);
            self.accept_output(written)?;
            if status == InflateStatus::StreamEnd {
                self.stream_ended = true;
                return Ok(());
            }
            if written == 0 {
                return Err("PNG zlib stream did not terminate".into());
            }
        }
    }

    fn finish_and_check(&mut self) -> Result<(), String> {
        self.finish()?;
        if !self.stream_ended {
            return Err("PNG zlib stream did not end".into());
        }
        if self.produced != self.expected as u64 {
            return Err(format!(
                "PNG decoded {} bytes, expected {}",
                self.produced, self.expected
            ));
        }
        self.rows.finish(self.expected)
    }
}

/// Lazy row iterator.  It avoids allocating a `Vec` of offsets for images with
/// many scanlines while still handling Adam7 passes.
struct PngRowIter {
    passes: [(u32, u32, u32, u32); 7],
    pass_count: usize,
    pass_index: usize,
    width: u32,
    height: u32,
    bpp: u8,
    rows_left: u32,
    row_bytes: usize,
}

impl PngRowIter {
    fn new(width: u32, height: u32, bpp: u8, interlace: u8) -> Self {
        let mut passes = png_passes();
        let pass_count = if interlace == 1 {
            passes.len()
        } else {
            if let Some(first) = passes.first_mut() {
                *first = (0, 0, 1, 1);
            }
            1
        };
        Self {
            passes,
            pass_count,
            pass_index: 0,
            width,
            height,
            bpp,
            rows_left: 0,
            row_bytes: 0,
        }
    }

    fn next_row(&mut self) -> Option<usize> {
        loop {
            if self.rows_left == 0 {
                if self.pass_index >= self.pass_count {
                    return None;
                }
                let pass = self.passes.get(self.pass_index)?;
                self.pass_index += 1;
                let (x0, y0, dx, dy) = *pass;
                let pw = pass_dim(self.width, x0, dx);
                let ph = pass_dim(self.height, y0, dy);
                // D-184 (M11): a pass with no columns has no rows either; a
                // decoder writes no filter bytes for it.
                self.rows_left = if pw == 0 { 0 } else { ph };
                self.row_bytes = (pw as usize).checked_mul(self.bpp as usize)?.div_ceil(8);
                continue;
            }
            self.rows_left -= 1;
            return Some(self.row_bytes);
        }
    }
}

struct PngRowCursor {
    rows: PngRowIter,
    row_index: u64,
    row_remaining: usize,
    expecting_filter: bool,
}

impl PngRowCursor {
    fn new(width: u32, height: u32, bpp: u8, interlace: u8) -> Self {
        Self {
            rows: PngRowIter::new(width, height, bpp, interlace),
            row_index: 0,
            row_remaining: 0,
            expecting_filter: true,
        }
    }

    fn consume(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut idx = 0usize;
        while idx < bytes.len() {
            if self.expecting_filter {
                let Some(&filter) = bytes.get(idx) else {
                    break;
                };
                idx += 1;
                if filter > 4 {
                    return Err(format!(
                        "PNG row {} has invalid filter byte {filter}",
                        self.row_index
                    ));
                }
                let Some(row_bytes) = self.rows.next_row() else {
                    return Err("PNG decoded data has more rows than IHDR declares".into());
                };
                self.row_remaining = row_bytes;
                self.row_index += 1;
                self.expecting_filter = row_bytes == 0;
            } else {
                let available = bytes.len() - idx;
                let take = self.row_remaining.min(available);
                if take == 0 {
                    self.expecting_filter = true;
                    continue;
                }
                idx += take;
                self.row_remaining -= take;
                if self.row_remaining == 0 {
                    self.expecting_filter = true;
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, expected: usize) -> Result<(), String> {
        if self.expecting_filter && self.row_remaining == 0 && self.rows.next_row().is_none() {
            Ok(())
        } else {
            Err(format!(
                "PNG row layout does not match the expected {expected} bytes"
            ))
        }
    }
}

/// H-04 R2: PDF repairs additionally require a readable page in the rebuilt
/// document; ordinary decode validation remains purely structural. H-44 adds
/// the candidate's work meter.
pub(crate) fn validate_pdf_repair_detail_meter(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    pdf_validate::validate_for_repair_meter(data, analysis, limits, work)
}

fn expected_png_raw_size(
    width: u32,
    height: u32,
    depth: u8,
    color_type: u8,
    interlace: u8,
) -> Option<usize> {
    let bpp = png_bits_per_pixel(depth, color_type)?;
    let mut total = 0usize;
    if interlace == 1 {
        for (x0, y0, dx, dy) in png_passes() {
            let pw = pass_dim(width, x0, dx);
            let ph = pass_dim(height, y0, dy);
            // D-184 (M11): an empty pass contributes nothing, not a filter
            // byte per row.
            if pw == 0 || ph == 0 {
                continue;
            }
            let row_bytes = (pw as usize).checked_mul(bpp as usize)?.div_ceil(8);
            let row = 1usize.checked_add(row_bytes)?;
            total = total.checked_add((ph as usize).checked_mul(row)?)?;
        }
    } else {
        let row_bytes = (width as usize).checked_mul(bpp as usize)?.div_ceil(8);
        let row = 1usize.checked_add(row_bytes)?;
        total = (height as usize).checked_mul(row)?;
    }
    Some(total)
}

fn png_bits_per_pixel(depth: u8, color_type: u8) -> Option<u8> {
    let channels = match color_type {
        0 | 3 => 1u8,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    depth.checked_mul(channels)
}

fn pass_dim(full: u32, start: u32, step: u32) -> u32 {
    if full <= start {
        0
    } else {
        (full - start).div_ceil(step)
    }
}

fn png_passes() -> [(u32, u32, u32, u32); 7] {
    [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ]
}

/// Print the format registry.
pub fn print_signatures() {
    crate::ui::out_line(format_args!(
        "Lazare built-in signatures and structural validators\n"
    ));
    crate::ui::out_line(format_args!(
        "{:<6} {:<5} {:<28} {:<22} VALIDATION",
        "TYPE", "EXT", "HEADER", "FOOTER"
    ));
    crate::ui::out_line(format_args!(
        "{:-<6} {:-<5} {:-<28} {:-<22} {:-<30}",
        "", "", "", "", ""
    ));
    for spec in &FORMATS {
        let mut header = spec
            .header
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ");
        if spec.header_offset > 0 {
            header = format!("@{} {header}", spec.header_offset);
        }
        crate::ui::out_line(format_args!(
            "{:<6} .{:<4} {:<28} {:<22} {}",
            spec.label, spec.ext, header, spec.footer, spec.validation
        ));
    }
    crate::ui::out_line(format_args!(""));
    crate::ui::out_line(format_args!(
        "Validation rejects headers whose file structure cannot be parsed, which"
    ));
    crate::ui::out_line(format_args!(
        "suppresses most accidental header matches in unallocated space."
    ));
}

#[cfg(test)]
// Test fixtures use fixed slices and expect valid layouts; the production
// validator above remains subject to the deny list.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// D-508 (review R3): every type finds its own registry entry, and
    /// `custom` finds the custom one; none falls back to another type's.
    #[test]
    fn d508_every_type_has_its_own_spec() {
        for kind in FileType::all() {
            assert_eq!(kind.spec().file_type, kind);
        }
        assert_eq!(FileType::Custom.spec().file_type, FileType::Custom);
        assert_eq!(FileType::Custom.spec().ext, CUSTOM_SPEC.ext);
    }

    /// D-302: the JPEG, PNG and SQLite analyzers and the JPEG and PNG decode
    /// checks are charged to the work meter, so a spent budget stops them.
    #[test]
    fn d302_jpeg_png_and_sqlite_work_is_metered() {
        let mut jpeg = b"\xFF\xD8\xFF\xE0".to_vec();
        jpeg.resize(4096, 0);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.resize(4096, 0);
        let mut sqlite = b"SQLite format 3\0".to_vec();
        sqlite.resize(4096, 0);
        let limits = ValidationLimits::default();
        let run = |kind, data: &[u8], meter: &WorkMeter| {
            analyze_with_limits_meter(kind, data, true, PdfEofMode::Last, limits, Some(meter))
        };
        for (kind, data, charged) in [
            (FileType::Jpeg, &jpeg, 4096),
            (FileType::Png, &png, 8192),
            (FileType::Sqlite, &sqlite, 101),
        ] {
            let tight = WorkMeter::new(16);
            assert!(
                matches!(run(kind, data, &tight), Need::WorkLimit),
                "{kind:?}"
            );
            let ample = WorkMeter::new(1 << 20);
            assert!(
                !matches!(run(kind, data, &ample), Need::WorkLimit),
                "{kind:?}"
            );
            assert_eq!(ample.used(), charged, "{kind:?}");
        }
        let analysis = Analysis {
            end: 4096,
            complete: true,
            score: 100,
            width: None,
            height: None,
            notes: Vec::new(),
            repair_suffix: &[],
            integrity_checks: Vec::new(),
            validated_prefix: 0,
        };
        for (kind, data) in [(FileType::Jpeg, &jpeg), (FileType::Png, &png)] {
            let tight = WorkMeter::new(4096);
            assert!(
                validate_deep_detail_meter(kind, data, &analysis, limits, Some(&tight)).is_err()
            );
            let ample = WorkMeter::new(1 << 20);
            assert!(
                validate_deep_detail_meter(kind, data, &analysis, limits, Some(&ample)).is_ok()
            );
            assert_eq!(ample.used(), 8192, "{kind:?}");
        }
    }

    fn d767_chunk(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(kind);
        hasher.update(body);
        out.extend_from_slice(&hasher.finalize().to_be_bytes());
        out
    }

    /// D-767 (review N12): decode validation keeps a bounded number of
    /// bad-CRC notes and checks, as the structural parser does, and counts
    /// the rest, so a flood of tiny bad chunks cannot grow them with the file.
    #[test]
    fn d767_decode_crc_notes_and_checks_are_bounded() {
        use std::io::Write;
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(d767_chunk(
            b"IHDR",
            &[0, 0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0],
        ));
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[0, 0]).unwrap();
        png.extend(d767_chunk(b"IDAT", &z.finish().unwrap()));
        for _ in 0..500 {
            let mut bad = d767_chunk(b"tEXt", b"k\0v");
            let n = bad.len();
            bad[n - 1] ^= 0xff;
            png.extend(bad);
        }
        png.extend(d767_chunk(b"IEND", b""));
        let Need::Analyzed(analysis) = png::analyze(&png, true) else {
            panic!("expected an analysis");
        };
        let detail = validate_png_detail(&png, &analysis, ValidationLimits::default());
        assert_eq!(detail.validation, Validation::Partial);
        assert!(
            detail.notes.len() <= png::MAX_CRC_CHECKS + 2,
            "{:?}",
            detail.notes
        );
        assert!(
            detail.checks.len() <= png::MAX_CRC_CHECKS,
            "{}",
            detail.checks.len()
        );
        assert!(
            detail.notes.iter().any(|n| n.contains("500 PNG chunks")),
            "{:?}",
            detail.notes
        );
    }

    /// D-184 (M11): a 1x1 interlaced gray8 PNG has one non-empty pass, so
    /// its raw size is one filter byte and one pixel, and its row walk has
    /// one row.
    #[test]
    fn d184_empty_adam7_passes_are_skipped() {
        assert_eq!(expected_png_raw_size(1, 1, 8, 0, 1), Some(2));
        let mut rows = PngRowIter::new(1, 1, 8, 1);
        assert_eq!(rows.next_row(), Some(1));
        assert_eq!(rows.next_row(), None);
        // 5x5: every pass has pixels, so nothing changes there.
        let mut total = 0;
        let mut rows = PngRowIter::new(5, 5, 8, 1);
        while let Some(bytes) = rows.next_row() {
            total += 1 + bytes;
        }
        assert_eq!(Some(total), expected_png_raw_size(5, 5, 8, 0, 1));
    }

    #[test]
    fn registry_covers_every_type() {
        for kind in FileType::all() {
            let spec = kind.spec();
            assert_eq!(spec.file_type, kind);
            assert!(!spec.header.is_empty());
        }
    }

    #[test]
    fn defaults_are_every_registered_type() {
        assert_eq!(FileType::defaults(), FileType::all());
    }

    #[test]
    fn d154_a_zip_head_is_a_known_head() {
        assert!(FileType::head_is_known(b"PK\x03\x04\x14\x00"));
        assert!(FileType::head_is_known(b"\x89PNG\r\n\x1a\n"));
        assert!(!FileType::head_is_known(b"PK\x05\x06"));
        assert!(!FileType::head_is_known(b"not a file"));
    }

    #[test]
    fn header_named_excludes_the_shared_zip_signature() {
        let named = FileType::header_named();
        assert!(named.contains(&FileType::Sqlite));
        assert!(!named.contains(&FileType::Docx));
        assert!(!named.contains(&FileType::Xlsx));
        assert!(!named.contains(&FileType::Pptx));
        assert!(!named.contains(&FileType::Zip));
        assert!(named.contains(&FileType::Mp4));
        assert!(named.contains(&FileType::Rar));
    }

    #[test]
    fn png_expected_size_for_1x1_rgba() {
        assert_eq!(expected_png_raw_size(1, 1, 8, 6, 0), Some(5));
    }

    #[test]
    fn h52_trailer_eoi_skip_keeps_the_strict_note() {
        // H-52 skips the full pixel decode when the only strict rejection is
        // trailing entropy before the analysed EOI. The note must stay the
        // one the previous full-decode order produced.
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/bench/corpus/jpeg/jpeg_01_baseline_640x480.jpg"
        );
        let original = std::fs::read(path).unwrap();
        let split = original.len() - 2;
        let mut mutated = original[..split].to_vec();
        mutated.push(0x00);
        mutated.extend_from_slice(&[0xFF, 0xD9]);
        let Need::Analyzed(analysis) = jpeg::analyze(&mutated, true) else {
            panic!("expected a complete JPEG analysis");
        };
        // The pinned decoder still accepts this trailer, so the old order
        // reached the strict note through the decode path as well.
        assert!(jpeg_decoder::Decoder::new(std::io::Cursor::new(&mutated))
            .decode()
            .is_ok());
        let (scan, extra_pos) = jpeg::strict_scan_with_trailer(&mutated);
        assert!(
            matches!(&scan, Some(Err(reason)) if reason == "extra entropy data after the last MCU")
        );
        assert_eq!(extra_pos, Some(split));
        let detail = validate_jpeg_detail(&mutated, &analysis, ValidationLimits::default());
        assert_eq!(detail.validation, Validation::Partial);
        assert_eq!(
            detail.notes,
            vec!["baseline scan does not match the frame: extra entropy data after the last MCU"]
        );
        assert_eq!(detail.validated_bytes, 0);
    }

    /// H-62: the end of a corrupt zlib stream is decoder-internal. The fixed
    /// fixture is 256 five-hundred-byte rows compressed at level 1 with one
    /// bit flipped at compressed byte 452. Reference zlib rejects that byte
    /// ("invalid distance too far back"); `miniz_oxide` 0.9.1 instead consumes
    /// 2189 of the 2195 bytes and stops at the last row boundary, which is why
    /// the four corrupt PNGs of the default image depend on the decoder. A
    /// back-end change must update this pin deliberately; the report names the
    /// decoder in `tool_info.inflate_backend` (D-114).
    #[test]
    fn h62_corrupt_stream_pin_is_backend_specific() {
        const H62_CORRUPT_ZLIB_HEX: &str = concat!(
            "7801ed9d67dfcf7518860f898c90195214299591919595c8de23c908898a54561965144503c9",
            "48464a5156468a06b22a11451221ab21a3501ef5d4f72d38ae9770df9ffbfeff7fe7ef38afe3",
            "841c856faa58a759c75e0346be3263fecaf5dbf7fd7e3e6b81e2e56a346adfe3f1e1e3a6bef3",
            "e1e7dfec39fa77a63c456fab5abf75d73e4f8f796dcea2d59b7f38743243ce6b6eae7457f3fb",
            "7b0f1cf5ea9b0b3efaf2bbfd7ffc9bedea12b7d76c7cef834f3c337edabc655f6cfde9d83f99",
            "f3162b5ded9e360ff41d3276f25b8bd76cd9f5eba9cb7215297547dd169d1e1e347ac2ccf757",
            "6dd8f1cb9fff652f7863f95a4d3af47cf2d997a6bfbb7cedb77b8f9fbd22dff565aa3768dbed",
            "b1a12fbc3e77c9a75fed3e7c3ae355d7de52f9ee969d1f19fcdcc4591f7cbc71e7811317ae2c",
            "54b242eda6f73dd47fc4cb6fbcb762ddb69f7f3b9725ff0d65ef6cd8ae7bbf612f4e797be967",
            "5fff78e4cce5b9afbbb54abd565d1e7deaf949b3177eb2e9fb837f597f74e217abfb9b22fe59",
            "759f53c4a7a0ee0b80f866d53d54104f6bba0755e2315897008868a54b954466d5c575e23d88",
            "ee1510f16e4df75a917869a97b5f4bbc08d7310002aee8b8123ac210c00e1d6108088d8e3004",
            "5d474718a2b1818e30440b081d61887a153ac210953d748421ba90e80843f46bd11186e86ca3",
            "230c5186474718e2c0021d6188a31de22448770d459c99e92eec88fb3ddde9227113aa3b8725",
            "ee8c7527d6c401b7ee769d9002e87c08686d0b5ed10461f0d0c94b082b8c4e8843e87674a621",
            "42e1a4b357115a309d110d1d6108d51c3ac210fa42748421bc90e80843b846d11186f0d7a223",
            "0c210646471842364d58bc750273748421ccf0e80843ac0da0230c31e3808e30c434083ac210",
            "7333c4988d6ec7871848d26d43a15f9ef27521893533dd901bb190a71b0724a60775ab8bc49c",
            "a56ec9131d61887558627b5637bb4bec19eba69c89a168dd4636313eaedb5d2706ed6fb3d540",
            "d11186969d1f9173257484e1de079f9073250e8668c256034547187a3ef9ac9c2ba1230c7d9e",
            "1e23e74ae80843ff112fcbb9123ac23064ec643957226b88266c35507484e105bd68021d6178",
            "552f9a404718a6e84513e808c34cbd68021d6178472f9aa04288266c719d6a219ab0c575ead8",
            "08c3279b7c972b5d1e7deaa27b251a8468c25603a57988266c3550da8568c25603a55388266c",
            "35507ad808c33ebd68027b21f0039f17127b217099cf0bc9c5c1ad70dcef8d7c65c6257fb589",
            "bd10b8d6e785c45e08dcecf342622f046ef37921b1170277f9bc905cfa8f2cad52c2100faacc",
            "b51186ebcb5497732516d808c3cd95ee92732596da0843d93b1bcab912ab6c84e18eba2de45c",
            "89cf433461ab81b2314413b61a285b433461ab81622f040ae33a7b4334618beb1c0ad1842dae",
            "f35b88266c719d53219ab0c575ce8768c25603256388266c3550b28568c25603257788266c35",
            "500a8668c25603a5a88d304cd58b262869230cb384972b772702734adb08c33ce1e54ae34460",
            "4ec5104dd86aa0d80b81437d5e48ec85c0513e2f24f642e08b3e2f24f642e0049f1792f636c2",
            "b05d2f9a40bf3ce58bebe897a77c719dc410282c042ef47921d12f4ff94413e897a77ca209f4",
            "cb533ed104fae5299f6802811b2b4413e9832afae5a9c3a76d3550f4cb537ffc6bab81a25f9e",
            "3a73b9ad068a7e79eabfecb61a28fae5a94c796c35507c2aebb41078e1ca42b61a283e95755a",
            "08cc9cb798ad068a7e79cac795f0a9ac3bf49473257c2aebae7de45c099fcafaa1fe72ae844f",
            "65dd77889c2ba15f9eaad1c856034547181e135eaee44b04e6e808c340e1e5ca3589c01c1d61",
            "1826bc5cb9211198a3230ca385972ba51281393ac2304e2f9a40471826ea4513e808c334bd68",
            "829848354ca4a63550fdf2942faea35f9ef2c575f4cb53beb88e7e79ca17d7d11186f57ad104",
            "892150580814c6751243a0b010288cebc450b44e3481bd10f8ee729d68027b2170d16a9d6802",
            "7b2170c53a9d68027b2170cd169d68021f61c8e1bb5c999d8826f0a9acd342e057bb75a2097c",
            "2aebb410f8dd7e9d68029fca3a2d04fe7844279ac0a7b24e0b81bffca9134da05f9efa5b279a",
            "c0a7b2ae6c174de05359d7b48b26d011862af5d242a02faea3230cb59ad84513e80843fdd676",
            "d1043ac2d0f43ebb68021d6168f3805d34817e79aa9c4e34818e3074d38b26d01186de7ad104",
            "3ac2d04f2f9a40471806e94513e808c370bd68029fca5a78b9724bc295f0a9ac85972bb7275c",
            "097b21b063af01b61a28892150580814c6751243a0b010288ceb24864061215018d7490c81c2",
            "42a030aea3230c2bf5a209ec85c0e77c711d7b2170bc2fae632f044e4aeff70c711d7b2170ba",
            "4f3481bd1038c7279ac05e087ccf279ac05e085cec134da0230c7fe1bb5c491f54f1a9acafb0",
            "8b26f0a9ac73da4513f854d6f9eda2097c2aeb2276d104fae5a9a33ad104fae5a9133a8139fa",
            "e5a97f7402731243a08130dcaa174de05359eb4513f854d67ad1043e95b55e34814f65ad174d",
            "a05f9e2aae134de053590b2f57ce265c099fca5a78b99221e14af854d6c2cb952c0957c2a7b2",
            "165eaee44ab8123ac2f0b85e34818e300c165eae5c9b8826d011866784972b2512d184be10d8",
            "ccc795b01702dbfae23af642e0fdbeb88ebd10d8dd17d7b117021ff6c575748461be5e344162",
            "083ce02b040ae33a8921f098af10288cebe897a7d2fb3d435c47bf3ce5134da05f9ef28926d0",
            "2f4ff94413e897a77ca2097c2a6bbd6802fdf2d4a73a8139fae5a92f750273f4cb535feb04e6",
            "e897a776e804e6e897a7f6e84413f854d6692170a78f2be15359a785c09f7c5c099fca5a2f9a",
            "c0a7b22e6f174de0535957b58b26f0a9ac6bdb4513f854d6f7d84513e897a70ae84413e80843",
            "03e1e5caf14434818e3034175eae9c4c4413e808433be1e5cab94434818e3074125eae5c9688",
            "26d011861e7ad10471b9a28bebc4e58a2eae13a2099d6882c410b8c4570814c6751243e047be",
            "42a030ae9318023ff3150285719dc410b8c1570814c6f5ff01a148b27c",
        );
        let bytes: Vec<u8> = H62_CORRUPT_ZLIB_HEX
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                let text = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(text, 16).unwrap()
            })
            .collect();
        assert_eq!(bytes.len(), 2195, "the fixture must stay pinned");
        let (index, consumed) = zlib_prefix_valid_rows(&[&bytes], 1 << 20, Some(500)).unwrap();
        assert_eq!((index, consumed), (0, 2189));
    }
}
