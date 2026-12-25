//! H-11 / H-22: hostile E01 headers, bounded chunks and read-error handling.
//!
//! Fixtures are built in memory so no external imaging tool is required.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::JPEG_1X1;
use lazare::io::{open_image, InputFormat};

fn tmp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lazare_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn le16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
fn le32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn le64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn name16(s: &[u8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[..s.len().min(16)].copy_from_slice(&s[..s.len().min(16)]);
    out
}

/// Append a section descriptor with an explicit link to the next one.
fn section(buf: &mut Vec<u8>, name: &[u8; 16], link: u64, data: &[u8]) {
    let mut desc = [0u8; 76];
    desc[..16].copy_from_slice(name);
    le64(&mut desc, 16, link);
    le64(&mut desc, 24, 76 + data.len() as u64);
    buf.extend_from_slice(&desc);
    buf.extend_from_slice(data);
}

/// Build an E01 declaring a 64 GiB chunk (`sectors_per_chunk = 2^27`,
/// `bytes_per_sector = 512`) with one tiny compressed data chunk (H-11).
fn hostile_chunk_e01(dir: &Path) -> PathBuf {
    let path = dir.join("hostile.E01");
    let mut buf = Vec::new();
    buf.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");
    le16(&mut buf, 9, 1);
    le16(&mut buf, 11, 0);

    let off_volume = 13u64;
    let off_table = off_volume + 76 + 24;
    let off_done = off_table + 76 + 28;

    let mut vol = [0u8; 24];
    le32(&mut vol, 8, 1 << 27);
    le32(&mut vol, 12, 512);
    le64(&mut vol, 16, 1 << 27);
    section(&mut buf, &name16(b"volume"), off_table, &vol);

    let mut table = vec![0u8; 28];
    le32(&mut table, 0, 1);
    le64(&mut table, 8, 0);
    section(&mut buf, &name16(b"table"), off_done, &table);
    section(&mut buf, &name16(b"done"), 0, &[]);
    fs::write(&path, &buf).unwrap();
    path
}

/// H-11: a crafted E01 must be rejected with a typed error, not abort the
/// process with a giant allocation.
#[test]
fn hostile_chunk_size_is_rejected() {
    let dir = tmp_dir("h11");
    let path = hostile_chunk_e01(&dir);
    let start = std::time::Instant::now();
    let result = open_image(&path, InputFormat::E01);
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    match result {
        Ok(_) => panic!("64 GiB chunk must be rejected"),
        Err(e) => {
            let msg = e.to_string().to_lowercase();
            assert!(
                msg.contains("chunk") || msg.contains("limit") || msg.contains("size"),
                "unexpected error: {e}"
            );
        }
    }
}

/// H-22: a partial final chunk must not cause "cannot decompress EWF chunk".
#[test]
fn partial_final_chunk_is_tolerated() {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    let dir = tmp_dir("h22_e01");
    let path = dir.join("partial.E01");
    let chunk_size = 4096usize;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&[0x41u8].repeat(chunk_size)).unwrap();
    let chunk1 = enc.finish().unwrap();
    // Deliberately short final chunk (only 100 of 4096 bytes).
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&[0x42u8].repeat(100)).unwrap();
    let chunk2 = enc.finish().unwrap();

    let head = 13u64;
    let off_volume = head;
    let c1_off = off_volume + 76 + 24;
    let c2_off = c1_off + chunk1.len() as u64;
    let off_table = c2_off + chunk2.len() as u64;
    let off_done = off_table + 76 + 32;

    let mut buf = Vec::new();
    buf.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");
    le16(&mut buf, 9, 1);
    le16(&mut buf, 11, 0);

    let mut vol = [0u8; 24];
    le32(&mut vol, 8, (chunk_size / 512) as u32);
    le32(&mut vol, 12, 512);
    le64(&mut vol, 16, (chunk_size * 2 / 512) as u64);
    section(&mut buf, &name16(b"volume"), off_table, &vol);
    buf.extend_from_slice(&chunk1);
    buf.extend_from_slice(&chunk2);

    let mut table = vec![0u8; 32];
    le32(&mut table, 0, 2);
    le64(&mut table, 8, 0);
    le32(&mut table, 24, 0x8000_0000 | (c1_off as u32));
    le32(&mut table, 28, 0x8000_0000 | (c2_off as u32));
    section(&mut buf, &name16(b"table"), off_done, &table);
    section(&mut buf, &name16(b"done"), 0, &[]);
    fs::write(&path, &buf).unwrap();

    let image = open_image(&path, InputFormat::E01).expect("open partial E01");
    let mut out = vec![0u8; 16];
    let n = image
        .source
        .read_at(chunk_size as u64 + 200, &mut out)
        .expect("partial chunk read");
    assert_eq!(n, 16);
    assert!(
        out.iter().all(|b| *b == 0),
        "short chunk tail must be zero-filled"
    );
}

/// Build a three-chunk compressed E01 whose final chunk is a complete zlib
/// stream that inflates to only half of the declared chunk size (H-36).
fn short_compressed_chunk_e01(dir: &Path) -> PathBuf {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    const CHUNK: usize = 32768;
    fn compress(data: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    let chunks = [
        compress(&vec![0x41u8; CHUNK]),
        compress(&vec![0x42u8; CHUNK]),
        compress(&vec![0x43u8; CHUNK / 2]),
    ];

    let mut buf = Vec::new();
    buf.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");
    le16(&mut buf, 9, 1);
    le16(&mut buf, 11, 0);

    let volume_data = 13 + 76;
    let sectors_desc = volume_data + 24;
    let sectors_data = sectors_desc + 76;
    let table_desc = sectors_data + chunks.iter().map(Vec::len).sum::<usize>();
    let table_data = table_desc + 76;
    let done_desc = table_data + 24 + 3 * 4;

    let mut vol = [0u8; 24];
    le32(&mut vol, 8, (CHUNK / 512) as u32);
    le32(&mut vol, 12, 512);
    le64(&mut vol, 16, (CHUNK * 3 / 512) as u64);
    section(&mut buf, &name16(b"volume"), sectors_desc as u64, &vol);
    assert_eq!(buf.len(), sectors_desc);

    let sectors_len = chunks.iter().map(Vec::len).sum::<usize>();
    let mut sectors = [0u8; 76];
    sectors[..7].copy_from_slice(b"sectors");
    sectors[16..24].copy_from_slice(&(table_desc as u64).to_le_bytes());
    sectors[24..32].copy_from_slice(&(sectors_len as u64).to_le_bytes());
    buf.extend_from_slice(&sectors);
    assert_eq!(buf.len(), sectors_data);

    let mut offsets = Vec::new();
    for chunk in &chunks {
        offsets.push(buf.len() as u32);
        buf.extend_from_slice(chunk);
    }
    assert_eq!(buf.len(), table_desc);

    let mut table = vec![0u8; 24];
    le32(&mut table, 0, 3);
    le64(&mut table, 8, 0);
    for offset in offsets {
        table.extend_from_slice(&(0x8000_0000 | offset).to_le_bytes());
    }
    section(&mut buf, &name16(b"table"), done_desc as u64, &table);
    assert_eq!(buf.len(), done_desc);
    section(&mut buf, &name16(b"done"), 0, &[]);

    let path = dir.join("short-zlib.E01");
    fs::write(&path, &buf).unwrap();
    path
}

/// H-36: a compressed E01 chunk that ends early records its unreadable tail
/// and exits 3 under the default policy.
#[test]
fn short_compressed_chunk_records_the_unreadable_tail() {
    let dir = tmp_dir("h36_e01_short");
    let image = short_compressed_chunk_e01(&dir);
    let output = dir.join("out");
    let report = dir.join("report.json");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "--input-format",
            "e01",
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--quiet",
            "--json-report",
            report.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(3), "expected incomplete-run exit code");

    let value: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    let warnings = value["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "UNREADABLE_REGION"),
        "missing UNREADABLE_REGION warning: {warnings:?}"
    );
    let regions = value["unreadable_regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "unexpected regions: {regions:?}");
    assert_eq!(regions[0]["offset"], 65_536 + 16_384);
    assert_eq!(regions[0]["len"], 16_384);
    assert_eq!(regions[0]["reason"], "EWF compressed chunk ended early");
    assert!(
        regions[0]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("16384 of 32768"),
        "missing detail: {}",
        regions[0]
    );
}

/// H-36: the same short stream is an error under `--on-read-error abort`.
#[test]
fn short_compressed_chunk_aborts_when_asked() {
    let dir = tmp_dir("h36_e01_short_abort");
    let image = short_compressed_chunk_e01(&dir);
    let output = dir.join("out");
    let report = dir.join("report.json");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "--input-format",
            "e01",
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--on-read-error",
            "abort",
            "--quiet",
            "--json-report",
            report.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1), "expected abort exit code");

    let value: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    let warnings = value["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "READ_ABORTED"),
        "missing READ_ABORTED warning: {warnings:?}"
    );
    let regions = value["unreadable_regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "unexpected regions: {regions:?}");
    assert_eq!(regions[0]["offset"], 65_536 + 16_384);
    assert_eq!(regions[0]["len"], 16_384);
}

/// Chunk size of [`e01_with_damaged_chunk`].
const CHUNK: usize = 4096;

/// Build a two-chunk uncompressed E01 whose first chunk contains a JPEG that
/// crosses into the second chunk.  Corrupting the second chunk forces a
/// checksum mismatch while leaving the JPEG header intact.
fn damaged_chunk_e01(dir: &Path) -> PathBuf {
    let mut data = vec![0u8; CHUNK * 2];
    data[CHUNK - 100..CHUNK - 100 + JPEG_1X1.len()].copy_from_slice(JPEG_1X1);
    e01_with_damaged_chunk(dir, &data, 1)
}

/// Write `data` as an uncompressed E01 and damage the chunk of that number.
fn e01_with_damaged_chunk(dir: &Path, data: &[u8], damaged: usize) -> PathBuf {
    fn descriptor(out: &mut Vec<u8>, kind: &str) -> usize {
        let pos = out.len();
        let mut desc = [0u8; 76];
        desc[..kind.len()].copy_from_slice(kind.as_bytes());
        out.extend_from_slice(&desc);
        pos
    }
    fn patch(out: &mut [u8], pos: usize, next: u64, size: u64) {
        out[pos + 16..pos + 24].copy_from_slice(&next.to_le_bytes());
        out[pos + 24..pos + 32].copy_from_slice(&size.to_le_bytes());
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

    let mut out = Vec::new();
    out.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");
    let volume_desc = descriptor(&mut out, "volume");
    let mut volume = vec![0u8; 1052];
    le32(&mut volume, 8, (CHUNK / 512) as u32);
    le32(&mut volume, 12, 512);
    le64(&mut volume, 16, (data.len() / 512) as u64);
    out.extend_from_slice(&volume);
    let next = out.len() as u64;
    patch(&mut out, volume_desc, next, 76 + 1052);

    let sectors_desc = descriptor(&mut out, "sectors");
    let sectors_data = out.len();
    let mut offsets = Vec::new();
    for chunk in data.chunks(CHUNK) {
        offsets.push((out.len() as u32, false));
        out.extend_from_slice(chunk);
        out.extend_from_slice(&adler32(chunk).to_le_bytes());
    }
    let next = out.len() as u64;
    patch(
        &mut out,
        sectors_desc,
        next,
        (next as usize - sectors_data) as u64,
    );

    let table_desc = descriptor(&mut out, "table");
    let table_data = out.len();
    out.extend_from_slice(&(offsets.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 20]);
    for (offset, _) in &offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    out.extend_from_slice(&[0u8; 4]);
    let next = out.len() as u64;
    patch(
        &mut out,
        table_desc,
        next,
        (next as usize - table_data) as u64,
    );

    let done_desc = descriptor(&mut out, "done");
    patch(&mut out, done_desc, done_desc as u64, 0);

    // Flip one byte in the chunk without updating its checksum.
    out[offsets[damaged].0 as usize + 96] ^= 0xff;

    let path = dir.join("damaged.E01");
    fs::write(&path, &out).unwrap();
    path
}

/// H-22: a damaged E01 chunk produces a coded warning, a report region and a
/// non-verified label on any output that overlaps the unreadable bytes.
#[test]
fn damaged_chunk_is_reported_and_outputs_are_not_verified() {
    let dir = tmp_dir("h22_report");
    let image = damaged_chunk_e01(&dir);
    let output = dir.join("out");
    let report = dir.join("report.json");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "--input-format",
            "e01",
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--quiet",
            "--json-report",
            report.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(3), "expected incomplete-run exit code");

    let value: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    let warnings = value["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "UNREADABLE_REGION"),
        "missing UNREADABLE_REGION warning: {warnings:?}"
    );
    let regions = value["unreadable_regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "unexpected regions: {regions:?}");
    assert_eq!(regions[0]["offset"], 4096);
    assert_eq!(regions[0]["len"], 4096);

    for file in value["files"].as_array().unwrap() {
        assert_ne!(
            file["validation"], "decoded",
            "unreadable bytes became evidence"
        );
        assert!(
            file["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap_or_default().contains("unreadable region")),
            "missing overlap note: {file}"
        );
    }
}

/// H-22: `abort` must stop with exit 1 while still leaving a partial report.
#[test]
fn abort_writes_partial_report_and_exits_one() {
    let dir = tmp_dir("h22_abort");
    let image = damaged_chunk_e01(&dir);
    let output = dir.join("out");
    let report = dir.join("report.json");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "--input-format",
            "e01",
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--on-read-error",
            "abort",
            "--quiet",
            "--json-report",
            report.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1), "expected abort exit code");

    let bytes = fs::read(&report).expect("abort must write a partial report");
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["schema_version"], 2, "partial report uses schema 2");
    let warnings = value["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "READ_ABORTED"),
        "missing READ_ABORTED warning: {warnings:?}"
    );
    let regions = value["unreadable_regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "unexpected regions: {regions:?}");
    assert_eq!(regions[0]["offset"], 4096);
    assert_eq!(regions[0]["len"], 4096);
}

/// A `--signatures` file whose header is nowhere in the test images.
const CUSTOM_SIGNATURE: &str = r#"[[signature]]
name = "absent"
extension = "bin"
header = "01 02 03 04"
max-size = 64
"#;

/// D-805: with `--resume` the first pass over all the data is the search for
/// custom signatures, after the carve has written files. A damaged chunk ends
/// it: the report lists those files and still says `READ_ABORTED`.
#[test]
fn d805_an_abort_after_files_were_written_lists_them() {
    let dir = tmp_dir("d805_abort");
    let mut data = vec![0u8; CHUNK * 256];
    for number in 1..=8 {
        let at = number * 8 * CHUNK;
        data[at..at + JPEG_1X1.len()].copy_from_slice(JPEG_1X1);
    }
    // The fingerprint of the session does not read this chunk.
    let image = e01_with_damaged_chunk(&dir, &data, 102);
    let session = dir.join("session.json");
    let signatures = dir.join("signatures.toml");
    fs::write(&signatures, CUSTOM_SIGNATURE).unwrap();
    let run = |name: &str, args: &[&str]| {
        let report = dir.join(format!("{name}.json"));
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
            .args(["scan", image.to_str().unwrap(), "--mode", "raw", "--no-fs"])
            .args(["--threads", "1", "--min-size", "1", "--quiet"])
            .args(["--json-report", report.to_str().unwrap()])
            .args(["-o", dir.join(name).to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        let bytes = fs::read(&report).unwrap_or_else(|_| panic!("no report: {output:?}"));
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (output.status.code(), value)
    };
    let (code, full) = run("full", &["--save-session", session.to_str().unwrap()]);
    assert_eq!(code, Some(3), "{}", full["warnings"]);
    assert_eq!(full["files"].as_array().unwrap().len(), 8);

    let resume = ["--resume", session.to_str().unwrap()];
    let custom = ["--signatures", signatures.to_str().unwrap()];
    let abort = ["--on-read-error", "abort"];
    let (code, aborted) = run("aborted", &[resume, custom, abort].concat());
    assert_eq!(code, Some(1), "{}", aborted["warnings"]);
    for expected in ["READ_ABORTED", "SCAN_FAILED", "UNREADABLE_REGION"] {
        let mut warnings = aborted["warnings"].as_array().unwrap().iter();
        assert!(
            warnings.any(|w| w["code"] == expected),
            "missing {expected}: {}",
            aborted["warnings"]
        );
    }
    assert_eq!(aborted["files"], full["files"]);
    assert_eq!(fs::read_dir(dir.join("aborted")).unwrap().count(), 8);
}

/// D-182 (M9): an E01 written by `lazare image`, with `damage` applied to its
/// first table section (given the table descriptor's byte offset).
fn damaged_e01(name: &str, damage: impl Fn(&mut Vec<u8>, usize)) -> PathBuf {
    let dir = tmp_dir(name);
    let raw = dir.join("disk.raw");
    let data: Vec<u8> = (0..256 * 1024u32)
        .map(|i| (i / 4096) as u8 ^ (i as u8))
        .collect();
    fs::write(&raw, &data).unwrap();
    let e01 = dir.join("disk.E01");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(["image", raw.to_str().unwrap(), "-o", e01.to_str().unwrap()])
        .args(["--quiet"])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        open_image(&e01, InputFormat::E01).is_ok(),
        "the clean E01 opens"
    );
    let mut bytes = fs::read(&e01).unwrap();
    let table = bytes
        .windows(16)
        .position(|w| w == name16(b"table"))
        .expect("the E01 has a table section");
    damage(&mut bytes, table);
    fs::write(&e01, &bytes).unwrap();
    e01
}

#[test]
fn d182_permuted_table_entries_are_refused() {
    let path = damaged_e01("d182_entries", |bytes, table| {
        let entries = table + 76 + 24;
        let (a, b) = (entries, entries + 4);
        for i in 0..4 {
            bytes.swap(a + i, b + i);
        }
    });
    let err = open_image(&path, InputFormat::E01).err().expect("refused");
    assert!(format!("{err:#}").contains("Adler-32"), "{err:#}");
}

#[test]
fn d182_damaged_section_descriptor_is_refused() {
    let path = damaged_e01("d182_descriptor", |bytes, table| bytes[table + 40] ^= 0x55);
    let err = open_image(&path, InputFormat::E01).err().expect("refused");
    assert!(format!("{err:#}").contains("section descriptor"), "{err:#}");
}

#[test]
fn d182_damaged_table_header_is_refused() {
    let path = damaged_e01("d182_header", |bytes, table| bytes[table + 76 + 16] ^= 0x55);
    let err = open_image(&path, InputFormat::E01).err().expect("refused");
    assert!(format!("{err:#}").contains("table header"), "{err:#}");
}

/// D-239: a zero Adler-32 means "no checksum" only when the segment stores
/// none; zeroing one while the others are stored is refused.
#[test]
fn d239_one_zeroed_checksum_among_stored_ones_is_refused() {
    let path = damaged_e01("d239_mixed", |bytes, table| {
        // The table section descriptor's own Adler-32 is its last 4 bytes.
        bytes[table + 72..table + 76].fill(0);
    });
    let err = open_image(&path, InputFormat::E01).err().expect("refused");
    assert!(
        format!("{err:#}").contains("either stores its checksums"),
        "{err:#}"
    );
}

/// D-240: the `volume` section's data is checked against its Adler-32.
#[test]
fn d240_damaged_volume_section_is_refused() {
    let dir = tmp_dir("d240_volume");
    let raw = dir.join("disk.raw");
    fs::write(&raw, vec![7u8; 64 * 1024]).unwrap();
    let e01 = dir.join("disk.E01");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(["image", raw.to_str().unwrap(), "-o", e01.to_str().unwrap()])
        .args(["--quiet"])
        .status()
        .unwrap();
    assert!(status.success());
    let mut bytes = fs::read(&e01).unwrap();
    let volume = bytes
        .windows(16)
        .position(|w| w == name16(b"volume"))
        .expect("the E01 has a volume section");
    // A reserved byte inside the volume data, after the geometry fields.
    bytes[volume + 76 + 100] ^= 0x55;
    fs::write(&e01, &bytes).unwrap();
    let err = open_image(&e01, InputFormat::E01).err().expect("refused");
    assert!(format!("{err:#}").contains("Adler-32"), "{err:#}");
}

/// D-297: `--json` prints the partial report's summary line when the run
/// aborts on an unreadable range, as it prints the final report's.
#[test]
fn d297_json_lines_are_printed_on_an_abort() {
    let dir = tmp_dir("d297_e01_short_abort_json");
    let image = short_compressed_chunk_e01(&dir);
    let output = dir.join("out");
    let report = dir.join("report.json");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "--input-format",
            "e01",
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--on-read-error",
            "abort",
            "--json",
            "--json-report",
            report.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line.contains("\"event\":\"summary\"")),
        "stdout: {stdout}"
    );
}

/// D-786: an E01 of one compressed 4 KiB chunk whose `volume` section holds
/// `volume` as its payload (the section size counts the descriptor too).
fn e01_with_volume(dir: &Path, name: &str, volume: &[u8]) -> PathBuf {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&[0x5Au8; 4096]).unwrap();
    let chunk = enc.finish().unwrap();
    let off_chunk = 13 + 76 + volume.len();
    let off_table = off_chunk + chunk.len();
    let off_done = off_table + 76 + 28;

    let mut buf = Vec::new();
    buf.extend_from_slice(b"EVF\x09\x0d\x0a\xff\x00\x01\x00\x00\x00\x00");
    le16(&mut buf, 9, 1);
    le16(&mut buf, 11, 0);
    section(&mut buf, &name16(b"volume"), off_table as u64, volume);
    buf.extend_from_slice(&chunk);
    let mut table = vec![0u8; 28];
    le32(&mut table, 0, 1);
    le32(&mut table, 24, 0x8000_0000 | off_chunk as u32);
    section(&mut buf, &name16(b"table"), off_done as u64, &table);
    section(&mut buf, &name16(b"done"), 0, &[]);
    let path = dir.join(name);
    fs::write(&path, &buf).unwrap();
    path
}

/// D-786: the 94-byte SMART `volume` stores a 32-bit sector count; the
/// bytes after it are other fields, not the high half of a 64-bit count.
#[test]
fn d786_a_smart_volume_reads_its_32_bit_sector_count() {
    let dir = tmp_dir("d786_smart");
    let mut volume = [0u8; 94];
    le32(&mut volume, 4, 1);
    le32(&mut volume, 8, 8);
    le32(&mut volume, 12, 512);
    le32(&mut volume, 16, 8);
    volume[20..24].copy_from_slice(&[0xAA; 4]);
    let path = e01_with_volume(&dir, "smart.E01", &volume);
    let image = open_image(&path, InputFormat::E01).expect("open SMART E01");
    assert_eq!(image.source.len(), 4096);
    let mut out = vec![0u8; 16];
    image.source.read_at(100, &mut out).unwrap();
    assert!(out.iter().all(|b| *b == 0x5A));
    let _ = fs::remove_dir_all(&dir);
}

/// D-786: a `volume` section too short for the geometry is refused instead
/// of being read past its end, into the next section's bytes.
#[test]
fn d786_a_volume_section_shorter_than_its_geometry_is_refused() {
    let dir = tmp_dir("d786_short");
    let mut volume = [0u8; 12];
    le32(&mut volume, 8, 8);
    let path = e01_with_volume(&dir, "short.E01", &volume);
    let error = open_image(&path, InputFormat::E01)
        .err()
        .expect("a 12-byte volume payload opens");
    let text = format!("{error:#}");
    assert!(text.contains("too few for the media geometry"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}
