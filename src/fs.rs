//! Filesystem detection and allocation metadata.
//!
//! The parsers are intentionally read-only.  They consume an [`ImageSource`]
//! and return the free extents reported by the FAT, the `exFAT` allocation
//! bitmap or the NTFS `$Bitmap`.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
/// Backup boot sectors: a volume whose primary boot sector is unusable is
/// found through its copy.
mod backup;
pub mod exfat;
pub mod ext4;
/// FAT12/16/32 volume parsing and free-space extent enumeration.
pub mod fat32;
pub mod layout;
/// NTFS volume parsing and free-space cluster run enumeration.
pub mod ntfs;
pub mod orphans;
/// XFS volume parsing (D-384 to D-396).
pub mod xfs;

use crate::image::record_unreadable_detail;
use crate::io::{read_vec_at, ImageSource, OnReadError, RegionLog};
use crate::util::{complement_extents, human_size, merge_extents, Extent};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// How the bytes of a recovered metadata piece are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataPieceKind {
    /// Directly readable at `physical_start` in the image.
    Physical,
    /// A sparse (zero-filled) run with no backing bytes in the image.
    Sparse,
    /// Resident bytes embedded in the metadata structure itself.
    Resident,
}

/// One contiguous piece of a file recovered from filesystem metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataPiece {
    /// Storage kind of this piece.
    pub kind: MetadataPieceKind,
    /// Image-coordinate start for physical pieces, `None` otherwise.
    pub physical_start: Option<u64>,
    /// Offset relative to the start of the reconstructed file.
    pub volume_offset: u64,
    /// Length of this piece in bytes.
    pub length: u64,
    /// Inline bytes for resident pieces, `None` otherwise.
    pub resident_bytes: Option<Vec<u8>>,
}

/// A deleted directory entry / MFT record recovered from filesystem metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedEntry {
    /// Sanitized display name, when one could be recovered.
    pub name: Option<String>,
    /// DOS/Windows modified time in `YYYY-MM-DDTHH:MM:SSZ` form, when available.
    pub mtime: Option<String>,
    /// Short identifier of the metadata structure this entry came from.
    pub metadata_source: &'static str,
    /// Ordered pieces that make up the reconstructed file content.
    pub pieces: Vec<MetadataPiece>,
    /// Stable notes (e.g. checksum/fixup mismatches, unsupported features).
    pub notes: Vec<String>,
    /// Number of clusters/runs found overwritten after recovery.
    pub overwritten_clusters: u64,
    /// True when an LFN checksum could not be bound to the recovered 8.3 name.
    pub lfn_checksum_mismatch: bool,
    /// True when a long name was actually reconstructed from LFN slots.
    pub lfn_recovered: bool,
    /// Physical byte offset of the directory entry or MFT record, when known.
    pub record_offset: Option<u64>,
    /// True when a feature prevents reliable recovery (never verified).
    pub unsupported: bool,
    /// True when allocation metadata could not be read, so the overwrite state
    /// is unknown rather than "not overwritten" (H-43).
    pub allocation_unknown: bool,
    /// Size the filesystem declares for the file when `max_entry_bytes` kept
    /// only a prefix of it (D-151). `None` when the pieces cover the whole file.
    pub clipped_from: Option<u64>,
    /// NTFS `$MFT` record number, when the source has one (D-151).
    pub record_number: Option<u64>,
    /// D-838: the same entry read from other first clusters, when the entry
    /// lost part of its cluster number. Only a reading whose content fits the
    /// recorded size and name is taken.
    pub start_guesses: Vec<DeletedEntry>,
}

impl DeletedEntry {
    fn new(metadata_source: &'static str) -> Self {
        Self {
            name: None,
            mtime: None,
            metadata_source,
            pieces: Vec::new(),
            notes: Vec::new(),
            overwritten_clusters: 0,
            lfn_checksum_mismatch: false,
            lfn_recovered: false,
            record_offset: None,
            unsupported: false,
            allocation_unknown: false,
            clipped_from: None,
            record_number: None,
            start_guesses: Vec::new(),
        }
    }

    /// D-838: true when the first cluster of the entry is not known for
    /// certain, so its content must prove the place it was read from.
    #[must_use]
    pub fn start_guessed(&self) -> bool {
        self.notes.iter().any(|n| n == fat32::NOTE_HIGH_WORD_LOST)
    }

    /// True for the FAT-family directory-entry sources (FAT12, FAT16, FAT32).
    #[must_use]
    pub fn is_fat_source(&self) -> bool {
        matches!(
            self.metadata_source,
            "fat32_dir_entry" | "fat16_dir_entry" | "fat12_dir_entry"
        )
    }

    /// True when the contiguity of the clusters is an assumption, not a fact:
    /// FAT deletes the chain, and an `exFAT` file without `NoFatChain` can
    /// have lost its own to a later file.
    #[must_use]
    pub fn contiguity_assumed(&self) -> bool {
        (self.is_fat_source() && !self.skips_clusters())
            || self.notes.iter().any(|n| n == exfat::NOTE_CHAIN_ASSUMED)
    }

    /// True when the filesystem kept no size for the file, so the pieces run
    /// to the end of its last block and the content's own end is the file's
    /// end (D-393).
    #[must_use]
    pub fn size_from_content(&self) -> bool {
        self.notes.iter().any(|n| n == xfs::NOTE_SIZE_FROM_EXTENTS)
    }

    /// Cut the pieces to the first `len` bytes of the file.
    pub(crate) fn trim_to(&mut self, len: u64) {
        self.pieces.retain(|p| p.volume_offset < len);
        if let Some(last) = self.pieces.last_mut() {
            last.length = last.length.min(len - last.volume_offset);
        }
    }

    /// Sum of all piece lengths.
    #[must_use]
    pub fn total_length(&self) -> u64 {
        self.pieces
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p.length))
    }

    /// Number of bytes contributed by sparse runs.
    #[must_use]
    pub fn sparse_bytes(&self) -> u64 {
        self.pieces
            .iter()
            .filter(|p| p.kind == MetadataPieceKind::Sparse)
            .fold(0u64, |acc, p| acc.saturating_add(p.length))
    }

    /// Decide how many of a `size`-byte file's leading bytes can be read, and
    /// record why when that is fewer than `size` (D-151).
    ///
    /// `in_volume` is the room between the file's first byte and the end of the
    /// volume; `cap` is [`MetadataLimits::max_entry_bytes`]. The volume edge is
    /// reported as `truncated_by_volume` and takes precedence, because no limit
    /// could have recovered those bytes; otherwise the cap clipped the file:
    /// `truncated_by_limits` plus the declared size in `clipped_from`.
    pub(crate) fn clip_readable(&mut self, size: u64, in_volume: u64, cap: u64) -> u64 {
        let kept = size.min(cap);
        let readable = in_volume.min(kept);
        if readable < size {
            if in_volume < kept {
                self.notes.push("truncated_by_volume".to_string());
            } else {
                self.notes.push("truncated_by_limits".to_string());
                self.clipped_from = Some(size);
            }
        }
        readable
    }

    /// True if any piece is not directly readable from the image.
    #[must_use]
    pub fn has_nonphysical_pieces(&self) -> bool {
        self.pieces
            .iter()
            .any(|p| p.kind != MetadataPieceKind::Physical || p.physical_start.is_none())
    }

    /// D-836: whether a piece of the file was not read from the image but
    /// filled in: a sparse run, or a physical piece without a place. A
    /// resident value is read from the record itself, so it counts as read.
    pub fn has_filled_in_pieces(&self) -> bool {
        self.pieces.iter().any(|p| match p.kind {
            MetadataPieceKind::Physical => p.physical_start.is_none(),
            MetadataPieceKind::Sparse => true,
            MetadataPieceKind::Resident => p.resident_bytes.is_none(),
        })
    }
}

/// D-605: what one kept [`MetadataPiece`] costs against a scan's piece budget.
pub(crate) const PIECE_COST: u64 = std::mem::size_of::<MetadataPiece>() as u64;

/// D-831: bytes one deleted entry is counted with: the entry, its name and
/// its notes. The pieces are counted apart (D-605).
pub(crate) const ENTRY_COST: u64 = 512;

/// Bounds applied to metadata recovery so hostile inputs cannot exhaust resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetadataLimits {
    /// Maximum directory depth to traverse.
    pub max_depth: usize,
    /// Maximum number of deleted entries to emit.
    pub max_entries: usize,
    /// Most bytes read for one deleted entry (D-151). A file the filesystem
    /// declares larger keeps this many leading bytes, is labelled
    /// `truncated_by_limits` and is named in a warning; `--max-truncated-size`
    /// does not drop it (D-151).
    pub max_entry_bytes: u64,
    /// Maximum sanitized name length.
    pub max_name_bytes: usize,
    /// Maximum number of NTFS runlist entries to parse.
    pub max_runlist_entries: usize,
    /// Minimum plausible file size.
    pub min_size: u64,
    /// Most bytes held at once in one list: entries, pieces, block copies of
    /// a journal, places of old records.
    pub max_work_bytes: u64,
    /// Most bytes that one stage reads: the `$MFT` or the inode tables, the
    /// journal, the directories, the block maps (D-831). They are read one
    /// piece at a time, so this bounds the time and not the memory.
    pub max_mft_scan_bytes: u64,
    /// Most bytes of the allocation map of an NTFS volume, which is held
    /// whole (D-831). A longer one leaves the state of every cluster unknown.
    pub max_bitmap_bytes: u64,
    /// Maximum number of deleted candidates examined by one pass.
    pub max_candidates: u64,
    /// Effective `--max-output` cap (`u64::MAX` means unlimited).
    pub max_output_bytes: u64,
    /// Overall metadata wall-clock budget; zero means unlimited. The
    /// parsers never read it: the metadata pass turns it into the deadline
    /// of [`MetadataReads::stop`], which they poll (D-290, D-601).
    pub time_budget: Duration,
    /// NTFS history sources read by `--metadata-history` (D-153). All off by
    /// default, so a plain `--metadata` scan is unchanged.
    pub history: HistorySources,
}

/// NTFS history sources that `--metadata-history` adds to `--metadata` (D-153).
///
/// Each one can bring back the runlist of a deleted file whose `$MFT` record
/// has since been reused: an older copy of the record kept in `$LogFile`, or
/// the record as a Volume Shadow Copy snapshot kept it. `$UsnJrnl` holds no
/// runlist; it names and dates deletions and counts the ones nothing else
/// could bring back.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HistorySources {
    /// Read `$MFT` record images from `$LogFile`.
    pub logfile: bool,
    /// Read deletion events from `$Extend\$UsnJrnl:$J`.
    pub usn: bool,
    /// Read `$MFT` from Volume Shadow Copy snapshots.
    pub vss: bool,
}

impl HistorySources {
    /// No history source: the default.
    pub const NONE: Self = Self {
        logfile: false,
        usn: false,
        vss: false,
    };
    /// Every history source.
    pub const ALL: Self = Self {
        logfile: true,
        usn: true,
        vss: true,
    };

    /// True when at least one source is selected.
    pub fn any(self) -> bool {
        self.logfile || self.usn || self.vss
    }

    /// Selected sources as stable names, for reports.
    pub fn names(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.logfile {
            out.push("logfile");
        }
        if self.usn {
            out.push("usn");
        }
        if self.vss {
            out.push("vss");
        }
        out
    }
}

/// Conservative defaults used by both production and fuzz harnesses.
pub const DEFAULT_METADATA_LIMITS: MetadataLimits = MetadataLimits {
    // Every directory is read once and the bytes read are bounded; the depth
    // is a second bound for a damaged tree (D-831).
    max_depth: 1024,
    max_entries: (64 * 1024 * 1024 / ENTRY_COST) as usize,
    max_entry_bytes: 64 * 1024 * 1024,
    max_name_bytes: 512,
    max_runlist_entries: 4096,
    min_size: 32,
    max_work_bytes: 64 * 1024 * 1024,
    max_mft_scan_bytes: 4 * 1024 * 1024 * 1024,
    max_bitmap_bytes: 64 * 1024 * 1024,
    max_candidates: 4096,
    max_output_bytes: u64::MAX,
    time_budget: Duration::ZERO,
    history: HistorySources::NONE,
};

/// Sanitize a recovered name for display only. Names never influence output paths.
pub(crate) fn sanitize_name(raw: &str, limit: usize) -> Option<String> {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_control() || matches!(ch, '/' | '\\' | '\0') {
            continue;
        }
        if out.len().saturating_add(ch.len_utf8()) > limit {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim_matches([' ', '.']);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// What the search for deleted files covered (H-35, D-831). FAT and exFAT have
/// no records apart from their directories.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MetadataScanStats {
    /// `$MFT` records or inodes examined.
    pub mft_scanned: usize,
    /// Those with a read error, or a checksum or update-sequence (fixup)
    /// mismatch.
    pub mft_skipped: usize,
    /// Those that a limit left unread.
    pub mft_unscanned: u64,
    /// Directory clusters of a FAT or exFAT volume that could not be read.
    pub dirs_skipped: u64,
    /// Directories that a limit left unread, whole or in part.
    pub dirs_unread: u64,
    /// The journal of an ext volume was read only in part.
    pub journal_cut: bool,
    /// What the NTFS history sources found (D-153); zero without them.
    pub history: HistoryStats,
}

/// Counters of the NTFS history sources (D-153).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HistoryStats {
    /// `$LogFile` record pages read.
    pub logfile_pages: usize,
    /// `$LogFile` pages skipped for a fixup or header error.
    pub logfile_bad_pages: usize,
    /// `$LogFile` operations that addressed `$MFT`.
    pub logfile_mft_ops: usize,
    /// `$MFT` record images rebuilt from `$LogFile`.
    pub logfile_images: usize,
    /// Deleted entries added from `$LogFile`.
    pub logfile_entries: usize,
    /// `$UsnJrnl` records read.
    pub usn_records: usize,
    /// Distinct deletions `$UsnJrnl` recorded.
    pub usn_deletes: usize,
    /// Of those, deletions no source could bring a runlist back for.
    pub usn_unrecovered: usize,
    /// `$UsnJrnl` was not found: the journal is off, which is not an error.
    pub usn_absent: bool,
    /// Volume Shadow Copy stores read.
    pub vss_stores: usize,
    /// Deleted entries added from Volume Shadow Copy snapshots.
    pub vss_entries: usize,
    /// A source was cut short by a limit.
    pub limited: bool,
    /// Selected sources that could not be found or read.
    pub unreadable: usize,
}

/// Deleted entries plus the coverage counters of the scan that found them.
#[derive(Debug, Default, Clone)]
pub struct DeletedEntries {
    /// Recovered candidates.
    pub entries: Vec<DeletedEntry>,
    /// NTFS `$MFT` coverage counters (zero for FAT32).
    pub scan: MetadataScanStats,
    /// D-827: on FAT and exFAT, the clusters that the deleted directory
    /// entries name, recoverable files or not, sorted by offset.
    pub claims: Vec<Extent>,
}

/// Dispatch metadata recovery for a selected volume.
///
/// Without the detection result at hand, the boot sector is chosen the way
/// detection chooses it: the primary one when `probe` recognises a volume
/// there, otherwise a valid backup.  A caller that has the [`FsInfo`] should
/// use [`deleted_entries_for`] so both passes read the very same sector.
pub fn deleted_entries(ctx: &VolumeCtx<'_>, limits: &MetadataLimits) -> Result<DeletedEntries> {
    let image_len = ctx.offset.saturating_add(ctx.max_len).min(ctx.source.len());
    let primary = probe(ctx.source, ctx.offset, image_len, None, None)
        .ok()
        .flatten();
    if let Some(found) = primary.as_ref().filter(|fs| fs.kind.is_ext()) {
        return ext4::deleted_entries(ctx, found.boot_at, limits);
    }
    if primary.as_ref().is_some_and(|fs| fs.kind == FsKind::Xfs) {
        return xfs::deleted_entries(ctx, limits);
    }
    let boot_at = if primary.is_some() {
        None
    } else {
        let fat_backup = backup::find_backup_boot(
            ctx.source,
            ctx.offset,
            ctx.max_len,
            backup::VolumeEnd::Declared,
        )
        .map(|found| found.at);
        if fat_backup.is_none() {
            if let Some(found) = ext4::find_backup(ctx) {
                return ext4::deleted_entries(ctx, Some(found.at), limits);
            }
        }
        fat_backup
    };
    deleted_entries_at(ctx, boot_at, limits)
}

/// Metadata recovery for a detected volume, through the boot sector that
/// detection used (D-135, review bug 6).
pub fn deleted_entries_for(
    ctx: &VolumeCtx<'_>,
    volume: &FsInfo,
    limits: &MetadataLimits,
) -> Result<DeletedEntries> {
    if volume.kind.is_ext() {
        return ext4::deleted_entries(ctx, volume.boot_at, limits);
    }
    if volume.kind == FsKind::Xfs {
        return xfs::deleted_entries(ctx, limits);
    }
    deleted_entries_at(ctx, volume.boot_at, limits)
}

/// The boot sector at `boot_at` (a backup copy), or the primary one at the
/// volume offset when `boot_at` is `None`.
fn read_boot(ctx: &VolumeCtx<'_>, boot_at: Option<u64>) -> Result<Vec<u8>> {
    match boot_at {
        None => ctx.read_vec(ctx.offset, 512),
        // The NTFS copy may lie one sector past the declared volume length,
        // so it is read from the source rather than through `ctx`.
        Some(at) => read_vec_at(ctx.source, at, 512)
            .with_context(|| format!("cannot read the backup boot sector at byte {at}")),
    }
}

/// Metadata recovery reading the boot sector at `boot_at`, as [`read_boot`]
/// does.
fn deleted_entries_at(
    ctx: &VolumeCtx<'_>,
    boot_at: Option<u64>,
    limits: &MetadataLimits,
) -> Result<DeletedEntries> {
    let boot = read_boot(ctx, boot_at)?;
    if boot.get(3..7) == Some(b"NTFS") {
        ntfs::deleted_entries(ctx, &boot, limits)
    } else if exfat::looks_like_exfat(&boot) {
        exfat::deleted_entries(ctx, &boot, limits)
    } else {
        fat32::deleted_entries(ctx, &boot, limits)
    }
}

/// The `FsKind` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FsKind {
    /// The `Fat32` variant of `FsKind`.
    Fat32,
    /// The `Ntfs` variant of `FsKind`.
    Ntfs,
    /// FAT with 12-bit entries.
    Fat12,
    /// FAT with 16-bit entries.
    Fat16,
    /// `exFAT`.
    #[serde(rename = "exfat")]
    ExFat,
    /// ext2 (no journal, D-370).
    Ext2,
    /// ext3 (journal, block maps, D-370).
    Ext3,
    /// ext4 (D-370).
    Ext4,
    /// XFS (D-384).
    Xfs,
}

impl FsKind {
    /// The number the volume gives its first data cluster: 2 on FAT and
    /// exFAT, 0 on NTFS and ext, which count clusters from the volume start.
    #[must_use]
    pub fn first_cluster_number(self) -> u64 {
        match self {
            FsKind::Ntfs | FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 | FsKind::Xfs => 0,
            FsKind::Fat32 | FsKind::Fat12 | FsKind::Fat16 | FsKind::ExFat => 2,
        }
    }

    /// True for ext2, ext3 and ext4.
    #[must_use]
    pub fn is_ext(self) -> bool {
        matches!(self, FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4)
    }
}

impl std::fmt::Display for FsKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FsKind::Fat32 => write!(f, "FAT32"),
            FsKind::Ntfs => write!(f, "NTFS"),
            FsKind::Fat12 => write!(f, "FAT12"),
            FsKind::Fat16 => write!(f, "FAT16"),
            FsKind::ExFat => write!(f, "exFAT"),
            FsKind::Ext2 => write!(f, "ext2"),
            FsKind::Ext3 => write!(f, "ext3"),
            FsKind::Ext4 => write!(f, "ext4"),
            FsKind::Xfs => write!(f, "XFS"),
        }
    }
}

/// Parsed filesystem metadata and free-space extents for one volume.
#[derive(Debug, Clone, Serialize)]
pub struct FsInfo {
    /// Filesystem kind.
    pub kind: FsKind,
    /// Absolute byte offset of the volume boot sector inside the image.
    pub offset: u64,
    /// Volume length in bytes (clamped to the image).
    pub length: u64,
    /// Bytes per logical sector.
    pub bytes_per_sector: u32,
    /// Sectors per allocation cluster.
    pub sectors_per_cluster: u32,
    /// Cluster size in bytes.
    pub cluster_size: u64,
    /// Absolute offset of the first addressable cluster: cluster 2 for FAT32,
    /// cluster 0 for NTFS.  Used to report the on-disk cluster number.
    pub data_start: u64,
    /// Total addressable clusters in the volume.
    pub total_clusters: u64,
    /// Free clusters available for carving.
    pub free_clusters: u64,
    /// Free-space byte extents, sorted by offset.
    pub free_extents: Vec<Extent>,
    /// Source partition index, when known.
    pub partition_index: Option<usize>,
    /// Partition type name, when known.
    pub partition_type: Option<String>,
    /// Volume label, when present.
    pub label: Option<String>,
    /// Format-specific diagnostic details.
    pub details: BTreeMap<String, String>,
    /// FAT32 table read by parsing, reused by the metadata pass (H-37).
    /// Not part of the report and not serialized.
    #[serde(skip)]
    pub(crate) fat_cache: Option<Arc<[u8]>>,
    /// D-135 (review bug 6): absolute offset of the backup boot sector that
    /// detection used, or `None` when the primary one was used.  The metadata
    /// pass reads the same sector.  Not serialized (the report already names
    /// it in `details.boot_sector`).
    #[serde(skip)]
    pub(crate) boot_at: Option<u64>,
}

/// D-607: how many bits of `bitmap` are set in `first..first + count`, a
/// byte at a time where whole bytes are covered. Bits past the end of the
/// map count as clear. The per-file overwrite checks call this once per run
/// instead of testing every cluster of a file of up to `max_entry_bytes`.
pub(crate) fn count_set_bits(bitmap: &[u8], first: u64, count: u64) -> u64 {
    let total = (bitmap.len() as u64).saturating_mul(8);
    let end = first.saturating_add(count).min(total);
    let bit = |at: u64| {
        usize::try_from(at / 8)
            .ok()
            .and_then(|i| bitmap.get(i))
            .is_some_and(|byte| byte >> (at % 8) & 1 != 0)
    };
    if first >= end {
        return 0;
    }
    let head_end = first.next_multiple_of(8).min(end);
    let tail_start = (end - end % 8).max(head_end);
    let mut set = (first..head_end).filter(|&at| bit(at)).count() as u64;
    let bytes = usize::try_from(head_end / 8)
        .ok()
        .zip(usize::try_from(tail_start / 8).ok())
        .and_then(|(from, to)| bitmap.get(from..to))
        .unwrap_or(&[]);
    set += bytes.iter().map(|b| u64::from(b.count_ones())).sum::<u64>();
    set + (tail_start..end).filter(|&at| bit(at)).count() as u64
}

/// D-600: the `details` key and value that mark a volume whose allocation map
/// could not be used: no cluster is counted as free, and the scan says so.
pub const ALLOCATION_DETAIL: (&str, &str) = ("allocation", "unknown");

/// D-600: record in `details` that the volume's allocation map cannot be
/// used, appending the reason to any earlier warning.
pub(crate) fn mark_allocation_unknown(details: &mut BTreeMap<String, String>, why: &str) {
    details.insert(ALLOCATION_DETAIL.0.into(), ALLOCATION_DETAIL.1.into());
    let note = format!("{why}; allocation is unknown and no cluster is counted as free");
    details
        .entry("warning".into())
        .and_modify(|w| {
            w.push_str("; ");
            w.push_str(&note);
        })
        .or_insert(note);
}

impl FsInfo {
    /// D-600: true when the volume's allocation map could not be used, so
    /// `free_extents` is empty because nothing is known to be free, not
    /// because the volume is full.
    #[must_use]
    pub fn allocation_unknown(&self) -> bool {
        self.details.get(ALLOCATION_DETAIL.0).map(String::as_str) == Some(ALLOCATION_DETAIL.1)
    }

    /// Returns total free bytes (`free_clusters * cluster_size`).
    pub fn free_bytes(&self) -> u64 {
        self.free_clusters.saturating_mul(self.cluster_size)
    }

    /// Returns the largest free extent length in bytes.
    pub fn largest_free_extent(&self) -> u64 {
        self.free_extents.iter().map(|e| e.len).max().unwrap_or(0)
    }
}

/// A partition table entry with byte/sector geometry.
#[derive(Debug, Clone)]
pub struct Partition {
    /// Zero-based partition index in the table.
    pub index: usize,
    /// Starting logical block address (512-byte sectors).
    pub start_lba: u64,
    /// Partition length in 512-byte sectors.
    pub sectors: u64,
    /// Human-readable partition type name.
    pub type_name: String,
}

impl Partition {
    /// Returns partition start offset in bytes.
    pub fn byte_offset(&self, sector_size: u64) -> u64 {
        self.start_lba.saturating_mul(sector_size)
    }

    /// Method.
    pub fn byte_len(&self, sector_size: u64) -> u64 {
        self.sectors.saturating_mul(sector_size)
    }
}

/// Which detected volumes a run should scan (A-07).
///
/// The default is [`PartitionSel::All`] (A-07 step 2), which scans every
/// supported volume, each into its own output sub-directory;
/// `--partition largest` restores the historical single-volume behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionSel {
    /// The `Largest` variant of `PartitionSel`.
    Largest,
    /// The `All` variant of `PartitionSel`.
    All,
    /// The `Index` variant of `PartitionSel`.
    Index(usize),
}

impl std::fmt::Display for PartitionSel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PartitionSel::Largest => write!(f, "largest"),
            PartitionSel::All => write!(f, "all"),
            PartitionSel::Index(n) => write!(f, "{n}"),
        }
    }
}

impl std::str::FromStr for PartitionSel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "largest" => Ok(PartitionSel::Largest),
            "all" => Ok(PartitionSel::All),
            other => match other.parse::<usize>() {
                Ok(n) if n >= 1 => Ok(PartitionSel::Index(n)),
                _ => Err(format!(
                    "invalid --partition value '{s}': use 'largest', 'all' or a 1-based partition number"
                )),
            },
        }
    }
}

/// Kind of top-level image region reported in `regions[]` (A-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RegionKind {
    /// Unallocated space inside a supported volume.
    Free,
    /// Allocated space inside a supported volume.
    Allocated,
    /// Image bytes outside every volume and every other partition.
    Gap,
    /// Partition bytes with no supported filesystem.
    Unsupported,
    /// Adjacent extents of different kinds merged by `--max-regions` (H-27).
    /// The `summarized` flag on the region identifies these rows.
    Mixed,
}

impl std::fmt::Display for RegionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegionKind::Free => write!(f, "free"),
            RegionKind::Allocated => write!(f, "allocated"),
            RegionKind::Gap => write!(f, "gap"),
            RegionKind::Unsupported => write!(f, "unsupported"),
            RegionKind::Mixed => write!(f, "mixed"),
        }
    }
}

/// One top-level region of the image: what it is, where it is, and whether
/// this run read it.  `offset`/`len` delimit the containing range; for
/// `free`/`allocated` entries the bytes actually read are the matching
/// extents inside that range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Region {
    /// Region kind (volume, gap, unreadable, etc.).
    pub kind: RegionKind,
    /// Region start offset in bytes.
    pub offset: u64,
    /// Region length in bytes.
    pub len: u64,
    /// Whether this region was scanned.
    pub scanned: bool,
    /// Source partition index, when applicable.
    pub partition_index: Option<usize>,
    /// True when raw bytes here mix allocated and unallocated content because
    /// a filesystem parser failed (H-26) or the volume's allocation map could
    /// not be used (D-600).
    pub may_contain_allocated: bool,
    /// Index of the scanner extent that reads this region (H-27). `None` means
    /// the region was not read by this run, or that a summarised row spans
    /// several scanner extents.
    pub extent_id: Option<usize>,
    /// True when `--max-regions` merged multiple detailed extents into this
    /// row. Coverage and scanned-byte sums remain exact (H-27).
    pub summarized: bool,
}

impl Region {
    /// Exclusive end offset, saturating on overflow.
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.len)
    }
}

/// A filesystem probe that recognised a boot sector but could not parse it.
#[derive(Debug, Clone)]
pub struct VolumeParseError {
    /// Partition index where parsing failed.
    pub partition_index: usize,
    /// Byte offset of the volume being parsed.
    pub offset: u64,
    /// Human-readable parse failure reason.
    pub reason: String,
}

impl std::fmt::Display for VolumeParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "partition {} (byte {}): {}",
            self.partition_index, self.offset, self.reason
        )
    }
}

/// Inputs to [`VolumeSet::regions_with_plan`] that describe one scan's
/// selection and summarisation policy.
#[derive(Debug, Clone, Copy)]
pub struct RegionPlanSpec<'a> {
    /// Volumes selected for free/allocated scanning.
    pub selected: &'a [FsInfo],
    /// Whether the run reads every byte of the image.
    pub whole_image_scanned: bool,
    /// Whether free clusters of selected volumes are read.
    pub scans_free: bool,
    /// Whether allocated clusters of selected volumes are read.
    pub scans_allocated: bool,
    /// Whether unpartitioned gaps and unsupported partitions are read.
    pub include_gaps: bool,
    /// D-600: whether a selected volume whose allocation is unknown is read
    /// whole (`--mode auto`).
    pub scans_unknown: bool,
    /// Extents from `scan::plan_extents`, used to populate `extent_id`.
    pub plan: &'a [Extent],
    /// Maximum detailed rows before adjacent scanned rows are summarised.
    pub max_regions: u64,
}

/// Everything a detection pass found: every supported volume, every
/// partition-table entry, the image regions between them, and probe errors.
#[derive(Debug, Clone)]
pub struct VolumeSet {
    /// Supported volumes in partition order (or the single superfloppy
    /// volume found at offset 0).
    pub volumes: Vec<FsInfo>,
    /// Every partition-table entry (MBR/GPT).
    pub partitions: Vec<Partition>,
    /// Table entries without a supported filesystem.
    pub unsupported: Vec<Partition>,
    /// Probe failures for `unsupported` entries, with their partition index,
    /// byte offset and underlying parser reason (one per partition; H-26).
    pub errors: Vec<VolumeParseError>,
    /// Image byte ranges outside every volume and every other partition,
    /// the space behind the end of a volume included (D-826).
    pub gaps: Vec<Extent>,
    /// True when a volume was found directly at offset 0.
    pub superfloppy: bool,
    /// Logical image length. Used to make `regions[]` cover the whole image.
    pub image_len: u64,
}

impl VolumeSet {
    /// Gap and unsupported-partition extents, i.e. everything outside the
    /// supported volumes (used by `--include-gaps`).
    pub fn unscanned_extents(&self) -> Vec<Extent> {
        let mut out = self.gaps.clone();
        for p in &self.unsupported {
            let offset = p.byte_offset(512);
            let len = p.byte_len(512);
            if len > 0 {
                out.push(Extent { offset, len });
            }
        }
        out
    }

    /// Build the `regions[]` list for a scan: every detected region with a
    /// `scanned` flag describing whether this run reads it.
    ///
    /// * `whole_image_scanned` — the run reads every byte (`--mode raw`).
    /// * `scans_free` / `scans_allocated` — the run reads the free or the
    ///   allocated extents of the *selected* volumes.
    /// * `include_gaps` — `--include-gaps` adds gaps and unsupported
    ///   partitions to the scan space.
    pub fn regions(
        &self,
        selected: &[FsInfo],
        whole_image_scanned: bool,
        scans_free: bool,
        scans_allocated: bool,
        include_gaps: bool,
    ) -> Vec<Region> {
        self.regions_with_plan(RegionPlanSpec {
            selected,
            whole_image_scanned,
            scans_free,
            scans_allocated,
            include_gaps,
            scans_unknown: false,
            plan: &[],
            max_regions: 0,
        })
    }

    /// Build the H-27 coverage map from the same extents the scanner reads.
    ///
    /// The spec groups the selection flags and the plan inputs; `plan` is the
    /// output of `scan::plan_extents`, and `max_regions == 0` keeps every
    /// detailed extent. Adjacent rows with the same `scanned` state may be
    /// summarised, but coverage and the sum of scanned lengths are exact.
    pub fn regions_with_plan(&self, spec: RegionPlanSpec<'_>) -> Vec<Region> {
        let RegionPlanSpec {
            selected,
            whole_image_scanned,
            scans_free,
            scans_allocated,
            include_gaps,
            scans_unknown,
            plan,
            max_regions,
        } = spec;
        let mut tagged: Vec<TaggedRegion> = Vec::new();
        let parse_failed = |index: usize| self.errors.iter().any(|e| e.partition_index == index);
        let volume_end = |v: &FsInfo| {
            v.offset
                .saturating_add(v.length)
                .min(self.image_len)
                .max(v.offset.min(self.image_len))
        };

        for v in &self.volumes {
            let chosen = selected
                .iter()
                .any(|s| s.offset == v.offset && s.length == v.length);
            let end = volume_end(v);
            if end <= v.offset {
                continue;
            }
            let free = merge_extents(
                v.free_extents
                    .iter()
                    .filter_map(|e| clamp_extent(*e, v.offset, end))
                    .collect(),
            );
            for extent in &free {
                tagged.push(TaggedRegion {
                    extent: *extent,
                    kind: RegionKind::Free,
                    scanned: whole_image_scanned || (chosen && scans_free),
                    partition_index: v.partition_index,
                    may_contain_allocated: false,
                });
            }
            // D-600: with no usable allocation map nothing is free, so the
            // whole volume is one allocated row that may also hold free space;
            // `--mode auto` reads it whole.
            let unknown = v.allocation_unknown();
            for extent in complement_extents(v.offset, end - v.offset, &free) {
                tagged.push(TaggedRegion {
                    extent,
                    kind: RegionKind::Allocated,
                    scanned: whole_image_scanned
                        || (chosen && (scans_allocated || (unknown && scans_unknown))),
                    partition_index: v.partition_index,
                    may_contain_allocated: unknown,
                });
            }
        }

        for p in &self.unsupported {
            let offset = p.byte_offset(512);
            let end = offset.saturating_add(p.byte_len(512)).min(self.image_len);
            if end > offset {
                tagged.push(TaggedRegion {
                    extent: Extent {
                        offset,
                        len: end - offset,
                    },
                    kind: RegionKind::Unsupported,
                    scanned: whole_image_scanned || include_gaps,
                    partition_index: Some(p.index),
                    may_contain_allocated: parse_failed(p.index),
                });
            }
        }
        for g in &self.gaps {
            if let Some(extent) = clamp_extent(*g, 0, self.image_len) {
                tagged.push(TaggedRegion {
                    extent,
                    kind: RegionKind::Gap,
                    scanned: whole_image_scanned || include_gaps,
                    partition_index: None,
                    may_contain_allocated: false,
                });
            }
        }

        let mut regions = flatten_regions(tagged, self.image_len, whole_image_scanned);
        if !plan.is_empty() {
            // `plan` is sorted and merged by `scan::plan_extents`, so one
            // binary search per region replaces the O(regions x plan) scan.
            for region in &mut regions {
                if region.scanned {
                    let index = plan.partition_point(|e| e.end() <= region.offset);
                    region.extent_id = plan
                        .get(index)
                        .filter(|e| e.offset <= region.offset)
                        .map(|_| index);
                }
            }
        }
        summarise_regions(regions, max_regions)
    }
}

#[derive(Debug, Clone)]
struct TaggedRegion {
    extent: Extent,
    kind: RegionKind,
    scanned: bool,
    partition_index: Option<usize>,
    may_contain_allocated: bool,
}

fn clamp_extent(extent: Extent, start: u64, end: u64) -> Option<Extent> {
    let from = extent.offset.max(start);
    let to = extent.end().min(end);
    (to > from).then_some(Extent {
        offset: from,
        len: to - from,
    })
}

/// Remove `covered` byte ranges from `base`.  Kept as the test oracle for the
/// H-37 differential test; production flattening no longer needs it.
#[cfg(test)]
fn subtract_extents(base: Extent, covered: &[Extent]) -> Vec<Extent> {
    let mut parts = vec![base];
    for cut in covered {
        let cut_start = cut.offset;
        let cut_end = cut.end();
        let mut next = Vec::new();
        for part in parts {
            if cut_start >= part.end() || cut_end <= part.offset {
                next.push(part);
                continue;
            }
            if cut_start > part.offset {
                next.push(Extent {
                    offset: part.offset,
                    len: cut_start - part.offset,
                });
            }
            if cut_end < part.end() {
                next.push(Extent {
                    offset: cut_end,
                    len: part.end() - cut_end,
                });
            }
        }
        parts = next;
    }
    parts
}

/// Flatten rows of one priority class: where they overlap, the row that
/// starts first keeps the bytes.
fn sweep_regions(mut tagged: Vec<TaggedRegion>) -> Vec<Region> {
    tagged.sort_by_key(|r| r.extent.offset);
    let mut covered_end = 0u64;
    let mut out = Vec::with_capacity(tagged.len());
    for item in tagged {
        // Every earlier extent starts at or before this one, so the union of
        // their coverage from `item.extent.offset` onwards is contiguous up to
        // the largest covered end.  That leaves at most one suffix here, which
        // replaces the old growing-`covered` subtraction (H-37).
        let start = item.extent.offset.max(covered_end);
        let end = item.extent.end();
        if start >= end {
            continue;
        }
        out.push(Region {
            kind: item.kind,
            offset: start,
            len: end - start,
            scanned: item.scanned,
            partition_index: item.partition_index,
            may_contain_allocated: item.may_contain_allocated,
            extent_id: None,
            summarized: false,
        });
        covered_end = end;
    }
    out
}

/// D-704: which rows keep overlapping bytes, lowest first. A volume's
/// allocated bytes are never free for another volume (the scan plan
/// subtracts them, `scan::plan_extents`), and a volume's free bytes are read
/// whatever unsupported partition or gap they also lie in.
fn region_priority(kind: RegionKind) -> u8 {
    match kind {
        RegionKind::Allocated => 0,
        RegionKind::Free => 1,
        RegionKind::Gap | RegionKind::Unsupported | RegionKind::Mixed => 2,
    }
}

/// The parts of `rows` (sorted, non-overlapping) outside `kept` (sorted,
/// non-overlapping), in order.
fn outside_kept(rows: Vec<Region>, kept: &[Region]) -> Vec<Region> {
    let mut out = Vec::with_capacity(rows.len());
    let mut next = 0usize;
    for row in rows {
        while kept.get(next).is_some_and(|k| k.end() <= row.offset) {
            next += 1;
        }
        let mut cursor = row.offset;
        let mut index = next;
        while let Some(k) = kept.get(index).filter(|k| k.offset < row.end()) {
            if k.offset > cursor {
                out.push(Region {
                    offset: cursor,
                    len: k.offset - cursor,
                    ..row.clone()
                });
            }
            cursor = cursor.max(k.end());
            index += 1;
        }
        if cursor < row.end() {
            out.push(Region {
                offset: cursor,
                len: row.end() - cursor,
                ..row
            });
        }
    }
    out
}

fn flatten_regions(
    tagged: Vec<TaggedRegion>,
    image_len: u64,
    whole_image_scanned: bool,
) -> Vec<Region> {
    // Where malformed partition metadata makes rows overlap, the row of the
    // lower `region_priority` keeps the bytes, and within one priority the
    // row that starts first. D-704 (review 2026-12-23, N13): D-172 broke
    // ties only at an equal start, so a free row of one volume covered a
    // later volume's boot sector and metadata and was reported as scanned
    // although the plan leaves those bytes out.
    let mut tiers: [Vec<TaggedRegion>; 3] = Default::default();
    for row in tagged {
        if let Some(tier) = tiers.get_mut(usize::from(region_priority(row.kind))) {
            tier.push(row);
        }
    }
    let mut out: Vec<Region> = Vec::new();
    for tier in tiers {
        let rows = outside_kept(sweep_regions(tier), &out);
        out.extend(rows);
        out.sort_by_key(|r| r.offset);
    }

    // Any hole in the metadata is still image bytes. Mark it unscanned unless
    // this run really read the whole image.  The rows above are already sorted
    // and non-overlapping, so this pass also keeps the report order stable.
    let mut filled = Vec::with_capacity(out.len().saturating_add(2));
    let mut cursor = 0u64;
    for region in out {
        if region.offset > cursor {
            filled.push(Region {
                kind: RegionKind::Gap,
                offset: cursor,
                len: region.offset - cursor,
                scanned: whole_image_scanned,
                partition_index: None,
                may_contain_allocated: false,
                extent_id: None,
                summarized: false,
            });
        }
        cursor = cursor.max(region.end());
        filled.push(region);
    }
    if cursor < image_len {
        filled.push(Region {
            kind: RegionKind::Gap,
            offset: cursor,
            len: image_len - cursor,
            scanned: whole_image_scanned,
            partition_index: None,
            may_contain_allocated: false,
            extent_id: None,
            summarized: false,
        });
    }
    filled
}

fn summarise_regions(regions: Vec<Region>, max_regions: u64) -> Vec<Region> {
    if max_regions == 0 || regions.len() <= max_regions as usize {
        return regions;
    }
    let mut out = Vec::new();
    let mut index = 0usize;
    while let Some(first) = regions.get(index) {
        let scanned = first.scanned;
        let mut end = index.saturating_add(1);
        while regions.get(end).is_some_and(|r| r.scanned == scanned) {
            end = end.saturating_add(1);
        }
        let Some(group) = regions.get(index..end) else {
            break;
        };
        if group.len() == 1 {
            out.push(first.clone());
        } else if let (Some(first), Some(last)) = (group.first(), group.last()) {
            let same_kind = group.iter().all(|r| r.kind == first.kind);
            let same_partition = group
                .iter()
                .all(|r| r.partition_index == first.partition_index);
            let same_extent = group.iter().all(|r| r.extent_id == first.extent_id);
            out.push(Region {
                kind: if same_kind {
                    first.kind
                } else {
                    RegionKind::Mixed
                },
                offset: first.offset,
                len: last.end().saturating_sub(first.offset),
                scanned: first.scanned,
                partition_index: if same_partition {
                    first.partition_index
                } else {
                    None
                },
                may_contain_allocated: group.iter().any(|r| r.may_contain_allocated),
                extent_id: if same_extent { first.extent_id } else { None },
                summarized: true,
            });
        }
        index = end;
    }
    out
}

/// Read policy and log for filesystem metadata reads (H-43).
#[derive(Clone, Copy, Default)]
pub struct MetadataReads<'a> {
    /// Unreadable ranges discovered while reading metadata, when a log exists.
    pub regions: Option<&'a RegionLog>,
    /// How a failed metadata read is handled (`--on-read-error`).
    pub on_read_error: OnReadError,
    /// Deadline and interrupt the parsers poll in their long loops (D-290).
    pub stop: MetadataStop<'a>,
    /// D-308: most bytes one metadata read may hold, from `--max-memory`
    /// (0 = no limit). A FAT, `$Bitmap` or allocation bitmap larger than this
    /// is refused before its buffer exists, so the volume is reported as not
    /// parsed instead of the process taking more memory than it was given.
    pub max_read_bytes: u64,
}

impl MetadataReads<'_> {
    /// D-308: refuse a metadata read larger than [`Self::max_read_bytes`].
    pub(crate) fn check_read(&self, what: &str, len: u64) -> Result<()> {
        if self.max_read_bytes != 0 && len > self.max_read_bytes {
            bail!(
                "{what} needs {len} bytes in memory, more than --max-memory leaves for one \
                 metadata read ({} bytes)",
                self.max_read_bytes
            );
        }
        Ok(())
    }
}

/// When a metadata walk must stop early (D-290): the pass's deadline from
/// `--time-budget`, or a first Ctrl-C. A parser that sees it returns what it
/// found so far, and the pass reports why it stopped.
#[derive(Debug, Clone, Copy, Default)]
pub struct MetadataStop<'a> {
    /// Wall-clock deadline of the pass, when it has one.
    pub deadline: Option<std::time::Instant>,
    /// Cooperative interrupt of the scan, when the CLI installed one.
    pub interrupt: Option<&'a crate::scan::Interrupt>,
}

impl MetadataStop<'_> {
    /// True once the deadline has passed or a stop was requested.
    pub fn reached(&self) -> bool {
        self.interrupt
            .is_some_and(crate::scan::Interrupt::requested)
            || self
                .deadline
                .is_some_and(|deadline| std::time::Instant::now() >= deadline)
    }
}

/// Read exactly `len` metadata bytes, recording a failure as unreadable.
///
/// `Ok(None)` means the range could not be read and the caller must treat the
/// metadata as unavailable; it must not substitute empty or zeroed bytes.
/// Only `--on-read-error abort` returns `Err` (H-43).
pub(crate) fn read_or_unreadable(
    source: &dyn ImageSource,
    reads: MetadataReads<'_>,
    offset: u64,
    len: usize,
) -> Result<Option<Vec<u8>>> {
    reads.check_read("a metadata read", len as u64)?;
    match read_vec_at(source, offset, len) {
        Ok(data) => Ok(Some(data)),
        Err(err) => {
            let available = source.len().saturating_sub(offset);
            let record_len = (len as u64).min(available);
            if let Some(regions) = reads.regions {
                record_unreadable_detail(
                    regions,
                    offset,
                    record_len,
                    "metadata read error",
                    Some(&format!("metadata read at byte {offset} failed: {err:#}")),
                );
            }
            match reads.on_read_error {
                OnReadError::Abort => Err(err).with_context(|| {
                    format!("cannot read {len} metadata byte(s) at offset {offset}")
                }),
                OnReadError::ZeroFill | OnReadError::Skip => Ok(None),
            }
        }
    }
}

/// Everything a filesystem parser needs to read one volume.
pub struct VolumeCtx<'a> {
    /// Image source to read from.
    pub source: &'a dyn ImageSource,
    /// Volume start offset within the source.
    pub offset: u64,
    /// Maximum readable length from `offset`.
    pub max_len: u64,
    /// Partition index, when known.
    pub partition_index: Option<usize>,
    /// Partition type name, when known.
    pub partition_type: Option<String>,
    /// Metadata read policy and unreadable-region log (H-43).
    pub reads: MetadataReads<'a>,
    /// FAT table already read while parsing the volume (H-37).
    pub fat: Option<&'a [u8]>,
}

impl VolumeCtx<'_> {
    /// Read a metadata range without turning a failure into empty data.
    pub(crate) fn read_or_unreadable(&self, offset: u64, len: usize) -> Result<Option<Vec<u8>>> {
        read_or_unreadable(self.source, self.reads, offset, len)
    }

    /// Method.
    pub fn read_vec(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset
            .checked_add(len as u64)
            .context("volume read overflow")?;
        if end > self.offset.saturating_add(self.max_len) {
            bail!("volume read at {offset} (+{len}) lies outside the volume");
        }
        self.reads
            .check_read("a volume metadata read", len as u64)?;
        read_vec_at(self.source, offset, len)
    }
}

/// Probe one offset, falling back to the backup boot sector when the primary
/// one identifies nothing.
fn probe_or_backup(
    source: &dyn ImageSource,
    at: (u64, u64, u64),
    identity: (Option<usize>, Option<String>),
    max_read_bytes: u64,
) -> Result<Option<FsInfo>> {
    let (offset, image_len, volume_len) = at;
    // D-172: a volume never extends past its partition.  `probe` treats its
    // `image_len` as the end the boot sector's size is clamped to, so pass the
    // partition end; the clamp then records the oversized size in `details`.
    let bound = image_len.min(offset.saturating_add(volume_len));
    let reads = MetadataReads {
        max_read_bytes,
        ..MetadataReads::default()
    };
    let found = probe_with(source, (offset, bound), identity.clone(), reads)?;
    if found.is_none() {
        return probe_backup_with(source, (offset, volume_len, bound), identity, reads);
    }
    Ok(found)
}

/// Detect a supported filesystem.
///
/// `--offset` overrides partition parsing; `--partition` selects a 1-based MBR
/// slot / GPT partition number. The CLI default scans all supported volumes
/// (A-07 step 2); `PartitionSel::Largest` remains available to restore the
/// historical single-volume view.
pub fn detect(
    source: &dyn ImageSource,
    len: u64,
    forced_offset: Option<u64>,
    wanted_partition: Option<usize>,
) -> Result<FsInfo> {
    detect_within(source, len, (forced_offset, wanted_partition), 0)
}

/// [`detect`] under a `--max-memory` of `max_memory` bytes (D-308; 0 = no
/// limit): one metadata read may take up to a quarter of it, as in
/// [`detect_all_within`].
pub fn detect_within(
    source: &dyn ImageSource,
    len: u64,
    wanted: (Option<u64>, Option<usize>),
    max_memory: u64,
) -> Result<FsInfo> {
    let (forced_offset, wanted_partition) = wanted;
    let max_read = max_memory / 4;
    if let Some(off) = forced_offset {
        if off >= len {
            bail!("volume offset {off} is outside the image ({len} bytes)");
        }
        let fs = probe_or_backup(source, (off, len, len - off), (None, None), max_read)?
            .with_context(|| format!("no supported {SUPPORTED} volume at offset {off}"))?;
        return Ok(fs);
    }

    // Superfloppy / directly formatted volume image.
    if let Ok(Some(mut fs)) = probe_or_backup(source, (0, len, len), (None, None), max_read) {
        fs.partition_index = None;
        return Ok(fs);
    }

    let parts = read_partition_table(source, len)?;
    if parts.is_empty() {
        bail!("{NOT_FOUND_AT_ZERO}");
    }

    if let Some(want) = wanted_partition {
        let p = parts.iter().find(|p| p.index == want).with_context(|| {
            format!(
                "partition {want} not found (available: {})",
                parts
                    .iter()
                    .map(|p| p.index.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        let offset = p.byte_offset(512);
        let fs = probe_or_backup(
            source,
            (offset, len, p.byte_len(512)),
            (Some(p.index), Some(p.type_name.clone())),
            max_read,
        )?
        .with_context(|| {
            format!(
                "partition {} (type {}, offset {}) is not a supported {SUPPORTED} volume",
                p.index, p.type_name, offset
            )
        })?;
        return Ok(fs);
    }

    let mut candidates: Vec<FsInfo> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for p in &parts {
        match probe_or_backup(
            source,
            (p.byte_offset(512), len, p.byte_len(512)),
            (Some(p.index), Some(p.type_name.clone())),
            max_read,
        ) {
            Ok(Some(fs)) => candidates.push(fs),
            Ok(None) => {}
            Err(e) => errors.push(format!("partition {}: {e:#}", p.index)),
        }
    }
    candidates.sort_by_key(|c| std::cmp::Reverse(c.length));
    if let Some(fs) = candidates.into_iter().next() {
        return Ok(fs);
    }
    let mut msg = String::from(NOT_FOUND_IN_TABLE);
    if !errors.is_empty() {
        msg.push_str(":\n  - ");
        msg.push_str(&errors.join("\n  - "));
    }
    bail!("{msg}");
}

/// Detect while containing parser panics.
///
/// A panic in a malformed-filesystem parser must not abort a long carving run.
/// The scanner catches this error in `auto` mode and falls back to a raw scan
/// with a warning; `unallocated`/`allocated` modes return the error.
pub fn detect_guarded(
    source: &dyn ImageSource,
    len: u64,
    forced_offset: Option<u64>,
    wanted_partition: Option<usize>,
) -> Result<FsInfo> {
    detect_guarded_within(source, len, (forced_offset, wanted_partition), 0)
}

/// [`detect_within`] with panics from malformed metadata converted to
/// errors.
pub fn detect_guarded_within(
    source: &dyn ImageSource,
    len: u64,
    wanted: (Option<u64>, Option<usize>),
    max_memory: u64,
) -> Result<FsInfo> {
    match catch_unwind(AssertUnwindSafe(|| {
        detect_within(source, len, wanted, max_memory)
    })) {
        Ok(result) => result,
        Err(_) => bail!(
            "filesystem parser panicked on malformed metadata; \
             use --mode raw or --no-fs to carve without allocation metadata"
        ),
    }
}

/// Detect **every** supported volume plus the image regions that belong to no
/// supported volume (A-07: never skip data silently).
///
/// Unlike [`detect`], which collapses the partition table to a single volume,
/// this returns the full picture so callers can warn about everything they do
/// not scan and report it in `regions[]`.
pub fn detect_all(source: &dyn ImageSource, len: u64) -> Result<VolumeSet> {
    detect_all_within(source, len, 0)
}

/// [`detect_all`] under a `--max-memory` of `max_memory` bytes (D-308; 0 =
/// no limit). One FAT or allocation bitmap read may take up to a quarter of
/// it, and the volume maps kept for the scan (free runs and FAT tables) up to
/// a quarter across all volumes, so that selecting volumes and planning the
/// scan, which copy those maps, stay inside the limit: a FAT table that does not fit is dropped and
/// read again later, and a volume whose free-run map does not fit is
/// reported as not parsed.
pub fn detect_all_within(source: &dyn ImageSource, len: u64, max_memory: u64) -> Result<VolumeSet> {
    let max_read = max_memory / 4;
    let mut retained = RetainedMaps::new(max_memory / 4);
    // Superfloppy / directly formatted volume image: the whole image is one
    // volume and there is no partition structure to report (same precedence
    // as `detect`).
    let at_zero = probe_or_backup(source, (0, len, len), (None, None), max_read);
    if let Ok(Some(mut fs)) = at_zero {
        fs.partition_index = None;
        retained.admit(&mut fs)?;
        let volumes = vec![fs];
        let gaps = gap_regions(&volumes, &[], len);
        return Ok(VolumeSet {
            volumes,
            partitions: Vec::new(),
            unsupported: Vec::new(),
            errors: Vec::new(),
            gaps,
            superfloppy: true,
            image_len: len,
        });
    }

    let parts = read_partition_table(source, len)?;
    if parts.is_empty() {
        // D-168: a filesystem recognised at offset 0 but unreadable is a
        // damaged volume; nothing recognisable at all is a plain raw image.
        if let Err(e) = &at_zero {
            // D-308: name the memory limit when it is what stopped the parse.
            if max_read != 0 && format!("{e:#}").contains("--max-memory") {
                bail!("{NOT_FOUND_AT_ZERO}: {e:#}");
            }
            bail!("{NOT_FOUND_AT_ZERO}");
        }
        if let Some(name) = foreign_filesystem(source, len) {
            bail!("{NOT_FOUND_AT_ZERO}; the image holds {name}, which Lazare does not parse");
        }
        return Err(NoFilesystem.into());
    }

    let mut volumes: Vec<FsInfo> = Vec::new();
    let mut unsupported = Vec::new();
    let mut errors = Vec::new();
    let mut probed_starts: Vec<(u64, usize)> = Vec::new();
    for p in &parts {
        // D-197 (S2): a partition table can repeat one start offset up to
        // 4096 times; probing each copy would parse and retain the same FAT
        // again. The repeat is listed as a parse error naming the original.
        let start = p.byte_offset(512);
        if let Some((_, first)) = probed_starts.iter().find(|(at, _)| *at == start) {
            unsupported.push(p.clone());
            errors.push(VolumeParseError {
                partition_index: p.index,
                offset: start,
                reason: format!("starts at the same offset as partition {first}; not probed again"),
            });
            continue;
        }
        // D-289: each probe can read a whole FAT or MFT; a table of thousands
        // of distinct starts is listed, but only the first ones are probed.
        if probed_starts.len() >= MAX_PROBED_PARTITIONS {
            unsupported.push(p.clone());
            errors.push(VolumeParseError {
                partition_index: p.index,
                offset: start,
                reason: format!(
                    "not probed: the table lists more than {MAX_PROBED_PARTITIONS} partitions"
                ),
            });
            continue;
        }
        probed_starts.push((start, p.index));
        match probe_or_backup(
            source,
            (p.byte_offset(512), len, p.byte_len(512)),
            (Some(p.index), Some(p.type_name.clone())),
            max_read,
        ) {
            Ok(Some(mut fs)) => match retained.admit(&mut fs) {
                Ok(()) => volumes.push(fs),
                Err(e) => {
                    unsupported.push(p.clone());
                    errors.push(VolumeParseError {
                        partition_index: p.index,
                        offset: start,
                        reason: format!("{e:#}"),
                    });
                }
            },
            Ok(None) => unsupported.push(p.clone()),
            Err(e) => {
                unsupported.push(p.clone());
                errors.push(VolumeParseError {
                    partition_index: p.index,
                    offset: p.byte_offset(512),
                    reason: format!("{e:#}"),
                });
            }
        }
    }
    let gaps = gap_regions(&volumes, &unsupported, len);
    Ok(VolumeSet {
        volumes,
        partitions: parts,
        unsupported,
        errors,
        gaps,
        superfloppy: false,
        image_len: len,
    })
}

/// D-289: most partitions [`detect_all`] probes for a filesystem. A GPT
/// normally has room for 128 entries.
pub(crate) const MAX_PROBED_PARTITIONS: usize = 128;

/// D-197 (S2): most FAT table bytes [`detect_all`] keeps in memory across
/// all volumes (one FAT32 table may be up to 512 MiB).
pub(crate) const MAX_RETAINED_FAT_BYTES: usize = 1 << 30;

/// D-197 (S2), D-308: what [`detect_all_within`] keeps of the volumes it
/// found. FAT tables are kept up to [`MAX_RETAINED_FAT_BYTES`] and the cap;
/// a table past either is dropped (the metadata pass reads it again). Free
/// runs cannot be read again, so a volume whose map passes the cap is
/// refused.
struct RetainedMaps {
    cap: u64,
    held: u64,
    fat: usize,
}

impl RetainedMaps {
    fn new(cap: u64) -> Self {
        Self {
            cap: if cap == 0 { u64::MAX } else { cap },
            held: 0,
            fat: 0,
        }
    }

    fn admit(&mut self, fs: &mut FsInfo) -> Result<()> {
        let runs = fs.free_extents_bytes();
        let held = self.held.saturating_add(runs);
        if held > self.cap {
            bail!(
                "its free-space map needs {runs} bytes, more than --max-memory leaves for \
                 volume maps ({} bytes); raise --max-memory or select fewer volumes",
                self.cap
            );
        }
        self.held = held;
        let fat_len = fs.fat_cache.as_ref().map_or(0, |fat| fat.len());
        if self.fat.saturating_add(fat_len) > MAX_RETAINED_FAT_BYTES
            || self.held.saturating_add(fat_len as u64) > self.cap
        {
            fs.fat_cache = None;
        } else {
            self.fat = self.fat.saturating_add(fat_len);
            self.held = self.held.saturating_add(fat_len as u64);
        }
        Ok(())
    }
}

impl FsInfo {
    /// D-308: bytes the free-run map holds.
    pub(crate) fn free_extents_bytes(&self) -> u64 {
        (self.free_extents.capacity() * std::mem::size_of::<Extent>()) as u64
    }

    /// D-307: bytes this volume keeps for the scan: its free-run map and the
    /// FAT table kept for the metadata pass.
    pub fn retained_bytes(&self) -> u64 {
        let fat = self.fat_cache.as_ref().map_or(0, |fat| fat.len()) as u64;
        self.free_extents_bytes().saturating_add(fat)
    }
}

/// [`detect_all`] with panics from malformed metadata converted to errors.
pub fn detect_all_guarded(source: &dyn ImageSource, len: u64) -> Result<VolumeSet> {
    detect_all_guarded_within(source, len, 0)
}

/// [`detect_all_within`] with panics from malformed metadata converted to
/// errors.
pub fn detect_all_guarded_within(
    source: &dyn ImageSource,
    len: u64,
    max_memory: u64,
) -> Result<VolumeSet> {
    match catch_unwind(AssertUnwindSafe(|| {
        detect_all_within(source, len, max_memory)
    })) {
        Ok(result) => result,
        Err(_) => bail!(
            "filesystem parser panicked on malformed metadata; \
             use --mode raw or --no-fs to carve without allocation metadata"
        ),
    }
}

/// Pick the volumes a run should scan, preserving the historical selection
/// semantics of [`detect`] (largest volume first, ties keep partition order;
/// a superfloppy volume ignores the partition selection).
pub fn select_volumes(set: &VolumeSet, sel: PartitionSel) -> Result<Vec<FsInfo>> {
    if set.superfloppy {
        return Ok(set.volumes.clone());
    }
    match sel {
        PartitionSel::All => {
            if set.volumes.is_empty() {
                bail!(no_volume_message(set));
            }
            Ok(set.volumes.clone())
        }
        PartitionSel::Largest => {
            if set.volumes.is_empty() {
                bail!(no_volume_message(set));
            }
            let mut sorted = set.volumes.clone();
            sorted.sort_by_key(|f| std::cmp::Reverse(f.length));
            match sorted.into_iter().next() {
                Some(fs) => Ok(vec![fs]),
                None => bail!(no_volume_message(set)),
            }
        }
        PartitionSel::Index(n) => {
            if let Some(fs) = set.volumes.iter().find(|f| f.partition_index == Some(n)) {
                return Ok(vec![fs.clone()]);
            }
            if let Some(p) = set.unsupported.iter().find(|p| p.index == n) {
                bail!(
                    "partition {n} (type {}, offset {}) is not a supported {SUPPORTED} volume",
                    p.type_name,
                    p.byte_offset(512)
                );
            }
            let available = set
                .partitions
                .iter()
                .map(|p| p.index.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            if available.is_empty() {
                bail!(no_volume_message(set));
            }
            bail!("partition {n} not found (available: {available})");
        }
    }
}

fn no_volume_message(set: &VolumeSet) -> String {
    if set.errors.is_empty() {
        return String::from(NOT_FOUND_IN_TABLE);
    }
    let details = set
        .errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    format!("filesystem metadata could not be parsed: {details}")
}

/// Image byte ranges that neither a supported volume nor another partition
/// covers (A-07 `regions[]`): before, between and behind the partitions and,
/// D-826, inside a partition behind the end of its file system. A file system
/// can be smaller than its partition (it was shrunk, or made with a size of
/// its own), and what lies behind it belonged to no region, so it was neither
/// scanned nor named in a warning.
fn gap_regions(volumes: &[FsInfo], unsupported: &[Partition], len: u64) -> Vec<Extent> {
    let mut spans: Vec<(u64, u64)> = volumes
        .iter()
        .map(|v| (v.offset, v.offset.saturating_add(v.length)))
        .chain(unsupported.iter().map(|p| {
            let start = p.byte_offset(512);
            (start, start.saturating_add(p.byte_len(512)))
        }))
        .map(|(start, end)| (start, end.min(len)))
        .filter(|(start, end)| end > start)
        .collect();
    spans.sort_unstable();
    let mut gaps = Vec::new();
    let mut cur = 0u64;
    for (start, end) in spans {
        if start > cur {
            gaps.push(Extent {
                offset: cur,
                len: start - cur,
            });
        }
        cur = cur.max(end);
    }
    if cur < len {
        gaps.push(Extent {
            offset: cur,
            len: len - cur,
        });
    }
    gaps
}

/// The filesystems [`probe`] recognises, as the detection errors name them.
/// D-175 (M2): the most free-space runs one volume may list.  A FAT or
/// allocation bitmap with more alternating runs than this is treated as
/// damaged; at 16 bytes a run the list stays near 128 MiB.
pub(crate) const MAX_FREE_EXTENTS: usize = 8 << 20;

/// Append one free extent, failing once the volume lists more than
/// [`MAX_FREE_EXTENTS`] runs (D-175).
pub(crate) fn push_free(extents: &mut Vec<Extent>, extent: Extent) -> Result<()> {
    push_free_capped(extents, extent, MAX_FREE_EXTENTS)
}

fn push_free_capped(extents: &mut Vec<Extent>, extent: Extent, cap: usize) -> Result<()> {
    if extents.len() >= cap {
        bail!(
            "the allocation table lists more than {cap} separate free runs, \
             which a real volume does not; use --mode raw to carve without it"
        );
    }
    extents.push(extent);
    Ok(())
}

const SUPPORTED: &str = "FAT12/16/32, exFAT, NTFS, ext2/3/4 or XFS";

/// The error for an image with no filesystem at offset 0 and no partition table.
/// The first words are the wording earlier releases used; the parenthesis says
/// what else was tried.
const NOT_FOUND_AT_ZERO: &str =
    "no FAT32/NTFS filesystem found at offset 0 (FAT12/16, exFAT, ext2/3/4 and XFS were tried too) \
and no usable MBR/GPT partition table";

/// Signatures of filesystems and encrypted volumes Lazare does not parse, as
/// `(offset, magic, name)`. A match means the image is a volume whose live
/// files the raw scan cannot tell apart, so it stays a degraded run (D-168).
const FOREIGN_SIGNATURES: &[(u64, &[u8], &str)] = &[
    (0, b"LUKS\xba\xbe", "a LUKS-encrypted volume"),
    (3, b"-FVE-FS-", "a BitLocker-encrypted volume"),
    (3, b"ReFS", "a ReFS volume"),
    (32, b"NXSB", "an APFS container"),
    (1024, b"H+", "an HFS+ volume"),
    (1024, b"HX", "an HFSX volume"),
    (1080, b"\x53\xef", "an ext2/3/4 volume Lazare cannot read"),
    (32769, b"CD001", "an ISO 9660 file system"),
    (65600, b"_BHRfS_M", "a Btrfs volume"),
];

/// Name the unsupported filesystem at offset 0, if one of
/// [`FOREIGN_SIGNATURES`] matches. A read error counts as no match.
fn foreign_filesystem(source: &dyn ImageSource, len: u64) -> Option<&'static str> {
    FOREIGN_SIGNATURES
        .iter()
        .find_map(|&(offset, magic, name)| {
            let end = offset.checked_add(magic.len() as u64)?;
            if end > len {
                return None;
            }
            let bytes = read_vec_at(source, offset, magic.len()).ok()?;
            (bytes == magic).then_some(name)
        })
}

/// [`detect_all`] found no filesystem signature at offset 0 and no partition
/// table: the image holds nothing a filesystem parser recognises (D-168).
/// Displays as the "not found at offset 0" message, like the error for a damaged volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoFilesystem;

impl std::fmt::Display for NoFilesystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(NOT_FOUND_AT_ZERO)
    }
}

impl std::error::Error for NoFilesystem {}

/// The error for a partition table none of whose entries holds a volume.
const NOT_FOUND_IN_TABLE: &str =
    "no FAT32/NTFS filesystem found in the partition table (FAT12/16, exFAT, ext2/3/4 and XFS were tried too)";

/// Probe one absolute offset. Returns `Ok(None)` if the sector is not FAT12/16/32,
/// `exFAT` or NTFS.
pub fn probe(
    source: &dyn ImageSource,
    offset: u64,
    image_len: u64,
    partition_index: Option<usize>,
    partition_type: Option<String>,
) -> Result<Option<FsInfo>> {
    probe_with(
        source,
        (offset, image_len),
        (partition_index, partition_type),
        MetadataReads::default(),
    )
}

/// [`probe`] under the caller's read policy (D-308: the `--max-memory` cap
/// on one metadata read).
fn probe_with(
    source: &dyn ImageSource,
    at: (u64, u64),
    identity: (Option<usize>, Option<String>),
    reads: MetadataReads<'_>,
) -> Result<Option<FsInfo>> {
    let (offset, image_len) = at;
    let (partition_index, partition_type) = identity;
    if offset.saturating_add(512) > image_len {
        return Ok(None);
    }
    let boot = read_vec_at(source, offset, 512)?;
    let max_len = image_len.saturating_sub(offset);
    let ctx = VolumeCtx {
        source,
        offset,
        max_len,
        partition_index,
        partition_type,
        reads,
        fat: None,
    };

    if boot.get(3..7) == Some(b"NTFS") && boot.get(510..512) == Some(&[0x55, 0xAA]) {
        let fs = ntfs::parse(&ctx, &boot)
            .with_context(|| format!("NTFS boot sector at byte {offset} but $MFT unreadable"))?;
        return Ok(Some(fs));
    }

    let is_fat32 = looks_like_fat32(&boot);
    if is_fat32 {
        let fs = fat32::parse(&ctx, &boot).with_context(|| {
            format!("FAT32 boot sector at byte {offset} but metadata unreadable")
        })?;
        return Ok(Some(fs));
    }

    if exfat::looks_like_exfat(&boot) {
        let fs = exfat::parse(&ctx, &boot).with_context(|| {
            format!("exFAT boot sector at byte {offset} but metadata unreadable")
        })?;
        return Ok(Some(fs));
    }
    if fat32::looks_like_legacy_fat(&boot) {
        let fs = fat32::parse_legacy(&ctx, &boot).with_context(|| {
            format!("FAT12/16 boot sector at byte {offset} but metadata unreadable")
        })?;
        return Ok(Some(fs));
    }
    // D-372: an ext superblock sits at byte 1024 and leaves the first sector
    // to a boot loader, so it is tried after every boot-sector format. A
    // superblock that fails validation is no volume; one that validates but
    // whose group table cannot be read is an error, as for the others.
    // D-384: the XFS superblock fills the first sector, so its magic cannot
    // sit beside a boot sector's; a superblock that fails validation is no
    // volume.
    if xfs::looks_like(source, offset, image_len) && xfs::superblock_valid(&ctx) {
        let fs = xfs::parse(&ctx)
            .with_context(|| format!("XFS superblock at byte {offset} but metadata unreadable"))?;
        return Ok(Some(fs));
    }
    if ext4::looks_like(source, offset, image_len) && ext4::superblock_valid(&ctx) {
        let fs = ext4::parse(&ctx).with_context(|| {
            format!(
                "ext superblock at byte {} but metadata unreadable",
                offset + 1024
            )
        })?;
        return Ok(Some(fs));
    }

    Ok(None)
}

/// The FAT32 boot-sector test, shared with backup-sector probing.
pub(crate) fn looks_like_fat32(boot: &[u8]) -> bool {
    boot.get(510..512) == Some(&[0x55, 0xAA])
        && (boot.get(0x52..0x57) == Some(b"FAT32")
            || (boot.get(0x0b..0x0d) != Some(&[0, 0])
                && boot.get(0x10).copied().unwrap_or(0) != 0
                && u16::from_le_bytes([
                    boot.get(0x11).copied().unwrap_or(0),
                    boot.get(0x12).copied().unwrap_or(0),
                ]) == 0
                && u16::from_le_bytes([
                    boot.get(0x16).copied().unwrap_or(0),
                    boot.get(0x17).copied().unwrap_or(0),
                ]) == 0
                && u32::from_le_bytes([
                    boot.get(0x24).copied().unwrap_or(0),
                    boot.get(0x25).copied().unwrap_or(0),
                    boot.get(0x26).copied().unwrap_or(0),
                    boot.get(0x27).copied().unwrap_or(0),
                ]) > 0))
}

/// Probe a volume whose primary boot sector is unusable through its backup
/// boot sector; `volume_len` is the partition (or remaining image) length.
pub fn probe_backup(
    source: &dyn ImageSource,
    offset: u64,
    volume_len: u64,
    image_len: u64,
    identity: (Option<usize>, Option<String>),
) -> Result<Option<FsInfo>> {
    probe_backup_with(
        source,
        (offset, volume_len, image_len),
        identity,
        MetadataReads::default(),
    )
}

/// [`probe_backup`] under the caller's read policy (D-308).
fn probe_backup_with(
    source: &dyn ImageSource,
    at: (u64, u64, u64),
    identity: (Option<usize>, Option<String>),
    reads: MetadataReads<'_>,
) -> Result<Option<FsInfo>> {
    let (offset, volume_len, image_len) = at;
    let Some(found) =
        backup::find_backup_boot(source, offset, volume_len, backup::VolumeEnd::Bound)
    else {
        let (partition_index, partition_type) = identity;
        let ctx = VolumeCtx {
            source,
            offset,
            max_len: image_len.saturating_sub(offset),
            partition_index,
            partition_type,
            reads: MetadataReads::default(),
            fat: None,
        };
        return ext4::parse_backup(&ctx).with_context(|| {
            format!("backup ext superblock found but the volume at byte {offset} is unreadable")
        });
    };
    let (partition_index, partition_type) = identity;
    let ctx = VolumeCtx {
        source,
        offset,
        max_len: image_len.saturating_sub(offset),
        partition_index,
        partition_type,
        reads,
        fat: None,
    };
    let parsed = if found.boot.get(3..7) == Some(b"NTFS") {
        ntfs::parse(&ctx, &found.boot)
    } else if exfat::looks_like_exfat(&found.boot) {
        exfat::parse(&ctx, &found.boot)
    } else {
        fat32::parse(&ctx, &found.boot)
    };
    let mut fs = parsed.with_context(|| {
        format!(
            "backup boot sector at byte {} found but the volume at byte {offset} is unreadable",
            found.at
        )
    })?;
    fs.details
        .insert("boot_sector".into(), format!("backup at byte {}", found.at));
    fs.boot_at = Some(found.at);
    Ok(Some(fs))
}

/// Read MBR (and, when the protective 0xEE type is present, GPT) partitions.
pub fn read_partition_table(source: &dyn ImageSource, image_len: u64) -> Result<Vec<Partition>> {
    if image_len < 512 {
        return Ok(Vec::new());
    }
    let mbr = read_vec_at(source, 0, 512)?;
    if mbr.get(510..512) != Some(&[0x55, 0xAA]) {
        return Ok(Vec::new());
    }

    let protective = (0..4).any(|i| {
        let e = 446 + i * 16;
        mbr.get(e + 4).copied() == Some(0xEE)
    });
    if protective {
        if let Ok(parts) = read_gpt(source, image_len) {
            if !parts.is_empty() {
                return Ok(parts);
            }
        }
    }

    let mut out = Vec::new();
    for i in 0..4 {
        let e = 446 + i * 16;
        let Some(status) = mbr.get(e).copied() else {
            break;
        };
        let Some(type_id) = mbr.get(e + 4).copied() else {
            break;
        };
        let start = u64::from(u32::from_le_bytes([
            mbr.get(e + 8).copied().unwrap_or(0),
            mbr.get(e + 9).copied().unwrap_or(0),
            mbr.get(e + 10).copied().unwrap_or(0),
            mbr.get(e + 11).copied().unwrap_or(0),
        ]));
        let sectors = u64::from(u32::from_le_bytes([
            mbr.get(e + 12).copied().unwrap_or(0),
            mbr.get(e + 13).copied().unwrap_or(0),
            mbr.get(e + 14).copied().unwrap_or(0),
            mbr.get(e + 15).copied().unwrap_or(0),
        ]));
        if (status != 0x00 && status != 0x80) || type_id == 0 || sectors == 0 {
            continue;
        }
        if start.saturating_mul(512) >= image_len {
            continue;
        }
        out.push(Partition {
            index: i + 1,
            start_lba: start,
            sectors,
            type_name: mbr_type_name(type_id).to_string(),
        });
    }
    Ok(out)
}

/// One copy of a GPT: its header fields and entry table, and whether both
/// CRC-32s match (D-287).
struct GptCopy {
    num_entries: usize,
    entry_size: usize,
    table: Vec<u8>,
    valid: bool,
    alternate_lba: u64,
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn le_u64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// The GPT header at `lba` and its entry table, or `None` when no header is
/// there. The header CRC covers its declared size with the CRC field zeroed;
/// the table CRC covers every entry.
fn read_gpt_copy(source: &dyn ImageSource, image_len: u64, lba: u64) -> Result<Option<GptCopy>> {
    let at = lba.checked_mul(512).context("GPT header offset overflow")?;
    if at.saturating_add(512) > image_len {
        return Ok(None);
    }
    let hdr = read_vec_at(source, at, 512)?;
    if hdr.get(0..8) != Some(b"EFI PART") {
        return Ok(None);
    }
    let field = |v: Option<u64>, what: &str| v.with_context(|| format!("GPT {what}"));
    let header_size = field(le_u32(&hdr, 12).map(u64::from), "header size")?;
    let stored_header_crc = field(le_u32(&hdr, 16).map(u64::from), "header CRC")?;
    let alternate_lba = field(le_u64(&hdr, 32), "alternate LBA")?;
    let entry_lba = field(le_u64(&hdr, 72), "entry LBA")?;
    let num_entries = field(le_u32(&hdr, 80).map(u64::from), "entry count")? as usize;
    let entry_size = field(le_u32(&hdr, 84).map(u64::from), "entry size")? as usize;
    let stored_table_crc = field(le_u32(&hdr, 88).map(u64::from), "entry table CRC")?;
    if num_entries == 0 || num_entries > 4096 || !(128..=4096).contains(&entry_size) {
        bail!("invalid GPT partition entry geometry");
    }
    let header_ok = (92..=512).contains(&header_size)
        && hdr.get(..header_size as usize).is_some_and(|bytes| {
            let mut copy = bytes.to_vec();
            if let Some(crc) = copy.get_mut(16..20) {
                crc.fill(0);
            }
            u64::from(crc32fast::hash(&copy)) == stored_header_crc
        });
    let table_off = entry_lba
        .checked_mul(512)
        .context("GPT entry table offset overflow")?;
    let table_len = num_entries
        .checked_mul(entry_size)
        .context("GPT entry table too large")?;
    if table_off.saturating_add(table_len as u64) > image_len {
        bail!("GPT entry table lies outside the image");
    }
    let table = read_vec_at(source, table_off, table_len)?;
    let valid = header_ok && u64::from(crc32fast::hash(&table)) == stored_table_crc;
    Ok(Some(GptCopy {
        num_entries,
        entry_size,
        table,
        valid,
        alternate_lba,
    }))
}

/// D-287: the primary GPT when both its CRCs match, else the backup at the
/// primary's alternate LBA (or the last LBA) when its CRCs match, else the
/// primary as read: a damaged table still names partitions worth trying,
/// and every volume found is checked on its own.
fn read_gpt(source: &dyn ImageSource, image_len: u64) -> Result<Vec<Partition>> {
    if image_len < 1024 {
        return Ok(Vec::new());
    }
    let primary = read_gpt_copy(source, image_len, 1);
    let last_lba = image_len / 512 - 1;
    let chosen = match primary {
        Ok(Some(copy)) if copy.valid => copy,
        primary => {
            let alternate = match &primary {
                Ok(Some(copy)) if copy.alternate_lba > 1 && copy.alternate_lba <= last_lba => {
                    copy.alternate_lba
                }
                _ => last_lba,
            };
            match read_gpt_copy(source, image_len, alternate) {
                Ok(Some(backup)) if backup.valid => backup,
                _ => match primary? {
                    Some(copy) => copy,
                    None => return Ok(Vec::new()),
                },
            }
        }
    };
    let GptCopy {
        num_entries,
        entry_size,
        table,
        ..
    } = chosen;
    let mut out = Vec::new();
    for i in 0..num_entries {
        let start = i
            .checked_mul(entry_size)
            .context("GPT entry index overflow")?;
        let end = start
            .checked_add(entry_size)
            .context("GPT entry end overflow")?;
        let Some(e) = table.get(start..end) else {
            break;
        };
        if e.get(0..16).is_none_or(|g| g.iter().all(|&b| b == 0)) {
            continue;
        }
        let first = u64::from_le_bytes(
            e.get(32..40)
                .context("GPT entry is truncated")?
                .try_into()
                .context("GPT first LBA")?,
        );
        let last = u64::from_le_bytes(
            e.get(40..48)
                .context("GPT entry is truncated")?
                .try_into()
                .context("GPT last LBA")?,
        );
        if last < first || first == 0 {
            continue;
        }
        if first.saturating_mul(512) >= image_len {
            continue;
        }
        out.push(Partition {
            index: i + 1,
            start_lba: first,
            sectors: last.saturating_sub(first).saturating_add(1),
            type_name: gpt_type_name(e.get(0..16).unwrap_or(&[])).to_string(),
        });
    }
    Ok(out)
}

fn mbr_type_name(t: u8) -> &'static str {
    match t {
        0x01 => "FAT12",
        0x04 => "FAT16 <32M",
        0x05 => "Extended",
        0x06 => "FAT16",
        0x07 => "NTFS/exFAT",
        0x0b => "FAT32 CHS",
        0x0c => "FAT32 LBA",
        0x0e => "FAT16 LBA",
        0x0f => "Extended LBA",
        0x82 => "Linux swap",
        0x83 => "Linux",
        0xee => "GPT protective",
        0xef => "EFI System",
        _ => "other",
    }
}

fn gpt_type_name(g: &[u8]) -> &'static str {
    const BASIC_DATA: [u8; 16] = [
        0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99,
        0xc7,
    ];
    const EFI_SYSTEM: [u8; 16] = [
        0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9,
        0x3b,
    ];
    const LINUX_FS: [u8; 16] = [
        0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d,
        0xe4,
    ];
    if g == BASIC_DATA {
        "Microsoft basic data"
    } else if g == EFI_SYSTEM {
        "EFI System"
    } else if g == LINUX_FS {
        "Linux filesystem"
    } else {
        "GPT partition"
    }
}

/// Print a human-readable summary of one detected filesystem.
pub fn print_info(image: &Path, fs: &FsInfo) {
    let pct = if fs.total_clusters == 0 {
        0.0
    } else {
        fs.free_clusters as f64 * 100.0 / fs.total_clusters as f64
    };
    crate::ui::out_line(format_args!("Image          : {}", image.display()));
    crate::ui::out_line(format_args!(
        "Filesystem     : {} ({})",
        fs.kind,
        human_size(fs.length)
    ));
    match fs.partition_index {
        Some(i) => crate::ui::out_line(format_args!(
            "Partition      : #{} ({}) at byte {}",
            i,
            fs.partition_type.as_deref().unwrap_or("unknown"),
            fs.offset
        )),
        None => crate::ui::out_line(format_args!(
            "Partition      : none (superfloppy/volume image)"
        )),
    }
    if let Some(l) = &fs.label {
        if !l.is_empty() {
            crate::ui::out_line(format_args!("Volume label   : {l}"));
        }
    }
    crate::ui::out_line(format_args!(
        "Geometry       : {} B/sector x {} sectors/cluster = {} B/cluster",
        fs.bytes_per_sector, fs.sectors_per_cluster, fs.cluster_size
    ));
    crate::ui::out_line(format_args!("Clusters       : {}", fs.total_clusters));
    crate::ui::out_line(format_args!(
        "Free clusters  : {} ({:.1}%, {})",
        fs.free_clusters,
        pct,
        human_size(fs.free_bytes())
    ));
    crate::ui::out_line(format_args!(
        "Free extents   : {} (largest {})",
        fs.free_extents.len(),
        human_size(fs.largest_free_extent())
    ));
    for (k, v) in &fs.details {
        crate::ui::out_line(format_args!("{k:<15}: {v}"));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// D-175 (M2): a volume with more free runs than the cap is refused while
    /// the list is built, not after it has filled memory.
    #[test]
    fn d175_free_run_list_is_capped() {
        let mut extents = Vec::new();
        for i in 0..3u64 {
            push_free_capped(
                &mut extents,
                Extent {
                    offset: i * 2,
                    len: 1,
                },
                3,
            )
            .unwrap();
        }
        let err = push_free_capped(&mut extents, Extent { offset: 8, len: 1 }, 3).unwrap_err();
        assert!(err.to_string().contains("--mode raw"), "{err}");
        assert_eq!(extents.len(), 3);
    }
    use proptest::prelude::*;
    use std::time::Instant;

    /// D-168: a blank image is a plain raw image; one that holds an
    /// unsupported filesystem stays a detection failure that names it.
    #[test]
    fn d168_blank_image_is_no_filesystem_but_btrfs_is_named() {
        use crate::io::tests::MemSource;
        let blank = MemSource::new(vec![0u8; 128 * 1024]);
        let err = detect_all(&blank, 128 * 1024).unwrap_err();
        assert!(err.downcast_ref::<NoFilesystem>().is_some(), "{err:#}");
        assert_eq!(err.to_string(), NOT_FOUND_AT_ZERO);

        // D-372: ext is read now; a bare ext magic with no valid superblock
        // around it is still named, and so is Btrfs.
        let mut ext = vec![0u8; 128 * 1024];
        ext[1080..1082].copy_from_slice(&0xEF53u16.to_le_bytes());
        let ext = MemSource::new(ext);
        let err = detect_all(&ext, 128 * 1024).unwrap_err();
        assert!(err.downcast_ref::<NoFilesystem>().is_none());
        assert!(err.to_string().contains("ext2/3/4"), "{err:#}");

        let mut btrfs = vec![0u8; 128 * 1024];
        btrfs[65600..65608].copy_from_slice(b"_BHRfS_M");
        let btrfs = MemSource::new(btrfs);
        let err = detect_all(&btrfs, 128 * 1024).unwrap_err();
        assert!(err.to_string().contains("Btrfs"), "{err:#}");
    }

    /// The pre-H-37 implementation, kept only as the differential oracle.
    fn flatten_regions_oracle(
        mut tagged: Vec<TaggedRegion>,
        image_len: u64,
        whole_image_scanned: bool,
    ) -> Vec<Region> {
        // D-172/D-704: rows in priority order, so a free row never claims
        // bytes another volume allocates.
        tagged.sort_by_key(|r| (region_priority(r.kind), r.extent.offset));
        let mut covered: Vec<Extent> = Vec::new();
        let mut out = Vec::new();
        for item in tagged {
            for extent in subtract_extents(item.extent, &covered) {
                covered.push(extent);
                out.push(Region {
                    kind: item.kind,
                    offset: extent.offset,
                    len: extent.len,
                    scanned: item.scanned,
                    partition_index: item.partition_index,
                    may_contain_allocated: item.may_contain_allocated,
                    extent_id: None,
                    summarized: false,
                });
            }
        }
        let mut cursor = 0u64;
        for extent in merge_extents(covered) {
            if extent.offset > cursor {
                out.push(Region {
                    kind: RegionKind::Gap,
                    offset: cursor,
                    len: extent.offset - cursor,
                    scanned: whole_image_scanned,
                    partition_index: None,
                    may_contain_allocated: false,
                    extent_id: None,
                    summarized: false,
                });
            }
            cursor = cursor.max(extent.end());
        }
        if cursor < image_len {
            out.push(Region {
                kind: RegionKind::Gap,
                offset: cursor,
                len: image_len - cursor,
                scanned: whole_image_scanned,
                partition_index: None,
                may_contain_allocated: false,
                extent_id: None,
                summarized: false,
            });
        }
        out.sort_by_key(|r| r.offset);
        out
    }

    fn tagged_region(
        offset: u64,
        len: u64,
        free: bool,
        scanned: bool,
        partition_index: Option<usize>,
    ) -> TaggedRegion {
        TaggedRegion {
            extent: Extent { offset, len },
            kind: if free {
                RegionKind::Free
            } else {
                RegionKind::Allocated
            },
            scanned,
            partition_index,
            may_contain_allocated: !free && partition_index.is_some(),
        }
    }

    proptest! {
        /// D-607: the byte-wise bit count gives the per-cluster count.
        #[test]
        fn d607_byte_wise_bit_count_matches_a_per_bit_count(
            bitmap in prop::collection::vec(any::<u8>(), 0..64),
            first in 0u64..600,
            count in 0u64..600,
        ) {
            let naive = (first..first + count)
                .filter(|&at| {
                    bitmap
                        .get((at / 8) as usize)
                        .is_some_and(|b| b >> (at % 8) & 1 != 0)
                })
                .count() as u64;
            prop_assert_eq!(count_set_bits(&bitmap, first, count), naive);
        }
    }

    #[test]
    fn d607_bit_count_saturates_at_the_end_of_the_map() {
        assert_eq!(count_set_bits(&[0xFF; 4], u64::MAX - 3, 10), 0);
        assert_eq!(count_set_bits(&[0xFF; 4], 3, u64::MAX), 29);
        assert_eq!(count_set_bits(&[], 0, 100), 0);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        #[test]
        fn flatten_matches_the_quadratic_oracle(
            raw in prop::collection::vec(
                (0u64..1_200, 1u64..300, 0u8..4, any::<bool>(),
                 prop::option::of(0usize..4)),
                0..120,
            ),
            image_len in 0u64..2_000,
            whole in any::<bool>(),
        ) {
            // D-704: every kind of row, so the priorities between them are
            // checked against the oracle too.
            let tagged: Vec<TaggedRegion> = raw
                .into_iter()
                .map(|(offset, len, kind, scanned, partition_index)| {
                    let mut row = tagged_region(offset, len, kind == 0, scanned, partition_index);
                    row.kind = match kind {
                        0 => RegionKind::Free,
                        1 => RegionKind::Allocated,
                        2 => RegionKind::Gap,
                        _ => RegionKind::Unsupported,
                    };
                    row
                })
                .collect();
            prop_assert_eq!(
                flatten_regions(tagged.clone(), image_len, whole),
                flatten_regions_oracle(tagged, image_len, whole)
            );
        }
    }

    #[test]
    fn flatten_regions_scales_to_20k_runs() {
        // 20k free runs plus their allocated complement, as produced by a FAT
        // volume with every second cluster allocated (H-37 acceptance).
        let tagged: Vec<TaggedRegion> = (0..40_000u64)
            .map(|i| tagged_region(i.saturating_mul(2), 1, i % 2 == 0, true, None))
            .collect();
        let started = Instant::now();
        let regions = flatten_regions(tagged, 80_000, false);
        let elapsed = started.elapsed();
        assert!(regions.len() >= 40_000);
        assert!(
            elapsed < Duration::from_secs(2),
            "flatten_regions took {elapsed:?} for 40k rows"
        );
    }

    /// A 128-sector disk with a primary and a backup GPT, each naming one
    /// partition starting at `first[0]` (primary) or `first[1]` (backup).
    fn gpt_disk(first: [u64; 2], break_primary: bool) -> Vec<u8> {
        let sectors = 128u64;
        let mut disk = vec![0u8; (sectors * 512) as usize];
        let mut write = |header_lba: u64, entry_lba: u64, alternate: u64, start: u64| {
            let mut table = vec![0u8; 128 * 128];
            table[0] = 0xAF; // non-zero type GUID
            table[32..40].copy_from_slice(&start.to_le_bytes());
            table[40..48].copy_from_slice(&(start + 3).to_le_bytes());
            let mut hdr = vec![0u8; 92];
            hdr[0..8].copy_from_slice(b"EFI PART");
            hdr[12..16].copy_from_slice(&92u32.to_le_bytes());
            hdr[24..32].copy_from_slice(&header_lba.to_le_bytes());
            hdr[32..40].copy_from_slice(&alternate.to_le_bytes());
            hdr[72..80].copy_from_slice(&entry_lba.to_le_bytes());
            hdr[80..84].copy_from_slice(&128u32.to_le_bytes());
            hdr[84..88].copy_from_slice(&128u32.to_le_bytes());
            hdr[88..92].copy_from_slice(&crc32fast::hash(&table).to_le_bytes());
            let crc = crc32fast::hash(&hdr);
            hdr[16..20].copy_from_slice(&crc.to_le_bytes());
            let h = (header_lba * 512) as usize;
            disk[h..h + 92].copy_from_slice(&hdr);
            let t = (entry_lba * 512) as usize;
            disk[t..t + table.len()].copy_from_slice(&table);
        };
        write(1, 2, sectors - 1, first[0]);
        write(sectors - 1, sectors - 33, 1, first[1]);
        if break_primary {
            disk[2 * 512 + 32] ^= 0x01; // a primary entry byte, not its CRC
        }
        disk
    }

    /// D-287: the primary GPT is used when its CRCs match; a damaged primary
    /// falls back to the backup copy.
    #[test]
    fn d287_gpt_crc_and_backup_are_used() {
        let image = gpt_disk([34, 40], false);
        let source = crate::image::fuzz_support::MemSource::new(image.clone());
        let parts = read_gpt(&source, image.len() as u64).unwrap();
        assert_eq!(parts[0].start_lba, 34);
        let image = gpt_disk([34, 40], true);
        let source = crate::image::fuzz_support::MemSource::new(image.clone());
        let parts = read_gpt(&source, image.len() as u64).unwrap();
        assert_eq!(parts[0].start_lba, 40);
    }

    /// D-289: past the probe cap, partitions are listed as not probed.
    #[test]
    fn d289_only_the_first_partitions_are_probed() {
        let entries = 200usize;
        let sectors = 512u64;
        let mut disk = vec![0u8; (sectors * 512) as usize];
        disk[446 + 4] = 0xEE;
        disk[510] = 0x55;
        disk[511] = 0xAA;
        let mut table = vec![0u8; entries * 128];
        for i in 0..entries {
            let e = &mut table[i * 128..(i + 1) * 128];
            e[0] = 0xAF;
            let first = 100 + i as u64;
            e[32..40].copy_from_slice(&first.to_le_bytes());
            e[40..48].copy_from_slice(&first.to_le_bytes());
        }
        let mut hdr = vec![0u8; 92];
        hdr[0..8].copy_from_slice(b"EFI PART");
        hdr[12..16].copy_from_slice(&92u32.to_le_bytes());
        hdr[32..40].copy_from_slice(&(sectors - 1).to_le_bytes());
        hdr[72..80].copy_from_slice(&2u64.to_le_bytes());
        hdr[80..84].copy_from_slice(&(entries as u32).to_le_bytes());
        hdr[84..88].copy_from_slice(&128u32.to_le_bytes());
        hdr[88..92].copy_from_slice(&crc32fast::hash(&table).to_le_bytes());
        let crc = crc32fast::hash(&hdr);
        hdr[16..20].copy_from_slice(&crc.to_le_bytes());
        disk[512..512 + 92].copy_from_slice(&hdr);
        disk[1024..1024 + table.len()].copy_from_slice(&table);
        let source = crate::image::fuzz_support::MemSource::new(disk.clone());
        let set = detect_all(&source, disk.len() as u64).unwrap();
        assert_eq!(set.partitions.len(), entries);
        let skipped = set
            .errors
            .iter()
            .filter(|e| e.reason.contains("not probed"))
            .count();
        assert_eq!(skipped, entries - MAX_PROBED_PARTITIONS);
    }
}
