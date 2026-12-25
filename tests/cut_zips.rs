//! D-800, D-801: ZIP archives whose end is missing, and archives with many
//! entries.
//!
//! Every entry of a ZIP starts with the same header as the archive itself. A
//! later entry must neither become a copy of the archive's tail nor cost a
//! walk of its own, and nothing that only a later entry holds may be lost.

mod common;

use common::{scan_options, MemSource};
use lazare::image::UnreadableRegion;
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanOptions, ScanReport};
use lazare::signatures::{FileType, Status};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Where the archive under test starts in the image.
const AT: usize = 4096;

/// A stored ZIP and where its parts are.
struct Zip {
    bytes: Vec<u8>,
    /// Offset of every local header.
    entries: Vec<usize>,
    /// Offset of the central directory.
    directory: usize,
}

impl Zip {
    /// The archive without its end: cut in the header of its last entry, so
    /// what is left ends where that entry starts.
    fn cut(&self) -> &[u8] {
        &self.bytes[..self.last() + 20]
    }

    fn last(&self) -> usize {
        *self.entries.last().unwrap()
    }
}

/// Reproducible bytes in which no ZIP signature occurs.
fn body(seed: usize, len: usize) -> Vec<u8> {
    let mut state = (seed as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8 | 0x80
        })
        .collect()
}

/// `count` entries of `len` bytes each. With `streamed`, the sizes are in a
/// data descriptor behind the data, as in an archive written to a pipe.
fn zip(count: usize, len: usize, streamed: bool) -> Zip {
    let mut bytes = Vec::new();
    let mut central = Vec::new();
    let mut entries = Vec::new();
    for index in 0..count {
        let data = body(index, len);
        let name = format!("d/{index:05}.bin");
        let mut sizes = crc32fast::hash(&data).to_le_bytes().to_vec();
        sizes.extend_from_slice(&u32::try_from(len).unwrap().to_le_bytes());
        sizes.extend_from_slice(&u32::try_from(len).unwrap().to_le_bytes());
        // Version, flags, method, time, date.
        let mut shared = Vec::new();
        for value in [20u16, if streamed { 8 } else { 0 }, 0, 0, 0x21] {
            shared.extend_from_slice(&value.to_le_bytes());
        }
        let name_len = u16::try_from(name.len()).unwrap().to_le_bytes();
        let offset = bytes.len();
        entries.push(offset);
        bytes.extend_from_slice(b"PK\x03\x04");
        bytes.extend_from_slice(&shared);
        bytes.extend_from_slice(if streamed { &[0; 12] } else { &sizes });
        bytes.extend_from_slice(&name_len);
        bytes.extend_from_slice(&[0; 2]);
        bytes.extend_from_slice(name.as_bytes());
        bytes.extend_from_slice(&data);
        if streamed {
            bytes.extend_from_slice(b"PK\x07\x08");
            bytes.extend_from_slice(&sizes);
        }
        central.extend_from_slice(b"PK\x01\x02\x14\0");
        central.extend_from_slice(&shared);
        central.extend_from_slice(&sizes);
        central.extend_from_slice(&name_len);
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&u32::try_from(offset).unwrap().to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let directory = bytes.len();
    bytes.extend_from_slice(&central);
    bytes.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    for _ in 0..2 {
        bytes.extend_from_slice(&u16::try_from(count).unwrap().to_le_bytes());
    }
    bytes.extend_from_slice(&u32::try_from(central.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(&u32::try_from(directory).unwrap().to_le_bytes());
    bytes.extend_from_slice(&[0; 2]);
    Zip {
        bytes,
        entries,
        directory,
    }
}

/// Counts the bytes read from the image.
struct Counting {
    data: MemSource,
    read: AtomicU64,
}

impl ImageSource for Counting {
    fn len(&self) -> u64 {
        self.data.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read_at(offset, buf)?;
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

struct Scan {
    report: ScanReport,
    /// The bytes of each output, in report order.
    files: Vec<Vec<u8>>,
    /// Bytes read from the image during the scan.
    read: u64,
}

impl Scan {
    /// `(offset in the archive, size, status)` of every output.
    fn written(&self) -> Vec<(usize, usize, Status)> {
        self.report
            .files
            .iter()
            .map(|f| {
                let offset = usize::try_from(f.offset).unwrap() - AT;
                (offset, usize::try_from(f.size).unwrap(), f.status)
            })
            .collect()
    }

    /// How often a warning was raised.
    fn warnings(&self, code: &str) -> u64 {
        let mut warnings = self.report.warnings.iter();
        warnings
            .find(|w| w.code == code)
            .map_or(0, |w| w.count.unwrap_or(1))
    }
}

fn options() -> ScanOptions {
    scan_options(
        vec![
            FileType::Docx,
            FileType::Xlsx,
            FileType::Pptx,
            FileType::Zip,
        ],
        ScanMode::Raw,
    )
}

/// Scan `file` between two runs of zeros. `unreadable` is a range of `file`
/// the source could not read; files that need it are then left out.
fn scan_with(file: &[u8], opts: &ScanOptions, unreadable: Option<(usize, u64)>) -> Scan {
    let mut image = vec![0u8; AT];
    image.extend_from_slice(file);
    image.extend_from_slice(&[0u8; 8192]);
    let source = Counting {
        data: MemSource::new(image),
        read: AtomicU64::new(0),
    };
    let regions = unreadable
        .map(|(at, len)| UnreadableRegion {
            offset: (AT + at) as u64,
            len,
            reason: "I/O error".into(),
            detail: None,
        })
        .into_iter()
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let input = ScanInput {
        source: &source,
        image: "zips.raw",
        image_identity: None,
        image_len: source.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &Arc::new(Mutex::new(regions)),
        skip_unreadable: unreadable.is_some(),
        interrupt: None,
    };
    let report = run_scan(&input, opts, &ScanContext::default()).unwrap();
    let files = report
        .files
        .iter()
        .map(|f| std::fs::read(dir.path().join(&f.path)).unwrap())
        .collect();
    Scan {
        report,
        files,
        read: source.read.load(Ordering::Relaxed),
    }
}

fn scan(file: &[u8], opts: &ScanOptions) -> Scan {
    scan_with(file, opts, None)
}

/// The entry numbers a ZIP's central directory names.
fn listed(zip: &[u8]) -> Vec<usize> {
    zip.windows(4)
        .enumerate()
        .filter(|(_, window)| window == b"PK\x01\x02")
        .map(|(at, _)| {
            let name = std::str::from_utf8(&zip[at + 46 + 2..at + 46 + 7]).unwrap();
            name.parse().unwrap()
        })
        .collect()
}

/// D-800: `--repair` keeps the entries in front of the first damaged one. The
/// repaired file still counted as covering everything up to the cut, so the
/// intact entries behind the damaged one were dropped as nested in it.
#[test]
fn a_repaired_zip_does_not_hide_the_entries_behind_a_damaged_one() {
    let archive = zip(9, 3000, false);
    let mut file = archive.cut().to_vec();
    file[archive.entries[3] + 500] ^= 1;
    let mut opts = options();
    opts.repair = true;
    let found = scan(&file, &opts);

    let places: Vec<_> = found
        .written()
        .iter()
        .map(|&(at, _, status)| (at, status))
        .collect();
    assert_eq!(
        places,
        [
            (0, Status::Repaired),
            (archive.entries[3], Status::Truncated),
            (archive.entries[4], Status::Repaired),
        ]
    );
    assert_eq!(listed(&found.files[0]), [0, 1, 2]);
    assert_eq!(
        found.files[1],
        file[archive.entries[3]..archive.last()],
        "the damaged entry stays, as it is in the image"
    );
    assert_eq!(listed(&found.files[2]), [4, 5, 6, 7]);
}

/// D-801: every entry of a cut ZIP used to become a file of its own that ran
/// to the same cut, so 300 entries gave 299 files.
#[test]
fn a_cut_zip_is_written_once() {
    for streamed in [false, true] {
        let archive = zip(300, 700, streamed);
        // Zeros at the end of a cut file, here of a descriptor, are left out.
        let whole = &archive.bytes[..archive.last()];
        let end = whole.iter().rposition(|&byte| byte != 0).unwrap() + 1;
        for (threads, keep_nested) in [(1, false), (4, false), (4, true)] {
            let mut opts = options();
            opts.threads = threads;
            opts.suppress_nested = !keep_nested;
            let found = scan(archive.cut(), &opts);
            assert_eq!(
                found.written(),
                [(0, end, Status::Truncated)],
                "streamed {streamed}, {threads} thread(s)"
            );
            assert_eq!(found.files[0], whole[..end]);
            assert_eq!(found.report.stats.candidates, 299);
            assert_eq!(found.report.stats.suppressed_zip_parts, 298);
        }
    }
}

/// D-801: the same with `--repair`, which writes one archive that opens.
#[test]
fn a_cut_zip_is_repaired_once() {
    let archive = zip(300, 700, false);
    let mut opts = options();
    opts.repair = true;
    let found = scan(archive.cut(), &opts);
    assert_eq!(found.report.files.len(), 1, "{:?}", found.written());
    assert_eq!(found.report.files[0].status, Status::Repaired);
    assert_eq!(listed(&found.files[0]), (0..299).collect::<Vec<_>>());
    assert_eq!(found.report.stats.suppressed_zip_parts, 298);
}

/// D-801: with `--repair` and several damaged entries, each run of intact
/// entries is one archive and the damaged rest is written once.
#[test]
fn damaged_entries_split_a_cut_zip_without_copies() {
    let archive = zip(12, 3000, false);
    let mut file = archive.cut().to_vec();
    for damaged in [3, 4, 5, 8] {
        file[archive.entries[damaged] + 500] ^= 1;
    }
    let mut opts = options();
    opts.repair = true;
    let found = scan(&file, &opts);
    let entry = |n: usize| archive.entries[n];
    let places: Vec<_> = found
        .written()
        .iter()
        .map(|&(at, _, status)| (at, status))
        .collect();
    assert_eq!(
        places,
        [
            (0, Status::Repaired),
            (entry(3), Status::Truncated),
            (entry(6), Status::Repaired),
            (entry(9), Status::Repaired),
        ]
    );
    assert_eq!(listed(&found.files[0]), [0, 1, 2]);
    assert_eq!(found.files[1], file[entry(3)..archive.last()]);
    assert_eq!(listed(&found.files[2]), [6, 7]);
    assert_eq!(listed(&found.files[3]), [9, 10]);
}

/// D-801: an archive is walked once, not once more from each of its entries.
/// Before, 1,000 entries of 3,000 bytes were read more than 400 times over.
#[test]
fn the_entries_of_a_zip_are_not_walked_again() {
    for streamed in [false, true] {
        let archive = zip(1000, 3000, streamed);
        for file in [&archive.bytes[..], archive.cut()] {
            let found = scan(file, &options());
            assert_eq!(found.report.files.len(), 1, "{:?}", found.written());
            let times = found.read as f64 / file.len() as f64;
            assert!(times < 8.0, "the archive was read {times:.1} times");
        }
    }
}

/// D-801: an archive longer than `--max-size` comes in pieces that follow one
/// another: no byte is written twice, and the last piece ends where the end of
/// the archive comes within reach, or where a cut archive stops. The first
/// piece of an intact one says how long the archive is.
#[test]
fn the_pieces_of_a_long_zip_do_not_overlap() {
    let archive = zip(1000, 3000, false);
    let mut opts = options();
    opts.max_size = 256 * 1024;
    let len = archive.bytes.len();
    let within_reach = archive.entries.iter().find(|&&at| len - at <= 256 * 1024);
    for (file, end) in [
        (&archive.bytes[..], *within_reach.unwrap()),
        (archive.cut(), archive.last()),
    ] {
        let found = scan(file, &opts);
        let mut next = 0;
        for (at, size, status) in found.written() {
            assert_eq!((at, status), (next, Status::Truncated));
            next += size;
        }
        assert!(next >= end, "only {next} of {end} bytes are written");
        assert!(found.report.files.len() < 20, "{:?}", found.written());
        let said = |note: &str| note.contains(&format!("{len} byte(s) long, more than --max-size"));
        let telling: Vec<_> = found
            .report
            .files
            .iter()
            .filter(|f| f.notes.iter().any(|note| said(note)))
            .map(|f| f.seq)
            .collect();
        let intact = file.len() == len;
        assert_eq!(telling, if intact { vec![1] } else { vec![] });
        let times = found.read as f64 / file.len() as f64;
        assert!(times < 8.0, "the archive was read {times:.1} times");
    }
}

/// D-801: the warning about an archive that is not written because it is
/// longer than `--max-size` names its real length, once.
#[test]
fn an_archive_over_the_size_limit_is_named_with_its_length() {
    let archive = zip(1000, 3000, false);
    let mut opts = options();
    opts.max_size = 256 * 1024;
    opts.max_truncated_size = 64 * 1024;
    let found = scan(&archive.bytes, &opts);
    let mut warnings = found.report.warnings.iter();
    let warning = warnings
        .find(|w| w.code == "TRUNCATED_TOO_LARGE")
        .expect("the archive is reported");
    let whole = format!("is complete and {} byte(s) long", archive.bytes.len());
    assert!(warning.message.contains(&whole), "{}", warning.message);
    assert_eq!(warning.offset, Some(AT as u64));
}

/// D-801: the entries of a cut archive run straight into another, intact
/// one. The directory says where that one starts, and it is written whole.
#[test]
fn a_zip_right_behind_the_rest_of_another_is_written() {
    let rest = zip(40, 2000, false);
    let whole = zip(30, 2000, false);
    let mut file = rest.bytes[..rest.directory].to_vec();
    let start = file.len();
    file.extend_from_slice(&whole.bytes);
    let found = scan(&file, &options());
    assert_eq!(
        found.written(),
        [(start, whole.bytes.len(), Status::Complete)]
    );
    // Also when the walk from the first entry stops at the size limit.
    let mut opts = options();
    opts.max_size = whole.bytes.len() as u64 + 10;
    let found = scan(&file, &opts);
    assert!(
        found
            .written()
            .contains(&(start, whole.bytes.len(), Status::Complete)),
        "{:?}",
        found.written()
    );
}

/// D-801: a cut archive over `--max-truncated-size` is reported once, not
/// once per entry. The part that fits is still written, once.
#[test]
fn a_cut_zip_that_is_too_large_is_reported_once() {
    let archive = zip(300, 700, false);
    let mut opts = options();
    opts.max_truncated_size = 50_000;
    let found = scan(archive.cut(), &opts);
    let end = archive.last();
    let fits = archive.entries.iter().find(|&&at| end - at <= 50_000);
    let at = *fits.unwrap();
    assert_eq!(found.written(), [(at, end - at, Status::Truncated)]);
    assert_eq!(found.warnings("TRUNCATED_TOO_LARGE"), 1);
    assert_eq!(found.report.stats.too_large_truncated, 1);
}

/// D-801: with `--complete-only` a cut archive counts once as well.
#[test]
fn a_cut_zip_is_skipped_once_by_complete_only() {
    let archive = zip(300, 700, false);
    let mut opts = options();
    opts.complete_only = true;
    let found = scan(archive.cut(), &opts);
    assert_eq!(found.written(), []);
    assert_eq!(found.report.stats.skipped_complete_only, 1);
    assert_eq!(found.report.stats.suppressed_zip_parts, 298);
}

/// D-801: `--on-read-error skip` leaves out a file that needs unreadable
/// bytes. The entries behind the bad place do not need them.
#[test]
fn entries_behind_an_unreadable_place_are_still_written() {
    let archive = zip(20, 3000, false);
    let bad = (archive.entries[4] + 1000, 512);
    let found = scan_with(archive.cut(), &options(), Some(bad));
    let at = archive.entries[5];
    assert_eq!(
        found.written(),
        [(at, archive.last() - at, Status::Truncated)]
    );
    assert_eq!(found.warnings("CANDIDATE_SKIPPED_UNREADABLE"), 1);
}
