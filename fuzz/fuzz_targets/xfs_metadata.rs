#![no_main]
use lazare::fs::{xfs, MetadataLimits, DEFAULT_METADATA_LIMITS};
use libfuzzer_sys::fuzz_target;

// D-395: deleted-file recovery from freed inodes, inode B+trees, block map
// trees and directory free regions, under small limits.
fuzz_target!(|data: &[u8]| {
    let limits = MetadataLimits {
        max_depth: 4,
        max_entries: 64,
        max_entry_bytes: 64 * 1024,
        max_name_bytes: 128,
        max_runlist_entries: 64,
        min_size: 32,
        max_work_bytes: 256 * 1024,
        max_mft_scan_bytes: 256 * 1024,
        ..DEFAULT_METADATA_LIMITS
    };
    let _ = xfs::deleted_entries_fuzz(data, &limits);
});
