#![no_main]
//! `lazare verify`: hostile `SHA256SUMS` manifests and JSON reports. The
//! first byte picks the reader (even: manifest, odd: report).
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = lazare::cli::verify_lists_fuzz(data);
});
