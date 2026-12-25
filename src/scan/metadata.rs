//! Optional deleted-metadata pass: files recovered from filesystem metadata.

use super::*;

/// Counters for the optional deleted-metadata pass.
#[derive(Debug, Default, Clone, Copy)]
pub struct MetadataPassStats {
    /// Metadata candidates examined.
    pub candidates: usize,
    /// New rows written by the pass.
    pub added: usize,
    /// Existing rows annotated with additive metadata fields.
    pub attached: usize,
    /// Candidates suppressed because their content hash was already known.
    pub duplicates: usize,
    /// Volumes and candidates whose analysis failed.
    pub parse_failed: usize,
    /// Candidates using unsupported metadata features.
    pub unsupported: usize,
    /// Candidates without a usable file in what is left of their content.
    pub lost: LostEntries,
    /// Entries of which the per-entry cap kept only a prefix (D-151).
    pub clipped: usize,
    /// New rows whose bytes extend a prefix the normal scan had carved (D-151).
    pub extended: usize,
    /// True when the pass stopped at its time limit.
    pub time_limited: bool,
    /// True when a Ctrl-C stopped the pass (D-290).
    pub interrupted: bool,
    /// True when `--max-memory` shortened at least one entry (D-151).
    pub memory_limited: bool,
    /// True when the candidate budget stopped the pass.
    pub candidate_limited: bool,
    /// True when `--max-output` stopped the pass.
    pub output_limited: bool,
    /// H-35: NTFS `$MFT` records examined.
    pub mft_scanned: usize,
    /// H-35: NTFS records skipped by a read error or fixup mismatch.
    pub mft_skipped: usize,
    /// H-35: NTFS records beyond the `$MFT` scan bound.
    pub mft_unscanned: u64,
    /// D-742: entries skipped because their analysis or decode check reached
    /// `--max-work-per-candidate`.
    pub work_limited: usize,
}

/// Deleted entries whose content is no file any more, by reason. None of them
/// is a failure of the pass: a file system keeps the entry of a deleted file
/// long after its space went to other files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LostEntries {
    /// Other files use some of its clusters now.
    pub reused: usize,
    /// It uses a feature that is not supported.
    pub unsupported: usize,
    /// The source could not read all of it.
    pub unreadable: usize,
    /// None of these, and the content is damaged.
    pub damaged: usize,
}

impl LostEntries {
    fn add(&mut self, entry: &fsx::DeletedEntry, read_failed: bool) {
        let count = if entry.unsupported {
            &mut self.unsupported
        } else if read_failed {
            &mut self.unreadable
        } else if entry.overwritten_clusters > 0 {
            &mut self.reused
        } else {
            &mut self.damaged
        };
        *count = count.saturating_add(1);
    }
}

impl std::fmt::Display for LostEntries {
    /// For the `METADATA` note; empty when there are none.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reasons = [
            (self.reused, "whose clusters other files use now"),
            (self.unsupported, "with unsupported features"),
            (self.unreadable, "with unreadable content"),
            (self.damaged, "with damaged content"),
        ];
        let mut lead = "; no file is left of ";
        for (count, reason) in reasons.into_iter().filter(|(count, _)| *count > 0) {
            write!(f, "{lead}{count} {reason}")?;
            lead = ", ";
        }
        Ok(())
    }
}

/// One metadata result, either a new row or additive fields for an existing one.
#[derive(Debug, Clone)]
pub struct MetadataResult {
    /// The reconstructed file row (new or additive only).
    pub file: CarvedFile,
    /// Index of an existing row to annotate, or `None` for a new row.
    pub attach_to: Option<usize>,
    /// Index of an existing carved row that is a byte-identical prefix of this
    /// new row (D-151). The caller cross-references the two rows; neither is
    /// removed.
    pub extends: Option<usize>,
}

/// Bundled inputs for [`run_metadata_pass`].
///
/// The pass has grown beyond a readable argument list; grouping the inputs
/// also keeps the output-budget baseline together with the write path.
pub struct MetadataPassSpec<'a> {
    /// Physical image source, shared with the normal scan.
    pub source: &'a dyn ImageSource,
    /// Volumes selected for this run.
    pub volumes: &'a [FsInfo],
    /// Rows produced by the normal and free-stream passes.
    pub existing: &'a [CarvedFile],
    /// Effective scan options (all CLI filters apply here too).
    pub opts: &'a ScanOptions,
    /// Directory for newly written metadata rows.
    pub out_dir: &'a Path,
    /// First sequence number for newly written rows.
    pub start_seq: u64,
    /// Hashes already present in the report, updated in place.
    pub known: &'a mut HashSet<String>,
    /// Bytes already written by earlier passes, charged to `--max-output`.
    pub initial_output_bytes: u64,
    /// Metadata read policy and unreadable-region log (H-43).
    pub reads: MetadataReads<'a>,
    /// Cooperative interrupt of the scan, when the CLI installed one (D-290).
    pub interrupt: Option<&'a Interrupt>,
}

/// The option that bounds how many bytes of one deleted entry are read, kept
/// for the warning text (D-151).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CapSource {
    /// `--max-size`
    Size,
    /// `--max-memory`, less the cache
    Memory,
    /// `--max-output`
    Output,
}

impl CapSource {
    pub(super) fn flag(self) -> &'static str {
        match self {
            Self::Size => "--max-size",
            Self::Memory => "--max-memory",
            Self::Output => "--max-output",
        }
    }

    /// Memory keeps its historical code; the other two share the new one.
    pub(super) fn warning_code(self) -> &'static str {
        match self {
            Self::Memory => "METADATA_MEMORY_LIMIT",
            Self::Size | Self::Output => "METADATA_TRUNCATED_BY_LIMITS",
        }
    }
}

/// Most named warnings of one code a pass lists; the `METADATA` summary still
/// counts every clipped entry.
const NAMED_WARNING_LIMIT: usize = 32;

/// Limits of one pass and the option that bounds a single entry (D-151).
///
/// One entry is read up to the smallest of `--max-size`, the memory left after
/// what the source and volumes hold (`held_bytes`, D-307), and `--max-output`: the same per-file bound the normal
/// carve uses, instead of constants that silently won over `--max-size`. The
/// pass runs after the scan and holds one entry at a time.
///
/// D-311: the NTFS history readers (`--metadata-history`) split
/// `max_work_bytes` between the journal bytes they read and what they keep
/// while they parse, so their peak stays inside that figure, which is itself
/// inside the memory left.
pub(super) fn metadata_limits(opts: &ScanOptions, held_bytes: u64) -> (MetadataLimits, CapSource) {
    let mut limits = DEFAULT_METADATA_LIMITS;
    // `0` is the existing CLI spelling of "unlimited" for memory/output;
    // candidate limits use the scan-wide effective default.
    let memory = if opts.max_memory == 0 {
        u64::MAX
    } else {
        opts.max_memory
            .saturating_sub(held_bytes.min(opts.max_memory))
    };
    let output = effective_max_output(opts);
    let mut cap = (opts.max_size, CapSource::Size);
    if memory < cap.0 {
        cap = (memory, CapSource::Memory);
    }
    if output < cap.0 {
        cap = (output, CapSource::Output);
    }
    // D-799: which floor holds is known once an entry's data is parsed.
    limits.min_size = opts
        .min_size
        .min(opts.min_complete_size)
        .max(limits.min_size);
    limits.max_entry_bytes = cap.0;
    limits.max_output_bytes = output;
    limits.max_candidates = effective_max_candidates(opts);
    limits.max_entries = limits
        .max_entries
        .min(usize::try_from(limits.max_candidates).unwrap_or(usize::MAX));
    limits.max_work_bytes = limits.max_work_bytes.min(memory);
    limits.max_mft_scan_bytes = limits.max_mft_scan_bytes.min(memory);
    limits.time_budget = opts.time_budget;
    limits.history = opts.metadata_history;
    (limits, cap.1)
}

/// D-381: the ext inode-table scan reports through the same warning codes as
/// the NTFS `$MFT` scan, in its own words, and leaves the `$MFT` counters of
/// the summary note alone.
fn push_ext_scan_warnings(
    fs: &str,
    scan: &fsx::MetadataScanStats,
    state: &mut MetadataPassState<'_>,
) {
    if scan.mft_skipped > 0 {
        state.warnings.push(Warning::new(
            "METADATA_MFT_SKIPPED",
            format!(
                "{fs} inode scan skipped {} inode(s) or inode tree(s) with a checksum mismatch or read error",
                scan.mft_skipped
            ),
        ));
    }
    if scan.mft_unscanned > 0 {
        state.warnings.push(Warning::new(
            "METADATA_MFT_LIMIT",
            format!(
                "{fs} inode scan examined {} inode(s) and left {} unscanned at the byte budget, the time budget or the deleted-entry limit",
                scan.mft_scanned, scan.mft_unscanned
            ),
        ));
    }
}

fn metadata_cluster(offset: u64, volume: &FsInfo) -> Option<u64> {
    let rel = offset.checked_sub(volume.data_start)?;
    if volume.cluster_size == 0 || rel % volume.cluster_size != 0 {
        return None;
    }
    let index = rel / volume.cluster_size;
    Some(index.saturating_add(volume.kind.first_cluster_number()))
}

/// D-392, D-393: what was checked for an entry rebuilt from a freed XFS inode.
fn push_xfs_checks(entry: &fsx::DeletedEntry, checks: &mut Vec<ValidationCheck>) {
    checks.push(ValidationCheck::new(
        "inode_checksum",
        Some(true),
        "inode and block-map checksums, self-numbers and owners verified on version 5 volumes; mismatching ones skipped",
    ));
    checks.push(ValidationCheck::new(
        "block_map",
        Some(!entry.notes.iter().any(|n| n == fsx::xfs::NOTE_MAP_INCOMPLETE)),
        "extent records left in the freed inode checked against the volume geometry and the walk limits",
    ));
    checks.push(ValidationCheck::new(
        "size",
        None,
        "the size was cleared when the inode was freed; the content end comes from the file format",
    ));
}

fn metadata_checks(entry: &fsx::DeletedEntry) -> Vec<ValidationCheck> {
    let mut checks = Vec::new();
    checks.push(ValidationCheck::new(
        "metadata_source",
        Some(true),
        entry.metadata_source,
    ));
    match entry.metadata_source {
        _ if entry.is_fat_source() => {
            if entry.lfn_recovered || entry.lfn_checksum_mismatch {
                checks.push(ValidationCheck::new(
                    "lfn_checksum",
                    Some(!entry.lfn_checksum_mismatch),
                    if entry.lfn_checksum_mismatch {
                        "LFN checksum did not bind to the recovered 8.3 name; the long name was dropped"
                    } else {
                        "LFN checksum bound to the original 8.3 name"
                    },
                ));
            }
        }
        fsx::ext4::SOURCE_INODE | fsx::ext4::SOURCE_JOURNAL => {
            checks.push(ValidationCheck::new(
                "inode_checksum",
                Some(true),
                "inode checksum verified where the volume has metadata_csum; mismatching inodes skipped",
            ));
            checks.push(ValidationCheck::new(
                "block_map",
                Some(
                    !entry
                        .notes
                        .iter()
                        .any(|n| n == fsx::ext4::NOTE_MAP_INCOMPLETE),
                ),
                "extent tree or block pointers checked against the volume and the walk limits",
            ));
            if entry.notes.iter().any(|n| n == fsx::ext4::NOTE_EXTENT_CSUM) {
                checks.push(ValidationCheck::new(
                    "extent_checksum",
                    Some(false),
                    "an extent tree block checksum does not match",
                ));
            }
        }
        fsx::xfs::SOURCE_INODE => push_xfs_checks(entry, &mut checks),
        crate::fs::exfat::METADATA_SOURCE => {
            let mismatch = entry
                .notes
                .iter()
                .any(|n| n == "entry_set_checksum_mismatch");
            checks.push(ValidationCheck::new(
                "entry_set",
                Some(!mismatch),
                if mismatch {
                    "exFAT entry-set checksum does not match the deleted entries"
                } else {
                    "exFAT entry-set checksum matches the deleted entries"
                },
            ));
        }
        _ => {
            checks.push(ValidationCheck::new(
                "fixup",
                Some(true),
                "update-sequence fixups applied; mismatching records skipped",
            ));
            checks.push(ValidationCheck::new(
                "runlist_bounds",
                Some(!entry.notes.iter().any(|n| {
                    n == "runlist_out_of_bounds" || n == "runlist_not_contiguous_from_start"
                })),
                "runlist cluster bounds checked",
            ));
        }
    }
    match entry.metadata_source {
        fsx::ntfs::LOGFILE_SOURCE => checks.push(ValidationCheck::new(
            "history_source",
            None,
            "runlist rebuilt from an older $MFT record image kept in $LogFile; the record may describe an earlier version of the file",
        )),
        fsx::ntfs::VSS_SOURCE => checks.push(ValidationCheck::new(
            "history_source",
            None,
            "runlist and bytes read through a Volume Shadow Copy snapshot, as the volume stood when the snapshot was taken",
        )),
        fsx::ext4::SOURCE_JOURNAL => checks.push(ValidationCheck::new(
            "history_source",
            None,
            "block map and size read from a copy of the inode kept in the ext journal; the copy may describe an earlier version of the file",
        )),
        _ => {}
    }
    if entry.is_fat_source()
        || entry.metadata_source == "ntfs_deleted_mft"
        || entry.metadata_source == fsx::ntfs::LOGFILE_SOURCE
        || entry.metadata_source == crate::fs::exfat::METADATA_SOURCE
        || entry.metadata_source == fsx::ext4::SOURCE_INODE
        || entry.metadata_source == fsx::ext4::SOURCE_JOURNAL
        || entry.metadata_source == fsx::xfs::SOURCE_INODE
    {
        if entry.allocation_unknown {
            checks.push(ValidationCheck::new(
                "overwritten_clusters",
                None,
                "allocation state could not be read; overwrite state is unknown",
            ));
        } else {
            checks.push(ValidationCheck::new(
                "overwritten_clusters",
                Some(entry.overwritten_clusters == 0),
                format!(
                    "{} cluster(s)/run(s) marked allocated after deletion",
                    entry.overwritten_clusters
                ),
            ));
        }
    }
    checks
}

/// The bytes of one deleted entry, read into a single buffer.
struct Materialized {
    data: Vec<u8>,
    fragments: Vec<Fragment>,
    read_failed: bool,
    /// True when a piece had to be cut to fit `max_entry_bytes` here. The
    /// readers already clip to the same cap, so this is a safety net.
    clipped: bool,
}

/// Read the pieces of `entry`, at most `max_entry_bytes` in all, straight into
/// one zero-filled buffer: no per-piece copy and no growth by doubling, so the
/// working set is the entry itself (D-151). Sparse runs and unreadable ranges
/// stay zero, and every piece keeps its place.
fn materialize_metadata(
    source: &dyn ImageSource,
    entry: &fsx::DeletedEntry,
    limits: &MetadataLimits,
) -> Materialized {
    let mut remaining = limits.max_entry_bytes;
    let mut clipped = false;
    let mut plan: Vec<(&fsx::MetadataPiece, usize)> = Vec::with_capacity(entry.pieces.len());
    for piece in &entry.pieces {
        let allowed = piece.length.min(remaining);
        clipped |= allowed < piece.length;
        remaining = remaining.saturating_sub(allowed);
        match usize::try_from(allowed) {
            Ok(0) => {}
            Ok(length) => plan.push((piece, length)),
            Err(_) => clipped = true,
        }
    }
    let total = plan
        .iter()
        .fold(0usize, |sum, (_, len)| sum.saturating_add(*len));
    let mut data = vec![0u8; total];
    let mut fragments = Vec::new();
    let mut read_failed = false;
    let mut at = 0usize;
    for (piece, length) in plan {
        let end = at.saturating_add(length);
        let Some(dst) = data.get_mut(at..end) else {
            read_failed = true;
            break;
        };
        match piece.kind {
            MetadataPieceKind::Physical => match piece.physical_start {
                Some(offset) => {
                    if read_exact_at(source, dst, offset).is_err() {
                        read_failed = true;
                    }
                    fragments.push(Fragment {
                        offset,
                        len: length as u64,
                    });
                }
                None => read_failed = true,
            },
            MetadataPieceKind::Sparse => {}
            MetadataPieceKind::Resident => match &piece.resident_bytes {
                Some(bytes) => {
                    let used = bytes.len().min(length);
                    if let (Some(to), Some(from)) = (dst.get_mut(..used), bytes.get(..used)) {
                        to.copy_from_slice(from);
                    }
                }
                None => read_failed = true,
            },
        }
        at = end;
    }
    Materialized {
        data,
        fragments,
        read_failed,
        clipped,
    }
}

struct MetadataPassCtx<'a> {
    source: &'a dyn ImageSource,
    existing: &'a [CarvedFile],
    volumes: &'a [FsInfo],
    opts: &'a ScanOptions,
    out_dir: &'a Path,
    limits: &'a MetadataLimits,
    /// Option that bounds one entry, named in clip warnings (D-151).
    cap: CapSource,
    vlimits: ValidationLimits,
    deadline: Option<Instant>,
    reads: MetadataReads<'a>,
}

struct MetadataPassState<'a> {
    stats: &'a mut MetadataPassStats,
    warnings: &'a mut Vec<Warning>,
    files: &'a mut Vec<MetadataResult>,
    seq: &'a mut u64,
    written: &'a mut u64,
    known: &'a mut HashSet<String>,
    /// Clipped entries recovered so far, by prefix hash and declared size.
    clipped_known: HashSet<(String, u64)>,
}

fn take_metadata_pass(
    state: &mut MetadataPassState<'_>,
) -> (Vec<MetadataResult>, MetadataPassStats, Vec<Warning>) {
    (
        std::mem::take(state.files),
        std::mem::take(state.stats),
        std::mem::take(state.warnings),
    )
}

/// How a warning names one deleted file: its recovered name and where the
/// filesystem keeps its record (D-151).
fn describe_entry(entry: &fsx::DeletedEntry) -> String {
    let name = entry
        .name
        .as_deref()
        .map_or_else(|| "(no name)".to_string(), |name| format!("'{name}'"));
    match (entry.record_number, entry.record_offset) {
        (Some(number), _) => format!("{name} (NTFS MFT record {number})"),
        (None, Some(at)) => format!("{name} (directory entry at byte {at})"),
        (None, None) => name,
    }
}

/// Push a per-file warning unless the pass already listed
/// [`NAMED_WARNING_LIMIT`] of the same code; `stats.clipped` keeps the total.
fn push_named_warning(state: &mut MetadataPassState<'_>, warning: Warning) {
    let listed = state
        .warnings
        .iter()
        .filter(|listed| listed.code == warning.code)
        .count();
    if listed < NAMED_WARNING_LIMIT {
        state.warnings.push(warning);
    }
}

/// D-290: true once the pass must stop, and records why: a first Ctrl-C or
/// the end of the time budget.
fn metadata_stop_reached(ctx: &MetadataPassCtx<'_>, stats: &mut MetadataPassStats) -> bool {
    if ctx.reads.stop.interrupt.is_some_and(Interrupt::requested) {
        stats.interrupted = true;
        return true;
    }
    if ctx
        .deadline
        .is_some_and(|deadline| Instant::now() >= deadline)
    {
        stats.time_limited = true;
        return true;
    }
    false
}

fn deleted_entries_for_volume(
    ctx: &MetadataPassCtx<'_>,
    volume: &FsInfo,
    state: &mut MetadataPassState<'_>,
) -> Option<Vec<fsx::DeletedEntry>> {
    let max_len = ctx
        .source
        .len()
        .saturating_sub(volume.offset)
        .min(volume.length);
    let volume_ctx = VolumeCtx {
        source: ctx.source,
        offset: volume.offset,
        max_len,
        partition_index: volume.partition_index,
        partition_type: volume.partition_type.clone(),
        reads: ctx.reads,
        fat: volume.fat_cache.as_deref(),
    };
    match catch_unwind(AssertUnwindSafe(|| {
        fsx::deleted_entries_for(&volume_ctx, volume, ctx.limits)
    })) {
        Ok(Ok(deleted)) if volume.kind.is_ext() || volume.kind == crate::fs::FsKind::Xfs => {
            let fs = if volume.kind.is_ext() { "ext" } else { "XFS" };
            push_ext_scan_warnings(fs, &deleted.scan, state);
            Some(deleted.entries)
        }
        Ok(Ok(deleted)) => {
            state.stats.mft_scanned = state
                .stats
                .mft_scanned
                .saturating_add(deleted.scan.mft_scanned);
            if deleted.scan.mft_skipped > 0 {
                state.stats.mft_skipped = state
                    .stats
                    .mft_skipped
                    .saturating_add(deleted.scan.mft_skipped);
                state.warnings.push(Warning::new(
                    "METADATA_MFT_SKIPPED",
                    format!(
                        "NTFS $MFT record scan skipped {} damaged record(s) with a fixup or read error",
                        deleted.scan.mft_skipped
                    ),
                ));
            }
            if deleted.scan.mft_unscanned > 0 {
                state.stats.mft_unscanned = state
                    .stats
                    .mft_unscanned
                    .saturating_add(deleted.scan.mft_unscanned);
                state.warnings.push(Warning::new(
                    "METADATA_MFT_LIMIT",
                    format!(
                        "NTFS $MFT record scan examined {} record(s) and left {} unscanned at the byte budget or the deleted-entry limit",
                        deleted.scan.mft_scanned, deleted.scan.mft_unscanned
                    ),
                ));
            }
            if volume.kind == crate::fs::FsKind::Ntfs {
                push_history_warnings(ctx, &deleted.scan.history, state);
            }
            Some(deleted.entries)
        }
        // D-601: a volume whose reads the deadline or Ctrl-C cut short is
        // reported by the pass's own stop, not as a parse failure.
        Ok(Err(_)) if metadata_stop_reached(ctx, state.stats) => None,
        Ok(Err(error)) => {
            volume_failed(state, volume, &format!("{error:#}"));
            None
        }
        Err(payload) => {
            let why = panic_message(payload.as_ref());
            volume_failed(state, volume, &format!("panic, contained: {why}"));
            None
        }
    }
}

fn volume_failed(state: &mut MetadataPassState<'_>, volume: &FsInfo, why: &str) {
    state.stats.parse_failed = state.stats.parse_failed.saturating_add(1);
    state.warnings.push(Warning::new(
        "METADATA_PARSE_FAILED",
        format!(
            "the deleted entries of the {} volume at byte {} could not be read: {why}",
            volume.kind, volume.offset
        ),
    ));
}

/// D-153: say what the NTFS history sources found, and what they could not.
fn push_history_warnings(
    ctx: &MetadataPassCtx<'_>,
    history: &fsx::HistoryStats,
    state: &mut MetadataPassState<'_>,
) {
    let sources = ctx.limits.history;
    if !sources.any() {
        return;
    }
    let mut parts = Vec::new();
    if sources.logfile {
        parts.push(format!(
            "$LogFile: {} page(s), {} skipped, {} $MFT operation(s), {} record image(s), {} entr(y/ies) added",
            history.logfile_pages,
            history.logfile_bad_pages,
            history.logfile_mft_ops,
            history.logfile_images,
            history.logfile_entries
        ));
    }
    if sources.vss {
        parts.push(format!(
            "shadow copies: {} store(s), {} entr(y/ies) added",
            history.vss_stores, history.vss_entries
        ));
    }
    if sources.usn && history.usn_absent {
        parts.push("$UsnJrnl: not found (the change journal is off)".to_string());
    } else if sources.usn {
        parts.push(format!(
            "$UsnJrnl: {} record(s), {} deletion(s), {} with no recoverable runlist",
            history.usn_records, history.usn_deletes, history.usn_unrecovered
        ));
    }
    state.warnings.push(Warning::new(
        "METADATA_HISTORY",
        format!("NTFS history sources read: {}", parts.join("; ")),
    ));
    if history.limited {
        state.warnings.push(Warning::new(
            "METADATA_HISTORY_LIMIT",
            "an NTFS history source was cut short by the metadata work or entry budget",
        ));
    }
    if history.unreadable > 0 {
        state.warnings.push(Warning::new(
            "METADATA_HISTORY_UNREADABLE",
            format!(
                "{} selected NTFS history source(s) could not be found or read",
                history.unreadable
            ),
        ));
    }
}

/// D-742 (review N17): each type tried for an entry is one candidate for
/// `--max-work-per-candidate`, as in the carve stage, and its decode check
/// shares that candidate's counter. The counter of the accepted type is
/// returned with it.
fn metadata_analysis_for_entry(
    ctx: &MetadataPassCtx<'_>,
    state: &mut MetadataPassState<'_>,
    entry: &fsx::DeletedEntry,
    (data, read_failed): (&[u8], bool),
) -> Option<(FileType, Analysis, WorkCounter)> {
    if data.len() < ctx.limits.min_size as usize {
        return None;
    }
    // D-799: below `--min-size` only a complete file is wanted. Anything else
    // that small is left out for its size.
    let small = (data.len() as u64) < ctx.opts.min_size;
    let matching: Vec<FileType> = FileType::all()
        .into_iter()
        .filter(|kind| kind.matches_head(data))
        .collect();
    if matching.is_empty() {
        if !small {
            state.stats.lost.add(entry, read_failed);
        }
        return None;
    }
    // The OOXML types and ZIP share one header (D-137, D-142): try each selected type and
    // keep the first one its analyzer accepts. Every other header names one
    // type, so the legacy path is a single attempt as before.
    let selected: Vec<FileType> = matching
        .into_iter()
        .filter(|kind| ctx.opts.types.contains(kind))
        .collect();
    if selected.is_empty() {
        return None;
    }
    // A deleted-entry size is authoritative: the reconstructed buffer is exact,
    // so footer parsers must not ask for trailing bytes.
    let mut work_limited = false;
    let found = selected.into_iter().find_map(|kind| {
        let mut work = WorkCounter::new(effective_max_work(ctx.opts));
        let meter = work.meter();
        let need = analyze_with_limits_meter(
            kind,
            data,
            true,
            ctx.opts.pdf_eof,
            ctx.vlimits,
            Some(&meter),
        );
        work.absorb(&meter);
        match need {
            Need::Analyzed(analysis) => Some((kind, analysis, work)),
            Need::WorkLimit => {
                work_limited = true;
                None
            }
            Need::More | Need::Reject(_) => None,
        }
    });
    let Some((kind, analysis, work)) = found else {
        if work_limited {
            state.stats.work_limited = state.stats.work_limited.saturating_add(1);
        } else if !small {
            state.stats.lost.add(entry, read_failed);
        }
        return None;
    };
    if small && !analysis.complete {
        return None;
    }
    let prefix = analysis.end.min(data.len());
    // D-151: an entry that the per-entry cap clipped is the front of a real
    // file, bounded already by `--max-size`, the memory left and `--max-output`,
    // so it is kept as a partial row whatever `--max-truncated-size` says.
    // That limit is for a file that is truncated in the image itself.
    if !analysis.complete
        && entry.clipped_from.is_none()
        && prefix as u64 > ctx.opts.max_truncated_size
    {
        // The named warning below is this file's report. Counting it as a
        // parse failure too would add an anonymous "could not be parsed" line
        // for a file that parsed fine and was dropped for its size (D-151).
        state.warnings.push(Warning::for_candidate(
            "TRUNCATED_TOO_LARGE",
            format!(
                "truncated deleted file {} is {prefix} byte(s), exceeding --max-truncated-size {}",
                describe_entry(entry),
                ctx.opts.max_truncated_size,
            ),
            kind,
            entry.record_offset.unwrap_or(0),
            prefix as u64,
        ));
        return None;
    }
    if analysis.score < ctx.opts.min_score || (ctx.opts.complete_only && !analysis.complete) {
        return None;
    }
    Some((kind, analysis, work))
}

fn metadata_labels(
    entry: &fsx::DeletedEntry,
    detail: &ValidationDetail,
    analysis: &Analysis,
    read_failed: bool,
    budget_limited: bool,
) -> (Validation, Status, Validity, String, Vec<String>) {
    let downgrade = entry.unsupported
        || entry.overwritten_clusters > 0
        || entry.allocation_unknown
        || entry.lfn_checksum_mismatch
        || read_failed
        || budget_limited
        || entry.has_nonphysical_pieces()
        || entry.notes.iter().any(|n| {
            matches!(
                n.as_str(),
                "uninitialized_tail"
                    | "truncated_by_volume"
                    | "truncated_by_limits"
                    | "runlist_short"
            )
        });
    let (mut validation, mut status, mut validity) = (
        detail.validation,
        analysis.status(false),
        Validity::from_legacy(detail.validation, analysis.status(false)),
    );
    if validation == Validation::Decoded {
        validation = Validation::Structure;
    }
    if validity == Validity::Verified {
        validity = Validity::Structural;
    }
    let reason = if downgrade {
        validation = Validation::Partial;
        status = Status::Truncated;
        validity = Validity::Partial;
        if entry.unsupported {
            "unsupported"
        } else if entry.overwritten_clusters > 0 {
            "overwritten_clusters"
        } else if entry.allocation_unknown {
            "allocation_state_unknown"
        } else if read_failed {
            "metadata_read_failed"
        } else if budget_limited || entry.clipped_from.is_some() {
            "truncated_by_limits"
        } else {
            "metadata_validation_incomplete"
        }
        .to_string()
    } else {
        validity_reason_code_raw(validation, status, validity, &detail.checks)
    };

    let mut notes = entry.notes.clone();
    notes.extend(detail.notes.iter().cloned());
    if budget_limited && !notes.iter().any(|n| n == "truncated_by_limits") {
        notes.push("truncated_by_limits".to_string());
    }
    if downgrade && !notes.iter().any(|n| n == "metadata_downgraded") {
        notes.push("metadata_downgraded".to_string());
    }
    (validation, status, validity, reason, notes)
}

fn metadata_seq_path(
    ctx: &MetadataPassCtx<'_>,
    state: &mut MetadataPassState<'_>,
    data: &[u8],
    attach_to: Option<usize>,
    kind: FileType,
    physical: u64,
) -> Result<(u64, String)> {
    match attach_to {
        Some(index) => Ok((
            ctx.existing.get(index).map_or(*state.seq, |row| row.seq),
            ctx.existing
                .get(index)
                .map_or_else(String::new, |row| row.path.clone()),
        )),
        None => {
            let filename = format!(
                "{:05}_{}_{:016x}.{}",
                *state.seq,
                kind.ext(),
                physical,
                kind.ext()
            );
            // D-143 (LZ-05): the same private temporary file and rename as
            // every other carved result, so a planted symlink or a crash
            // never leaves a half-written or redirected metadata file.
            write_file_atomic(&ctx.out_dir.join(&filename), data, ctx.opts.sync).with_context(
                || {
                    format!(
                        "cannot write metadata result '{filename}' to '{}'",
                        ctx.out_dir.display()
                    )
                },
            )?;
            Ok((*state.seq, filename))
        }
    }
}

struct MetadataRowSpec<'a> {
    entry: &'a fsx::DeletedEntry,
    volume: &'a FsInfo,
    kind: FileType,
    analysis: &'a Analysis,
    detail: &'a ValidationDetail,
    data_len: u64,
    hash: String,
    fragments: Vec<Fragment>,
    physical: u64,
    size: u64,
    row_seq: u64,
    path: String,
    validation: Validation,
    status: Status,
    validity: Validity,
    reason: String,
    notes: Vec<String>,
    contiguous_assumed: bool,
}

fn metadata_carved_file(spec: &MetadataRowSpec<'_>, ctx: &MetadataPassCtx<'_>) -> CarvedFile {
    CarvedFile {
        seq: spec.row_seq,
        file_type: spec.kind,
        offset: spec.physical,
        size: spec.size,
        carved_size: spec.data_len,
        sha256: spec.hash.clone(),
        status: spec.status,
        score: spec.analysis.score,
        width: spec.analysis.width,
        height: spec.analysis.height,
        repaired: false,
        path: spec.path.clone(),
        notes: spec.notes.clone(),
        validation: spec.validation,
        validity: spec.validity,
        validity_reason: spec.reason.clone(),
        tail_trimmed_bytes: 0,
        aligned: aligned(spec.physical, ctx.opts.align, ctx.volumes),
        nested_in: None,
        sha256_output: None,
        repair_validated: false,
        recovered_rows: None,
        total_rows: None,
        recovered_fraction: None,
        validated_bytes: spec.detail.validated_bytes,
        lba: spec.physical / u64::from(spec.volume.bytes_per_sector.max(1)),
        cluster: metadata_cluster(spec.physical, spec.volume),
        partition_index: spec.volume.partition_index,
        extent_id: 0,
        allocated: Some(false),
        source: crate::scan::file_source::METADATA.to_string(),
        fragments: spec.fragments.clone(),
        validation_checks: spec
            .detail
            .checks
            .iter()
            .cloned()
            .chain(metadata_checks(spec.entry))
            .collect(),
        checks: None,
        confidence: None,
        alternatives: None,
        join: None,
        join_alternatives: None,
        sha256_original: None,
        original_name: spec.entry.name.clone(),
        mtime: spec.entry.mtime.clone(),
        contiguous_assumed: spec.contiguous_assumed.then_some(true),
        overwritten_clusters: if spec.entry.allocation_unknown {
            None
        } else {
            Some(spec.entry.overwritten_clusters)
        },
        metadata_notes: Some(spec.entry.notes.clone()),
        sparse_bytes: Some(spec.entry.sparse_bytes()),
        signature: None,
    }
}

/// Warning for an entry of which the per-entry cap kept only a prefix.
fn clip_warning(
    ctx: &MetadataPassCtx<'_>,
    entry: &fsx::DeletedEntry,
    kind: FileType,
    physical: u64,
    kept: usize,
) -> Option<Warning> {
    let declared = entry.clipped_from?;
    Some(Warning::for_candidate(
        ctx.cap.warning_code(),
        format!(
            "deleted file {} declares {declared} byte(s) but {} kept only the first {kept}: \
             the recovered file is partial; raise {} to read more",
            describe_entry(entry),
            ctx.cap.flag(),
            ctx.cap.flag()
        ),
        kind,
        physical,
        declared,
    ))
}

/// The existing carved row, if any, whose file is a byte-identical prefix of
/// `data` read from the same offset (D-151).
///
/// Only plain `carve` rows qualify, and the prefix is proven by its SHA-256, so
/// a repaired, trimmed or stitched row never matches by accident.
fn extended_row(existing: &[CarvedFile], physical: u64, data: &[u8]) -> Option<usize> {
    existing.iter().position(|row| {
        row.source == crate::scan::file_source::CARVE
            && row.offset == physical
            && !row.repaired
            && row.sha256_output.is_none()
            && row.carved_size > 0
            && row.carved_size < data.len() as u64
            && usize::try_from(row.carved_size)
                .ok()
                .and_then(|len| data.get(..len))
                .is_some_and(|prefix| sha256_hex(prefix) == row.sha256)
    })
}

/// Where a metadata result belongs among the rows of the normal scan.
struct Placement {
    /// Size the row reports.
    size: u64,
    /// Existing row that holds the same bytes and only gets the new fields.
    attach_to: Option<usize>,
    /// Existing row that is a byte-identical prefix of the new row.
    extends: Option<usize>,
}

/// Decide how the bytes of `entry` relate to the rows the normal scan wrote.
///
/// A clipped entry reports the size the filesystem declares, and a row holding
/// the same bytes is matched on what was actually read. Annotation is decided
/// by location, not content hash: when the normal pass already carved the same
/// bytes, its row is kept and gets only the metadata fields (D-151).
fn place_metadata_row(
    existing: &[CarvedFile],
    entry: &fsx::DeletedEntry,
    data: &[u8],
    physical: u64,
    attachable: bool,
) -> Placement {
    let size = entry
        .clipped_from
        .unwrap_or_else(|| entry.total_length().max(data.len() as u64));
    let same_len = if entry.clipped_from.is_some() {
        data.len() as u64
    } else {
        size
    };
    let attach_to = attachable
        .then(|| {
            existing
                .iter()
                .position(|row| row.offset == physical && row.size == same_len)
        })
        .flatten();
    let extends = if attach_to.is_none() && attachable {
        extended_row(existing, physical, data)
    } else {
        None
    };
    Placement {
        size,
        attach_to,
        extends,
    }
}

/// Rows of the same pass that mention each other, as `extends_seq_N` notes.
fn extension_note(existing: &[CarvedFile], extends: Option<usize>) -> Option<String> {
    let row = existing.get(extends?)?;
    Some(format!("extends_seq_{}", row.seq))
}

/// Whether a row with these bytes was already recovered. A clipped entry is
/// only the front of a larger file, so it repeats another clipped entry that
/// declares the same size and starts the same way, and nothing else: a long
/// file must not vanish behind a short one that happens to begin like it
/// (D-151).
fn already_recovered(
    state: &mut MetadataPassState<'_>,
    entry: &fsx::DeletedEntry,
    hash: &str,
) -> bool {
    match entry.clipped_from {
        Some(declared) => !state.clipped_known.insert((hash.to_string(), declared)),
        None => !state.known.insert(hash.to_string()),
    }
}

/// D-189 (B6): analyse and deep-validate one deleted entry, containing a
/// panic in either as the carve stage does: the entry is skipped and named
/// in a `METADATA_PARSE_FAILED` warning, and the pass goes on.
fn analyze_entry_contained(
    ctx: &MetadataPassCtx<'_>,
    state: &mut MetadataPassState<'_>,
    entry: &fsx::DeletedEntry,
    (data, read_failed): (&[u8], bool),
) -> Option<(FileType, Analysis, ValidationDetail)> {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        test_panic_probe(
            entry.record_offset.unwrap_or(u64::MAX - 1),
            "metadata_analyze",
        );
        let (kind, analysis, work) =
            metadata_analysis_for_entry(ctx, state, entry, (data, read_failed))?;
        let prefix = analysis.end.min(data.len());
        let checked = data.get(..prefix).unwrap_or(data);
        // D-742: the decode check is metered with the analysis.
        let meter = work.meter();
        match validate_deep_detail_meter(kind, checked, &analysis, ctx.vlimits, Some(&meter)) {
            Ok(detail) => Some((kind, analysis, detail)),
            Err(_) => {
                state.stats.work_limited = state.stats.work_limited.saturating_add(1);
                None
            }
        }
    }));
    match outcome {
        Ok(found) => found,
        Err(payload) => {
            state.stats.parse_failed = state.stats.parse_failed.saturating_add(1);
            let name = entry.name.as_deref().unwrap_or("(no name)");
            push_named_warning(
                state,
                Warning::new(
                    "METADATA_PARSE_FAILED",
                    format!(
                        "analysis of deleted entry {name} panicked and was contained: {}",
                        panic_message(payload.as_ref())
                    ),
                ),
            );
            None
        }
    }
}

/// Process one deleted entry. `false` means the output budget stopped the pass.
fn process_metadata_entry(
    ctx: &MetadataPassCtx<'_>,
    state: &mut MetadataPassState<'_>,
    volume: &FsInfo,
    entry: &fsx::DeletedEntry,
) -> Result<bool> {
    state.stats.candidates = state.stats.candidates.saturating_add(1);
    if entry.unsupported {
        state.stats.unsupported = state.stats.unsupported.saturating_add(1);
    }
    let Materialized {
        mut data,
        mut fragments,
        mut read_failed,
        mut clipped,
    } = materialize_metadata(ctx.source, entry, ctx.limits);
    let Some((mut kind, mut analysis, mut detail)) =
        analyze_entry_contained(ctx, state, entry, (&data, read_failed))
    else {
        return Ok(true);
    };
    // D-393: an XFS entry runs to the end of its last block because the
    // freed inode lost its size; the analyser's end of the content is the
    // file's end, so the entry is cut there and read again.
    let trimmed;
    let entry = if entry.size_from_content() && analysis.end < data.len() {
        let mut cut = entry.clone();
        cut.trim_to(analysis.end as u64);
        let again = materialize_metadata(ctx.source, &cut, ctx.limits);
        let content = (&again.data[..], again.read_failed);
        let Some(found) = analyze_entry_contained(ctx, state, &cut, content) else {
            return Ok(true);
        };
        (kind, analysis, detail) = found;
        data = again.data;
        fragments = again.fragments;
        read_failed = again.read_failed;
        clipped = again.clipped;
        trimmed = cut;
        &trimmed
    } else {
        entry
    };
    let budget_limited = clipped;
    let hash = sha256_hex(&data);

    // Resident and sparse bytes have no stable physical start. Never annotate an
    // unrelated offset-0 carve with those fields.
    let attachable = !entry.has_nonphysical_pieces() && !fragments.is_empty();
    let physical = fragments
        .first()
        .map(|fragment| fragment.offset)
        .or(entry.record_offset)
        .unwrap_or(0);
    let Placement {
        size,
        attach_to,
        extends,
    } = place_metadata_row(ctx.existing, entry, &data, physical, attachable);
    let duplicate = already_recovered(state, entry, &hash);
    if attach_to.is_none() && duplicate {
        state.stats.duplicates = state.stats.duplicates.saturating_add(1);
        return Ok(true);
    }
    let (validation, status, validity, reason, mut notes) =
        metadata_labels(entry, &detail, &analysis, read_failed, budget_limited);
    let extension = extension_note(ctx.existing, extends);
    if let Some(note) = &extension {
        notes.push(note.clone());
    }
    // Reserve the whole write before touching the filesystem: a single write
    // must never push the run past --max-output.
    if attach_to.is_none() && ctx.limits.max_output_bytes != u64::MAX {
        let needed = (*state.written).saturating_add(data.len() as u64);
        if needed > ctx.limits.max_output_bytes {
            // D-207: the caller names how many entries were left unwritten.
            state.stats.output_limited = true;
            return Ok(false);
        }
        *state.written = needed;
    }
    // Count and name a clipped entry only once its row is sure to be written:
    // an entry stopped by --max-output above is reported by that warning.
    if entry.clipped_from.is_some() {
        state.stats.clipped = state.stats.clipped.saturating_add(1);
        state.stats.memory_limited |= ctx.cap == CapSource::Memory;
        if let Some(warning) = clip_warning(ctx, entry, kind, physical, data.len()) {
            push_named_warning(state, warning);
        }
    }
    let (row_seq, path) = metadata_seq_path(ctx, state, &data, attach_to, kind, physical)?;
    let mut file = metadata_carved_file(
        &MetadataRowSpec {
            entry,
            volume,
            kind,
            analysis: &analysis,
            detail: &detail,
            data_len: data.len() as u64,
            hash,
            fragments,
            physical,
            size,
            row_seq,
            path,
            validation,
            status,
            validity,
            reason,
            notes,
            contiguous_assumed: entry.contiguity_assumed() && attachable,
        },
        ctx,
    );
    if let (Some(note), Some(extra)) = (extension, file.metadata_notes.as_mut()) {
        extra.push(note);
    }
    state.files.push(MetadataResult {
        attach_to,
        file,
        extends,
    });
    if attach_to.is_some() {
        state.stats.attached = state.stats.attached.saturating_add(1);
    } else {
        *state.seq = (*state.seq).saturating_add(1);
        state.stats.added = state.stats.added.saturating_add(1);
        if extends.is_some() {
            state.stats.extended = state.stats.extended.saturating_add(1);
        }
    }
    Ok(true)
}

fn append_metadata_pass_warnings(
    state: &mut MetadataPassState<'_>,
    max_candidates: u64,
    max_work: u64,
) {
    if state.stats.interrupted {
        state.warnings.push(Warning::new(
            "METADATA_INTERRUPTED",
            "deleted-metadata pass stopped at a Ctrl-C",
        ));
    }
    if state.stats.time_limited {
        state.warnings.push(Warning::new(
            "METADATA_TIME_LIMIT",
            "deleted-metadata pass stopped at its time limit",
        ));
    }
    if state.stats.candidate_limited {
        state.warnings.push(Warning::new(
            "METADATA_CANDIDATE_LIMIT",
            format!("deleted-metadata pass stopped at its {max_candidates} candidate limit"),
        ));
    }
    if state.stats.work_limited > 0 {
        // D-742: the same code as a carve candidate that reached the limit.
        state.warnings.push(Warning::new(
            "WORK_LIMIT",
            format!(
                "deleted-metadata pass skipped {} candidate(s) whose analysis or validation \
                 reached --max-work-per-candidate ({} bytes); raise it to examine them",
                state.stats.work_limited, max_work
            ),
        ));
    }
    if state.stats.unsupported > 0 {
        state.warnings.push(Warning::new(
            "METADATA_UNSUPPORTED",
            format!(
                "{} deleted metadata candidate(s) used unsupported features and were not verified",
                state.stats.unsupported
            ),
        ));
    }
}

/// Recover deleted FAT, exFAT, NTFS and ext entries and turn them into report rows.
///
/// The pass is deliberately additive: it never rewrites results from the normal
/// scan, and metadata alone never promotes a file to `verified`. A file that
/// cannot be written ends it with a warning, as in the scan's write stage.
pub fn run_metadata_pass(
    spec: MetadataPassSpec<'_>,
) -> (Vec<MetadataResult>, MetadataPassStats, Vec<Warning>) {
    let MetadataPassSpec {
        source,
        volumes,
        existing,
        opts,
        out_dir,
        start_seq,
        known,
        initial_output_bytes,
        mut reads,
        interrupt,
    } = spec;
    // D-307: the container index, its cache and the volume maps stay held
    // while the pass runs; the pass reads one source at a time.
    let held = super::budget::FixedCharge::measure(source, volumes, (&[], &[]), 1).total();
    let (limits, cap) = metadata_limits(opts, held);
    let deadline = if limits.time_budget.is_zero() {
        None
    } else {
        Instant::now().checked_add(limits.time_budget)
    };
    reads.stop = MetadataStop {
        deadline,
        interrupt,
    };
    // D-308: no single FAT, bitmap or table read may take more than the
    // memory the pass has.
    reads.max_read_bytes = if opts.max_memory == 0 {
        0
    } else {
        opts.max_memory
            .saturating_sub(held.min(opts.max_memory))
            .max(1)
    };
    let mut stats = MetadataPassStats::default();
    let mut warnings = Vec::new();
    let mut files = Vec::new();
    let mut seq = start_seq;
    let mut written = initial_output_bytes;
    if opts.verified_only {
        warnings.push(Warning::new(
            "METADATA_VERIFIED_ONLY",
            "deleted metadata cannot establish verified validity, so no metadata rows were written",
        ));
        return (files, stats, warnings);
    }

    let ctx = MetadataPassCtx {
        source,
        existing,
        volumes,
        opts,
        out_dir,
        limits: &limits,
        cap,
        vlimits: ValidationLimits::new(opts.max_validator_memory),
        deadline,
        reads,
    };
    let mut state = MetadataPassState {
        stats: &mut stats,
        warnings: &mut warnings,
        files: &mut files,
        seq: &mut seq,
        written: &mut written,
        known,
        clipped_known: HashSet::new(),
    };
    'volumes: for volume in volumes {
        if metadata_stop_reached(&ctx, state.stats) {
            break;
        }
        let Some(entries) = deleted_entries_for_volume(&ctx, volume, &mut state) else {
            continue;
        };
        for (index, entry) in entries.iter().enumerate() {
            if metadata_stop_reached(&ctx, state.stats) {
                break;
            }
            if state.stats.candidates as u64 >= ctx.limits.max_candidates {
                state.stats.candidate_limited = true;
                break;
            }
            let full = ctx.limits.max_output_bytes != u64::MAX
                && *state.written >= ctx.limits.max_output_bytes;
            let more = if full {
                false
            } else {
                match process_metadata_entry(&ctx, &mut state, volume, entry) {
                    Ok(more) => more,
                    Err(error) => {
                        // D-805: the files written before this one are
                        // reported (H-57).
                        let message = format!("{error:#}");
                        let failed = Warning::new("OUTPUT_WRITE_FAILED", message);
                        state.warnings.push(failed);
                        break 'volumes;
                    }
                }
            };
            if !more {
                // D-207 (Low 2): count the entries of this volume that were
                // not written, not the ones already processed.
                state.stats.output_limited = true;
                let unwritten = entries.len().saturating_sub(index);
                state.warnings.push(output_limit_warning(
                    unwritten,
                    *state.written,
                    ctx.limits.max_output_bytes,
                ));
                return take_metadata_pass(&mut state);
            }
        }
    }
    append_metadata_pass_warnings(&mut state, limits.max_candidates, effective_max_work(opts));
    take_metadata_pass(&mut state)
}
