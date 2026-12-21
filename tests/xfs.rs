//! D-384 to D-396: XFS volumes.
//!
//! The fixtures in `fixtures/xfs/` are written by
//! `sudo scripts/make_xfs_fixtures.sh` (real `mkfs.xfs` and a real kernel
//! mount, with a fixed UUID). Next to each `NAME.img.gz`:
//! - `NAME.free` lists the free extents `xfs_db freesp -d` prints, one
//!   `agno agbno length` triple per line;
//! - `NAME.deleted` lists `sha256 size name` for each file the script wrote
//!   and then deleted through the kernel.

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
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/xfs/{name}.{ext}"))
}

fn image(name: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    GzDecoder::new(std::fs::File::open(fixture_path(name, "img.gz")).unwrap())
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

/// Free byte ranges from the `xfs_db` oracle, merged across groups.
fn oracle_free(name: &str, block: u64, ag_blocks: u64) -> Vec<(u64, u64)> {
    let text = std::fs::read_to_string(fixture_path(name, "free")).unwrap();
    let mut ranges: Vec<(u64, u64)> = text
        .lines()
        .map(|line| {
            let mut parts = line.split_whitespace().map(|p| p.parse::<u64>().unwrap());
            let (ag, start, len) = (
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            );
            let at = (ag * ag_blocks + start) * block;
            (at, at + len * block)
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

/// Volumes whose `.free` oracle was taken from the image as stored.
const CLEAN: [&str; 4] = ["xfs_v5", "xfs_v5_1k", "xfs_frag", "xfs_v4"];
const ALL: [&str; 5] = ["xfs_v5", "xfs_v5_1k", "xfs_frag", "xfs_v4", "xfs_dirty"];

fn detail(info: &fs::FsInfo, key: &str) -> u64 {
    info.details[key].parse().unwrap()
}

#[test]
fn d387_free_extents_match_xfs_db_on_every_clean_volume() {
    for name in CLEAN {
        let src = MemSource::new(image(name));
        let info = fs::detect(&src, src.len(), None, None).unwrap();
        assert_eq!(info.kind, FsKind::Xfs, "{name}");
        assert_eq!(info.label.as_deref(), Some(name), "{name}");
        let block = detail(&info, "block_size");
        assert_eq!(block, info.cluster_size, "{name}");
        let ours: Vec<(u64, u64)> = info
            .free_extents
            .iter()
            .map(|e| (e.offset, e.offset + e.len))
            .collect();
        assert_eq!(
            ours,
            oracle_free(name, block, detail(&info, "ag_blocks")),
            "{name}"
        );
        let free_bytes: u64 = ours.iter().map(|(a, b)| b - a).sum();
        assert_eq!(free_bytes, info.free_clusters * info.cluster_size, "{name}");
        assert!(
            !info.details.contains_key("warning"),
            "{name}: {:?}",
            info.details
        );
    }
}

#[test]
fn d385_the_v4_format_is_read_without_checksums() {
    let src = MemSource::new(image("xfs_v4"));
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert_eq!(info.details["version"], "4");
    assert_eq!(info.details["inode_size"], "256");
}

#[test]
fn d388_a_dirty_log_is_reported_and_not_replayed() {
    let src = MemSource::new(image("xfs_dirty"));
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    assert!(
        info.details["log"].contains("needs recovery"),
        "{:?}",
        info.details
    );
    assert!(
        info.details["warning"].contains("not cleanly unmounted"),
        "{:?}",
        info.details
    );
    for name in CLEAN {
        let src = MemSource::new(image(name));
        let info = fs::detect(&src, src.len(), None, None).unwrap();
        assert!(info.details["log"].contains("clean"), "{name}");
    }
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

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The deleted entries, each as its block-rounded bytes plus its name.
fn recovered(name: &str) -> Vec<(Vec<u8>, fs::DeletedEntry)> {
    let src = MemSource::new(image(name));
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
        .into_iter()
        .map(|entry| (file_bytes(&src, &entry), entry))
        .collect()
}

#[test]
fn d389_deleted_files_come_back_from_their_freed_inodes() {
    for name in ["xfs_v5", "xfs_v5_1k", "xfs_frag"] {
        let found = recovered(name);
        assert_eq!(found.len(), deleted_oracle(name).len(), "{name}");
        for (want, size, file) in deleted_oracle(name) {
            let size = usize::try_from(size).unwrap();
            // XFS clears the size of a freed inode, so the content runs to
            // the end of the last block; the file is its leading bytes.
            let hit = found
                .iter()
                .find(|(bytes, _)| bytes.len() >= size && sha(&bytes[..size]) == want)
                .unwrap_or_else(|| panic!("{name}: {file} not recovered"));
            let entry = &hit.1;
            assert_eq!(entry.metadata_source, fs::xfs::SOURCE_INODE, "{name}");
            assert!(entry.size_from_content(), "{name}: {file}");
            assert!(!entry.allocation_unknown, "{name}: {file}");
            assert_eq!(entry.overwritten_clusters, 0, "{name}: {file}");
            // photo.png lived in a directory small enough to sit inside its
            // inode, where a freed name leaves nothing behind.
            if file != "photo.png" {
                assert_eq!(entry.name.as_deref(), Some(file.as_str()), "{name}");
            }
        }
    }
}

#[test]
fn d390_a_file_mapped_by_a_block_map_tree_comes_back() {
    let found = recovered("xfs_v5_1k");
    let frag = found
        .iter()
        .find(|(_, e)| e.name.as_deref() == Some("frag.png"))
        .unwrap();
    assert!(
        frag.1.notes.iter().any(|n| n == fs::xfs::NOTE_BTREE_MAP),
        "{:?}",
        frag.1.notes
    );
}

#[test]
fn d392_volumes_without_deletions_yield_nothing() {
    assert!(recovered("xfs_v4").is_empty());
    assert!(recovered("xfs_dirty").is_empty());
}

/// D-395: a small deterministic generator, so a failing mutation repeats.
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

fn hostile_limits() -> fs::MetadataLimits {
    fs::MetadataLimits {
        max_entries: 64,
        max_work_bytes: 1 << 20,
        max_mft_scan_bytes: 1 << 20,
        ..fs::DEFAULT_METADATA_LIMITS
    }
}

fn survives(bytes: &[u8], what: &str) {
    let started = std::time::Instant::now();
    if let Some(info) = fs::xfs::parse_fuzz(bytes) {
        let end = info.offset + info.length;
        for extent in &info.free_extents {
            assert!(extent.offset + extent.len <= end, "{what}: {extent:?}");
        }
    }
    for entry in fs::xfs::deleted_entries_fuzz(bytes, &hostile_limits()) {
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
fn d395_truncated_volumes_are_read_or_refused_without_a_panic() {
    for name in ALL {
        let full = image(name);
        for cut in [
            0,
            1,
            511,
            512,
            1024,
            2047,
            4096,
            65_536,
            1 << 20,
            full.len() / 2,
            full.len() - 1,
        ] {
            survives(
                &full[..cut.min(full.len())],
                &format!("{name} cut at {cut}"),
            );
        }
    }
}

#[test]
fn d395_damaged_metadata_never_panics_or_reads_outside_the_image() {
    let mut rng = XorShift(0x5EED_00F5_0000_0384);
    for name in ALL {
        let clean = image(name);
        // Where the metadata lives: the head of each allocation group, the
        // inode clusters after it, and (for most of these) the log mid-way.
        let src = MemSource::new(clean.clone());
        let info = fs::detect(&src, src.len(), None, None).unwrap();
        let group = usize::try_from(detail(&info, "ag_blocks") * info.cluster_size).unwrap();
        for round in 0..24 {
            let mut bytes = clean.clone();
            for _ in 0..1 + rng.below(16) {
                let at = match rng.below(4) {
                    0 => rng.below(bytes.len()),
                    1 => (rng.below(bytes.len() / group + 1) * group + rng.below(4096))
                        .min(bytes.len() - 1),
                    _ => rng.below(bytes.len().min(256 * 1024)),
                };
                bytes[at] ^= 1 << rng.below(8);
                if rng.below(3) == 0 {
                    bytes[at] = [0x00, 0xFF, 0x7F, 0x80][rng.below(4)];
                }
            }
            survives(&bytes, &format!("{name} round {round}"));
        }
    }
}

/// CRC32C as XFS stores it: seeded with all ones, inverted at the end.
fn crc32c(data: &[u8]) -> u32 {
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

fn reseal_superblock(bytes: &mut [u8]) {
    bytes[224..228].fill(0);
    let sum = crc32c(&bytes[..512]);
    bytes[224..228].copy_from_slice(&sum.to_le_bytes());
}

#[test]
fn d385_hostile_superblock_geometry_is_refused() {
    let clean = image("xfs_v5");
    assert!(fs::xfs::parse_fuzz(&clean).is_some());
    // (offset in the superblock, width, big-endian value) for fields that
    // each make the geometry impossible or far too large to keep.
    let cases: [(usize, usize, u64); 8] = [
        (4, 4, 3000),          // sb_blocksize: not a power of two
        (4, 4, 1 << 30),       // sb_blocksize: far too large
        (84, 4, 0),            // sb_agblocks
        (88, 4, 0),            // sb_agcount
        (88, 4, 1 << 28),      // sb_agcount: more groups than blocks
        (8, 8, u64::MAX / 2),  // sb_dblocks: past the groups
        (104, 2, 3),           // sb_inodesize
        (216, 4, 0x8000_0000), // an unknown incompat feature
    ];
    for (field, width, value) in cases {
        let mut bytes = clean.clone();
        let raw = value.to_be_bytes();
        bytes[field..field + width].copy_from_slice(&raw[8 - width..]);
        reseal_superblock(&mut bytes);
        assert!(fs::xfs::parse_fuzz(&bytes).is_none(), "field {field}");
        survives(&bytes, &format!("field {field}"));
    }
    // A wrong checksum alone is enough to refuse a V5 superblock.
    let mut bytes = clean;
    bytes[108] ^= 1;
    assert!(fs::xfs::parse_fuzz(&bytes).is_none());
}

#[test]
fn d387_a_damaged_free_space_tree_drops_its_group_and_keeps_the_rest() {
    let mut bytes = image("xfs_v5");
    let src = MemSource::new(bytes.clone());
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    let group = detail(&info, "ag_blocks") * info.cluster_size;
    // Break the AGF of group 1: its magic, so the whole group is unknown.
    let agf = usize::try_from(group + 512).unwrap();
    bytes[agf] ^= 0xFF;
    let src = MemSource::new(bytes);
    let damaged = fs::detect(&src, src.len(), None, None).unwrap();
    assert!(
        damaged.details["warning"].contains("group"),
        "{:?}",
        damaged.details
    );
    for e in &damaged.free_extents {
        assert!(e.offset + e.len <= group, "{e:?} is in the damaged group");
    }
    let kept: Vec<_> = info
        .free_extents
        .iter()
        .filter(|e| e.offset + e.len <= group)
        .collect();
    assert_eq!(damaged.free_extents.len(), kept.len());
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
fn d396_the_cli_scans_free_space_and_recovers_by_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("xfs.img");
    std::fs::write(&path, image("xfs_v5")).unwrap();
    let oracle = deleted_oracle("xfs_v5");

    let (report, stderr) = scan_report(&path, &dir.path().join("meta"), &["--recover=metadata"]);
    assert_eq!(report["filesystem"]["kind"], "xfs", "{stderr}");
    assert_eq!(report["mode"], "unallocated");
    let files = report["files"].as_array().unwrap();
    let hashes: BTreeSet<&str> = files.iter().filter_map(|f| f["sha256"].as_str()).collect();
    for (sha, _, name) in &oracle {
        assert!(
            hashes.contains(sha.as_str()),
            "{name} is not byte-exact: {files:?}"
        );
    }
    for name in ["frag.png", "small.png", "archive.zip"] {
        assert!(
            files.iter().any(|f| f["original_name"] == name),
            "{name} has no name: {files:?}"
        );
    }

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
