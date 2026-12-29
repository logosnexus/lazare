#![no_main]
//! Old records in the free space of a hostile volume (D-828).
use lazare::fs::{orphans, MetadataLimits, DEFAULT_METADATA_LIMITS};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let limits = MetadataLimits {
        max_depth: 4,
        max_entries: 64,
        max_entry_bytes: 64 * 1024,
        max_name_bytes: 128,
        max_runlist_entries: 64,
        min_size: 32,
        max_work_bytes: 64 * 1024,
        max_mft_scan_bytes: 64 * 1024,
        ..DEFAULT_METADATA_LIMITS
    };
    let _ = orphans::orphans_fuzz(data, &limits);
});
