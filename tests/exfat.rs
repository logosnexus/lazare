//! `exFAT` support: detection, free space, deleted entry-set recovery and backup
//! boot sectors.
//!
//! The volumes are built in memory by a small writer that follows the exFAT
//! specification. `export_fixture_for_fsck_exfat` writes one to disk so that
//! exfatprogs' `fsck.exfat` can vouch for the writer independently:
//! `LAZARE_EXFAT_FIXTURE_DIR=/some/dir cargo test --test exfat -- --ignored`.

mod common;

use common::{jpeg_with_cluster_split, pdf_with_cluster_split, png_with_cluster_split, MemSource};
use lazare::fs::{self, exfat, FsKind, MetadataReads, VolumeCtx, DEFAULT_METADATA_LIMITS};
use proptest::prelude::*;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs as stdfs;
use std::path::Path;
use std::process::Command;

const BPS: usize = 512;
const SPC: usize = 8;
const CLUSTER: usize = BPS * SPC;
const FAT_OFFSET: usize = 128;
const HEAP_OFFSET: usize = 256;
const CLUSTERS: usize = 1024;
const TOTAL_SECTORS: usize = HEAP_OFFSET + CLUSTERS * SPC;

fn u8_of(n: usize) -> u8 {
    u8::try_from(n).expect("fits in u8")
}

fn u32_of(n: usize) -> u32 {
    u32::try_from(n).expect("fits in u32")
}

fn idx(n: u64) -> usize {
    usize::try_from(n).expect("fits in usize")
}

fn rotr32(value: u32) -> u32 {
    value.rotate_right(1)
}

/// Where a file ended up.
#[derive(Clone)]
struct Placed {
    clusters: Vec<u32>,
    set_at: (usize, usize), // (directory index, byte offset of the primary entry)
    set_len: usize,
}

#[derive(Clone, Copy)]
struct FileSpec<'a> {
    name: &'a str,
    contiguous: bool,
    valid_len: Option<u64>,
    dir: usize,
}

impl<'a> FileSpec<'a> {
    fn new(name: &'a str) -> Self {
        Self {
            name,
            contiguous: true,
            valid_len: None,
            dir: 0,
        }
    }
}

struct Writer {
    bitmap: Vec<u8>,
    fat: Vec<u32>,
    dirs: Vec<(u32, Vec<u8>)>, // (cluster, entries); index 0 is the root
    data: Vec<(u32, Vec<u8>)>, // (first cluster, bytes) written contiguously
    next: u32,
    label: String,
}

fn upcase_table() -> Vec<u8> {
    // Identity except a-z, in the compressed form (0xFFFF + run length).
    let mut units: Vec<u16> = vec![0xFFFF, 0x0061];
    units.extend((b'A'..=b'Z').map(u16::from));
    units.extend([0xFFFF, u16::try_from(65536u32 - 123).expect("fits")]);
    units.iter().flat_map(|u| u.to_le_bytes()).collect()
}

fn table_checksum(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0u32, |sum, b| rotr32(sum).wrapping_add(u32::from(*b)))
}

fn name_hash(name: &str) -> u16 {
    let upper: Vec<u16> = name
        .encode_utf16()
        .map(|u| {
            if (u16::from(b'a')..=u16::from(b'z')).contains(&u) {
                u - 32
            } else {
                u
            }
        })
        .collect();
    let mut hash = 0u16;
    for byte in upper.iter().flat_map(|u| u.to_le_bytes()) {
        hash = hash.rotate_right(1).wrapping_add(u16::from(byte));
    }
    hash
}

fn set_checksum(set: &[u8]) -> u16 {
    let mut sum = 0u16;
    for (index, byte) in set.iter().enumerate() {
        if index == 2 || index == 3 {
            continue;
        }
        sum = sum.rotate_right(1).wrapping_add(u16::from(*byte));
    }
    sum
}

fn timestamp() -> u32 {
    let date = ((2024u32 - 1980) << 9) | (6 << 5) | 15;
    let time = (12u32 << 11) | (30 << 5) | 5;
    (date << 16) | time
}

impl Writer {
    fn new(label: &str) -> Self {
        let mut writer = Self {
            bitmap: vec![0u8; CLUSTERS.div_ceil(8)],
            fat: vec![0u32; CLUSTERS + 2],
            dirs: Vec::new(),
            data: Vec::new(),
            next: 2,
            label: label.to_string(),
        };
        // The three system objects, laid out the way mkfs.exfat does.
        let bitmap = writer.alloc(1);
        let upcase = writer.alloc(1);
        let root = writer.alloc(1);
        assert_eq!((bitmap, upcase, root), (2, 3, 4));
        for cluster in [bitmap, upcase, root] {
            writer.fat[cluster as usize] = 0xFFFF_FFFF;
        }
        writer.dirs.push((root, Vec::new()));
        writer
    }

    fn mark(&mut self, cluster: u32, used: bool) {
        let index = (cluster - 2) as usize;
        let byte = self.bitmap.get_mut(index / 8).expect("cluster in range");
        if used {
            *byte |= 1 << (index % 8);
        } else {
            *byte &= !(1 << (index % 8));
        }
    }

    fn alloc(&mut self, count: usize) -> u32 {
        let first = self.next;
        for offset in 0..u32_of(count) {
            self.mark(first + offset, true);
        }
        self.next += u32_of(count);
        assert!((self.next as usize) <= CLUSTERS + 2, "volume is full");
        first
    }

    /// Allocate `count` clusters that are not adjacent: one foreign cluster
    /// sits between every pair.
    fn alloc_fragmented(&mut self, count: usize) -> Vec<u32> {
        let mut out = Vec::new();
        for _ in 0..count {
            out.push(self.alloc(1));
            self.alloc(1); // somebody else's cluster
        }
        out
    }

    fn entry_set(&self, spec: &FileSpec<'_>, attrs: u16, first: u32, data_len: u64) -> Vec<u8> {
        let units: Vec<u16> = spec.name.encode_utf16().collect();
        let name_entries = units.len().div_ceil(15);
        let mut set = vec![0u8; (2 + name_entries) * 32];
        set[0] = 0x85;
        set[1] = u8_of(1 + name_entries);
        set[4..6].copy_from_slice(&attrs.to_le_bytes());
        for at in [8usize, 12, 16] {
            set[at..at + 4].copy_from_slice(&timestamp().to_le_bytes());
        }
        set[32] = 0xC0;
        set[33] = 0x01 | if spec.contiguous { 0x02 } else { 0 };
        set[35] = u8_of(units.len());
        set[36..38].copy_from_slice(&name_hash(spec.name).to_le_bytes());
        let valid = spec.valid_len.unwrap_or(data_len);
        set[40..48].copy_from_slice(&valid.to_le_bytes());
        set[52..56].copy_from_slice(&first.to_le_bytes());
        set[56..64].copy_from_slice(&data_len.to_le_bytes());
        for (index, chunk) in units.chunks(15).enumerate() {
            let at = 64 + index * 32;
            set[at] = 0xC1;
            for (unit, value) in chunk.iter().enumerate() {
                set[at + 2 + unit * 2..at + 4 + unit * 2].copy_from_slice(&value.to_le_bytes());
            }
        }
        let checksum = set_checksum(&set);
        set[2..4].copy_from_slice(&checksum.to_le_bytes());
        set
    }

    fn add_file(&mut self, spec: FileSpec<'_>, bytes: &[u8]) -> Placed {
        let count = bytes.len().div_ceil(CLUSTER).max(1);
        let clusters: Vec<u32> = if spec.contiguous {
            let first = self.alloc(count);
            (first..first + u32_of(count)).collect()
        } else {
            self.alloc_fragmented(count)
        };
        for (index, cluster) in clusters.iter().enumerate() {
            let from = index * CLUSTER;
            let to = (from + CLUSTER).min(bytes.len());
            self.data.push((*cluster, bytes[from..to].to_vec()));
            if !spec.contiguous {
                self.fat[*cluster as usize] =
                    clusters.get(index + 1).copied().unwrap_or(0xFFFF_FFFF);
            }
        }
        let first = clusters[0];
        let set = self.entry_set(&spec, 0x20, first, bytes.len() as u64);
        let (_, entries) = self.dirs.get_mut(spec.dir).expect("directory exists");
        let at = entries.len();
        entries.extend_from_slice(&set);
        Placed {
            clusters,
            set_at: (spec.dir, at),
            set_len: set.len(),
        }
    }

    /// A one-cluster directory below `parent`; returns its index.
    fn add_dir(&mut self, name: &str, parent: usize) -> usize {
        self.add_dir_placed(name, parent).0
    }

    /// Like [`Self::add_dir`], also returning where its entry set sits so the
    /// directory itself can be deleted later.
    fn add_dir_placed(&mut self, name: &str, parent: usize) -> (usize, Placed) {
        let cluster = self.alloc(1);
        let spec = FileSpec {
            name,
            contiguous: true,
            valid_len: None,
            dir: parent,
        };
        let set = self.entry_set(&spec, 0x10, cluster, CLUSTER as u64);
        let (_, entries) = self.dirs.get_mut(parent).expect("parent exists");
        let at = entries.len();
        entries.extend_from_slice(&set);
        self.dirs.push((cluster, Vec::new()));
        let placed = Placed {
            clusters: vec![cluster],
            set_at: (parent, at),
            set_len: set.len(),
        };
        (self.dirs.len() - 1, placed)
    }

    /// Delete like a driver does: clear the in-use bits, free the clusters.
    fn delete(&mut self, placed: &Placed, recompute_checksum: bool, clear_fat: bool) {
        let (dir, at) = placed.set_at;
        let (_, entries) = self.dirs.get_mut(dir).expect("directory exists");
        let set = &mut entries[at..at + placed.set_len];
        for entry in set.as_chunks_mut::<32>().0.iter_mut() {
            entry[0] &= 0x7F;
        }
        if recompute_checksum {
            let checksum = set_checksum(set);
            set[2..4].copy_from_slice(&checksum.to_le_bytes());
        }
        for cluster in &placed.clusters {
            self.mark(*cluster, false);
            if clear_fat {
                self.fat[*cluster as usize] = 0;
            }
        }
    }

    fn image(&self) -> Vec<u8> {
        let mut image = vec![0u8; TOTAL_SECTORS * BPS];
        let cluster_at = |cluster: u32| (HEAP_OFFSET * BPS) + (cluster as usize - 2) * CLUSTER;
        // Allocation bitmap, up-case table, root directory and the others.
        image[cluster_at(2)..cluster_at(2) + self.bitmap.len()].copy_from_slice(&self.bitmap);
        let upcase = upcase_table();
        image[cluster_at(3)..cluster_at(3) + upcase.len()].copy_from_slice(&upcase);
        for (cluster, entries) in &self.dirs {
            let mut entries = entries.clone();
            if *cluster == 4 {
                let mut root = Vec::new();
                let mut label = [0u8; 32];
                label[0] = 0x83;
                let units: Vec<u16> = self.label.encode_utf16().collect();
                label[1] = u8_of(units.len());
                for (i, u) in units.iter().enumerate() {
                    label[2 + i * 2..4 + i * 2].copy_from_slice(&u.to_le_bytes());
                }
                root.extend_from_slice(&label);
                let mut bitmap = [0u8; 32];
                bitmap[0] = 0x81;
                bitmap[20..24].copy_from_slice(&2u32.to_le_bytes());
                bitmap[24..32].copy_from_slice(&(self.bitmap.len() as u64).to_le_bytes());
                root.extend_from_slice(&bitmap);
                let mut up = [0u8; 32];
                up[0] = 0x82;
                up[4..8].copy_from_slice(&table_checksum(&upcase).to_le_bytes());
                up[20..24].copy_from_slice(&3u32.to_le_bytes());
                up[24..32].copy_from_slice(&(upcase.len() as u64).to_le_bytes());
                root.extend_from_slice(&up);
                root.extend_from_slice(&entries);
                entries = root;
            }
            assert!(entries.len() <= CLUSTER, "directory outgrew its cluster");
            let at = cluster_at(*cluster);
            image[at..at + entries.len()].copy_from_slice(&entries);
        }
        for (cluster, bytes) in &self.data {
            let at = cluster_at(*cluster);
            image[at..at + bytes.len()].copy_from_slice(bytes);
        }
        // FAT: media descriptor entries, then the chains recorded above.
        let fat_at = FAT_OFFSET * BPS;
        for (index, value) in self.fat.iter().enumerate() {
            let value = match index {
                0 => 0xFFFF_FFF8,
                1 => 0xFFFF_FFFF,
                _ => *value,
            };
            image[fat_at + index * 4..fat_at + index * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        // Main boot region (sectors 0-11) and its backup (12-23).
        let mut boot = vec![0u8; BPS];
        boot[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        boot[3..11].copy_from_slice(b"EXFAT   ");
        boot[0x40..0x48].copy_from_slice(&0u64.to_le_bytes());
        boot[0x48..0x50].copy_from_slice(&(TOTAL_SECTORS as u64).to_le_bytes());
        boot[0x50..0x54].copy_from_slice(&u32_of(FAT_OFFSET).to_le_bytes());
        boot[0x54..0x58].copy_from_slice(&u32_of(HEAP_OFFSET - FAT_OFFSET).to_le_bytes());
        boot[0x58..0x5C].copy_from_slice(&u32_of(HEAP_OFFSET).to_le_bytes());
        boot[0x5C..0x60].copy_from_slice(&u32_of(CLUSTERS).to_le_bytes());
        boot[0x60..0x64].copy_from_slice(&4u32.to_le_bytes());
        boot[0x64..0x68].copy_from_slice(&0xC0DE_CAFEu32.to_le_bytes());
        boot[0x68..0x6A].copy_from_slice(&0x0100u16.to_le_bytes());
        boot[0x6C] = 9;
        boot[0x6D] = 3;
        boot[0x6E] = 1;
        boot[0x6F] = 0x80;
        boot[510..512].copy_from_slice(&[0x55, 0xAA]);
        let mut region = vec![0u8; 12 * BPS];
        region[..BPS].copy_from_slice(&boot);
        for sector in 1..=8 {
            region[sector * BPS + 510..sector * BPS + 512].copy_from_slice(&[0x55, 0xAA]);
        }
        let mut checksum = 0u32;
        for (index, byte) in region[..11 * BPS].iter().enumerate() {
            if matches!(index, 106 | 107 | 112) {
                continue;
            }
            checksum = rotr32(checksum).wrapping_add(u32::from(*byte));
        }
        for chunk in region[11 * BPS..].as_chunks_mut::<4>().0.iter_mut() {
            chunk.copy_from_slice(&checksum.to_le_bytes());
        }
        image[..12 * BPS].copy_from_slice(&region);
        image[12 * BPS..24 * BPS].copy_from_slice(&region);
        image
    }
}

fn limits() -> lazare::fs::MetadataLimits {
    DEFAULT_METADATA_LIMITS
}

fn detect(image: &[u8]) -> lazare::fs::FsInfo {
    let source = MemSource::new(image.to_vec());
    fs::probe(&source, 0, image.len() as u64, None, None)
        .expect("probe")
        .expect("exFAT is detected")
}

fn deleted(image: &[u8]) -> Vec<lazare::fs::DeletedEntry> {
    let source = MemSource::new(image.to_vec());
    let info = detect(image);
    let ctx = VolumeCtx {
        source: &source,
        offset: info.offset,
        max_len: info.length,
        partition_index: None,
        partition_type: None,
        reads: MetadataReads::default(),
        fat: None,
    };
    fs::deleted_entries(&ctx, &limits())
        .expect("metadata")
        .entries
}

fn read_back(image: &[u8], entry: &lazare::fs::DeletedEntry) -> Vec<u8> {
    let mut out = Vec::new();
    for piece in &entry.pieces {
        match piece.physical_start {
            Some(start) => out.extend_from_slice(&image[idx(start)..idx(start + piece.length)]),
            None => out.extend(std::iter::repeat_n(0u8, idx(piece.length))),
        }
    }
    out
}

fn sample_files() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    (
        png_with_cluster_split(2 * CLUSTER),
        jpeg_with_cluster_split(CLUSTER + 700),
        pdf_with_cluster_split(CLUSTER),
    )
}

#[test]
fn an_exfat_volume_is_recognised_by_default_detection() {
    let image = Writer::new("CARDVOL").image();
    let source = MemSource::new(image.clone());
    let probed = fs::probe(&source, 0, image.len() as u64, None, None)
        .unwrap()
        .expect("probe recognises the exFAT boot sector");
    assert_eq!(probed.kind, FsKind::ExFat);
    let detected = fs::detect(&source, image.len() as u64, None, None).unwrap();
    assert_eq!(detected.kind, FsKind::ExFat);
}

#[test]
fn detection_reads_geometry_label_and_free_space_from_the_bitmap() {
    let (png, jpeg, _) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("a.png"), &png);
    let b = w.add_file(FileSpec::new("b.jpg"), &jpeg);
    let info = detect(&w.image());
    assert_eq!(info.kind, FsKind::ExFat);
    assert_eq!(info.label.as_deref(), Some("CARDVOL"));
    assert_eq!(info.cluster_size, CLUSTER as u64);
    assert_eq!(info.bytes_per_sector, u32_of(BPS));
    assert_eq!(info.total_clusters, CLUSTERS as u64);
    let used = 3 + a.clusters.len() + b.clusters.len();
    assert_eq!(info.free_clusters, (CLUSTERS - used) as u64);
    // One free run, starting right after the last file's last cluster.
    assert_eq!(info.free_extents.len(), 1);
    let heap = (HEAP_OFFSET * BPS) as u64;
    let start = heap + u64::from(b.clusters.last().unwrap() + 1 - 2) * CLUSTER as u64;
    assert_eq!(info.free_extents[0].offset, start);
    assert_eq!(
        info.free_extents[0].len,
        (CLUSTERS - used) as u64 * CLUSTER as u64
    );
    assert_eq!(info.data_start, heap);
}

#[test]
fn deleted_no_fat_chain_files_are_recovered_byte_exact_with_names_and_times() {
    let (png, jpeg, pdf) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("holiday photo with a long name.png"), &png);
    let b = w.add_file(FileSpec::new("IMG_0001.JPG"), &jpeg);
    let c = w.add_file(FileSpec::new("report.pdf"), &pdf);
    let keep = w.add_file(FileSpec::new("kept.png"), &png);
    w.delete(&a, true, false);
    w.delete(&b, false, false); // checksum left as it was, as drivers do
    w.delete(&c, true, true);
    let _ = keep;
    let image = w.image();
    let entries = deleted(&image);
    assert_eq!(entries.len(), 3, "the live file must not be listed");
    let by_name = |name: &str| {
        entries
            .iter()
            .find(|e| e.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("{name} missing from {entries:?}"))
    };
    for (name, original) in [
        ("holiday photo with a long name.png", &png),
        ("IMG_0001.JPG", &jpeg),
        ("report.pdf", &pdf),
    ] {
        let entry = by_name(name);
        assert_eq!(&read_back(&image, entry), original, "{name}");
        assert_eq!(entry.metadata_source, exfat::METADATA_SOURCE);
        assert_eq!(entry.mtime.as_deref(), Some("2024-06-15T12:30:10Z"));
        assert_eq!(entry.overwritten_clusters, 0);
        assert!(!entry.allocation_unknown);
        assert!(entry.notes.iter().any(|n| n == exfat::NOTE_NO_FAT_CHAIN));
        assert!(!entry.contiguity_assumed(), "NoFatChain proves contiguity");
    }
    // D-827: deleting a file clears the in-use bits and leaves the checksum
    // of the live set, which is no damage.
    let mismatch = |entry: &lazare::fs::DeletedEntry| {
        entry
            .notes
            .iter()
            .any(|n| n == "entry_set_checksum_mismatch")
    };
    assert!(entries.iter().all(|entry| !mismatch(entry)), "{entries:?}");
    let (dir, at) = b.set_at;
    w.dirs[dir].1[at + 4 + 8] ^= 1; // one bit of the modified time
    let entries = deleted(&w.image());
    let damaged: Vec<_> = entries.iter().filter(|entry| mismatch(entry)).collect();
    assert_eq!(damaged.len(), 1);
    assert_eq!(damaged[0].name.as_deref(), Some("IMG_0001.JPG"));
}

/// D-827: exFAT drivers free the clusters of a split file in the allocation
/// bitmap and leave its FAT chain alone.
#[test]
fn d827_a_deleted_file_is_read_through_its_own_fat_chain() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let spec = FileSpec {
        contiguous: false,
        ..FileSpec::new("split.png")
    };
    let placed = w.add_file(spec, &png);
    w.delete(&placed, false, false);
    let image = w.image();
    let entries = deleted(&image);
    let entry = entries.first().expect("entry");
    assert_eq!(read_back(&image, entry), png);
    assert_eq!(entry.pieces.len(), placed.clusters.len());
    assert_eq!(entry.notes, [exfat::NOTE_CHAIN_KEPT]);
    assert!(!entry.contiguity_assumed());
    assert_eq!(entry.overwritten_clusters, 0);

    // A cluster that was given to a new file since then is counted.
    w.mark(placed.clusters[1], true);
    let entries = deleted(&w.image());
    let entry = entries.first().expect("entry");
    assert_eq!(entry.overwritten_clusters, 1);
    assert!(entry.notes.iter().any(|n| n == exfat::NOTE_CHAIN_KEPT));
}

/// A later file that has a chain of its own writes over the entries of the
/// clusters it takes. The old chain then leads elsewhere, and is not followed.
#[test]
fn d827_a_chain_that_does_not_fit_the_file_is_not_followed() {
    let (png, ..) = sample_files();
    type Damage = dyn Fn(&mut Writer, &[u32]);
    let build = |damage: &Damage| {
        let mut w = Writer::new("CARDVOL");
        let spec = FileSpec {
            contiguous: false,
            ..FileSpec::new("split.png")
        };
        let placed = w.add_file(spec, &png);
        assert!(placed.clusters.len() >= 3);
        w.delete(&placed, false, false);
        damage(&mut w, &placed.clusters);
        deleted(&w.image()).first().expect("entry").clone()
    };
    let cases: [(&str, &Damage); 5] = [
        ("ends early", &|w, c| w.fat[c[1] as usize] = 0xFFFF_FFFF),
        ("loops", &|w, c| w.fat[c[1] as usize] = c[0]),
        ("leaves the volume", &|w, c| {
            w.fat[c[1] as usize] = u32_of(CLUSTERS + 2)
        }),
        ("goes on", &|w, c| {
            let last = *c.last().unwrap();
            w.fat[last as usize] = last + 1;
        }),
        ("was cleared", &|w, c| w.fat[c[0] as usize] = 0),
    ];
    for (what, damage) in cases {
        let entry = build(damage);
        assert!(entry.contiguity_assumed(), "{what}: {entry:?}");
        assert_eq!(entry.pieces.len(), 1, "{what}");
        assert!(
            entry.notes.iter().any(|n| n == exfat::NOTE_CHAIN_ASSUMED),
            "{what}"
        );
    }
}

/// The files of a deleted directory whose clusters are not adjacent.
#[test]
fn d827_a_deleted_directory_is_read_through_its_chain() {
    let (png, jpeg, _) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let (dir, set) = w.add_dir_placed("DCIM", 0);
    let a = w.add_file(
        FileSpec {
            dir,
            ..FileSpec::new("a.png")
        },
        &png,
    );
    // The directory's second cluster lies behind the first file. Unused
    // entries fill the first one, so the walk goes on into the second.
    let second = w.alloc(1);
    w.dirs.push((second, Vec::new()));
    let tail = w.dirs.len() - 1;
    let b = w.add_file(
        FileSpec {
            dir: tail,
            ..FileSpec::new("b.jpg")
        },
        &jpeg,
    );
    let first = set.clusters[0];
    w.fat[first as usize] = second;
    w.fat[second as usize] = 0xFFFF_FFFF;
    w.delete(&a, false, false);
    w.delete(&b, false, false);
    let mut unused = [0u8; 32];
    unused[0] = 0x41;
    while w.dirs[dir].1.len() < CLUSTER {
        w.dirs[dir].1.extend_from_slice(&unused);
    }
    // Two clusters long, with a chain.
    let (parent, at) = set.set_at;
    let entries = &mut w.dirs[parent].1[at..at + set.set_len];
    entries[33] &= !0x02;
    for field in [40usize, 56] {
        entries[field..field + 8].copy_from_slice(&(2 * CLUSTER as u64).to_le_bytes());
    }
    let checksum = set_checksum(entries);
    entries[2..4].copy_from_slice(&checksum.to_le_bytes());
    w.delete(&set, false, false);
    let names: BTreeSet<_> = deleted(&w.image())
        .iter()
        .filter_map(|e| e.name.clone())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["a.png".to_string(), "b.jpg".to_string()])
    );
}

/// Without its chain, a split file is looked for around the clusters in use.
#[test]
fn d827_without_a_chain_a_split_file_goes_around_the_clusters_in_use() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let spec = FileSpec {
        contiguous: false,
        ..FileSpec::new("split.png")
    };
    let placed = w.add_file(spec, &png);
    w.delete(&placed, false, true);
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("card.img");
    stdfs::write(&image, w.image()).unwrap();
    let (report, stderr) = scan_report(&image, dir.path(), &["--recover", "metadata"]);
    let hash = lazare::util::sha256_hex(&png);
    let row = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sha256"] == hash)
        .unwrap_or_else(|| panic!("{report}\n{stderr}"));
    assert_eq!(row["original_name"], "split.png");
    assert_eq!(row["validity"], "structural");
    let notes = row["metadata_notes"].as_array().unwrap();
    assert!(notes.iter().any(|n| n == "layout_skips_allocated_clusters"));
    assert!(!notes.iter().any(|n| n == exfat::NOTE_CHAIN_ASSUMED));
}

#[test]
fn a_deleted_file_with_a_fat_chain_is_recovered_as_an_assumption_not_a_fact() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let spec = FileSpec {
        contiguous: false,
        ..FileSpec::new("fragmented.png")
    };
    let placed = w.add_file(spec, &png);
    assert!(placed.clusters.len() >= 3);
    w.delete(&placed, true, true);
    let image = w.image();
    let entries = deleted(&image);
    // The head cluster still carries a PNG signature, so the entry is listed,
    // but its tail is the neighbouring foreign cluster: not the original.
    let entry = entries.first().expect("the head matches a signature");
    assert!(entry.notes.iter().any(|n| n == exfat::NOTE_CHAIN_ASSUMED));
    assert!(entry.contiguity_assumed());
    assert_ne!(read_back(&image, entry), png);
}

#[test]
fn reallocated_clusters_are_counted_against_a_deleted_file() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let placed = w.add_file(FileSpec::new("victim.png"), &png);
    w.delete(&placed, true, false);
    // A newer file claims the second cluster of the deleted run.
    w.mark(placed.clusters[1], true);
    let entries = deleted(&w.image());
    let entry = entries.first().expect("entry");
    assert_eq!(entry.overwritten_clusters, 1);
    assert!(entry.notes.iter().any(|n| n == "bitmap_cluster_allocated"));
}

#[test]
fn files_deleted_inside_live_and_deleted_directories_are_found() {
    let (png, jpeg, _) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let dcim = w.add_dir("DCIM", 0);
    let (inner, inner_set) = w.add_dir_placed("100CANON", dcim);
    let a = w.add_file(
        FileSpec {
            dir: dcim,
            ..FileSpec::new("a.png")
        },
        &png,
    );
    let b = w.add_file(
        FileSpec {
            dir: inner,
            ..FileSpec::new("b.jpg")
        },
        &jpeg,
    );
    w.delete(&a, true, false);
    w.delete(&b, true, false);
    // The directory holding `b.jpg` is deleted as well (its entries linger in
    // its freed cluster): the walk must follow the deleted directory.
    w.delete(&inner_set, true, false);
    let entries = deleted(&w.image());
    let names: BTreeSet<_> = entries.iter().filter_map(|e| e.name.clone()).collect();
    assert_eq!(
        names,
        BTreeSet::from(["a.png".to_string(), "b.jpg".to_string()])
    );
}

#[test]
fn a_valid_data_length_shorter_than_the_length_reads_as_zeros() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let valid = (png.len() - 100) as u64;
    let placed = w.add_file(
        FileSpec {
            valid_len: Some(valid),
            ..FileSpec::new("short.png")
        },
        &png,
    );
    w.delete(&placed, true, false);
    let image = w.image();
    let entries = deleted(&image);
    let entry = entries.first().expect("entry");
    assert!(entry.notes.iter().any(|n| n == "uninitialized_tail"));
    let bytes = read_back(&image, entry);
    assert_eq!(bytes.len(), png.len());
    assert_eq!(&bytes[..idx(valid)], &png[..idx(valid)]);
    assert!(bytes[idx(valid)..].iter().all(|b| *b == 0));
}

fn lazare(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(args)
        .output()
        .unwrap()
}

fn scan_report(image: &Path, dir: &Path, extra: &[&str]) -> (Value, String) {
    let report = dir.join("report.json");
    let out_dir = dir.join("out");
    let mut args = vec![
        "scan",
        image.to_str().unwrap(),
        "-o",
        out_dir.to_str().unwrap(),
        "--min-size",
        "1",
        "--quiet",
        "--json-report",
        report.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    let out = lazare(&args);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (
        serde_json::from_slice(&stdfs::read(&report).unwrap_or_else(|e| {
            panic!("no report ({e}); status {:?}; stderr {stderr}", out.status)
        }))
        .unwrap(),
        stderr,
    )
}

#[test]
fn the_cli_scans_an_exfat_volume_by_default_and_no_fs_opts_out() {
    let (png, jpeg, _) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("trip.png"), &png);
    let b = w.add_file(FileSpec::new("IMG_1.JPG"), &jpeg);
    w.delete(&a, true, false);
    w.delete(&b, true, false);
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("card.img");
    stdfs::write(&image, w.image()).unwrap();

    // `--no-fs` is the escape hatch: nothing is read as a volume and the
    // whole image is scanned raw, as for a format lazare does not understand.
    let (raw, _) = scan_report(&image, &dir.path().join("raw"), &["--no-fs"]);
    assert!(raw["volumes"].as_array().unwrap().is_empty());
    assert_eq!(raw["mode"], "raw");

    let (report, stderr) = scan_report(
        &image,
        &dir.path().join("ext"),
        &["--recover=metadata", "--types", "png,jpeg"],
    );
    assert_eq!(report["filesystem"]["kind"], "exfat", "{stderr}");
    assert_eq!(report["mode"], "unallocated");
    let files = report["files"].as_array().unwrap();
    for (name, original) in [("trip.png", &png), ("IMG_1.JPG", &jpeg)] {
        let row = files
            .iter()
            .find(|f| f["original_name"] == name)
            .unwrap_or_else(|| panic!("{name} not in {files:?}"));
        assert_eq!(
            row["sha256"],
            lazare::util::sha256_hex(original),
            "{name} is not byte-exact"
        );
        assert_eq!(row["mtime"], "2024-06-15T12:30:10Z");
        assert_eq!(row["contiguous_assumed"], Value::Null);
    }
}

#[test]
fn a_wiped_primary_boot_sector_is_replaced_by_the_backup() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("trip.png"), &png);
    w.delete(&a, true, false);
    let mut image = w.image();
    image[..BPS].fill(0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wiped.img");
    stdfs::write(&path, &image).unwrap();

    // `probe` reads the primary sector only and finds nothing ...
    let source = MemSource::new(image.clone());
    assert!(fs::probe(&source, 0, image.len() as u64, None, None)
        .unwrap()
        .is_none());
    // ... detection then tries the backup at sector 12, and says so.
    let (report, _) = scan_report(&path, dir.path(), &["--recover=metadata"]);
    assert_eq!(report["filesystem"]["kind"], "exfat");
    assert_eq!(
        report["filesystem"]["details"]["boot_sector"],
        format!("backup at byte {}", 12 * BPS)
    );
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "FS_BOOT_BACKUP_USED"));
    let row = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["original_name"] == "trip.png")
        .expect("the metadata pass reads through the backup boot sector too");
    assert_eq!(row["sha256"], lazare::util::sha256_hex(&png));
}

/// D-135 (review bug 6): sector 0 overwritten with non-zero bytes (here a
/// boot-loader MBR whose bytes-per-sector field reads 190) is declined by
/// detection, which uses the backup.  The metadata pass used to trust the
/// same sector because its BPB field was non-zero, and failed.
#[test]
fn a_primary_boot_sector_overwritten_by_an_mbr_is_replaced_by_the_backup_in_both_passes() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("trip.png"), &png);
    w.delete(&a, true, false);
    let mut image = w.image();
    let mut mbr = [0u8; BPS];
    for (i, byte) in mbr.iter_mut().enumerate().take(0x1BE) {
        *byte = u8::try_from((i * 7 + 0x33) % 251).unwrap() | 1;
    }
    mbr[0x0B..0x0D].copy_from_slice(&190u16.to_le_bytes());
    mbr[510..512].copy_from_slice(&[0x55, 0xAA]);
    image[..BPS].copy_from_slice(&mbr);

    let source = MemSource::new(image.clone());
    let len = image.len() as u64;
    assert!(fs::probe(&source, 0, len, None, None).unwrap().is_none());
    let set = fs::detect_all(&source, len).unwrap();
    let info = set
        .volumes
        .first()
        .expect("found through the backup")
        .clone();
    assert_eq!(info.kind, FsKind::ExFat);
    let ctx = VolumeCtx {
        source: &source,
        offset: info.offset,
        max_len: info.length,
        partition_index: None,
        partition_type: None,
        reads: MetadataReads::default(),
        fat: None,
    };
    for found in [
        fs::deleted_entries(&ctx, &limits()).expect("public entry point"),
        fs::deleted_entries_for(&ctx, &info, &limits()).expect("with the detection result"),
    ] {
        assert!(
            found
                .entries
                .iter()
                .any(|e| e.name.as_deref() == Some("trip.png")),
            "{:?}",
            found.entries
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mbr-over-boot.img");
    stdfs::write(&path, &image).unwrap();
    let (report, _) = scan_report(&path, dir.path(), &["--recover=metadata"]);
    let row = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["original_name"] == "trip.png")
        .unwrap_or_else(|| panic!("the metadata pass failed: {}", report["warnings"]));
    assert_eq!(row["sha256"], lazare::util::sha256_hex(&png));
}

#[test]
fn a_volume_whose_both_boot_sectors_are_gone_stays_unsupported() {
    let mut image = Writer::new("CARDVOL").image();
    image[..24 * BPS].fill(0);
    let source = MemSource::new(image.clone());
    let found = fs::probe(&source, 0, image.len() as u64, None, None).unwrap();
    assert!(found.is_none());
    assert!(fs::detect(&source, image.len() as u64, None, None).is_err());
}

#[test]
fn hostile_boot_geometry_is_rejected_not_trusted() {
    let base = Writer::new("CARDVOL").image();
    let mutations: &[(usize, &[u8])] = &[
        (0x5C, &0u32.to_le_bytes()),           // zero clusters
        (0x5C, &0xFFFF_FFFFu32.to_le_bytes()), // too many clusters
        (0x60, &1u32.to_le_bytes()),           // root before the heap
        (0x60, &0x00FF_FFFFu32.to_le_bytes()), // root beyond the heap
        (0x6C, &[3u8]),                        // sector size 8 B
        (0x6C, &[13u8]),                       // sector size 8 KiB
        (0x6D, &[40u8]),                       // cluster shift overflow
        (0x50, &[0u8; 4]),                     // FAT before the minimum
        (0x58, &[1u8, 0, 0, 0]),               // heap overlapping the FAT
        (0x48, &[1u8, 0, 0, 0, 0, 0, 0, 0]),   // volume shorter than the heap
    ];
    for (at, bytes) in mutations {
        let mut image = base.clone();
        image[*at..*at + bytes.len()].copy_from_slice(bytes);
        image[12 * BPS..13 * BPS].fill(0); // no backup to rescue it
        let source = MemSource::new(image.clone());
        let result = fs::probe(&source, 0, image.len() as u64, None, None);
        assert!(
            result.is_err() || result.unwrap().is_none(),
            "mutation at {at:#x} {bytes:?} was accepted"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Random single-byte damage anywhere in the metadata must never panic,
    /// and anything recovered must stay inside the image.
    #[test]
    fn corrupted_exfat_metadata_never_panics_and_stays_in_bounds(
        at in 0usize..(HEAP_OFFSET + 8) * BPS,
        value in any::<u8>(),
        extra in proptest::collection::vec((0usize..TOTAL_SECTORS * BPS, any::<u8>()), 0..6),
    ) {
        let (png, jpeg, _) = sample_files();
        let mut w = Writer::new("FUZZ");
        let a = w.add_file(FileSpec::new("a.png"), &png);
        let b = w.add_file(FileSpec::new("b.jpg"), &jpeg);
        w.delete(&a, true, false);
        w.delete(&b, false, true);
        let mut image = w.image();
        image[at] = value;
        for (index, byte) in extra {
            image[index] = byte;
        }
        let source = MemSource::new(image.clone());
        let len = image.len() as u64;
        if let Ok(Some(info)) = fs::probe(&source, 0, len, None, None) {
            prop_assert!(info.free_extents.iter().all(|e| e.offset + e.len <= len));
            let ctx = VolumeCtx {
                source: &source,
                offset: 0,
                max_len: info.length,
                partition_index: None,
                partition_type: None,
                reads: MetadataReads::default(),
                fat: None,
            };
            if let Ok(found) = fs::deleted_entries(&ctx, &limits()) {
                for entry in found.entries {
                    for piece in entry.pieces {
                        if let Some(start) = piece.physical_start {
                            prop_assert!(start + piece.length <= len);
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "writes a fixture for exfatprogs' fsck.exfat; set LAZARE_EXFAT_FIXTURE_DIR"]
fn export_fixture_for_fsck_exfat() {
    let Ok(dir) = std::env::var("LAZARE_EXFAT_FIXTURE_DIR") else {
        panic!("set LAZARE_EXFAT_FIXTURE_DIR to a writable directory");
    };
    let (png, jpeg, pdf) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let dcim = w.add_dir("DCIM", 0);
    w.add_file(FileSpec::new("holiday photo with a long name.png"), &png);
    w.add_file(
        FileSpec {
            dir: dcim,
            ..FileSpec::new("IMG_0001.JPG")
        },
        &jpeg,
    );
    w.add_file(
        FileSpec {
            contiguous: false,
            ..FileSpec::new("fragmented.pdf")
        },
        &pdf,
    );
    stdfs::write(Path::new(&dir).join("live.img"), w.image()).unwrap();

    // The same kind of volume after two files were deleted, for the media
    // comparison and for `fsck.exfat` to accept the deleted entry sets too.
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("trip.png"), &png);
    let b = w.add_file(FileSpec::new("IMG_1.JPG"), &jpeg);
    w.add_file(FileSpec::new("keep.txt"), b"this file stays allocated");
    w.delete(&a, true, false);
    w.delete(&b, true, false);
    stdfs::write(Path::new(&dir).join("deleted.img"), w.image()).unwrap();
}

/// D-128, against the bar D-78 set for promoting a filesystem: `regions[]` is
/// sorted, disjoint and covers the whole image, and the rows marked scanned add
/// up to `bytes_scanned`.
#[test]
fn regions_tile_an_exfat_image_in_every_mode() {
    let (png, jpeg, _) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("trip.png"), &png);
    let b = w.add_file(FileSpec::new("IMG_1.JPG"), &jpeg);
    w.add_file(FileSpec::new("keep.txt"), b"this file stays allocated");
    w.delete(&a, true, false);
    w.delete(&b, true, false);
    let bytes = w.image();
    let info = detect(&bytes);
    let entries = deleted(&bytes);
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("card.img");
    stdfs::write(&image, &bytes).unwrap();
    let modes: [&[&str]; 4] = [
        &[],
        &["--mode", "allocated"],
        &["--mode", "raw"],
        &["--recover=metadata"],
    ];
    for (n, mode) in modes.iter().enumerate() {
        let mut extra = vec!["--types", "png,jpeg"];
        extra.extend_from_slice(mode);
        let (report, stderr) = scan_report(&image, &dir.path().join(format!("run{n}")), &extra);
        assert_eq!(report["filesystem"]["kind"], "exfat", "{mode:?}: {stderr}");
        let regions = report["regions"].as_array().unwrap();
        let mut end = 0u64;
        for (i, region) in regions.iter().enumerate() {
            let offset = region["offset"].as_u64().unwrap();
            let len = region["len"].as_u64().unwrap();
            assert!(len > 0, "{mode:?}: region {i} is empty");
            assert_eq!(offset, end, "{mode:?}: region {i} starts at {offset}");
            end = offset + len;
        }
        assert_eq!(
            end,
            bytes.len() as u64,
            "{mode:?}: regions do not cover the image"
        );
        let scanned: u64 = regions
            .iter()
            .filter(|r| r["scanned"].as_bool().unwrap())
            .map(|r| r["len"].as_u64().unwrap())
            .sum();
        assert_eq!(
            report["bytes_scanned"].as_u64().unwrap(),
            scanned,
            "{mode:?}"
        );
        if matches!(n, 0 | 3) {
            // unallocated modes: every byte of a deleted file is in a scanned
            // row and no scanned row starts in the metadata area
            let rows: Vec<(u64, u64)> = regions
                .iter()
                .filter(|r| r["scanned"].as_bool().unwrap())
                .map(|r| (r["offset"].as_u64().unwrap(), r["len"].as_u64().unwrap()))
                .collect();
            assert!(rows.iter().all(|&(offset, _)| offset >= info.data_start));
            assert_eq!(entries.len(), 2, "{mode:?}");
            for entry in &entries {
                for piece in &entry.pieces {
                    let start = piece.physical_start.unwrap();
                    assert!(
                        rows.iter()
                            .any(|&(o, l)| o <= start && start + piece.length <= o + l),
                        "{mode:?}: a deleted file's bytes are outside the scanned rows"
                    );
                }
            }
        }
    }
}

#[test]
fn d154_deleted_office_and_zip_files_are_recovered_from_exfat_entries() {
    let docx = std::fs::read("tests/fixtures/d137_pydocx.docx").unwrap();
    let zip = std::fs::read("tests/fixtures/d142_deflate.zip").unwrap();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("letter.docx"), &docx);
    let b = w.add_file(FileSpec::new("photos.zip"), &zip);
    w.delete(&a, true, false);
    w.delete(&b, true, false);
    let image = w.image();
    let entries = deleted(&image);
    for (name, original) in [("letter.docx", &docx), ("photos.zip", &zip)] {
        let entry = entries
            .iter()
            .find(|e| e.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("{name} missing from {entries:?}"));
        assert_eq!(&read_back(&image, entry), original, "{name}");
    }
}

/// D-492: an allocation bitmap that marks its own cluster and the root
/// directory free (here: zeroed) is no map; it is refused instead of
/// reporting the whole heap free. D-600: the volume itself is kept, with no
/// cluster counted as free and allocation unknown.
#[test]
fn d600_zeroed_exfat_bitmap_keeps_the_volume_with_allocation_unknown() {
    let (png, _, _) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("a.png"), &png);
    w.delete(&a, true, false);
    let mut image = w.image();
    let at = HEAP_OFFSET * BPS;
    image[at..at + CLUSTERS.div_ceil(8)].fill(0);
    let source = MemSource::new(image.clone());
    let info = fs::probe(&source, 0, image.len() as u64, None, None)
        .unwrap()
        .expect("D-600: the volume is kept");
    assert_eq!(info.kind, FsKind::ExFat);
    assert!(info.allocation_unknown(), "{:?}", info.details);
    assert!(info.free_extents.is_empty());
    assert_eq!(info.free_clusters, 0);
    assert!(
        info.details["warning"].contains("cannot be trusted"),
        "{:?}",
        info.details
    );
    // The metadata pass treats the same map as unknown, not as all free.
    let ctx = VolumeCtx {
        source: &source,
        offset: 0,
        max_len: image.len() as u64,
        partition_index: None,
        partition_type: None,
        reads: MetadataReads::default(),
        fat: None,
    };
    let entries = fs::deleted_entries(&ctx, &limits()).unwrap().entries;
    assert!(!entries.is_empty());
    assert!(entries.iter().all(|e| e.allocation_unknown), "{entries:?}");

    // D-600: a scan names the volume and, in unallocated mode, reads none of
    // it instead of failing or reading it as free.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("zeroed-bitmap.img");
    stdfs::write(&path, &image).unwrap();
    let (report, stderr) = scan_report(&path, dir.path(), &["--mode", "unallocated"]);
    assert_eq!(report["filesystem"]["kind"], "exfat", "{stderr}");
    assert_eq!(report["filesystem"]["details"]["allocation"], "unknown");
    assert!(report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "VOLUME_ALLOCATION_UNKNOWN"));
    assert!(report["files"].as_array().unwrap().is_empty());
}

/// Byte offset of `cluster` in an image built by [`Writer::image`].
fn heap_at(cluster: usize) -> usize {
    HEAP_OFFSET * BPS + (cluster - 2) * CLUSTER
}

/// Where the allocation bitmap's directory entry (the second root entry,
/// after the label) keeps its data length.
fn bitmap_len_at() -> usize {
    heap_at(4) + 32 + 24
}

/// D-701 (review 2026-12-23, P4): an allocation bitmap whose recorded length
/// is too short for the volume's clusters made `parse` fail, so the volume
/// was dropped, while the documentation (and NTFS, for a short `$Bitmap`)
/// keep the volume with allocation unknown. It is now kept, with no cluster
/// counted as free, and its deleted files are still recovered with an
/// unknown allocation state.
#[test]
fn d701_too_short_exfat_bitmap_keeps_the_volume_with_allocation_unknown() {
    let (png, _, _) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let a = w.add_file(FileSpec::new("a.png"), &png);
    w.delete(&a, true, false);
    let mut image = w.image();
    let short = (CLUSTERS.div_ceil(8) - 1) as u64;
    image[bitmap_len_at()..bitmap_len_at() + 8].copy_from_slice(&short.to_le_bytes());
    let source = MemSource::new(image.clone());
    let info = fs::probe(&source, 0, image.len() as u64, None, None)
        .unwrap()
        .expect("D-701: the volume is kept");
    assert_eq!(info.kind, FsKind::ExFat);
    assert!(info.allocation_unknown(), "{:?}", info.details);
    assert!(info.free_extents.is_empty());
    assert_eq!(info.free_clusters, 0);
    assert!(
        info.details["warning"].contains("too short"),
        "{:?}",
        info.details
    );
    let ctx = VolumeCtx {
        source: &source,
        offset: 0,
        max_len: image.len() as u64,
        partition_index: None,
        partition_type: None,
        reads: MetadataReads::default(),
        fat: None,
    };
    let entries = fs::deleted_entries(&ctx, &limits()).unwrap().entries;
    assert!(!entries.is_empty());
    assert!(entries.iter().all(|e| e.allocation_unknown), "{entries:?}");
}

/// D-702 (review 2026-12-23, P9): the allocation bitmap and the directories
/// are read a run of clusters at a time into one buffer, and `--max-memory`
/// was checked per read only, so a fragmented bitmap or root (up to 128 and
/// 64 MiB) could grow past it. The buffer as a whole is now checked: a root
/// directory or a bitmap of three 4 KiB clusters in three runs fits no
/// 6000-byte read limit, although each run does.
#[test]
fn d702_exfat_bitmap_and_root_runs_are_charged_together_against_max_memory() {
    let fat = |cluster: usize| FAT_OFFSET * BPS + cluster * 4;
    // The root's chain, or the bitmap's: three separate runs.
    let root = {
        let mut image = Writer::new("CARDVOL").image();
        for (cluster, next) in [(4usize, 6u32), (6, 8), (8, 0xFFFF_FFFF)] {
            image[fat(cluster)..fat(cluster) + 4].copy_from_slice(&next.to_le_bytes());
        }
        image
    };
    let bitmap = {
        let mut image = Writer::new("CARDVOL").image();
        let len = (3 * CLUSTER) as u64;
        image[bitmap_len_at()..bitmap_len_at() + 8].copy_from_slice(&len.to_le_bytes());
        for (cluster, next) in [(2usize, 6u32), (6, 8), (8, 0xFFFF_FFFF)] {
            image[fat(cluster)..fat(cluster) + 4].copy_from_slice(&next.to_le_bytes());
        }
        image
    };
    for image in [root, bitmap] {
        let source = MemSource::new(image.clone());
        let parse = |max_read_bytes: u64| {
            let ctx = VolumeCtx {
                source: &source,
                offset: 0,
                max_len: image.len() as u64,
                partition_index: None,
                partition_type: None,
                reads: MetadataReads {
                    max_read_bytes,
                    ..MetadataReads::default()
                },
                fat: None,
            };
            exfat::parse(&ctx, &image[..512])
        };
        let free = parse(0).expect("no limit").free_clusters;
        assert!(free > 0);
        assert_eq!(parse(4 * CLUSTER as u64).unwrap().free_clusters, free);
        let err = parse(6000).expect_err("the three runs do not fit together");
        assert!(format!("{err:#}").contains("--max-memory"), "{err:#}");
    }
}

// ---------------------------------------------------------------------------
// D-828: directories in free space.
// ---------------------------------------------------------------------------

/// The image of `w` after a quick format: a new bitmap and a new, empty root
/// directory, everything else as it was.
fn reformatted(w: &Writer) -> Vec<u8> {
    let mut image = w.image();
    let new = Writer::new("FORMATTED").image();
    let system = heap_at(2)..heap_at(5);
    image[system.clone()].copy_from_slice(&new[system]);
    image
}

#[test]
fn d828_files_from_before_a_format_come_back_from_their_old_directories() {
    let (png, jpeg, pdf) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let dir = w.add_dir("DCIM", 0);
    let in_dir = |name: &'static str, contiguous: bool| FileSpec {
        dir,
        contiguous,
        ..FileSpec::new(name)
    };
    // Live, live and split, deleted before the format, and in the old root.
    w.add_file(in_dir("trip.png", true), &png);
    w.add_file(in_dir("IMG_0001.JPG", false), &jpeg);
    let gone = w.add_file(in_dir("report.pdf", true), &pdf);
    w.delete(&gone, false, false);
    let rooted = png_with_cluster_split(CLUSTER);
    w.add_file(FileSpec::new("in the root.png"), &rooted);
    let image = reformatted(&w);
    assert!(deleted(&image).is_empty(), "the new root is empty");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.img");
    stdfs::write(&path, &image).unwrap();
    let args = ["--types", "png,jpeg,pdf", "--recover", "orphans"];
    let (report, stderr) = scan_report(&path, dir.path(), &args);
    assert_eq!(report["options"]["metadata"], true, "{stderr}");
    assert_eq!(report["options"]["metadata_orphans"], true);
    let files = report["files"].as_array().unwrap();
    for (name, original) in [
        ("trip.png", &png),
        ("IMG_0001.JPG", &jpeg),
        ("report.pdf", &pdf),
    ] {
        let row = files
            .iter()
            .find(|f| f["sha256"] == lazare::util::sha256_hex(original))
            .unwrap_or_else(|| panic!("{name} not in {files:?}"));
        assert_eq!(row["original_name"], name);
        assert_eq!(row["validity"], "structural", "never verified: {row}");
        assert_eq!(row["overwritten_clusters"], 0);
        assert!(row["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["name"] == "orphan_record" && check["ok"].is_null()));
    }
    // The entries of the old root are gone, and the file has no name.
    let row = files
        .iter()
        .find(|f| f["sha256"] == lazare::util::sha256_hex(&rooted))
        .expect("carved");
    assert!(row["original_name"].is_null());
    let note = report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "METADATA")
        .expect("summary");
    let text = note["message"].as_str().unwrap();
    assert!(text.contains("1 old record(s) in "), "{text}");
    assert!(
        text.contains("3 file(s) taken from them and 0 left out"),
        "{text}"
    );
}

/// Without the chain nothing says where the second cluster is, and what the
/// clusters behind the first one hold is not the file.
#[test]
fn d828_an_old_entry_that_gives_no_whole_file_is_left_out() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let dir = w.add_dir("DCIM", 0);
    let spec = FileSpec {
        dir,
        contiguous: false,
        ..FileSpec::new("split.png")
    };
    let placed = w.add_file(spec, &png);
    for cluster in &placed.clusters {
        w.fat[*cluster as usize] = 0;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.img");
    stdfs::write(&path, reformatted(&w)).unwrap();
    let (report, stderr) = scan_report(&path, dir.path(), &["--recover", "orphans"]);
    let files = report["files"].as_array().unwrap();
    assert!(
        files.iter().all(|f| f["metadata_notes"].is_null()),
        "{stderr} {files:?}"
    );
    assert!(report["warnings"].as_array().unwrap().iter().any(|w| {
        w["message"]
            .as_str()
            .is_some_and(|m| m.contains("0 file(s) taken from them and 1 left out"))
    }));
}

/// D-831: the walk ended eight directories below the root, and a directory
/// that it could not read ended it as well.
#[test]
fn d831_exfat_directories_are_read_however_deep_they_lie() {
    let (png, ..) = sample_files();
    let mut w = Writer::new("CARDVOL");
    let mut parent = 0;
    let mut fourth = None;
    for level in 0..20 {
        let (dir, placed) = w.add_dir_placed(&format!("dir{level}"), parent);
        let name = format!("{level}.png");
        let file = w.add_file(
            FileSpec {
                dir,
                ..FileSpec::new(&name)
            },
            &png,
        );
        w.delete(&file, true, false);
        parent = dir;
        if level == 4 {
            fourth = Some(placed.clusters[0]);
        }
    }
    let image = w.image();
    let source = MemSource::new(image.clone());
    let info = detect(&image);
    let mut ctx = VolumeCtx {
        source: &source,
        offset: info.offset,
        max_len: info.length,
        partition_index: None,
        partition_type: None,
        reads: MetadataReads::default(),
        fat: None,
    };
    let all = fs::deleted_entries(&ctx, &limits()).unwrap();
    assert_eq!(all.entries.len(), 20);
    assert_eq!(all.scan, lazare::fs::MetadataScanStats::default());
    let short = lazare::fs::MetadataLimits {
        max_mft_scan_bytes: 6 * CLUSTER as u64,
        ..limits()
    };
    let some = fs::deleted_entries(&ctx, &short).unwrap();
    assert!(some.entries.len() < 20, "{}", some.entries.len());
    assert!(some.scan.dirs_unread >= 1, "{:?}", some.scan);

    let lost = heap_at(fourth.unwrap() as usize) as u64;
    let damaged = common::FailingSource {
        data: image,
        fail_start: lost,
        fail_end: lost + 512,
    };
    ctx.source = &damaged;
    let above = fs::deleted_entries(&ctx, &limits()).unwrap();
    assert_eq!(above.entries.len(), 4);
    assert_eq!(above.scan.dirs_skipped, 1, "{:?}", above.scan);
}
