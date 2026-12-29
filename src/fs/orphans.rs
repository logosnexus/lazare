#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! File records that nothing on the volume leads to any more (D-828).
//!
//! A quick format writes new tables and a new root directory and leaves the
//! rest of the volume as it was. What the old file system knew about its files
//! is then still there, in space that is free now: NTFS `$MFT` records, FAT and
//! `exFAT` directories, XFS inodes. The free space of the volume is read once
//! to find them; then each record is turned into the files it describes.
//!
//! A record proves itself by its own structure: update sequence, checksum, its
//! own number. The clusters it names prove nothing, since they can hold newer
//! data by now, or belong to a file system that began somewhere else. The
//! caller therefore keeps a file only when all its clusters are free and hold
//! one whole file.

use super::{exfat, fat32, ntfs, xfs, DeletedEntry, FsInfo, FsKind, MetadataLimits, VolumeCtx};
use crate::io::read_vec_at;
use crate::util::Extent;
use anyhow::Result;

/// Note: the record was found in free space by `--recover orphans`.
pub const NOTE_ORPHAN: &str = "orphan_record";

/// Free space read at a time, unless one cluster is larger.
const WINDOW: u64 = 1 << 20;
/// Read past a window, so that a record that begins in it is whole.
const OVERLAP: u64 = 4096;
/// Free space read at a time where a whole window cannot be read.
const RETRY: usize = 4096;

/// One stretch of free space.
pub(super) struct Window<'w> {
    /// Image offset of `data`.
    pub offset: u64,
    pub data: &'w [u8],
    /// Records that begin in the first `starts` bytes belong to this window;
    /// the bytes behind them are there to complete the last ones.
    pub starts: usize,
}

impl Window<'_> {
    /// The blocks of `size` bytes that begin in this window, with their image
    /// offsets. A block that the data ends in is left out.
    pub fn blocks(&self, size: usize) -> impl Iterator<Item = (u64, &[u8])> {
        (0..self.starts).step_by(size.max(1)).filter_map(move |at| {
            let block = self.data.get(at..at.checked_add(size)?)?;
            Some((self.offset.saturating_add(at as u64), block))
        })
    }
}

/// Places of the records of one kind, at most `cap` of them.
pub(super) struct Places {
    at: Vec<u64>,
    cap: usize,
    /// More were seen than kept.
    pub full: bool,
}

impl Places {
    /// D-605: what is remembered stays within the work bytes of the pass.
    pub fn new(limits: &MetadataLimits) -> Self {
        let cap = limits.max_work_bytes / size_of::<u64>() as u64;
        Self {
            at: Vec::new(),
            cap: usize::try_from(cap).unwrap_or(usize::MAX),
            full: false,
        }
    }

    pub fn push(&mut self, offset: u64) {
        if self.at.len() < self.cap {
            self.at.push(offset);
        } else {
            self.full = true;
        }
    }

    pub fn get(&self, index: usize) -> Option<u64> {
        self.at.get(index).copied()
    }
}

/// Finds and reads the records of one kind.
pub(super) trait Finder {
    /// Remember the records that begin in `window`.
    fn look(&mut self, window: &Window<'_>) -> Result<()>;

    /// Where the records are.
    fn places(&self) -> &Places;

    /// The files that record `index` describes.
    fn files(&mut self, index: usize) -> Result<Vec<DeletedEntry>>;

    /// The clusters that all records name (D-827).
    fn claims(&mut self) -> Vec<Extent> {
        Vec::new()
    }
}

/// What the search read and found.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OrphanStats {
    /// Bytes of the volume to search: its free space and, on FAT and exFAT,
    /// what lies in front of the first cluster.
    pub free_bytes: u64,
    /// Bytes of it that were searched before the pass had to stop.
    pub searched_bytes: u64,
    /// Records found.
    pub records: usize,
    /// More records were seen than the pass may remember.
    pub full: bool,
}

/// The old records of one volume.
pub struct Orphans<'a> {
    /// The first one looks for `$MFT` records, which can lie anywhere.
    finders: Vec<Box<dyn Finder + 'a>>,
    free: &'a [Extent],
    cluster_size: u64,
    /// Where [`Orphans::next_files`] goes on: finder and record.
    next: (usize, usize),
    /// What the search came to.
    pub stats: OrphanStats,
    /// Clusters the records name, sorted by offset (D-827).
    pub claims: Vec<Extent>,
}

impl<'a> Orphans<'a> {
    /// Read the free space of `volume` and remember where old records are.
    pub fn find<'b: 'a>(
        ctx: &'a VolumeCtx<'b>,
        volume: &'a FsInfo,
        limits: &'a MetadataLimits,
    ) -> Result<Self> {
        // The volume may have been NTFS before it became something else, and
        // an `$MFT` record tells its own cluster size. The other kinds do not.
        let mut finders: Vec<Box<dyn Finder + 'a>> =
            vec![Box::new(ntfs::orphans::Records::new(ctx, limits))];
        match volume.kind {
            FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 => finders.push(Box::new(
                fat32::orphans::Directories::open(ctx, volume.boot_at, limits)?,
            )),
            FsKind::ExFat => finders.push(Box::new(exfat::orphans::Directories::open(
                ctx,
                volume.boot_at,
                limits,
            )?)),
            FsKind::Xfs => {
                finders.extend(xfs::orphans::Inodes::open(ctx, limits)?.map(|inodes| {
                    let inodes: Box<dyn Finder + 'a> = Box::new(inodes);
                    inodes
                }));
            }
            FsKind::Ntfs | FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 => {}
        }
        // The tables of FAT and exFAT belong to no cluster. exFAT aligns them,
        // so most of that space is not written when a volume is formatted, and
        // `mkntfs` begins the `$MFT` 16 KiB into the volume.
        let tables = match volume.kind {
            FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 | FsKind::ExFat => Extent {
                offset: volume.offset,
                len: volume.data_start.saturating_sub(volume.offset),
            },
            _ => Extent { offset: 0, len: 0 },
        };
        let free_bytes: u64 = volume.free_extents.iter().map(|e| e.len).sum();
        let mut found = Self {
            finders,
            free: &volume.free_extents,
            cluster_size: volume.cluster_size.max(1),
            next: (0, 0),
            stats: OrphanStats {
                free_bytes: free_bytes.saturating_add(tables.len),
                ..OrphanStats::default()
            },
            claims: Vec::new(),
        };
        if found.look_through(ctx, &[tables], 1)? {
            found.look_through(ctx, &volume.free_extents, usize::MAX)?;
        }
        for finder in &mut found.finders {
            let places = finder.places();
            found.stats.records = found.stats.records.saturating_add(places.at.len());
            found.stats.full |= places.full;
            found.claims.extend(finder.claims());
        }
        found.claims.sort_unstable_by_key(|claim| claim.offset);
        Ok(found)
    }

    /// Show `extents` to the first `count` finders. `false` when the run stops.
    fn look_through(
        &mut self,
        ctx: &VolumeCtx<'_>,
        extents: &[Extent],
        count: usize,
    ) -> Result<bool> {
        // A whole number of clusters, so that no directory cluster is cut.
        let step = WINDOW.next_multiple_of(self.cluster_size);
        for extent in extents {
            let mut at = extent.offset;
            while at < extent.end() {
                if ctx.reads.stop.reached() {
                    return Ok(false);
                }
                let starts = step.min(extent.end() - at);
                let len = starts.saturating_add(OVERLAP).min(extent.end() - at);
                let data = read_window(ctx, at, usize::try_from(len)?)?;
                let window = Window {
                    offset: at,
                    data: &data,
                    starts: usize::try_from(starts)?,
                };
                for finder in self.finders.iter_mut().take(count) {
                    finder.look(&window)?;
                }
                self.stats.searched_bytes = self.stats.searched_bytes.saturating_add(starts);
                at = at.saturating_add(starts);
            }
        }
        Ok(true)
    }

    /// The files that the next record describes, `None` after the last one.
    pub fn next_files(&mut self) -> Result<Option<Vec<DeletedEntry>>> {
        let (mut which, mut index) = self.next;
        let finder = loop {
            let Some(finder) = self.finders.get_mut(which) else {
                return Ok(None);
            };
            if index < finder.places().at.len() {
                break finder;
            }
            (which, index) = (which + 1, 0);
        };
        self.next = (which, index + 1);
        let mut files = finder.files(index)?;
        for file in &mut files {
            file.notes.push(NOTE_ORPHAN.to_string());
            let used = clusters_in_use(file, self.free, self.cluster_size);
            file.overwritten_clusters = file.overwritten_clusters.max(used);
        }
        Ok(Some(files))
    }
}

/// `len` bytes at `at`, with zeros for what cannot be read: a window with one
/// bad sector still holds the records around it.
fn read_window(ctx: &VolumeCtx<'_>, at: u64, len: usize) -> Result<Vec<u8>> {
    ctx.reads
        .check_read("a stretch of free space", len as u64)?;
    if let Ok(data) = read_vec_at(ctx.source, at, len) {
        return Ok(data);
    }
    let mut data = vec![0u8; len];
    let mut from = at;
    for part in data.chunks_mut(RETRY) {
        if let Some(bytes) = ctx.read_or_unreadable(from, part.len())? {
            part.copy_from_slice(&bytes);
        }
        from = from.saturating_add(part.len() as u64);
    }
    Ok(data)
}

/// How many clusters of `entry` are not free, by the volume's own map.
fn clusters_in_use(entry: &DeletedEntry, free: &[Extent], cluster_size: u64) -> u64 {
    let mut used = 0u64;
    for piece in &entry.pieces {
        let Some(start) = piece.physical_start else {
            continue;
        };
        let end = start.saturating_add(piece.length);
        let first = free.partition_point(|extent| extent.end() <= start);
        let covered: u64 = free
            .iter()
            .skip(first)
            .take_while(|extent| extent.offset < end)
            .map(|extent| extent.end().min(end) - extent.offset.max(start))
            .sum();
        let taken = piece.length.saturating_sub(covered);
        used = used.saturating_add(taken.div_ceil(cluster_size.max(1)));
    }
    used
}

impl DeletedEntry {
    /// True for an entry that [`Orphans`] found.
    #[must_use]
    pub fn is_orphan(&self) -> bool {
        self.notes.iter().any(|n| n == NOTE_ORPHAN)
    }
}

/// Bounded entry point for the `orphan_records` fuzz target: the volume that
/// `image` holds is searched as if all of it behind its first bytes were free.
#[doc(hidden)]
pub fn orphans_fuzz(image: &[u8], limits: &MetadataLimits) -> usize {
    let source = fat32::SliceSource { data: image };
    let len = image.len() as u64;
    let Ok(Some(mut volume)) = super::probe(&source, 0, len, None, None) else {
        return 0;
    };
    volume.free_extents = vec![Extent {
        offset: volume.data_start,
        len: volume
            .total_clusters
            .saturating_mul(volume.cluster_size)
            .min(len.saturating_sub(volume.data_start)),
    }];
    let fat = volume.fat_cache.clone();
    let ctx = VolumeCtx {
        source: &source,
        offset: 0,
        max_len: volume.length.min(len),
        partition_index: None,
        partition_type: None,
        reads: Default::default(),
        fat: fat.as_deref(),
    };
    let Ok(mut orphans) = Orphans::find(&ctx, &volume, limits) else {
        return 0;
    };
    let mut files = 0usize;
    while let Ok(Some(found)) = orphans.next_files() {
        files = files.saturating_add(found.len());
        for entry in &found {
            files = files.saturating_add(
                entry
                    .other_layouts(&volume.free_extents, &orphans.claims)
                    .len(),
            );
        }
    }
    files
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::super::{MetadataPiece, MetadataPieceKind};
    use super::*;

    #[test]
    fn d828_a_block_that_the_data_ends_in_is_left_out() {
        let data = [7u8; 1100];
        let window = Window {
            offset: 5000,
            data: &data,
            starts: 1100,
        };
        let at: Vec<u64> = window.blocks(512).map(|(at, _)| at).collect();
        assert_eq!(at, [5000, 5512]);
    }

    #[test]
    fn d828_clusters_outside_the_free_space_are_counted() {
        let free: Vec<Extent> = [(1000, 1000), (3000, 500)]
            .map(|(offset, len)| Extent { offset, len })
            .to_vec();
        let count = |start: u64, length: u64| {
            let mut entry = DeletedEntry::new("test");
            entry.pieces.push(MetadataPiece {
                kind: MetadataPieceKind::Physical,
                physical_start: Some(start),
                volume_offset: 0,
                length,
                resident_bytes: None,
            });
            clusters_in_use(&entry, &free, 100)
        };
        assert_eq!(count(1000, 1000), 0);
        assert_eq!(count(1500, 200), 0);
        assert_eq!(count(1900, 1200), 10);
        assert_eq!(count(3400, 200), 1);
        assert_eq!(count(0, 100), 1);
        assert_eq!(count(9000, 250), 3);
    }
}
