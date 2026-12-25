//! D-138: `lazare image` writes an EWF-E01 image.
//!
//! The written files are checked three ways: an independent walk of the
//! section chain written here from the published EWF specification (every
//! descriptor, table and checksum), a conversion back to raw with lazare's
//! own E01 reader, and a scan of the E01 that must find what the raw scan
//! finds.

mod common;

use flate2::read::ZlibDecoder;
use lazare::util::sha256_hex;
use md5::{Digest, Md5};
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_lazare")
}

fn run(args: &[&str]) -> Output {
    Command::new(bin())
        .args(args)
        .arg("--no-color")
        .output()
        .expect("run lazare")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn path(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|i| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            // Some runs of zeroes, so compression has something to do.
            if (i / 4096) % 5 == 0 {
                0
            } else {
                u8::try_from((state >> 33) & 0xFF).unwrap()
            }
        })
        .collect()
}

fn md5_hex(data: &[u8]) -> String {
    lazare::util::hex(&Md5::digest(data))
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn u32_at(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn u64_at(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

fn inflate(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    ZlibDecoder::new(data).read_to_end(&mut out).unwrap();
    out
}

/// What an independent walk of an E01 finds.
#[derive(Default)]
struct Walk {
    sections: Vec<String>,
    media: Vec<u8>,
    md5: String,
    digest_md5: String,
    digest_sha1: String,
    header2: String,
    header: String,
    errors: Vec<(u32, u32)>,
    compressed: usize,
    stored: usize,
}

/// Walk every section of a single-segment E01 by the specification, check
/// every checksum, and decode the media from the tables.
fn walk(file: &[u8]) -> Walk {
    assert_eq!(&file[..13], b"EVF\x09\x0d\x0a\xff\x00\x01\x01\x00\x00\x00");
    let mut walk = Walk::default();
    let mut pos = 13usize;
    let mut sectors_start = 0usize;
    let mut last_table: Vec<u8> = Vec::new();
    let mut volume: Vec<u8> = Vec::new();
    loop {
        let d = &file[pos..pos + 76];
        assert_eq!(u32_at(d, 72), adler32(&d[..72]), "descriptor at {pos}");
        let name = String::from_utf8_lossy(&d[..16])
            .trim_end_matches('\0')
            .to_string();
        let next = usize::try_from(u64_at(d, 16)).unwrap();
        let size = usize::try_from(u64_at(d, 24)).unwrap();
        walk.sections.push(name.clone());
        let data = if size >= 76 {
            &file[pos + 76..pos + size]
        } else {
            &[][..]
        };
        match name.as_str() {
            "header2" => {
                let raw = inflate(data);
                assert_eq!(&raw[..2], b"\xff\xfe");
                let units: Vec<u16> = raw[2..]
                    .chunks(2)
                    .map(|p| u16::from_le_bytes([p[0], p[1]]))
                    .collect();
                walk.header2 = String::from_utf16(&units).unwrap();
            }
            "header" => walk.header = String::from_utf8(inflate(data)).unwrap(),
            "volume" | "data" => {
                assert_eq!(data.len(), 1052);
                assert_eq!(u32_at(data, 1048), adler32(&data[..1048]));
                if volume.is_empty() {
                    volume = data.to_vec();
                } else {
                    assert_eq!(data, volume.as_slice(), "data mirrors volume");
                }
            }
            "sectors" => sectors_start = pos + 76,
            "table" | "table2" => {
                let count = u32_at(data, 0) as usize;
                assert_eq!(u32_at(data, 20), adler32(&data[..20]));
                let entries = &data[24..24 + 4 * count];
                assert_eq!(u32_at(data, 24 + 4 * count), adler32(entries));
                assert_eq!(data.len(), 24 + 4 * count + 4);
                if name == "table" {
                    let base = usize::try_from(u64_at(data, 8)).unwrap();
                    assert_eq!(base, sectors_start);
                    for i in 0..count {
                        let raw = u32_at(entries, 4 * i);
                        let start = base + (raw & 0x7fff_ffff) as usize;
                        let end = if i + 1 < count {
                            base + (u32_at(entries, 4 * i + 4) & 0x7fff_ffff) as usize
                        } else {
                            pos
                        };
                        let blob = &file[start..end];
                        if raw & 0x8000_0000 != 0 {
                            walk.media.extend_from_slice(&inflate(blob));
                            walk.compressed += 1;
                        } else {
                            let (payload, check) = blob.split_at(blob.len() - 4);
                            assert_eq!(u32_at(check, 0), adler32(payload));
                            walk.media.extend_from_slice(payload);
                            walk.stored += 1;
                        }
                    }
                    last_table = data.to_vec();
                } else {
                    assert_eq!(data, last_table.as_slice(), "table2 mirrors table");
                }
            }
            "error2" => {
                let n = u32_at(data, 0) as usize;
                assert_eq!(u32_at(data, 516), adler32(&data[..516]));
                let entries = &data[520..520 + 8 * n];
                assert_eq!(u32_at(data, 520 + 8 * n), adler32(entries));
                walk.errors = (0..n)
                    .map(|i| (u32_at(entries, 8 * i), u32_at(entries, 8 * i + 4)))
                    .collect();
            }
            "digest" => {
                // D-446: MD5, SHA-1, 40 bytes of padding, Adler-32.
                assert_eq!(data.len(), 80);
                assert_eq!(u32_at(data, 76), adler32(&data[..76]));
                assert!(data[36..76].iter().all(|&b| b == 0));
                walk.digest_md5 = lazare::util::hex(&data[..16]);
                walk.digest_sha1 = lazare::util::hex(&data[16..36]);
            }
            "hash" => {
                assert_eq!(data.len(), 36);
                assert_eq!(u32_at(data, 32), adler32(&data[..32]));
                walk.md5 = lazare::util::hex(&data[..16]);
            }
            "done" => {
                assert_eq!(next, pos, "done points at itself");
                assert_eq!(pos + 76, file.len(), "done is last");
                break;
            }
            other => panic!("unexpected section {other}"),
        }
        assert_eq!(next, pos + size, "{name} at {pos}");
        pos = next;
    }
    let chunks = u32_at(&volume, 4) as usize;
    assert_eq!(u32_at(&volume, 8), 64, "sectors per chunk");
    assert_eq!(u32_at(&volume, 12), 512, "bytes per sector");
    let sectors = usize::try_from(u64_at(&volume, 16)).unwrap();
    assert_eq!(walk.media.len(), sectors * 512);
    assert_eq!(chunks, walk.compressed + walk.stored);
    assert_eq!(md5_hex(&walk.media), walk.md5, "hash section");
    assert_eq!(walk.digest_md5, walk.md5, "digest section");
    assert_eq!(
        lazare::util::hex(&sha1::Sha1::digest(&walk.media)),
        walk.digest_sha1,
        "digest section"
    );
    walk
}

fn map_of(p: &Path) -> Value {
    serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
}

#[test]
fn a_raw_source_becomes_an_e01_that_reads_back_with_its_hashes_and_case_fields() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    // Not a whole number of sectors: the E01 pads it and says so.
    let data = pattern(300_001, 3);
    fs::write(&source, &data).unwrap();
    let e01 = dir.path().join("out/evidence.E01");
    let map = dir.path().join("evidence.map.json");
    let o = run(&[
        "image",
        path(&source),
        "-o",
        path(&e01),
        "--map",
        path(&map),
        "--chunk-size",
        "64K",
        "--case-number",
        "2026-17",
        "--evidence-number",
        "HDD-1",
        "--examiner",
        "Nguyễn Văn A",
        "--description",
        "laptop disk",
        "--notes",
        "seized 14/12",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let stderr = text(&o.stderr);
    assert!(stderr.contains("IMAGE_E01_PADDED"), "{stderr}");
    assert!(stderr.contains("as E01 (fast compression)"), "{stderr}");

    let mut padded = data;
    padded.resize(300_032, 0);
    let walk = walk(&fs::read(&e01).unwrap());
    assert_eq!(
        walk.sections,
        [
            "header2", "header2", "header", "volume", "sectors", "table", "table2", "data",
            "digest", "hash", "done"
        ]
    );
    assert_eq!(walk.media, padded);
    assert!(walk.compressed > 0, "zero runs are compressed");
    assert!(walk.header2.contains("Nguyễn Văn A"), "{}", walk.header2);
    assert!(walk.header2.contains("2026-17\tHDD-1"), "{}", walk.header2);
    assert!(walk.header.contains("Nguy?n V?n A"), "{}", walk.header);
    assert!(walk.header.contains("\tf\r\n"), "{}", walk.header);
    assert!(walk.errors.is_empty());

    let doc = map_of(&map);
    assert_eq!(doc["output_format"], "e01");
    assert_eq!(doc["size"], 300_001);
    assert_eq!(doc["image_size"], 300_032);
    assert_eq!(doc["sha256"], sha256_hex(&padded));
    assert_eq!(doc["md5"], md5_hex(&padded));
    assert_eq!(doc["sha1"], lazare::util::hex(&sha1::Sha1::digest(&padded)));
    assert_eq!(doc["complete"], true);

    // lazare reads its own E01 back to the same bytes.
    let back = dir.path().join("back.raw");
    let o = run(&["image", path(&e01), "-o", path(&back)]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(&back).unwrap(), padded);
    let names: Vec<String> = fs::read_dir(dir.path().join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["evidence.E01"], "no temporary file is left");
}

#[test]
fn every_compression_level_round_trips() {
    let data = pattern(256 * 1024, 9);
    let mut sizes = Vec::new();
    for level in ["none", "fast", "best"] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.raw");
        fs::write(&source, &data).unwrap();
        let e01 = dir.path().join("x.e01");
        let o = run(&[
            "image",
            path(&source),
            "-o",
            path(&e01),
            "--compression",
            level,
        ]);
        assert_eq!(o.status.code(), Some(0), "{level}: {}", text(&o.stderr));
        let file = fs::read(&e01).unwrap();
        let walk = walk(&file);
        assert_eq!(walk.media, data, "{level}");
        if level == "none" {
            assert_eq!(walk.compressed, 0);
            assert!(walk.header.contains("\tn\r\n"));
        }
        sizes.push(file.len());
    }
    assert!(sizes[1] < sizes[0] && sizes[2] <= sizes[1], "{sizes:?}");
}

#[test]
fn a_large_source_is_split_into_several_tables() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("big.raw");
    // 16 375 chunks fill one table; three more need a second group.
    let len = (16_375 + 3) * 32 * 1024u64;
    let file = fs::File::create(&source).unwrap();
    file.set_len(len).unwrap();
    drop(file);
    let e01 = dir.path().join("big.E01");
    let o = run(&["image", path(&source), "-o", path(&e01)]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let walk = walk(&fs::read(&e01).unwrap());
    let tables = walk.sections.iter().filter(|s| *s == "table").count();
    assert_eq!(tables, 2, "{:?}", walk.sections);
    assert_eq!(walk.media.len() as u64, len);
    assert!(walk.media.iter().all(|&b| b == 0));
}

#[test]
fn unreadable_source_ranges_are_listed_in_error2() {
    // A source E01 whose chunk 2 fails its checksum: the copy zero-fills that
    // chunk, exits 3 and the new E01 lists its sectors.
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.raw");
    let data = pattern(6 * 32 * 1024, 5);
    fs::write(&first, &data).unwrap();
    let good = dir.path().join("good.E01");
    let o = run(&[
        "image",
        path(&first),
        "-o",
        path(&good),
        "--compression",
        "none",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let mut file = fs::read(&good).unwrap();
    // Chunk 2 is stored: find its bytes and damage one.
    let needle = &data[2 * 32 * 1024..2 * 32 * 1024 + 64];
    let at = file.windows(64).position(|w| w == needle).unwrap();
    file[at + 100] ^= 0xFF;
    let bad = dir.path().join("bad.E01");
    fs::write(&bad, &file).unwrap();

    let copy = dir.path().join("copy.E01");
    let map = dir.path().join("copy.map.json");
    let o = run(&["image", path(&bad), "-o", path(&copy), "--map", path(&map)]);
    assert_eq!(o.status.code(), Some(3), "{}", text(&o.stderr));
    let walk = walk(&fs::read(&copy).unwrap());
    assert_eq!(walk.errors, [(128, 64)], "chunk 2 is sectors 128..192");
    let mut expected = data.clone();
    expected[2 * 32 * 1024..3 * 32 * 1024].fill(0);
    assert_eq!(walk.media, expected);
    let doc = map_of(&map);
    assert_eq!(doc["complete"], false);
    assert_eq!(doc["md5"], md5_hex(&expected));
}

#[test]
fn the_format_follows_the_name_and_e01_options_need_an_e01() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("s.raw");
    let data = pattern(8192, 1);
    fs::write(&source, &data).unwrap();

    // --output-format raw keeps a raw copy even under an .E01 name.
    let named = dir.path().join("raw.E01");
    let o = run(&[
        "image",
        path(&source),
        "-o",
        path(&named),
        "--output-format",
        "raw",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(fs::read(&named).unwrap(), data);

    let refused: [(&[&str], &str); 5] = [
        (
            &["-o", "a.raw", "--case-number", "1"],
            "--case-number applies to an E01",
        ),
        (
            &["-o", "a.raw", "--compression", "best"],
            "--compression applies",
        ),
        (
            &["-o", "a.E01", "--sparse"],
            "--sparse applies to a raw image only",
        ),
        (
            &["-o", "a.img", "--output-format", "e01"],
            "must be named *.E01",
        ),
        (
            &["-o", "a.E01", "--notes", "two\nlines"],
            "tab or a line break",
        ),
    ];
    for (extra, message) in refused {
        let mut args = vec!["image", path(&source)];
        let fixed: Vec<String> = extra
            .iter()
            .map(|a| {
                if a.starts_with("a.") {
                    dir.path().join(a).to_str().unwrap().to_string()
                } else {
                    (*a).to_string()
                }
            })
            .collect();
        args.extend(fixed.iter().map(String::as_str));
        let o = run(&args);
        assert_eq!(o.status.code(), Some(1), "{extra:?}: {}", text(&o.stderr));
        assert!(
            text(&o.stderr).contains(message),
            "{extra:?}: {}",
            text(&o.stderr)
        );
    }
    let mut left: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["raw.E01", "s.raw"], "a refused run writes nothing");
}

/// D-539: `--hash-only` writes no image and conflicts with
/// `--output-format`, so an E01 option given with it is refused without
/// suggesting a flag that cannot be added.
#[test]
fn d539_hash_only_with_an_e01_option_names_no_conflicting_flag() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("s.raw");
    fs::write(&source, pattern(4096, 3)).unwrap();
    let o = run(&[
        "image",
        path(&source),
        "--hash-only",
        "--compression",
        "best",
    ]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o.stderr));
    let err = text(&o.stderr);
    assert!(err.contains("--hash-only writes no image"), "{err}");
    assert!(!err.contains("--output-format"), "{err}");
}

#[test]
fn a_scan_of_the_e01_finds_what_the_raw_scan_finds() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("mixed.raw");
    fs::write(&source, common::mixed_raw_image()).unwrap();
    let e01 = dir.path().join("mixed.E01");
    let o = run(&["image", path(&source), "-o", path(&e01)]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let mut found = Vec::new();
    for (image, out) in [(&source, "raw_out"), (&e01, "e01_out")] {
        let report_path = dir.path().join(format!("{out}.json"));
        let out = dir.path().join(out);
        let o = run(&[
            "scan",
            path(image),
            "-o",
            path(&out),
            "--mode",
            "raw",
            "--no-fs",
            "--min-size",
            "1",
            "--json-report",
            path(&report_path),
        ]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
        let report: Value = serde_json::from_slice(&fs::read(&report_path).unwrap()).unwrap();
        let mut hashes: Vec<String> = report["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["sha256"].as_str().unwrap().to_string())
            .collect();
        hashes.sort();
        found.push(hashes);
    }
    assert_eq!(found[0].len(), 3);
    assert_eq!(found[0], found[1]);
}

/// Section payload offsets of a single-segment E01, by name.
fn section_offsets(file: &[u8], wanted: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut pos = 13usize;
    loop {
        let d = &file[pos..pos + 76];
        let name = String::from_utf8_lossy(&d[..16])
            .trim_end_matches('\0')
            .to_string();
        if name == wanted {
            found.push(pos + 76);
        }
        let next = usize::try_from(u64_at(d, 16)).unwrap();
        if name == "done" || next <= pos {
            return found;
        }
        pos = next;
    }
}

/// Overwrite the MD5 (and SHA-1) an E01 stores, keeping every checksum valid.
fn forge_stored_hashes(file: &mut [u8]) {
    for at in section_offsets(file, "hash") {
        file[at] ^= 0x01;
        let adler = adler32(&file[at..at + 32]);
        file[at + 32..at + 36].copy_from_slice(&adler.to_le_bytes());
    }
    for at in section_offsets(file, "digest") {
        file[at] ^= 0x01;
        file[at + 16] ^= 0x01;
        let adler = adler32(&file[at..at + 76]);
        file[at + 76..at + 80].copy_from_slice(&adler.to_le_bytes());
    }
}

fn json_of(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|_| panic!("{}", text(&o.stdout)))
}

#[test]
fn d447_the_stored_md5_and_sha1_of_an_e01_source_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    let data = pattern(200_704, 7);
    fs::write(&source, &data).unwrap();
    let e01 = dir.path().join("evidence.E01");
    let o = run(&["image", path(&source), "-o", path(&e01)]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));

    // --hash-only: all three hashes, and both stored ones match.
    let o = run(&["image", path(&e01), "--hash-only", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let doc = json_of(&o);
    assert_eq!(doc["md5"], md5_hex(&data));
    assert_eq!(doc["sha1"], lazare::util::hex(&sha1::Sha1::digest(&data)));
    assert_eq!(doc["sha256"], sha256_hex(&data));
    assert_eq!(doc["source_stored_hashes"]["md5_matches"], true);
    assert_eq!(doc["source_stored_hashes"]["sha1_matches"], true);
    assert!(
        text(&o.stderr).contains("matches the data"),
        "{}",
        text(&o.stderr)
    );
    assert_eq!(names_in(dir.path()), ["evidence.E01", "source.raw"]);

    // A copy to raw checks them too, and the map records the result.
    let back = dir.path().join("back.raw");
    let map = dir.path().join("back.map.json");
    let o = run(&["image", path(&e01), "-o", path(&back), "--map", path(&map)]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let doc = map_of(&map);
    assert_eq!(doc["md5"], md5_hex(&data));
    assert_eq!(doc["source_stored_hashes"]["md5_matches"], true);

    // Forged stored values (valid checksums): exit 5 and a warning.
    let mut bytes = fs::read(&e01).unwrap();
    forge_stored_hashes(&mut bytes);
    let forged = dir.path().join("forged.E01");
    fs::write(&forged, &bytes).unwrap();
    let o = run(&["image", path(&forged), "--hash-only", "--json"]);
    assert_eq!(o.status.code(), Some(5), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("E01_STORED_HASH_DIFFERS"));
    let doc = json_of(&o);
    assert_eq!(doc["source_stored_hashes"]["md5_matches"], false);
    assert_eq!(doc["source_stored_hashes"]["sha1_matches"], false);
    assert_eq!(doc["md5"], md5_hex(&data), "the computed MD5 is the data's");
    let out = dir.path().join("forged.raw");
    let o = run(&["image", path(&forged), "-o", path(&out)]);
    assert_eq!(o.status.code(), Some(5), "{}", text(&o.stderr));
    assert_eq!(fs::read(&out).unwrap(), data, "the copy is still written");

    // A damaged digest section: its values are not used, the hash
    // section's MD5 still is.
    let mut bytes = fs::read(&e01).unwrap();
    let at = section_offsets(&bytes, "digest")[0];
    bytes[at + 40] ^= 0xFF;
    let damaged = dir.path().join("damaged.E01");
    fs::write(&damaged, &bytes).unwrap();
    let o = run(&["image", path(&damaged), "--hash-only", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("E01_STORED_HASH_UNUSABLE"));
    let doc = json_of(&o);
    assert_eq!(doc["source_stored_hashes"]["md5_matches"], true);
    assert!(doc["source_stored_hashes"]["sha1"].is_null());
}

#[test]
fn d448_hash_only_hashes_any_source_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.raw");
    let data = pattern(70_001, 3);
    fs::write(&source, &data).unwrap();
    let o = run(&["image", path(&source), "--hash-only", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let doc = json_of(&o);
    assert_eq!(doc["sha256"], sha256_hex(&data));
    assert_eq!(doc["md5"], md5_hex(&data));
    assert!(doc["source_stored_hashes"].is_null());
    assert_eq!(names_in(dir.path()), ["source.raw"]);

    let out = dir.path().join("x.raw");
    let o = run(&["image", path(&source), "--hash-only", "-o", path(&out)]);
    assert_eq!(o.status.code(), Some(2), "-o and --hash-only conflict");
    let o = run(&["image", path(&source)]);
    assert_eq!(
        o.status.code(),
        Some(2),
        "-o is required without --hash-only"
    );
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn d447_an_ewfacquire_e01_has_its_stored_hashes_checked() {
    // tests/fixtures/make_d447.sh; ewfverify reports SUCCESS for it.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/d447_ewfacquire.E01");
    let o = run(&["image", path(&fixture), "--hash-only", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let doc = json_of(&o);
    assert_eq!(doc["size"], 131_072);
    assert_eq!(doc["md5"], "a8bafa3b7339b9ab321c16014eff6203");
    assert_eq!(doc["sha1"], "10ee56f794f142f12fa4badb632d0e0d5b4e3f1f");
    assert_eq!(
        doc["sha256"],
        "91bb92e35e9e7585adbcd74a55b517dc500b6f2eb7b8b858f54416b069a6cedf"
    );
    let stored = &doc["source_stored_hashes"];
    assert_eq!(stored["md5"], "a8bafa3b7339b9ab321c16014eff6203");
    assert_eq!(stored["md5_matches"], true);
    assert_eq!(stored["sha1"], "10ee56f794f142f12fa4badb632d0e0d5b4e3f1f");
    assert_eq!(stored["sha1_matches"], true);
}

/// D-793: `ewfacquire -f ewf` and `-f smart` keep the chunks inside the table
/// section and store no checksum after its entries. The reader took the first
/// chunk's bytes for that checksum and refused both layouts.
#[test]
fn d793_ewfacquire_ewf_and_smart_layouts_are_read() {
    // tests/fixtures/make_d793.sh; ewfverify reports SUCCESS for both.
    for name in ["d793_ewfacquire_ewf.e01", "d793_ewfacquire_smart.s01"] {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let o = run(&["image", path(&fixture), "--hash-only", "--json"]);
        assert_eq!(o.status.code(), Some(0), "{name}: {}", text(&o.stderr));
        let doc = json_of(&o);
        assert_eq!(doc["size"], 131_072, "{name}");
        assert_eq!(doc["md5"], "0047af38ccc1eec5d648e72034c481aa", "{name}");
        assert_eq!(
            doc["sha256"], "181a1da3473c54c5dfb1fb5c2cc9652dd25ff4b7ef9367927ecd644668155c04",
            "{name}"
        );
        assert_eq!(doc["source_stored_hashes"]["md5_matches"], true, "{name}");
    }
}
