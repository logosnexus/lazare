//! XFS inodes in free space (D-828).
//!
//! mkfs writes new group headers and one new chunk of inodes and leaves the
//! old ones where they were; a running file system gives a chunk back once all
//! its inodes are free. A version 5 inode carries a checksum, its own number
//! and the UUID of its file system, and the number has to lead to the place
//! where it was found, so the new volume has to be laid out like the old one.
//! Version 4 inodes have none of the three and are left alone.
//!
//! An inode that was live when the volume was formatted still has its size;
//! one that was freed before is read as in [`super::recover`].

use super::dir::{self, Name};
use super::inode::{self, Inode, FORMAT_LOCAL};
use super::recover::{remember, Candidate, Recovery, NOTE_NAME_LOW_BITS};
use super::space::{self, FreeMap};
use super::superblock::Superblock;
use super::{be64, Volume};
use crate::fs::orphans::{Finder, Places, Window};
use crate::fs::{sanitize_name, DeletedEntry, MetadataLimits, VolumeCtx};
use anyhow::Result;
use std::collections::BTreeMap;

const INODE_UUID_AT: usize = 160;
const BLOCK_UUID_AT: usize = 24;
const BLOCK_OWNER_AT: usize = 40;

type Uuid = [u8; 16];

/// The inodes and names found so far.
pub(in crate::fs) struct Inodes<'a, 'b> {
    volume: Volume<'a, 'b>,
    limits: &'a MetadataLimits,
    free: FreeMap,
    places: Places,
    /// Names by file system and inode number, `None` when two entries differ.
    names: BTreeMap<(Uuid, u64), Option<Vec<u8>>>,
    /// The same for removed entries, which kept only the low half of it.
    low_names: BTreeMap<(Uuid, u32), Option<Vec<u8>>>,
}

fn uuid_at(bytes: &[u8], at: usize) -> Option<Uuid> {
    bytes.get(at..at + 16)?.try_into().ok()
}

impl<'a, 'b> Inodes<'a, 'b> {
    /// `None` on a version 4 volume.
    pub(in crate::fs) fn open(
        ctx: &'a VolumeCtx<'b>,
        limits: &'a MetadataLimits,
    ) -> Result<Option<Self>> {
        let volume = Volume::open(ctx)?;
        if !volume.sb.v5 {
            return Ok(None);
        }
        let (free, _) = space::free_space(&volume)?;
        Ok(Some(Self {
            volume,
            limits,
            free,
            places: Places::new(limits),
            names: BTreeMap::new(),
            low_names: BTreeMap::new(),
        }))
    }

    /// The inode in `raw`, read at image offset `at`, if it is where its
    /// number says it is.
    fn inode_at(&self, at: u64, raw: &[u8]) -> Option<Inode> {
        if raw.get(..2) != Some(b"IN".as_slice()) {
            return None;
        }
        let number = be64(raw, 152);
        let place = self.volume.sb.inode_byte(number)?;
        if self.volume.ctx.offset.checked_add(place)? != at {
            return None;
        }
        inode::parse(&self.volume.sb, number, raw)
    }

    fn add_names(&mut self, uuid: Uuid, names: Vec<Name>) {
        let cap = usize::try_from(self.limits.max_candidates).unwrap_or(usize::MAX);
        for found in names {
            if self.names.len().saturating_add(self.low_names.len()) >= cap {
                return;
            }
            if !found.low_only {
                remember(&mut self.names, (uuid, found.inode), found.name);
            } else if let Ok(low) = u32::try_from(found.inode) {
                remember(&mut self.low_names, (uuid, low), found.name);
            }
        }
    }

    /// The name of an inode, and whether only a removed entry gave it.
    fn name_of(&self, uuid: Uuid, number: u64) -> (Option<String>, bool) {
        let low = || {
            // The low half names one inode only where numbers fit 32 bits.
            let low = u32::try_from(number).ok()?;
            (!self.volume.sb.wide_inodes())
                .then(|| self.low_names.get(&(uuid, low)))
                .flatten()
        };
        let whole = self.names.get(&(uuid, number));
        let name = whole
            .or_else(low)
            .and_then(Option::as_ref)
            .and_then(|n| sanitize_name(&String::from_utf8_lossy(n), self.limits.max_name_bytes));
        let by_low_bits = whole.is_none() && name.is_some();
        (name, by_low_bits)
    }

    fn file(&mut self, at: u64) -> Result<Option<DeletedEntry>> {
        let len = usize::try_from(self.volume.sb.inode_size)?;
        let Some(raw) = self.volume.ctx.read_or_unreadable(at, len)? else {
            return Ok(None);
        };
        let (Some(inode), Some(uuid)) = (self.inode_at(at, &raw), uuid_at(&raw, INODE_UUID_AT))
        else {
            return Ok(None);
        };
        // The blocks of its map carry the UUID that the inode carries.
        self.volume.sb.meta_uuid = uuid;
        let cap = self.limits.max_runlist_entries;
        let (map, size) = if inode.is_free() {
            (inode::freed_map(&self.volume, &inode, cap), None)
        } else {
            let map = inode::live_map(&self.volume, &inode, cap);
            let size = inode.size;
            (map, Some(size))
        };
        if map.mappings.is_empty() || map.incomplete {
            return Ok(None);
        }
        let (name, by_low_bits) = self.name_of(uuid, inode.number);
        let found = Candidate {
            inode,
            map,
            at,
            size,
        };
        let mut recovery = Recovery::new(&self.volume, self.limits, &self.free);
        let mut entry = recovery.entry(&found);
        if let Some(entry) = &mut entry {
            entry.name = name;
            if by_low_bits {
                entry.notes.push(NOTE_NAME_LOW_BITS.to_string());
            }
        }
        Ok(entry)
    }
}

/// The names in the directory block `block`, read at image offset `at`, and
/// the file system it belongs to.
fn block_names(sb: &Superblock, block: &[u8], volume_byte: u64) -> Option<(Uuid, Vec<Name>)> {
    if !matches!(block.get(..4), Some(b"XDB3" | b"XDD3")) {
        return None;
    }
    let uuid = uuid_at(block, BLOCK_UUID_AT)?;
    let sb = Superblock {
        meta_uuid: uuid,
        ..sb.clone()
    };
    let names = dir::names(&sb, block, volume_byte, be64(block, BLOCK_OWNER_AT))?;
    Some((uuid, names))
}

impl Finder for Inodes<'_, '_> {
    fn look(&mut self, window: &Window<'_>) -> Result<()> {
        let sb = &self.volume.sb;
        let inode_size = usize::try_from(sb.inode_size)?;
        let block_size = usize::try_from(sb.block_size)?;
        let dir_block = usize::try_from(sb.dir_block_size)?;
        for (at, raw) in window.blocks(inode_size) {
            let Some(inode) = self.inode_at(at, raw) else {
                continue;
            };
            if inode.is_dir() {
                if let (FORMAT_LOCAL, Some(uuid)) = (inode.format, uuid_at(raw, INODE_UUID_AT)) {
                    let names = dir::short_form(&self.volume.sb, inode.data_fork());
                    self.add_names(uuid, names);
                }
            } else if inode.is_free() || inode.is_regular() {
                self.places.push(at);
            }
        }
        for (at, block) in window.blocks(block_size) {
            let from = usize::try_from(at - window.offset)?;
            let whole = window.data.get(from..from.saturating_add(dir_block));
            let volume_byte = at.saturating_sub(self.volume.ctx.offset);
            let found = block_names(&self.volume.sb, whole.unwrap_or(block), volume_byte);
            if let Some((uuid, names)) = found {
                self.add_names(uuid, names);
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
        Ok(self.file(at)?.into_iter().collect())
    }
}
