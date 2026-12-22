#![no_main]
//! `lazare image --resume`: hostile resume states read back against a fixed
//! partial E01 file. The seed in `corpus/resume_state` matches that file, so
//! mutations of it get past the head check and reach the group arithmetic.
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = lazare::imaging::resume_state_fuzz(data);
});
