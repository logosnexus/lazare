# Dependencies

Lazare keeps a small dependency tree, all under permissive licenses. All
versions below are taken from `Cargo.lock` at release time; builds/gates use
`--locked` so nothing is auto-upgraded.

## Direct dependencies (runtime)

| Crate | Version | Purpose | License |
|---|---:|---|---|
| `anyhow` | 1.0.105 | Context for errors in the CLI/binary; lib returns `Result` with context | MIT OR Apache-2.0 |
| `anstream` | 1.0.1 | Colour-aware writer for the terminal UI: strips escape sequences when colour is off, enables VT or translates to the console API on Windows; already in the tree through clap | MIT OR Apache-2.0 |
| `anstyle` | 1.0.15 | Style values (colour, bold) rendered by the terminal UI; already in the tree through clap | MIT OR Apache-2.0 |
| `clap` (derive) | 4.6.10 | Argument parsing, `--help`, enum values | MIT OR Apache-2.0 |
| `clap_complete` | 4.6.12 | Shell completion scripts of `lazare completions`, generated from the clap command | MIT OR Apache-2.0 |
| `clap_mangen` | 0.3.4 | Manual pages of `lazare man`, generated from the clap command; brings `roff` 1.1.1 | MIT OR Apache-2.0 |
| `ctrlc` | 3.5.4 | Cooperative SIGINT/Ctrl-C handler for scans | MIT OR Apache-2.0 |
| `crc32fast` | 1.5.6 | CRC-32 of PNG chunks and ZIP/RAR entries | MIT OR Apache-2.0 |
| `flate2` | 1.1.11 | Inflate PNG IDAT and deflated ZIP entries when validating | MIT OR Apache-2.0 |
| `jpeg-decoder` | 0.3.2 | JPEG decoding when `--validate decode` (not used in the benchmark); see the note below | MIT OR Apache-2.0 |
| `md-5` | 0.11.0 | MD5 of E01 images written by `lazare image` | MIT OR Apache-2.0 |
| `sha1` | 0.11.0 | SHA-1 of E01 images: the `digest` section written, and stored hashes checked | MIT OR Apache-2.0 |
| `memchr` | 2.8.4 | Fast header/footer search on large images | Unlicense OR MIT |
| `miniz_oxide` | 0.9.1 | Inflater state that can be cloned at a cluster boundary, to follow a deflated ZIP entry through several pieces (`--recover index`); already in the tree through `flate2` | MIT OR Zlib OR Apache-2.0 |
| `rayon` | 1.12.0 | Parallel carving by chunk, deterministic results | MIT OR Apache-2.0 |
| `serde` | 1.0.230 | Serialize report | MIT OR Apache-2.0 |
| `serde_json` | 1.0.157 | JSON report | MIT OR Apache-2.0 |
| `sha2` | 0.11.3 | File/image SHA-256, streaming (moved to 0.11 with `md-5`) | MIT OR Apache-2.0 |
| `tempfile` | 3.27.0 | Temporary spool for stdin images; temporary directories in integration tests | MIT OR Apache-2.0 |
| `terminal_size` | 0.4.4 | Console width for the status line and tables on Linux and Windows without `unsafe` in Lazare | MIT OR Apache-2.0 |
| `toml_edit` | 0.25.19 | Reads `--config` files, parse only, with the positions used to name the line of a bad key; already in the tree through `proc-macro-crate` | MIT OR Apache-2.0 |
| `rustix` (`fs`) | 1.1.6 | Unix: `syncfs` of the output file system for `--sync batch` on Linux, and `flock` of the `lazare image` lock file | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `mimalloc` | 0.1.52 | musl targets only: allocator of the static release binaries (R2-02) | MIT |
| `lazare-winio` | 0.1.0 (path, `crates/winio`) | Windows only: length and logical sector size of a raw disk or volume, extended volume reads (`DeviceIoControl`) and the final path of an opened handle (`GetFinalPathNameByHandleW`); the only `unsafe` code of the project, outside the `lazare` crate | MIT |
| `windows-sys` | 0.101.0 | Windows only, through `lazare-winio`: the `DeviceIoControl` binding and the IOCTL structures (0.61.2 stays in the lock file through other dependencies) | MIT OR Apache-2.0 |

## Dev dependencies

| Crate | Version | Purpose | License |
|---|---:|---|---|
| `proptest` | 1.12.0 | Property tests for extent arithmetic and parsers | MIT OR Apache-2.0 |

## Fuzz (separate `fuzz/` workspace)

| Crate | Version | Purpose | License |
|---|---:|---|---|
| `libfuzzer-sys` | 0.4.13 | cargo-fuzz runtime | MIT OR Apache-2.0 |

`fuzz/` has its own `Cargo.lock` and is not part of the crate's default build.

## Transitive

- Runtime on Linux: **70 packages** (including `lazare`), counted with
  `cargo tree --locked -e normal -p lazare --prefix none` with duplicates
  removed (`sed 's/ (\*)//' | sort -u`), using cargo 1.100.1 on
  x86_64-unknown-linux-gnu; 85 with `--target all`. They include the clap/anstyle, ctrlc/nix,
  rayon/crossbeam, sha2/md-5/sha1/digest, serde, flate2/miniz_oxide and
  jpeg-decoder groups.
- Root workspace (runtime, dev and every target): 110 packages in
  `cargo metadata --locked`. The separate `fuzz/` workspace is not included
  in that count.
- `ctrlc` is maintained in the `Detegr/rust-ctrlc` repository and declares
  MSRV 1.71. It does not introduce `unsafe` into Lazare's own crates.
- All licenses are among: `MIT`, `Apache-2.0`, `Apache-2.0 WITH
  LLVM-exception`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `0BSD`,
  `Unlicense`, `Unicode-3.0`, or combinations of these licenses. There is no
  GPL/AGPL on the runtime path.
- `r-efi` (pulled in only by `getrandom` on UEFI) is `MIT OR Apache-2.0 OR
  LGPL-2.1-or-later`; the MIT/Apache branch is selected.

## Supply-chain controls

- `jpeg-decoder` says in its README that it is in maintenance mode while the
  image-rs project moves to `zune-jpeg`. It has no RustSec advisory. Lazare
  calls it only for `--validate decode` and HTML previews, inside panic
  containment and a memory limit, and its decoding is fuzzed through the
  `thumbnail` target. If an unmaintained advisory is published, the
  `cargo-deny` gate fails and the decoder is to be replaced rather than
  ignored.
- `Cargo.lock` is committed and every gate/CI command uses `--locked`.
- `deny.toml` configures `cargo-deny`: license allow-list, bans wildcard
  versions, bans arbitrary git dependencies, fails on vulnerability
  advisories, unmaintained advisories (direct or transitive) and yanked
  versions. A reviewed exception would be listed in `ignore` with its reason;
  the list is empty.
- `cargo deny check` runs in the `dependencies` job of
  `.github/workflows/ci.yml` and in `scripts/gate.sh` when `cargo-deny` is
  installed. `cargo-audit` is not used.
- Dependabot proposes weekly updates for Cargo and GitHub Actions;
  each is merged only after CI passes.

## Upgrade rules

1. Upgrading a dependency must run the full `scripts/gate.sh` and update the CHANGELOG.
2. Raise the MSRV only when a dependency requires it; record it in `docs/DECISIONS.md`.
3. Do not add a crate whose `unsafe` spreads into Lazare's parsers; crates already
   used (`sha2`, `flate2`, `rayon`, `jpeg-decoder`) are allowed internal
   `unsafe`, but the `lazare` crate stays `#![forbid(unsafe_code)]`.
4. Do not use a decode library as an oracle for the benchmark (the reason is recorded in `docs/DECISIONS.md`).
