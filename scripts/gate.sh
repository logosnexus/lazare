#!/usr/bin/env bash
# Lazare release gate (G0-G9; see CONTRIBUTING.md).
#
# Every command must succeed before a change is considered done.  Optional
# tools or prerequisites that are not installed are reported as SKIPPED with a
# reason; record SKIPPED items in docs/PROGRESS.md.  The gate must pass on a
# clean checkout without root.  Run from anywhere: the script changes to the
# repo root.
#
# D-560: a skip is never silent.  Every skipped step has a key, and a skip
# passes only when LAZARE_GATE_ALLOW_SKIPS lists that key (space or comma
# separated; the default `all` allows every skip, for a local run).  The last
# line is `GATE GREEN` only when nothing was skipped; otherwise it names the
# skipped keys.  CI lists exactly the steps a hosted runner cannot run, so any
# other skip fails it.  LAZARE_REQUIRE_IMAGES=1 forbids the bench-image skips.
# Keys: actionlint, cargo-deny, coverage, fuzz-smoke, part-o-synth,
# perf-read-counter, perf-o-images, bench-images, golden and repro:ID for a
# scenario of scripts/review_repro.py.
set -euo pipefail

# D-147: `--ci` skips the steps that other CI jobs already run on the same
# commit (fmt, clippy, tests, docs, actionlint, cargo-deny, MSRV, coverage,
# fuzz and the advisory cast count). Locally, run it without arguments: every
# step runs.
CI_MODE=0
case "${1:-}" in
    --ci) CI_MODE=1 ;;
    "") ;;
    *) echo "usage: scripts/gate.sh [--ci]" >&2; exit 2 ;;
esac

# shared NAME: true when the step also runs in its own CI job and is skipped
# under --ci.
shared() {
    if [ "$CI_MODE" = 1 ]; then
        echo "== $1 == (CI job of its own; skipped by --ci)"
        return 0
    fi
    return 1
}

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# shellcheck source=scripts/gate_skips.sh
. "$ROOT/scripts/gate_skips.sh"

# Keep the failing command visible in CI annotations even when the command's
# own output does not start with FAIL/XPASS (cargo, Python checks, perf).
trap 'rc=$?; echo "GATE FAILED at line $LINENO: $BASH_COMMAND"; exit "$rc"' ERR

if ! shared "cargo fmt"; then
    echo "== cargo fmt =="
    cargo fmt --all -- --check
fi

if ! shared "clippy"; then
    echo "== clippy =="
    cargo clippy --all-targets --all-features --locked -- -D warnings
fi

echo "== clippy size and argument limits (H-22) =="
cargo clippy --lib --locked -- -D clippy::too_many_lines -D clippy::too_many_arguments

# An item-level allow overrides the -D flags above, so the lint alone cannot
# keep the H-22 closure (no too_many_arguments allow) from eroding: H-44 and
# H-56 each added some and the gate stayed green (D-124). Fail on the attribute.
echo "== no too_many_arguments allow (H-22) =="
if grep -rn --include='*.rs' 'allow(clippy::too_many_arguments' src tests examples fuzz/fuzz_targets; then
    echo "FAIL: replace the allow with a parameter struct (H-22)"
    exit 1
fi

# The engine never prints (D-126): every byte of terminal output goes through
# src/ui. The clippy deny on print_stdout/print_stderr covers the macros; this
# also catches a direct handle to stdout/stderr, which that lint does not see.
echo "== presentation boundary (D-126) =="
if grep -rnE --include='*.rs' '\b(println|eprintln|print|eprint|dbg)!\s*[(\[{]|\b(std::)?io::(stderr|stdout)\(\)' src | grep -v -e '^src/ui/' -e '^src/ui\.rs:'; then
    echo "FAIL: print through crate::ui, not directly (D-126)"
    exit 1
fi

# A10/H-45: numeric-cast lints are advisory until the staged cleanup of
# pre-Part-R code is complete (D-95). They must never fail the gate, and the
# count is printed so a regression is visible in the log.
if ! shared "clippy numeric casts"; then
    echo "== clippy numeric casts (A10, advisory) =="
    cast_log="$(mktemp)"
    cargo clippy --all-targets --all-features --locked --message-format=short -- \
        -W clippy::cast_possible_truncation \
        -W clippy::cast_sign_loss \
        -W clippy::cast_possible_wrap >"$cast_log" 2>&1 || true
    cast_count="$(grep -cE 'warning: casting|warning: casting between' "$cast_log" || true)"
    echo "A10 ADVISORY: ${cast_count:-0} numeric cast warning(s); not gated"
    rm -f "$cast_log"
fi

if ! shared "tests"; then
    echo "== tests =="
    cargo test --all-features --locked
fi

if ! shared "docs"; then
    echo "== docs =="
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
fi

if ! shared "actionlint"; then
    echo "== actionlint =="
    if command -v actionlint >/dev/null; then
        actionlint .github/workflows/*.yml
    else
        skip actionlint "not installed"
    fi
fi

if ! shared "cargo-deny"; then
    echo "== cargo-deny =="
    if command -v cargo-deny >/dev/null; then
        cargo deny check
    else
        skip cargo-deny "not installed"
    fi
fi

if ! shared "MSRV"; then
    echo "== MSRV =="
    bash scripts/check-msrv.sh
fi

echo "== release build =="
cargo build --release --locked

echo "== docs check (G9) =="
python3 bench/render_docs.py --check --lazare target/release/lazare

echo "== status labels (H-31) =="
python3 scripts/check_status.py

echo "== performance gate (G8) =="
python3 scripts/perf_gate.py --lazare target/release/lazare

echo "== Part O performance gate (H-46) =="
# D-562: the read counter (strace) and the benchmark image are required unless
# their skip is allowed; perf_gate_o.py then fails instead of printing SKIP.
PERF_O_ARGS=(--lazare target/release/lazare)
if ! command -v strace >/dev/null; then
    skip perf-read-counter "strace not installed; read amplification not measured"
else
    PERF_O_ARGS+=(--require-counter)
fi
if [ -z "${LAZARE_BENCH_E01:-}" ]; then
    skip perf-o-images "LAZARE_BENCH_E01 not set; DeletedImage scenarios not run"
else
    PERF_O_ARGS+=(--require)
fi
if python3 -c "import PIL" >/dev/null 2>&1; then
    python3 scripts/perf_gate_o.py "${PERF_O_ARGS[@]}" --self-check
else
    skip part-o-synth "Pillow not installed; the O-SYNTH self-check is not run"
    python3 scripts/perf_gate_o.py "${PERF_O_ARGS[@]}"
fi

if ! shared "coverage (G5)"; then
    echo "== coverage (G5) =="
    if cargo llvm-cov --version >/dev/null 2>&1; then
        scripts/coverage.sh "${LAZARE_COVERAGE_MIN:-70}"
    else
        skip coverage "cargo-llvm-cov not installed"
    fi
fi

if ! shared "fuzz smoke (G5)"; then
    echo "== fuzz smoke (G5) =="
    if command -v cargo-fuzz >/dev/null 2>&1 && cargo +"${FUZZ_TOOLCHAIN:-nightly-2026-12-14}" fuzz --version >/dev/null 2>&1; then
        scripts/fuzz.sh "${LAZARE_FUZZ_SECONDS:-60}"
    else
        skip fuzz-smoke "cargo-fuzz or the nightly toolchain not installed"
    fi
fi

echo "== review repro runner tests =="
python3 scripts/test_review_repro.py

echo "== tooling tests (D-560) =="
python3 scripts/test_tooling.py

echo "== install.sh checks (D-345) =="
bash scripts/test_install.sh

echo "== review repro =="
NTFS_IMG=bench/images/all-deleted_ntfs.img
FAT32_IMG=bench/images/all-deleted_fat32.img
# D-560: build the bench images when they are missing.  make_images.py needs
# root (the NTFS loop mount) and the mkfs tools; without them the step is a
# skip with its reason, and with them a failure fails the gate instead of
# being hidden.  D-670: CI builds them with sudo before the gate and sets
# LAZARE_REQUIRE_IMAGES=1, so there this skip fails the job.
if ! bench_images_present; then
    if [ "$(id -u)" != 0 ]; then
        skip bench-images "bench/make_images.py needs root for the NTFS loop mount"
    elif ! bench_image_tools_present; then
        skip bench-images "parted, losetup, mkfs.vfat, mtools, mkntfs or ntfs-3g missing"
    else
        python3 bench/make_images.py --lazare target/release/lazare
    fi
fi
# Work dir under target/ (the 967 MB /tmp tmpfs is too small for R8's 125 MiB
# image plus carved output).
REPRO_WORK="$(mktemp -d -p target)"
trap 'rm -rf "$REPRO_WORK"' EXIT
# D-143 (LZ-11): X06 needs the panic-injection seam, which only a
# `test-hooks` build has; the release binary must not honour it (X06b).
cargo build --locked --features test-hooks --target-dir target/hooks
REPRO_SKIPS="$REPRO_WORK/skips.txt"
REPRO_ARGS=(--lazare target/release/lazare --lazare-hooks target/hooks/debug/lazare
            --corpus bench/corpus
            --workdir "$REPRO_WORK" --assert --xfail scripts/repro_xfail.txt
            --skip-log "$REPRO_SKIPS")
# D-560: a scenario SKIP fails unless its repro:ID key is allowed.
if ! skip_allowed "repro:*"; then
    REPRO_ARGS+=(--require-all)
    for id in $(allowed_repro_ids); do
        REPRO_ARGS+=(--allow-skip "$id")
    done
fi
if [ -f "$NTFS_IMG" ]; then
    REPRO_ARGS+=(--ntfs-image "$NTFS_IMG")
fi
if [ -f "$FAT32_IMG" ]; then
    REPRO_ARGS+=(--fat32-image "$FAT32_IMG")
else
    # D-147: bench/make_images.py needs root for loop mounts. Without it, use
    # the no-root smoke FAT32 fixture so the FAT32-only controls (X20) still
    # run. R8 also needs the NTFS bench image, so it stays a SKIP (D-560).
    python3 scripts/make_smoke_image.py --out "$REPRO_WORK/fixture" >/dev/null
    REPRO_ARGS+=(--fat32-image "$REPRO_WORK/fixture/smoke_fat32.img")
    echo "NOTE FAT32-only controls use the smoke FAT32 fixture; R7 and R8 need the NTFS bench image"
fi
python3 scripts/review_repro.py "${REPRO_ARGS[@]}"
record_repro_skips "$REPRO_SKIPS"

echo "== declared-size scan plans (X08b/X26) =="
python3 scripts/repro_x08b.py --lazare target/release/lazare
python3 scripts/repro_x26.py --lazare target/release/lazare

echo "== golden (G7) =="
if bench_images_present; then
    python3 scripts/golden.py --lazare target/release/lazare
else
    skip golden "bench images missing (see bench-images)"
fi

echo "== benchmark smoke =="
if ! python3 bench/run_benchmark.py --smoke; then
    echo "FAIL benchmark smoke (see output above)"
    exit 1
fi

gate_summary
