use super::*;

/// D-143 (LZ-09): B-06 fragment recovery is opt-in for library callers,
/// as it is for `lazare scan` without `--fragment-recovery`.
#[test]
fn d143_fragment_recovery_is_off_by_default() {
    assert!(!ScanOptions::default().fragment_recovery);
}

/// H-39 P6: the footer pass must not read past the last head's usable
/// window. A footer beyond it can never be joined, so scanning there only
/// costs I/O (the sparse multi-GiB p4 regression).
#[test]
fn footer_scan_stops_at_head_window() {
    let len = 4 * 1024 * 1024u64;
    let footer = 3 * 1024 * 1024u64;
    let mut data = vec![0u8; len as usize];
    data[footer as usize..footer as usize + 2].copy_from_slice(&[0xFF, 0xD9]);
    let window = 1024 * 1024u64;

    let source = CountingSource::new(data.clone());
    let extents = [Extent { offset: 0, len }];
    let budget = MemoryBudget::new(64 * 1024 * 1024);
    let found = find_footers(
        &source,
        &extents,
        &[FileType::Jpeg],
        &ScanOptions::default(),
        &budget,
        &FooterBounds::up_to(&[(0, window)]),
        None,
    )
    .unwrap();
    assert!(found[&FileType::Jpeg].is_empty());
    // Chunks read one 16-byte overlap past the window; nothing past that.
    assert!(
        source.max_read_end.load(Ordering::SeqCst) <= window + 16,
        "footer scan read to {} for a {} byte window",
        source.max_read_end.load(Ordering::SeqCst),
        window
    );

    let source = CountingSource::new(data);
    let found = find_footers(
        &source,
        &extents,
        &[FileType::Jpeg],
        &ScanOptions::default(),
        &budget,
        &FooterBounds::up_to(&[(0, len)]),
        None,
    )
    .unwrap();
    assert_eq!(found[&FileType::Jpeg], vec![footer + 2]);
}

/// H-39 P4: the cached `tail_plausible` flag must be byte-for-byte the same
/// decision as the uncached 32-byte probe it replaces.
#[test]
fn cached_tail_probe_matches_uncached_probe() {
    const CLUSTER: usize = 4096;
    let mut data = vec![0u8; CLUSTER * 6];
    let at = |index: usize| index * CLUSTER;
    // 0: zeros; 1: JPEG header; 2: ordinary bytes; 3: zero prefix with a
    // non-zero second half; 4: PNG header; 5: PDF header.
    data[at(1)..at(1) + 3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
    for byte in &mut data[at(2)..at(3)] {
        *byte = 0x41;
    }
    data[at(4)..at(4) + 8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    data[at(5)..at(5) + 5].copy_from_slice(b"%PDF-");
    data.extend_from_slice(&[0x41; 32]);
    let source = CountingSource::new(data);
    // The last cluster of 32 bytes is too short for the 64-byte sample.
    let count = 7;
    let mut window = GapFlagWindow::default();
    let request = GapFlagRequest {
        cluster_size: CLUSTER as u64,
        head: 0,
        count,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let budget = MemoryBudget::new(1024);
    let flags = window
        .cover(&source, &budget, &Stop::never(), &request)
        .unwrap();
    for index in 0..count {
        assert_eq!(
            flags.tail_plausible(index),
            Some(tail_window_plausible(&source, index * CLUSTER as u64)),
            "cluster {index} decided differently by the cached flag"
        );
    }
    assert_eq!(flags.tail_plausible(6), Some(true));
}

/// D-143 (LZ-04): gap flags are charged to `--max-memory` before they are
/// allocated, one byte for each cluster the head can reach. With no room for
/// them they are unknown, and nothing stays charged.
#[test]
fn d143_gap_flags_are_charged_before_allocation() {
    const CLUSTER: u64 = 4096;
    let source = CountingSource::new(vec![0u8; 64 * CLUSTER as usize]);
    let stop = Stop::never();
    let request = |count: u64| GapFlagRequest {
        cluster_size: CLUSTER,
        head: 8 * CLUSTER,
        count,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let budget = MemoryBudget::new(17);
    let mut window = GapFlagWindow::default();
    let flags = window.cover(&source, &budget, &stop, &request(17)).unwrap();
    assert!(flags.filler(0) && flags.filler(16));
    assert_eq!(flags.tail_plausible(16), Some(false));
    assert!(!flags.filler(17), "behind the window is unknown");
    assert_eq!(flags.tail_plausible(17), None);
    assert_eq!(window.charged, 17);
    assert_eq!(*budget.used.lock().unwrap(), 17);

    let flags = window.cover(&source, &budget, &stop, &request(18)).unwrap();
    assert_eq!(flags.tail_plausible(0), None);
    assert_eq!(window.charged, 0);
    assert_eq!(*budget.used.lock().unwrap(), 0);
}

/// D-144 (LZ-14): the report's commit comes from the marker string that
/// can be read out of a binary that cannot be run on the host.
#[test]
fn d144_build_commit_comes_from_the_marker() {
    let marker = format!("lazare-build-commit={}\0", build_commit());
    assert_eq!(BUILD_COMMIT_MARKER, marker);
    assert_eq!(build_commit(), env!("LAZARE_GIT_COMMIT"));
}

/// D-810: the gap flags move along with the heads. Each cluster is read once,
/// and only when a head can reach it; a head that comes out of order or in a
/// volume with other clusters starts anew.
#[test]
fn d810_gap_flags_read_each_reachable_cluster_once() {
    const CLUSTER: u64 = 4096;
    let mut data = vec![0u8; 256 * CLUSTER as usize];
    data[30 * CLUSTER as usize..31 * CLUSTER as usize].fill(0x41);
    data[31 * CLUSTER as usize..][..64]
        .copy_from_slice(&std::array::from_fn::<u8, 64, _>(|i| i as u8));
    data[31 * CLUSTER as usize..][..5].copy_from_slice(b"%PDF-");
    let source = CountingSource::new(data);
    let stop = Stop::never();
    let budget = MemoryBudget::new(64 * 1024);
    let mut window = GapFlagWindow::default();
    let mut reads = |head: u64, count: u64, cluster_size: u64| {
        let before = source.reads.load(Ordering::SeqCst);
        let request = GapFlagRequest {
            cluster_size,
            head: head * CLUSTER,
            count,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        let flags = window.cover(&source, &budget, &stop, &request).unwrap();
        // The answers belong to the head of this request.
        for (cluster, filler, explains, tail) in [
            (29, true, true, false),
            (30, true, true, true),
            (31, false, true, false),
        ] {
            if cluster_size == CLUSTER && (head..head + count).contains(&cluster) {
                let index = cluster - head;
                assert_eq!(flags.filler(index), filler, "cluster {cluster}");
                assert_eq!(flags.explains_gap(index), explains, "cluster {cluster}");
                assert_eq!(flags.tail_plausible(index), Some(tail), "cluster {cluster}");
            }
        }
        source.reads.load(Ordering::SeqCst) - before
    };
    assert_eq!(reads(10, 17, CLUSTER), 17);
    assert_eq!(reads(12, 10, CLUSTER), 0, "inside the window");
    assert_eq!(reads(20, 17, CLUSTER), 10, "only what lies behind it");
    assert_eq!(reads(100, 5, CLUSTER), 5, "nothing in between");
    assert_eq!(reads(28, 6, CLUSTER), 6, "out of order");
    assert_eq!(reads(28, 6, 512), 6, "other clusters");
    assert_eq!(
        window.charged, 17,
        "one byte per cluster of the longest window"
    );
    assert_eq!(*budget.used.lock().unwrap(), window.charged);
    window.clear(&budget);
    assert_eq!(*budget.used.lock().unwrap(), 0);
    let end = source.max_read_end.load(Ordering::SeqCst);
    assert_eq!(end, 104 * CLUSTER + 64, "nothing behind the last cluster");
}

/// H-39: keeping the best `limit` joins in a heap yields exactly the same
/// prefix (and order) as a full sort followed by truncation.
#[test]
fn bounded_join_pool_matches_sort_truncate() {
    let joins: Vec<FragmentJoin> = (0..64u64)
        .map(|index| FragmentJoin {
            cut: 1_000 + index * 8,
            tail_start: 2_000 + index * 8,
            footer_end: 3_000 + index * 8,
            gap_clusters: index % 7 + 1,
            gap_matches: index % 3,
            png_oracle: false,
        })
        .collect();
    for limit in [1usize, 2, 5, 16, 64, 128] {
        let mut pool = BinaryHeap::new();
        for join in &joins {
            offer_join(&mut pool, limit, *join);
        }
        let mut got: Vec<FragmentJoin> = pool.into_iter().map(|ranked| ranked.join).collect();
        got.sort_by_key(join_rank);
        let mut expected = joins.clone();
        expected.sort_by_key(join_rank);
        expected.truncate(limit);
        let got_keys: Vec<JoinRank> = got.iter().map(join_rank).collect();
        let expected_keys: Vec<JoinRank> = expected.iter().map(join_rank).collect();
        assert_eq!(got_keys, expected_keys, "limit {limit}");
    }
}

struct CountingSource {
    data: Vec<u8>,
    max_read_end: AtomicU64,
    reads: AtomicU64,
    bytes: AtomicU64,
}

impl CountingSource {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            max_read_end: AtomicU64::new(0),
            reads: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
        }
    }
}

impl ImageSource for CountingSource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.data.len());
        let take = buf.len().min(self.data.len() - start);
        buf[..take].copy_from_slice(&self.data[start..start + take]);
        self.bytes.fetch_add(take as u64, Ordering::SeqCst);
        let end = (start + take) as u64;
        self.max_read_end.fetch_max(end, Ordering::SeqCst);
        Ok(take)
    }
}

/// D-291: the footer scan reads only the chunks that meet a head's window,
/// and a JPEG end marker that straddles two 1 MiB chunks is found.
#[test]
fn d291_footer_scan_uses_the_windows_and_finds_straddling_markers() {
    let mib = 1024 * 1024u64;
    let len = 8 * mib;
    let mut data = vec![0u8; len as usize];
    // FF in the last byte of chunk 6, D9 in the first byte of chunk 7.
    let marker = 7 * mib - 1;
    data[marker as usize..marker as usize + 2].copy_from_slice(&[0xFF, 0xD9]);
    // A marker before the window must not be read at all.
    data[1024..1026].copy_from_slice(&[0xFF, 0xD9]);
    let source = CountingSource::new(data);
    let extents = [Extent { offset: 0, len }];
    let budget = MemoryBudget::new(64 * 1024 * 1024);
    let windows = [(6 * mib + 10, len)];
    let found = find_footers(
        &source,
        &extents,
        &[FileType::Jpeg],
        &ScanOptions::default(),
        &budget,
        &FooterBounds {
            windows: &windows,
            deadline: None,
        },
        None,
    )
    .unwrap();
    assert_eq!(found[&FileType::Jpeg], vec![marker + 2]);
    // Chunks 6 and 7 only: two reads, none of the first six chunks.
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);

    // An expired fragment deadline ends the scan before the first chunk.
    let source = CountingSource::new(vec![0u8; len as usize]);
    let found = find_footers(
        &source,
        &extents,
        &[FileType::Jpeg],
        &ScanOptions::default(),
        &budget,
        &FooterBounds {
            windows: &windows,
            deadline: Some(Instant::now()),
        },
        None,
    )
    .unwrap();
    assert!(found[&FileType::Jpeg].is_empty());
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);

    assert_eq!(
        merge_windows(vec![(10, 20), (0, 5), (15, 30), (40, 40), (30, 35)]),
        vec![(0, 5), (10, 35)]
    );
}

/// D-503 (review F1): a head that outgrows the first 64 KiB buffer keeps
/// the bytes it has read and reads only the new tail. Before, every growth
/// step read the head again from its start.
#[test]
fn d503_growing_a_head_reads_only_the_new_tail() {
    let photo = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/d155_photo.png"),
    )
    .unwrap();
    // A 50 KB text chunk after IHDR takes the PNG past 64 KiB.
    let text = [b"Comment\0".as_slice(), &vec![b'x'; 50_000]].concat();
    let mut chunk = (text.len() as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(b"tEXt");
    chunk.extend_from_slice(&text);
    let mut crc = crc32fast::Hasher::new();
    crc.update(b"tEXt");
    crc.update(&text);
    chunk.extend_from_slice(&crc.finalize().to_be_bytes());
    let mut data = photo[..33].to_vec();
    data.extend_from_slice(&chunk);
    data.extend_from_slice(&photo[33..]);
    assert!(data.len() > 64 * 1024 && data.len() < 128 * 1024);
    data.resize(1024 * 1024, 0);
    let source = CountingSource::new(data);
    let cand = Candidate {
        offset: 0,
        extent_end: 1024 * 1024,
        extent_id: 0,
        kind: FileType::Png,
    };
    let budget = MemoryBudget::new(64 * 1024 * 1024);
    let probe = deep_validate_head(
        &source,
        &cand,
        &ScanOptions::default(),
        &budget,
        &Stop::new(Instant::now(), Duration::ZERO, None),
        &mut HashMap::new(),
        None,
    )
    .unwrap();
    assert!(probe.deep_valid, "{probe:?}");
    assert_eq!(source.bytes.load(Ordering::SeqCst), 128 * 1024);
    assert_eq!(*budget.used.lock().unwrap(), 0);
}

/// D-505 (review N-S2): the PNG chunk-CRC probes of the head pass read
/// nothing for a candidate the pass would not visit (off a cluster
/// boundary), stop at the fragment deadline and stop once
/// `--max-frag-candidates` heads are found.
#[test]
fn d505_png_crc_probes_are_bounded() {
    const CLUSTER: u64 = 4096;
    let photo = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/d155_photo.png"),
    )
    .unwrap();
    // Three PNGs cut short inside a chunk, one per 64 KiB.
    let len = 4 * 64 * 1024u64;
    let mut data = vec![0u8; len as usize];
    for at in [0usize, 64 * 1024, 128 * 1024] {
        data[at..at + 8192].copy_from_slice(&photo[..8192]);
    }
    let fs = FsInfo {
        kind: crate::fs::FsKind::Fat32,
        offset: 0,
        length: len,
        bytes_per_sector: 512,
        sectors_per_cluster: 8,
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
    };
    let candidate = |offset: u64| Candidate {
        offset,
        extent_end: len,
        extent_id: 0,
        kind: FileType::Png,
    };
    let candidates = [candidate(0), candidate(64 * 1024), candidate(128 * 1024)];
    let opts = ScanOptions {
        fragment_recovery: true,
        validate: crate::signatures::ValidationMode::Decode,
        ..ScanOptions::default()
    };
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let budget = MemoryBudget::new(64 * 1024 * 1024);
    let later = Instant::now() + Duration::from_secs(60);
    // D-621: only the heads the pass would otherwise skip are probed.
    let probe = |source: &CountingSource, cands: &[Candidate], opts: &ScanOptions, deadline| {
        let skipped = cands
            .iter()
            .map(|cand| ((cand.offset, cand.kind), false))
            .collect();
        png_crc_join_heads(
            source,
            (cands, std::slice::from_ref(&fs), &skipped),
            (opts, &stop, deadline),
            &budget,
            &mut Vec::new(),
        )
        .0
    };

    let source = CountingSource::new(data.clone());
    assert_eq!(probe(&source, &candidates, &opts, later).len(), 3);

    // Off a cluster boundary: never visited by the head pass, never read.
    let source = CountingSource::new(data.clone());
    assert!(probe(&source, &[candidate(100)], &opts, later).is_empty());
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);

    // The fragment deadline has passed: nothing is read.
    let source = CountingSource::new(data.clone());
    assert!(probe(&source, &candidates, &opts, Instant::now()).is_empty());
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);

    // One head allowed: the probing ends after the first.
    let one = ScanOptions {
        max_frag_candidates: 1,
        ..opts
    };
    let source = CountingSource::new(data);
    assert_eq!(probe(&source, &candidates, &one, later).len(), 1);
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    assert_eq!(*budget.used.lock().unwrap(), 0);
}

/// D-621 (review R15): a PNG chunk-CRC probe is a unit of work. A head the
/// pass visits anyway is not probed, and the probes stop at
/// `--max-frag-candidates` whether or not they found a head, saying so.
#[test]
fn d621_png_crc_probes_are_counted_work() {
    const CLUSTER: u64 = 4096;
    let photo = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/d155_photo.png"),
    )
    .unwrap();
    // Two candidates whose bytes hold no PNG, then a PNG cut short.
    let len = 4 * 64 * 1024u64;
    let mut data = vec![0u8; len as usize];
    data[128 * 1024..128 * 1024 + 8192].copy_from_slice(&photo[..8192]);
    let fs = FsInfo {
        kind: crate::fs::FsKind::Fat32,
        offset: 0,
        length: len,
        bytes_per_sector: 512,
        sectors_per_cluster: 8,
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
    };
    let candidate = |offset: u64| Candidate {
        offset,
        extent_end: len,
        extent_id: 0,
        kind: FileType::Png,
    };
    let candidates = [candidate(0), candidate(64 * 1024), candidate(128 * 1024)];
    let stop = Stop::never();
    let budget = MemoryBudget::new(64 * 1024 * 1024);
    let later = Instant::now() + Duration::from_secs(60);
    let probe = |source: &CountingSource, required: bool, max: usize| {
        let required = candidates
            .iter()
            .map(|cand| ((cand.offset, cand.kind), required))
            .collect();
        let opts = ScanOptions {
            fragment_recovery: true,
            validate: crate::signatures::ValidationMode::Decode,
            max_frag_candidates: max,
            ..ScanOptions::default()
        };
        png_crc_join_heads(
            source,
            (&candidates, std::slice::from_ref(&fs), &required),
            (&opts, &stop, later),
            &budget,
            &mut Vec::new(),
        )
    };

    // Every probe allowed: the third head is found, the limit is not hit.
    let source = CountingSource::new(data.clone());
    let (found, limit) = probe(&source, false, 3);
    assert_eq!(found.len(), 1);
    assert!(!limit);
    assert_eq!(source.reads.load(Ordering::SeqCst), 3);

    // Two probes allowed: two empty probes use them up, and the limit says so.
    let source = CountingSource::new(data.clone());
    let (found, limit) = probe(&source, false, 2);
    assert!(found.is_empty());
    assert!(limit);
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);

    // Heads the pass visits anyway are never probed.
    let source = CountingSource::new(data);
    let (found, limit) = probe(&source, true, 3);
    assert!(found.is_empty());
    assert!(!limit);
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
    assert_eq!(*budget.used.lock().unwrap(), 0);
}

/// D-507 (review R4): gap flags whose charge was granted but which the
/// allocator still refuses end the scan as an allocation failure, as a
/// fragment head does, instead of a silent miss.
#[test]
fn d507_refused_gap_flags_are_a_fatal_allocation_failure() {
    let source = CountingSource::new(vec![0u8; 4096]);
    let request = GapFlagRequest {
        cluster_size: 4096,
        head: 0,
        count: u64::MAX >> 2,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let error = GapFlagWindow::default()
        .cover(
            &source,
            &MemoryBudget::new(u64::MAX),
            &Stop::never(),
            &request,
        )
        .err()
        .expect("the allocator cannot hold 2^62 flags");
    assert!(crate::scan::budget::is_fatal(&error), "{error:#}");
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
}
