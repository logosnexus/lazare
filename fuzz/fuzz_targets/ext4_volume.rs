#![no_main]
use libfuzzer_sys::fuzz_target;

// D-382: superblock, descriptors, bitmaps and journal replay of an ext2/3/4
// volume; every read and allocation must stay inside the image and the caps.
fuzz_target!(|data: &[u8]| {
    let _ = lazare::fs::ext4::parse_fuzz(data);
});
