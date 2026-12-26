use super::*;
use crate::io::tests::MemSource;
use std::collections::BTreeSet;

/// Where a file of [`image`] starts. No chunk of the header search starts
/// there, so a read that does comes from the carve.
fn slot(number: usize) -> usize {
    number * 32 * 1024 + 512
}

/// The same small PNG in slots 1 to `count`. Every fifth is cut short.
fn image(count: usize) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("bench/corpus/png/png_05_1bit_400x300.png");
    let png = std::fs::read(path).unwrap();
    let mut data = vec![0u8; slot(count + 1)];
    for number in 1..=count {
        let len = if number % 5 == 0 { 4000 } else { png.len() };
        data[slot(number)..][..len].copy_from_slice(&png[..len]);
    }
    data
}

/// Runs `event` when a read starts at `at`.
struct EventSource<'a> {
    data: MemSource,
    at: u64,
    event: &'a (dyn Fn() + Sync),
}

impl ImageSource for EventSource<'_> {
    fn len(&self) -> u64 {
        self.data.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if offset == self.at {
            (self.event)();
        }
        self.data.read_at(offset, buf)
    }
}

/// Scan [`image`] with one thread. `event` happens when the carve reaches the
/// file in slot 30; `skip` leaves out files with bytes in one of `regions`.
fn scan(
    out: &Path,
    (interrupt, event): (&Interrupt, &(dyn Fn() + Sync)),
    (regions, skip): (&RegionLog, bool),
) -> ScanReport {
    let source = EventSource {
        data: MemSource::new(image(40)),
        at: slot(30) as u64,
        event,
    };
    let input = ScanInput {
        source: &source,
        image: "mem",
        image_identity: None,
        image_len: source.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: out,
        unreadable_regions: regions,
        skip_unreadable: skip,
        interrupt: Some(interrupt.clone()),
    };
    let opts = ScanOptions {
        types: vec![FileType::Png],
        mode: ScanMode::Raw,
        threads: 1,
        ..ScanOptions::default()
    };
    run_scan(&input, &opts, &ScanContext::default()).unwrap()
}

fn names_on_disk(out: &Path) -> BTreeSet<String> {
    let entries = std::fs::read_dir(out).unwrap();
    entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// D-805: a stop in the middle of the carve keeps the complete files carved
/// before it, under the names that a full run gives them, and says how many
/// carved files are missing.
#[test]
fn d805_a_stop_during_the_carve_keeps_the_files_before_it() {
    let whole = tempfile::tempdir().unwrap();
    let regions = RegionLog::default();
    let interrupt = Interrupt::new();
    let full = scan(whole.path(), (&interrupt, &|| ()), (&regions, false));
    assert_eq!(full.files.len(), 40);

    let out = tempfile::tempdir().unwrap();
    let stop = || {
        interrupt.request();
    };
    let report = scan(out.path(), (&interrupt, &stop), (&regions, false));
    assert!(report.interrupted);
    let written: Vec<_> = report
        .files
        .iter()
        .map(|f| (f.path.clone(), f.sha256.clone()))
        .collect();
    // One thread carves four candidates at a time: 1 to 28 are decided when
    // the stop comes, and 5, 10, 15, 20 and 25 of them are truncated. 29
    // (complete) and 30 (truncated) are carved, but not written any more.
    assert_eq!(written.len(), 23, "{written:?}");
    let all: BTreeSet<_> = full
        .files
        .iter()
        .map(|f| (f.path.clone(), f.sha256.clone()))
        .collect();
    assert!(written.iter().all(|file| all.contains(file)));
    let listed: BTreeSet<_> = written.iter().map(|(path, _)| path.clone()).collect();
    assert_eq!(names_on_disk(out.path()), listed, "no other file is left");
    assert_eq!(report.stats.carved, 23);
    let stop = report
        .warnings
        .iter()
        .find(|w| w.code == "INTERRUPTED")
        .unwrap();
    assert!(
        stop.message
            .contains("7 carved file(s) were not written, 1 of them complete"),
        "{}",
        stop.message
    );
}

/// D-805: a complete file is written during the carve, so by then it is
/// checked against the bytes that could not be read: labelled, or left out
/// with `--on-read-error skip`, which leaves no gap in the numbers.
#[test]
fn d805_unreadable_bytes_are_seen_before_a_file_is_written() {
    // In the second file (complete) and in the fifth (truncated).
    let lost = [2, 5].map(|number| budget_tests::region(slot(number) as u64 + 1024, 512));
    let regions = RegionLog::new(Mutex::new(lost.to_vec()));
    let interrupt = Interrupt::new();
    let out = tempfile::tempdir().unwrap();
    let report = scan(out.path(), (&interrupt, &|| ()), (&regions, false));
    assert_eq!(report.files.len(), 40);
    for file in &report.files {
        let (path, reason) = (&file.path, &file.validity_reason);
        let failed = reason == "failed_check:overlaps_unreadable_region";
        assert_eq!(failed, file.seq == 2, "{path}: {reason}");
        let mut notes = file.notes.iter();
        let noted = notes.any(|note| note.contains("overlaps unreadable region"));
        assert_eq!(
            noted,
            [2, 5].contains(&file.seq),
            "{path}: {:?}",
            file.notes
        );
    }

    let out = tempfile::tempdir().unwrap();
    let report = scan(out.path(), (&interrupt, &|| ()), (&regions, true));
    let offsets: Vec<u64> = report.files.iter().map(|file| file.offset).collect();
    let mut expected: Vec<u64> = (1..=40).map(|number| slot(number) as u64).collect();
    expected.retain(|&offset| offset != slot(2) as u64 && offset != slot(5) as u64);
    assert_eq!(offsets, expected);
    assert!(report.files.iter().map(|file| file.seq).eq(1..=38));
    assert_eq!(names_on_disk(out.path()).len(), 38);
    assert_eq!(report.stats.rejected, 2);
    let mut warnings = report.warnings.iter();
    let skipped = warnings.find(|w| w.code == "CANDIDATE_SKIPPED_UNREADABLE");
    assert_eq!(skipped.unwrap().count, Some(2));
}

/// D-805: a written file stays in the report even if a later read of its bytes
/// fails; its own reads gave the same bytes twice.
#[test]
fn d805_a_written_file_is_not_left_out_later() {
    let regions = RegionLog::default();
    let lose = || {
        let lost = [2, 35].map(|number| budget_tests::region(slot(number) as u64 + 1024, 512));
        regions.lock().unwrap().extend(lost);
    };
    let out = tempfile::tempdir().unwrap();
    let report = scan(out.path(), (&Interrupt::new(), &lose), (&regions, true));
    // The second is written when the read at slot 30 fails, the 35th is not.
    // The 35th is a truncated one, which would be written at the end.
    let missing: Vec<usize> = (1..=40)
        .filter(|&number| {
            report
                .files
                .iter()
                .all(|file| file.offset != slot(number) as u64)
        })
        .collect();
    assert_eq!(missing, [35]);
    assert_eq!(report.stats.rejected, 1);
    assert_eq!(names_on_disk(out.path()).len(), 39);
}

/// A small generator, so that a failure can be repeated from its seed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
}

/// Carved files at random places, many at the same offset or inside others.
/// `None` stands for a candidate that gave no file.
fn random_outcomes(rng: &mut Rng) -> Vec<(u64, Option<CarvedData>)> {
    const KINDS: [FileType; 5] = [
        FileType::Jpeg,
        FileType::Png,
        FileType::Pdf,
        FileType::Zip,
        FileType::Sqlite,
    ];
    let mut found = Vec::new();
    for _ in 0..rng.below(40) {
        let offset = 16 * rng.below(60);
        let kind = KINDS[rng.below(5) as usize];
        let len = 16 * (1 + rng.below(30));
        let file = (rng.below(5) > 0).then(|| {
            let mut file = budget_tests::custom_record(offset, len);
            file.custom = None;
            file.candidate.kind = kind;
            file.analysis.complete = rng.below(4) > 0;
            file.sha256 = format!("{:064x}", rng.below(20));
            if rng.below(3) > 0 {
                file.validity = Validity::Verified;
            }
            file
        });
        found.push((offset, kind, file));
    }
    found.sort_by_key(|(offset, kind, _)| (*offset, *kind as u8));
    found.dedup_by_key(|(offset, kind, _)| (*offset, *kind as u8));
    found
        .into_iter()
        .map(|(offset, _, file)| (offset, file))
        .collect()
}

/// D-805: files that are decided while the carve goes on are those that one
/// pass over all of them keeps, wherever the batches end.
#[test]
fn d805_files_decided_in_batches_are_those_of_one_pass() {
    let bytes: Vec<u8> = b"stream\n0123456789"
        .iter()
        .copied()
        .cycle()
        .take(2048)
        .collect();
    let source = MemSource::new(bytes);
    let digest = |file: &CarvedData| (file.candidate.offset, file.candidate.kind, file.output_len);
    let summary = |stats: &ScanStats, warnings: &[Warning]| {
        let warnings: Vec<_> = warnings.iter().map(|w| w.message.clone()).collect();
        (format!("{stats:?}"), warnings)
    };
    let mut nested = 0;
    for seed in 1..400u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let found = random_outcomes(&mut rng);
        let opts = ScanOptions {
            suppress_nested: true,
            dedupe_hashes: rng.below(2) == 0,
            verified_only: rng.below(3) == 0,
            ..ScanOptions::default()
        };
        let outcome = |file: &Option<CarvedData>| match file {
            Some(file) => CarveOutcome::Carved(Box::new(file.clone())),
            None => CarveOutcome::Rejected("none".into()),
        };

        let (mut stats, mut warnings, mut errors) = Default::default();
        let mut filter = FileFilter::new(&source, &opts);
        filter.add(
            found.iter().map(|(_, file)| outcome(file)).collect(),
            &mut stats,
            &mut errors,
        );
        let decided = filter.decide(None, &mut stats).count();
        let once: Vec<_> = filter
            .finish(&mut stats, &mut warnings)
            .iter()
            .map(digest)
            .collect();
        assert_eq!(decided, once.len());
        nested += stats.suppressed_nested;
        let once = (once, summary(&stats, &warnings));

        let (mut stats, mut warnings, mut errors) = Default::default();
        let mut filter = FileFilter::new(&source, &opts);
        let mut early = Vec::new();
        let mut rest = found.as_slice();
        while !rest.is_empty() {
            let (batch, after) = rest.split_at(rest.len().min(1 + rng.below(6) as usize));
            rest = after;
            filter.add(
                batch.iter().map(|(_, file)| outcome(file)).collect(),
                &mut stats,
                &mut errors,
            );
            let next = rest.first().map(|(offset, _)| *offset);
            early.extend(filter.decide(next, &mut stats).map(digest));
        }
        let kept: Vec<_> = filter
            .finish(&mut stats, &mut warnings)
            .iter()
            .map(digest)
            .collect();
        assert_eq!(early, kept, "seed {seed}: a decision is final");
        assert_eq!((kept, summary(&stats, &warnings)), once, "seed {seed}");
    }
    assert!(nested > 100, "only {nested} files were inside another");
}

/// D-817: the kept files stay in the list they were gathered in. A copy into
/// a list of their own held every record twice for a moment.
#[test]
fn d817_the_kept_files_are_not_copied() {
    let source = MemSource::new(vec![0u8; 2048]);
    let opts = ScanOptions::default();
    let (mut stats, mut warnings, mut errors) = Default::default();
    let mut filter = FileFilter::new(&source, &opts);
    let file = |number: u64| budget_tests::custom_record(number * 512, 100);
    let outcomes = (0..4).map(|number| CarveOutcome::Carved(Box::new(file(number))));
    filter.add(outcomes.collect(), &mut stats, &mut errors);
    let place = |file: &CarvedData| std::ptr::from_ref(file);
    let decided: Vec<_> = filter.decide(None, &mut stats).map(place).collect();
    let kept = filter.finish(&mut stats, &mut warnings);
    assert_eq!(kept.iter().map(place).collect::<Vec<_>>(), decided);
    assert_eq!(kept.capacity(), kept.len());
}
