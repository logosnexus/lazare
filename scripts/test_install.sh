#!/usr/bin/env bash
# D-345: exercise install.sh against a local release (file:// URLs) and stub
# GitHub CLIs: the checksum, LAZARE_SHA256 and attestation outcomes. Runs on
# x86_64 or aarch64 Linux; needs curl, tar and sha256sum.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/lazare-install-test.XXXXXX")"
trap 'rm -rf "$work"' EXIT

version=9.9.9
case "$(uname -m)" in
    x86_64|amd64) target=x86_64-unknown-linux-musl ;;
    arm64|aarch64) target=aarch64-unknown-linux-musl ;;
    *) echo "SKIPPED: test_install.sh runs on x86_64 or aarch64 Linux only"; exit 0 ;;
esac
[ "$(uname -s)" = Linux ] || { echo "SKIPPED: test_install.sh runs on Linux only"; exit 0; }

release="$work/release"
mkdir -p "$release" "$work/pkg"
printf '#!/bin/sh\necho "lazare %s"\n' "$version" > "$work/pkg/lazare"
chmod +x "$work/pkg/lazare"
archive="lazare-$version-$target.tar.gz"
tar -czf "$release/$archive" -C "$work/pkg" lazare
good="$(sha256sum "$release/$archive" | awk '{print $1}')"
printf '%s  %s\n' "$good" "$archive" > "$release/SHA256SUMS"

# stub NAME AUTH VERIFY: a `gh` whose `auth status` and `attestation verify`
# exit with the given codes.
stub() {
    mkdir -p "$work/$1"
    cat > "$work/$1/gh" <<STUB
#!/bin/sh
case "\$1" in
    auth) exit $2 ;;
    attestation) echo "gh attestation \$*" >> "$work/$1/calls"; exit $3 ;;
esac
exit 1
STUB
    chmod +x "$work/$1/gh"
}
stub signed-out 1 0
stub signed-in 0 0
stub forged 0 1

fails=0
# run NAME EXPECT(0|1) GH_DIR [VAR=VALUE ...]: run the installer and check
# its exit status; its stderr is kept in $work/NAME.err.
run() {
    local name=$1 expect=$2 gh_dir=$3
    shift 3
    local status=0
    env -i PATH="$work/$gh_dir:/usr/bin:/bin" HOME="$work/home-$name" TMPDIR="$work" \
        LAZARE_VERSION="$version" LAZARE_BASE_URL="file://$release" \
        LAZARE_INSTALL_DIR="$work/bin-$name" "$@" \
        bash "$ROOT/install.sh" > "$work/$name.out" 2> "$work/$name.err" || status=$?
    if { [ "$expect" = 0 ] && [ "$status" != 0 ]; } || { [ "$expect" = 1 ] && [ "$status" = 0 ]; }; then
        echo "FAIL: $name exited $status"
        cat "$work/$name.err"
        fails=$((fails + 1))
    else
        echo "ok: $name"
    fi
}
note() { grep -q "only the release's own SHA256SUMS was checked" "$work/$1.err"; }

run checksum-only 0 signed-out
note checksum-only || { echo "FAIL: no same-origin note without an attestation"; fails=$((fails + 1)); }
[ -x "$work/bin-checksum-only/lazare" ] || { echo "FAIL: not installed"; fails=$((fails + 1)); }

run attested 0 signed-in
if note attested; then echo "FAIL: note printed after a verified attestation"; fails=$((fails + 1)); fi
grep -q "attestation verify" "$work/signed-in/calls" || { echo "FAIL: attestation not checked"; fails=$((fails + 1)); }

run forged-attestation 1 forged
[ ! -e "$work/bin-forged-attestation/lazare" ] || { echo "FAIL: installed despite a failed attestation"; fails=$((fails + 1)); }
run forged-skipped 0 forged LAZARE_VERIFY_ATTESTATION=0
run required-signed-out 1 signed-out LAZARE_VERIFY_ATTESTATION=1
run bad-mode 1 signed-out LAZARE_VERIFY_ATTESTATION=yes

run pinned 0 signed-out LAZARE_SHA256="$good"
if note pinned; then echo "FAIL: note printed with a pinned checksum"; fails=$((fails + 1)); fi
run pinned-wrong 1 signed-out LAZARE_SHA256="$(printf '0%.0s' $(seq 64))"
run pinned-malformed 1 signed-out LAZARE_SHA256=xyz

# D-834: there is no archive for macOS, and the installer says what to do.
stub macos 1 0
printf '#!/bin/sh\ncase "$1" in -s) echo Darwin ;; *) echo arm64 ;; esac\n' > "$work/macos/uname"
chmod +x "$work/macos/uname"
run macos 1 macos
grep -q "build Lazare from source" "$work/macos.err" || { echo "FAIL: no hint about the source build on macOS"; fails=$((fails + 1)); }

printf '%s  %s\n' "$(printf 'a%.0s' $(seq 64))" "$archive" > "$release/SHA256SUMS"
run sums-mismatch 1 signed-in

[ "$fails" = 0 ] || { echo "$fails install.sh check(s) failed"; exit 1; }
echo "install.sh: all checks passed"
