#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! Where the clusters of a deleted file may be when nothing names them any
//! more (D-827).
//!
//! FAT keeps the first cluster and the size of a deleted file and frees its
//! chain. The one run that starts at the first cluster is the file when it was
//! stored in one piece. A file that was split went around the clusters that
//! were taken when it was written, because the drivers hand out the next free
//! cluster. Two kinds of them can still be told apart: clusters in use now, and
//! clusters that other deleted directory entries start at. Each kind left out
//! gives one more place to look. None of them is evidence by itself: the caller
//! keeps one only when the bytes there check out as a whole file.

use super::{DeletedEntry, MetadataPiece, MetadataPieceKind};
use crate::util::Extent;

/// Note: clusters that are in use now were left out.
pub const NOTE_SKIPS_ALLOCATED: &str = "layout_skips_allocated_clusters";
/// Note: clusters that other deleted entries name were left out as well.
pub const NOTE_SKIPS_DELETED: &str = "layout_skips_clusters_of_deleted_files";

/// Most pieces one layout may have. A deleted file in more pieces than this
/// is not put together from a guess.
const MAX_PIECES: usize = 4096;

/// Most claims one volume scan collects; at 16 bytes each they stay near 4 MiB.
pub(super) const MAX_CLAIMS: usize = 1 << 18;

/// Remember the clusters a deleted directory entry names, as bytes of the
/// image.
pub(super) fn push_claim(claims: &mut Vec<Extent>, offset: u64, len: u64) {
    if len > 0 && claims.len() < MAX_CLAIMS {
        claims.push(Extent { offset, len });
    }
}

impl DeletedEntry {
    /// True when this entry was built by `DeletedEntry::other_layouts`.
    #[must_use]
    pub fn skips_clusters(&self) -> bool {
        self.notes
            .iter()
            .any(|n| n == NOTE_SKIPS_ALLOCATED || n == NOTE_SKIPS_DELETED)
    }

    /// The same file read from other clusters, most likely first; empty when
    /// the file system names its clusters or there is nothing to leave out.
    ///
    /// `free` is the free space of the volume and `claims` the clusters that
    /// deleted directory entries name, both sorted by offset.
    pub(crate) fn other_layouts(&self, free: &[Extent], claims: &[Extent]) -> Vec<Self> {
        let [piece] = self.pieces.as_slice() else {
            return Vec::new();
        };
        let (Some(start), true) = (
            piece.physical_start,
            self.contiguity_assumed() && !self.unsupported && self.clipped_from.is_none(),
        ) else {
            return Vec::new();
        };
        let run = vec![Extent {
            offset: start,
            len: piece.length,
        }];
        let mut found: Vec<(Vec<Extent>, &str)> = Vec::new();
        for (left_out, note) in [
            (&[][..], NOTE_SKIPS_ALLOCATED),
            (claims, NOTE_SKIPS_DELETED),
        ] {
            let Some(runs) = free_runs(start, piece.length, free, left_out) else {
                continue;
            };
            if runs != run && found.iter().all(|(seen, _)| *seen != runs) {
                found.push((runs, note));
            }
        }
        found
            .into_iter()
            .map(|(runs, note)| self.with_runs(&runs, note))
            .collect()
    }

    fn with_runs(&self, runs: &[Extent], note: &str) -> Self {
        let mut entry = self.clone();
        entry.overwritten_clusters = 0;
        entry.notes.retain(|n| {
            !matches!(
                n.as_str(),
                "fat_cluster_reallocated" | "bitmap_cluster_allocated"
            ) && n != super::exfat::NOTE_CHAIN_ASSUMED
        });
        entry.notes.push(note.to_string());
        let mut at = 0u64;
        entry.pieces = runs
            .iter()
            .map(|run| {
                let piece = MetadataPiece {
                    kind: MetadataPieceKind::Physical,
                    physical_start: Some(run.offset),
                    volume_offset: at,
                    length: run.len,
                    resident_bytes: None,
                };
                at = at.saturating_add(run.len);
                piece
            })
            .collect();
        entry
    }
}

/// The first `size` bytes of `free` from `start` on, without the `claims`
/// that begin behind `start`. A claim that begins at or before `start` says
/// nothing about this file: it is its own, or older than it. `None` when
/// `start` itself is in use, the free space ends first, or it takes too many
/// pieces.
fn free_runs(start: u64, size: u64, free: &[Extent], claims: &[Extent]) -> Option<Vec<Extent>> {
    let mut free = free.get(free.partition_point(|e| e.end() <= start)..)?;
    let mut claims = claims.get(claims.partition_point(|c| c.offset <= start)..)?;
    if free.first()?.offset > start {
        return None;
    }
    let mut runs: Vec<Extent> = Vec::new();
    let (mut at, mut left) = (start, size);
    while left > 0 {
        let (extent, later) = free.split_first()?;
        if extent.end() <= at {
            free = later;
            continue;
        }
        at = at.max(extent.offset);
        if let Some((claim, others)) = claims.split_first() {
            if claim.offset <= at {
                at = at.max(claim.end());
                claims = others;
                continue;
            }
        }
        let stop = claims
            .first()
            .map_or(extent.end(), |claim| claim.offset.min(extent.end()));
        let len = left.min(stop.saturating_sub(at));
        let room = runs.len() < MAX_PIECES;
        match runs.last_mut() {
            Some(last) if last.end() == at => last.len = last.len.saturating_add(len),
            _ if room => runs.push(Extent { offset: at, len }),
            _ => return None,
        }
        at = at.saturating_add(len);
        left = left.saturating_sub(len);
    }
    Some(runs)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::fs::exfat;

    fn extents(list: &[(u64, u64)]) -> Vec<Extent> {
        list.iter()
            .map(|&(offset, len)| Extent { offset, len })
            .collect()
    }

    fn entry(source: &'static str, start: u64, len: u64) -> DeletedEntry {
        let mut entry = DeletedEntry::new(source);
        entry.pieces.push(MetadataPiece {
            kind: MetadataPieceKind::Physical,
            physical_start: Some(start),
            volume_offset: 0,
            length: len,
            resident_bytes: None,
        });
        entry
    }

    fn places(entry: &DeletedEntry) -> Vec<(u64, u64, u64)> {
        entry
            .pieces
            .iter()
            .map(|p| (p.volume_offset, p.physical_start.unwrap(), p.length))
            .collect()
    }

    #[test]
    fn d827_a_file_goes_around_clusters_in_use_and_named_by_other_entries() {
        let file = entry("fat32_dir_entry", 100, 250);
        // In use now: 200..300. Another deleted entry begins at 350.
        let free = extents(&[(0, 200), (300, 700)]);
        let claims = extents(&[(100, 300), (350, 50)]);
        let layouts = file.other_layouts(&free, &claims);
        assert_eq!(layouts.len(), 2);
        assert_eq!(places(&layouts[0]), [(0, 100, 100), (100, 300, 150)]);
        assert_eq!(layouts[0].notes, [NOTE_SKIPS_ALLOCATED]);
        assert_eq!(
            places(&layouts[1]),
            [(0, 100, 100), (100, 300, 50), (150, 400, 100)]
        );
        assert_eq!(layouts[1].notes, [NOTE_SKIPS_DELETED]);
        for layout in &layouts {
            assert!(layout.skips_clusters() && !layout.contiguity_assumed());
            assert_eq!(layout.total_length(), 250);
        }
    }

    #[test]
    fn d827_there_is_no_other_place_without_something_to_leave_out() {
        let free = extents(&[(0, 1000)]);
        // One free run and no entry inside it: the run is already tried.
        assert!(entry("fat32_dir_entry", 100, 250)
            .other_layouts(&free, &extents(&[(100, 250), (700, 50)]))
            .is_empty());
        // The first cluster is in use now, or free space ends too early.
        assert!(entry("fat32_dir_entry", 100, 250)
            .other_layouts(&extents(&[(200, 800)]), &[])
            .is_empty());
        assert!(entry("fat32_dir_entry", 100, 250)
            .other_layouts(&extents(&[(0, 200), (300, 100)]), &[])
            .is_empty());
        // The file system names the clusters, or only a prefix is wanted.
        let split = extents(&[(0, 200), (300, 700)]);
        assert!(entry("ntfs_deleted_mft", 100, 250)
            .other_layouts(&split, &[])
            .is_empty());
        let mut clipped = entry("fat32_dir_entry", 100, 250);
        clipped.clipped_from = Some(9999);
        assert!(clipped.other_layouts(&split, &[]).is_empty());
    }

    #[test]
    fn d827_the_notes_of_the_failed_run_do_not_stay() {
        let mut file = entry(exfat::METADATA_SOURCE, 100, 250);
        file.overwritten_clusters = 3;
        for note in [
            exfat::NOTE_CHAIN_ASSUMED,
            "bitmap_cluster_allocated",
            "kept",
        ] {
            file.notes.push(note.to_string());
        }
        let layouts = file.other_layouts(&extents(&[(0, 200), (300, 700)]), &[]);
        assert_eq!(layouts.len(), 1);
        assert_eq!(layouts[0].notes, ["kept", NOTE_SKIPS_ALLOCATED]);
        assert_eq!(layouts[0].overwritten_clusters, 0);
    }

    #[test]
    fn d827_overlapping_claims_and_too_many_pieces() {
        let free = extents(&[(0, 1000)]);
        // The second claim lies inside the first, the third overlaps its end.
        let claims = extents(&[(110, 60), (120, 10), (160, 40)]);
        assert_eq!(
            free_runs(100, 30, &free, &claims).unwrap(),
            extents(&[(100, 10), (200, 20)])
        );
        let split: Vec<Extent> = (0..10_000u64)
            .map(|n| Extent {
                offset: n * 20,
                len: 10,
            })
            .collect();
        assert!(free_runs(0, 60_000, &split, &[]).is_none());
        assert_eq!(free_runs(0, 40_000, &split, &[]).unwrap().len(), 4000);
    }
}
