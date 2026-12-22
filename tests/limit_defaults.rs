//! H-40/A8: CLI defaults for the 256 MiB limits come from the library
//! constants instead of duplicated string literals.

mod common;

use std::process::Command;

fn scan_help() -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args(["scan", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn limit_defaults_match_the_library_constants() {
    let help = scan_help();
    let validator = format!(
        "[default: {}]",
        lazare::signatures::DEFAULT_MAX_VALIDATOR_MEMORY
    );
    // D-497: the work default follows --max-size, with the constant as its
    // floor.
    assert_eq!(lazare::scan::DEFAULT_MAX_WORK_PER_CANDIDATE, 256 << 20);
    let work = "default: 8 x --max-size, at least 256 MiB";
    assert!(
        help.contains(&validator),
        "--max-validator-memory default is not the library constant: {help}"
    );
    assert!(
        help.contains(work),
        "--max-work-per-candidate default is not the library constant: {help}"
    );
}
