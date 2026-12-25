//! D-139/D-140: EWF-E01 sets of many segments.
//!
//! EWF names segments `.E01` to `.E99` and then `.EAA`, `.EAB` ... (libewf,
//! `EnCase`, FTK Imager). Before D-139 the reader decoded the two characters
//! after the first as base 36, so `.E10` meant segment 36 and a twelve-segment
//! set opened as `.E01`..`.E09` only, with a chunk-count error.
//!
//! D-140: the fixtures follow the libewf layout (segment 1 `volume`, later
//! segments `data`, `next` at the end of every segment but the last, `done`
//! on the last, one set identifier), and the reader proves the set is whole
//! and from one acquisition before it reads a chunk.

use lazare::image::fuzz_support::{adler32, build_e01_segment, E01SegmentSpec};
use lazare::image::{open_image, E01Image, InputFormat, MAX_OPEN_SEGMENTS};
use lazare::io::ImageSource;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHUNK: usize = 512;
const SET_ID: [u8; 16] = *b"lazare-d140-set1";

/// Segment `n`'s extension in a set whose first letter is `base`.
///
/// Written out from the libewf rule (`libewf_filename_set_extension`), not
/// from the reader's own helper.
fn extension(base: char, n: usize) -> String {
    if n < 100 {
        return format!("{base}{n:02}");
    }
    let a = if base.is_ascii_lowercase() {
        b'a'
    } else {
        b'A'
    };
    let rest = n - 100;
    let letter = |v: usize| char::from(a + u8::try_from(v % 26).unwrap());
    let first = char::from(u8::try_from(base).unwrap() + u8::try_from(rest / 676).unwrap());
    format!("{first}{}{}", letter(rest / 26), letter(rest))
}

fn media(segments: usize, salt: usize) -> Vec<u8> {
    (0..segments * CHUNK)
        .map(|i| u8::try_from((i * 7 + i / CHUNK * 13 + salt) % 251).unwrap())
        .collect()
}

fn segment(media: &[u8], number: usize, segments: usize, set_id: [u8; 16]) -> Vec<u8> {
    let piece = &media[(number - 1) * CHUNK..number * CHUNK];
    build_e01_segment(
        piece,
        number % 2 == 1,
        CHUNK,
        &E01SegmentSpec {
            number: u16::try_from(number).unwrap(),
            total_sectors: (media.len() / 512) as u64,
            last: number == segments,
            set_id,
        },
    )
}

/// Write a set of `segments` files named `case.<ext>`, one 512-byte chunk
/// each, and return the media bytes and the path of every segment in order.
fn write_set_named(dir: &Path, base: char, segments: usize) -> (Vec<u8>, Vec<PathBuf>) {
    let media = media(segments, 0);
    let mut paths = Vec::new();
    for number in 1..=segments {
        let path = dir.join(format!("case.{}", extension(base, number)));
        fs::write(&path, segment(&media, number, segments, SET_ID)).unwrap();
        paths.push(path);
    }
    (media, paths)
}

fn write_set(dir: &Path, segments: usize) -> (Vec<u8>, Vec<PathBuf>) {
    write_set_named(dir, 'E', segments)
}

fn read_all(image: &E01Image) -> Vec<u8> {
    let mut out = vec![0u8; usize::try_from(image.len()).unwrap()];
    let mut done = 0;
    while done < out.len() {
        let n = image.read_at(done as u64, &mut out[done..]).unwrap();
        assert!(n > 0, "short read at {done}");
        done += n;
    }
    out
}

fn open_error(path: &Path) -> String {
    let error = E01Image::open(path).err().expect("the set must not open");
    format!("{error:#}")
}

#[test]
fn twelve_segments_open_from_the_first_and_from_e10() {
    let dir = tempfile::tempdir().unwrap();
    let (media, paths) = write_set(dir.path(), 12);
    assert!(paths[9].ends_with("case.E10"));
    for start in [&paths[0], &paths[9], &paths[11]] {
        let image = E01Image::open(start).unwrap();
        assert_eq!(image.len(), media.len() as u64, "{}", start.display());
        assert_eq!(read_all(&image), media, "{}", start.display());
    }
}

#[test]
fn a_set_past_e99_continues_at_eaa() {
    let dir = tempfile::tempdir().unwrap();
    let (media, paths) = write_set(dir.path(), 103);
    assert!(paths[98].ends_with("case.E99"));
    assert!(paths[99].ends_with("case.EAA"));
    assert!(paths[102].ends_with("case.EAD"));
    for start in [&paths[0], &paths[99], &paths[102]] {
        let image = E01Image::open(start).unwrap();
        assert_eq!(read_all(&image), media, "{}", start.display());
    }
}

#[test]
fn a_lower_case_set_opens_from_any_segment() {
    let dir = tempfile::tempdir().unwrap();
    let (media, paths) = write_set_named(dir.path(), 'e', 103);
    assert!(paths[9].ends_with("case.e10"));
    assert!(paths[99].ends_with("case.eaa"));
    for start in [&paths[0], &paths[9], &paths[99], &paths[102]] {
        let image = E01Image::open(start).unwrap();
        assert_eq!(read_all(&image), media, "{}", start.display());
    }
}

#[test]
fn a_missing_segment_is_named_instead_of_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let (_, paths) = write_set(dir.path(), 12);
    fs::remove_file(&paths[10]).unwrap(); // case.E11
    let error = open_error(&paths[0]);
    // Discovery from E01 stops at the gap, so E10 is last and says `next`.
    assert!(error.contains("case.E11"), "unexpected error: {error}");
    let error = open_error(&paths[11]);
    assert!(error.contains("case.E11"), "unexpected error: {error}");
}

#[test]
fn a_missing_first_segment_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let (_, paths) = write_set(dir.path(), 103);
    fs::remove_file(&paths[0]).unwrap();
    for start in [&paths[49], &paths[99]] {
        let error = open_error(start);
        assert!(
            error.contains("missing its first segment") && error.contains("case.E01"),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn a_missing_last_segment_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let (_, paths) = write_set(dir.path(), 12);
    fs::remove_file(&paths[11]).unwrap();
    let error = open_error(&paths[0]);
    assert!(
        error.contains("case.E12") && error.contains("another segment follows"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_left_over_segment_after_done_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let (_, paths) = write_set(dir.path(), 12);
    // An older, longer acquisition under the same name left its E13 behind.
    let old = media(13, 99);
    fs::write(dir.path().join("case.E13"), segment(&old, 13, 13, [9; 16])).unwrap();
    let error = open_error(&paths[0]);
    assert!(
        error.contains("case.E12") && error.contains("case.E13") && error.contains("left over"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_segment_of_another_acquisition_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (_, paths) = write_set(dir.path(), 8);
    // Same geometry, same segment number, different acquisition: the
    // pre-D-140 reader opened this and returned the other disk's bytes.
    let other = media(8, 41);
    fs::write(&paths[4], segment(&other, 5, 8, *b"another-set-guid")).unwrap();
    let error = open_error(&paths[0]);
    assert!(
        error.contains("case.E05") && error.contains("set identifiers differ"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_renamed_segment_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (_, paths) = write_set(dir.path(), 6);
    let third = fs::read(&paths[2]).unwrap();
    let fourth = fs::read(&paths[3]).unwrap();
    fs::write(&paths[2], fourth).unwrap();
    fs::write(&paths[3], third).unwrap();
    let error = open_error(&paths[0]);
    assert!(
        error.contains("case.E03") && error.contains("segment 4 by its header"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_set_larger_than_the_handle_pool_opens_and_bounds_its_handles() {
    let dir = tempfile::tempdir().unwrap();
    let segments = MAX_OPEN_SEGMENTS * 4 + 3;
    let (media, paths) = write_set(dir.path(), segments);
    let image = E01Image::open(&paths[0]).unwrap();
    assert_eq!(
        image.open_segment_handles(),
        0,
        "open must close what it parsed"
    );
    assert_eq!(read_all(&image), media);
    assert!(image.open_segment_handles() <= MAX_OPEN_SEGMENTS);
    // Reading backwards reopens closed segments.
    let mut buf = vec![0u8; CHUNK];
    for n in (0..segments).rev().step_by(7) {
        image.read_at((n * CHUNK) as u64, &mut buf).unwrap();
        assert_eq!(buf, media[n * CHUNK..(n + 1) * CHUNK]);
    }
    assert!(image.open_segment_handles() <= MAX_OPEN_SEGMENTS);
}

/// The reported bug: with the usual 1024-descriptor limit a set of about a
/// thousand segments did not open ("Too many open files"). A child process
/// with a 128-descriptor limit images a 400-segment set back to raw.
#[cfg(unix)]
#[test]
fn lazare_image_reads_a_large_set_under_a_low_descriptor_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (media, paths) = write_set(dir.path(), 400);
    let out = dir.path().join("back.raw");
    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg("ulimit -n 128 && exec \"$0\" image \"$1\" -o \"$2\" --no-banner")
        .arg(env!("CARGO_BIN_EXE_lazare"))
        .arg(&paths[0])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(fs::read(&out).unwrap(), media);
}

#[test]
fn lazare_image_reads_a_twelve_segment_set_back_to_raw() {
    let dir = tempfile::tempdir().unwrap();
    let (media, paths) = write_set(dir.path(), 12);
    let out = dir.path().join("back.raw");
    let status = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .arg("image")
        .arg(&paths[0])
        .arg("-o")
        .arg(&out)
        .arg("--no-banner")
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(fs::read(&out).unwrap(), media);
}

#[test]
fn a_one_segment_image_with_another_name_opens_alone_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let data = media(4, 5);
    let bytes = build_e01_segment(
        &data,
        true,
        CHUNK,
        &E01SegmentSpec {
            number: 1,
            total_sectors: (data.len() / 512) as u64,
            last: true,
            set_id: SET_ID,
        },
    );
    for name in ["disk.001", "disk.bin", "disk.E0A"] {
        let path = dir.path().join(name);
        fs::write(&path, &bytes).unwrap();
        let opened = open_image(&path, InputFormat::Auto).unwrap();
        assert_eq!(opened.source.len(), data.len() as u64, "{name}");
        assert!(
            opened
                .warnings
                .iter()
                .any(|w| w.code == "E01_UNNAMED_SEGMENT"),
            "{name}: {:?}",
            opened.warnings.iter().map(|w| &w.code).collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_missing_named_file_is_reported_as_missing() {
    let dir = tempfile::tempdir().unwrap();
    write_set(dir.path(), 3);
    let error = open_error(&dir.path().join("absent.E01"));
    assert!(
        error.contains("does not exist"),
        "unexpected error: {error}"
    );
}

/// One section with its checksummed descriptor; `next` and `done` point at
/// themselves.
fn section(out: &mut Vec<u8>, kind: &str, payload: &[u8]) {
    let at = out.len() as u64;
    let size = 76 + payload.len() as u64;
    let next = if matches!(kind, "next" | "done") {
        at
    } else {
        at + size
    };
    let mut descriptor = [0u8; 76];
    descriptor[..kind.len()].copy_from_slice(kind.as_bytes());
    descriptor[16..24].copy_from_slice(&next.to_le_bytes());
    descriptor[24..32].copy_from_slice(&size.to_le_bytes());
    let sum = adler32(&descriptor[..72]);
    descriptor[72..].copy_from_slice(&sum.to_le_bytes());
    out.extend_from_slice(&descriptor);
    out.extend_from_slice(payload);
}

/// D-793: segment `number` in the original EWF and the SMART layout, section
/// by section as `ewfacquire -f ewf` and `-f smart` write it: the chunks lie
/// inside the table section right after its entries, every checksum the layout
/// has is stored, and later segments hold only their table.
fn table_layout_segment(media: &[u8], number: usize, segments: usize) -> Vec<u8> {
    use std::io::Write;
    const CHUNKS: usize = 3;
    let mut out = b"EVF\x09\x0d\x0a\xff\x00\x01".to_vec();
    out.extend_from_slice(&u16::try_from(number).unwrap().to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    if number == 1 {
        let mut volume = vec![0u8; 94];
        let chunks = u32::try_from(media.len() / CHUNK).unwrap();
        for (at, value) in [(0, 1), (4, chunks), (8, 1), (12, 512), (16, chunks)] {
            volume[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let sum = adler32(&volume[..90]);
        volume[90..].copy_from_slice(&sum.to_le_bytes());
        section(&mut out, "volume", &volume);
    }
    let first = (number - 1) * CHUNKS * CHUNK;
    let packed: Vec<Vec<u8>> = media[first..]
        .chunks(CHUNK)
        .take(CHUNKS)
        .map(|chunk| {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
            encoder.write_all(chunk).unwrap();
            encoder.finish().unwrap()
        })
        .collect();
    let mut table = vec![0u8; 24];
    table[..4].copy_from_slice(&u32::try_from(packed.len()).unwrap().to_le_bytes());
    let sum = adler32(&table[..20]);
    table[20..].copy_from_slice(&sum.to_le_bytes());
    let mut at = out.len() + 76 + 24 + 4 * packed.len();
    for chunk in &packed {
        table.extend_from_slice(&(u32::try_from(at).unwrap() | 0x8000_0000).to_le_bytes());
        at += chunk.len();
    }
    packed
        .iter()
        .for_each(|chunk| table.extend_from_slice(chunk));
    section(&mut out, "table", &table);
    section(
        &mut out,
        if number == segments { "done" } else { "next" },
        &[],
    );
    out
}

/// D-793: sets of one and of several segments in that layout open and read
/// back byte for byte, under both of its extensions.
#[test]
fn d793_tables_that_hold_their_chunks_open() {
    for base in ['e', 's'] {
        for segments in [1, 3] {
            let dir = tempfile::tempdir().unwrap();
            let media = media(segments * 3, 7);
            for number in 1..=segments {
                let name = format!("case.{}", extension(base, number));
                fs::write(
                    dir.path().join(name),
                    table_layout_segment(&media, number, segments),
                )
                .unwrap();
            }
            let first = dir.path().join(format!("case.{}", extension(base, 1)));
            let opened = open_image(&first, InputFormat::Auto)
                .unwrap_or_else(|e| panic!("{base}, {segments} segment(s): {e:#}"));
            let mut read = vec![0u8; media.len()];
            assert_eq!(opened.source.len(), media.len() as u64);
            lazare::io::read_exact_at(opened.source.as_ref(), &mut read, 0).unwrap();
            assert!(read == media, "{base}, {segments} segment(s)");
        }
    }
}
