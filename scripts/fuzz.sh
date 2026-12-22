#!/usr/bin/env bash
# Run Lazare fuzz targets for a fixed wall-clock budget (gate G5; CI runs .github/workflows/fuzz.yml).
# Results are written as plain logs so the run can be audited without a GitHub
# runner.  Usage: scripts/fuzz.sh [seconds-per-target] [target ...]
#                 scripts/fuzz.sh --list   (print the default targets)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LIST_ONLY=0
if [ "${1:-}" = --list ]; then
    LIST_ONLY=1
    shift
fi
SECONDS_PER_TARGET="${1:-60}"
shift || true
if [ "$#" -gt 0 ]; then
    TARGETS=("$@")
else
    # D-572: every [[bin]] of fuzz/Cargo.toml, read from the manifest so a new
    # target cannot be left out (a hand-kept list missed the ext4 and XFS
    # targets). scripts/test_tooling.py checks that fuzz.yml lists them too.
    TARGETS=()
    while IFS= read -r target; do
        TARGETS+=("$target")
    done < <(awk '
        /^\[\[bin\]\]/ { in_bin = 1; next }
        /^\[/ { in_bin = 0 }
        in_bin && /^name *=/ { gsub(/^name *= *"|" *$/, ""); print }
    ' "$ROOT/fuzz/Cargo.toml")
    if [ "${#TARGETS[@]}" -eq 0 ]; then
        echo "no [[bin]] targets found in fuzz/Cargo.toml" >&2
        exit 1
    fi
fi
if [ "$LIST_ONLY" = 1 ]; then
    printf '%s\n' "${TARGETS[@]}"
    exit 0
fi
LOG_DIR="$ROOT/bench/results/fuzz"
mkdir -p "$LOG_DIR"

# The same pinned nightly as .github/workflows/fuzz.yml.
TOOLCHAIN="${FUZZ_TOOLCHAIN:-nightly-2026-12-14}"

cd "$ROOT/fuzz"
for target in "${TARGETS[@]}"; do
    log="$LOG_DIR/${target}.log"
    printf '== fuzz %s (%ss) ==\n' "$target" "$SECONDS_PER_TARGET" | tee "$log"
    # New inputs go to the git-ignored corpus-cache; the committed seeds in
    # corpus/ are read only, as in CI (D-147).
    mkdir -p "corpus-cache/$target"
    cargo +"$TOOLCHAIN" fuzz run "$target" "corpus-cache/$target" "corpus/$target" -- \
        -max_total_time="$SECONDS_PER_TARGET" -rss_limit_mb=4096 \
        2>&1 | tee -a "$log"
done

printf 'FUZZ COMPLETE: %s targets x %ss\n' "${#TARGETS[@]}" "$SECONDS_PER_TARGET"
