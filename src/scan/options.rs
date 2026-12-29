//! Scan options (`ScanOptions`, `ScanMode`, `AlignMode`, `SyncMode`) and the
//! default limits behind the command-line flags.

use super::*;

/// Default bound for B-06 gap carving, in volume clusters.
pub const DEFAULT_MAX_GAP_CLUSTERS: u64 = 16;
/// Default bound on candidate joins evaluated by B-06.
pub const DEFAULT_MAX_FRAG_CANDIDATES: usize = 1024;
/// Default `--max-fragments`: the two-fragment joins of B-06 only.
pub const DEFAULT_MAX_FRAGMENTS: usize = 2;
/// Largest accepted `--max-fragments`.
pub const MAX_FRAGMENTS_LIMIT: usize = 8;
/// Default wall-clock budget for B-06 and image reassembly (milliseconds).
/// D-812: a safety net, far above the time that [`DEFAULT_MAX_FRAG_CANDIDATES`]
/// take, so that the result does not depend on the speed of the machine.
pub const DEFAULT_FRAG_TIME_LIMIT_MS: u64 = 5 * 60 * 1000;
/// Default hard limit on header candidates evaluated in one run.
pub const DEFAULT_MAX_CANDIDATES: u64 = 1_000_000;
/// Smallest default work limit for one candidate (analyzer + validator
/// bytes); see [`default_max_work_per_candidate`].
pub const DEFAULT_MAX_WORK_PER_CANDIDATE: u64 = 256 * 1024 * 1024;
/// D-497: the default work limit is this many times `--max-size`. A valid
/// PNG near the size limit costs about five times its size (two analysis
/// passes, two deep-validation passes and the inflated pixel data), so a
/// work limit below that refused files the size limit allows.
pub const MAX_WORK_PER_MAX_SIZE: u64 = 8;

/// D-497: the work limit one candidate gets when `--max-work-per-candidate`
/// is not given: [`MAX_WORK_PER_MAX_SIZE`] times `max_size`, and never less
/// than [`DEFAULT_MAX_WORK_PER_CANDIDATE`].
#[must_use]
pub fn default_max_work_per_candidate(max_size: u64) -> u64 {
    max_size
        .saturating_mul(MAX_WORK_PER_MAX_SIZE)
        .max(DEFAULT_MAX_WORK_PER_CANDIDATE)
}
/// Default cap on bytes written by one scan.
pub const DEFAULT_MAX_OUTPUT: u64 = 4 * 1024 * 1024 * 1024;
/// Default overall scan wall-clock budget in seconds (0 = unlimited).
pub const DEFAULT_TIME_BUDGET_SECS: u64 = 0;
/// D-652: the most worker threads one scan starts; the pool creates every
/// thread at once, so a typo such as `--threads 1000000` would try to start a
/// million before failing.
pub const MAX_THREADS: usize = 1024;
/// Default cap on detailed `regions[]` rows (0 = unlimited; H-27).
pub const DEFAULT_MAX_REGIONS: u64 = 4096;
/// Default of `--min-size` for a truncated file, in bytes. A complete file
/// is written whatever its size unless the option is given.
pub const DEFAULT_MIN_SIZE: u64 = 256;

pub(super) fn effective_max_candidates(opts: &ScanOptions) -> u64 {
    if opts.max_candidates == 0 {
        DEFAULT_MAX_CANDIDATES
    } else {
        opts.max_candidates
    }
}

pub(super) fn effective_max_work(opts: &ScanOptions) -> u64 {
    if opts.max_work_per_candidate == 0 {
        u64::MAX
    } else {
        opts.max_work_per_candidate
    }
}

pub(super) fn effective_max_output(opts: &ScanOptions) -> u64 {
    if opts.max_output == 0 {
        u64::MAX
    } else {
        opts.max_output
    }
}

/// The `ScanMode` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanMode {
    /// Detect volumes and scan their unallocated space and the gaps between
    /// them, or the whole image when no supported volume is found (default).
    /// D-653: it used to say "every allocated and unallocated region".
    #[value(help = "free space of the detected volumes, or the whole image if none is found")]
    Auto,
    /// Scan only unallocated space of the detected volumes.
    #[value(help = "scan only unallocated space")]
    Unallocated,
    /// Treat the whole image as one flat byte stream.
    #[value(help = "treat the whole image as one byte stream")]
    Raw,
    /// Scan only allocated regions of the detected volumes.
    #[value(help = "scan only allocated regions")]
    Allocated,
}

impl ScanMode {
    /// Method.
    pub fn as_str(self) -> &'static str {
        match self {
            ScanMode::Auto => "auto",
            ScanMode::Unallocated => "unallocated",
            ScanMode::Raw => "raw",
            ScanMode::Allocated => "allocated",
        }
    }
}

/// Where a candidate header may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AlignMode {
    /// Every byte is a candidate (the historical behaviour).
    #[default]
    None,
    /// Cluster boundary for FS-aware modes, sector boundary for raw.
    Auto,
    /// Cluster boundary of the volume's data area.
    Cluster,
    /// 512-byte sector boundary.
    Sector,
}

/// Durability policy for written output files (`--sync`, H-38).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    /// Flush each file before it is renamed into place.
    Each,
    /// Flush a bounded batch of files (one `syncfs` on Linux), rename the
    /// batch, then flush the touched directories once.
    #[default]
    Batch,
    /// Do not flush data or directories.
    None,
}

/// Configuration/data structure.
#[derive(Clone)]
pub struct ScanOptions {
    /// File types enabled for this scan.
    pub types: Vec<FileType>,
    /// Scan mode (raw or filesystem-aware).
    pub mode: ScanMode,
    /// Smallest truncated or repaired file to write, in bytes.
    pub min_size: u64,
    /// Smallest complete file to write, in bytes (`--min-size` sets both).
    pub min_complete_size: u64,
    /// Maximum carved file size in bytes.
    pub max_size: u64,
    /// Maximum size for truncated/partial carvings in bytes.
    pub max_truncated_size: u64,
    /// Maximum working memory budget in bytes.
    pub max_memory: u64,
    /// Maximum working memory for one decode validator
    /// (0 = the default validator bound).  The legacy report field
    /// `max_decode_bytes` mirrors this value.
    pub max_validator_memory: u64,
    /// Scan chunk size in bytes.
    pub chunk_size: u64,
    /// Number of worker threads (0 = auto).
    pub threads: usize,
    /// Minimum heuristic score to emit.
    pub min_score: u8,
    /// Whether repair attempts are enabled.
    pub repair: bool,
    /// Score a validated repair on the repaired bytes (§9 Q13; opt-in).
    pub score_repaired: bool,
    /// Emit only complete files when true.
    pub complete_only: bool,
    /// Emit only files whose authoritative validity is verified.
    pub verified_only: bool,
    /// PDF EOF handling mode.
    pub pdf_eof: PdfEofMode,
    /// Whether to dedupe by content hash.
    pub dedupe_hashes: bool,
    /// Whether to suppress nested carvings.
    pub suppress_nested: bool,
    /// Validation mode.
    pub validate: ValidationMode,
    /// Alignment requirement in bytes.
    pub align: AlignMode,
    /// Durability policy for written outputs (H-38; default `batch` after §9 Q14).
    pub sync: SyncMode,
    /// Overwrite existing output when true.
    pub force: bool,
    /// Suppress non-essential console output.
    pub quiet: bool,
    /// Enable verbose console output.
    pub verbose: bool,
    /// Manifest output path, if requested.
    pub manifest: bool,
    /// Partition selection in effect (`largest`, `all` or a 1-based number).
    pub partition: String,
    /// Whether `--include-gaps` added the out-of-partition regions.
    pub include_gaps: bool,
    /// Hard limit on header candidates evaluated (0 = use the default limit).
    pub max_candidates: u64,
    /// Analyzer + validator bytes allowed for one candidate (0 = unlimited).
    pub max_work_per_candidate: u64,
    /// Cap on bytes written by one scan (0 = unlimited).
    pub max_output: u64,
    /// Overall scan wall-clock budget (0 = unlimited).
    pub time_budget: Duration,
    /// Cap on detailed `regions[]` rows; summarisation preserves coverage and
    /// scanned-byte accounting (0 = unlimited; H-27).
    pub max_regions: u64,
    /// Opt in to bounded bifragment gap carving (B-06).
    pub fragment_recovery: bool,
    /// Largest permitted gap between two joined fragments, in clusters.
    pub max_gap: u64,
    /// Maximum number of candidate joins evaluated during a scan.
    pub max_frag_candidates: usize,
    /// Wall-clock budget for the fragment-recovery stage.
    pub frag_time_limit: Duration,
    /// Most fragments one PNG may be assembled from (2 = B-06 as before).
    pub max_fragments: usize,
    /// D-155 (experimental): reassemble JPEG and PNG files in any number of
    /// fragments by boundary continuity; needs `fragment_recovery`.
    pub image_reassembly: bool,
    /// H-27: opt in to a second pass over the free-space stream of each volume.
    pub free_stream: bool,
    /// H-28/H-29: opt in to deleted filesystem metadata recovery.
    pub metadata: bool,
    /// D-153: NTFS history sources the metadata pass also reads.
    pub metadata_history: HistorySources,
    /// D-828: the metadata pass also searches free space for old records.
    pub metadata_orphans: bool,
    /// D-156: opt in to reassembly guided by a file's own index.
    pub index_reassembly: bool,
    /// D-410: user-defined signatures from `--signatures FILE`, carved by a
    /// pass of their own after the built-in types (D-411).
    pub custom_signatures: Option<std::sync::Arc<crate::signatures::custom::CustomSignatures>>,
}

impl ScanOptions {
    /// D-799: the smallest size worth writing. A small prefix is hardly ever
    /// of use, but a complete file is a file whatever its size.
    pub(super) fn size_floor(&self, complete: bool) -> u64 {
        if complete {
            self.min_complete_size
        } else {
            self.min_size
        }
    }

    /// Serialisable snapshot of the effective options for the report.
    pub fn report_options(&self) -> ReportOptions {
        let max_candidates = effective_max_candidates(self);
        let limits = ValidationLimits::new(self.max_validator_memory);
        ReportOptions {
            types: self.types.iter().map(|t| t.ext().to_string()).collect(),
            mode: self.mode.as_str().to_string(),
            min_size: self.min_size,
            min_complete_size: self.min_complete_size,
            max_size: self.max_size,
            max_truncated_size: self.max_truncated_size,
            max_memory: self.max_memory,
            max_decode_bytes: limits.max_png_decoded_bytes,
            max_validator_memory: limits.max_validator_memory,
            chunk_size: self.chunk_size,
            threads: self.threads,
            min_score: self.min_score,
            repair: self.repair,
            complete_only: self.complete_only,
            verified_only: self.verified_only,
            pdf_eof: self.pdf_eof.to_string(),
            dedupe_hashes: self.dedupe_hashes,
            suppress_nested: self.suppress_nested,
            validate: self.validate,
            align: self.align,
            partition: self.partition.clone(),
            include_gaps: self.include_gaps,
            max_candidates,
            max_work_per_candidate: self.max_work_per_candidate,
            max_output: self.max_output,
            time_budget_ms: self.time_budget.as_millis() as u64,
            max_regions: self.max_regions,
            // B-06 fields are omitted entirely when the stage is disabled so
            // the default report remains byte-for-byte compatible.
            fragment_recovery: self.fragment_recovery.then_some(true),
            max_gap: self.fragment_recovery.then_some(self.max_gap),
            max_frag_candidates: self
                .fragment_recovery
                .then_some(self.max_frag_candidates as u64),
            // D-832: the index method has the same limit.
            frag_time_limit_ms: (self.fragment_recovery || self.index_reassembly)
                .then_some(self.frag_time_limit.as_millis() as u64),
            max_fragments: (self.fragment_recovery && self.max_fragments > DEFAULT_MAX_FRAGMENTS)
                .then_some(self.max_fragments as u64),
            image_reassembly: (self.fragment_recovery && self.image_reassembly).then_some(true),
            free_stream: self.free_stream.then_some(true),
            metadata: self.metadata.then_some(true),
            metadata_history: (self.metadata && self.metadata_history.any())
                .then(|| self.metadata_history.names()),
            metadata_orphans: (self.metadata && self.metadata_orphans).then_some(true),
            index_reassembly: self.index_reassembly.then_some(true),
            custom_signatures: self.custom_signatures.as_ref().map(|c| c.report()),
        }
    }
}

/// D-227 (item 50): these are the library's defaults, not the command line's.
/// `lazare scan` passes its own values: a 4 MiB chunk, every partition, gap
/// scanning on and progress shown. `partition`, `include_gaps` and `quiet` are
/// only copied into the report here (the regions to scan come from the
/// caller's `ScanInput`), and `chunk_size` affects speed, not what is found.
impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            types: FileType::all().to_vec(),
            mode: ScanMode::Auto,
            min_size: DEFAULT_MIN_SIZE,
            min_complete_size: 0,
            max_size: 64 * 1024 * 1024,
            max_truncated_size: 16 * 1024 * 1024,
            max_memory: 1024 * 1024 * 1024,
            max_validator_memory: ValidationLimits::default().max_validator_memory,
            chunk_size: 64 * 1024,
            threads: 0,
            min_score: 50,
            repair: false,
            score_repaired: true,
            complete_only: false,
            verified_only: false,
            pdf_eof: PdfEofMode::Smart,
            dedupe_hashes: false,
            suppress_nested: true,
            validate: ValidationMode::Structure,
            align: AlignMode::None,
            sync: SyncMode::Batch,
            force: false,
            quiet: true,
            verbose: false,
            manifest: false,
            partition: "largest".to_string(),
            include_gaps: false,
            max_candidates: DEFAULT_MAX_CANDIDATES,
            max_work_per_candidate: default_max_work_per_candidate(64 * 1024 * 1024),
            max_output: DEFAULT_MAX_OUTPUT,
            time_budget: Duration::from_secs(DEFAULT_TIME_BUDGET_SECS),
            max_regions: DEFAULT_MAX_REGIONS,
            // D-143 (LZ-09): B-06 is opt-in, as on the command line and in
            // DECISIONS; library callers now get the same default.
            fragment_recovery: false,
            max_gap: DEFAULT_MAX_GAP_CLUSTERS,
            max_frag_candidates: DEFAULT_MAX_FRAG_CANDIDATES,
            frag_time_limit: Duration::from_millis(DEFAULT_FRAG_TIME_LIMIT_MS),
            max_fragments: DEFAULT_MAX_FRAGMENTS,
            image_reassembly: false,
            free_stream: false,
            metadata: false,
            metadata_history: HistorySources::NONE,
            metadata_orphans: false,
            index_reassembly: false,
            custom_signatures: None,
        }
    }
}
