//! Optional deleted-metadata pass: files recovered from filesystem metadata.

use super::*;
use crate::fs::orphans::Orphans;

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
    /// New rows that start where another row starts and hold other bytes
    /// (D-825).
    pub differing: usize,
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
    /// What `--recover orphans` came to (D-828).
    pub orphans: OrphanPassStats,
}

/// Counters of the search for old records in free space (D-828).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OrphanPassStats {
    /// Bytes of free space searched.
    pub searched_bytes: u64,
    /// Records found there.
    pub records: usize,
    /// Rows added or annotated from them.
    pub files: usize,
    /// Files they describe whose clusters no longer hold the whole file.
    pub left_out: usize,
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
    /// D-838: no place its first cluster may have been holds a file that fits
    /// the recorded size and name.
    pub start_unknown: usize,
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
            (self.start_unknown, "whose first cluster is not known"),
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
    /// An existing row that starts at the same byte as this new row and holds
    /// other bytes, or only the first of them (D-151, D-825). The caller
    /// cross-references the two rows; neither is removed.
    pub related: Option<RelatedRow>,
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
    // D-831: what the pass holds grows with `--max-memory`. The limits were
    // fixed (4096 deleted files, a cluster map of 64 MiB), and no option could
    // raise them for a large volume.
    let share = memory / 16;
    limits.max_work_bytes = share.clamp(limits.max_work_bytes, 1 << 30).min(memory);
    limits.max_bitmap_bytes = limits.max_work_bytes.max(memory / 4);
    let entries = (share / fsx::ENTRY_COST).max(4096);
    limits.max_entries = usize::try_from(entries.min(limits.max_candidates)).unwrap_or(usize::MAX);
    limits.time_budget = opts.time_budget;
    limits.history = opts.metadata_history;
    (limits, cap.1)
}

/// D-381: the ext and XFS inode scans report through the same warning codes as
/// the NTFS `$MFT` scan, in their own words, and leave the `$MFT` counters of
/// the summary note alone. So do the directory walks (D-831): on FAT and exFAT
/// a directory left out hides its files, on ext and XFS it hides names.
fn push_scan_warnings(
    kind: fsx::FsKind,
    scan: &fsx::MetadataScanStats,
    state: &mut MetadataPassState<'_>,
) {
    const LIMITS: &str = "at the byte budget, the time budget or the deleted-entry limit";
    let fs = if kind.is_ext() {
        "ext".to_string()
    } else {
        kind.to_string()
    };
    let mut warn = |code: &'static str, message: String| {
        state.warnings.push(Warning::new(code, message));
    };
    if scan.mft_skipped > 0 {
        warn(
            "METADATA_MFT_SKIPPED",
            format!(
                "{fs} inode scan skipped {} inode(s) or inode tree(s) with a checksum mismatch or read error",
                scan.mft_skipped
            ),
        );
    }
    if scan.mft_unscanned > 0 {
        warn(
            "METADATA_MFT_LIMIT",
            format!(
                "{fs} inode scan examined {} inode(s) and left {} unscanned {LIMITS}",
                scan.mft_scanned, scan.mft_unscanned
            ),
        );
    }
    if scan.journal_cut {
        warn(
            "METADATA_MFT_LIMIT",
            format!(
                "{fs} journal was read only in part {LIMITS} or because a part of it could not be read, so deleted files may be missing"
            ),
        );
    }
    if scan.dirs_skipped > 0 {
        warn(
            "METADATA_MFT_SKIPPED",
            format!(
                "{fs} directory walk skipped {} cluster(s) that could not be read",
                scan.dirs_skipped
            ),
        );
    }
    if scan.dirs_unread > 0 {
        let lost = if kind.is_ext() || kind == fsx::FsKind::Xfs {
            "names of deleted files"
        } else {
            "deleted files"
        };
        warn(
            "METADATA_MFT_LIMIT",
            format!(
                "{fs} directory walk left at least {} director(y/ies) unread {LIMITS}, so {lost} may be missing",
                scan.dirs_unread
            ),
        );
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
    push_origin_checks(entry, &mut checks);
    if entry.is_fat_source()
        || entry.metadata_source == fsx::ntfs::MFT_SOURCE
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

/// What a row owes to a place other than the volume's own current records: a
/// journal, a snapshot, an old record, or clusters the reader had to choose.
fn push_origin_checks(entry: &fsx::DeletedEntry, checks: &mut Vec<ValidationCheck>) {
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
    if entry.is_orphan() {
        checks.push(ValidationCheck::new(
            "orphan_record",
            None,
            "the record was found in free space and nothing on the volume leads to it; its clusters are free, and the bytes check out as one whole file",
        ));
    }
    if entry.skips_clusters() {
        checks.push(ValidationCheck::new(
            "cluster_layout",
            None,
            "the file system no longer names the clusters after the first; the ones other files hold were left out, and the bytes check out as one whole file",
        ));
    }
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
    /// Existing rows that this pass annotated so far.
    annotated: HashSet<usize>,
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
    let inode = matches!(
        entry.metadata_source,
        fsx::xfs::SOURCE_INODE | fsx::ext4::SOURCE_INODE | fsx::ext4::SOURCE_JOURNAL
    );
    let record = if inode { "inode" } else { "NTFS MFT record" };
    match (entry.record_number, entry.record_offset) {
        (Some(number), _) => format!("{name} ({record} {number})"),
        (None, Some(at)) if entry.metadata_source == fsx::ntfs::MFT_SOURCE => {
            format!("{name} ({record} at byte {at})")
        }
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

/// How the parsers read `volume`.
fn volume_ctx<'a>(ctx: &MetadataPassCtx<'a>, volume: &'a FsInfo) -> VolumeCtx<'a> {
    let max_len = ctx
        .source
        .len()
        .saturating_sub(volume.offset)
        .min(volume.length);
    VolumeCtx {
        source: ctx.source,
        offset: volume.offset,
        max_len,
        partition_index: volume.partition_index,
        partition_type: volume.partition_type.clone(),
        reads: ctx.reads,
        fat: volume.fat_cache.as_deref(),
    }
}

fn deleted_entries_for_volume(
    ctx: &MetadataPassCtx<'_>,
    volume: &FsInfo,
    state: &mut MetadataPassState<'_>,
) -> Option<fsx::DeletedEntries> {
    let volume_ctx = volume_ctx(ctx, volume);
    match catch_unwind(AssertUnwindSafe(|| {
        fsx::deleted_entries_for(&volume_ctx, volume, ctx.limits)
    })) {
        Ok(Ok(deleted)) if volume.kind != fsx::FsKind::Ntfs => {
            push_scan_warnings(volume.kind, &deleted.scan, state);
            Some(deleted)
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
            push_history_warnings(ctx, &deleted.scan.history, state);
            Some(deleted)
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

/// A file found in the bytes of an entry, and what its checks said.
struct Checked {
    kind: FileType,
    analysis: Analysis,
    detail: ValidationDetail,
    /// The file ends where the bytes of the entry end.
    fills_entry: bool,
}

impl Checked {
    /// D-827: whether these bytes are one whole file as far as its format can
    /// tell: it is complete and no check of its content failed. Where the
    /// content could not be checked (a progressive JPEG, an encrypted
    /// archive), the file has to end at the very byte the entry ends at.
    fn is_whole(&self) -> bool {
        let content = match self.detail.validation {
            Validation::Decoded | Validation::Structure => true,
            Validation::Unverified => self.fills_entry,
            Validation::Partial => false,
        };
        self.analysis.complete && content && !self.detail.checks.iter().any(|c| c.ok == Some(false))
    }
}

/// What the bytes of one entry came to. Nothing is counted here, because more
/// than one place may be read for one entry (D-827).
enum Examined {
    /// A file of a selected type.
    File(Box<Checked>),
    /// Left out by an option; nothing to count.
    LeftOut,
    /// No file is left in the content.
    Lost,
    /// Its analysis or validation reached `--max-work-per-candidate`.
    WorkLimited,
    /// A truncated file above `--max-truncated-size`.
    TooLong(Warning),
    /// The analysis panicked and was contained.
    Panicked(String),
}

/// The bytes read for one entry, and what they came to.
struct Reading<'a> {
    entry: std::borrow::Cow<'a, fsx::DeletedEntry>,
    content: Materialized,
    examined: Examined,
}

impl<'a> Reading<'a> {
    fn new(
        ctx: &MetadataPassCtx<'_>,
        entry: std::borrow::Cow<'a, fsx::DeletedEntry>,
    ) -> Reading<'a> {
        let content = materialize_metadata(ctx.source, &entry, ctx.limits);
        let examined = examine_contained(ctx, &entry, &content.data);
        Reading {
            entry,
            content,
            examined,
        }
    }

    fn is_whole(&self) -> bool {
        !self.content.read_failed
            && matches!(&self.examined, Examined::File(checked) if checked.is_whole())
    }

    /// D-838: a whole file that ends at the size the entry records, of a type
    /// its name does not contradict.
    fn fits_record(&self) -> bool {
        self.is_whole()
            && matches!(&self.examined, Examined::File(checked)
                if checked.fills_entry && name_fits_type(self.entry.name.as_deref(), checked.kind))
    }

    fn into_owned(self) -> Reading<'static> {
        Reading {
            entry: std::borrow::Cow::Owned(self.entry.into_owned()),
            content: self.content,
            examined: self.examined,
        }
    }
}

/// D-838: the type a file name's extension stands for, when it names one of
/// the carved types.
fn type_of_name(name: &str) -> Option<FileType> {
    let (_, ext) = name.rsplit_once('.')?;
    Some(match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" => FileType::Jpeg,
        "png" => FileType::Png,
        "pdf" => FileType::Pdf,
        "docx" | "docm" | "dotx" | "dotm" => FileType::Docx,
        "xlsx" | "xlsm" | "xltx" | "xltm" => FileType::Xlsx,
        "pptx" | "pptm" | "ppsx" | "potx" => FileType::Pptx,
        "mp4" | "m4v" | "m4a" | "mov" => FileType::Mp4,
        "zip" => FileType::Zip,
        "rar" => FileType::Rar,
        "sqlite" | "sqlite3" | "db3" => FileType::Sqlite,
        _ => return None,
    })
}

/// D-838: whether a name agrees with the type found in the content. A name
/// without a known extension agrees with everything, and the ZIP-based types
/// agree with one another.
fn name_fits_type(name: Option<&str>, kind: FileType) -> bool {
    let zip_family = |t: FileType| {
        matches!(
            t,
            FileType::Zip | FileType::Docx | FileType::Xlsx | FileType::Pptx
        )
    };
    match name.and_then(type_of_name) {
        None => true,
        Some(named) => named == kind || (zip_family(named) && zip_family(kind)),
    }
}

/// D-827: read a deleted entry from the place where its bytes check out.
///
/// A FAT entry names only the first cluster, and the run that starts there is
/// the file unless it was split. When that run holds no whole file, or runs
/// into clusters that are in use now, the places that
/// [`fsx::DeletedEntry::other_layouts`] proposes are read too, and the first
/// one that holds a whole file is taken. Without one the run stays, with the
/// labels it always had. One buffer is held at a time.
fn read_best_layout<'a>(
    ctx: &MetadataPassCtx<'_>,
    volume: &FsInfo,
    claims: &[Extent],
    entry: &'a fsx::DeletedEntry,
) -> Reading<'a> {
    use std::borrow::Cow;
    // D-838: an entry that lost the high half of its first cluster is read at
    // each place it may have meant; the first reading whose content fits the
    // recorded size and name is taken.
    if !entry.start_guesses.is_empty() {
        let mut main = entry.clone();
        let guesses = std::mem::take(&mut main.start_guesses);
        let mut first = None;
        for guess in std::iter::once(main).chain(guesses) {
            let reading = read_best_layout(ctx, volume, claims, &guess).into_owned();
            if reading.fits_record() {
                return reading;
            }
            first.get_or_insert(reading);
        }
        if let Some(reading) = first {
            return reading;
        }
    }
    let run = || Reading::new(ctx, Cow::Borrowed(entry));
    if !entry.contiguity_assumed() {
        return run();
    }
    if entry.overwritten_clusters == 0 {
        let reading = run();
        if reading.is_whole() {
            return reading;
        }
    }
    entry
        .other_layouts(&volume.free_extents, claims)
        .into_iter()
        .map(|other| Reading::new(ctx, Cow::Owned(other)))
        .find(Reading::is_whole)
        .unwrap_or_else(run)
}

/// D-742 (review N17): each type tried for an entry is one candidate for
/// `--max-work-per-candidate`, as in the carve stage, and its decode check
/// shares that candidate's counter.
fn examine(ctx: &MetadataPassCtx<'_>, entry: &fsx::DeletedEntry, data: &[u8]) -> Examined {
    if data.len() < ctx.limits.min_size as usize {
        return Examined::LeftOut;
    }
    // D-799: below `--min-size` only a complete file is wanted. Anything else
    // that small is left out for its size.
    let small = (data.len() as u64) < ctx.opts.min_size;
    let lost = if small {
        Examined::LeftOut
    } else {
        Examined::Lost
    };
    let matching: Vec<FileType> = FileType::all()
        .into_iter()
        .filter(|kind| kind.matches_head(data))
        .collect();
    if matching.is_empty() {
        return lost;
    }
    // The OOXML types and ZIP share one header (D-137, D-142): try each selected type and
    // keep the first one its analyzer accepts. Every other header names one
    // type, so the legacy path is a single attempt as before.
    let selected: Vec<FileType> = matching
        .into_iter()
        .filter(|kind| ctx.opts.types.contains(kind))
        .collect();
    if selected.is_empty() {
        return Examined::LeftOut;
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
        return if work_limited {
            Examined::WorkLimited
        } else {
            lost
        };
    };
    if small && !analysis.complete {
        return Examined::LeftOut;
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
        // The named warning is this file's report. Counting it as a parse
        // failure too would add an anonymous "could not be parsed" line for a
        // file that parsed fine and was dropped for its size (D-151).
        return Examined::TooLong(Warning::for_candidate(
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
    }
    if analysis.score < ctx.opts.min_score || (ctx.opts.complete_only && !analysis.complete) {
        return Examined::LeftOut;
    }
    let checked = data.get(..prefix).unwrap_or(data);
    // D-742: the decode check is metered with the analysis.
    let meter = work.meter();
    match validate_deep_detail_meter(kind, checked, &analysis, ctx.vlimits, Some(&meter)) {
        Ok(detail) => Examined::File(Box::new(Checked {
            kind,
            fills_entry: analysis.end == data.len(),
            analysis,
            detail,
        })),
        Err(_) => Examined::WorkLimited,
    }
}

/// D-189 (B6): [`examine`] with a panic contained as the carve stage does.
fn examine_contained(
    ctx: &MetadataPassCtx<'_>,
    entry: &fsx::DeletedEntry,
    data: &[u8],
) -> Examined {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        test_panic_probe(
            entry.record_offset.unwrap_or(u64::MAX - 1),
            "metadata_analyze",
        );
        examine(ctx, entry, data)
    }));
    outcome.unwrap_or_else(|payload| Examined::Panicked(panic_message(payload.as_ref())))
}

/// Count what the bytes of an entry came to, and return the file, if any.
fn account(
    state: &mut MetadataPassState<'_>,
    entry: &fsx::DeletedEntry,
    examined: Examined,
    read_failed: bool,
) -> Option<Checked> {
    match examined {
        Examined::File(checked) => return Some(*checked),
        Examined::LeftOut => {}
        Examined::Lost => state.stats.lost.add(entry, read_failed),
        Examined::WorkLimited => {
            state.stats.work_limited = state.stats.work_limited.saturating_add(1);
        }
        Examined::TooLong(warning) => state.warnings.push(warning),
        // The entry is skipped and named, and the pass goes on (D-189).
        Examined::Panicked(why) => {
            state.stats.parse_failed = state.stats.parse_failed.saturating_add(1);
            let name = entry.name.as_deref().unwrap_or("(no name)");
            push_named_warning(
                state,
                Warning::new(
                    "METADATA_PARSE_FAILED",
                    format!("analysis of deleted entry {name} panicked and was contained: {why}"),
                ),
            );
        }
    }
    None
}

fn metadata_labels(
    entry: &fsx::DeletedEntry,
    kind: FileType,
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
        || entry.has_filled_in_pieces()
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
    // D-838: a name whose extension names another type than the content is a
    // sign that the name belongs to another file.
    let mut reason = reason;
    if !name_fits_type(entry.name.as_deref(), kind) {
        notes.push("name_extension_differs".to_string());
        if matches!(validity, Validity::Verified | Validity::Structural) {
            validity = Validity::Suspect;
            reason = "name_type_mismatch".to_string();
        }
    }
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
                "{}{:05}_{}_{physical:016x}.{}",
                volume_folder(ctx.volumes, physical),
                *state.seq,
                kind.ext(),
                kind.ext()
            );
            let path = ctx.out_dir.join(&filename);
            // D-143 (LZ-05): the same private temporary file and rename as
            // every other carved result, so a planted symlink or a crash
            // never leaves a half-written or redirected metadata file.
            crate::util::create_dir_beneath(ctx.out_dir, path.parent().unwrap_or(ctx.out_dir))
                .map_err(anyhow::Error::from)
                .and_then(|()| write_file_atomic(&path, data, ctx.opts.sync))
                .with_context(|| {
                    format!(
                        "cannot write metadata result '{filename}' to '{}'",
                        ctx.out_dir.display()
                    )
                })?;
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

/// How a new metadata row relates to a row that starts at the same byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelatedRow {
    /// Index of a carved row that is a byte-identical prefix of the new row
    /// (D-151).
    Extends(usize),
    /// Index of a row whose file starts at the same byte and holds other
    /// bytes (D-825).
    DiffersFrom(usize),
}

impl RelatedRow {
    /// Index of the row in the report.
    pub fn index(self) -> usize {
        match self {
            Self::Extends(index) | Self::DiffersFrom(index) => index,
        }
    }

    /// The note the new row gets, naming the older one.
    fn note(self, existing: &[CarvedFile]) -> Option<String> {
        let seq = existing.get(self.index())?.seq;
        Some(match self {
            Self::Extends(_) => format!("extends_seq_{seq}"),
            Self::DiffersFrom(_) => format!("differs_from_seq_{seq}"),
        })
    }

    /// The note the older row gets, naming the new one.
    pub fn back_note(self, seq: u64) -> String {
        match self {
            Self::Extends(_) => format!("extended_by_seq_{seq}"),
            Self::DiffersFrom(_) => format!("differs_from_seq_{seq}"),
        }
    }
}

/// Where a metadata result belongs among the rows of the normal scan.
struct Placement {
    /// Size the row reports.
    size: u64,
    /// Existing row that holds the same bytes and only gets the new fields.
    attach_to: Option<usize>,
    /// Existing row that starts at the same byte with other content.
    related: Option<RelatedRow>,
}

/// A recovered entry as [`place_metadata_row`] compares it with the rows of
/// the normal scan.
struct Recovered<'a> {
    entry: &'a fsx::DeletedEntry,
    data: &'a [u8],
    hash: &'a str,
    physical: u64,
    /// The clusters were only assumed (FAT) and what they hold did not check
    /// out as a whole file.
    failed_guess: bool,
}

/// Decide how a recovered entry relates to the rows the normal scan wrote.
///
/// A row is annotated when it starts at the same byte and its file holds the
/// same bytes. D-825: the same offset and size do not prove that. A carve
/// reads on over a gap in a split file, and for a format whose length is in
/// its header (SQLite) it then has the right size and the wrong bytes; the
/// recovered file used to be dropped in favour of that carve. Both rows are
/// kept now and name each other.
///
/// The one row annotated on its place and size alone is a checked file where
/// this entry has nothing better to offer: a guess that failed. There the
/// scan joined the pieces that the directory entry could not name.
fn place_metadata_row(
    existing: &[CarvedFile],
    recovered: &Recovered<'_>,
    attachable: bool,
) -> Placement {
    let Recovered {
        entry,
        data,
        hash,
        physical,
        failed_guess,
    } = *recovered;
    let size = entry
        .clipped_from
        .unwrap_or_else(|| entry.total_length().max(data.len() as u64));
    let mut placement = Placement {
        size,
        attach_to: None,
        related: None,
    };
    if !attachable {
        return placement;
    }
    let same_start = || {
        existing
            .iter()
            .enumerate()
            .filter(|(_, row)| row.offset == physical)
    };
    let checked = |row: &CarvedFile| {
        matches!(row.validity, Validity::Verified | Validity::Structural) && row.size == size
    };
    placement.attach_to = same_start()
        .find(|(_, row)| row.sha256 == hash)
        .or_else(|| same_start().find(|(_, row)| failed_guess && checked(row)))
        .map(|(index, _)| index);
    if placement.attach_to.is_none() {
        placement.related = extended_row(existing, physical, data)
            .map(RelatedRow::Extends)
            .or_else(|| {
                same_start()
                    .next()
                    .map(|(index, _)| RelatedRow::DiffersFrom(index))
            });
    }
    placement
}

/// The carved row of a file whose bytes lie inside its `$MFT` record: the same
/// bytes, carved from a place inside that record.
fn resident_row(existing: &[CarvedFile], entry: &fsx::DeletedEntry, hash: &str) -> Option<usize> {
    /// Longest `$MFT` record.
    const RECORD: u64 = 4096;
    let resident = entry.pieces.len() == 1
        && entry
            .pieces
            .iter()
            .all(|p| p.kind == fsx::MetadataPieceKind::Resident);
    let at = entry.record_offset.filter(|_| resident)?;
    existing
        .iter()
        .position(|row| row.sha256 == hash && (at..at.saturating_add(RECORD)).contains(&row.offset))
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

/// Read one deleted entry and judge its bytes. `None` means there is no row to
/// write; whatever has to be said about that is already counted in `state`.
fn read_checked<'a>(
    ctx: &MetadataPassCtx<'_>,
    state: &mut MetadataPassState<'_>,
    (volume, claims): (&FsInfo, &[Extent]),
    entry: &'a fsx::DeletedEntry,
) -> Option<(
    std::borrow::Cow<'a, fsx::DeletedEntry>,
    Materialized,
    Checked,
)> {
    state.stats.candidates = state.stats.candidates.saturating_add(1);
    if entry.unsupported {
        state.stats.unsupported = state.stats.unsupported.saturating_add(1);
    }
    let reading = read_best_layout(ctx, volume, claims, entry);
    // D-838: where the first cluster was a guess, only content that proves
    // the place is kept; the carver reads the same clusters without the name.
    if entry.start_guessed()
        && !reading.fits_record()
        && !matches!(
            &reading.examined,
            Examined::WorkLimited | Examined::Panicked(_)
        )
    {
        state.stats.lost.start_unknown = state.stats.lost.start_unknown.saturating_add(1);
        return None;
    }
    let Reading {
        mut entry,
        mut content,
        examined,
    } = reading;
    if entry.is_orphan() && !matches!(&examined, Examined::File(_)) {
        // D-828: an old record says little about a cluster that has been
        // free since. What is not a file there is no loss to report.
        let gone = matches!(&examined, Examined::Lost | Examined::TooLong(_));
        state.stats.orphans.left_out += usize::from(gone);
        if !matches!(&examined, Examined::WorkLimited | Examined::Panicked(_)) {
            return None;
        }
    }
    let mut checked = account(state, &entry, examined, content.read_failed)?;
    // D-393: an XFS entry runs to the end of its last block because the
    // freed inode lost its size; the analyser's end of the content is the
    // file's end, so the entry is cut there and read again.
    if entry.size_from_content() && checked.analysis.end < content.data.len() {
        entry.to_mut().trim_to(checked.analysis.end as u64);
        let again = Reading::new(ctx, entry);
        checked = account(
            state,
            &again.entry,
            again.examined,
            again.content.read_failed,
        )?;
        (entry, content) = (again.entry, again.content);
    }
    // D-828: only a whole file in free clusters is taken from an old record.
    // The carver has read the same clusters, so nothing else is lost.
    let sound = !content.read_failed && entry.overwritten_clusters == 0 && !entry.unsupported;
    if entry.is_orphan() && !(sound && checked.is_whole()) {
        state.stats.orphans.left_out += 1;
        return None;
    }
    Some((entry, content, checked))
}

/// Process one deleted entry. `false` means the output budget stopped the pass.
fn process_metadata_entry(
    ctx: &MetadataPassCtx<'_>,
    state: &mut MetadataPassState<'_>,
    (volume, claims): (&FsInfo, &[Extent]),
    entry: &fsx::DeletedEntry,
) -> Result<bool> {
    let Some((entry, content, checked)) = read_checked(ctx, state, (volume, claims), entry) else {
        return Ok(true);
    };
    let entry = entry.as_ref();
    let Checked {
        kind,
        analysis,
        detail,
        ..
    } = checked;
    let Materialized {
        data,
        fragments,
        read_failed,
        clipped: budget_limited,
    } = content;
    let hash = sha256_hex(&data);

    // Resident and sparse bytes have no stable physical start. Never annotate an
    // unrelated offset-0 carve with those fields.
    let attachable = !entry.has_nonphysical_pieces() && !fragments.is_empty();
    let physical = fragments
        .first()
        .map(|fragment| fragment.offset)
        .or(entry.record_offset)
        .unwrap_or(0);
    let (validation, status, validity, reason, mut notes) =
        metadata_labels(entry, kind, &detail, &analysis, read_failed, budget_limited);
    let recovered = Recovered {
        entry,
        data: &data,
        hash: &hash,
        physical,
        failed_guess: entry.contiguity_assumed() && validity != Validity::Structural,
    };
    let Placement {
        size,
        mut attach_to,
        related,
    } = place_metadata_row(ctx.existing, &recovered, attachable);
    // D-836: a value kept inside its record was carved from the record's own
    // bytes; that row, with the same bytes, gets the name.
    if attach_to.is_none() {
        attach_to = resident_row(ctx.existing, entry, &hash);
    }
    let duplicate = already_recovered(state, entry, &hash);
    // D-828: what the volume itself says about a row comes before what an old
    // record says about it.
    let settled = |row: usize| entry.is_orphan() && state.annotated.contains(&row);
    if attach_to.map_or(duplicate, settled) {
        state.stats.duplicates = state.stats.duplicates.saturating_add(1);
        return Ok(true);
    }
    let relation = related.and_then(|row| row.note(ctx.existing));
    if let Some(note) = &relation {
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
    if let (Some(note), Some(extra)) = (relation, file.metadata_notes.as_mut()) {
        extra.push(note);
    }
    state.files.push(MetadataResult {
        attach_to,
        file,
        related,
    });
    state.stats.orphans.files += usize::from(entry.is_orphan());
    if let Some(row) = attach_to {
        state.annotated.insert(row);
        state.stats.attached = state.stats.attached.saturating_add(1);
    } else {
        *state.seq = (*state.seq).saturating_add(1);
        state.stats.added = state.stats.added.saturating_add(1);
        match related {
            Some(RelatedRow::Extends(_)) => {
                state.stats.extended = state.stats.extended.saturating_add(1);
            }
            Some(RelatedRow::DiffersFrom(_)) => {
                state.stats.differing = state.stats.differing.saturating_add(1);
            }
            None => {}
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

/// What the pass does after some entries.
#[derive(PartialEq, Eq)]
enum Flow {
    /// It goes on; a stop or a limit that was reached is in the stats.
    GoOn,
    /// A file could not be written, so no other volume is read.
    WriteFailed,
    /// `--max-output` is used up.
    OutputFull,
}

/// Process entries of one volume; `later` more records follow them.
fn process_entries(
    ctx: &MetadataPassCtx<'_>,
    state: &mut MetadataPassState<'_>,
    of: (&FsInfo, &[Extent]),
    entries: &[fsx::DeletedEntry],
    later: usize,
) -> Flow {
    for (index, entry) in entries.iter().enumerate() {
        if metadata_stop_reached(ctx, state.stats) {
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
            match process_metadata_entry(ctx, state, of, entry) {
                Ok(more) => more,
                Err(error) => {
                    // D-805: the files written before this one are
                    // reported (H-57).
                    let message = format!("{error:#}");
                    let failed = Warning::new("OUTPUT_WRITE_FAILED", message);
                    state.warnings.push(failed);
                    return Flow::WriteFailed;
                }
            }
        };
        if !more {
            // D-207 (Low 2): count the entries of this volume that were
            // not written, not the ones already processed.
            state.stats.output_limited = true;
            let unwritten = entries.len().saturating_sub(index).saturating_add(later);
            state.warnings.push(output_limit_warning(
                unwritten,
                *state.written,
                ctx.limits.max_output_bytes,
            ));
            return Flow::OutputFull;
        }
    }
    Flow::GoOn
}

fn orphan_limit(state: &mut MetadataPassState<'_>, volume: &FsInfo, why: &str) {
    state.warnings.push(Warning::new(
        "METADATA_ORPHAN_LIMIT",
        format!(
            "the {} volume at byte {} was not searched for all old records: {why}",
            volume.kind, volume.offset
        ),
    ));
}

/// D-828: recover the files that old records in the free space of `volume`
/// describe, one record at a time.
fn process_orphans(
    ctx: &MetadataPassCtx<'_>,
    state: &mut MetadataPassState<'_>,
    volume: &FsInfo,
) -> Flow {
    if volume.allocation_unknown() {
        orphan_limit(state, volume, "its free space is not known");
        return Flow::GoOn;
    }
    let volume_ctx = volume_ctx(ctx, volume);
    let found = catch_unwind(AssertUnwindSafe(|| {
        Orphans::find(&volume_ctx, volume, ctx.limits)
    }));
    let mut orphans = match found {
        Ok(Ok(orphans)) => orphans,
        Ok(Err(error)) => {
            volume_failed(state, volume, &format!("old records: {error:#}"));
            return Flow::GoOn;
        }
        Err(payload) => {
            let why = panic_message(payload.as_ref());
            volume_failed(
                state,
                volume,
                &format!("old records: panic, contained: {why}"),
            );
            return Flow::GoOn;
        }
    };
    let stats = orphans.stats;
    let totals = &mut state.stats.orphans;
    totals.searched_bytes = totals.searched_bytes.saturating_add(stats.searched_bytes);
    totals.records = totals.records.saturating_add(stats.records);
    if stats.full {
        orphan_limit(state, volume, "there are more than the memory limit allows");
    }
    let claims = std::mem::take(&mut orphans.claims);
    for later in (0..stats.records).rev() {
        if metadata_stop_reached(ctx, state.stats) || state.stats.candidate_limited {
            break;
        }
        let files = match catch_unwind(AssertUnwindSafe(|| orphans.next_files())) {
            Ok(Ok(Some(files))) => files,
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                volume_failed(state, volume, &format!("old records: {error:#}"));
                break;
            }
            // The record is skipped and named, and the next one is read.
            Err(payload) => {
                let why = panic_message(payload.as_ref());
                volume_failed(
                    state,
                    volume,
                    &format!("old record: panic, contained: {why}"),
                );
                continue;
            }
        };
        let flow = process_entries(ctx, state, (volume, &claims), &files, later);
        if flow != Flow::GoOn {
            return flow;
        }
    }
    Flow::GoOn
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
        annotated: HashSet::new(),
    };
    for volume in volumes {
        if metadata_stop_reached(&ctx, state.stats) {
            break;
        }
        let mut flow = Flow::GoOn;
        if let Some(deleted) = deleted_entries_for_volume(&ctx, volume, &mut state) {
            let of = (volume, deleted.claims.as_slice());
            flow = process_entries(&ctx, &mut state, of, &deleted.entries, 0);
        }
        if opts.metadata_orphans && flow == Flow::GoOn {
            flow = process_orphans(&ctx, &mut state, volume);
        }
        match flow {
            Flow::GoOn => {}
            Flow::WriteFailed => break,
            Flow::OutputFull => return take_metadata_pass(&mut state),
        }
    }
    append_metadata_pass_warnings(&mut state, limits.max_candidates, effective_max_work(opts));
    take_metadata_pass(&mut state)
}

#[cfg(test)]
mod name_type_tests {
    use super::{name_fits_type, FileType};

    /// D-838: a name agrees with its content unless its extension names
    /// another carved type; the ZIP-based types agree with one another.
    #[test]
    fn d838_a_name_agrees_unless_its_extension_names_another_type() {
        assert!(name_fits_type(Some("EARTH.JPG"), FileType::Jpeg));
        assert!(name_fits_type(Some("a.jpeg"), FileType::Jpeg));
        assert!(!name_fits_type(Some("EARTH.JPG"), FileType::Docx));
        assert!(!name_fits_type(Some("report.pdf"), FileType::Png));
        assert!(name_fits_type(Some("pack.zip"), FileType::Docx));
        assert!(name_fits_type(Some("notes.txt"), FileType::Pdf));
        assert!(name_fits_type(Some("no extension"), FileType::Pdf));
        assert!(name_fits_type(None, FileType::Pdf));
    }
}
