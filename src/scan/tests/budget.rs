use super::*;

pub(super) fn region(offset: u64, len: u64) -> UnreadableRegion {
    UnreadableRegion {
        offset,
        len,
        reason: "test".into(),
        detail: None,
    }
}

/// H-42/P17: the snapshot is recorded in completion order, so queries must
/// not assume it is sorted or that region ends are monotone.
#[test]
fn unreadable_index_handles_unsorted_overlapping_regions() {
    let index = UnreadableIndex::new(&[region(100, 10), region(10, 20), region(15, 5)]);
    assert_eq!(index.overlapping(0, 10).map(|r| (r.offset, r.len)), None);
    assert_eq!(
        index.overlapping(0, 11).map(|r| (r.offset, r.len)),
        Some((10, 20))
    );
    assert_eq!(
        index.overlapping(5, 16).map(|r| (r.offset, r.len)),
        Some((10, 20))
    );
    assert_eq!(index.overlapping(30, 35).map(|r| (r.offset, r.len)), None);
    assert_eq!(
        index.overlapping(35, 101).map(|r| (r.offset, r.len)),
        Some((100, 10))
    );
    assert_eq!(
        index.overlapping(105, 106).map(|r| (r.offset, r.len)),
        Some((100, 10))
    );

    // A long region after a short one makes the end offsets non-monotone.
    let index = UnreadableIndex::new(&[region(0, 5), region(10, 1000)]);
    assert_eq!(
        index.overlapping(500, 520).map(|r| (r.offset, r.len)),
        Some((10, 1000))
    );
    assert_eq!(index.overlapping(6, 10).map(|r| (r.offset, r.len)), None);
    assert_eq!(index.overlapping(7, 7).map(|r| (r.offset, r.len)), None);
}

/// H-42/P16: repeated warnings for the same `(code, type)` collapse into
/// the first entry with an additive count; a single warning keeps the old
/// report shape (`count` omitted), and a different type does not collapse.
#[test]
fn warnings_aggregate_by_code_and_type_with_a_count() {
    let warnings = vec![
        Warning::for_candidate("TRUNCATED_TOO_LARGE", "first", FileType::Jpeg, 10, 100),
        Warning::for_candidate("TRUNCATED_TOO_LARGE", "second", FileType::Jpeg, 20, 200),
        Warning::for_candidate("TRUNCATED_TOO_LARGE", "png", FileType::Png, 30, 300),
        Warning::new("FS_DETECTION_FAILED", "one"),
        Warning::new("FS_DETECTION_FAILED", "two"),
    ];
    let aggregated = aggregate_warnings(warnings);
    assert_eq!(aggregated.len(), 3);
    assert_eq!(aggregated[0].message, "first");
    assert_eq!(aggregated[0].offset, Some(10));
    assert_eq!(aggregated[0].size, Some(100));
    assert_eq!(aggregated[0].count, Some(2));
    assert_eq!(aggregated[1].file_type, Some(FileType::Png));
    assert_eq!(aggregated[1].count, None);
    assert_eq!(aggregated[2].code, "FS_DETECTION_FAILED");
    assert_eq!(aggregated[2].count, Some(2));

    let repeated = serde_json::to_value(&aggregated[0]).unwrap();
    assert_eq!(repeated["count"], 2);
    let single = serde_json::to_value(&aggregated[1]).unwrap();
    assert!(
        single.get("count").is_none(),
        "a single warning keeps the uncollapsed shape: {single}"
    );
}

fn wait_for_waiters(budget: &MemoryBudget, target: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while budget.waiters.load(Ordering::SeqCst) < target {
        assert!(
            Instant::now() < deadline,
            "waiter count did not reach {target}"
        );
        std::thread::yield_now();
    }
}

/// H-42/P8: eight threads under a small cap must keep making progress and
/// release every permit.
#[test]
fn concurrent_reserve_and_release_terminates() {
    let budget = Arc::new(MemoryBudget::new(256));
    let mut handles = Vec::new();
    for thread in 0..8u64 {
        let budget = Arc::clone(&budget);
        handles.push(std::thread::spawn(move || {
            let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ thread;
            for _ in 0..2_000 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let bytes = state % 128 + 1;
                let guard = BudgetGuard::reserve(&budget, bytes, "stress").unwrap();
                drop(guard);
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(*budget.used.lock().unwrap(), 0, "permits leaked");
    assert_eq!(budget.waiters.load(Ordering::SeqCst), 0);
}

/// H-48: the growth probe never waits, leaves the accounting unchanged
/// when the delta does not fit, and a later fit is charged exactly once
/// through `absorb`.
#[test]
fn try_reserve_is_non_blocking_and_absorb_extends_the_guard() {
    let budget = MemoryBudget::new(100);
    let mut guard = BudgetGuard::reserve(&budget, 60, "initial").unwrap();
    assert!(!budget.try_reserve(50, "growth").unwrap());
    assert_eq!(*budget.used.lock().unwrap(), 60);
    assert!(budget.try_reserve(40, "growth").unwrap());
    guard.absorb(40);
    assert_eq!(guard.bytes, 100);
    assert_eq!(*budget.used.lock().unwrap(), 100);
    drop(guard);
    assert_eq!(*budget.used.lock().unwrap(), 0);
}

/// H-42/P8 guard: `notify_one` is unsafe with unequal waiters. A 100-byte
/// waiter is queued first, then a 10-byte waiter; 95 of the 100-byte
/// budget is held and 5 bytes are released. Only the 10-byte waiter fits.
/// Waking just the first (100-byte) waiter leaves the fitting one asleep,
/// which this timeout detects.
#[test]
fn release_wakes_a_fitting_waiter_not_only_the_largest() {
    use std::sync::mpsc;

    let budget = Arc::new(MemoryBudget::new(100));
    let held90 = BudgetGuard::reserve(&budget, 90, "held90").unwrap();
    let held5 = BudgetGuard::reserve(&budget, 5, "held5").unwrap();

    let (done_tx, done_rx) = mpsc::channel();
    let big = {
        let budget = Arc::clone(&budget);
        let done = done_tx.clone();
        std::thread::spawn(move || {
            let guard = BudgetGuard::reserve(&budget, 100, "big").unwrap();
            done.send("big").unwrap();
            drop(guard);
        })
    };
    wait_for_waiters(&budget, 1);
    let small = {
        let budget = Arc::clone(&budget);
        let done = done_tx.clone();
        std::thread::spawn(move || {
            let guard = BudgetGuard::reserve(&budget, 10, "small").unwrap();
            done.send("small").unwrap();
            drop(guard);
        })
    };
    wait_for_waiters(&budget, 2);

    drop(held5);
    assert_eq!(
        done_rx.recv_timeout(Duration::from_secs(10)),
        Ok("small"),
        "only the 10-byte waiter fits after the 5-byte release"
    );
    drop(held90);
    assert_eq!(done_rx.recv_timeout(Duration::from_secs(10)), Ok("big"));
    big.join().unwrap();
    small.join().unwrap();
    assert_eq!(budget.waiters.load(Ordering::SeqCst), 0);
}

/// H-53: two workers each hold 40 of 100 and each need 90. Both holders
/// fit initially (80 <= 100), but 40 + 90 does not. A blocking `reserve`
/// waits while still holding, so neither can proceed; `exchange` releases
/// first and both finish.
#[test]
fn exchange_breaks_the_hold_and_wait_cycle() {
    use std::sync::mpsc;
    use std::sync::Barrier;

    let budget = Arc::new(MemoryBudget::new(100));
    let barrier = Arc::new(Barrier::new(2));
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let (done_tx, done_rx) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(10);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let budget = Arc::clone(&budget);
            let barrier = Arc::clone(&barrier);
            let stop = stop.clone();
            let done = done_tx.clone();
            scope.spawn(move || {
                let mut held = BudgetGuard::reserve(&budget, 40, "held").unwrap();
                barrier.wait();
                budget
                    .exchange(held.held(), 90, "exchange", &stop)
                    .expect("both fitting exchanges must succeed");
                held.disarm();
                drop(BudgetGuard::assume(&budget, 90));
                done.send(()).unwrap();
            });
        }
    });
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now());
        done_rx
            .recv_timeout(left)
            .expect("exchange must not deadlock");
    }
    assert_eq!(*budget.used.lock().unwrap(), 0, "permits leaked");
    assert_eq!(budget.waiters.load(Ordering::SeqCst), 0);
}

/// H-53 follow-up (L1): a request that can never fit is a precondition
/// failure. `exchange` returns it before it touches the accounting, so the
/// caller keeps (and later releases) the permit it still owns. The bug was
/// the caller disarming its guard after this error: the permit was lost for
/// the rest of the scan and every later untimed reservation waited for
/// memory that nothing would ever release. This test pins the contract the
/// caller now relies on; the CLI-level proof is
/// `tests/repair_budget.rs::repair_that_cannot_fit_the_budget_keeps_the_file_and_does_not_hang`.
#[test]
fn exchange_too_large_leaves_the_held_permit_untouched() {
    let budget = MemoryBudget::new(100);
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let mut held = BudgetGuard::reserve(&budget, 60, "held").unwrap();
    let result = budget.exchange(held.held(), 101, "too large", &stop);
    assert!(
        matches!(result, Err(BudgetWaitError::TooLarge(_))),
        "unexpected result: {result:?}"
    );
    assert_eq!(
        *budget.used.lock().unwrap(),
        60,
        "TooLarge must not consume the caller's permit"
    );
    held.release();
    assert_eq!(*budget.used.lock().unwrap(), 0, "permits leaked");
}

/// H-53: the other failures happen after the old permit was given back, so
/// the caller must `disarm`; the budget then holds only what others own.
#[test]
fn exchange_interrupted_consumes_the_old_permit() {
    let budget = MemoryBudget::new(100);
    let interrupt = Interrupt::new();
    let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt.clone()));
    let other = BudgetGuard::reserve(&budget, 50, "other").unwrap();
    let mut held = BudgetGuard::reserve(&budget, 40, "held").unwrap();
    interrupt.request();
    let result = budget.exchange(held.held(), 80, "interrupted", &stop);
    held.disarm();
    assert!(
        matches!(result, Err(BudgetWaitError::Interrupted)),
        "unexpected result: {result:?}"
    );
    assert_eq!(
        *budget.used.lock().unwrap(),
        50,
        "the interrupted exchange gave back its 40 bytes and kept the other owner's 50"
    );
    drop(other);
    assert_eq!(*budget.used.lock().unwrap(), 0, "permits leaked");
}

/// H-53: a waiter parked for memory must wake on the stop controller
/// instead of waiting forever. The 50 ms poll bounds the response.
#[test]
fn interruptible_reserve_returns_within_one_poll_after_stop() {
    use std::sync::mpsc;

    let budget = Arc::new(MemoryBudget::new(100));
    let held = BudgetGuard::reserve(&budget, 100, "held").unwrap();
    let interrupt = Interrupt::new();
    let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt.clone()));
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker_budget = Arc::clone(&budget);
        let done = done_tx.clone();
        scope.spawn(move || {
            let result = worker_budget.reserve_interruptible(50, "blocked", &stop);
            done.send(result).unwrap();
        });
        wait_for_waiters(&budget, 1);
        let signalled = Instant::now();
        interrupt.request();
        let result = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("stop must wake the waiter");
        assert!(
            matches!(result, Err(BudgetWaitError::Interrupted)),
            "unexpected result: {result:?}"
        );
        assert!(
            signalled.elapsed() < Duration::from_millis(200),
            "waiter took {:?} to honour stop",
            signalled.elapsed()
        );
    });
    drop(held);
    assert_eq!(*budget.used.lock().unwrap(), 0, "permits leaked");
    assert_eq!(budget.waiters.load(Ordering::SeqCst), 0);
}

/// D-186 (B4): a failed allocation ends the scan, found by its type even
/// under added context; an ordinary candidate error does not.
#[test]
fn d186_allocation_failure_is_fatal_by_type() {
    let failed: anyhow::Error =
        AllocationFailed("cannot reserve the PNG chain buffer".into()).into();
    assert!(is_fatal(&failed));
    assert!(is_fatal(&failed.context("PNG chain at byte 4096")));
    let overflow: anyhow::Error = BudgetWaitError::Overflow("x".into()).into();
    assert!(is_fatal(&overflow.context("y")));
    assert!(!is_fatal(&anyhow::anyhow!("PNG chunk CRC mismatch")));
}

/// D-188 (B5): unfinished image reassembly and a failed footer scan make the
/// run incomplete (exit 3); a failed temp-file cleanup does not.
#[test]
fn d188_exit_three_set() {
    for code in [
        "IMAGE_REASSEMBLY_LIMIT",
        "FRAGMENT_FOOTER_SCAN_FAILED",
        "SCAN_FAILED",
        "METADATA_SKIPPED",
        "FREE_STREAM_SKIPPED",
    ] {
        assert!(Warning::new(code, "x").incomplete(), "{code}");
    }
    assert!(!Warning::new("OUTPUT_CLEANUP_FAILED", "x").incomplete());
}

/// D-340: the reservation that production code uses ends at a stop and
/// reports it as `None`, holding nothing; a request that can never fit stays
/// an error.
#[test]
fn d340_reserve_or_stop_ends_at_a_stop_holding_nothing() {
    use std::sync::mpsc;

    let budget = Arc::new(MemoryBudget::new(100));
    let held = BudgetGuard::reserve(&budget, 100, "held").unwrap();
    let interrupt = Interrupt::new();
    let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt.clone()));
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker_budget = Arc::clone(&budget);
        let stop = &stop;
        scope.spawn(move || {
            let result = BudgetGuard::reserve_or_stop(&worker_budget, 50, "blocked", stop)
                .map(|guard| guard.is_none());
            done_tx.send(result.unwrap()).unwrap();
        });
        wait_for_waiters(&budget, 1);
        interrupt.request();
        let stopped = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("stop must wake the waiter");
        assert!(stopped, "a stopped wait must return no guard");
    });
    drop(held);
    assert_eq!(*budget.used.lock().unwrap(), 0, "permits leaked");
    let never = Stop::never();
    assert!(BudgetGuard::reserve_or_stop(&budget, 101, "too big", &never).is_err());
    assert!(BudgetGuard::reserve_or_stop(&budget, 60, "fits", &never)
        .unwrap()
        .is_some());
}

/// D-309: a held charge lowers the most one request can take, so a request
/// that only fit before it fails at once instead of waiting for memory that
/// is never given back, and the rest of the pool is still usable.
#[test]
fn d309_held_charge_lowers_the_limit_without_counting_twice() {
    let budget = Arc::new(MemoryBudget::new(1000));
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let mut held = HeldCharge::new(&budget);
    assert!(held.try_grow(300, "test").unwrap());
    assert_eq!(budget.limit(), 700);
    assert!(matches!(
        budget.reserve_interruptible(701, "test", &stop),
        Err(BudgetWaitError::TooLarge(_))
    ));
    // Exactly the 700 left fits.
    budget.reserve_interruptible(700, "test", &stop).unwrap();
    budget.release(700);
    assert!(!held.try_grow(701, "test").unwrap());
    held.shrink_to(100);
    assert_eq!(budget.limit(), 900);
    drop(held);
    assert_eq!(budget.limit(), 1000);
    assert_eq!(*budget.used.lock().unwrap(), 0);
}

#[test]
fn d309_discovery_batch_fits_the_pool() {
    use crate::scan::candidates::discovery_batch;
    const MIB: u64 = 1024 * 1024;
    // A roomy pool keeps the full batch.
    let (batch, held) = discovery_batch(1024 * MIB, 8, 4 * MIB).expect("fits");
    assert_eq!(batch, 64);
    assert!(held <= 768 * MIB);
    // The documented minimum still scans, one task at a time.
    let (batch, held) = discovery_batch(12 * MIB, 4, 4 * MIB).expect("fits");
    assert!(batch >= 1);
    assert!(held <= 9 * MIB);
    // A chunk larger than the pool is refused, naming the flags.
    let error = discovery_batch(4 * MIB, 4, 4 * MIB).expect_err("too large");
    assert!(error.to_string().contains("--chunk-size"));
}

/// D-314: the PNG oracle head is charged and shrinks with a small pool.
#[test]
fn d314_png_oracle_head_fits_the_pool() {
    use crate::scan::fragments::png_oracle_cap;
    const MIB: u64 = 1024 * 1024;
    assert_eq!(png_oracle_cap(&MemoryBudget::new(1024 * MIB)), 8 * MIB);
    assert_eq!(png_oracle_cap(&MemoryBudget::new(12 * MIB)), 3 * MIB);
}

/// A kept custom-signature record of `len` bytes at `offset`.
pub(super) fn custom_record(offset: u64, len: u64) -> CarvedData {
    CarvedData {
        candidate: Candidate {
            offset,
            extent_end: offset + len,
            extent_id: 0,
            kind: FileType::Custom,
        },
        payload: PayloadSpec::Range { offset, len },
        output_len: len,
        analysis: Analysis {
            end: usize::try_from(len).unwrap(),
            complete: true,
            score: 50,
            width: None,
            height: None,
            notes: Vec::new(),
            repair_suffix: &[],
            integrity_checks: Vec::new(),
            validated_prefix: 0,
        },
        sha256: "00".repeat(32),
        sha256_original: None,
        repaired: false,
        repair_suffix: Vec::new(),
        crop_repair: None,
        recovered_rows: None,
        total_rows: None,
        validation: Validation::Unverified,
        validity: Validity::Structural,
        tail_trimmed_bytes: 0,
        validation_notes: Vec::new(),
        validated_bytes: 0,
        validation_checks: Vec::new(),
        fragments: Vec::new(),
        checks: None,
        confidence: None,
        alternatives: None,
        join: None,
        join_alternatives: None,
        custom: Some(custom::CustomCarve {
            name: "n".repeat(1000),
            extension: "e".repeat(500),
            reason: "custom_no_footer",
        }),
    }
}

/// D-625 (review R19): the check and note the unreadable-region pass adds to
/// a kept record are charged to `--max-memory`, as every earlier stage's
/// changes to the records are.
#[test]
fn d625_unreadable_region_notes_are_charged() {
    let budget = Arc::new(MemoryBudget::new(1 << 20));
    let mut records = HeldCharge::new(&budget);
    let mut kept = vec![custom_record(0, 4096), custom_record(8192, 4096)];
    let before = kept_record_bytes(&kept, kept.capacity());
    assert!(records.try_grow(before, "test").unwrap());
    let mut stats = ScanStats::default();
    let mut warnings = Vec::new();
    flag_unreadable_outputs(
        (&mut kept, &mut records),
        &[region(100, 10)],
        (false, |_: &CarvedData| false),
        &mut stats,
        &mut warnings,
    )
    .unwrap();
    assert_eq!(kept[0].validation, Validation::Partial);
    let after = kept_record_bytes(&kept, kept.capacity());
    assert!(after > before, "the pass added a check and a note");
    assert_eq!(records.held(), after);
    assert_eq!(*budget.used.lock().unwrap(), after);

    // `--skip-unreadable` drops the record, and its charge goes back.
    flag_unreadable_outputs(
        (&mut kept, &mut records),
        &[region(8192, 1)],
        (true, |_: &CarvedData| false),
        &mut stats,
        &mut warnings,
    )
    .unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(records.held(), kept_record_bytes(&kept, kept.capacity()));
    drop(records);
    assert_eq!(*budget.used.lock().unwrap(), 0);
}

/// D-626 (review R20): a custom carve's name and extension are part of its
/// record, and the list is charged by what it has allocated, not by how many
/// records it holds.
#[test]
fn d626_record_charge_counts_custom_names_and_list_capacity() {
    let record = custom_record(0, 4096);
    assert!(carve::record_heap_bytes(&record) >= 1500);
    let mut kept = Vec::with_capacity(64);
    kept.push(record);
    let size = std::mem::size_of::<CarvedData>() as u64;
    assert!(kept_record_bytes(&kept, kept.capacity()) >= 64 * size + 1500);
    assert!(
        kept_record_bytes(&kept, 0) >= size,
        "never below the length"
    );
}

/// D-740 (review N5): the kept records never pin the bytes the write stage
/// needs for its buffer. A growth past them is reported as a limit, the
/// records are kept, and the buffer still fits.
#[test]
fn d740_kept_records_leave_the_write_buffer_free() {
    let budget = Arc::new(MemoryBudget::new(1 << 20));
    let mut records = HeldCharge::keeping(&budget, WRITE_BUF_LEN);
    let mut warnings = Vec::new();
    let small = vec![custom_record(0, 4096)];
    recharge_records(&mut records, &small, "a test stage", &mut warnings).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(records.held(), kept_record_bytes(&small, small.capacity()));

    let mut big = custom_record(0, 4096);
    if let Some(custom) = big.custom.as_mut() {
        custom.name = "n".repeat((1 << 20) - 16 * 1024);
    }
    let kept = vec![big];
    recharge_records(&mut records, &kept, "a test stage", &mut warnings).unwrap();
    assert!(warnings.iter().any(|w| w.code == "CANDIDATE_LIMIT"));
    assert!(budget.limit() >= WRITE_BUF_LEN);
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    assert!(
        BudgetGuard::reserve_or_stop(&budget, WRITE_BUF_LEN, "test", &stop)
            .unwrap()
            .is_some()
    );
}

/// D-740 (review N5): a write buffer that cannot be reserved ends the write
/// stage with `OUTPUT_WRITE_FAILED`, not the run, so the report of the
/// finished scan is still built.
#[test]
fn d740_write_buffer_failure_is_a_warning_not_a_lost_report() {
    let budget = Arc::new(MemoryBudget::new(1 << 20));
    let mut held = HeldCharge::new(&budget);
    assert!(held.try_grow(1 << 20, "test").unwrap());
    let source = crate::io::tests::MemSource::new(vec![0u8; 8192]);
    let out = tempfile::tempdir().unwrap();
    let kept = vec![custom_record(0, 4096)];
    let opts = ScanOptions::default();
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let mut stats = ScanStats::default();
    let mut warnings = Vec::new();
    let ctx = WriteCtx {
        source: &source,
        out_dir: out.path(),
        volumes: &[],
        mode: ScanMode::Raw,
        opts: &opts,
        budget: &budget,
        stop: &stop,
        pool: &pool,
    };
    let regions = RegionLog::default();
    let output = Publisher::new(ctx, &regions, false);
    let files = output.finish(&kept, &mut stats, &mut warnings);
    assert!(files.is_empty());
    assert!(warnings
        .iter()
        .any(|w| w.code == "OUTPUT_WRITE_FAILED" && w.message.contains("write buffer")));
}

/// D-797: files are written after every candidate is carved, so a stop at the
/// write stage loses carved files. The stop warning counts them, once.
#[test]
fn a_stop_before_writing_says_how_many_carved_files_were_not_written() {
    let budget = Arc::new(MemoryBudget::new(1 << 20));
    let source = crate::io::tests::MemSource::new(vec![0u8; 16384]);
    let opts = ScanOptions::default();
    let started = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("the clock is past its first second");
    let stop = Stop::new(started, Duration::from_millis(1), None);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let kept = [custom_record(0, 4096), custom_record(8192, 4096)];
    for (kept, lost) in [
        (
            &kept[..],
            "; 2 carved file(s) were not written, 2 of them complete",
        ),
        (&[], ""),
    ] {
        let out = tempfile::tempdir().unwrap();
        let (mut stats, mut warnings) = (ScanStats::default(), Vec::new());
        let ctx = WriteCtx {
            source: &source,
            out_dir: out.path(),
            volumes: &[],
            mode: ScanMode::Raw,
            opts: &opts,
            budget: &budget,
            stop: &stop,
            pool: &pool,
        };
        let regions = RegionLog::default();
        let output = Publisher::new(ctx, &regions, false);
        let files = output.finish(kept, &mut stats, &mut warnings);
        assert!(files.is_empty());
        finish_scan_warnings(&stop, false, &[], &mut stats, &mut warnings);
        let messages: Vec<&str> = warnings
            .iter()
            .filter(|w| w.code == "TIME_LIMIT")
            .map(|w| w.message.as_str())
            .collect();
        let base = "scan exceeded --time-budget; stopped early with a partial report";
        assert_eq!(messages, [format!("{base}{lost}")]);
    }
}

/// D-746 (review N26): a batch that no longer fits lets its carved files go
/// and keeps its other outcomes for the statistics; the message counts files,
/// not outcomes, and calls the let-go files discarded.
#[test]
fn d746_batch_over_the_cap_counts_files_and_keeps_other_outcomes() {
    let budget = Arc::new(MemoryBudget::new(1 << 20));
    let mut records = HeldCharge::new(&budget);
    let mut outcomes = Vec::new();
    let mut tally = KeptTally::default();
    let batch = |offset| {
        vec![
            CarveOutcome::Carved(Box::new(custom_record(offset, 4096))),
            CarveOutcome::Rejected("no footer".into()),
        ]
    };
    assert!(keep_carve_batch(
        batch(0),
        (&mut records, u64::MAX),
        &mut outcomes,
        &mut tally
    )
    .unwrap());
    let cap = records.held() + 1;
    assert!(
        !keep_carve_batch(batch(8192), (&mut records, cap), &mut outcomes, &mut tally).unwrap()
    );
    assert_eq!(outcomes.len(), 3);
    assert_eq!(
        outcomes
            .iter()
            .filter(|o| matches!(o, CarveOutcome::Rejected(_)))
            .count(),
        2,
        "the second batch's rejection is kept"
    );
    assert_eq!((tally.examined, tally.carved, tally.discarded), (2, 1, 1));
    let warning = carve_results_limit_warning(&tally, 5);
    assert_eq!(warning.code, "CANDIDATE_LIMIT");
    assert!(warning.message.contains("results of 1 carved file(s)"));
    assert!(warning
        .message
        .contains("1 file(s) carved after them were discarded"));
    assert!(warning.message.contains("5 candidate(s) were not carved"));
}

/// D-743 (review N18): a repaired row that overlaps an unreadable region
/// fails that check, so it is `suspect` with that check as its reason, not
/// `repaired` with `repair_revalidated`.
#[test]
fn d743_repaired_row_over_an_unreadable_region_is_not_repaired() {
    let mut data = custom_record(0, 4096);
    data.custom = None;
    data.candidate.kind = FileType::Png;
    data.repaired = true;
    data.validation = Validation::Decoded;
    data.validity = Validity::Repaired;
    let mut kept = vec![data];
    let mut stats = ScanStats::default();
    let mut warnings = Vec::new();
    apply_unreadable_regions(
        &mut kept,
        &[region(100, 10)],
        (false, |_: &CarvedData| false),
        &mut stats,
        &mut warnings,
    );
    assert_eq!(kept[0].validity, Validity::Suspect);
    let row = build_carved_file(
        1,
        &kept[0],
        "x.png".into(),
        &[],
        ScanMode::Raw,
        &ScanOptions::default(),
    );
    assert_eq!(row.validity, Validity::Suspect);
    assert_eq!(
        row.validity_reason,
        "failed_check:overlaps_unreadable_region"
    );
}

/// D-744 (review N19): the results table and the footer add file sizes
/// without overflowing; a metadata row's size is a declared size the image
/// controls.
#[test]
fn d744_huge_declared_sizes_do_not_overflow_the_summary() {
    let source = crate::io::tests::MemSource::new(vec![0u8; 4096]);
    let regions = RegionLog::default();
    let out = tempfile::tempdir().unwrap();
    let input = ScanInput {
        source: &source,
        image: "mem",
        image_identity: None,
        image_len: 4096,
        volumes: &[],
        extra_extents: &[],
        out_dir: out.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let opts = ScanOptions::default();
    let mut report = partial_report(&input, &opts, &ScanContext::default(), Vec::new());
    let mut data = custom_record(0, 4096);
    data.custom = None;
    data.candidate.kind = FileType::Png;
    let mut row = build_carved_file(1, &data, "x.png".into(), &[], ScanMode::Raw, &opts);
    row.size = u64::MAX - 1;
    report.files.push(row.clone());
    report.files.push(row);
    assert_eq!(total_size(report.files.iter()), u64::MAX);
    print_summary(&report);
}

/// D-741 (review N16): a crop repair is rebuilt at write time under the
/// validator limit it was built with, not the smaller one the pinned records
/// leave, so the same bytes come back and the file is not reported as a
/// changed source.
#[test]
fn d741_crop_repair_rebuild_uses_the_recorded_limits() {
    use crate::signatures::build_plan;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("bench/corpus/png/png_07_small_200x150.png");
    let original = std::fs::read(path).unwrap();
    let cut = original[..original.len() * 60 / 100].to_vec();
    let full = ValidationLimits::default();
    let replacement = build_plan(FileType::Png, &cut, full, None)
        .ok()
        .and_then(|plan| plan.replacement)
        .expect("a crop repair");
    let mut data = custom_record(0, cut.len() as u64);
    data.custom = None;
    data.candidate.kind = FileType::Png;
    data.output_len = replacement.len() as u64;
    data.crop_repair = Some(CropRepair {
        limits: full,
        kept: None,
    });
    // A pool whose pinned records leave little more than the rebuild needs.
    let need = cut.len() as u64 + data.output_len;
    let budget = Arc::new(MemoryBudget::new(64 << 20));
    let mut held = HeldCharge::new(&budget);
    assert!(held.try_grow((64 << 20) - need - 1024, "test").unwrap());
    let small = ValidationLimits::new(full.max_validator_memory.min(budget.limit()));
    let under_small = build_plan(FileType::Png, &cut, small, None)
        .ok()
        .and_then(|plan| plan.replacement);
    assert_ne!(
        under_small.as_deref(),
        Some(replacement.as_slice()),
        "the smaller limit gives other bytes"
    );
    let source = crate::io::tests::MemSource::new(cut);
    let stop = Stop::new(Instant::now(), Duration::ZERO, None);
    let (_guard, rebuilt) = rebuild_crop_repair(&source, &data, (full, &stop), &budget)
        .unwrap()
        .expect("not stopped");
    assert_eq!(rebuilt, replacement);
}
