# Installation

This page installs Lazare 0.1.0 from the GitHub release assets, verifies the
download, and builds from source when a prebuilt archive is not suitable.

> **Canonical source:** <https://github.com/logosnexus/lazare>
>
> **Release:** 0.1.0
>
> **Audience:** forensic examiners, incident responders, and engineers setting
> up a workstation or an analysis VM.

## 1. Choose a package

Each release publishes six archives, a Debian package, an RPM package, an SPDX
SBOM (`lazare-<version>.spdx.json`), `SHA256SUMS` and `install.sh`. Unix
archives contain `lazare`, `README.md`, `LICENSE` and `CHANGELOG.md`; the Windows archive contains `lazare.exe` and the same
documents.

| Target | Runtime | Archive |
|---|---|---|
| `x86_64-unknown-linux-gnu` | glibc 2.28 or newer | `lazare-0.1.0-x86_64-unknown-linux-gnu.tar.gz` |
| `x86_64-unknown-linux-musl` | static, no libc requirement | `lazare-0.1.0-x86_64-unknown-linux-musl.tar.gz` |
| `aarch64-unknown-linux-musl` | static, ARM64 Linux | `lazare-0.1.0-aarch64-unknown-linux-musl.tar.gz` |
| `x86_64-pc-windows-msvc` | 64-bit Windows | `lazare-0.1.0-x86_64-pc-windows-msvc.zip` |
| `aarch64-apple-darwin` | macOS 11+ on Apple silicon | `lazare-0.1.0-aarch64-apple-darwin.tar.gz` |
| `x86_64-apple-darwin` | macOS 11+ on Intel | `lazare-0.1.0-x86_64-apple-darwin.tar.gz` |
| Debian `amd64` | Debian/Ubuntu, no runtime dependencies | `lazare_0.1.0-1_amd64.deb` |
| RPM `x86_64` | Fedora, RHEL and its rebuilds; no runtime dependencies | `lazare-0.1.0-1.x86_64.rpm` |

The musl archives are the default for x86_64 Linux. They are fully static and
do not depend on the host glibc. The gnu archive is linked against glibc 2.28
and uses the system allocator. Both write the same files. All Linux release
builds use runtime CPU feature detection and are not compiled with
`-C target-cpu=native`.

Take the gnu archive (with the installer: `LAZARE_LIBC=gnu`) where address space
is limited (`ulimit -v`): for long files the static binary reserves more of it
than it uses ([limits](LIMITATIONS.md#resources)).

**0.1.0 was published three times.** All three builds print `lazare 0.1.0`; the
JSON report of a scan names the commit in `tool_info.commit`. Replace a build of
commit `967c546` or `eddbdf5`: its static binary needs more memory for long
files and more time for empty space. A scan of an 86 GB disk image with
`--max-size 512M` took up to 1.3 GiB and 64 s of CPU time with that of
`eddbdf5`, and takes 0.85 GiB and 29 s with the current one.

Both Linux packages carry the static x86_64 musl binary. The repository does
not commit prebuilt binaries; the release assets are the only
binaries the project publishes.

## 2. Install with the release installer (Linux and macOS)

The installer detects the operating system and architecture, downloads the
matching archive, verifies it against the release `SHA256SUMS`, checks
`lazare --version`, and installs to `$HOME/.local/bin`.

```bash
curl -fsSLO https://raw.githubusercontent.com/logosnexus/lazare/v0.1.0/install.sh
less install.sh
LAZARE_VERSION=0.1.0 bash install.sh
lazare --version
# lazare 0.1.0
```

Useful settings:

| Variable | Meaning |
|---|---|
| `LAZARE_VERSION` | Version to install without the leading `v`; defaults to the latest release. |
| `LAZARE_LIBC` | `musl` (default) or `gnu` on x86_64 Linux. ARM64 Linux always uses musl. |
| `LAZARE_INSTALL_DIR` | Destination directory, default `$HOME/.local/bin`. |
| `LAZARE_VERIFY_ATTESTATION` | `auto` (default): verify the GitHub build attestation when the GitHub CLI is installed and signed in. `1`: require it. `0`: skip it. |
| `LAZARE_SHA256` | The archive's SHA-256, taken from a source you trust; the install stops if it differs. |

The archive and `SHA256SUMS` come from the same release, so that checksum
catches a damaged or truncated download, not a release that was tampered with
at its source. The attestation check (`gh attestation verify`) shows where the
archive was built; with the default `auto` it runs whenever `gh` is signed in,
and a failed check stops the install. When neither the attestation nor
`LAZARE_SHA256` was checked, the installer says so. These settings and the
`LAZARE_REPO` / `LAZARE_BASE_URL` overrides are yours to set; the installer
trusts whatever source they name.

If `$HOME/.local/bin` is not on `PATH`, add it in your shell profile. For a
system-wide install, run the installer with
`LAZARE_INSTALL_DIR=/usr/local/bin` and appropriate permissions, or use the
manual `install` commands below.

## 3. Install manually

### Linux and macOS

Set the archive name for the host, then download the archive and checksums from
the release:

```bash
version=0.1.0
target=x86_64-unknown-linux-musl   # or x86_64-unknown-linux-gnu
archive="lazare-$version-$target.tar.gz"
base="https://github.com/logosnexus/lazare/releases/download/v$version"
curl -fsSLO "$base/$archive"
curl -fsSLO "$base/SHA256SUMS"
```

Verify the one archive against the checksum file:

```bash
grep "  $archive\$" SHA256SUMS | sha256sum -c -
```

On macOS `sha256sum` is usually absent; use `shasum` instead:

```bash
grep "  $archive\$" SHA256SUMS | shasum -a 256 -c -
```

Optionally verify the build provenance with an authenticated GitHub CLI:

```bash
gh attestation verify "$archive" --repo logosnexus/lazare
```

Extract and install:

```bash
tar -xzf "$archive"
sudo install -m 0755 lazare /usr/local/bin/lazare
lazare --version
# lazare 0.1.0
```

### Windows PowerShell

Download `lazare-0.1.0-x86_64-pc-windows-msvc.zip` and `SHA256SUMS` from the
release page, then compare the hash before extracting:

```powershell
$archive = "lazare-0.1.0-x86_64-pc-windows-msvc.zip"
$expected = (Select-String -Path .\SHA256SUMS -Pattern "  $archive$").Line.Split()[0]
$actual = (Get-FileHash .\$archive -Algorithm SHA256).Hash.ToLower()
if ($actual -ne $expected) { throw "checksum mismatch" }
Expand-Archive .\$archive -DestinationPath .\lazare
.\lazare\lazare.exe --version
# lazare 0.1.0
```

To install for the current user:

```powershell
New-Item -ItemType Directory -Force "$HOME\bin" | Out-Null
Copy-Item .\lazare\lazare.exe "$HOME\bin\lazare.exe"
$env:Path += ";$HOME\bin"
lazare --version
```

For a persistent setting, add `$HOME\bin` to the user `Path` and open a new
terminal. The executable is unsigned; if SmartScreen warns, verify the SHA-256
and the source before running it.

### Debian and Ubuntu

Download the `.deb` and `SHA256SUMS`, verify the checksum, then install:

```bash
version=0.1.0
base="https://github.com/logosnexus/lazare/releases/download/v$version"
deb="lazare_${version}-1_amd64.deb"
curl -fsSLO "$base/$deb"
curl -fsSLO "$base/SHA256SUMS"
grep "  $deb\$" SHA256SUMS | sha256sum -c -
sudo apt install "./$deb"
lazare --version
# lazare 0.1.0
```

If an older build of 0.1.0 is installed, `apt` sees no newer version; use
`sudo apt install --reinstall "./$deb"`.

The package installs `/usr/bin/lazare` plus the README and copyright under
`/usr/share/doc/lazare/`. Its binary is static and declares no runtime
dependencies.

### Fedora, RHEL and derivatives

Download the `.rpm` and `SHA256SUMS`, verify the checksum, then install:

```bash
version=0.1.0
base="https://github.com/logosnexus/lazare/releases/download/v$version"
rpm="lazare-${version}-1.x86_64.rpm"
curl -fsSLO "$base/$rpm"
curl -fsSLO "$base/SHA256SUMS"
grep "  $rpm\$" SHA256SUMS | sha256sum -c -
sudo dnf install "./$rpm"
lazare --version
# lazare 0.1.0
```

If an older build of 0.1.0 is installed, `dnf` sees no newer version; use
`sudo dnf reinstall "./$rpm"`.

The package installs `/usr/bin/lazare`, the README under
`/usr/share/doc/lazare/` and the licence under `/usr/share/licenses/lazare/`.
Its binary is static and the package declares no requirements. The release
workflow installs and runs it in Fedora and Rocky Linux 9 containers before
publishing. The RPM is not GPG-signed; `dnf install` of a local file does not
ask for a signature, and the checksum and the release attestation are the
integrity checks. Remove it with `sudo dnf remove lazare`.

### `cargo binstall`

`Cargo.toml` carries `[package.metadata.binstall]` entries for the same release
archives. The crate is not yet published on crates.io, so `cargo binstall
lazare` will use these entries once that publication exists; until then use the
installer or build from source.

The compile fallback is disabled, so `cargo binstall` succeeds only when it can
download and verify a matching published archive.

## 4. Verify the installation

```bash
lazare --version
lazare scan --help
```

Inspect a known image before scanning evidence:

```bash
lazare info /path/to/test-image.img
```

A supported filesystem is reported with its partition offset, cluster geometry
and free extents. An unsupported or unparsable image still scans with `raw`
when that mode is selected, but `info` will say what was detected.

### Shell completions and manual pages

The archives and packages hold only the binary and its documents; the binary
prints its own completion scripts and manual pages. For bash, zsh, fish,
PowerShell or Elvish:

```bash
lazare completions bash > ~/.local/share/bash-completion/completions/lazare
lazare completions zsh > "${fpath[1]}/_lazare"
lazare completions fish > ~/.config/fish/completions/lazare.fish
```

`lazare man` prints `lazare(1)`; `--output DIR` writes every page, one per
command, into an existing directory:

```bash
mkdir -p ~/.local/share/man/man1
lazare man --output ~/.local/share/man/man1
man lazare-scan
```

## 5. Build from source

Lazare requires Rust 1.88 or newer (MSRV). The repository's
`rust-toolchain.toml` pins Rust 1.100.1 for reproducible build, test and lint.

```bash
git clone https://github.com/logosnexus/lazare.git
cd lazare
cargo build --release --locked
./target/release/lazare --version
```

Install the binary into Cargo's bin directory:

```bash
cargo install --path . --locked
lazare --version
```

### Static musl build

The release workflow uses `cargo-zigbuild` so the C dependency of the musl
allocator is compiled with Zig:

```bash
python3 -m venv zigbuild-venv
zigbuild-venv/bin/python -m pip install "cargo-zigbuild==0.25.0" "ziglang==0.15.1"
rustup target add x86_64-unknown-linux-musl
CARGO_ZIGBUILD_PYTHON_PATH="$PWD/zigbuild-venv/bin/python" \
  zigbuild-venv/bin/cargo-zigbuild zigbuild --release --locked \
  --target x86_64-unknown-linux-musl
file target/x86_64-unknown-linux-musl/release/lazare
```

Alternatively, install `musl-tools` and set the C compiler explicitly:

```bash
rustup target add x86_64-unknown-linux-musl
CC_x86_64_unknown_linux_musl=musl-gcc \
  cargo build --release --locked --target x86_64-unknown-linux-musl
```

The musl build uses `mimalloc`; the glibc and Windows builds use the platform
allocator. `.cargo/config.toml` holds a setting that makes `mimalloc` give
large blocks back to the system at once. Cargo reads it when it builds inside
the repository, but not for `cargo install --git`: a static binary built that
way works, but needs more memory for long files.

### Development and test prerequisites

- Python 3.11 or newer for `bench/` and `scripts/` (the performance gates read
  their thresholds with `tomllib`).
- `ntfs-3g` on Linux for NTFS fixtures.
- Pillow is optional; the Part O performance check and some benchmark helpers
  use it when installed.

Run the test suite and the release gate from the repository root:

```bash
cargo test --all-features --locked
bash scripts/gate.sh
```

## 6. Troubleshooting

| Symptom | Cause and remedy |
|---|---|
| `GLIBC_2.28 not found` (or newer) | Use the static `x86_64-unknown-linux-musl` archive, or build from source on the older system. |
| `Permission denied` | Make the binary executable with `chmod +x lazare`, or install it with `install -m 0755`. |
| `lazare: command not found` | Add the install directory (`$HOME/.local/bin` by default) to `PATH`. |
| macOS refuses to open a browser-downloaded binary | Remove the quarantine attribute with `xattr -d com.apple.quarantine lazare`, or install with `curl` and `install.sh`. |
| SmartScreen warning on Windows | The executable is unsigned. Verify `SHA256SUMS` and the source before running it. |
| Checksum mismatch | Delete the download and retry from the release URL. Do not run a mismatched archive. |
| `cannot open image` | Check the path and read permissions. Lazare opens images read-only; it never repairs a missing permission by writing. |
| Raw device access fails on Windows | Use an elevated shell and the `\\.\PhysicalDriveN` or `\\.\E:` path. Real-device validation is still limited; see [limitations](LIMITATIONS.md#platforms). |
| Output directory not empty | Choose an empty directory or pass `--force` only when you intend to add files to an existing output set. |

## 7. Next steps

- [Quick start](QUICKSTART.md) — a safe first recovery.
- [User guide](USAGE.md) — commands, options and exit codes.
- [Documentation hub](README.md) — the full documentation map.
- [CFReDS guide](CFREDS.md) — download and scan the NIST test images.
