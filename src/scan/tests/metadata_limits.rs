use super::*;

fn options(max_size: u64, max_memory: u64, max_output: u64) -> ScanOptions {
    ScanOptions {
        max_size,
        max_memory,
        max_output,
        ..ScanOptions::default()
    }
}

const MIB: u64 = 1024 * 1024;

/// D-151: the per-entry cap is the `--max-size` the user passed. A 600 MiB
/// value used to be cut to 64 MiB for NTFS and 512 MiB elsewhere by constants.
#[test]
fn d151_entry_cap_follows_max_size() {
    let (limits, source) = metadata_limits(&options(600 * MIB, 8 * 1024 * MIB, 0), 0);
    assert_eq!(limits.max_entry_bytes, 600 * MIB);
    assert_eq!(source, CapSource::Size);
    let (limits, _) = metadata_limits(&ScanOptions::default(), 0);
    assert_eq!(limits.max_entry_bytes, 64 * MIB);
}

/// D-151: memory and output can only lower the cap, and the flag that did is
/// the one the warning names.
#[test]
fn d151_memory_and_output_lower_the_cap_and_are_named() {
    let (limits, source) = metadata_limits(&options(600 * MIB, 256 * MIB, 0), 0);
    assert_eq!(limits.max_entry_bytes, 256 * MIB);
    assert_eq!(source, CapSource::Memory);
    assert_eq!(source.flag(), "--max-memory");
    assert_eq!(source.warning_code(), "METADATA_MEMORY_LIMIT");

    let (limits, source) = metadata_limits(&options(600 * MIB, 8 * 1024 * MIB, 100 * MIB), 0);
    assert_eq!(limits.max_entry_bytes, 100 * MIB);
    assert_eq!(source, CapSource::Output);
    assert_eq!(source.warning_code(), "METADATA_TRUNCATED_BY_LIMITS");
}

/// D-151: `0` means unlimited for memory and output; neither lowers the cap.
#[test]
fn d151_unlimited_memory_and_output_leave_max_size_alone() {
    let (limits, source) = metadata_limits(&options(600 * MIB, 0, 0), 0);
    assert_eq!(limits.max_entry_bytes, 600 * MIB);
    assert_eq!(source, CapSource::Size);
}

/// D-831: the lists of the pass, the cluster map and the number of deleted
/// files grow with `--max-memory`; the bytes read do not depend on it.
#[test]
fn d831_what_the_pass_may_hold_follows_the_memory() {
    let of = |memory: u64| metadata_limits(&options(64 * MIB, memory, 0), 0).0;
    let default = of(1024 * MIB);
    assert_eq!(default.max_work_bytes, 64 * MIB);
    assert_eq!(default.max_bitmap_bytes, 256 * MIB);
    assert_eq!(default.max_entries, 131_072);
    let large = of(8 * 1024 * MIB);
    assert_eq!(large.max_work_bytes, 512 * MIB);
    assert_eq!(large.max_bitmap_bytes, 2048 * MIB);
    assert_eq!(large.max_entries, 1_000_000, "--max-candidates");
    let small = of(32 * MIB);
    assert_eq!(small.max_work_bytes, 32 * MIB);
    assert_eq!(small.max_bitmap_bytes, 32 * MIB);
    assert_eq!(small.max_entries, 4096);
    let unlimited = of(0);
    assert_eq!(unlimited.max_work_bytes, 1024 * MIB);
    assert_eq!(unlimited.max_entries, 1_000_000);
    for limits in [default, large, small, unlimited] {
        assert_eq!(limits.max_mft_scan_bytes, 4096 * MIB);
    }
    // Nothing left: no list, and no wrap-around.
    let (none, _) = metadata_limits(&options(MIB, MIB, 0), 2 * MIB);
    assert_eq!((none.max_work_bytes, none.max_bitmap_bytes), (0, 0));
}

/// D-151: the container cache is charged to `--max-memory`, as in the scan.
#[test]
fn d151_container_cache_is_charged_to_the_memory_budget() {
    let (limits, source) = metadata_limits(&options(600 * MIB, 512 * MIB, 0), 100 * MIB);
    assert_eq!(limits.max_entry_bytes, 412 * MIB);
    assert_eq!(source, CapSource::Memory);
    // A cache larger than the budget cannot make the cap wrap around.
    let (limits, _) = metadata_limits(&options(600 * MIB, 64 * MIB, 0), 10_000 * MIB);
    assert_eq!(limits.max_entry_bytes, 0);
}
