//! D-384 to D-396: XFS volumes.
//!
//! The fixtures in `fixtures/xfs/` are written by
//! `sudo scripts/make_xfs_fixtures.sh` (real `mkfs.xfs` and a real kernel
//! mount, with a fixed UUID). Next to each `NAME.img.gz`:
//! - `NAME.free` lists the free extents `xfs_db freesp -d` prints, one
//!   `agno agbno length` triple per line;
//! - `NAME.deleted` lists `sha256 size name` for each file the script wrote
//!   and then deleted through the kernel.
//!
//! `xfs_nrext64` has 64-bit extent counters, and each of its deleted files
//! had an attribute fork (the kernel clears the fork offset on delete but
//! leaves the attribute format and the fork's bytes in the inode).
//!
//! `xfs_reformat` was formatted a second time by `mkfs.xfs`; its `.deleted`
//! lists the files from before whose inodes the second format left alone.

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
const CLEAN: [&str; 6] = [
    "xfs_v5",
    "xfs_v5_1k",
    "xfs_frag",
    "xfs_v4",
    "xfs_nrext64",
    "xfs_reformat",
];
const ALL: [&str; 7] = [
    "xfs_reformat",
    "xfs_v5",
    "xfs_v5_1k",
    "xfs_frag",
    "xfs_v4",
    "xfs_dirty",
    "xfs_nrext64",
];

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
    recovered_from(image(name))
}

fn recovered_from(bytes: Vec<u8>) -> Vec<(Vec<u8>, fs::DeletedEntry)> {
    let found = scan_with(bytes.clone(), &fs::DEFAULT_METADATA_LIMITS);
    let src = MemSource::new(bytes);
    found
        .entries
        .into_iter()
        .map(|entry| (file_bytes(&src, &entry), entry))
        .collect()
}

#[test]
fn d389_deleted_files_come_back_from_their_freed_inodes() {
    // D-586: xfs_nrext64 has 64-bit extent counters and an attribute fork
    // on every deleted file.
    for name in ["xfs_v5", "xfs_v5_1k", "xfs_frag", "xfs_nrext64"] {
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

/// D-484: the internal log of a fixture, as (first byte, 512-byte blocks).
fn log_area(bytes: &[u8]) -> (usize, usize) {
    let be32 = |at: usize| u64::from(u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()));
    let be64 = |at: usize| u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap());
    let (block, ag_blocks, ag_log) = (be32(4), be32(84), u32::from(bytes[124]));
    let start = be64(48);
    let (ag, agbno) = (start >> ag_log, start & ((1 << ag_log) - 1));
    let at = (ag * ag_blocks + agbno) * block;
    (
        usize::try_from(at).unwrap(),
        usize::try_from(be32(96) * block / 512).unwrap(),
    )
}

/// Rewrite the log of `bytes` so every block is a data block of `cycle`.
fn stamp_log(bytes: &mut [u8], from: usize, to: usize, cycle: u32) {
    let (at, _) = log_area(bytes);
    for block in from..to {
        let b = &mut bytes[at + block * 512..at + (block + 1) * 512];
        b.fill(0);
        b[..4].copy_from_slice(&cycle.to_be_bytes());
    }
}

/// A one-data-block log record at `block`: its header there, its operation
/// header (with `flags`) in the block after, which wraps to the log's start.
fn log_record(bytes: &mut [u8], block: usize, cycle: u32, flags: u8) {
    let (at, blocks) = log_area(bytes);
    let h = at + block * 512;
    bytes[h..h + 512].fill(0);
    bytes[h..h + 4].copy_from_slice(&0xFEED_BABE_u32.to_be_bytes());
    bytes[h + 4..h + 8].copy_from_slice(&cycle.to_be_bytes());
    bytes[h + 8..h + 12].copy_from_slice(&2u32.to_be_bytes());
    bytes[h + 12..h + 16].copy_from_slice(&512u32.to_be_bytes());
    let lsn = (u64::from(cycle) << 32) | block as u64;
    bytes[h + 16..h + 24].copy_from_slice(&lsn.to_be_bytes());
    bytes[h + 24..h + 32].copy_from_slice(&lsn.to_be_bytes());
    bytes[h + 40..h + 44].copy_from_slice(&1u32.to_be_bytes());
    bytes[h + 320..h + 324].copy_from_slice(&32768u32.to_be_bytes());
    let data = (block + 1) % blocks;
    let d = at + data * 512;
    bytes[d..d + 512].fill(0);
    let data_cycle = if data == 0 { cycle + 1 } else { cycle };
    bytes[d..d + 4].copy_from_slice(&data_cycle.to_be_bytes());
    bytes[d + 8] = 0xAA;
    bytes[d + 9] = flags;
}

fn log_state(bytes: Vec<u8>) -> String {
    let src = MemSource::new(bytes);
    fs::detect(&src, src.len(), None, None).unwrap().details["log"].clone()
}

#[test]
fn d484_a_hole_left_by_an_unfinished_write_is_the_log_head() {
    // Cycle 2 has overwritten the log up to block 200, but block 100 still
    // holds cycle 1: the write there never finished, so the head is block
    // 100 and the newest record before it, a transaction, means the volume
    // needs recovery. An unmount record later in cycle 2 does not count,
    // since the log stops at the hole.
    let mut bytes = image("xfs_v5");
    let (_, blocks) = log_area(&bytes);
    stamp_log(&mut bytes, 0, blocks, 1);
    stamp_log(&mut bytes, 0, 200, 2);
    for block in (0..100).step_by(2) {
        log_record(&mut bytes, block, 2, 0);
    }
    for block in (102..198).step_by(2) {
        log_record(&mut bytes, block, 2, 0);
    }
    log_record(&mut bytes, 198, 2, 0x20);
    stamp_log(&mut bytes, 100, 101, 1);
    stamp_log(&mut bytes, 101, 102, 2);
    assert!(log_state(bytes).contains("needs recovery"));
}

#[test]
fn d484_an_unmount_record_that_wraps_round_the_log_is_clean() {
    // The last record's header is the log's last block and its body the
    // first, written in the next cycle: the head is block 1.
    let mut bytes = image("xfs_v5");
    let (_, blocks) = log_area(&bytes);
    stamp_log(&mut bytes, 0, blocks, 2);
    for block in (1..blocks - 1).step_by(2) {
        log_record(&mut bytes, block, 2, 0);
    }
    log_record(&mut bytes, blocks - 1, 2, 0x20);
    assert!(log_state(bytes.clone()).contains("clean"), "unmount record");
    // The same layout ending in a transaction needs recovery.
    log_record(&mut bytes, blocks - 1, 2, 0);
    assert!(log_state(bytes).contains("needs recovery"));
}

#[test]
fn d484_an_unmount_record_that_does_not_end_at_the_head_is_not_clean() {
    // The head lies one block past the end of the unmount record: whatever
    // came after it was written.
    let mut bytes = image("xfs_v5");
    let (_, blocks) = log_area(&bytes);
    stamp_log(&mut bytes, 0, blocks, 1);
    stamp_log(&mut bytes, 0, 11, 2);
    for block in (0..8).step_by(2) {
        log_record(&mut bytes, block, 2, 0);
    }
    log_record(&mut bytes, 8, 2, 0x20);
    // D-584: the control, with the head right after the unmount record
    // (cycle 2 ends at block 10), is clean; one block more is not, and it
    // reads as a log that needs recovery, not as an unknown state.
    let mut control = bytes.clone();
    stamp_log(&mut control, 10, 11, 1);
    assert_eq!(log_state(control), "internal, clean");
    let state = log_state(bytes);
    assert!(state.contains("needs recovery"), "{state}");
}

#[test]
fn d482_a_feature_that_moves_what_the_reader_reads_is_refused() {
    let clean = image("xfs_v5");
    let incompat = u32::from_be_bytes(clean[216..220].try_into().unwrap());
    // File range exchange and parent pointers leave every structure the
    // reader uses where it was; the metadata directory tree and zoned
    // realtime devices do not.
    for (flag, accepted, name) in [
        (0x40, true, "exchange"),
        (0x80, true, "parent"),
        (0x100, false, "metadir"),
        (0x200, false, "zoned"),
    ] {
        let mut bytes = clean.clone();
        bytes[216..220].copy_from_slice(&(incompat | flag).to_be_bytes());
        reseal_superblock(&mut bytes);
        let info = fs::xfs::parse_fuzz(&bytes);
        assert_eq!(info.is_some(), accepted, "{name}");
        if let Some(info) = info {
            assert!(info.details["features"].contains(name), "{name}");
        }
    }
}

#[test]
fn d481_a_truncated_volume_counts_only_the_free_space_it_holds() {
    let full = image("xfs_v5");
    let src = MemSource::new(full.clone());
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    let group = usize::try_from(detail(&info, "ag_blocks") * info.cluster_size).unwrap();
    // Cut the image half-way through the first group: the second group
    // starts past its end, and the free runs of the first stop at the cut.
    let bytes = full[..group / 2].to_vec();
    let src = MemSource::new(bytes);
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    // D-584: every free run lies inside what the image holds.
    for e in &info.free_extents {
        assert!(e.offset + e.len <= src.len(), "{e:?} past the cut");
    }
    let free_bytes: u64 = info.free_extents.iter().map(|e| e.len).sum();
    assert!(free_bytes > 0);
    assert_eq!(free_bytes, info.free_clusters * info.cluster_size);
    assert!(info.free_clusters <= info.total_clusters);
    assert!(
        info.details["warning"].contains("1 allocation group(s) past the end of the image"),
        "{:?}",
        info.details
    );
}

#[test]
fn d481_a_huge_group_count_on_a_tiny_image_is_counted_once() {
    // A 512-byte version 4 superblock that declares 2^20 groups of 64
    // blocks: every group but the first starts past the image.
    let mut bytes = image("xfs_v4")[..512].to_vec();
    let mut put = |at: usize, raw: &[u8]| bytes[at..at + raw.len()].copy_from_slice(raw);
    put(4, &512u32.to_be_bytes());
    put(8, &(1u64 << 26).to_be_bytes());
    put(84, &64u32.to_be_bytes());
    put(88, &(1u32 << 20).to_be_bytes());
    put(102, &512u16.to_be_bytes());
    put(104, &256u16.to_be_bytes());
    put(106, &2u16.to_be_bytes());
    put(120, &[9, 9, 8, 1, 6]);
    put(192, &[0]);
    let started = std::time::Instant::now();
    let info = fs::xfs::parse_fuzz(&bytes).expect("the geometry is valid");
    assert!(
        info.details["warning"].contains(&format!(
            "{} allocation group(s) past the end",
            (1 << 20) - 1
        )),
        "{:?}",
        info.details
    );
    assert!(fs::xfs::deleted_entries_fuzz(&bytes, &fs::DEFAULT_METADATA_LIMITS).is_empty());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

fn scan_with(bytes: Vec<u8>, limits: &fs::MetadataLimits) -> fs::DeletedEntries {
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
    fs::deleted_entries_for(&ctx, &info, limits).unwrap()
}

#[test]
fn d480_the_inode_scan_ends_at_the_cap_and_counts_every_group_it_left() {
    // D-581: the free slots left are counted from the AGI and superblock
    // free counts. Group 0 of xfs_v5 holds every free inode; group 1 none.
    let bytes = image("xfs_v5");
    let be32 =
        |b: &[u8], at: usize| u64::from(u32::from_be_bytes(b[at..at + 4].try_into().unwrap()));
    let be64 = |b: &[u8], at: usize| u64::from_be_bytes(b[at..at + 8].try_into().unwrap());
    let group0_free = be32(&bytes, 1024 + 28);
    assert!(group0_free > 1);
    assert_eq!(be64(&bytes, 136), group0_free, "sb_ifree");
    // One candidate is the cap: the scan lists one slot of group 0, and the
    // rest of its free slots count as unscanned.
    let limits = fs::MetadataLimits {
        max_candidates: 1,
        ..fs::DEFAULT_METADATA_LIMITS
    };
    let found = scan_with(bytes.clone(), &limits);
    assert_eq!(
        found.scan.mft_unscanned,
        group0_free - 1,
        "{:?}",
        found.scan
    );
    // So does the scan budget, which here also leaves group 1 unreached:
    // the free inodes the superblock counts beyond group 0's are its own.
    // It covers the block of the inode tree and a few inodes (D-831).
    let limits = fs::MetadataLimits {
        max_mft_scan_bytes: be32(&bytes, 4) + 2 * 512,
        ..fs::DEFAULT_METADATA_LIMITS
    };
    let found = scan_with(bytes.clone(), &limits);
    let scanned = found.scan.mft_scanned as u64;
    assert!((1..group0_free).contains(&scanned), "{:?}", found.scan);
    assert_eq!(
        found.scan.mft_unscanned,
        group0_free - scanned,
        "{:?}",
        found.scan
    );
    let mut more = bytes.clone();
    more[136..144].copy_from_slice(&(group0_free + 100).to_be_bytes());
    reseal_superblock(&mut more);
    let found = scan_with(more, &limits);
    assert_eq!(
        found.scan.mft_unscanned,
        group0_free - scanned + 100,
        "{:?}",
        found.scan
    );
    // Not enough for the tree: no slot is read, and every one counts.
    let limits = fs::MetadataLimits {
        max_mft_scan_bytes: 512,
        ..fs::DEFAULT_METADATA_LIMITS
    };
    let found = scan_with(bytes, &limits);
    assert_eq!(found.scan.mft_scanned, 0);
    assert_eq!(found.scan.mft_unscanned, group0_free, "{:?}", found.scan);
}

#[test]
fn d480_an_inode_record_whose_chunk_lies_outside_its_group_is_skipped() {
    let mut bytes = image("xfs_v5");
    let clean = scan_with(bytes.clone(), &fs::DEFAULT_METADATA_LIMITS);
    let src = MemSource::new(bytes.clone());
    let info = fs::detect(&src, src.len(), None, None).unwrap();
    let block = usize::try_from(info.cluster_size).unwrap();
    // Group 0's AGI names the root of its inode tree, here a single leaf.
    let be32 = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
    assert_eq!(be32(&bytes, 1024 + 24), 1, "a one-level inode tree");
    let leaf = usize::try_from(be32(&bytes, 1024 + 20)).unwrap() * block;
    let record = leaf + 56;
    let free_count = u64::from(bytes[record + 7]);
    assert!(free_count > 0);
    // Move its first record's chunk past the end of the group: its inode
    // numbers would then name inodes of the next group.
    let ag_inodes = u32::try_from(detail(&info, "ag_blocks") * 8).unwrap();
    let start = be32(&bytes, record) + ag_inodes;
    bytes[record..record + 4].copy_from_slice(&start.to_be_bytes());
    bytes[leaf + 52..leaf + 56].fill(0);
    let sum = crc32c(&bytes[leaf..leaf + block]);
    bytes[leaf + 52..leaf + 56].copy_from_slice(&sum.to_le_bytes());
    let damaged = scan_with(bytes, &fs::DEFAULT_METADATA_LIMITS);
    assert_eq!(
        damaged.scan.mft_scanned as u64,
        clean.scan.mft_scanned as u64 - free_count
    );
}

#[test]
fn d485_files_of_a_volume_with_a_realtime_section_are_unsupported() {
    let mut bytes = image("xfs_v5");
    // D-584: the control, without a realtime section, marks none.
    let clean = scan_with(bytes.clone(), &fs::DEFAULT_METADATA_LIMITS);
    assert!(!clean.entries.is_empty());
    for entry in &clean.entries {
        assert!(!entry.unsupported, "{:?}", entry.name);
        assert!(!entry.notes.iter().any(|n| n == "xfs_realtime_volume"));
    }
    bytes[16..24].copy_from_slice(&4096u64.to_be_bytes()); // sb_rblocks
    reseal_superblock(&mut bytes);
    let found = scan_with(bytes, &fs::DEFAULT_METADATA_LIMITS);
    assert!(!found.entries.is_empty());
    for entry in &found.entries {
        assert!(entry.unsupported, "{:?}", entry.name);
        assert!(
            entry.notes.iter().any(|n| n == "xfs_realtime_volume"),
            "{:?}",
            entry.notes
        );
    }
}

/// An image source that counts its reads.
struct CountingSource {
    inner: MemSource,
    reads: std::sync::atomic::AtomicU64,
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

/// Reads of the inode scan of `bytes` under `limits`, and what it found.
fn scan_reads(bytes: Vec<u8>, limits: &fs::MetadataLimits) -> (u64, fs::DeletedEntries) {
    let src = CountingSource {
        inner: MemSource::new(bytes),
        reads: Default::default(),
    };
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
    src.reads.store(0, std::sync::atomic::Ordering::Relaxed);
    let found = fs::deleted_entries_for(&ctx, &info, limits).unwrap();
    (src.reads.load(std::sync::atomic::Ordering::Relaxed), found)
}

/// `xfs_v5` with group 0's one-leaf inode tree replaced by a root node (block
/// 100) over `leaves` copies of that leaf (blocks 101 on, free space).
fn xfs_v5_with_inode_leaves(leaves: usize) -> Vec<u8> {
    let mut bytes = image("xfs_v5");
    let block = 4096usize;
    let leaf = 3 * block;
    assert_eq!(&bytes[leaf..leaf + 4], b"IAB3");
    let original = bytes[leaf..leaf + block].to_vec();
    let seal = |buf: &mut [u8]| {
        buf[52..56].fill(0);
        let sum = crc32c(buf);
        buf[52..56].copy_from_slice(&sum.to_le_bytes());
    };
    for i in 0..leaves {
        let at = (101 + i) * block;
        let copy = &mut bytes[at..at + block];
        copy.copy_from_slice(&original);
        copy[16..24].copy_from_slice(&((at / 512) as u64).to_be_bytes());
        seal(copy);
    }
    let node_at = 100 * block;
    let node = &mut bytes[node_at..node_at + block];
    node.fill(0);
    node[..56].copy_from_slice(&original[..56]);
    node[4..6].copy_from_slice(&1u16.to_be_bytes());
    node[6..8].copy_from_slice(&(leaves as u16).to_be_bytes());
    node[16..24].copy_from_slice(&((node_at / 512) as u64).to_be_bytes());
    let max = (block - 56) / 8;
    for i in 0..leaves {
        let ptr = 56 + max * 4 + i * 4;
        node[ptr..ptr + 4].copy_from_slice(&((101 + i) as u32).to_be_bytes());
    }
    seal(node);
    let agi = 1024;
    bytes[agi + 20..agi + 24].copy_from_slice(&100u32.to_be_bytes());
    bytes[agi + 24..agi + 28].copy_from_slice(&2u32.to_be_bytes());
    bytes[agi + 312..agi + 316].fill(0);
    let sum = crc32c(&bytes[agi..agi + 512]);
    bytes[agi + 312..agi + 316].copy_from_slice(&sum.to_le_bytes());
    bytes
}

#[test]
fn d581_the_inode_tree_walk_ends_at_the_cap_and_the_work_budget() {
    // The tree is read: with no limit hit, two leaves list each slot twice.
    let (_, two) = scan_reads(xfs_v5_with_inode_leaves(2), &fs::DEFAULT_METADATA_LIMITS);
    let (_, one) = scan_reads(xfs_v5_with_inode_leaves(1), &fs::DEFAULT_METADATA_LIMITS);
    assert_eq!(two.scan.mft_scanned, 2 * one.scan.mft_scanned);
    // At a cap of one candidate the walk ends in the first leaf, so 64
    // leaves cost what two do.
    let capped = fs::MetadataLimits {
        max_candidates: 1,
        ..fs::DEFAULT_METADATA_LIMITS
    };
    let (few, _) = scan_reads(xfs_v5_with_inode_leaves(2), &capped);
    let (many, _) = scan_reads(xfs_v5_with_inode_leaves(64), &capped);
    assert_eq!(many, few, "{many} reads with 64 leaves, {few} with 2");
    // A budget of a few blocks ends the walk too, before the leaves.
    let small = fs::MetadataLimits {
        max_mft_scan_bytes: 8 * 4096,
        ..fs::DEFAULT_METADATA_LIMITS
    };
    let (few, _) = scan_reads(xfs_v5_with_inode_leaves(2), &small);
    let (many, _) = scan_reads(xfs_v5_with_inode_leaves(64), &small);
    assert!(many < few + 8, "{many} reads with 64 leaves, {few} with 2");
}

/// D-687: a group whose inode tree cannot be read, or whose AGI cannot, has
/// its free inodes counted as not scanned: from the AGI's free count when
/// the AGI was read, from the superblock's count otherwise.
#[test]
fn d687_a_group_with_an_unreadable_inode_tree_counts_its_free_inodes_as_unscanned() {
    let bytes = image("xfs_v5");
    let be32 =
        |b: &[u8], at: usize| u64::from(u32::from_be_bytes(b[at..at + 4].try_into().unwrap()));
    let group0_free = be32(&bytes, 1024 + 28);
    assert!(group0_free > 1);
    let clean = scan_with(bytes.clone(), &fs::DEFAULT_METADATA_LIMITS);
    assert_eq!(clean.scan.mft_unscanned, 0, "{:?}", clean.scan);
    // Group 0's inode tree is one leaf at block 3: break its magic.
    let leaf = 3 * 4096;
    assert_eq!(&bytes[leaf..leaf + 4], b"IAB3");
    let mut tree = bytes.clone();
    tree[leaf..leaf + 4].copy_from_slice(b"XXXX");
    let found = scan_with(tree, &fs::DEFAULT_METADATA_LIMITS);
    assert!(found.scan.mft_skipped >= 1, "{:?}", found.scan);
    assert_eq!(found.scan.mft_unscanned, group0_free, "{:?}", found.scan);
    // With the AGI itself broken the group's count is unknown; the
    // superblock's free count less the groups read stands for it.
    let mut agi = bytes;
    agi[1024..1028].copy_from_slice(b"XXXX");
    let found = scan_with(agi, &fs::DEFAULT_METADATA_LIMITS);
    assert!(found.scan.mft_skipped >= 1, "{:?}", found.scan);
    assert_eq!(found.scan.mft_unscanned, group0_free, "{:?}", found.scan);
}

/// The kernel no longer mounts V4 volumes, so `xfs_v4` holds no file deleted
/// through it. A freed V4 inode is staged by hand instead, the way the kernel
/// leaves one: its core says free (mode 0, no extent count) and its literal
/// area still holds the extent record of the file's one block, and `behind`
/// after it. Returns the volume, the inode number and the file's block.
fn v4_with_freed_inode(behind: &[u8]) -> (Vec<u8>, u64, u64) {
    let mut bytes = image("xfs_v4");
    let clean = scan_with(bytes.clone(), &fs::DEFAULT_METADATA_LIMITS);
    assert!(clean.entries.is_empty());
    let block = 4096usize;
    let root = u64::from_be_bytes(bytes[56..64].try_into().unwrap());
    // The root directory opens the volume's one inode chunk; three of its
    // 64 slots are in use, the rest are free.
    let number = root + 8;
    let at = usize::try_from(number).unwrap() * 256;
    assert_eq!(&bytes[at..at + 2], b"IN");
    assert_eq!(bytes[at + 4], 2, "a version 2 inode core");
    assert_eq!(&bytes[at + 2..at + 4], &[0, 0], "a free slot");
    // Block 866 starts the volume's largest free extent (`xfs_v4.free`).
    let data = 866u64;
    let png = common::png_1x1();
    let start = usize::try_from(data).unwrap() * block;
    bytes[start..start + png.len()].copy_from_slice(&png);
    bytes[at + 5] = 2; // extents format, as the kernel leaves a freed inode
    let hi = 0u64; // logical block 0, start block above bit 43 zero
    let lo = (data << 21) | 1;
    bytes[at + 100..at + 108].copy_from_slice(&hi.to_be_bytes());
    bytes[at + 108..at + 116].copy_from_slice(&lo.to_be_bytes());
    bytes[at + 116..at + 116 + behind.len()].copy_from_slice(behind);
    (bytes, number, data)
}

/// D-688: the scan finds a freed V4 inode through the inode tree's free mask
/// and reads it with the V4 inode core (100 bytes, no checksum).
#[test]
fn d688_a_freed_v4_inode_that_kept_its_extent_is_recovered() {
    let (bytes, number, data) = v4_with_freed_inode(&[]);
    let found = scan_with(bytes, &fs::DEFAULT_METADATA_LIMITS);
    assert_eq!(found.entries.len(), 1, "{:?}", found.scan);
    let entry = &found.entries[0];
    assert_eq!(entry.record_number, Some(number));
    assert_eq!(entry.pieces.len(), 1, "{:?}", entry.pieces);
    assert_eq!(entry.pieces[0].kind, MetadataPieceKind::Physical);
    assert_eq!(entry.pieces[0].physical_start, Some(data * 4096));
    assert_eq!(entry.pieces[0].length, 4096);
    assert!(!entry.unsupported);
    assert_eq!(entry.overwritten_clusters, 0, "{:?}", entry.notes);
}

/// D-688: no fixture volume has a sparse inode chunk (`mkfs.xfs` and the
/// kernel allocate whole chunks on a volume this small). One is staged on
/// `xfs_v5`, which has the sparse-inode feature: the top four hole-mask bits
/// of group 0's chunk mark its last 16 slots, all free, as never allocated,
/// and the AGI's free count drops with them. Those slots are not read.
#[test]
fn d688_the_holes_of_a_sparse_inode_chunk_are_not_read() {
    let mut bytes = image("xfs_v5");
    let be32 = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
    assert_ne!(be32(&bytes, 216) & 0x2, 0, "sparse inodes enabled");
    let clean = scan_with(bytes.clone(), &fs::DEFAULT_METADATA_LIMITS);
    let block = 4096usize;
    let leaf = 3 * block;
    assert_eq!(&bytes[leaf..leaf + 4], b"IAB3");
    let record = leaf + 56;
    let first = u64::from(be32(&bytes, record));
    let free = u64::from_be_bytes(bytes[record + 8..record + 16].try_into().unwrap());
    assert_eq!(free >> 48, 0xFFFF, "the last 16 slots are free");
    let free_count = bytes[record + 7];
    assert!(free_count > 16);
    bytes[record + 4..record + 6].copy_from_slice(&0xF000u16.to_be_bytes());
    bytes[record + 6] = 48;
    bytes[record + 7] = free_count - 16;
    bytes[leaf + 52..leaf + 56].fill(0);
    let sum = crc32c(&bytes[leaf..leaf + block]);
    bytes[leaf + 52..leaf + 56].copy_from_slice(&sum.to_le_bytes());
    let agi = 1024;
    let agi_free = be32(&bytes, agi + 28);
    bytes[agi + 28..agi + 32].copy_from_slice(&(agi_free - 16).to_be_bytes());
    bytes[agi + 312..agi + 316].fill(0);
    let sum = crc32c(&bytes[agi..agi + 512]);
    bytes[agi + 312..agi + 316].copy_from_slice(&sum.to_le_bytes());
    let sparse = scan_with(bytes, &fs::DEFAULT_METADATA_LIMITS);
    assert_eq!(sparse.scan.mft_scanned + 16, clean.scan.mft_scanned);
    assert_eq!(sparse.scan.mft_unscanned, 0, "{:?}", sparse.scan);
    let holes = first + 48..first + 64;
    for entry in &sparse.entries {
        let number = entry.record_number.unwrap();
        assert!(!holes.contains(&number), "slot {number} lies in a hole");
    }
    let kept: BTreeSet<_> = clean
        .entries
        .iter()
        .filter_map(|e| e.record_number)
        .filter(|n| !holes.contains(n))
        .collect();
    let now: BTreeSet<_> = sparse
        .entries
        .iter()
        .filter_map(|e| e.record_number)
        .collect();
    assert_eq!(now, kept);
}

// ---------------------------------------------------------------------------
// D-828: inodes in free space.
// ---------------------------------------------------------------------------

/// The files that old inodes in the free space of `bytes` describe; with
/// `all_free` the whole volume is searched as if it were free.
fn orphans(bytes: Vec<u8>, all_free: bool) -> Vec<(Vec<u8>, fs::DeletedEntry)> {
    let src = MemSource::new(bytes);
    let mut info = fs::detect(&src, src.len(), None, None).unwrap();
    if all_free {
        info.free_extents = vec![lazare::util::Extent {
            offset: 0,
            len: src.len(),
        }];
    }
    let ctx = fs::VolumeCtx {
        source: &src,
        offset: info.offset,
        max_len: info.length,
        partition_index: None,
        partition_type: None,
        reads: Default::default(),
        fat: None,
    };
    let limits = fs::DEFAULT_METADATA_LIMITS;
    let mut found = fs::orphans::Orphans::find(&ctx, &info, &limits).unwrap();
    assert!(!found.stats.full);
    let mut out = Vec::new();
    while let Some(files) = found.next_files().unwrap() {
        out.extend(files.into_iter().map(|e| (file_bytes(&src, &e), e)));
    }
    out
}

#[test]
fn d828_files_from_before_a_format_come_back_from_their_old_inodes() {
    // The volume itself knows nothing about them.
    assert!(recovered("xfs_reformat").is_empty());
    let check = |found: &[(Vec<u8>, fs::DeletedEntry)]| {
        let oracle = deleted_oracle("xfs_reformat");
        assert_eq!(found.len(), oracle.len());
        for (hash, size, name) in oracle {
            let (bytes, entry) = found
                .iter()
                .find(|(_, entry)| entry.name.as_deref() == Some(name.as_str()))
                .unwrap_or_else(|| panic!("{name} missing"));
            assert_eq!((sha(bytes), bytes.len() as u64), (hash, size), "{name}");
            assert!(entry.is_orphan(), "{name}");
            assert_eq!(entry.overwritten_clusters, 0, "{name}");
            assert!(!entry
                .notes
                .iter()
                .any(|n| n == fs::xfs::NOTE_SIZE_FROM_EXTENTS));
        }
    };
    let bytes = image("xfs_reformat");
    check(&orphans(bytes.clone(), false));

    // A copy of an inode at another place is not that inode.
    let inode = (0..bytes.len())
        .step_by(512)
        .find(|&at| {
            bytes[at..].starts_with(b"IN") && bytes[at + 56..at + 64] == 2396u64.to_be_bytes()
        })
        .expect("the inode of small.png");
    let mut moved = bytes;
    moved.copy_within(inode..inode + 512, 0x80_0000);
    check(&orphans(moved, false));
}

/// An inode that was freed before the volume was formatted reads like one
/// that the volume still has.
#[test]
fn d828_a_freed_inode_in_free_space_is_read_like_one_the_volume_has() {
    let key = |(bytes, entry): (Vec<u8>, fs::DeletedEntry)| (entry.name, sha(&bytes));
    for name in ["xfs_v5", "xfs_frag"] {
        let expected: BTreeSet<_> = recovered(name).into_iter().map(key).collect();
        assert_eq!(expected.len(), 4, "{name}");
        let found: BTreeSet<_> = orphans(image(name), true)
            .into_iter()
            .filter(|(_, e)| e.notes.iter().any(|n| n == fs::xfs::NOTE_SIZE_FROM_EXTENTS))
            .map(key)
            .collect();
        assert_eq!(found, expected, "{name}");
    }
    // Version 4 inodes do not say which file system they belong to.
    assert!(orphans(image("xfs_v4"), true).is_empty());
}

// ---------------------------------------------------------------------------
// D-835: where the extent list of a freed inode ends.
// ---------------------------------------------------------------------------

fn extent_record(logical: u64, start: u64, len: u64) -> [u8; 16] {
    let hi = (logical << 9) | (start >> 43);
    let lo = (start << 21) | len;
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&hi.to_be_bytes());
    out[8..].copy_from_slice(&lo.to_be_bytes());
    out
}

/// `xfs_nrext64` with the extent list of the deleted `frag.png` changed. The
/// kernel left one record of 15 blocks and, at byte 192 of the literal area,
/// the attribute fork. The same blocks are now named by `records` records, and
/// `behind` follows them.
fn frag_with_list(records: u64, behind: &[u8]) -> Vec<u8> {
    let mut bytes = image("xfs_nrext64");
    let (_, entry) = recovered("xfs_nrext64")
        .into_iter()
        .find(|(_, e)| e.name.as_deref() == Some("frag.png"))
        .unwrap();
    let at = usize::try_from(entry.record_offset.unwrap()).unwrap();
    let inode = &mut bytes[at..at + 512];
    assert_eq!(&inode[2..4], &[0, 0], "a freed inode");
    let literal = 176;
    assert_eq!(
        &inode[literal + 192..literal + 208],
        b"\x00\x10\x01\x00\x03\x06\x00taglazare",
        "one attribute of 3 + 6 bytes"
    );
    let first = u64::from_be_bytes(inode[literal + 8..literal + 16].try_into().unwrap());
    let (start, blocks) = (first >> 21, first & 0x1F_FFFF);
    assert_eq!(blocks, 15);
    let mut list = Vec::new();
    for i in 0..records {
        let len = if i + 1 == records { blocks - i } else { 1 };
        list.extend(extent_record(i, start + i, len));
    }
    list.extend_from_slice(behind);
    inode[literal..literal + list.len()].copy_from_slice(&list);
    inode[100..104].fill(0);
    let sum = crc32c(inode);
    inode[100..104].copy_from_slice(&sum.to_le_bytes());
    bytes
}

fn incomplete(entry: &fs::DeletedEntry) -> bool {
    entry
        .notes
        .iter()
        .any(|n| n == fs::xfs::NOTE_MAP_INCOMPLETE)
}

/// Both passes over freed inodes give `frag.png` back, and call its map whole.
fn frag_comes_back(bytes: Vec<u8>, case: &str) {
    let (want, size, _) = deleted_oracle("xfs_nrext64")
        .into_iter()
        .find(|(_, _, name)| name == "frag.png")
        .unwrap();
    let size = usize::try_from(size).unwrap();
    for (pass, found) in [
        ("metadata", recovered_from(bytes.clone())),
        ("orphans", orphans(bytes, true)),
    ] {
        let (content, entry) = found
            .iter()
            .find(|(_, e)| e.name.as_deref() == Some("frag.png"))
            .unwrap_or_else(|| panic!("{case}, {pass}: not found"));
        assert_eq!(content.len(), 15 * 4096, "{case}, {pass}");
        assert_eq!(sha(&content[..size]), want, "{case}, {pass}");
        assert!(!incomplete(entry), "{case}, {pass}: {:?}", entry.notes);
    }
}

#[test]
fn d835_a_list_that_fills_the_data_fork_is_whole() {
    frag_comes_back(frag_with_list(1, &[]), "as the kernel left it");
    // Twelve records reach the attribute fork, with no empty one between.
    frag_comes_back(frag_with_list(12, &[]), "a full data fork");
}

/// An inode is used again and again, and a new list covers only the start of
/// what was there before.
#[test]
fn d835_a_list_in_front_of_what_an_earlier_file_left_is_whole() {
    let link = b"folder/another folder/a file.txt";
    frag_comes_back(frag_with_list(1, link), "the target of a link");
    // Blocks 2 to 4 of a file cannot follow its blocks 0 to 14.
    let older = [extent_record(2, 40, 3), extent_record(9, 50, 1)].concat();
    frag_comes_back(frag_with_list(1, &older), "the records of a file");
}

#[test]
fn d835_a_list_over_the_limit_is_not_whole() {
    let limits = fs::MetadataLimits {
        max_runlist_entries: 4,
        ..fs::DEFAULT_METADATA_LIMITS
    };
    let found = scan_with(frag_with_list(12, &[]), &limits);
    let entry = found
        .entries
        .iter()
        .find(|e| e.name.as_deref() == Some("frag.png"))
        .unwrap();
    assert!(incomplete(entry), "{:?}", entry.notes);
    // The limit is the length of the list itself.
    let limits = fs::MetadataLimits {
        max_runlist_entries: 12,
        ..limits
    };
    let found = scan_with(frag_with_list(12, &[]), &limits);
    assert!(!found.entries.iter().any(incomplete));
}

/// A version 4 inode has no checksum, so what follows its list can be a
/// damaged record as well.
#[test]
fn d835_bytes_behind_the_list_of_a_v4_inode_leave_it_in_doubt() {
    let (bytes, ..) = v4_with_freed_inode(b"folder/another folder/a file.txt");
    let found = scan_with(bytes, &fs::DEFAULT_METADATA_LIMITS);
    assert_eq!(found.entries.len(), 1);
    assert!(incomplete(&found.entries[0]));
}
