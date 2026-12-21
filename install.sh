#!/usr/bin/env bash
# Install a prebuilt Lazare archive for the current Linux or macOS host.
#
# Usage:
#   ./install.sh
#   LAZARE_VERSION=0.1.0 ./install.sh
#   LAZARE_LIBC=gnu ./install.sh          # Linux x86_64 only; glibc 2.28+
#   LAZARE_INSTALL_DIR="$HOME/bin" ./install.sh
#   LAZARE_SHA256=<sha256 of the archive> ./install.sh
#
# Release assets are verified against the published SHA256SUMS before the
# binary is installed. That file comes from the same place as the archive, so
# it only catches a damaged download. D-345: the GitHub build attestation is
# also checked whenever the GitHub CLI is installed and signed in
# (LAZARE_VERIFY_ATTESTATION=auto, the default; 1 requires it, 0 skips it),
# and LAZARE_SHA256 checks the archive against a checksum taken from another
# source. Windows users should download the .zip release archive.
set -euo pipefail

REPO="${LAZARE_REPO:-logosnexus/lazare}"
VERSION="${LAZARE_VERSION:-}"
INSTALL_DIR="${LAZARE_INSTALL_DIR:-$HOME/.local/bin}"
VERIFY_ATTESTATION="${LAZARE_VERIFY_ATTESTATION:-auto}"
PINNED_SHA256="${LAZARE_SHA256:-}"

die() {
    printf 'install.sh: %s\n' "$*" >&2
    exit 1
}

need() {
    command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        die "sha256sum or shasum is required to verify the download"
    fi
}

case "$VERIFY_ATTESTATION" in
    auto|0|1) ;;
    *) die "LAZARE_VERIFY_ATTESTATION must be auto, 1 or 0, got: $VERIFY_ATTESTATION" ;;
esac
if [ -n "$PINNED_SHA256" ]; then
    PINNED_SHA256="$(printf '%s' "$PINNED_SHA256" | tr 'A-F' 'a-f')"
    case "$PINNED_SHA256" in
        *[!0-9a-f]*) die "LAZARE_SHA256 must be 64 hexadecimal digits" ;;
    esac
    [ "${#PINNED_SHA256}" -eq 64 ] || die "LAZARE_SHA256 must be 64 hexadecimal digits"
fi

need curl
need tar
need uname
need mktemp

os="$(uname -s)"
machine="$(uname -m)"

case "$os" in
    Linux) os=linux ;;
    Darwin) os=darwin ;;
    *) die "unsupported operating system: $os (use the release .zip on Windows)" ;;
esac

case "$machine" in
    x86_64|amd64) arch=x86_64 ;;
    arm64|aarch64) arch=aarch64 ;;
    *) die "unsupported architecture: $machine" ;;
esac

case "$os-$arch" in
    linux-x86_64)
        libc="${LAZARE_LIBC:-musl}"
        case "$libc" in
            musl) target=x86_64-unknown-linux-musl ;;
            gnu) target=x86_64-unknown-linux-gnu ;;
            *) die "LAZARE_LIBC must be musl or gnu, got: $libc" ;;
        esac
        ;;
    linux-aarch64)
        target=aarch64-unknown-linux-musl
        ;;
    darwin-x86_64)
        target=x86_64-apple-darwin
        ;;
    darwin-aarch64)
        target=aarch64-apple-darwin
        ;;
    *)
        die "no Lazare release archive for $os-$arch"
        ;;
esac

if [ -z "$VERSION" ]; then
    latest_url="$(curl -fsSL -o /dev/null -w '%{url_effective}' \
        "https://github.com/$REPO/releases/latest")" \
        || die "cannot resolve the latest release for $REPO"
    VERSION="${latest_url##*/}"
fi
VERSION="${VERSION#v}"
[ -n "$VERSION" ] || die "could not determine a release version"

if [ -n "${LAZARE_BASE_URL:-}" ]; then
    base_url="$LAZARE_BASE_URL"
else
    base_url="https://github.com/$REPO/releases/download/v$VERSION"
fi

archive="lazare-$VERSION-$target.tar.gz"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/lazare-install.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

printf 'Downloading %s\n' "$archive"
curl -fsSL "$base_url/$archive" -o "$tmp/$archive" \
    || die "cannot download $base_url/$archive"
curl -fsSL "$base_url/SHA256SUMS" -o "$tmp/SHA256SUMS" \
    || die "cannot download $base_url/SHA256SUMS"

expected="$(awk -v file="$archive" '$2 == file { print $1; exit }' "$tmp/SHA256SUMS")"
[ -n "$expected" ] || die "SHA256SUMS has no entry for $archive"
actual="$(sha256_file "$tmp/$archive")"
[ "$expected" = "$actual" ] || die "checksum mismatch for $archive"
if [ -n "$PINNED_SHA256" ]; then
    [ "$PINNED_SHA256" = "$actual" ] || die "$archive does not match LAZARE_SHA256"
fi

# D-345: check where the archive was built, unless told not to. In auto mode
# a missing or signed-out GitHub CLI is said plainly instead of passed over.
attested=0
case "$VERIFY_ATTESTATION" in
    1)
        need gh
        gh auth status >/dev/null 2>&1 \
            || die "LAZARE_VERIFY_ATTESTATION=1 needs the GitHub CLI signed in (gh auth login)"
        gh attestation verify "$tmp/$archive" --repo "$REPO" \
            || die "the build attestation of $archive could not be verified"
        attested=1
        ;;
    auto)
        if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
            gh attestation verify "$tmp/$archive" --repo "$REPO" \
                || die "the build attestation of $archive could not be verified (set LAZARE_VERIFY_ATTESTATION=0 to skip it)"
            attested=1
        fi
        ;;
esac
if [ "$attested" = 0 ] && [ -z "$PINNED_SHA256" ]; then
    printf '%s\n' \
        "install.sh: note: only the release's own SHA256SUMS was checked; it catches a damaged" \
        "  download, not a release changed at its source. To check more, sign in to the GitHub" \
        "  CLI (gh) so the build attestation is verified, or set LAZARE_SHA256 to the archive's" \
        "  checksum from another source." >&2
fi

mkdir "$tmp/extract"
tar -xzf "$tmp/$archive" -C "$tmp/extract"
binary="$tmp/extract/lazare"
[ -f "$binary" ] || die "archive does not contain lazare"
chmod +x "$binary"

reported="$("$binary" --version | head -n 1 | tr -d '\r')"
case "$reported" in
    *"$VERSION"*) ;;
    *) die "version check failed: expected $VERSION, got: $reported" ;;
esac

mkdir -p "$INSTALL_DIR"
install -m 0755 "$binary" "$INSTALL_DIR/lazare"
printf 'Installed lazare %s (%s) to %s/lazare\n' "$VERSION" "$target" "$INSTALL_DIR"

case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *) printf 'Add %s to PATH to run lazare from any directory.\n' "$INSTALL_DIR" ;;
esac
