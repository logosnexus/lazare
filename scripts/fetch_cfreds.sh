#!/usr/bin/env bash
# Download and extract the NIST CFReDS Data Leakage Case RM#2 (FAT32, DD image).
#
# Usage:
#   ./scripts/fetch_cfreds.sh [DEST_DIR]
#
# Default destination: ~/cfreds-data
# The archive is ~219 MB; the extracted DD image is 4 GB. Ensure enough free
# space before running. NIST publishes SHA-1 values for the archive and the
# image; both are verified, with sha1sum or `shasum -a 1`, and the script stops
# when neither tool is installed (D-300).

set -euo pipefail

DEST="${1:-$HOME/cfreds-data}"
URL="https://cfreds-archive.nist.gov/data_leakage_case/images/rm%232/cfreds_2015_data_leakage_rm%232.7z"
ARCHIVE="$DEST/cfreds_2015_data_leakage_rm2.7z"
EXPECTED_ARCHIVE_SHA1="DDFE97AA3D8D0B33CC6092123090A8154945F38E"
DD_NAME="cfreds_2015_data_leakage_rm#2.dd"
EXPECTED_DD_SHA1="048961A85CA3ECED8CC73F1517442D31D4DCA0A3"

if command -v sha1sum >/dev/null 2>&1; then
  sha1() { sha1sum "$1" | awk '{print toupper($1)}'; }
elif command -v shasum >/dev/null 2>&1; then
  sha1() { shasum -a 1 "$1" | awk '{print toupper($1)}'; }
else
  echo "[!] sha1sum or shasum is required to verify the download" >&2
  exit 1
fi

mkdir -p "$DEST"

if [[ ! -f "$ARCHIVE" ]]; then
  echo "[*] Downloading $URL"
  curl -L --fail --retry 3 --progress-bar -o "$ARCHIVE.part" "$URL"
  mv "$ARCHIVE.part" "$ARCHIVE"
else
  echo "[*] Archive already exists: $ARCHIVE"
fi

echo "[*] Verifying archive SHA-1"
actual="$(sha1 "$ARCHIVE")"
if [[ "$actual" != "$EXPECTED_ARCHIVE_SHA1" ]]; then
  echo "[!] Archive SHA-1 mismatch" >&2
  echo "    expected: $EXPECTED_ARCHIVE_SHA1" >&2
  echo "    actual  : $actual" >&2
  exit 1
fi
echo "[+] Archive SHA-1 OK"

if ! command -v 7z >/dev/null 2>&1; then
  echo "[!] 7z is required to extract the archive" >&2
  exit 1
fi

echo "[*] Archive contents:"
7z l "$ARCHIVE" | sed -n '1,80p'

echo "[*] Extracting to $DEST (the DD image is 4 GB)"
7z x -y -o"$DEST" "$ARCHIVE" >/dev/null

IMAGE="$DEST/$DD_NAME"
if [[ ! -f "$IMAGE" ]]; then
  IMAGE="$(find "$DEST" -maxdepth 2 -type f \( -iname '*.dd' -o -iname '*.img' -o -iname '*.raw' \) -print -quit)"
fi
if [[ -z "${IMAGE:-}" || ! -f "$IMAGE" ]]; then
  echo "[!] No extracted DD/IMG/RAW image found in $DEST" >&2
  exit 1
fi
echo "[+] Image: $IMAGE ($(stat -c%s "$IMAGE") bytes)"

echo "[*] Verifying DD image SHA-1 from NIST answer document"
actual="$(sha1 "$IMAGE")"
if [[ "$actual" != "$EXPECTED_DD_SHA1" ]]; then
  echo "[!] DD SHA-1 mismatch" >&2
  echo "    expected: $EXPECTED_DD_SHA1" >&2
  echo "    actual  : $actual" >&2
  exit 1
fi
echo "[+] DD SHA-1 OK"

cat <<EOF

Next steps:
  lazare info  <image>
  lazare scan  <image> -o recovered-cfreds --mode unallocated \\
      --json-report cfreds-report.json

Notes:
  - Work only on a copy of the image.
  - The E01 version of the image can be scanned too (classic EWF segments).
  - This dataset is for validation, not for measuring accuracy: the archive
    does not include a per-file ground-truth manifest for Lazare's benchmark.
EOF
