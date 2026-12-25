use super::*;

struct VecSource(Vec<u8>);

impl ImageSource for VecSource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let take = buf.len().min(self.0.len() - start);
        buf[..take].copy_from_slice(&self.0[start..start + take]);
        Ok(take)
    }
}

/// H-38: the one-pass worker must keep exactly the candidate prefix and
/// count that the historical count-then-scan pair produced.
#[test]
fn single_pass_keeps_the_scan_task_prefix() {
    let mut data = vec![0u8; 64 * 1024];
    data[100..104].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    data[20_000..20_008].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    data[40_000..40_008].copy_from_slice(b"%PDF-1.4");
    data[60_000..60_004].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    let source = VecSource(data.clone());
    let opts = ScanOptions::default();
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let types = [FileType::Jpeg, FileType::Png, FileType::Pdf];
    let ctx = CandidateScanCtx {
        source: &source,
        types: &types,
        opts: &opts,
        volumes: &[],
        stop: &stop,
    };
    let task = Task {
        start: 0,
        scan_len: data.len() as u64,
        read_len: data.len() as u64,
        extent_end: data.len() as u64,
        extent_id: 0,
    };
    let combined = count_scan_task(&ctx, &task, &mut Vec::new()).unwrap();
    assert_eq!(combined.count, 4);
    let mut scan_scratch = Vec::new();
    let expected = scan_task(
        &ctx,
        &task,
        &Progress::new(data.len() as u64),
        combined.count,
        &mut scan_scratch,
    )
    .unwrap();
    assert_eq!(combined.hits.len(), expected.len());
    for (got, want) in combined.hits.iter().zip(&expected) {
        assert_eq!((got.offset, got.kind), (want.offset, want.kind));
    }
}

/// H-38: the bounded hit list must stop at the cap while the count stays
/// authoritative, so `find_candidates` knows when to re-read.
#[test]
fn single_pass_caps_the_hit_list_but_not_the_count() {
    let mut data = vec![0u8; (SCAN_HITS_PER_TASK + 8) * 8];
    for index in 0..SCAN_HITS_PER_TASK + 8 {
        let at = index * 8;
        data[at..at + 4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    }
    let source = VecSource(data);
    let opts = ScanOptions::default();
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let ctx = CandidateScanCtx {
        source: &source,
        types: &[FileType::Jpeg],
        opts: &opts,
        volumes: &[],
        stop: &stop,
    };
    let task = Task {
        start: 0,
        scan_len: source.0.len() as u64,
        read_len: source.0.len() as u64,
        extent_end: source.0.len() as u64,
        extent_id: 0,
    };
    let combined = count_scan_task(&ctx, &task, &mut Vec::new()).unwrap();
    assert_eq!(combined.count, SCAN_HITS_PER_TASK + 8);
    assert_eq!(combined.hits.len(), SCAN_HITS_PER_TASK);
}

/// H-60: a source that trips the interrupt during its first read makes
/// the walker abort. Such a chunk was not completely header-searched and
/// must not be credited as read.
struct TripSource {
    data: Vec<u8>,
    interrupt: Interrupt,
}

impl ImageSource for TripSource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.interrupt.request();
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.data.len());
        let take = buf.len().min(self.data.len() - start);
        buf[..take].copy_from_slice(&self.data[start..start + take]);
        Ok(take)
    }
}

#[test]
fn interrupted_walker_does_not_claim_the_chunk_as_read() {
    let mut data = vec![0u8; 4096];
    data[0..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
    let interrupt = Interrupt::new();
    let source = TripSource {
        data,
        interrupt: interrupt.clone(),
    };
    let opts = ScanOptions::default();
    let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt));
    let ctx = CandidateScanCtx {
        source: &source,
        types: &[FileType::Jpeg],
        opts: &opts,
        volumes: &[],
        stop: &stop,
    };
    let task = Task {
        start: 0,
        scan_len: source.len(),
        read_len: source.len(),
        extent_end: source.len(),
        extent_id: 0,
    };
    let batch = count_scan_task(&ctx, &task, &mut Vec::new()).unwrap();
    assert!(
        !batch.read,
        "an aborted walker was credited as a fully read chunk"
    );
}

/// H-60: installing a scan replaces the handler target. A signal must not
/// keep stopping the previous scan, and the second dispatch only asks the
/// current scan to force, never exits from the handler.
#[test]
fn interrupt_handler_targets_only_the_latest_scan() {
    let first = install_interrupt_handler().unwrap();
    let second = install_interrupt_handler().unwrap();
    assert_eq!(super::interrupt::dispatch_interrupt(), 1);
    assert!(!first.requested(), "the replaced scan was interrupted");
    assert!(second.requested(), "the current scan was not interrupted");
    assert!(!second.forced(), "one signal must only request a stop");
    assert_eq!(super::interrupt::dispatch_interrupt(), 2);
    assert!(second.forced(), "the second signal must force the exit");
    // D-122: dispatching only counts; the exit of the third signal lives
    // in the ctrlc handler, so this call must return.
    assert_eq!(super::interrupt::dispatch_interrupt(), 3);
}

/// H-38: a failed temporary-file cleanup is visible as a warning instead
/// of being silently discarded.
#[test]
fn cleanup_failure_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("not-a-file");
    std::fs::create_dir(&path).unwrap();
    let mut warnings = Vec::new();
    let mut stats = ScanStats::default();
    discard_output_tmp(&path, &mut warnings, &mut stats);
    assert_eq!(stats.cleanup_failed, 1);
    assert!(
        warnings
            .iter()
            .any(|warning| warning.code == "OUTPUT_CLEANUP_FAILED"),
        "no cleanup warning: {warnings:?}"
    );
}

/// D-804: small files wait for a full batch. Large ones go out sooner, but
/// never before `SYNC_BATCH_MIN` files are staged, as before.
#[test]
fn d804_a_batch_is_due_by_count_or_by_data() {
    use output::{batch_is_due, SYNC_BATCH_BYTES, SYNC_BATCH_MAX, SYNC_BATCH_MIN};
    let due = |files, bytes| batch_is_due(SyncMode::Batch, files, bytes);
    assert!(due(SYNC_BATCH_MAX, 0));
    assert!(due(SYNC_BATCH_MIN, SYNC_BATCH_BYTES));
    assert!(!due(SYNC_BATCH_MIN - 1, u64::MAX));
    assert_eq!(
        due(SYNC_BATCH_MIN, SYNC_BATCH_BYTES - 1),
        SYNC_BATCH_MAX == SYNC_BATCH_MIN
    );
    // The other modes rename every file as soon as it is written.
    assert!(batch_is_due(SyncMode::Each, 1, 0));
    assert!(batch_is_due(SyncMode::None, 1, 0));
}
