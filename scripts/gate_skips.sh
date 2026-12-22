# Skip accounting for scripts/gate.sh (D-560).  Sourced, not run.
#
# A gate step that cannot run calls `skip KEY REASON`.  The skip passes only
# when LAZARE_GATE_ALLOW_SKIPS (space or comma separated) names KEY, or is
# `all` (the default, for a local run without root or optional tools); any
# other skip fails the gate on the spot.  LAZARE_REQUIRE_IMAGES=1 forbids the
# bench-image skips even under `all`, and LAZARE_GATE_STRICT=1 forbids every
# skip.  `gate_summary` ends the gate: `GATE GREEN` only when nothing was
# skipped, otherwise a line that names every skipped key.  On GitHub Actions
# each skip is also a warning annotation, so it shows on the run page.

GATE_SKIPS=()

# The allow-list as one space-separated string with padding spaces.
_gate_allow_list() {
    printf ' %s ' "$(printf '%s' "${LAZARE_GATE_ALLOW_SKIPS-all}" | tr ',' ' ')"
}

# skip_allowed KEY: true when a skip of KEY passes.  `repro:*` asks whether
# every review scenario may skip (only under `all`).
skip_allowed() {
    local key="$1"
    if [ "${LAZARE_GATE_STRICT:-0}" = 1 ]; then
        return 1
    fi
    if [ "${LAZARE_REQUIRE_IMAGES:-0}" = 1 ]; then
        case "$key" in
            bench-images | golden | repro:R7 | repro:R8 | "repro:*") return 1 ;;
        esac
    fi
    case "$(_gate_allow_list)" in
        *" all "* | *" $key "*) return 0 ;;
    esac
    return 1
}

# allowed_repro_ids: the review scenario IDs whose skip is allowed.
allowed_repro_ids() {
    local key
    for key in $(_gate_allow_list); do
        case "$key" in
            repro:*)
                if skip_allowed "$key"; then
                    printf '%s\n' "${key#repro:}"
                fi
                ;;
        esac
    done
}

# skip KEY REASON: record an allowed skip, or fail the gate.
skip() {
    local key="$1" reason="$2"
    if ! skip_allowed "$key"; then
        echo "FAIL: $key skipped ($reason) and not allowed by LAZARE_GATE_ALLOW_SKIPS"
        exit 1
    fi
    echo "SKIPPED $key ($reason)"
    if [ "${GITHUB_ACTIONS:-}" = true ]; then
        echo "::warning title=gate step skipped::$key: $reason"
    fi
    GATE_SKIPS+=("$key")
}

# record_repro_skips FILE: add the scenarios review_repro.py skipped (one
# `ID reason` line each, as --skip-log writes them).
record_repro_skips() {
    local file="$1" id reason
    [ -f "$file" ] || return 0
    while read -r id reason; do
        [ -n "$id" ] || continue
        if [ "${GITHUB_ACTIONS:-}" = true ]; then
            echo "::warning title=review scenario skipped::$id: $reason"
        fi
        GATE_SKIPS+=("repro:$id")
    done <"$file"
}

# bench_images_present: true when every tracked bench image manifest has its
# image beside it.
bench_images_present() {
    local manifest found=0
    for manifest in bench/images/*.json; do
        [ -f "$manifest" ] || continue
        found=1
        [ -f "${manifest%.json}.img" ] || return 1
    done
    [ "$found" = 1 ]
}

# bench_image_tools_present: true when bench/make_images.py finds every tool
# it runs (D-670: FAT32 is written with mtools, NTFS through ntfs-3g).
bench_image_tools_present() {
    local tool
    for tool in parted losetup mkfs.vfat mmd mcopy mdel mdir mkntfs ntfs-3g mount umount; do
        command -v "$tool" >/dev/null || return 1
    done
}

gate_summary() {
    if [ "${#GATE_SKIPS[@]}" -eq 0 ]; then
        echo "GATE GREEN"
    else
        echo "GATE GREEN WITH ${#GATE_SKIPS[@]} ALLOWED SKIP(S): ${GATE_SKIPS[*]}"
    fi
}
