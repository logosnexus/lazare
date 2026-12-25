//! D-800: ZIP archives whose end is missing. Nothing that only a later entry
//! holds may be lost.

mod common;

use common::{scan_options, MemSource};
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanOptions, ScanReport};
use lazare::signatures::{FileType, Status};
use std::sync::{Arc, Mutex};

/// Where the archive under test starts in the image.
const AT: usize = 4096;

/// A stored ZIP and where its parts are.
struct Zip {
    bytes: Vec<u8>,
    /// Offset of every local header.
    entries: Vec<usize>,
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

/// `count` entries of `len` bytes each.
fn zip(count: usize, len: usize) -> Zip {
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
        for value in [20u16, 0, 0, 0, 0x21] {
            shared.extend_from_slice(&value.to_le_bytes());
        }
        let name_len = u16::try_from(name.len()).unwrap().to_le_bytes();
        let offset = bytes.len();
        entries.push(offset);
        bytes.extend_from_slice(b"PK\x03\x04");
        bytes.extend_from_slice(&shared);
        bytes.extend_from_slice(&sizes);
        bytes.extend_from_slice(&name_len);
        bytes.extend_from_slice(&[0; 2]);
        bytes.extend_from_slice(name.as_bytes());
        bytes.extend_from_slice(&data);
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
    Zip { bytes, entries }
}

struct Scan {
    report: ScanReport,
    /// The bytes of each output, in report order.
    files: Vec<Vec<u8>>,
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

/// Scan `file` between two runs of zeros.
fn scan(file: &[u8], opts: &ScanOptions) -> Scan {
    let mut image = vec![0u8; AT];
    image.extend_from_slice(file);
    image.extend_from_slice(&[0u8; 8192]);
    let source = MemSource::new(image);
    let dir = tempfile::tempdir().unwrap();
    let input = ScanInput {
        source: &source,
        image: "zips.raw",
        image_identity: None,
        image_len: source.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &Arc::new(Mutex::new(Vec::new())),
        skip_unreadable: false,
        interrupt: None,
    };
    let report = run_scan(&input, opts, &ScanContext::default()).unwrap();
    let files = report
        .files
        .iter()
        .map(|f| std::fs::read(dir.path().join(&f.path)).unwrap())
        .collect();
    Scan { report, files }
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
    let archive = zip(9, 3000);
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
