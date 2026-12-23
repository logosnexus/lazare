//! Volume Shadow Copy reader for `--metadata-history vss` (D-153).
//!
//! A shadow copy keeps, in 16 KiB blocks, the old content of every block that
//! changed after the snapshot. Reading the volume through a store gives the
//! volume as it was, including an `$MFT` whose records have since been
//! reused and data clusters that have since been overwritten.
//!
//! The layout follows the libvshadow documentation ("Volume Shadow Snapshot
//! (VSS) format", J. Metz): the volume header at 0x1E00, catalog blocks,
//! catalog entries 2 and 3, store block lists and block descriptors. Store
//! bitmaps are not read: an unused block reads from the current volume, which
//! only matters for blocks that were free at snapshot time.

use crate::io::ImageSource;
use std::collections::{BTreeMap, BTreeSet};

/// The VSS identifier, {3808876b-c176-4e48-b7ae-04046e6cc752}, as stored.
pub(super) const VSS_ID: [u8; 16] = [
    0x6b, 0x87, 0x08, 0x38, 0x76, 0xc1, 0x48, 0x4e, 0xb7, 0xae, 0x04, 0x04, 0x6e, 0x6c, 0xc7, 0x52,
];
/// Offset of the VSS volume header in the volume.
const HEADER_OFFSET: u64 = 0x1E00;
/// Catalog, list and data block size.
pub(super) const BLOCK: u64 = 0x4000;
/// Size of a block header in catalog and list blocks.
const BLOCK_HEAD: usize = 128;
/// Catalog entry size.
const CATALOG_ENTRY: usize = 128;
/// Block descriptor size.
const DESCRIPTOR: usize = 32;
/// Sector granularity of an overlay bitmap.
const SECTOR: u64 = 512;

const FLAG_FORWARDER: u32 = 0x01;
const FLAG_OVERLAY: u32 = 0x02;
const FLAG_NOT_USED: u32 = 0x04;

/// Bounds for one shadow-copy read.
#[derive(Debug, Clone, Copy)]
pub(super) struct VssLimits {
    /// Most catalog blocks followed.
    pub max_catalog_blocks: usize,
    /// Most stores read.
    pub max_stores: usize,
    /// Most block descriptors kept over all stores.
    pub max_descriptors: usize,
}

/// One store's mapping from an original block to where its old bytes are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mapping {
    /// The whole block is at this volume offset.
    Copy(u64),
    /// The block is the newer store's (or the volume's) block at this
    /// original offset.
    Forward(u64),
    /// The sectors set in the bitmap are at this volume offset; the rest come
    /// from the layer below.
    Overlay(u64, u32),
}

/// One shadow copy store, newest last once sorted.
#[derive(Debug, Clone)]
pub(super) struct Store {
    /// Creation FILETIME from the catalog.
    pub created: u64,
    /// Volume size the catalog records.
    pub volume_size: u64,
    blocks: BTreeMap<u64, Mapping>,
}

#[cfg(test)]
impl Store {
    /// D-703: a store whose snapshot keeps each `(block, at)` of `copies`
    /// at volume offset `at`, for tests outside this module.
    pub(super) fn with_copies(volume_size: u64, copies: &[(u64, u64)]) -> Self {
        Self {
            created: 0,
            volume_size,
            blocks: copies
                .iter()
                .map(|&(block, at)| (block, Mapping::Copy(at)))
                .collect(),
        }
    }
}

/// Counters of one shadow-copy read.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct VssStats {
    /// Stores found in the catalog.
    pub stores: usize,
    /// Block descriptors kept.
    pub descriptors: usize,
    /// True when a bound stopped the read.
    pub limited: bool,
}

fn le32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off.checked_add(4)?)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
}

fn le64(b: &[u8], off: usize) -> Option<u64> {
    b.get(off..off.checked_add(8)?)
        .and_then(|s| s.try_into().ok())
        .map(u64::from_le_bytes)
}

/// Reads volume-relative bytes for the parser; `None` on a short read.
pub(super) trait VolumeBytes {
    fn read(&self, offset: u64, len: usize) -> Option<Vec<u8>>;
    /// The volume's length in bytes.
    fn len(&self) -> u64;
}

/// A volume inside an image source.
pub(super) struct VolumeAt<'a> {
    pub source: &'a dyn ImageSource,
    pub offset: u64,
    pub len: u64,
}

impl VolumeBytes for VolumeAt<'_> {
    fn read(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        if offset.checked_add(len as u64)? > self.len {
            return None;
        }
        crate::io::read_vec_at(self.source, self.offset.checked_add(offset)?, len).ok()
    }

    fn len(&self) -> u64 {
        self.len
    }
}

/// The bytes of one 16 KiB block if it is a VSS block of `kind`.
fn vss_block(volume: &dyn VolumeBytes, offset: u64, kind: u32) -> Option<Vec<u8>> {
    if offset == 0 || !offset.is_multiple_of(SECTOR) {
        return None;
    }
    let block = volume.read(offset, BLOCK as usize)?;
    (block.get(0..16) == Some(&VSS_ID[..]) && le32(&block, 20) == Some(kind)).then_some(block)
}

/// Follow a chain of 16 KiB blocks of `kind` from `first`, bounded and
/// without revisiting a block.
fn chain(volume: &dyn VolumeBytes, first: u64, kind: u32, max: usize) -> (Vec<Vec<u8>>, bool) {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut next = first;
    while next != 0 && seen.insert(next) {
        if out.len() >= max {
            return (out, true);
        }
        let Some(block) = vss_block(volume, next, kind) else {
            break;
        };
        next = le64(&block, 40).unwrap_or(0);
        out.push(block);
    }
    (out, false)
}

/// Read the stores of a volume's shadow copies, oldest first. An empty
/// result means the volume has no (readable) VSS catalog.
pub(super) fn read_stores(volume: &dyn VolumeBytes, limits: &VssLimits) -> (Vec<Store>, VssStats) {
    let mut stats = VssStats::default();
    let Some(header) = volume.read(HEADER_OFFSET, 512) else {
        return (Vec::new(), stats);
    };
    if header.get(0..16) != Some(&VSS_ID[..]) || le32(&header, 20) != Some(1) {
        return (Vec::new(), stats);
    }
    let catalog = le64(&header, 48).unwrap_or(0);
    let (blocks, limited) = chain(volume, catalog, 2, limits.max_catalog_blocks);
    stats.limited |= limited;
    // Entry type 2 carries the creation time, type 3 the store's locations;
    // they share the store identifier.
    let mut created: BTreeMap<[u8; 16], (u64, u64)> = BTreeMap::new();
    let mut lists: Vec<([u8; 16], u64)> = Vec::new();
    for block in &blocks {
        for entry in block
            .get(BLOCK_HEAD..)
            .unwrap_or(&[])
            .as_chunks::<CATALOG_ENTRY>()
            .0
        {
            let Some(id) = entry.get(16..32).and_then(|s| <[u8; 16]>::try_from(s).ok()) else {
                continue;
            };
            match le64(entry, 0) {
                Some(2) => {
                    created.insert(
                        id,
                        (le64(entry, 48).unwrap_or(0), le64(entry, 8).unwrap_or(0)),
                    );
                }
                Some(3) => lists.push((id, le64(entry, 8).unwrap_or(0))),
                _ => {}
            }
        }
    }
    let mut stores = Vec::new();
    for (id, list) in lists {
        if stores.len() >= limits.max_stores {
            stats.limited = true;
            break;
        }
        let Some(&(time, size)) = created.get(&id) else {
            continue;
        };
        let budget = limits.max_descriptors.saturating_sub(stats.descriptors);
        let (map, count, limited) = read_block_list(volume, list, budget);
        stats.descriptors += count;
        stats.limited |= limited;
        stores.push(Store {
            created: time,
            volume_size: size,
            blocks: map,
        });
    }
    stores.sort_by_key(|s| s.created);
    stats.stores = stores.len();
    (stores, stats)
}

/// Read one store's block list, applying the successive-descriptor rules of
/// the libvshadow documentation in their simplest form: a later descriptor
/// for the same block replaces an earlier one, an overlay extends an overlay
/// and "not used" descriptors are ignored.
fn read_block_list(
    volume: &dyn VolumeBytes,
    first: u64,
    budget: usize,
) -> (BTreeMap<u64, Mapping>, usize, bool) {
    let max_blocks = budget / ((BLOCK as usize - BLOCK_HEAD) / DESCRIPTOR) + 1;
    let (blocks, mut limited) = chain(volume, first, 3, max_blocks);
    let mut map = BTreeMap::new();
    let mut count = 0usize;
    'blocks: for block in &blocks {
        for d in block
            .get(BLOCK_HEAD..)
            .unwrap_or(&[])
            .as_chunks::<DESCRIPTOR>()
            .0
        {
            let (Some(original), Some(relative), Some(stored), Some(flags), Some(bitmap)) = (
                le64(d, 0),
                le64(d, 8),
                le64(d, 16),
                le32(d, 24),
                le32(d, 28),
            ) else {
                continue;
            };
            if original == 0 && stored == 0 && flags == 0 {
                continue;
            }
            if flags & FLAG_NOT_USED != 0 || original % BLOCK != 0 {
                continue;
            }
            if count >= budget {
                limited = true;
                break 'blocks;
            }
            count += 1;
            let mapping = if flags & FLAG_FORWARDER != 0 {
                // D-249: a forwarder names another block of the volume; one
                // off the block grid or past the volume end would send the
                // read outside it.
                if relative == original
                    || relative % BLOCK != 0
                    || relative
                        .checked_add(BLOCK)
                        .is_none_or(|end| end > volume.len())
                {
                    continue;
                }
                Mapping::Forward(relative)
            } else if flags & FLAG_OVERLAY != 0 {
                match map.get(&original) {
                    Some(Mapping::Overlay(at, bits)) if *at == stored => {
                        Mapping::Overlay(stored, bits | bitmap)
                    }
                    _ => Mapping::Overlay(stored, bitmap),
                }
            } else {
                Mapping::Copy(stored)
            };
            if stored % SECTOR != 0 && !matches!(mapping, Mapping::Forward(_)) {
                continue;
            }
            // D-213 (Low 10): a stored copy must lie inside the volume, so a
            // crafted store cannot point a snapshot read at other image data.
            if !matches!(mapping, Mapping::Forward(_))
                && stored
                    .checked_add(BLOCK)
                    .is_none_or(|end| end > volume.len())
            {
                continue;
            }
            map.insert(original, mapping);
        }
    }
    (map, count, limited)
}

/// A shadow copy as a volume: reads resolve each 16 KiB block through the
/// store and every newer store, then the current volume.
pub(super) struct SnapshotView<'a> {
    stores: &'a [Store],
    /// Index of the snapshot's store in `stores` (oldest first).
    index: usize,
    len: u64,
}

impl<'a> SnapshotView<'a> {
    pub(super) fn new(stores: &'a [Store], index: usize, current_len: u64) -> Self {
        let len = stores
            .get(index)
            .map(|s| s.volume_size)
            .filter(|&size| size != 0)
            .unwrap_or(current_len)
            .min(current_len);
        Self { stores, index, len }
    }

    pub(super) fn len(&self) -> u64 {
        self.len
    }

    /// Where the snapshot's byte `offset` lives on the current volume, and how
    /// many following bytes live contiguously there (at most to the end of
    /// its sector or block).
    pub(super) fn locate(&self, offset: u64) -> Option<(u64, u64)> {
        if offset >= self.len {
            return None;
        }
        let mut block = offset - offset % BLOCK;
        let within = offset % BLOCK;
        let mut layer = self.index;
        let mut guard = 0;
        while let Some(store) = self.stores.get(layer) {
            guard += 1;
            if guard > 4 * self.stores.len() + 4 {
                return None;
            }
            match store.blocks.get(&block) {
                Some(Mapping::Copy(at)) => return Some((at.checked_add(within)?, BLOCK - within)),
                Some(Mapping::Forward(next)) => {
                    block = *next;
                    layer += 1;
                }
                Some(Mapping::Overlay(at, bits)) => {
                    let sector = within / SECTOR;
                    if bits.checked_shr(sector as u32).unwrap_or(0) & 1 != 0 {
                        let rest = SECTOR - within % SECTOR;
                        return Some((at.checked_add(within)?, rest));
                    }
                    let rest = SECTOR - within % SECTOR;
                    let below = self.below(block, within, layer + 1)?;
                    return Some((below, rest));
                }
                None => layer += 1,
            }
        }
        Some((block.checked_add(within)?, BLOCK - within))
    }

    /// Resolve `block + within` starting at store `layer`. D-250: a lower
    /// overlay supplies only the sectors its bitmap marks; any other sector
    /// is looked up further down.
    fn below(&self, mut block: u64, within: u64, mut layer: usize) -> Option<u64> {
        let mut guard = 0;
        while let Some(store) = self.stores.get(layer) {
            guard += 1;
            if guard > 4 * self.stores.len() + 4 {
                return None;
            }
            match store.blocks.get(&block) {
                Some(Mapping::Copy(at)) => return at.checked_add(within),
                Some(Mapping::Overlay(at, bits)) => {
                    let sector = within / SECTOR;
                    if bits.checked_shr(sector as u32).unwrap_or(0) & 1 != 0 {
                        return at.checked_add(within);
                    }
                    layer += 1;
                }
                Some(Mapping::Forward(next)) => {
                    block = *next;
                    layer += 1;
                }
                None => layer += 1,
            }
        }
        block.checked_add(within)
    }

    /// Split a snapshot range into current-volume ranges, merging neighbours.
    pub(super) fn map_range(&self, start: u64, len: u64) -> Option<Vec<(u64, u64)>> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        let mut cur = start;
        let end = start.checked_add(len)?;
        while cur < end {
            let (at, run) = self.locate(cur)?;
            let take = run.min(end - cur);
            match out.last_mut() {
                Some((prev, plen)) if prev.checked_add(*plen) == Some(at) => *plen += take,
                _ => out.push((at, take)),
            }
            cur += take;
        }
        Some(out)
    }
}

/// The snapshot as an [`ImageSource`] whose offset 0 is the volume start.
pub(super) struct SnapshotSource<'a> {
    pub view: SnapshotView<'a>,
    pub base: &'a dyn ImageSource,
    pub volume_offset: u64,
}

impl ImageSource for SnapshotSource<'_> {
    fn len(&self) -> u64 {
        self.view.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut done = 0usize;
        while done < buf.len() {
            let Some((at, run)) = self.view.locate(offset + done as u64) else {
                break;
            };
            let take = usize::try_from(run)
                .unwrap_or(usize::MAX)
                .min(buf.len() - done);
            let Some(dst) = buf.get_mut(done..done + take) else {
                break;
            };
            let phys = self.volume_offset.saturating_add(at);
            let n = self.base.read_at(phys, dst)?;
            done += n;
            if n < take {
                break;
            }
        }
        Ok(done)
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "vss_tests.rs"]
mod tests;
