#![no_main]
//! `--signatures FILE`: hostile TOML signature definitions (D-410).
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(defs) = lazare::signatures::custom::parse(text, "fuzz.toml") {
            for def in &defs {
                let _ = def.header_hex();
                let _ = def.footer_hex();
                let _ = def.header_matches(&[0u8; 64]);
            }
        }
    }
});
