#![no_main]
//! `--signatures FILE`: hostile TOML signature definitions (D-410), and the
//! custom-signature pass over a hostile image with them (D-509). The input
//! is the signature file, a NUL byte, then the image.
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let (file, image) = match data.iter().position(|&b| b == 0) {
        Some(at) => (&data[..at], &data[at + 1..]),
        None => (data, &[][..]),
    };
    if let Ok(text) = std::str::from_utf8(file) {
        if let Ok(defs) = lazare::signatures::custom::parse(text, "fuzz.toml") {
            for def in &defs {
                let _ = def.header_hex();
                let _ = def.footer_hex();
                let _ = def.header_matches(&[0u8; 64]);
                let _ = def.header_matches(image);
            }
            let _ = lazare::scan::fuzz_custom_signatures(text, image);
        }
    }
});
