//! Old FAT directories in free space (D-828).
//!
//! A quick format empties the root directory and both FATs and leaves every
//! other directory where it was. The first cluster of a directory names
//! itself in its `.` entry. A later cluster has no such mark, so it is taken
//! for one when every entry in it is well formed. The new volume has to have
//! the clusters of the old one, because an entry names its first cluster by
//! number.

use super::{
    claim_clusters, dir_start, dos_datetime, layout_for, le16_at, le32_at, scan_dir_block,
    usable_fat, DirBlock, DirScan, DirState, FatLayout,
};
use crate::fs::orphans::{Finder, Places, Window};
use crate::fs::{DeletedEntry, MetadataLimits, VolumeCtx};
use crate::util::Extent;
use anyhow::Result;
use std::borrow::Cow;

const ENTRY: usize = 32;
const ATTR_LABEL: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_LONG_NAME: u8 = 0x0F;
/// The two attribute bits that are always clear.
const ATTR_RESERVED: u8 = 0xC0;
const DELETED: u8 = 0xE5;

/// The directory clusters found so far.
pub(in crate::fs) struct Directories<'a, 'b> {
    ctx: &'a VolumeCtx<'b>,
    limits: &'a MetadataLimits,
    layout: FatLayout,
    fat: Cow<'a, [u8]>,
    allocation_unknown: bool,
    places: Places,
    state: DirState,
}

impl<'a, 'b> Directories<'a, 'b> {
    pub(in crate::fs) fn open(
        ctx: &'a VolumeCtx<'b>,
        boot_at: Option<u64>,
        limits: &'a MetadataLimits,
    ) -> Result<Self> {
        let boot = crate::fs::read_boot(ctx, boot_at)?;
        let layout = layout_for(&boot, ctx.offset, ctx.max_len)?;
        let (fat, allocation_unknown) = usable_fat(ctx, &layout)?;
        Ok(Self {
            ctx,
            limits,
            layout,
            fat,
            allocation_unknown,
            places: Places::new(limits),
            state: DirState::default(),
        })
    }

    /// Whether the cluster that begins at image offset `at` is part of a
    /// directory.
    fn is_directory(&self, at: u64, cluster: &[u8]) -> bool {
        let geom = &self.layout.geom;
        let clusters = geom.total_clusters.saturating_add(2);
        let mut entries = cluster.as_chunks::<ENTRY>().0.iter();
        let Some(into) = at.checked_sub(geom.data_start_byte) else {
            return false;
        };
        let own = into / geom.cluster_size + 2;
        let begins = entries.clone().take(2).map(|e| e.get(..12));
        if begins.eq([
            Some(b".          \x10".as_slice()),
            Some(b"..         \x10"),
        ]) {
            return entries
                .next()
                .is_some_and(|dot| dir_start(dot, self.layout.width) == own);
        }
        let mut files = 0usize;
        for entry in entries.by_ref() {
            if entry.first() == Some(&0) {
                // Nothing was ever stored behind the end of a directory.
                return files > 0
                    && entry.iter().all(|&b| b == 0)
                    && entries.all(|entry| entry.iter().all(|&b| b == 0));
            }
            let Some(kind) = well_formed(entry, |e| dir_start(e, self.layout.width), clusters)
            else {
                return false;
            };
            files += usize::from(kind == Kind::File);
        }
        files > 0
    }
}

#[derive(PartialEq, Eq)]
enum Kind {
    File,
    Other,
}

/// What a directory entry is, when every field of it can be right.
fn well_formed(entry: &[u8], start: impl Fn(&[u8]) -> u64, clusters: u64) -> Option<Kind> {
    let first = *entry.first()?;
    let attributes = *entry.get(11)?;
    if attributes == ATTR_LONG_NAME {
        let number = first & !0x40;
        let numbered = first == DELETED || (1..=20).contains(&number);
        return (numbered && entry.get(12) == Some(&0) && le16_at(entry, 0x1A) == 0)
            .then_some(Kind::Other);
    }
    let name_ok = entry.get(1..11)?.iter().all(|&b| short_name_byte(b))
        && (first == DELETED || first == 0x05 || short_name_byte(first));
    let date_ok = |at: usize| {
        let date = le16_at(entry, at);
        date == 0 || dos_datetime(date, 0).is_some()
    };
    if attributes & ATTR_RESERVED != 0
        || !name_ok
        || entry.get(12)? & !0x18 != 0
        || *entry.get(13)? > 199
        || ![0x10, 0x12, 0x18].into_iter().all(date_ok)
        || dos_datetime(0x21, le16_at(entry, 0x16)).is_none()
    {
        return None;
    }
    if attributes & ATTR_LABEL != 0 {
        return Some(Kind::Other);
    }
    let first_cluster = start(entry);
    let size = le32_at(entry, 0x1C);
    let directory = attributes & ATTR_DIRECTORY != 0;
    let placed = (2..clusters).contains(&first_cluster);
    let sound = match (directory, placed) {
        (true, placed) => placed && size == 0,
        (false, true) => size > 0,
        (false, false) => first_cluster == 0 && size == 0,
    };
    sound.then_some(if directory { Kind::Other } else { Kind::File })
}

/// Bytes that may stand in a short name. Lower-case letters are stored as
/// upper-case ones, and a code page may use everything above 0x7F.
fn short_name_byte(byte: u8) -> bool {
    byte >= 0x20 && !byte.is_ascii_lowercase() && !b"\"*+,./:;<=>?[\\]|\x7F".contains(&byte)
}

impl Finder for Directories<'_, '_> {
    fn look(&mut self, window: &Window<'_>) -> Result<()> {
        let size = usize::try_from(self.layout.geom.cluster_size)?;
        for (at, cluster) in window.blocks(size) {
            if !self.is_directory(at, cluster) {
                continue;
            }
            self.places.push(at);
            for entry in cluster.as_chunks::<ENTRY>().0 {
                let kind = entry.get(11).copied().unwrap_or(0);
                let dot = entry.first() == Some(&b'.');
                if kind == ATTR_LONG_NAME || kind & ATTR_LABEL != 0 || dot {
                    continue;
                }
                let start = dir_start(entry, self.layout.width);
                let size = if kind & ATTR_DIRECTORY != 0 {
                    1
                } else {
                    u64::from(le32_at(entry, 0x1C))
                };
                claim_clusters(&self.layout.geom, start, size, &mut self.state.claims);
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
        let size = usize::try_from(self.layout.geom.cluster_size)?;
        // A long name that began at the end of the cluster before this one.
        let follows = index
            .checked_sub(1)
            .and_then(|before| self.places.get(before))
            .is_some_and(|before| before.saturating_add(size as u64) == at);
        if !follows {
            self.state.lfn_parts.clear();
        }
        let Some(data) = self.ctx.read_or_unreadable(at, size)? else {
            return Ok(Vec::new());
        };
        let scan = DirScan {
            ctx: self.ctx,
            layout: &self.layout,
            fat: &self.fat,
            allocation_unknown: self.allocation_unknown,
            limits: self.limits,
            volume_end: self.ctx.offset.saturating_add(self.ctx.max_len),
        };
        let block = DirBlock {
            data: &data,
            phys: at,
            depth: 0,
            orphan: true,
        };
        scan_dir_block(&scan, &block, &mut self.state)?;
        self.state.queue.clear();
        self.state.claims.clear();
        Ok(std::mem::take(&mut self.state.out))
    }

    fn claims(&mut self) -> Vec<Extent> {
        std::mem::take(&mut self.state.claims)
    }
}
