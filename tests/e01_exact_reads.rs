//! H-49: the E01 reader must request the exact stored chunk extent and the
//! chunk cache must be sized from `--max-memory` and shared with the budget.
//!
//! The fixtures are built in memory (no external imaging tool): compressed and
//! stored chunks, a short final chunk and a one-chunk image.  The differential
//! test compares seeded `(offset, len)` reads with the raw twin; the counting
//! test records the bytes the reader asks the segment for.  Before H-49 the
//! reader asked for 32 KiB per compressed chunk whatever its stored length, so
//! a 256 KiB image produced megabytes of container reads.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use lazare::image::E01Image;
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanOptions};
use lazare::signatures::FileType;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const CHUNK: usize = 4096;

fn le32(buf: &mut [u8], off: usize, value: u32) {
    buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn le64(buf: &mut [u8], off: usize, value: u64) {
    buf[off..off + 8].copy_from_slice(&value.to_le_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in data {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn descriptor(out: &mut Vec<u8>, name: &str) -> usize {
    let pos = out.len();
    let mut desc = [0u8; 76];
    desc[..name.len()].copy_from_slice(name.as_bytes());
    out.extend_from_slice(&desc);
    pos
}

fn patch(out: &mut [u8], pos: usize, next: u64, size: u64) {
    out[pos + 16..pos + 24].copy_from_slice(&next.to_le_bytes());
    out[pos + 24..pos + 32].copy_from_slice(&size.to_le_bytes());
}

/// Deterministic bytes with a moderate compression ratio (not all one value,
/// so the compressed extent is a meaningful part of the container file).
fn chunk_bytes(index: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((index * 97 + i * 31 + (i >> 3) * 7) % 251) as u8)
        .collect()
}

fn build_e01(dir: &Path, name: &str, payloads: &[Vec<u8>], compressed: bool) -> PathBuf {
    let order: Vec<usize> = (0..payloads.len()).collect();
    build_e01_stored(dir, name, payloads, compressed, &order)
}

/// [`build_e01`] with the chunks stored in the given `order`.
fn build_e01_stored(
    dir: &Path,
    name: &str,
    payloads: &[Vec<u8>],
    compressed: bool,
    order: &[usize],
) -> PathBuf {
    let path = dir.join(name);
    let total: usize = payloads.iter().map(Vec::len).sum();
    assert_eq!(
        total % 512,
        0,
        "fixture media length must be sector aligned"
    );
    let mut out = Vec::new();
    out.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");

    let volume_desc = descriptor(&mut out, "volume");
    let mut volume = vec![0u8; 1052];
    le32(&mut volume, 8, (CHUNK / 512) as u32);
    le32(&mut volume, 12, 512);
    le64(&mut volume, 16, (total / 512) as u64);
    out.extend_from_slice(&volume);
    let sectors_desc = out.len() as u64;
    patch(
        &mut out,
        volume_desc,
        sectors_desc,
        76 + volume.len() as u64,
    );

    let sectors_desc = descriptor(&mut out, "sectors");
    let sectors_data = out.len();
    let mut offsets = vec![0u32; payloads.len()];
    for &index in order {
        let payload = &payloads[index];
        offsets[index] = out.len() as u32;
        if compressed {
            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
            encoder.write_all(payload).unwrap();
            out.extend_from_slice(&encoder.finish().unwrap());
        } else {
            out.extend_from_slice(payload);
            out.extend_from_slice(&adler32(payload).to_le_bytes());
        }
    }
    let sectors_end = out.len();
    patch(
        &mut out,
        sectors_desc,
        sectors_end as u64,
        (sectors_end - sectors_data) as u64,
    );

    let table_desc = descriptor(&mut out, "table");
    let table_data = out.len();
    out.extend_from_slice(&(payloads.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 20]);
    for offset in &offsets {
        let entry = if compressed {
            0x8000_0000 | *offset
        } else {
            *offset
        };
        out.extend_from_slice(&entry.to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 4]);
    let table_end = out.len();
    patch(
        &mut out,
        table_desc,
        table_end as u64,
        (table_end - table_data) as u64,
    );

    let done_desc = descriptor(&mut out, "done");
    patch(&mut out, done_desc, done_desc as u64, 0);

    fs::write(&path, &out).unwrap();
    path
}

fn full_chunks(count: usize, last: usize) -> Vec<Vec<u8>> {
    (0..count)
        .map(|index| {
            let len = if index + 1 == count { last } else { CHUNK };
            chunk_bytes(index, len)
        })
        .collect()
}

fn tmp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lazare_h49_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Seeded sample of `(offset, len)` pairs; the low bits of a 64-bit LCG are
/// weak, so take the high half for the range reduction.
fn sample_pairs(total: usize, count: usize) -> Vec<(usize, usize)> {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 32) as usize
    };
    let mut pairs = Vec::with_capacity(count);
    for _ in 0..count {
        let offset = next() % total;
        let len = 1 + next() % (total - offset);
        pairs.push((offset, len));
    }
    pairs
}

fn differential(name: &str, payloads: Vec<Vec<u8>>, compressed: bool) {
    let dir = tmp_dir(name);
    let path = build_e01(&dir, "image.E01", &payloads, compressed);
    let image = E01Image::open(&path).expect("open E01 fixture");
    let raw: Vec<u8> = payloads.concat();
    assert_eq!(image.len(), raw.len() as u64);
    for (offset, len) in sample_pairs(raw.len(), 200) {
        let mut buf = vec![0u8; len];
        let n = image.read_at(offset as u64, &mut buf).expect("read_at");
        assert_eq!(n, len, "short read at {offset}+{len} ({name})");
        assert_eq!(
            &buf,
            &raw[offset..offset + len],
            "differential at {offset}+{len} ({name})"
        );
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn seeded_reads_match_the_raw_twin_for_every_chunk_shape() {
    differential("compressed_short", full_chunks(3, 1024), true);
    differential("stored_short", full_chunks(3, 512), false);
    differential("compressed_single", vec![chunk_bytes(0, CHUNK)], true);
    differential("stored_single", vec![chunk_bytes(0, CHUNK)], false);
}

fn scan_fixture(image: &E01Image, dir: &Path, threads: usize) -> u64 {
    let opts = ScanOptions {
        types: vec![FileType::Jpeg],
        mode: ScanMode::Raw,
        threads,
        max_memory: 64 * 1024 * 1024,
        chunk_size: 64 * 1024,
        ..ScanOptions::default()
    };
    let regions = Default::default();
    let input = ScanInput {
        source: image,
        image: "exact.E01",
        image_identity: None,
        image_len: image.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir,
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let report = run_scan(&input, &opts, &ScanContext::default()).expect("scan E01 fixture");
    assert_eq!(report.stats.candidates, 0, "fixture has no headers");
    image.container_read_bytes()
}

#[test]
fn compressed_chunks_are_read_once_at_their_stored_extent() {
    let dir = tmp_dir("compressed");
    let payloads = full_chunks(64, CHUNK);
    let path = build_e01(&dir, "image.E01", &payloads, true);
    let container = fs::metadata(&path).unwrap().len();
    let image = E01Image::open(&path).expect("open E01 fixture");
    assert_eq!(image.container_read_bytes(), 0);

    let read = scan_fixture(&image, &dir.join("out"), 1);
    assert!(
        read <= container,
        "read {read} bytes from a {container}-byte container; exact reads must stay within it"
    );
    assert_eq!(image.len(), (64 * CHUNK) as u64);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn scan_sizes_the_chunk_cache_from_max_memory() {
    let dir = tmp_dir("cache");
    let path = build_e01(&dir, "image.E01", &full_chunks(64, CHUNK), true);
    let image = E01Image::open(&path).expect("open E01 fixture");
    // One thread, 64 MiB: min(2 * 1 * 4 MiB, 64 MiB / 4) = 8 MiB.
    assert_eq!(
        image.cache_bytes(),
        256 * 1024,
        "default cache is unchanged"
    );
    let before = scan_fixture(&image, &dir.join("out"), 1);
    assert_eq!(image.cache_bytes(), 8 * 1024 * 1024);
    // The whole 256 KiB fixture fits in the resized cache: a second pass over
    // it must not touch the container at all.
    let mut buf = vec![0u8; 64 * 1024];
    let n = image.read_at(0, &mut buf).expect("cached read");
    assert_eq!(n, buf.len());
    assert_eq!(
        image.container_read_bytes(),
        before,
        "a cached chunk must not be read from the container again"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stored_chunks_read_payload_and_checksum_once() {
    let dir = tmp_dir("stored");
    let path = build_e01(&dir, "image.E01", &full_chunks(16, CHUNK), false);
    let image = E01Image::open(&path).expect("open E01 fixture");
    let mut buf = vec![0u8; 16 * CHUNK];
    let n = image.read_at(0, &mut buf).expect("read stored image");
    assert_eq!(n, buf.len());
    for index in 0..16 {
        assert_eq!(
            &buf[index * CHUNK..(index + 1) * CHUNK],
            chunk_bytes(index, CHUNK).as_slice()
        );
    }
    assert_eq!(
        image.container_read_bytes(),
        (16 * (CHUNK + 4)) as u64,
        "each stored chunk is one payload+checksum read"
    );
    fs::remove_dir_all(&dir).unwrap();
}

/// D-803: a table may list its chunks in another order than they are stored.
/// Each chunk still ends where the next one in the file starts.
#[test]
fn d803_chunks_stored_out_of_order_are_read_exactly() {
    let dir = tmp_dir("order");
    let payloads = full_chunks(16, CHUNK);
    let order: Vec<usize> = (0..16).map(|i| (i * 7 + 3) % 16).collect();
    let mut sizes = Vec::new();
    for (name, compressed) in [("stored.E01", false), ("deflated.E01", true)] {
        let straight = build_e01(&dir, &format!("straight-{name}"), &payloads, compressed);
        let mixed = build_e01_stored(&dir, name, &payloads, compressed, &order);
        for path in [straight, mixed] {
            let image = E01Image::open(&path).expect("open E01 fixture");
            let mut buf = vec![0u8; 16 * CHUNK];
            assert_eq!(image.read_at(0, &mut buf).expect("read"), buf.len());
            assert!(buf == payloads.concat(), "{}", path.display());
            sizes.push(image.container_read_bytes());
        }
    }
    assert_eq!(sizes[0], (16 * (CHUNK + 4)) as u64);
    assert_eq!((sizes[0], sizes[2]), (sizes[1], sizes[3]));
    fs::remove_dir_all(&dir).unwrap();
}

/// D-307: the chunk table and each reader's inflate buffers are reported so
/// the scan can charge them to `--max-memory`, and the per-reader share is
/// small enough that many threads fit a small limit.
#[test]
fn d307_reader_buffers_and_chunk_table_are_reported() {
    let dir = tmp_dir("d307");
    let path = build_e01(&dir, "image.E01", &full_chunks(8, CHUNK), true);
    let image = E01Image::open(&path).unwrap();
    let one = image.retained_bytes(1);
    let nine = image.retained_bytes(9);
    assert!(one > 0);
    let per_reader = (nine - one) / 8;
    assert!(per_reader >= CHUNK as u64, "{per_reader}");
    assert!(per_reader <= 512 * 1024, "{per_reader}");
    let _ = fs::remove_dir_all(&dir);
}

/// D-640: table entries that share one stored offset each got the whole
/// distance to the next distinct start as their stored length, and a stream
/// of empty stored blocks kept the inflater consuming input with no output,
/// so every duplicate re-read the whole extent (entries x extent bytes). Each
/// chunk now consumes at most what a real encoder needs for its output.
#[test]
fn d640_duplicate_table_entries_do_not_reread_a_crafted_extent() {
    const ENTRIES: usize = 32;
    const EXTENT: usize = 1 << 20;
    let dir = tmp_dir("d640_duplicates");
    let path = dir.join("dup.E01");
    let mut out = Vec::new();
    out.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");

    let volume_desc = descriptor(&mut out, "volume");
    let mut volume = vec![0u8; 1052];
    le32(&mut volume, 8, (CHUNK / 512) as u32);
    le32(&mut volume, 12, 512);
    le64(&mut volume, 16, (ENTRIES * CHUNK / 512) as u64);
    out.extend_from_slice(&volume);
    let sectors_desc_at = out.len() as u64;
    patch(
        &mut out,
        volume_desc,
        sectors_desc_at,
        76 + volume.len() as u64,
    );

    let sectors_desc = descriptor(&mut out, "sectors");
    let sectors_data = out.len();
    // A zlib header, then non-final empty stored blocks (BFINAL=0, BTYPE=00,
    // LEN=0, NLEN=0xffff): valid deflate that never produces a byte.
    out.extend_from_slice(&[0x78, 0x01]);
    while out.len() - sectors_data < EXTENT {
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
    }
    let sectors_end = out.len();
    patch(
        &mut out,
        sectors_desc,
        sectors_end as u64,
        (sectors_end - sectors_data) as u64,
    );

    let table_desc = descriptor(&mut out, "table");
    let table_data = out.len();
    out.extend_from_slice(&(ENTRIES as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 20]);
    for _ in 0..ENTRIES {
        out.extend_from_slice(&(0x8000_0000 | sectors_data as u32).to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 4]);
    let table_end = out.len();
    patch(
        &mut out,
        table_desc,
        table_end as u64,
        (table_end - table_data) as u64,
    );
    let done_desc = descriptor(&mut out, "done");
    patch(&mut out, done_desc, done_desc as u64, 0);
    fs::write(&path, &out).unwrap();

    let image = E01Image::open(&path).expect("open E01 fixture");
    let mut buf = vec![0xAAu8; ENTRIES * CHUNK];
    let n = image.read_at(0, &mut buf).expect("zero-filled read");
    assert_eq!(n, buf.len());
    assert!(buf.iter().all(|b| *b == 0), "short chunks are zero-filled");
    let read = image.container_read_bytes();
    // Each chunk may read at most twice its output plus 4 KiB (rounded up to
    // the 64 KiB read window); before the cap each read the whole extent.
    let bound = (ENTRIES * 64 * 1024) as u64;
    assert!(
        read <= bound,
        "read {read} bytes for {ENTRIES} duplicate entries (bound {bound}, extent {EXTENT})"
    );
    fs::remove_dir_all(&dir).unwrap();
}
