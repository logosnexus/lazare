//! Build script that records the Git commit for Lazare reports.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/heads");
    println!("cargo:rerun-if-env-changed=LAZARE_REQUIRE_MKNTFS");
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rustc-check-cfg=cfg(lazare_has_mkntfs)");

    // H-29: the seven mkntfs-dependent integration tests are visible SKIPs by
    // default. CI opts in (and installs ntfs-3g) so a missing tool is a hard
    // failure there instead of a silent pass.
    if require_mkntfs() {
        println!("cargo:rustc-cfg=lazare_has_mkntfs");
    }

    let commit = env_commit()
        .or_else(git_commit)
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=LAZARE_GIT_COMMIT={commit}");
    // D-844: `--version` names the commit too, so a binary can be matched
    // to its source without a scan report.
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let line = if commit == "unknown" {
        version
    } else {
        format!("{version} ({commit})")
    };
    println!("cargo:rustc-env=LAZARE_VERSION_LINE={line}");
    println!("cargo:rustc-env=LAZARE_RUSTC={}", rustc_version());
    println!(
        "cargo:rustc-env=LAZARE_FLATE2_VERSION={}",
        lock_version("flate2").unwrap_or_else(|| "unknown".into())
    );
    println!(
        "cargo:rustc-env=LAZARE_MINIZ_OXIDE_VERSION={}",
        lock_version("miniz_oxide").unwrap_or_else(|| "unknown".into())
    );
}

fn require_mkntfs() -> bool {
    let required = std::env::var("LAZARE_REQUIRE_MKNTFS").as_deref() == Ok("1");
    let linux = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux");
    required && linux
}

fn rustc_version() -> String {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

/// H-62: the locked version of a dependency. Reports name the zlib
/// back-end because the end of a corrupt stream depends on it.
fn lock_version(package: &str) -> Option<String> {
    let root = std::env::var("CARGO_MANIFEST_DIR").ok()?;
    let lock = std::fs::read_to_string(std::path::Path::new(&root).join("Cargo.lock")).ok()?;
    for block in lock.split("[[package]]").skip(1) {
        let mut name = None;
        let mut version = None;
        for line in block.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("name = \"") {
                name = Some(value.trim_end_matches('"'));
            } else if let Some(value) = line.strip_prefix("version = \"") {
                version = Some(value.trim_end_matches('"'));
            }
        }
        if name == Some(package) {
            return version.map(str::to_string);
        }
    }
    None
}

fn env_commit() -> Option<String> {
    let v = std::env::var("LAZARE_GIT_COMMIT").ok()?;
    let trimmed = v.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn git_commit() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8(out.stdout).ok()?;
    let sha = sha.trim();
    if sha.is_empty() {
        return None;
    }
    let dirty = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()
        .is_some_and(|o| o.status.success() && !o.stdout.is_empty());
    if dirty {
        Some(format!("{sha}-dirty"))
    } else {
        Some(sha.to_string())
    }
}
