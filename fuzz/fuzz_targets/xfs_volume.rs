#![no_main]
use libfuzzer_sys::fuzz_target;

// D-395: superblock, allocation group headers, free-space B+trees, the free
// list and the log head of an XFS volume; every read and allocation must stay
// inside the image and the caps.
fuzz_target!(|data: &[u8]| {
    let _ = lazare::fs::xfs::parse_fuzz(data);
});
