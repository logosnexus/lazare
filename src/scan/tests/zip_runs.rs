//! D-801: where the entries behind a ZIP header lead, against the verdict of
//! the analyzer on the same bytes.

use super::*;
use crate::io::tests::MemSource;
use crate::signatures::{analyze_with_limits, Need, PdfEofMode, ValidationLimits};

/// Reproducible pseudo-random numbers.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % limit
    }

    /// Bytes among which `P` and `K` are common.
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len)
            .map(|_| b"PK\x03\x04\x07\x08ab"[self.below(8)])
            .collect()
    }
}

/// How the sizes of an entry are stored.
#[derive(Clone, Copy, PartialEq)]
enum Sizes {
    Header,
    Descriptor,
    /// A descriptor without its optional signature.
    BareDescriptor,
}

/// An archive of stored entries. `prefix` is added to every offset of the
/// directory, as if the archive started that much earlier.
fn archive(entries: &[(Vec<u8>, Sizes)], prefix: usize, comment: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (index, (data, sizes)) in entries.iter().enumerate() {
        let name = format!("entry-{index}");
        let mut known = crc32fast::hash(data).to_le_bytes().to_vec();
        known.extend_from_slice(&(data.len() as u32).to_le_bytes());
        known.extend_from_slice(&(data.len() as u32).to_le_bytes());
        let flags = if *sizes == Sizes::Header { 0u8 } else { 8 };
        let fixed = [20, 0, flags, 0, 0, 0, 0, 0, 0x21, 0];
        let offset = (prefix + out.len()) as u32;
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&fixed);
        out.extend_from_slice(if flags == 0 { &known } else { &[0; 12] });
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        if *sizes == Sizes::Descriptor {
            out.extend_from_slice(b"PK\x07\x08");
        }
        if flags != 0 {
            out.extend_from_slice(&known);
        }
        central.extend_from_slice(b"PK\x01\x02\x14\0");
        central.extend_from_slice(&fixed);
        central.extend_from_slice(&known);
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let directory = (prefix + out.len()) as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&directory.to_le_bytes());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
    out
}

/// A candidate at every local header signature of `image`.
fn candidates(image: &[u8]) -> Vec<Candidate> {
    memchr::memmem::find_iter(image, b"PK\x03\x04")
        .map(|offset| Candidate {
            offset: offset as u64,
            extent_end: image.len() as u64,
            extent_id: 0,
            kind: FileType::Zip,
        })
        .collect()
}

fn options() -> ScanOptions {
    ScanOptions {
        max_size: 1 << 20,
        ..ScanOptions::default()
    }
}

/// What the pass says about one candidate.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fate {
    Nothing,
    /// The archive starts at this offset.
    Archive(u64),
    Cut(u64),
    Unknown,
}

fn follow(source: &dyn ImageSource, candidates: &[Candidate], opts: &ScanOptions) -> Vec<Fate> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let budget = Arc::new(MemoryBudget::new(64 << 20));
    let runs = ZipRuns::follow(
        (source, candidates),
        (opts, None),
        &pool,
        &Stop::never(),
        &budget,
    )
    .unwrap();
    let fates = candidates
        .iter()
        .map(|cand| match runs.lead(cand) {
            Lead::Nothing => Fate::Nothing,
            Lead::Cut(at) => Fate::Cut(at),
            Lead::Directory(at) => Fate::Archive(runs.archive(at).unwrap().start),
            Lead::Unknown => Fate::Unknown,
            Lead::Entry(next) => panic!("{next} is not resolved"),
        })
        .collect();
    drop(runs);
    assert_eq!(*budget.used.lock().unwrap(), 0, "all charges are returned");
    fates
}

/// The analyzer agrees with `lead` about the archive at `offset`.
fn check(image: &[u8], offset: u64, lead: Fate) {
    let need = analyze_with_limits(
        FileType::Zip,
        &image[offset as usize..],
        true,
        PdfEofMode::Smart,
        ValidationLimits::default(),
    );
    let expected = match need {
        Need::Analyzed(found) if found.complete => Fate::Archive(offset),
        Need::Analyzed(found) => Fate::Cut(offset + found.end as u64),
        Need::Reject(reason) if reason.contains("larger ZIP archive") => {
            assert!(
                matches!(lead, Fate::Archive(start) if start != offset),
                "{offset}: {lead:?}, but the analyzer says {reason}"
            );
            return;
        }
        // The archive starts here, but its directory is not usable.
        Need::Reject(reason) if reason.contains("first central record") => Fate::Archive(offset),
        Need::Reject(reason) if reason.contains("ZIP64 archives") => {
            assert!(!matches!(lead, Fate::Nothing | Fate::Cut(_)), "{lead:?}");
            return;
        }
        Need::Reject(reason) => {
            assert!(!reason.contains("directory"), "{reason}");
            Fate::Nothing
        }
        Need::More | Need::WorkLimit => panic!("no verdict at {offset}"),
    };
    assert_eq!(lead, expected, "at {offset}");
}

/// Intact, cut, damaged and headless archives, with every way to store the
/// sizes and data full of ZIP signatures: each candidate leads where the
/// analyzer's walk ends.
#[test]
fn d801_leads_agree_with_the_analyzer() {
    let mut numbers = Numbers(0x5eed);
    let mut seen = [0usize; 4];
    for round in 0..600 {
        let entries: Vec<_> = (0..1 + numbers.below(7))
            .map(|_| {
                let len = numbers.below(400);
                let sizes = [Sizes::Header, Sizes::Descriptor, Sizes::BareDescriptor];
                (numbers.bytes(len), sizes[numbers.below(3)])
            })
            .collect();
        let prefix = if numbers.below(4) == 0 { 77 } else { 0 };
        let mut image = archive(&entries, prefix, &b"a comment"[..numbers.below(10)]);
        match round % 3 {
            0 => {}
            1 => image.truncate(1 + numbers.below(image.len())),
            _ => {
                let at = numbers.below(image.len());
                image[at] ^= 1 << numbers.below(8);
            }
        }
        // The walk may not run into what is behind the archive.
        image.extend_from_slice(&[0u8; 64]);
        let found = candidates(&image);
        let leads = follow(&MemSource::new(image.clone()), &found, &options());
        for (cand, lead) in found.iter().zip(leads) {
            check(&image, cand.offset, lead);
            seen[match lead {
                Fate::Nothing => 0,
                Fate::Archive(start) if start == cand.offset => 1,
                Fate::Archive(_) => 2,
                _ => 3,
            }] += 1;
        }
    }
    assert!(seen.iter().all(|&count| count > 100), "{seen:?}");
}

/// The descriptor of a streamed entry is found wherever the end of a read
/// block falls.
#[test]
fn d801_a_descriptor_across_a_block_border_is_found() {
    let opts = options();
    let stop = Stop::never();
    for sizes in [Sizes::Descriptor, Sizes::BareDescriptor] {
        for len in 0..200usize {
            let data = vec![b'P'; len];
            let image = archive(&[(data, sizes), (vec![1; 5], Sizes::Header)], 0, b"");
            let second = memchr::memmem::rfind(&image, b"PK\x03\x04").unwrap() as u64;
            let source = MemSource::new(image.clone());
            let mut walker = Walker::new(&source, &opts, &stop);
            walker.block_len = 48;
            let end = walker.entry_end(0, image.len() as u64);
            assert_eq!(end.ok(), Some(Some(second)), "{len} data bytes");
        }
    }
}

/// An entry no output can hold ends the run in front of it, and an end record
/// further away than `--max-size` is not looked for.
#[test]
fn d801_the_size_limit_ends_a_run() {
    let image = archive(
        &[
            (vec![1; 100], Sizes::Header),
            (vec![2; 5000], Sizes::Header),
            (vec![3; 100], Sizes::Header),
        ],
        0,
        b"",
    );
    let found = candidates(&image);
    let offsets: Vec<u64> = found.iter().map(|cand| cand.offset).collect();
    let mut opts = options();
    opts.max_size = 5000;
    assert_eq!(
        follow(&MemSource::new(image.clone()), &found, &opts),
        [Fate::Cut(offsets[1]), Fate::Nothing, Fate::Archive(0)]
    );
    opts.max_size = 5100;
    assert_eq!(
        follow(&MemSource::new(image), &found, &opts),
        [Fate::Archive(0); 3]
    );
}

/// What the walk cannot find out is left to the analyzer: a work limit that
/// is too small, a source that cannot be read, a ZIP64 archive that does not
/// say where it starts, and a pool without room for the list.
#[test]
fn d801_an_unknown_lead_settles_nothing() {
    let entry = || (vec![1; 3000], Sizes::Descriptor);
    let image = archive(&[entry(), entry()], 0, b"");
    let found = candidates(&image);
    let source = MemSource::new(image.clone());
    let mut opts = options();
    opts.max_work_per_candidate = 1024;
    assert_eq!(follow(&source, &found, &opts), [Fate::Unknown; 2]);

    let mut zip64 = image.clone();
    let record = memchr::memmem::rfind(&zip64, b"PK\x05\x06").unwrap();
    zip64[record + 16..record + 20].copy_from_slice(&[0xff; 4]);
    assert_eq!(
        follow(&MemSource::new(zip64), &found, &options()),
        [Fate::Unknown; 2]
    );

    let short = MemSource::new(image[..3500].to_vec());
    assert_eq!(follow(&short, &found, &options()), [Fate::Unknown; 2]);

    let pool = rayon::ThreadPoolBuilder::new().num_threads(1);
    let budget = Arc::new(MemoryBudget::new(1000));
    let opts = options();
    let mut runs = ZipRuns::follow(
        (&source, &found),
        (&opts, None),
        &pool.build().unwrap(),
        &Stop::never(),
        &budget,
    )
    .unwrap();
    assert!(runs.entries.is_empty());
    assert_eq!(*budget.used.lock().unwrap(), 0);
    let batch = runs.batch(&found, 16);
    assert_eq!((batch.carve.len(), batch.settled(), batch.len), (2, 0, 2));
}

/// A ZIP64 end record says where the archive starts.
#[test]
fn d801_a_zip64_archive_is_one_run() {
    let mut image = archive(
        &[(vec![1; 50], Sizes::Header), (vec![2; 50], Sizes::Header)],
        0,
        b"",
    );
    let record = memchr::memmem::rfind(&image, b"PK\x05\x06").unwrap();
    let directory = memchr::memmem::find(&image, b"PK\x01\x02").unwrap() as u64;
    let mut end = b"PK\x06\x06".to_vec();
    end.extend_from_slice(&44u64.to_le_bytes());
    end.extend_from_slice(&[0; 36]);
    end.extend_from_slice(&directory.to_le_bytes());
    image.splice(record..record, end);
    let found = candidates(&image);
    assert_eq!(found.len(), 2);
    assert_eq!(
        follow(&MemSource::new(image), &found, &options()),
        [Fate::Archive(0); 2]
    );
}
