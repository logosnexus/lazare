//! D-622, D-623: the join enumeration ends at the fragment deadline, and the
//! PNG chunk-CRC oracle handles a cut inside a chunk's CRC bytes.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

const CLUSTER: u64 = 512;

struct CountingSource {
    data: Vec<u8>,
    reads: AtomicU64,
}

impl CountingSource {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            reads: AtomicU64::new(0),
        }
    }

    fn reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }
}

impl ImageSource for CountingSource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - start);
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        Ok(n)
    }
}

fn volume(len: u64) -> FsInfo {
    FsInfo {
        kind: crate::fs::FsKind::Fat32,
        offset: 0,
        length: len,
        bytes_per_sector: 512,
        sectors_per_cluster: 1,
        cluster_size: CLUSTER,
        data_start: 0,
        total_clusters: len / CLUSTER,
        free_clusters: len / CLUSTER,
        free_extents: vec![Extent { offset: 0, len }],
        partition_index: None,
        partition_type: None,
        label: None,
        details: std::collections::BTreeMap::new(),
        fat_cache: None,
        boot_at: None,
    }
}

/// Bytes with no filler, no zero window and no file header.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8 | 1
        })
        .collect()
}

fn chunk(ctype: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(ctype);
    out.extend_from_slice(data);
    let mut crc = Hasher::new();
    crc.update(ctype);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
    out
}

fn png_start() -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    out.extend_from_slice(&chunk(b"IHDR", &ihdr));
    out
}

struct Fixture {
    source: CountingSource,
    fs: FsInfo,
    cand: Candidate,
    extents: Vec<Extent>,
    opts: ScanOptions,
    budget: MemoryBudget,
    stop: Stop,
    gap_flags: RefCell<GapFlagCache>,
}

impl Fixture {
    fn new(data: Vec<u8>, kind: FileType) -> Self {
        let len = data.len() as u64;
        Self {
            source: CountingSource::new(data),
            fs: volume(len),
            cand: Candidate {
                offset: 0,
                extent_end: len,
                extent_id: 0,
                kind,
            },
            extents: vec![Extent { offset: 0, len }],
            opts: ScanOptions {
                fragment_recovery: true,
                validate: ValidationMode::Decode,
                ..ScanOptions::default()
            },
            budget: MemoryBudget::new(64 * 1024 * 1024),
            stop: Stop::never(),
            gap_flags: RefCell::new(GapFlagCache::default()),
        }
    }

    fn joins(
        &self,
        footers: &[u64],
        declared: Option<u64>,
        frag_deadline: Instant,
    ) -> Vec<FragmentJoin> {
        candidate_joins(
            &CandidateJoinsCtx {
                source: &self.source,
                cand: &self.cand,
                fs: &self.fs,
                extents: &self.extents,
                opts: &self.opts,
                budget: &self.budget,
                stop: &self.stop,
                frag_deadline,
                gap_flags: &self.gap_flags,
                declared,
            },
            footers,
        )
        .unwrap()
    }
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

/// D-623 (review R17): a cut inside a chunk's four CRC bytes leaves the first
/// CRC bytes in the head and the rest in the tail. The oracle reads the
/// stored CRC from both and hashes only the chunk's data, so the join is
/// found.
#[test]
fn d623_png_cut_inside_the_crc_bytes_is_joined() {
    let mut file = png_start();
    // The IDAT data ends one byte before the first cluster boundary, so the
    // cut at 512 leaves one CRC byte in the head and three in the tail.
    let idat_len = CLUSTER as usize - 1 - (file.len() + 8);
    file.extend_from_slice(&chunk(b"IDAT", &noise(idat_len)));
    file.extend_from_slice(&chunk(b"IEND", &[]));
    let cut = CLUSTER as usize;
    assert!(file.len() > cut && file.len() - cut < 16);
    // Head, one cluster of another file's bytes, then the tail.
    let mut data = file[..cut].to_vec();
    data.extend_from_slice(&noise(CLUSTER as usize));
    data.extend_from_slice(&file[cut..]);
    let footer_end = data.len() as u64;
    data.resize(8 * CLUSTER as usize, 0);
    let fixture = Fixture::new(data, FileType::Png);
    let joins = fixture.joins(&[footer_end], None, later());
    assert!(
        joins.iter().any(|join| join.png_oracle
            && join.cut == CLUSTER
            && join.tail_start == 2 * CLUSTER
            && join.footer_end == footer_end
            && join.gap_clusters == 1),
        "{joins:?}"
    );
}

/// D-622 (review R16): every join enumeration, the footer joins, the joins of
/// a head that declares its length and the PNG chunk-boundary joins, ends at
/// the fragment deadline. The gap flags are cached first, so the enumeration
/// itself is what the expired deadline has to stop.
#[test]
fn d622_join_enumeration_ends_at_the_fragment_deadline() {
    // Footer joins: plausible tails everywhere.
    let data = noise(64 * CLUSTER as usize);
    let footers = [40 * CLUSTER + 10, 60 * CLUSTER + 3];
    let fixture = Fixture::new(data, FileType::Jpeg);
    assert!(!fixture.joins(&footers, None, later()).is_empty());
    let reads = fixture.source.reads();
    assert!(fixture.joins(&footers, None, Instant::now()).is_empty());
    assert_eq!(
        fixture.source.reads(),
        reads,
        "nothing read past the deadline"
    );

    // A head that declares its length: a filler gap behind its fourth cluster.
    let mut data = noise(64 * CLUSTER as usize);
    data[3 * CLUSTER as usize..4 * CLUSTER as usize].fill(0);
    let fixture = Fixture::new(data, FileType::Sqlite);
    let declared = Some(16 * CLUSTER);
    assert!(fixture
        .joins(&[], declared, later())
        .iter()
        .any(|join| join.cut == 3 * CLUSTER && join.gap_clusters == 1));
    let reads = fixture.source.reads();
    assert!(fixture.joins(&[], declared, Instant::now()).is_empty());
    assert_eq!(
        fixture.source.reads(),
        reads,
        "nothing read past the deadline"
    );

    // PNG chunk-boundary joins: valid chunks past the first cluster, then
    // bytes that are no chunk, so every gap behind the cut at 512 is probed.
    let mut data = png_start();
    data.extend_from_slice(&chunk(b"tEXt", &noise(600)));
    data.extend_from_slice(&[0xFF; 64]);
    data.resize(64 * CLUSTER as usize, 0xFF);
    let fixture = Fixture::new(data, FileType::Png);
    let footer = [32 * CLUSTER];
    fixture.joins(&footer, None, later());
    let reads = fixture.source.reads();
    assert!(reads > fixture.opts.max_gap, "the boundary joins read");
    assert!(fixture.joins(&footer, None, Instant::now()).is_empty());
    assert_eq!(
        fixture.source.reads(),
        reads,
        "nothing read past the deadline"
    );
}

fn png_stitch(sha256: &str) -> CarvedData {
    CarvedData {
        candidate: Candidate {
            offset: 0,
            extent_end: 1 << 20,
            extent_id: 0,
            kind: FileType::Png,
        },
        payload: PayloadSpec::Join {
            fragments: Vec::new(),
        },
        output_len: 4096,
        analysis: Analysis {
            end: 4096,
            complete: true,
            score: 100,
            width: None,
            height: None,
            notes: Vec::new(),
            repair_suffix: &[],
            integrity_checks: Vec::new(),
            validated_prefix: 0,
        },
        sha256: sha256.to_string(),
        sha256_original: None,
        repaired: false,
        repair_suffix: Vec::new(),
        crop_repair: false,
        recovered_rows: None,
        total_rows: None,
        validation: Validation::Decoded,
        validity: Validity::Verified,
        tail_trimmed_bytes: 0,
        validation_notes: Vec::new(),
        validated_bytes: 4096,
        validation_checks: Vec::new(),
        fragments: Vec::new(),
        checks: None,
        confidence: Some(100),
        alternatives: None,
        join: None,
        join_alternatives: None,
        custom: None,
    }
}

fn oracle_join(cut: u64, gap: u64) -> FragmentJoin {
    FragmentJoin {
        cut,
        tail_start: cut + gap * CLUSTER,
        footer_end: 1 << 16,
        gap_clusters: gap,
        gap_matches: gap,
        png_oracle: true,
    }
}

fn oracle_result(stitches: &[(FragmentJoin, &str)]) -> CarvedData {
    let mut state = JoinAttemptState::new(100);
    for (join, sha256) in stitches {
        let data = png_stitch(sha256);
        state.note_oracle(join, &data);
        state.alternatives += 1;
        state.checks += 1;
        state.note_success(join, data);
    }
    finish_oracle_join(state).unwrap()
}

/// D-624 (review R18): two PNG chunk-CRC stitches with other geometry but the
/// same bytes are one solution, so the result stays `verified` with a single
/// row; other bytes still make it `suspect`.
#[test]
fn d624_png_oracle_stitches_with_the_same_bytes_are_one_solution() {
    let same = oracle_result(&[
        (oracle_join(CLUSTER, 1), "aa"),
        (oracle_join(2 * CLUSTER, 2), "aa"),
    ]);
    assert_eq!(same.validity, Validity::Verified);
    assert!(same.join.as_ref().unwrap().unique);
    assert!(same.join_alternatives.is_none());

    let other = oracle_result(&[
        (oracle_join(CLUSTER, 1), "aa"),
        (oracle_join(2 * CLUSTER, 2), "bb"),
    ]);
    assert_eq!(other.validity, Validity::Suspect);
    assert_eq!(other.join_alternatives.as_ref().unwrap().len(), 2);
}

/// D-632 (review R35): the D-502 regression. The gap-flag cache's charge is
/// held for as long as the cache, and both end together when it is dropped.
#[test]
fn d632_gap_flag_charge_lives_as_long_as_the_cache() {
    let budget = MemoryBudget::new(64 * 1024 * 1024);
    let source = CountingSource::new(noise(64 * CLUSTER as usize));
    let held = HeldGapFlags::new(&budget);
    let request = GapFlagRequest {
        key: (0, CLUSTER, 64 * CLUSTER),
        head: 0,
        span: 64 * CLUSTER,
        deadline: later(),
    };
    let (flags, guard) = held
        .cache
        .borrow_mut()
        .fetch(&source, &budget, &Stop::never(), &request)
        .unwrap();
    assert!(guard.is_none(), "the whole extent is cached");
    let weak = Arc::downgrade(&flags);
    drop(flags);
    let bytes = held.cache.borrow().bytes;
    assert!(bytes > 0);
    // Nothing returns the charge while the cache holds the flags.
    assert_eq!(*budget.used.lock().unwrap(), bytes);
    assert!(weak.upgrade().is_some());
    drop(held);
    assert!(weak.upgrade().is_none(), "the flags are freed");
    assert_eq!(*budget.used.lock().unwrap(), 0, "and their charge returned");
}

/// D-632 (review R35): the D-504 regression. The PNG CRC tail probes share
/// one buffer charged to `--max-memory`: when the pool holds the head but not
/// that buffer, no tail is read and no CRC join is offered; with one byte
/// more the join is found, and every charge is returned afterwards. An
/// expired fragment deadline reads nothing.
#[test]
fn d632_png_crc_tail_buffer_is_charged_and_the_deadline_ends_the_probes() {
    let mut file = png_start();
    let idat_len = CLUSTER as usize - 1 - (file.len() + 8);
    file.extend_from_slice(&chunk(b"IDAT", &noise(idat_len)));
    file.extend_from_slice(&chunk(b"IEND", &[]));
    let cut = CLUSTER as usize;
    let mut data = file[..cut].to_vec();
    data.extend_from_slice(&noise(CLUSTER as usize));
    data.extend_from_slice(&file[cut..]);
    let footer_end = data.len() as u64;
    data.resize(8 * CLUSTER as usize, 0);
    let mut fixture = Fixture::new(data, FileType::Png);
    // The head is the whole 4 KiB extent; the longest tail is the three CRC
    // bytes behind the cut.
    let limit = 16 * 1024u64;
    let head = 8 * CLUSTER;
    let tail = 3u64;
    fixture.budget = MemoryBudget::new(limit);
    let probe = |fixture: &Fixture, free: u64, deadline: Instant| {
        let held = limit - free;
        assert!(fixture.budget.try_reserve(held, "test").unwrap());
        let joins = png_crc_joins(
            &CandidateJoinsCtx {
                source: &fixture.source,
                cand: &fixture.cand,
                fs: &fixture.fs,
                extents: &fixture.extents,
                opts: &fixture.opts,
                budget: &fixture.budget,
                stop: &fixture.stop,
                frag_deadline: deadline,
                gap_flags: &fixture.gap_flags,
                declared: None,
            },
            &[footer_end],
        )
        .unwrap();
        fixture.budget.release(held);
        assert_eq!(*fixture.budget.used.lock().unwrap(), 0, "charges returned");
        joins
    };

    let reads = fixture.source.reads();
    assert!(probe(&fixture, head + tail - 1, later()).is_empty());
    assert_eq!(fixture.source.reads(), reads + 1, "only the head is read");

    let joins = probe(&fixture, head + tail, later());
    assert!(
        joins
            .iter()
            .any(|join| join.png_oracle && join.cut == CLUSTER && join.tail_start == 2 * CLUSTER),
        "{joins:?}"
    );

    let reads = fixture.source.reads();
    assert!(probe(&fixture, limit, Instant::now()).is_empty());
    assert_eq!(
        fixture.source.reads(),
        reads,
        "nothing read past the deadline"
    );
}

/// D-723 (review P10): a head whose join enumeration the fragment deadline
/// ends before any join is kept leaves the stage timed out
/// (`FRAGMENT_TIME_LIMIT`, `nondeterministic_stop`), and so does a JPEG head
/// that reaches the PNG chain fallback past the deadline. Before, both
/// returned with the flag unset, and a last head left the run looking
/// complete.
#[test]
fn d723_a_deadline_reached_in_join_enumeration_marks_the_time_limit() {
    let data = noise(64 * CLUSTER as usize);
    let footers = vec![40 * CLUSTER + 10, 60 * CLUSTER + 3];
    let mut fixture = Fixture::new(data, FileType::Jpeg);
    fixture.opts.frag_time_limit = Duration::from_millis(1);
    let budget = Arc::new(MemoryBudget::new(64 * 1024 * 1024));
    let found: HashMap<FileType, Vec<u64>> = [(FileType::Jpeg, footers)].into_iter().collect();
    let declared = HashMap::new();
    let mut state = FragmentScanState::new(Instant::now(), &[], &fixture.opts, &[]);
    std::thread::sleep(Duration::from_millis(5));
    let ctx = FragmentJoinCtx {
        source: &fixture.source,
        cand: &fixture.cand,
        fs: &fixture.fs,
        found: &found,
        declared: &declared,
        extents: &fixture.extents,
        opts: &fixture.opts,
        budget: &budget,
        stop: &fixture.stop,
        frag_deadline: state.deadline(&fixture.opts),
        gap_flags: &fixture.gap_flags,
    };
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    assert!(
        attempt_head_joins(&ctx, &mut state, &mut warnings, &mut errors)
            .unwrap()
            .is_none()
    );
    assert!(state.time_limit, "join enumeration cut by the deadline");

    let mut state = FragmentScanState::new(Instant::now(), &[], &fixture.opts, &[]);
    std::thread::sleep(Duration::from_millis(5));
    assert!(
        png_chain::attempt_png_chain(&ctx, &mut state, &mut warnings, &mut errors)
            .unwrap()
            .is_none()
    );
    assert!(state.time_limit, "a JPEG head past the deadline");
}
