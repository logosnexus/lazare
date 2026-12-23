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
    let source = CountingSource::new(data);
    let extent_end = (CLUSTER * 6) as u64;
    let flags = gap_cluster_flags(
        &source,
        0,
        CLUSTER as u64,
        extent_end / CLUSTER as u64 + 1,
        &Stop::new(Instant::now(), Duration::ZERO, None),
        Instant::now() + Duration::from_secs(60),
    )
    .unwrap();
    for (index, flag) in flags.tail_plausible.iter().enumerate().take(6) {
        let offset = at(index) as u64;
        assert_eq!(
            *flag,
            tail_window_plausible(&source, offset),
            "cluster {index} decided differently by the cached flag"
        );
    }
}

/// D-143 (LZ-04): flags for an extent larger than the budget are never
/// allocated for the whole extent. The head gets flags for the clusters
/// it can join, charged to the budget while it holds them; with no room
/// at all it gets empty flags. A cache hit shares the cached flags.
#[test]
fn d143_gap_flags_are_charged_before_allocation() {
    const CLUSTER: u64 = 4096;
    let source = CountingSource::new(vec![0u8; 64 * CLUSTER as usize]);
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    // A 4 TiB extent would need 3 GiB of flags; the budget is 64 KiB.
    let request = GapFlagRequest {
        key: (0, CLUSTER, 4u64 << 40),
        head: 8 * CLUSTER,
        span: 16 * CLUSTER,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    // Room for this head's clusters but not for a two-block window
    // (D-144): the window is held by the guard and not cached.
    let budget = MemoryBudget::new(gap_flag_bytes(17) + 8);
    let mut cache = GapFlagCache::default();
    let (flags, permit) = cache.fetch(&source, &budget, &stop, &request).unwrap();
    assert_eq!(flags.start, 8 * CLUSTER);
    assert_eq!(flags.filler.len(), 17);
    assert!(flags.bytes() <= gap_flag_bytes(17));
    assert!(flags.filler(8 * CLUSTER));
    assert!(!flags.filler(7 * CLUSTER), "before the window is unknown");
    assert_eq!(
        permit.as_ref().map(BudgetGuard::held),
        Some(gap_flag_bytes(17))
    );
    assert!(cache.entries.is_empty() && cache.windows.is_empty());
    drop(permit);
    assert_eq!(*budget.used.lock().unwrap(), 0);
    let budget = MemoryBudget::new(64 * 1024);

    // No room even for the window: empty flags, nothing charged.
    let tiny = MemoryBudget::new(8);
    let (flags, permit) = cache.fetch(&source, &tiny, &stop, &request).unwrap();
    assert!(flags.filler.is_empty() && permit.is_none());
    assert_eq!(*tiny.used.lock().unwrap(), 0);

    // An extent that fits is cached once and shared on a hit.
    let small = GapFlagRequest {
        key: (0, CLUSTER, 64 * CLUSTER),
        ..request
    };
    let (first, permit) = cache.fetch(&source, &budget, &stop, &small).unwrap();
    assert!(permit.is_none());
    let (second, _) = cache.fetch(&source, &budget, &stop, &small).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(cache.bytes, first.bytes());
    assert_eq!(*budget.used.lock().unwrap(), cache.bytes);
    budget.release(cache.bytes);
}

/// D-144 (LZ-14): the report's commit comes from the marker string that
/// can be read out of a binary that cannot be run on the host.
#[test]
fn d144_build_commit_comes_from_the_marker() {
    let marker = format!("lazare-build-commit={}\0", build_commit());
    assert_eq!(BUILD_COMMIT_MARKER, marker);
    assert_eq!(build_commit(), env!("LAZARE_GIT_COMMIT"));
}

/// D-144 (LZ-16): when the extent is too large to cache whole, heads in
/// the same span-sized block share one cached window instead of each
/// re-reading their clusters; the window cache stays bounded and charged.
#[test]
fn d144_nearby_heads_share_a_cached_window() {
    const CLUSTER: u64 = 4096;
    let source = CountingSource::new(vec![0u8; 256 * CLUSTER as usize]);
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let request = |head: u64| GapFlagRequest {
        key: (0, CLUSTER, 4u64 << 40),
        head,
        span: 16 * CLUSTER,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let budget = MemoryBudget::new(64 * 1024);
    let mut cache = GapFlagCache::default();

    let (first, permit) = cache
        .fetch(&source, &budget, &stop, &request(18 * CLUSTER))
        .unwrap();
    assert!(permit.is_none(), "the window is cached, not guarded");
    assert_eq!(first.start, 16 * CLUSTER, "aligned to the block");
    assert_eq!(first.filler.len(), 32, "two blocks cover head + span");
    assert!(first.filler(18 * CLUSTER) && first.filler(34 * CLUSTER));
    let reads = source.reads.load(Ordering::SeqCst);
    assert!(reads > 0);

    // Another head in the same block: no new reads, same flags.
    let (second, permit) = cache
        .fetch(&source, &budget, &stop, &request(31 * CLUSTER))
        .unwrap();
    assert!(permit.is_none());
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(source.reads.load(Ordering::SeqCst), reads);

    // Heads in later blocks add windows up to the bound; the oldest is
    // evicted and its bytes released.
    for block in 2..2 + GAP_FLAG_WINDOWS as u64 {
        let _ = cache
            .fetch(&source, &budget, &stop, &request(block * 16 * CLUSTER))
            .unwrap();
    }
    assert_eq!(cache.windows.len(), GAP_FLAG_WINDOWS);
    assert!(cache
        .windows
        .iter()
        .all(|(_, flags, _)| !Arc::ptr_eq(flags, &first)));
    assert_eq!(cache.bytes, GAP_FLAG_WINDOWS as u64 * gap_flag_bytes(32));
    assert_eq!(*budget.used.lock().unwrap(), cache.bytes);

    // A tighter budget evicts the cached windows before giving up on one.
    let tight = MemoryBudget::new(gap_flag_bytes(32));
    let mut cache = GapFlagCache::default();
    let _ = cache.fetch(&source, &tight, &stop, &request(0)).unwrap();
    let (flags, permit) = cache
        .fetch(&source, &tight, &stop, &request(64 * CLUSTER))
        .unwrap();
    assert!(permit.is_none());
    assert_eq!(flags.start, 64 * CLUSTER);
    assert_eq!(cache.windows.len(), 1);
    assert_eq!(*tight.used.lock().unwrap(), gap_flag_bytes(32));
    budget.release(GAP_FLAG_WINDOWS as u64 * gap_flag_bytes(32));
    assert_eq!(*budget.used.lock().unwrap(), 0);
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
    let error = gap_cluster_flags(
        &source,
        0,
        4096,
        u64::MAX >> 2,
        &Stop::new(Instant::now(), Duration::ZERO, None),
        Instant::now() + Duration::from_secs(60),
    )
    .err()
    .expect("the allocator cannot hold 2^62 flags");
    assert!(crate::scan::budget::is_fatal(&error), "{error:#}");
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
}
