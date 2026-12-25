//! D-370 to D-381: ext2, ext3 and ext4 volumes.
//!
//! The fixtures in `fixtures/ext4/` are written by
//! `sudo scripts/make_ext4_fixtures.sh` (real `mke2fs` and a real kernel
//! mount, with fixed UUIDs, hash seeds and clock so the images repeat). Next
//! to each `NAME.img.gz`:
//! - `NAME.free` lists the free block ranges `dumpe2fs` prints, one
//!   `first last` pair (inclusive) per line; for `ext4_dirty` they are taken
//!   after `e2fsck` replayed the journal on a copy;
//! - `NAME.deleted` lists `sha256 size name` for each file the script wrote
//!   and then deleted (through the kernel, or with `debugfs` for the
//!   `*_debugfs`, `ext2_nofiletype` and `ext4_64k` volumes, which keep the
//!   removed file's block map; `ext4_1k_metabg4` is such a volume too,
//!   with `meta_bg` and four groups, so it has backup superblocks, and so is
//!   `ext4_1k_bigalloc`, with 1 KiB blocks in 16 KiB clusters);
//! - `ext4_jcsum2` holds one unreplayed transaction with jbd2 checksum v2,
//!   written by debugfs, and `ext4_extjournal` has its journal on another
//!   device, as mke2fs makes such a volume.

mod common;

use common::MemSource;
use flate2::read::GzDecoder;
use lazare::fs::{self, FsKind, MetadataPieceKind};
use lazare::io::ImageSource;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

fn fixture_path(name: &str, ext: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/ext4/{name}.{ext}"))
}

fn image(name: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    GzDecoder::new(std::fs::File::open(fixture_path(name, "img.gz")).unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

/// Free byte ranges from the `dumpe2fs` oracle, merged, in clusters of
/// `cluster` bytes (a bigalloc range ends at the last cluster's first block).
fn oracle_free(name: &str, block: u64, cluster: u64) -> Vec<(u64, u64)> {
    let text = std::fs::read_to_string(fixture_path(name, "free")).unwrap();
    let per = cluster / block;
    let mut ranges: Vec<(u64, u64)> = text
        .lines()
        .map(|line| {
            let mut parts = line.split_whitespace().map(|p| p.parse::<u64>().unwrap());
            let (first, last) = (parts.next().unwrap(), parts.next().unwrap());
            (first / per * cluster, (last / per + 1) * cluster)
        })
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if last.1 == start => last.1 = end,
            _ => merged.push((start, end)),
        }
    }
    merged
}

fn deleted_oracle(name: &str) -> Vec<(String, u64, String)> {
    std::fs::read_to_string(fixture_path(name, "deleted"))
        .unwrap()
        .lines()
        .map(|line| {
            let mut parts = line.split_whitespace();
            (
                parts.next().unwrap().to_string(),
                parts.next().unwrap().parse().unwrap(),
                parts.next().unwrap().to_string(),
            )
        })
        .collect()
}

const FIXTURES: [(&str, FsKind, u64); 15] = [
    ("ext2_kernel", FsKind::Ext2, 1024),
    ("ext3_kernel", FsKind::Ext3, 1024),
    ("ext4_kernel", FsKind::Ext4, 4096),
    ("ext4_1k_metabg", FsKind::Ext4, 1024),
    ("ext4_bigalloc", FsKind::Ext4, 4096),
    ("ext4_uninit", FsKind::Ext4, 4096),
    ("ext4_dirty", FsKind::Ext4, 4096),
    ("ext2_debugfs", FsKind::Ext2, 1024),
    ("ext4_debugfs", FsKind::Ext4, 4096),
    ("ext2_nofiletype", FsKind::Ext2, 1024),
    ("ext4_64k", FsKind::Ext4, 65536),
    ("ext4_1k_metabg4", FsKind::Ext4, 1024),
    ("ext4_1k_bigalloc", FsKind::Ext4, 1024),
    ("ext4_jcsum2", FsKind::Ext4, 4096),
    ("ext4_extjournal", FsKind::Ext4, 4096),
];

#[test]
fn d373_free_extents_match_dumpe2fs_on_every_fixture() {
    for (name, kind, block) in FIXTURES {
        let src = MemSource::new(image(name));
        let info = fs::detect(&src, src.len(), None, None).unwrap();
        assert_eq!(info.kind, kind, "{name}");
        assert_eq!(info.label.as_deref(), Some(name), "{name}");
        let ours: Vec<(u64, u64)> = info
            .free_extents
            .iter()
            .map(|e| (e.offset, e.offset + e.len))
            .collect();
        assert_eq!(ours, oracle_free(name, block, info.cluster_size), "{name}");
        let free_bytes: u64 = ours.iter().map(|(a, b)| b - a).sum();
        assert_eq!(free_bytes, info.free_clusters * info.cluster_size, "{name}");
    }
}

#[test]
fn d374_a_volume_left_dirty_is_read_after_journal_replay() {
    let src = MemSource::new(image("ext4_dirty"));
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert!(
        info.details["journal"].contains("replayed"),
        "{:?}",
        info.details
    );
}

fn file_bytes(src: &dyn ImageSource, entry: &fs::DeletedEntry) -> Vec<u8> {
    let mut out = Vec::new();
    for piece in &entry.pieces {
        match piece.kind {
            MetadataPieceKind::Physical => {
                let at = piece.physical_start.unwrap();
                let mut buf = vec![0u8; usize::try_from(piece.length).unwrap()];
                src.read_at(at, &mut buf).unwrap();
                out.extend_from_slice(&buf);
            }
            MetadataPieceKind::Sparse => {
                out.resize(out.len() + usize::try_from(piece.length).unwrap(), 0);
            }
            MetadataPieceKind::Resident => {
                out.extend_from_slice(piece.resident_bytes.as_deref().unwrap());
            }
        }
    }
    out
}

fn recovered(name: &str) -> Vec<(String, u64, Option<String>, &'static str)> {
    recovered_from(image(name))
}

fn recovered_from(bytes: Vec<u8>) -> Vec<(String, u64, Option<String>, &'static str)> {
    let src = MemSource::new(bytes);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    let ctx = fs::VolumeCtx {
        source: &src,
        offset: info.offset,
        max_len: info.length,
        partition_index: None,
        partition_type: None,
        reads: Default::default(),
        fat: None,
    };
    let found = fs::deleted_entries_for(&ctx, &info, &fs::DEFAULT_METADATA_LIMITS).unwrap();
    found
        .entries
        .iter()
        .map(|entry| {
            let bytes = file_bytes(&src, entry);
            (
                Sha256::digest(&bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                bytes.len() as u64,
                entry.name.clone(),
                entry.metadata_source,
            )
        })
        .collect()
}

#[test]
fn d380_deleted_files_come_back_whole_from_the_journal() {
    for name in [
        "ext4_kernel",
        "ext3_kernel",
        "ext4_1k_metabg",
        "ext4_uninit",
        "ext4_bigalloc",
    ] {
        let found = recovered(name);
        assert!(
            found.iter().all(|f| f.3 == fs::ext4::SOURCE_JOURNAL),
            "{name}: {found:?}"
        );
        assert_eq!(found.len(), deleted_oracle(name).len(), "{name}: {found:?}");
        let hashes: BTreeSet<&str> = found.iter().map(|f| f.0.as_str()).collect();
        for (sha, size, file) in deleted_oracle(name) {
            assert!(
                hashes.contains(sha.as_str()),
                "{name}: {file} ({size} bytes) not recovered"
            );
            let hit = found.iter().find(|f| f.0 == sha).unwrap();
            assert_eq!(
                hit.2.as_deref(),
                Some(file.as_str()),
                "{name}: name of {file}"
            );
        }
    }
}

#[test]
fn d381_a_deleted_inode_that_kept_its_map_is_read_from_the_inode_table() {
    // D-474: `ext2_nofiletype` has no file type in its entries, so `sub`
    // is only known to be a directory from its inode; `ext4_64k` has 64 KiB
    // blocks, whose last entry's record length is stored as 0xFFFF.
    for name in [
        "ext2_debugfs",
        "ext4_debugfs",
        "ext2_nofiletype",
        "ext4_64k",
        "ext4_1k_metabg4",
        "ext4_1k_bigalloc",
    ] {
        let found = recovered(name);
        assert_eq!(found.len(), 2, "{name}: {found:?}");
        assert!(
            found.iter().all(|f| f.3 == fs::ext4::SOURCE_INODE),
            "{name}: {found:?}"
        );
        for (sha, _, file) in deleted_oracle(name) {
            let hit = found.iter().find(|f| f.0 == sha);
            let hit = hit.unwrap_or_else(|| panic!("{name}: {file} not recovered"));
            assert_eq!(
                hit.2.as_deref(),
                Some(file.as_str()),
                "{name}: name of {file}"
            );
        }
    }
}

#[test]
fn d380_a_volume_without_deletions_yields_nothing() {
    assert!(recovered("ext4_dirty").is_empty());
    assert!(recovered("ext2_kernel").is_empty());
}

/// D-382: a small deterministic generator, so a failing mutation repeats.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }
}

/// Small limits, as the fuzz target uses, so each damaged volume is cheap.
fn hostile_limits() -> fs::MetadataLimits {
    fs::MetadataLimits {
        max_entries: 64,
        max_work_bytes: 1 << 20,
        max_mft_scan_bytes: 1 << 20,
        ..fs::DEFAULT_METADATA_LIMITS
    }
}

/// Parse and recover from `bytes`, which must neither panic nor take long.
fn survives(bytes: &[u8], what: &str) {
    let started = std::time::Instant::now();
    if let Some(info) = fs::ext4::parse_fuzz(bytes) {
        let end = info.offset + info.length;
        let mut reached = 0u64;
        for extent in &info.free_extents {
            assert!(extent.offset + extent.len <= end, "{what}: {extent:?}");
            // D-478: sorted, and no two extents overlap.
            assert!(extent.offset >= reached, "{what}: {extent:?} overlaps");
            reached = extent.offset + extent.len;
        }
        // D-470: the free count is what the extents cover, and no more than
        // the volume holds.
        let free_bytes: u64 = info.free_extents.iter().map(|e| e.len).sum();
        assert_eq!(
            info.free_clusters,
            free_bytes.div_ceil(info.cluster_size),
            "{what}"
        );
        assert!(info.free_clusters <= info.total_clusters, "{what}");
    }
    for entry in fs::ext4::deleted_entries_fuzz(bytes, &hostile_limits()) {
        for piece in &entry.pieces {
            if let Some(at) = piece.physical_start {
                assert!(at + piece.length <= bytes.len() as u64, "{what}: {piece:?}");
            }
        }
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{what} took {:?}",
        started.elapsed()
    );
}

#[test]
fn d382_truncated_volumes_are_read_or_refused_without_a_panic() {
    for (name, ..) in FIXTURES {
        let full = image(name);
        for cut in [
            0,
            1,
            1023,
            1024,
            1500,
            2047,
            2048,
            4096,
            8192,
            65_536,
            full.len() / 2,
        ] {
            survives(
                &full[..cut.min(full.len())],
                &format!("{name} cut at {cut}"),
            );
        }
    }
}

#[test]
fn d382_damaged_metadata_never_panics_or_reads_outside_the_image() {
    let mut rng = XorShift(0x5EED_E4E4_0000_0001);
    for (name, ..) in FIXTURES {
        let clean = image(name);
        for round in 0..24 {
            let mut bytes = clean.clone();
            // Most flips land in the first 256 KiB, where the superblock,
            // descriptors, bitmaps, inode tables and (on small volumes) the
            // journal live; the rest anywhere.
            for _ in 0..1 + rng.below(16) {
                let span = if rng.below(4) == 0 {
                    bytes.len()
                } else {
                    bytes.len().min(256 * 1024)
                };
                let at = rng.below(span);
                bytes[at] ^= 1 << rng.below(8);
                if rng.below(3) == 0 {
                    bytes[at] = [0x00, 0xFF, 0x7F, 0x80][rng.below(4)];
                }
            }
            survives(&bytes, &format!("{name} round {round}"));
        }
    }
}

#[test]
fn d382_hostile_superblock_geometry_is_refused() {
    let clean = image("ext4_kernel");
    // (offset in the superblock, little-endian value) pairs that each make
    // the geometry impossible or far too large to keep.
    let cases: [(usize, u32); 6] = [
        (0x18, 40),          // s_log_block_size: 2^50-byte blocks
        (0x20, 0),           // s_blocks_per_group
        (0x28, 0),           // s_inodes_per_group
        (0x04, 0),           // s_blocks_count_lo
        (0x58, 3),           // s_inode_size (u16)
        (0x60, 0x8000_0000), // an unknown incompat feature
    ];
    for (field, value) in cases {
        let mut bytes = clean.clone();
        let at = 1024 + field;
        if field == 0x58 {
            bytes[at..at + 2].copy_from_slice(&(value as u16).to_le_bytes());
        } else {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        // Keep the checksum right, so only the field is wrong.
        let sum = !crc32c_of(&bytes[1024..1024 + 0x3FC]);
        bytes[1024 + 0x3FC..1024 + 0x400].copy_from_slice(&sum.to_le_bytes());
        assert!(fs::ext4::parse_fuzz(&bytes).is_none(), "field {field:#x}");
        survives(&bytes, &format!("field {field:#x}"));
    }
}

/// CRC32C as the kernel's `ext4_chksum` returns it, before the final XOR.
fn crc32c_of(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn lazare(args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(args)
        .output()
        .unwrap()
}

fn scan_report(image: &Path, dir: &Path, extra: &[&str]) -> (serde_json::Value, String) {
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
    let bytes = std::fs::read(&report)
        .unwrap_or_else(|e| panic!("no report ({e}); status {:?}; stderr {stderr}", out.status));
    (serde_json::from_slice(&bytes).unwrap(), stderr)
}

#[test]
fn d383_the_cli_scans_free_space_and_recovers_by_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ext4.img");
    std::fs::write(&path, image("ext4_kernel")).unwrap();
    let oracle = deleted_oracle("ext4_kernel");

    let (report, stderr) = scan_report(&path, &dir.path().join("meta"), &["--recover=metadata"]);
    assert_eq!(report["filesystem"]["kind"], "ext4", "{stderr}");
    assert_eq!(report["mode"], "unallocated");
    let files = report["files"].as_array().unwrap();
    for (sha, _, name) in &oracle {
        let row = files
            .iter()
            .find(|f| f["original_name"] == name.as_str())
            .unwrap_or_else(|| panic!("{name} not in {files:?}"));
        assert_eq!(row["sha256"], sha.as_str(), "{name} is not byte-exact");
    }

    // Carving the free space alone finds the contiguous files too.
    let (carved, stderr) = scan_report(&path, &dir.path().join("carve"), &[]);
    assert_eq!(carved["mode"], "unallocated", "{stderr}");
    let hashes: BTreeSet<&str> = carved["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["sha256"].as_str())
        .collect();
    assert!(
        oracle.iter().any(|(sha, ..)| hashes.contains(sha.as_str())),
        "{carved}"
    );
}

#[test]
fn d376_a_wiped_primary_superblock_is_replaced_by_the_backup() {
    let mut bytes = image("ext4_uninit");
    bytes[1024..2048].fill(0);
    let src = MemSource::new(bytes.clone());
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert_eq!(info.kind, FsKind::Ext4);
    assert!(
        info.details["superblock"].starts_with("backup in group 1"),
        "{:?}",
        info.details
    );
    let ours: Vec<(u64, u64)> = info
        .free_extents
        .iter()
        .map(|e| (e.offset, e.offset + e.len))
        .collect();
    assert_eq!(ours, oracle_free("ext4_uninit", 4096, info.cluster_size));
}

/// D-808: the scan report says that the primary superblock was not usable and
/// which backup was read, as it does for a backup boot sector.
#[test]
fn d808_the_scan_report_names_the_backup_superblock() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = image("ext4_uninit");
    for (name, wiped) in [("whole", false), ("wiped", true)] {
        if wiped {
            bytes[1024..2048].fill(0);
        }
        let path = dir.path().join(name).with_extension("img");
        std::fs::write(&path, &bytes).unwrap();
        let (report, stderr) = scan_report(&path, &dir.path().join(name), &[]);
        let used = &report["filesystem"]["details"]["superblock"];
        let warnings = report["warnings"].as_array().unwrap();
        let said: Vec<&str> = warnings
            .iter()
            .filter(|w| w["code"] == "FS_SUPERBLOCK_BACKUP_USED")
            .filter_map(|w| w["message"].as_str())
            .collect();
        assert_eq!(said.len(), usize::from(wiped), "{name}: {stderr}");
        assert_eq!(used.is_string(), wiped, "{name}: {used}");
        if wiped {
            assert!(said[0].contains(used.as_str().unwrap()), "{said:?}");
        }
    }
}

#[test]
fn d376_stale_backup_descriptors_never_call_used_space_free() {
    // The primary descriptor table is gone too, so only the backup copy,
    // written by mke2fs and not kept up to date, is left.
    let mut bytes = image("ext4_uninit");
    bytes[1024..2 * 4096].fill(0);
    let src = MemSource::new(bytes);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    let truth = oracle_free("ext4_uninit", 4096, info.cluster_size);
    for e in &info.free_extents {
        assert!(
            truth
                .iter()
                .any(|(a, b)| *a <= e.offset && e.offset + e.len <= *b),
            "{e:?} is not free in {truth:?}"
        );
    }
}

/// Every free extent lies inside a range the oracle calls free.
fn assert_within_oracle(info: &fs::FsInfo, name: &str, block: u64) {
    let truth = oracle_free(name, block, info.cluster_size);
    for e in &info.free_extents {
        assert!(
            truth
                .iter()
                .any(|(a, b)| *a <= e.offset && e.offset + e.len <= *b),
            "{name}: {e:?} is not free in {truth:?}"
        );
    }
}

fn ctx_for(src: &MemSource) -> fs::VolumeCtx<'_> {
    fs::VolumeCtx {
        source: src,
        offset: 0,
        max_len: src.len(),
        partition_index: None,
        partition_type: None,
        reads: fs::MetadataReads::default(),
        fat: None,
    }
}

#[test]
fn d470_a_truncated_volume_counts_only_the_free_space_it_holds() {
    // ext4_uninit has four groups of 2048 blocks; the cut leaves group 2
    // half read and group 3 wholly past the end.
    let full = image("ext4_uninit");
    let bytes = full[..5000 * 4096].to_vec();
    let src = MemSource::new(bytes);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    let free_bytes: u64 = info.free_extents.iter().map(|e| e.len).sum();
    assert_eq!(
        info.free_clusters,
        free_bytes.div_ceil(info.cluster_size),
        "{:?}",
        info.details
    );
    assert!(info.free_clusters <= info.total_clusters);
    assert!(
        info.details["volume_clamped"].contains("1 group(s) past the end"),
        "{:?}",
        info.details
    );
    assert_within_oracle(&info, "ext4_uninit", 4096);
    // D-584: and no less: groups 0 and 1 are read whole, so their free runs
    // are all there; group 2 has none below the cut.
    let cut = 5000 * 4096;
    let readable: Vec<(u64, u64)> = oracle_free("ext4_uninit", 4096, info.cluster_size)
        .into_iter()
        .filter(|&(a, _)| a < cut)
        .map(|(a, b)| (a, b.min(cut)))
        .collect();
    assert!(!readable.is_empty());
    let ours: Vec<(u64, u64)> = info
        .free_extents
        .iter()
        .map(|e| (e.offset, e.offset + e.len))
        .collect();
    assert_eq!(ours, readable);
}

#[test]
fn d470_a_huge_declared_group_count_is_not_kept_in_memory() {
    // ext2_kernel without checksums: the block count says 2^19 groups of
    // 8192 blocks, the image holds 4 MiB. Only the descriptors inside the
    // image are read, and the rest are counted as past the end.
    let mut bytes = image("ext2_kernel");
    bytes[1024 + 0x04..1024 + 0x08].copy_from_slice(&u32::MAX.to_le_bytes());
    bytes[1024..1024 + 0x04].copy_from_slice(&(1u32 << 20).to_le_bytes());
    let src = MemSource::new(bytes);
    let started = std::time::Instant::now();
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert!(
        info.details["volume_clamped"].contains("past the end"),
        "{:?}",
        info.details
    );
    let free_bytes: u64 = info.free_extents.iter().map(|e| e.len).sum();
    assert_eq!(info.free_clusters, free_bytes.div_ceil(info.cluster_size));
}

#[test]
fn d471_a_descriptor_naming_an_ordinary_block_as_its_bitmap_is_refused() {
    // ext2_kernel has no checksums. Group 0's block bitmap pointer is moved
    // to block 276, the root directory: a block inside the group, in use,
    // that is no bitmap. It does not mark the group's inode table in use.
    let mut bytes = image("ext2_kernel");
    bytes[2048..2052].copy_from_slice(&276u32.to_le_bytes());
    let src = MemSource::new(bytes);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert_within_oracle(&info, "ext2_kernel", 1024);
    assert!(
        info.details["warning"].contains("does not mark its own metadata"),
        "{:?}",
        info.details
    );
}

/// `ext4_chksum` without the final inversion, as descriptor checksums use it.
fn crc32c_raw(seed: u32, data: &[u8]) -> u32 {
    !crc32c_of_seeded(!seed, data)
}

fn crc32c_of_seeded(init: u32, data: &[u8]) -> u32 {
    let mut crc = !init;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn d471_a_descriptor_with_a_bad_checksum_drives_no_inode_read() {
    let clean = image("ext4_kernel");
    assert!(!fs::ext4::deleted_entries_fuzz(&clean, &fs::DEFAULT_METADATA_LIMITS).is_empty());
    // The seed is right (the test checks it against the stored checksum),
    // then one byte of the descriptor's unused flags field changes.
    let uuid = &clean[1024 + 0x68..1024 + 0x78];
    let seed = crc32c_raw(!0, uuid);
    let desc = &clean[4096..4096 + 64];
    let sum = |d: &[u8]| {
        let crc = crc32c_raw(seed, &0u32.to_le_bytes());
        let crc = crc32c_raw(crc32c_raw(crc32c_raw(crc, &d[..0x1E]), &[0, 0]), &d[0x20..]);
        (crc & 0xFFFF) as u16
    };
    assert_eq!(sum(desc), u16::from_le_bytes([desc[0x1E], desc[0x1F]]));
    let mut bytes = clean.clone();
    bytes[4096 + 0x1E] ^= 0xFF;
    assert!(
        fs::ext4::deleted_entries_fuzz(&bytes, &fs::DEFAULT_METADATA_LIMITS).is_empty(),
        "a corrupt descriptor still mapped inode tables"
    );
}

#[test]
fn d472_a_huge_declared_inode_count_is_scanned_group_by_group() {
    // 131072 groups of 32768 inodes, almost all with no descriptor in the
    // image: the scan steps over each such group at once.
    let mut bytes = image("ext4_kernel");
    let sb = 1024;
    bytes[sb + 0x04..sb + 0x08].copy_from_slice(&u32::MAX.to_le_bytes());
    bytes[sb + 0x28..sb + 0x2C].copy_from_slice(&32768u32.to_le_bytes());
    bytes[sb..sb + 0x04].copy_from_slice(&u32::MAX.to_le_bytes());
    let sum = !crc32c_of(&bytes[sb..sb + 0x3FC]);
    bytes[sb + 0x3FC..sb + 0x400].copy_from_slice(&sum.to_le_bytes());
    let started = std::time::Instant::now();
    let _ = fs::ext4::deleted_entries_fuzz(&bytes, &fs::DEFAULT_METADATA_LIMITS);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn d473_the_candidate_loop_ends_at_the_work_budget() {
    // The smallest work budget that still lets the directory walk finish
    // gives one entry; the entry's own reads then spend the budget, so the
    // second candidate is reported as not examined rather than read anyway.
    let src = MemSource::new(image("ext4_debugfs"));
    let ctx = ctx_for(&src);
    let run = |work: u64| {
        let limits = fs::MetadataLimits {
            max_work_bytes: work,
            ..fs::DEFAULT_METADATA_LIMITS
        };
        fs::ext4::deleted_entries(&ctx, None, &limits).unwrap()
    };
    assert_eq!(run(1 << 26).entries.len(), 2);
    let smallest = (1..=64u64)
        .map(|blocks| blocks * 4096)
        .find(|&work| !run(work).entries.is_empty())
        .expect("some budget recovers an entry");
    let found = run(smallest);
    assert_eq!(found.entries.len(), 1, "{:?}", found.scan);
    assert_eq!(found.scan.mft_unscanned, 1, "{:?}", found.scan);
}

#[test]
fn d476_a_replay_stopped_by_the_deadline_is_reported_as_partial() {
    let src = MemSource::new(image("ext4_dirty"));
    let mut ctx = ctx_for(&src);
    ctx.reads.stop = fs::MetadataStop {
        deadline: Some(std::time::Instant::now()),
        interrupt: None,
    };
    let info = fs::ext4::parse(&ctx).unwrap();
    assert!(
        info.details["journal"].contains("replay stopped before the end of the log"),
        "{:?}",
        info.details
    );
    assert!(
        info.details["warning"].contains("only partly replayed"),
        "{:?}",
        info.details
    );
}

#[test]
fn d478_an_external_journal_is_reported_and_not_read() {
    // A journal on another device: a journal UUID and no journal inode.
    let mut bytes = image("ext4_kernel");
    let sb = 1024;
    bytes[sb + 0xD0..sb + 0xE0].fill(0x5A);
    bytes[sb + 0xE0..sb + 0xE4].fill(0);
    let sum = !crc32c_of(&bytes[sb..sb + 0x3FC]);
    bytes[sb + 0x3FC..sb + 0x400].copy_from_slice(&sum.to_le_bytes());
    let src = MemSource::new(bytes.clone());
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert!(
        info.details["journal"].starts_with("external device"),
        "{:?}",
        info.details
    );
    assert_within_oracle(&info, "ext4_kernel", 4096);
    survives(&bytes, "external journal");
}

/// `ext4_dirty`'s journal: log block `pos` lives at this file-system block
/// (the journal inode's extents, as `debugfs` prints them).
fn dirty_journal_block(pos: u64) -> u64 {
    match pos {
        0..=9 => 8 + pos,
        10..=24 => 19 + pos - 10,
        _ => 163 + pos - 25,
    }
}

#[test]
fn d578_journal_revoke_records_stay_inside_the_replay_memory() {
    // The transaction the replay starts at (sequence 2, log block 1) is
    // replaced by 60 full revoke blocks (510 64-bit records each, about
    // 30 000 in all) and a commit block. Under a 1 MiB memory allowance the
    // replay stops at them and says so; with the default allowance it reads
    // the whole transaction.
    let mut bytes = image("ext4_dirty");
    let block = 4096usize;
    let at = |pos: u64| dirty_journal_block(pos) as usize * block;
    let jsb = at(0);
    assert_eq!(&bytes[jsb..jsb + 4], &0xC03B_3998u32.to_be_bytes());
    assert_eq!(&bytes[jsb + 0x18..jsb + 0x20], &[0, 0, 0, 2, 0, 0, 0, 1]);
    assert_eq!(&bytes[at(1)..at(1) + 4], &0xC03B_3998u32.to_be_bytes());
    // The kernel sets the revoke feature with the first revoke it logs.
    bytes[jsb + 0x2B] |= 0x1;
    let header = |buf: &mut [u8], kind: u32| {
        buf[..4].copy_from_slice(&0xC03B_3998u32.to_be_bytes());
        buf[4..8].copy_from_slice(&kind.to_be_bytes());
        buf[8..12].copy_from_slice(&2u32.to_be_bytes());
    };
    let mut next = 1_000_000u64;
    for pos in 1..=60u64 {
        let buf = &mut bytes[at(pos)..at(pos) + block];
        buf.fill(0);
        header(buf, 5);
        buf[12..16].copy_from_slice(&(block as u32).to_be_bytes());
        for record in buf[16..].as_chunks_mut::<8>().0 {
            record.copy_from_slice(&next.to_be_bytes());
            next += 1;
        }
    }
    let commit = &mut bytes[at(61)..at(61) + block];
    commit.fill(0);
    header(commit, 2);
    let src = MemSource::new(bytes);
    let journal = |max_read_bytes: u64| {
        let mut ctx = ctx_for(&src);
        ctx.reads.max_read_bytes = max_read_bytes;
        fs::ext4::parse(&ctx).unwrap().details
    };
    let limited = journal(1 << 20);
    assert!(
        limited["journal"].contains("replay stopped before the end of the log"),
        "{limited:?}"
    );
    let full = journal(0);
    assert!(!full["journal"].contains("replay stopped"), "{full:?}");
}

/// An image source that counts its reads.
struct CountingSource {
    inner: MemSource,
    reads: std::sync::atomic::AtomicU64,
}

impl CountingSource {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            inner: MemSource::new(bytes),
            reads: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn take(&self) -> u64 {
        self.reads.swap(0, std::sync::atomic::Ordering::Relaxed)
    }
}

impl ImageSource for CountingSource {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.read_at(offset, buf)
    }
}

fn counting_ctx(src: &CountingSource) -> fs::VolumeCtx<'_> {
    fs::VolumeCtx {
        source: src,
        offset: 0,
        max_len: src.len(),
        partition_index: None,
        partition_type: None,
        reads: fs::MetadataReads::default(),
        fat: None,
    }
}

/// `ext2_nofiletype` with its root directory (block 76, 1 KiB) rewritten to
/// `.`, `..` and 83 more names, the inode of each from `inode(i)`.
fn ext2_root_naming(inode: impl Fn(u32) -> u32) -> Vec<u8> {
    let mut bytes = image("ext2_nofiletype");
    let root = &mut bytes[76 * 1024..77 * 1024];
    assert_eq!(&root[..4], &2u32.to_le_bytes());
    root.fill(0);
    let mut at = 0usize;
    let mut put = |root: &mut [u8], ino: u32, name: &[u8], len: usize| {
        root[at..at + 4].copy_from_slice(&ino.to_le_bytes());
        root[at + 4..at + 6].copy_from_slice(&(len as u16).to_le_bytes());
        root[at + 6..at + 8].copy_from_slice(&(name.len() as u16).to_le_bytes());
        root[at + 8..at + 8 + name.len()].copy_from_slice(name);
        at += len;
    };
    put(root, 2, b".", 12);
    put(root, 2, b"..", 12);
    for i in 0..83u32 {
        let len = if i == 82 { 1024 - 24 - 82 * 12 } else { 12 };
        put(root, inode(i), format!("f{i:03}").as_bytes(), len);
    }
    bytes
}

#[test]
fn d579_the_directory_walk_reads_no_child_inode_past_the_work_budget() {
    // No file types, so each live name's inode is read to see whether it
    // is a directory. The inode-table scan is turned off, so the walk is all
    // that reads.
    let limits = |work: u64| fs::MetadataLimits {
        max_work_bytes: work,
        max_mft_scan_bytes: 0,
        ..fs::DEFAULT_METADATA_LIMITS
    };
    // 83 names of 83 different inodes: with three blocks of budget (the
    // root inode, its block and one child) the walk stops there.
    let src = CountingSource::new(ext2_root_naming(|i| 20 + i));
    let ctx = counting_ctx(&src);
    let _ = fs::ext4::deleted_entries(&ctx, None, &limits(1 << 26)).unwrap();
    let unbounded = src.take();
    let _ = fs::ext4::deleted_entries(&ctx, None, &limits(3 * 1024)).unwrap();
    let bounded = src.take();
    assert!(unbounded >= 83, "{unbounded}");
    assert!(bounded + 75 < unbounded, "{bounded} vs {unbounded}");
    // 83 names of one file: its inode is read once.
    let src = CountingSource::new(ext2_root_naming(|_| 12));
    let ctx = counting_ctx(&src);
    let _ = fs::ext4::deleted_entries(&ctx, None, &limits(1 << 26)).unwrap();
    let once = src.take();
    assert!(once + 75 < unbounded, "{once} vs {unbounded}");
}

#[test]
fn d580_the_inode_table_scan_reads_each_block_once() {
    // ext2_kernel has no group checksums, so every slot is scanned; its
    // 1 KiB table blocks hold four 256-byte inodes each. A 64 KiB scan
    // budget reads 64 table blocks for 256 inodes, not one block per inode.
    let src = CountingSource::new(image("ext2_kernel"));
    let ctx = counting_ctx(&src);
    let run = |scan: u64| {
        let limits = fs::MetadataLimits {
            max_mft_scan_bytes: scan,
            ..fs::DEFAULT_METADATA_LIMITS
        };
        let found = fs::ext4::deleted_entries(&ctx, None, &limits).unwrap();
        (found.scan, src.take())
    };
    let (_, base) = run(0);
    let (scan, reads) = run(64 * 1024);
    assert!(scan.mft_scanned >= 250, "{scan:?}");
    assert!(scan.mft_unscanned > 0, "{scan:?}");
    assert!(reads - base <= 64, "{} reads for 256 inodes", reads - base);
}

#[test]
fn d582_a_metadata_range_running_into_the_next_group_must_be_marked_there() {
    // ext4_uninit (flex_bg, metadata_csum, 64-byte descriptors, groups of
    // 2048 blocks): group 3's inode table (128 blocks) is moved to blocks
    // 2000-2127, which run from the end of group 0 into group 1. Group 0's
    // bitmap is made to mark its part; group 1's does not mark 2113-2127,
    // so group 1's bitmap is no longer trusted and those blocks are not
    // called free.
    let mut bytes = image("ext4_uninit");
    let block = 4096usize;
    let uuid = bytes[1024 + 0x68..1024 + 0x78].to_vec();
    let seed = crc32c_raw(!0, &uuid);
    let desc_at = |group: usize| block + group * 64;
    let reseal_desc = |bytes: &mut [u8], group: usize| {
        let at = desc_at(group);
        let d = &bytes[at..at + 64];
        let crc = crc32c_raw(seed, &(group as u32).to_le_bytes());
        let crc = crc32c_raw(crc32c_raw(crc32c_raw(crc, &d[..0x1E]), &[0, 0]), &d[0x20..]);
        bytes[at + 0x1E..at + 0x20].copy_from_slice(&((crc & 0xFFFF) as u16).to_le_bytes());
    };
    // The descriptors' checksums are computed as the test expects.
    for group in 0..4 {
        let before = bytes[desc_at(group) + 0x1E..desc_at(group) + 0x20].to_vec();
        reseal_desc(&mut bytes, group);
        assert_eq!(
            bytes[desc_at(group) + 0x1E..desc_at(group) + 0x20],
            before[..]
        );
    }
    // Group 0's block bitmap (block 65) marks blocks 2000-2047 in use.
    let bitmap = 65 * block;
    bytes[bitmap + 250..bitmap + 256].fill(0xFF);
    let sum = crc32c_raw(seed, &bytes[bitmap..bitmap + 2048 / 8]);
    let d0 = desc_at(0);
    bytes[d0 + 0x18..d0 + 0x1A].copy_from_slice(&((sum & 0xFFFF) as u16).to_le_bytes());
    bytes[d0 + 0x38..d0 + 0x3A].copy_from_slice(&((sum >> 16) as u16).to_le_bytes());
    reseal_desc(&mut bytes, 0);
    let d3 = desc_at(3);
    assert_eq!(&bytes[d3 + 0x08..d3 + 0x0C], &457u32.to_le_bytes());
    bytes[d3 + 0x08..d3 + 0x0C].copy_from_slice(&2000u32.to_le_bytes());
    reseal_desc(&mut bytes, 3);
    let src = MemSource::new(bytes);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    let table = 2000 * 4096..2128 * 4096u64;
    for e in &info.free_extents {
        assert!(
            e.offset + e.len <= table.start || e.offset >= table.end,
            "{e:?} overlaps the moved inode table"
        );
    }
    assert!(
        info.details["warning"]
            .contains("1 group(s) whose block bitmap does not mark its own metadata"),
        "{:?}",
        info.details
    );
}

#[test]
fn d583_a_meta_bg_volume_is_read_through_its_backup_superblock() {
    // ext4_1k_metabg4: meta_bg, 1 KiB blocks, four groups of 2048. The
    // backup superblock of group 1 is at block 2049, and its descriptor copy
    // is the meta_bg one in the same group (block 2050), not the copy right
    // after the superblock that a volume without meta_bg would have.
    let mut bytes = image("ext4_1k_metabg4");
    bytes[1024..2048].fill(0);
    let src = MemSource::new(bytes.clone());
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert_eq!(info.kind, FsKind::Ext4);
    assert_eq!(
        info.details["superblock"],
        format!("backup in group 1 at byte {}", 2049 * 1024),
        "{:?}",
        info.details
    );
    let ours: Vec<(u64, u64)> = info
        .free_extents
        .iter()
        .map(|e| (e.offset, e.offset + e.len))
        .collect();
    assert_eq!(
        ours,
        oracle_free("ext4_1k_metabg4", 1024, info.cluster_size)
    );
    let found = recovered_from(bytes);
    let oracle = deleted_oracle("ext4_1k_metabg4");
    assert_eq!(found.len(), oracle.len(), "{found:?}");
    for (sha, _, file) in oracle {
        let hit = found.iter().find(|f| f.0 == sha);
        let hit = hit.unwrap_or_else(|| panic!("{file} not recovered"));
        assert_eq!(hit.2.as_deref(), Some(file.as_str()));
    }
}

#[test]
fn d583_a_checksum_v2_journal_is_replayed_and_its_bad_copies_left_out() {
    // ext4_jcsum2's one transaction copies a pattern into block 1500. Its
    // journal (inode 8) starts at block 8; log block 2, the copy, is block 10.
    let bytes = image("ext4_jcsum2");
    let info = fs::ext4::parse_fuzz(&bytes).unwrap();
    assert!(
        info.details["features"].contains("metadata_csum"),
        "{:?}",
        info.details
    );
    assert_eq!(
        info.details["journal"], "internal, 1 block(s) replayed from it",
        "{:?}",
        info.details
    );
    assert_eq!(&bytes[10 * 4096..10 * 4096 + 4], &[0, 1, 2, 3]);
    let mut bad = bytes;
    bad[10 * 4096 + 100] ^= 0xFF;
    let info = fs::ext4::parse_fuzz(&bad).unwrap();
    assert!(
        info.details["journal"].contains("1 block copy(ies) with a bad checksum left out"),
        "{:?}",
        info.details
    );
}

#[test]
fn d583_a_volume_made_with_an_external_journal_is_reported_and_not_read() {
    let bytes = image("ext4_extjournal");
    let info = fs::ext4::parse_fuzz(&bytes).unwrap();
    assert!(
        info.details["journal"].starts_with("external device"),
        "{:?}",
        info.details
    );
    survives(&bytes, "ext4_extjournal");
    assert!(fs::ext4::deleted_entries_fuzz(&bytes, &fs::DEFAULT_METADATA_LIMITS).is_empty());
}
