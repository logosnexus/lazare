//! Old `exFAT` directories in free space (D-828).
//!
//! A quick format empties the root directory and leaves every other directory
//! where it was, and the FAT chains with them. A cluster is taken for part of
//! a directory when a file entry set with a matching checksum begins in it. The
//! new volume has to have the clusters of the old one, because an entry names
//! its first cluster by number.

use super::{
    parse_file_set, parse_geometry, read_bitmap, read_root_info, FatReader, FileSet, Walker,
    ATTR_DIRECTORY, ENTRY_LEN,
};
use crate::fs::orphans::{Finder, Places, Window};
use crate::fs::{DeletedEntry, MetadataLimits, MetadataScanStats, VolumeCtx, PIECE_COST};
use crate::util::Extent;
use anyhow::Result;
use std::collections::{BTreeSet, VecDeque};

/// Most entries one set has.
const LONGEST_SET: usize = 19;

/// The directory clusters found so far.
pub(in crate::fs) struct Directories<'a, 'b> {
    walker: Walker<'a, 'b>,
    places: Places,
}

impl<'a, 'b> Directories<'a, 'b> {
    pub(in crate::fs) fn open(
        ctx: &'a VolumeCtx<'b>,
        boot_at: Option<u64>,
        limits: &'a MetadataLimits,
    ) -> Result<Self> {
        let boot = crate::fs::read_boot(ctx, boot_at)?;
        let geom = parse_geometry(&boot, ctx.offset, ctx.max_len)?;
        let mut fat = FatReader::new(ctx, &geom);
        let root = read_root_info(ctx, &geom, &mut fat, limits)?;
        let bitmap = read_bitmap(ctx, &geom, &mut fat, &root)?.ok();
        Ok(Self {
            walker: Walker {
                ctx,
                geom,
                limits,
                bitmap,
                fat,
                queue: VecDeque::new(),
                visited: BTreeSet::new(),
                out: Vec::new(),
                claims: Vec::new(),
                pieces_left: 0,
                work: 0,
                stats: MetadataScanStats::default(),
            },
            places: Places::new(limits),
        })
    }

    /// The directory cluster at image offset `at` and, so that a set which
    /// goes on in the next cluster is whole, the first entries of that one:
    /// the next in the FAT chain, or else on the volume.
    fn read_directory(&mut self, at: u64) -> Result<Option<Vec<u8>>> {
        let geom = &self.walker.geom;
        let size = geom.cluster_size;
        let Some(into) = at.checked_sub(geom.heap_start) else {
            return Ok(None);
        };
        let cluster = into / size + super::FIRST_DATA_CLUSTER;
        let chained = self.walker.fat.get(cluster).ok().flatten();
        let next = chained
            .map(u64::from)
            .filter(|&next| geom.valid_cluster(next))
            .unwrap_or(cluster + 1);
        let ctx = self.walker.ctx;
        let Some(mut bytes) = ctx.read_or_unreadable(at, usize::try_from(size)?)? else {
            return Ok(None);
        };
        if let Some(next) = geom.cluster_phys(next).filter(|_| geom.valid_cluster(next)) {
            let more = LONGEST_SET * ENTRY_LEN;
            bytes.extend(ctx.read_vec(next, more).unwrap_or_default());
        }
        Ok(Some(bytes))
    }
}

/// The file entry sets that begin in the first `len` bytes of `bytes` and
/// match their checksum, with their places.
fn sets<'s>(
    bytes: &'s [u8],
    len: usize,
    limits: &'s MetadataLimits,
) -> impl Iterator<Item = (usize, FileSet)> + 's {
    let mut index = 0usize;
    std::iter::from_fn(move || {
        while index < len / ENTRY_LEN {
            let at = index;
            index += 1;
            // Most free space is not a directory: look at the first byte
            // before anything else.
            if bytes
                .get(at * ENTRY_LEN)
                .is_none_or(|kind| kind & 0x7F != super::TYPE_FILE)
            {
                continue;
            }
            if let Some((set, span)) = parse_file_set(bytes, at, limits) {
                if set.checksum_ok {
                    index = at + span;
                    return Some((at, set));
                }
            }
        }
        None
    })
}

impl Finder for Directories<'_, '_> {
    fn look(&mut self, window: &Window<'_>) -> Result<()> {
        let size = usize::try_from(self.walker.geom.cluster_size)?;
        let limits = self.walker.limits;
        for (at, cluster) in window.blocks(size) {
            let mut directory = false;
            for (_, set) in sets(cluster, size, limits) {
                directory = true;
                if set.data_len == 0 || !self.walker.geom.valid_cluster(set.first_cluster) {
                    continue;
                }
                let chain = if set.flags & super::FLAG_NO_FAT_CHAIN == 0 {
                    self.walker.pieces_left = limits.max_runlist_entries as u64;
                    self.walker.kept_chain(set.first_cluster, set.data_len)?
                } else {
                    None
                };
                self.walker.claim(&set, chain.as_deref());
            }
            if directory {
                self.places.push(at);
            }
        }
        Ok(())
    }

    fn places(&self) -> &Places {
        &self.places
    }

    fn files(&mut self, index: usize) -> Result<Vec<DeletedEntry>> {
        let Some(at) = self.places.get(index) else {
            return Ok(Vec::new());
        };
        let Some(bytes) = self.read_directory(at)? else {
            return Ok(Vec::new());
        };
        let limits = self.walker.limits;
        let size = usize::try_from(self.walker.geom.cluster_size)?;
        self.walker.pieces_left = limits.max_work_bytes / PIECE_COST;
        for (entry, mut set) in sets(&bytes, size, limits) {
            // An old directory is found on its own, wherever it is.
            if set.attributes & ATTR_DIRECTORY != 0 {
                continue;
            }
            // Live when the volume was formatted, and gone since.
            set.in_use = false;
            let record = at.saturating_add((entry * ENTRY_LEN) as u64);
            self.walker.handle_set(&set, Some(record), 0)?;
        }
        self.walker.claims.clear();
        Ok(std::mem::take(&mut self.walker.out))
    }

    fn claims(&mut self) -> Vec<Extent> {
        std::mem::take(&mut self.walker.claims)
    }
}
