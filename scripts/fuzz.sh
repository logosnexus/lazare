#!/usr/bin/env bash
# Run Lazare fuzz targets for a fixed wall-clock budget (gate G5; CI runs .github/workflows/fuzz.yml).
# Results are written as plain logs so the run can be audited without a GitHub
# runner.  Usage: scripts/fuzz.sh [seconds-per-target] [target ...]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SECONDS_PER_TARGET="${1:-60}"
shift || true
if [ "$#" -gt 0 ]; then
    TARGETS=("$@")
else
    TARGETS=(jpeg png pdf fat32_boot ntfs_boot ntfs_mft partition_table
             fuzz_e01 fuzz_vhd fuzz_vmdk fuzz_split_names fuzz_open_image
             fuzz_fragment_join free_stream fat32_dir ntfs_deleted_mft ntfs_history
             office_sqlite archives_media index_reassembly fuzz_image_reassembly
             exfat_dir thumbnail session_file config_file signatures_file)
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
