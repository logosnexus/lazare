#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# D-565: `|| true` so a missing field reaches the message below instead of
# ending the script at grep under `set -e`/`pipefail`.
MSRV=$({ grep -m1 '^rust-version' Cargo.toml || true; } | cut -d'"' -f2)
if [ -z "$MSRV" ]; then
  echo "rust-version not found in Cargo.toml" >&2
  exit 1
fi
if ! rustup toolchain list 2>/dev/null | grep -q "^${MSRV}"; then
  # D-300: a missing toolchain fails the check; skipping it takes an explicit
  # LAZARE_SKIP_MSRV=1, so a local gate cannot end green without it.
  if [ "${LAZARE_SKIP_MSRV:-0}" = 1 ]; then
    echo "SKIPPED MSRV ${MSRV} (toolchain missing, LAZARE_SKIP_MSRV=1)"
    exit 0
  fi
  echo "MSRV ${MSRV} toolchain is not installed: run 'rustup toolchain install ${MSRV}'," >&2
  echo "or set LAZARE_SKIP_MSRV=1 to skip this check on purpose" >&2
  exit 1
fi
echo "== MSRV ${MSRV} =="
cargo +"${MSRV}" check --workspace --locked
