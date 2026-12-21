#![no_main]
use lazare::fs::{ext4, MetadataLimits, DEFAULT_METADATA_LIMITS};
use libfuzzer_sys::fuzz_target;

// D-382: deleted-file recovery from inode tables, extent trees, indirect
// blocks, directory slack and journal copies, under small limits.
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
    let _ = ext4::deleted_entries_fuzz(data, &limits);
});
