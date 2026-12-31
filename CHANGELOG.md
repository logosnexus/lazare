# Changelog

All notable changes to Lazare are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] — 2027-01-01

First public version, *Lazare, veni foras*.

### Added

- **Carving with validation** of JPEG, PNG, PDF, DOCX, XLSX and SQLite 3. Each
  candidate is parsed (JPEG markers and scans, PNG chunks and CRC-32, PDF xref
  and trailer, the ZIP directory and OOXML main part, the SQLite header and
  page count) and labelled `verified`, `structural`, `suspect`, `partial` or
  `repaired`. `--validate decode` adds full decoding.
- **Filesystem awareness** for FAT12/16/32, exFAT and NTFS inside MBR, GPT or
  superfloppy layouts: `--mode unallocated` (default) scans only free clusters,
  with `allocated` and `raw` modes, partition selection, backup boot sectors
  and `--free-stream`, which reads the free space of each volume as one stream.
- **Inputs:** raw/dd, split raw, EnCase E01 segment sets, VHD (fixed and
  dynamic), VMDK (flat and sparse), stdin and raw disk or volume devices on
  Linux and Windows, all opened read-only.
- **`lazare image`** copies a disk or image to raw or E01 with SHA-256 (and MD5
  for E01) and a map of unreadable ranges.
- **Reports:** JSON report (schema 2, with `--report-schema 1` for the older
  shape) and its JSON Schema, CSV, a self-contained HTML review page,
  `--manifest` SHA256SUMS, coded warnings and a coverage map.
- **Opt-in depth:** `--repair` for truncated files, `--fragment-recovery` and
  `--max-fragments` for split files, `--metadata` for deleted directory entries,
  `--save-session` / `--resume` for header discovery.
- **Operations:** parallel extent scanning, memory, output and time budgets,
  cooperative Ctrl-C with a partial report, exit codes 0/1/2/3/4/130, and a
  terminal UI that keeps stdout for machine output.
- **Release tooling:** release archives for Linux (glibc, musl, ARM64) and
  Windows, a Debian package, `install.sh`, SHA-256 checksums and build
  provenance attestations.
- **Documentation:** README with banner and terminal recording; user guide,
  reports reference, how it works, benchmark, limitations and FAQ under
  `docs/`. `bench/render_docs.py` (gate G9) checks the generated option table
  in `docs/USAGE.md` and the test count in `CONTRIBUTING.md`, and
  `scripts/readme_assets.py` regenerates the images.

### Changes during release preparation

#### Added

- **PPTX, MP4, ZIP and RAR carving.** PowerPoint packages (`.pptx`,
  slide shows and templates) are carved like DOCX and XLSX. Plain ZIP
  archives that are not Office packages (including JAR and EPUB) are carved
  as `zip`; stored and deflated entries are checked with their CRC-32 and the
  archive is `verified`, entries packed with other methods or encrypted keep
  it `structural`. MP4, MOV, M4V and 3GP files are carved by walking their
  top-level boxes from the `ftyp` box; every sample in the `moov` tables must
  fall inside an `mdat` box and H.264/H.265 samples must split into whole NAL
  units. Frames are not decoded, so an MP4 is never better than
  `structural`. HEIC, AVIF and other still-image `ftyp` brands are skipped.
  RAR 1.5–4.x and RAR 5 archives are carved by walking their block chains
  with the header CRCs; stored, unencrypted files are checked with their
  CRC-32 and a fully checked archive is `verified`. Archives with encrypted
  headers are skipped. New fuzz target `archives_media`.
- **RPM package.** Releases now also publish
  `lazare-<version>-1.x86_64.rpm` for Fedora, RHEL and their rebuilds. It
  carries the same static musl binary as the `.deb`, declares no
  requirements, is listed in `SHA256SUMS` and attested; the release workflow
  installs and runs it in Fedora and Rocky Linux 9 containers before
  publishing.
- **SBOM release asset.** Releases attach
  `lazare-<version>.spdx.json`, the SPDX bill of materials of the build,
  listed in `SHA256SUMS` and attested with the binaries.
- **Release checks.** A tag is published only when the `ci`
  workflow passed on that commit.
- **`--config FILE`**: options read from a TOML file. Keys are the long
  option names without dashes, in one table per command (`[scan]`, `[info]`,
  `[image]`) and optionally in a table per help section (`[scan.recovery]`);
  global options come first. An option typed on the command line replaces the
  file's value. Unknown keys, a key in the wrong section, a key set twice and
  bad values are usage errors (exit 2) that name the file, key and line; the
  same dependency checks apply as on the command line. `docs/examples/lazare.toml`
  lists every option with its default. `toml_edit` (already in the tree) becomes a
  direct dependency.
- **`--recover ntfs-history` with `--history-sources logfile,usn,vss|all`** (opt-in, implies `--recover metadata`): on NTFS, recover deleted files whose `$MFT` record was reused
  by a new file. Old record images are rebuilt from `$LogFile` (the image
  logged when the record was freed, or the record replayed through its
  logged operations), read from the `$MFT` of each Volume Shadow Copy
  snapshot, and named from `$UsnJrnl` deletions. The new rows carry
  `metadata_notes` such as `logfile_dealloc_image`, `logfile_replayed_image`,
  `vss_snapshot_copy`, `mft_record_reused` and `usn_delete_seen`, are never
  `verified`, and are counted in a `METADATA_HISTORY` warning
  (`METADATA_HISTORY_LIMIT` and `METADATA_HISTORY_UNREADABLE` when a bound
  was hit or a source could not be read). The report's `options` gains
  `metadata_history`. A default scan, and `--recover metadata` alone, are unchanged.
- **`ntfs_history` fuzz target** for the three new readers.
- **`--recover index`** (experimental): puts back an MP4, ZIP, DOCX,
  XLSX, PPTX or SQLite file split into any number of pieces by following its
  own index (sample table, central directory, b-tree pages) through the
  volume's free space. Results pass the usual deep validation; MP4 results are
  `structural`, and a result more than one placement explains is `suspect`.
  `join.method` gains `index_mp4_sample_table`, `index_zip_central_directory`
  and `index_sqlite_btree`; `options.index_reassembly` is new. Off by default:
  a scan without the flag is unchanged.
- **`--recover images`** (experimental, turns on `--recover fragments` too)
  reassembles JPEG and PNG files whose fragments are separated by other data,
  choosing each next cluster by how well the picture continues across the
  boundary and backtracking from dead ends. JPEG results are always `suspect`;
  PNG results are written only when every chunk CRC matches. On synthetic
  volumes it recovered 99 % of the JPEG and all PNG cases of a held-out set,
  against about 9 % and 70 % for `--recover fragments` alone; 3 of the 1,330 joins made on the
  development and held-out sets were wrong, all `suspect`. `join.method`
  gains `jpeg_boundary_match` and `png_boundary_match`.
- **`--recover fragments` joins every supported type**: DOCX, XLSX,
  PPTX, ZIP, RAR, SQLite and MP4 now join JPEG, PNG and PDF. The ZIP family and
  RAR end at their end record and are `verified` by the CRC-32 of every entry;
  SQLite uses the length in its header and needs a b-tree or freelist trunk
  page on both sides of the junction; MP4 is written as `structural` (never `verified`) and only
  when the NAL units of video samples behind the junction check out. A second
  stitch that also passes makes the first `suspect`, with `join_alternatives`.
  Measured on the test fixtures, every cut of a ZIP, DOCX, XLSX or PPTX with
  stored or deflated entries and of a RAR with stored entries is stitched
  exactly, as are 97 % of the cuts of a SQLite database made of b-tree pages
  and 71 to 85 % of those of an MP4. No stitch was wrong, and none was written
  when a cluster of the tail was missing.
- **`join.method`** in the report gains `sqlite_page_walk` and `mp4_nal_walk`
  (the schema lists the three methods).
- **`--recover metadata` recovers deleted files up to `--max-size`**. A deleted
  NTFS, FAT or exFAT file is read through its run list or cluster chain up to
  the smallest of `--max-size`, the memory left under `--max-memory` and
  `--max-output`. A file larger than that keeps its first bytes as a `partial`
  row (`validity_reason: truncated_by_limits`, `size` = the declared size,
  `carved_size` = the bytes written) instead of being dropped, whatever
  `--max-truncated-size` says: that limit is for a file truncated in the
  image itself, and with the defaults (`--max-size 64M`,
  `--max-truncated-size 16M`) it would otherwise drop every clipped video or
  archive.
- **`METADATA_TRUNCATED_BY_LIMITS` warning.** It names each clipped deleted
  file (name and MFT record or directory-entry offset), the size it declares
  and the flag to raise. At most 32 are listed per code; the `METADATA`
  summary counts every one. It is in the exit-3 set because evidence was cut.
- **`PARTIAL_AT_EXTENT_END` warning.** When a partial carve ran to the end of
  its free extent, which is how a file split into fragments ends, the report
  suggests `--recover metadata`. It is informational and does not change the exit code.
  It is not emitted with `--recover metadata`, with `--mode raw` or without a
  detected volume.
- **Cross-reference notes.** A `--recover metadata` row that extends a carved prefix at
  the same offset carries `extends_seq_N` in `metadata_notes`; the carved row
  gains `extended_by_seq_M`. Neither row is rewritten.
- **Outputs on the device being recovered are refused.** When the input is a
  device, `scan` and `image` stop before writing if the output directory, a
  report, the session, the log, the image or the map would land on the same
  disk area: the device itself, one of its partitions, or a volume built on
  it. `--allow-same-device` overrides the check.
- Fuzz targets for exFAT directory entries, HTML preview decoding, `--resume`
  session files and `--config` files; the CI fuzz job runs them with the
  existing targets.
- `lazare info` and `lazare image` accept `-q`, `-v` and `--log-file`, like
  `scan`. A log file that names the source, the image or map being written, or
  a path on the device being read (without `--allow-same-device`) is refused
  before anything is opened.
- `lazare image --resume` continues an interrupted raw or E01 copy from its
  last checkpoint, after checking the copied part against its saved hash and
  the source; the result is the same image as one uninterrupted copy.
- `lazare image` checks the MD5 and SHA-1 an E01 source stores against the
  data it reads, and `--hash-only` prints a source's SHA-256, MD5 and SHA-1
  and checks an E01's stored hashes without writing an image. Exit status 5
  says the data differs from the stored hash.
- E01 images written by `lazare image` also store SHA-1 (`digest` section).
- **Custom signatures:** `lazare scan --signatures FILE` also carves the
  file types defined in a TOML file (header bytes with `??` wildcards, an
  optional offset, an optional footer and a required size limit). These
  carves have the new type `custom`, are never called `verified`, and carry
  the definition's name in the report's `signature` field, a new last CSV
  column `signature`, and `options.custom_signatures` (file, SHA-256 and
  definitions). `lazare signatures --signatures FILE` checks a file and lists
  its definitions. An example is `docs/examples/signatures.toml`.
- **`lazare verify DIR`** re-hashes carved files against the run's
  `SHA256SUMS` and, with `--report`, the report's `files[]`, and exits 5 when
  a file is changed, missing, unreadable, listed differently by the two, or
  (with `--strict`) unlisted. `--json` prints
  one line per file and a summary.
- **`lazare completions SHELL`** prints a completion script for bash, zsh,
  fish, PowerShell or elvish, and **`lazare man`** prints the manual page or,
  with `--output DIR`, writes one page per command.
- Library: `FileType::Custom`, `ScanOptions::custom_signatures`,
  `CarvedFile::signature` and `ReportOptions::custom_signatures`.
- ext2, ext3 and ext4 volumes are read: their free space comes from the block
  bitmaps (journal replayed in memory when the volume was not cleanly
  unmounted, backup superblock when the primary is gone), and
  `--recover metadata` returns deleted files from the inode table and from
  older inode copies in the journal, with names from their directories.
- XFS volumes (version 4 and 5) are read: their free space comes from the
  free-space trees of each allocation group, the log is checked and a dirty
  one is reported, and `--recover metadata` returns deleted files from freed
  inodes that kept their extent records or block map tree, with names from
  their directories.
- **`nested_in` in the JSON report.** For a file written although it lies
  inside a larger complete one (the note `NESTED_KEPT`, or `--keep-nested`),
  the field now holds the sequence number of that file. It was always `null`.
- **`--recover orphans`** (opt-in, implies `--recover metadata`) also reads the
  records that a quick format leaves in free space: NTFS `$MFT` records, FAT
  and exFAT directories, XFS inodes. They give names, sizes, times and the
  pieces of split files. A record counts only if all its clusters are free and
  hold one whole file; the rows carry the note `orphan_record` and are never
  `verified` through the record. On test volumes with 140 files each, all 140
  come back after a quick format on NTFS and exFAT, and after NTFS was formatted
  as exFAT, 128 on XFS and 119 on FAT32; carving alone gives 98 or 99. The
  report's `options` gains
  `metadata_orphans`; `METADATA_ORPHAN_LIMIT` (exit 3) says when a limit ended
  the search. New fuzz target `orphan_records`.

#### Changed

- **HTML report.** The page opens with the Lazare banner and logo, how the run
  ended, a row of counts, a bar of the labels, the evidence, the files by type
  and by how they were found, the volumes and the warnings, and then the
  previews. It follows the light or dark setting and prints cleanly. It still
  runs no script and loads nothing; the JSON report is unchanged.
- `lazare --version` names the commit the binary was built from.

- **The default `--types` now also covers `pptx`, `mp4`, `zip` and `rar`**
  (every supported type is now the default). `--types` narrows the set
  as before; `--types zip` never carves an Office package.
- A JPEG or PNG inside a complete ZIP, PPTX, RAR or MP4 is now suppressed as
  nested by default, as it already was inside DOCX and XLSX; `--keep-nested`
  keeps it.
- `--repair` rebuilds the directory of a cut PPTX or ZIP like DOCX and XLSX.
  MP4 and RAR repair is not supported: their candidates stay `partial`.
- **Library:** `ScanOptions::default()` now leaves fragment recovery off,
  matching `lazare scan` without `--fragment-recovery`.
- Sizes such as `--max-memory` are parsed exactly; a value above
  18446744073709551615 bytes is an error instead of meaning "no limit".
- CSV report cells that start with `=`, `+`, `-`, `@`, a tab or a carriage
  return get a leading `'` so spreadsheets do not run them as formulas.
- The panic and write-failure injection hooks (`LAZARE_TEST_PANIC_AT_OFFSET`,
  `LAZARE_TEST_WRITE_FAIL_*`) are no longer in release builds; they need the
  `test-hooks` feature.
- The JSON, CSV and HTML reports follow `--sync`: they are flushed before
  their rename and the report directory after it, unless `--sync none`. **Library:** new `write_json_with_sync` and
  `write_csv_with_sync`.
- Under a tight `--max-memory`, fragment-recovery gap flags for nearby fragment heads are
  computed once and shared instead of re-read for every head.
- **Internal:** `src/scan.rs` was split into one submodule per scan stage
  (`src/scan/`). Nothing a user or a library caller sees changed: options,
  output, reports, exit codes and the `lazare::scan::` paths are the same.
- **Library:** `image::fuzz_support`, `scan::fuzz_fragment_join` and
  `scan::fuzz_png_crc_oracle` are only built with the new `fuzzing` feature
  (or in tests), so release binaries no longer contain them.
- The crates.io package holds only the sources (76 files instead of 549
  files and 28.9 MB), and `lazare-winio` is publishable.
- **Internal:** CI jobs have time limits and cancel superseded runs, actions
  are pinned by commit, the toolchain is read from `rust-toolchain.toml`
  only, fuzzing runs in its own workflow with a cached corpus, and
  Dependabot proposes weekly updates.
- `sha2` and `md-5` move to 0.11 together; the minimum supported Rust
  version rises from 1.85 to 1.88, which `sha2` 0.11.1 and later require.
- The pinned build toolchain moves from Rust 1.100.0 to 1.100.1.
- GitHub Actions, `windows-sys` 0.101 and patch releases of `anyhow`,
  `clap`, `serde` and others updated by Dependabot.
- **The `scan` options are grouped and renamed.** `lazare scan --help`
  now lists them in sections that follow a scan: Input, Volumes, Find, Keep,
  Recovery, Output, Reports, Limits, Display. The six opt-in analyses become
  values of one option, `--recover metadata,ntfs-history,fragments,images,index,free-stream`
  (comma-separated or repeated), and each tuning option carries its method's
  name. The old spellings still work for this release and print a
  `DEPRECATED_OPTION` warning naming the new one:

  | Old name | Now |
  |---|---|
  | `--metadata` | `--recover metadata` |
  | `--metadata-history X` | `--recover ntfs-history --history-sources X` |
  | `--fragment-recovery` | `--recover fragments` |
  | `--image-reassembly` | `--recover images` |
  | `--index-reassembly` | `--recover index` |
  | `--free-stream` | `--recover free-stream` |
  | `--max-gap` | `--fragment-max-gap` |
  | `--max-frag-candidates` | `--fragment-max-candidates` |
  | `--frag-time-limit MS` | `--fragment-time-limit DURATION` (`250ms`, `5s`) |
  | `--max-fragments` | `--fragment-max-pieces` |
  | `--max-regions` | `--report-max-regions` |
  | `--case-id` | `--case-number` (as in `lazare image`) |
  | `--max-decode-bytes` | `--max-validator-memory` |
  | `--include-gaps`, `--repair-rescore` | dropped: they restated the default |

- **Options that depend on each other are checked before the scan starts.** A
  `--fragment-*` or `--history-sources` option without its method, a method that
  needs the filesystem with `--no-fs`, or one that works on free space with
  `--mode allocated` is now a usage error (exit 2) with one line naming both
  options. Before, they exited 1, a `--fragment-*` option given at its
  default value passed without the method, and `--index-reassembly` with
  `--no-fs` was not checked.
- **`--time-budget` takes a unit** (`90s`, `15m`, `2h`; a bare number is still
  seconds), like `--fragment-time-limit`.
- **Shared options read the same everywhere.** `info`, `scan` and `image` take
  the same input options (`--input-format`, `--allow-external-extents`,
  `--vhd-sector-bitmap`, `--max-stdin-bytes`, `--spool-dir`) with the same help,
  `--no-banner` is a global option like `--color`, `info --partition` accepts
  `all`, `largest` or a number as `scan` does, and `--no-color` is hidden from
  the help (it still works; `--color never` is the documented form). Help text no
  longer cites internal review or decision ids.
- The report's `options` object and the JSON schema are unchanged.

- **`METADATA_MEMORY_LIMIT` now means one entry was shortened by
  `--max-memory`.** It no longer stops the pass: the cumulative byte total
  that did so measured nothing, because each entry is freed before the next
  is read.
- **`TRUNCATED_TOO_LARGE` from the metadata pass names the deleted file.** It
  is raised only for a deleted file that is truncated in the image, never for
  one that the limits above clipped. The file is no longer also counted in
  `METADATA_PARSE_FAILED`.
- **`join.method` is no longer a single value in `docs/report.schema.json`.**
  It was the constant `png_chunk_crc`; it is now one of `png_chunk_crc`,
  `sqlite_page_walk` and `mp4_nal_walk`. A report with a SQLite or MP4 stitch
  does not validate against the earlier schema, so a consumer that checks
  reports with that schema needs the new one.
- **FAT32 and exFAT entries larger than `--max-size`** were skipped unread and
  without a warning (exit 0). They are now read up to the bound and reported
  as clipped, so with the default limits such a file costs a read of up to
  64 MiB and the run exits 3.
- **Deleted files that start alike are not duplicates when clipped.** A
  clipped entry is identified by its prefix hash and declared size, so a long
  file no longer disappears behind a short one with the same first bytes.
- **`--verified-only` also withholds fragment-recovery stitches** that are not `verified`
  (every MP4 stitch and every `suspect` one) and counts them in
  `skipped_verified_only`.
- **Library API:** `FileType::supports_fragment_join` is true for every type.
- **Library API:** `lazare::fs::MetadataLimits` loses `max_bytes`, `max_size`,
  `max_data_bytes`, `max_total_bytes` and `max_memory` and gains
  `max_entry_bytes`.
- **A file built from joined fragments has `source: "joined"`** in the JSON
  report instead of the internal name `bgc`. The schema now lists the four
  values (`carve`, `joined`, `metadata`, `free-stream`) and says what each
  means.
- The technical report no longer refers to internal record numbers.
- **Summaries of opt-in methods are notes, not warnings.** `FREE_STREAM`,
  `INDEX_REASSEMBLY`, `METADATA` and `METADATA_HISTORY` are printed as
  `note[CODE]`, shown without the warning border in the HTML report, and carry
  `"severity": "info"` in `warnings[]`. They never changed the exit code and
  still do not.
- LIMITATIONS.md states which E01 checks were run with libewf: `ewfacquire`
  single and multi-segment sets read back with the source SHA-256, and
  `ewfverify` accepts the E01 that `lazare image` writes. EnCase and FTK
  Imager are still untested.
- A scan of an image that holds no filesystem and no partition table now exits
  0 with the note `NO_FILESYSTEM_FOUND` instead of exit 3 with
  `FS_DETECTION_FAILED`; the whole image is scanned either way. A damaged
  supported volume, or a recognised filesystem Lazare does not parse
  (ext2/3/4, XFS, Btrfs, HFS+, APFS, ReFS, ISO 9660, LUKS, BitLocker), still
  warns `FS_DETECTION_FAILED` with exit 3, and the message names what was
  found.
- `cargo-deny` now fails on an unmaintained advisory against any dependency,
  direct or transitive (it only reported them before). No current dependency
  has one. DEPENDENCIES.md notes that `jpeg-decoder` is in maintenance mode
  upstream and how it is contained.
- `scripts/fuzz.sh` fuzzes every target in `fuzz/Cargo.toml` (`--list` prints
  them).
- The `#[ignore]`d tests (the slow PDF and PNG sweeps and the exFAT fixture
  export, checked with `fsck.exfat`) run in a nightly workflow; the tests that
  need `mkntfs` run in every Linux CI test job.
- The `ntfs_mft` fuzz target places its input where the boot sector puts `$MFT`, so it now exercises the `$MFT` record and attribute parser.
- The custom-signature footer search reads each stretch of the image about once: a run of headers whose footer never comes no longer costs one read per header.
- The release gate in CI builds the FAT32 and NTFS benchmark images and runs
  the golden check and every review scenario that uses them, and installs
  `qemu-img` for the VMDK scenario; only the scenarios that need the
  non-public DeletedImage may still be skipped.
- `bench/make_images.py` writes the FAT32 images without mounting them
  (mtools), so they need no root; the NTFS images still need root for a loop
  device and an ntfs-3g mount.
- The window banner's filesystem row reads `FAT/exFAT · NTFS · ext · XFS`,
  and the README banner lists ext2/3/4 and XFS.
- `lazare --help` says that disk images (raw, E01, VHD, VMDK) and devices are
  read and names `--signatures`; the `--types` help says `[default: every type]`.
- **`--fragment-time-limit` is 5 minutes by default, not 5 seconds.** Fragment
  recovery now ends at `--fragment-max-candidates`, so it finds the same files
  on a slow and on a fast machine. On some images `--recover fragments` and
  `--recover images` therefore take longer than before; give
  `--fragment-time-limit 5s` for the old limit.
- **`--fragment-time-limit` is also the limit of `--recover index`**, counted
  from the start of that method. It had a fixed limit of two minutes, which a
  volume of 512 MB with 80 heads could reach, so that the files found depended on
  the load of the machine. The option is accepted with `--recover index` alone.
- **Complete files are written before truncated ones.** Near `--max-output`,
  or when a run is stopped while it writes, truncated files are now the ones
  left out. The `OUTPUT_LIMIT` warning says how many of the missing files are
  complete. File names and the order in the reports stay the same; a file that
  is left out keeps its number, so the numbers can have gaps.
- **Joined files that replace no carved file are numbered last.** With
  `--recover fragments`, `images` or `index`, a joined file takes the number
  of the carved file that it replaces. One that replaces none is now numbered
  after the carved files instead of among them, because those have their
  names by then.
- **Disk images in a format Lazare does not read are refused.** VHDX, QCOW,
  QCOW2 and VDI images, and a VHD whose footer is damaged or cut off, were
  read as raw data without a warning, which gave partial results at offsets
  that are not the disk's. `scan`, `info` and `image` now stop with exit code
  1 and name the format. The same holds for a container (E01, VHD, VMDK, …)
  piped to standard input. `--input-format raw`, or `--input-format stdin`,
  still reads the bytes as they are.
- **Small complete files are written.** A file under 256 bytes was dropped
  even when it was whole, which cost most of the small PNG icons on a disk.
  Without `--min-size`, the 256 bytes now apply to truncated files only, for
  carving, custom signatures and `--recover metadata` alike. `--min-size 256`
  gives the old result. `options.min_complete_size` in the JSON report shows
  which rule was used.
- **A deleted file whose space was used again is no error.** `--recover
  metadata` ended with exit code 3 and `METADATA_PARSE_FAILED` as soon as one
  deleted entry had no usable content left, which is the case on every used
  disk. The `METADATA` note now counts these entries by reason, and the exit
  code stays 0. `METADATA_PARSE_FAILED` is left for a volume whose entries
  cannot be read; the message names the volume and the reason.
- **Fewer PDFs are `verified`.** Lazare does not check the hint tables of a
  linearized ("fast web view") PDF, so such a file is now `structural`, with
  the reason `not_checked:linearization`. The same holds for a PDF whose
  `startxref` points at white space before the cross-reference table
  (`not_checked:startxref_target`). The bytes written are the same, but
  `--verified-only` leaves these files out.
- **Release binaries are compiled without a cache**, so the run that the build
  provenance attestation names has compiled everything in them.
- `mimalloc`, the allocator of the static Linux builds, moves from 0.1.52 to
  3.7.3. Peak memory and the files written stay as they were. The new version
  would reserve twice the address space for a long file; a build setting turns
  that off.
- `libc`, `rustix`, `toml_edit` and the action that installs tools in CI are
  updated.
- **The search for deleted files has larger limits.** One stage of it reads up
  to 4 GiB of metadata, was 256 MiB or 64 MiB, and holds up to 131,072 deleted
  files of a volume under the default `--max-memory`, was 4,096.

#### Deprecated

- `--max-candidates 0` and `--max-validator-memory 0`, which mean the default
  limit rather than unlimited, now print a `DEPRECATED_OPTION` warning; leave
  the option out instead.

#### Fixed

- **PDF fragment joins.** A join is written only when the revision it selects
  reads its tail, and a Flate stream that crosses the junction inflates to its
  checksum; a stream of another filter leaves it `structural`. A second stitch
  that also passes makes the result `suspect` (`pdf_join_ambiguous`,
  `join.method: pdf_xref_walk`). An updated PDF ends at its last revision that
  passes, and the check `later_revision` names a later one that does not. A PDF
  carved whole that passes the full check is no longer replaced by a join from
  its head; such a join is written beside it as `suspect`. With
  `--validate decode` a PDF that failed its full check is probed for a tail.
- **FAT32 entries deleted by Windows.** The cleared upper half of the first
  cluster number is searched for, and a found file carries the note
  `fat32_cluster_high_word_lost`; entries without one are counted as having no
  known first cluster. A name whose extension names another type than the
  content makes the row `suspect` (`name_extension_differs`).
- **Small NTFS files in old records.** A file kept inside its MFT record is
  read by `--recover orphans` and gives its name to the carved copy.
- The note of a truncated ZIP counts the entries found and says that their
  content was not checked, instead of calling them complete.

- A VHD block allocation table, a VMDK embedded descriptor and VMDK grain
  directories are charged to `--max-memory` before they are read; crafted
  headers could make `info` or `scan` abort on a gigabyte allocation.
- Fragment-recovery gap flags are reserved against the memory budget before they are
  allocated, and cache hits no longer copy them.
- A VMDK grain table loaded by two threads at once is counted once in the
  table cache.
- Metadata-only results and the CSV report are written through a private
  temporary file and a rename, so a symlink at the target is not followed;
  reports are no longer deleted before the rename that replaces them.
- CI installs the pinned 1.100.0 toolchain, and stale "0.0.2" strings and the
  report schema `$id` were corrected.
- CSV report cells whose first non-blank character is `=`, `+`, `-` or `@`
  are neutralised too.
- The published JSON Schema (`docs/report.schema.json`) now describes
  `warnings[].count` and `stats.cleanup_failed`, which reports already
  wrote, so a report with collapsed warnings or a failed cleanup validates.
- `lazare scan --help` lists DOCX, XLSX, PPTX and ZIP under `--repair`, and
  the user guide, README and reference pages were brought up to date with
  the code.
- **`--recover metadata` skipped deleted ZIP, DOCX, XLSX and PPTX files** on
  NTFS, FAT and exFAT: a deleted record or directory entry was kept only when
  its first bytes named one type, and those four share the ZIP header. Any
  supported header now keeps it; the type is still decided from the content.
  On the evaluation image 16 of 16 deleted files come back instead of 4.

- **A deleted NTFS file above 64 MiB was dropped whatever `--max-size` said.**
  A hard-coded 64 MiB limit on one data attribute made the whole entry
  unsupported, and the only trace was "1 deleted metadata candidate(s) could
  not be parsed". A fragmented 478 MiB MP4 could not be recovered with
  `--recover metadata` for that reason.
- **MP4: "tracks index samples but the file has no mdat box"** was reported
  for a buffer cut inside `mdat` or `moof`, where the box exists but runs past
  the end. The note is no longer wrong; a file without `moov` whose `mdat` is
  cut is still rejected.
- **Warnings, verbose lines and report notes no longer show internal record
  numbers.** They name the method instead: "fragment recovery", "image
  reassembly" and "index-guided reassembly". Warning codes such as
  `FRAGMENT_TIME_LIMIT` are unchanged.
- The `WORK_LIMIT` warning no longer has a run of spaces in the middle of its
  message.
- **`--recover free-stream` follows the run's limits and write path.** Files
  it adds are now listed in `SHA256SUMS` with `--manifest`; it writes no more
  than what is left of `--max-output` (an `OUTPUT_LIMIT` warning and exit 3
  when results were left out); its scratch files stay in a hidden directory
  inside `-o` instead of the system temporary directory; accepted files are
  moved into place with the atomic, symlink-safe rename used by the normal
  pass instead of being copied; and it no longer reports `fragments`, `images`
  or `index` as skipped when those methods ran in the normal pass.
- **A preview that crashes its decoder no longer stops the HTML report.** The
  file is listed without a preview, as when a preview bound is reached.
- `--recover free-stream` no longer adds the free-space stream to
  `bytes_scanned`; the field again counts image bytes once and matches the
  scanned regions.
- Giving a directory as the image now fails with "'PATH' is a directory; give
  a disk image file or a device" instead of a bare "Is a directory (os error
  21)".
- `--max-memory` now covers the memory a scan keeps outside its working
  buffers: the container index and read buffers, volume maps, the candidate
  list and carve results, crop repairs, NTFS history readers, image and
  index-guided reassembly state, the PNG heads fragment recovery rereads,
  `--resume` session files, and the `lazare image` copy buffer. A value
  too small for what the image needs stops with a message that names each
  part.
- Ctrl-C and the time limit now stop a run that is waiting for memory, saving
  or loading a session; a session stopped while it was written is not saved.
- A slow terminal or log no longer holds up a scan: display lines are dropped
  and counted instead, and reports and recovered files are not affected.
- A failed allocation while joining fragment heads ends the scan instead of
  skipping the candidate.
- A volume whose boot sector claims more sectors than its partition is now
  bounded by the partition, and overlapping volumes never treat each other's
  files as free space.
- A PDF object without `endobj` no longer borrows the next object's
  dictionary, so a dangling catalog is not called verified.
- A wiped FAT32 table is refused and the next FAT copy is used.
- Free-space run lists are capped, so a crafted volume cannot exhaust memory.
- Fragment recovery: PNG join evidence describes the bytes written,
  `--verified-only` keeps a verified carve over an unverified stitch, and
  declared-length joins still run after a footer scan fails.
- Image reassembly finds a JPEG frame behind more than 64 KiB of metadata,
  no longer deadlocks under a small `--max-memory`, and stops at once on
  Ctrl-C or its time limit.
- SQLite reassembly is linear and honours its deadline.
- An unreadable VMDK grain table is a read error, not zeros; a grain read
  stops at the extent's end; fixed-VHD reads never return the footer.
- E01 section descriptors and tables are checked against their Adler-32.
- Split sets and VMDK descriptors open from a bare file name; a split set
  opened from a later segment warns that the first segments are missing, and
  directories named like segments are skipped.
- JPEG repair no longer rejects a flat picture with one hard edge; small
  interlaced PNGs no longer need more bytes than they hold; a PNG palette
  after image data and an invalid JPEG approximation value are rejected.
- A failed allocation ends the scan instead of skipping the file silently,
  and runs that leave image reassembly or the footer scan unfinished exit 3.
- A panic in deleted-file metadata analysis is contained and reported.
- The report lists unreadable regions found while writing outputs, the
  schema-1 report no longer has `confidence`, and a partial report names the
  scan mode that `auto` chose.
- NTFS: every reused cluster of a run is counted, records left at the
  deleted-entry limit are reported, `$Bitmap` and `$MFT` are read from their
  first extent, and shadow-copy stores outside the volume are ignored.
- PDF xref parsing is metered and shares one entry budget, and `obj` after
  any whitespace is counted.
- Ctrl-C and `--time-budget` are honoured in the footer scan, PNG probes and
  `--hash-image`; the third Ctrl-C and the terminal UI exit even when stderr
  is stalled; an unpublished temporary file is removed.
- Session limits are checked before any bytes are read, and a full session
  counts as limited.
- PDF keywords and keys inside strings, comments and hex strings no longer
  count, so `/Root` inside a string cannot make a file look verified; xref
  and object streams with a PNG predictor or a one-element filter array are
  read correctly.
- RAR4 comment and auxiliary headers are checked against their CRC.
- E01: a segment that mixes stored and empty checksums is refused, damaged
  `volume`, `disk` and `error2` sections are refused, and one chunk is
  decoded once when several threads ask for it.
- Format detection follows `--on-read-error`; a VMDK with only ZERO extents
  opens; a split set with two segments of one number picks the one that
  matches the set's name.
- FAT32 directory walks are bounded; NTFS `$LogFile`, shadow-copy and
  attribute-list parsing is bounded, and resident history pieces are told
  apart by their bytes.
- Each `--recover` post-pass gets only what is left of `--time-budget`, and
  a post-pass that has no volume to work on is refused before anything is
  written.
- SQLite reassembly is safe against an oversized schema record and its page
  cache is bounded; ZIP central directories count against `--max-memory`.
- A PNG join is only made from bytes inside the searched region; JPEG repair
  no longer needs eight bytes of memory per input byte.
- Skipped fragment or index recovery now exits 3, an image reassembly
  time-out marks the run as not reproducible, and failed joins and
  reassemblies are reported.
- The second Ctrl-C's notice can no longer block the signal handler, and an
  output's temporary file is removed on every early exit.
- A configuration safety switch set to `false` is no longer reported as
  turned on.
- PDF `startxref` targets and xref window scans are bounded and charged to
  `--max-work-per-candidate`, and a predictor row is bounded by
  `--max-validator-memory`.
- MP4: a walk that hits its box limit is not complete, unknown boxes are
  stepped over, and tracks past the track limit are reported.
- PNG: the palette is checked, chunks up to the specification's limit are
  read, CRC failures kept as checks are bounded, and image data must be one
  run of IDAT chunks; a second IHDR is refused. JPEG: a second frame is
  refused unless the file is hierarchical.
- The JPEG, PNG and SQLite analyzers and checks, and index-guided
  reassembly, are charged to `--max-work-per-candidate`.
- `--resume` filters the session's candidates while it reads them; the E01
  reader's record of unreadable chunks is bounded; ZIP, MP4 and SQLite
  reassembly hold less memory, check their deadline and cannot overflow.
- NTFS reads are checked against their runlist before memory is taken and
  data runs must be contiguous; `$LogFile` history is linear; a damaged
  primary GPT falls back to the backup; a VMDK NOACCESS extent is refused;
  at most 128 partitions are probed.
- The metadata pass stops at Ctrl-C and its deadline; the fragment footer
  scan reads only the heads' windows, finds footers across chunk edges and
  checks the deadline; an image head is read only within its extent.
- A command-line argument that is not UTF-8 no longer panics; a report named
  as the image's next segment is refused; output paths are compared through
  missing directories; `--no-fs` with a filesystem mode is a usage error.
- `info` escapes control characters and reports volumes that failed to
  parse; `--json` prints the partial report's lines on an abort; a log held
  before the image was checked is released once and says what it dropped.
- `perf_gate.py`, `check-msrv.sh` and `fetch_cfreds.sh` fail when something
  they need is missing.
- ext4: a superblock declaring a huge number of groups or inodes no longer makes Lazare allocate or scan far beyond what the image holds.
- ext4: group descriptors that point outside their group, at another group's metadata, or at the superblock or descriptor blocks are refused, and a block bitmap that does not mark its own group's metadata in use is not trusted.
- ext4: free space on a truncated volume counts only the clusters inside the image, and groups past its end are reported.
- ext4: deleted-file recovery charges every metadata read to the work budget and stops on it, and counts the candidates it did not reach.
- ext4: names are gathered on ext2 volumes whose directory entries carry no file type.
- ext4: a journal replay that stopped early, or skipped block copies with a bad checksum, is reported as partial.
- ext4: an old extent-tree node with no journal copy is read from disk instead of being dropped.
- XFS: the log check finds the head the way the kernel does, so a wrapped or partly written log is no longer reported as cleanly unmounted when it is not.
- XFS: volumes using the metadata directory tree or zoned realtime devices are refused instead of being read with the wrong layout.
- XFS: deleted names are matched by the whole inode number, so a file no longer takes another file's name when inode numbers share their low 32 bits.
- XFS: the deleted-inode scan stops at its budget and reports every inode and group it did not read; a directory can no longer hold more names than the candidate cap.
- XFS: an image that declares many more allocation groups than it holds is read quickly, and free space on a truncated volume matches the extents reported.
- XFS: files recovered on a volume with a realtime section are marked unsupported.
- NTFS: one deleted file with a malformed data run no longer makes
  `--recover metadata` drop every file already found on the volume.
- NTFS `$LogFile` history stays within its work budget: log pages are fixed
  up in place and the list of log records already seen is bounded.
- NTFS and exFAT: an allocation map that marks the volume's own metadata as
  free (for example a zeroed `$Bitmap`) is no longer trusted: the volume is
  kept with no cluster counted as free and a `VOLUME_ALLOCATION_UNKNOWN`
  warning, and `--recover metadata` reports each deleted file's allocation
  state as unknown.
- FAT32: a boot sector whose root directory cluster is outside the data area
  is refused instead of giving an empty metadata pass.
- NTFS: an attribute too short for its non-resident header is refused
  instead of borrowing the next attribute's bytes as its sizes.
- FAT: a deleted file's long name that starts at the end of one directory
  cluster keeps its whole name.
- `--time-budget` is checked inside long NTFS record and attribute-list
  walks, the `$LogFile` walk and long FAT and exFAT directories, not only
  between them.
- A valid file under the default `--max-size` is no longer refused for work:
  the default `--max-work-per-candidate` is eight times `--max-size`, at
  least 256 MiB.
- Custom signatures: overlapping header matches are all tried, `--align`
  applies, a `--max-size` shorter than the header carves nothing, Ctrl-C and
  `--time-budget` stop footer searches and hashing, a space inside a hex pair
  is an error, a required footer that cannot fit is refused, and a repeated
  header without its footer no longer makes the pass slow.
- Custom-signature carves and the files kept by fragment recovery and
  index-guided reassembly count against `--max-memory`; the custom pass stops
  with a warning when it is full.
- `lazare signatures` shows each definition's description.
- A custom carve lowered to `suspect` by an unreadable region gives that
  reason in `validity_reason`.
- Fragment recovery: memory held by its gap cache is no longer counted as
  free before the cache is gone; a growing head reads only its new bytes;
  PNG chunk-CRC probes read only heads the pass can try, reuse one buffer
  counted against `--max-memory`, and stop at `--fragment-time-limit`.
- Index-guided reassembly no longer waits indefinitely for memory when
  `--max-memory` is too small for a file; the file is reported as not placed.
- A memory allocation that fails during fragment recovery after the memory
  was granted now ends the scan with an error instead of silently skipping
  the recovery.
- `lazare verify` no longer holds a whole manifest and report in memory: lines are checked and printed as they are read, and what a run keeps is bounded.
- `lazare verify` reports a manifest of only malformed lines, or an overlong line, as `ERROR` lines (exit 5) instead of aborting, and refuses a report with no files (exit 1) instead of passing.
- `lazare verify` reads `sha256sum` manifests for names with a backslash or a line break, keeps names that are not UTF-8 exactly, and matches `./name` with `name` under `--strict`.
- `lazare verify` opens each listed file beneath the directory without following a link swapped in after a check, and an unreadable subdirectory under `--strict` is one `ERROR` line instead of ending the run.
- A log file created when a run ends early is now owner-only like any other log, and a symbolic link at the `--log-file` path is refused instead of followed.
- `lazare man --output DIR` writes pages readable by everyone (0644) again.
- A FIFO or device given as a session or config file is refused instead of blocking or streaming, and a session is never read past the `--max-memory` limit.
- `lazare image --resume`: a damaged state file (too large, a link, a bad time or unreadable ranges outside the source) is refused instead of read whole or panicking; a corrupt elapsed time no longer panics.
- `lazare image` refuses a source that is its own unfinished copy or resume state, instead of deleting it.
- `lazare image` and `lazare info` refuse an image, map or log named as the next segment of a split or E01 source.
- `lazare image --resume` refuses a different file with the same size and time as the source (Unix).
- Resuming an image whose first run had many unreadable ranges no longer takes very long to check the source.
- `lazare image --resume` accepts an E01 copy that was killed just after a group of chunks was finished, and refuses a damaged state instead of crashing.
- E01 compression no longer holds a second copy of a whole read in memory.
- The E01 `error2` list no longer writes a wrong entry for an unreadable range past 2 TiB.
- Publishing an image on a file system without hard links can no longer replace an output created during the copy.
- A VMDK descriptor file longer than 64 KiB is read whole (up to 1 MiB) instead of silently losing its later extents; a longer one is refused.
- A finding line no longer runs past the terminal width for a long type name or a large offset.
- The HTML report shows the examiner when no case number is given.
- The HTML report bounds the total bytes read for camera details, and a scan bounds how many unreadable ranges it lists.
- `lazare image --hash-only` with an E01 option no longer suggests adding a flag that cannot be used with it.
- The usage table now describes `--partition` and `--types`.
- SECURITY.md lists the ext4 and XFS readers and the current fuzz targets;
  README lists XFS among the inputs; the FAQ describes PNG chain recovery;
  the developer guide counts three `unsafe` blocks in the Windows I/O crate.
- The JSON report schema lists `custom` among the internal-error types.
- The release gate no longer ends green when a step it skipped was not
  allowed to skip; it names every skipped step, and CI allows only the steps
  a hosted runner cannot run. The bench-image builder rebuilds an image whose
  manifest is present but whose image is missing.
- The golden, Part O, perf, status, X26 and review-scenario checks fail
  instead of passing when their binary, images, measurements or lists are
  missing; the A/B benchmark harnesses no longer hang on a verbose child or
  count a crash as a match.
- The Windows smoke steps fail when `lazare` exits non-zero; the MSRV and
  release checks print their message instead of stopping silently.
- an ext3/ext4 journal crafted with very many revoke records no longer makes the journal replay hold them all in memory; the replay keeps what it holds within a fixed budget and within `--max-memory`, and a replay that would pass it is reported as partial.
- the ext2/ext3/ext4 deleted-file pass stops reading directory entries' inodes at its work budget, `--time-budget` and Ctrl-C, reads an inode named many times in one directory only once, and charges the check of whether a journal candidate is still a live file to the same budget.
- the ext2/ext3/ext4 inode-table scan reads each table block once for all the inodes it holds, so its byte budget bounds what it reads (it used to read a whole block per inode).
- the XFS deleted-file pass stops walking a group's inode tree once it has listed as many free inodes as the candidate limit allows or has spent its work budget, instead of reading the rest of the group's tree.
- when the XFS inode scan stops early, the count of inodes left unscanned comes from the free-inode counts of the allocation groups and the superblock, instead of counting every remaining block as inode space.
- on ext4 volumes with `flex_bg`, a block bitmap is no longer trusted when it leaves unmarked the part of another group's bitmap or inode table that runs into its group, so those blocks are not reported as free space.
- NTFS and exFAT: a volume whose allocation map cannot be used (too short, or marking the volume's own metadata as free, as a zeroed `$Bitmap` does) is no longer dropped from detection. It is kept with no cluster counted as free; `info` and `scan` warn with `VOLUME_ALLOCATION_UNKNOWN` and exit 3; `--mode auto` scans the whole volume, live files included, `--mode unallocated` scans none of it, `--mode allocated` all of it, and `--recover metadata` still recovers its deleted files with their allocation state unknown.
- NTFS `$LogFile` history: a log page that repeats records already read no longer ends the walk early once the list of records seen is full.
- FAT: the long-name slots of a deleted file whose short entry is gone are no longer joined onto the next deleted file's name.
- FAT32: on a truncated image whose root directory lies past the end of the image, the volume is reported as such instead of as a FAT whose root cluster is marked free.
- NTFS shadow copies: the snapshot scan no longer reads each snapshot's `$Bitmap`, and with `--on-read-error abort` an unreadable one no longer drops the snapshot.
- `--recover metadata` checks whether a deleted file's clusters were reused much faster on NTFS and exFAT volumes with small clusters.
- NTFS `--recover metadata`: heavily fragmented deleted files can no longer make the pass hold far more memory than `--max-memory`; once the pieces kept reach the pass's work budget, the file that reaches it is kept in part and marked truncated, and the records after it are reported as unscanned.
- NTFS `--recover metadata`: `--time-budget` and Ctrl-C now stop a long read of `$Bitmap`, `$LogFile` or the USN journal within a few megabytes, and a shadow-copy scan after any record; a history source cut short this way is reported as limited, not as unreadable.
- `--fragment-time-limit`, Ctrl-C and `--time-budget` now end fragment-join enumeration and index-guided reassembly (the foreign-cluster count, the MP4 index search and the SQLite page placement) promptly instead of at the end of a long inner loop.
- A PNG split inside a chunk's four CRC bytes can now be joined by the chunk-CRC oracle.
- Two PNG chunk-CRC joins that give the same bytes are reported as one `verified` file instead of a `suspect` file with two identical alternatives.
- The PNG chunk-CRC check of heads that look complete no longer reads every PNG candidate: it skips heads that are joined anyway and stops at `--fragment-max-candidates` checks, reporting `FRAGMENT_CANDIDATE_LIMIT` when it does.
- `--max-memory` now also counts the checks and notes added to files that overlap unreadable regions, a custom-signature carve's name and extension, and the full allocation of the kept-file list.
- A sweep of the SQLite reassembly cut short by its time limit is reported as out of time, not as too many matches.
- An E01 segment whose chunk table lists many entries at one stored offset no longer makes reading it take time that grows with the square of the segment size: one compressed chunk reads at most what a real encoder needs for it.
- `lazare image --resume` refuses a damaged or crafted resume state cleanly instead of stopping with an internal error, and reads a state only if it fits `--max-memory` (and 256 MiB at most).
- Publishing a finished image on a file system that does not support exclusive renames (`EOPNOTSUPP`) no longer fails; the checked fallback is used.
- A `--log-file` named as the next segment of a split or E01 image is never created, even when another output path is refused first.
- `lazare verify --report` refuses a report holding a string longer than 1 MiB while reading it, instead of holding it whole first.
- The HTML review page's preview and camera-detail reads are held to `--max-memory`.
- A FIFO named as the image or as `--log-file` is refused at once instead of blocking the run (and Ctrl-C) forever; disk devices and `/dev/null` still work.
- A `--log-file` that can no longer be written during a run (for example on a full disk) is reported once on the terminal and the run exits with status 1, instead of exiting 0 with a log that stops short.
- A report, log or session path inside the output directory that has the name of a carved file (or `OUT/SHA256SUMS` with `--manifest`) is refused before the scan, instead of replacing that file after it.
- `--no-fs` with `--offset` or `--partition` is a usage error (exit 2) instead of silently scanning the whole image.
- `--threads` accepts at most 1024; a larger value is a usage error instead of an attempt to start that many threads.
- The `--signatures` file is opened first and checked through the opened file, like the other input files.
- Bidirectional and line-separator characters in names (U+202E and the like) are shown as `\u{NNNN}` on the terminal and in `--log-file`, as the HTML page already replaced them, so a name cannot be shown reordered.
- The performance gates refuse a thresholds file with a missing or mistyped
  limit (exit 2) instead of skipping that check or stopping with a traceback,
  and the Part O self-check fails when a read count it should have taken is
  missing; a measured peak of 0 MiB is no longer reported as unmeasured.
- The gate helpers that time a scan kill it at a deadline, so a hanging scan
  fails the gate instead of hanging it.
- The review scenario for crafted VMDK grain tables now reaches the grain
  tables (its fixture was refused before they were read), and the timing scenario for
  long header runs checks the median of its timed pairs.
- `bench/make_corpus.py` stops when `exiftool` or ImageMagick's `convert` is
  missing or fails, instead of writing samples named for a property they lack;
  `--allow-missing-tools` writes them with descriptions that say so, and the
  corpus manifest records the tools found and each edge case's checked
  property.
- The document check no longer fails on an untracked Markdown file at the
  root of a git checkout.
- The generated option table in `docs/USAGE.md` shows the computed defaults of
  `--max-work-per-candidate` and `--spool-dir` instead of `off`.
- ext4: a damaged extent tree whose entries overlap or go backwards no
  longer makes the overwrite check of a deleted file repeat work without
  limit; the overlapping entries are dropped, the map is reported
  incomplete, and the check stops at the time budget or Ctrl-C (leaving the
  overwrite state unknown).
- ext4: a deleted file whose block map could only be partly read now ends
  where its map does, instead of being padded with zeros to its declared
  size.
- ext4: a journal replay that stops at a log block the journal file's own
  map does not reach, or that cannot be read, is now reported as only partly
  replayed instead of complete.
- XFS: free inodes of an allocation group whose inode tree or inode header
  cannot be read are now counted as not scanned in the metadata statistics.
- FAT12, FAT16 and FAT32: every copy of the allocation table is now read and
  compared. A damaged first copy that still looked valid used to make live
  files count as free space (and be carved as deleted with `--mode
  unallocated`); when the copies disagree the volume is now kept with its
  allocation unknown (`VOLUME_ALLOCATION_UNKNOWN`, exit 3, as for an
  unusable NTFS or exFAT map), and the deleted files found in it carry an
  unknown allocation state. A FAT12/16 volume whose first copy is no FAT now
  falls back to the second, as FAT32 did. With FAT32 mirroring turned off,
  the active copy is read.
- exFAT: a volume whose allocation bitmap is too short for its clusters is
  kept with its allocation unknown, as documented, instead of being dropped.
- exFAT: the allocation bitmap and the directories are bounded by
  `--max-memory` as a whole, not only one read at a time; a deleted-file
  walk cuts a directory at that limit instead of failing.
- NTFS deleted-file recovery: resident file data, and the pieces a
  shadow-copy file is split into once mapped onto the volume, now count
  against the limit on the pieces one scan keeps; a shadow-copy file cut
  there is marked as truncated.
- `regions[]`: where volumes overlap, a free row of one volume no longer
  covers another volume's allocated bytes (reported as scanned although they
  were not read).
- `--recover index`: a SQLite page whose cells overlap is no longer taken
  for a b-tree page, and the index records kept to place index pages are
  capped (16 MiB, or a sixteenth of `--max-memory`); past the cap the
  database is `suspect`.
- `--recover index`: Ctrl-C and `--time-budget` now end planning and placing
  within one step of a head (the SQLite placement, the MP4 index search, the
  ZIP directory search and matching), and the `INDEX_REASSEMBLY` note names
  a stop, a time-out, an unreadable sweep and too many matches apart.
- `--recover index`: when the search for ZIP central directories runs out of
  time, the ZIP heads that use what it found mark the run
  `nondeterministic_stop: true`.
- `--recover fragments`: a `--fragment-time-limit` reached while the joins
  of a head are listed, or at the last JPEG head, now emits
  `FRAGMENT_TIME_LIMIT` and sets `nondeterministic_stop`.
- `--recover images` now shares `--fragment-time-limit` with fragment
  recovery instead of starting the limit again, and reaching it there emits
  `FRAGMENT_TIME_LIMIT` too.
- A scan whose kept results filled `--max-memory` no longer ends without a
  report: the kept results always leave room for the write buffer, and a
  write buffer that still cannot be reserved is reported as
  `OUTPUT_WRITE_FAILED` with the report written.
- A cropped PNG or JPEG repair is rebuilt at write time with the same
  validator limit it was made with, so it is no longer dropped as
  `SOURCE_CHANGED` when memory is tight.
- `--max-work-per-candidate` now also bounds the analysis and decode check
  of each deleted file examined by `--recover metadata`; a file that reaches
  it is skipped with a `WORK_LIMIT` warning (exit 3).
- A repaired file that overlaps an unreadable region is now labelled
  `suspect` with `validity_reason: failed_check:overlaps_unreadable_region`,
  not `repaired`.
- The results table and the closing summary no longer overflow (and abort
  before the reports are written) when deleted-file rows declare huge sizes.
- A `--time-budget` stop during `--recover metadata` now sets
  `nondeterministic_stop: true`.
- The `CANDIDATE_LIMIT` message of the carve stage now counts carved files,
  says that the files carved in the last batch were discarded, and the
  rejections of that batch are still counted.
- The HTML review page's total preview read is now no more than
  `--max-memory`, like its other bounds.
- PDF decode validation honours free cross-reference entries: an object
  freed by a newer revision is no longer taken from an older one, and a
  `/Root` reference must name the generation the cross-reference holds.
- Hybrid-reference PDFs are read with their classic trailer, so a valid
  hybrid file whose cross-reference stream does not repeat `/Root` is no
  longer suspect, and its `/Encrypt` entry is always seen.
- PDF validation no longer reads an indirect reference such as `/Length 12 0
  R` as the integer 12; such values are reported as unsupported.
- A PDF cut inside a stream keeps its end at the last verifiable stream byte
  instead of moving past it to a later `obj` in the padding.
- RAR 5 headers with a variable-length integer that overflows 64 bits are
  treated as malformed instead of being truncated.
- A RAR 2.x archive whose next block header is damaged or cut short is
  reported as incomplete instead of complete.
- A SQLite stitch whose junction falls inside a page is accepted only when
  the next page is also one the page walk parses.
- PNG decode validation lists at most 16 bad-CRC chunks and counts the rest,
  as the structural check does.
- `--json` output (`info`, `image`, `image --hash-only`, `scan`, `verify`)
  stays valid JSON when a path or name holds a control character or one that
  reorders text: such characters are written as JSON `\uNNNN` escapes
  instead of the terminal's `\xNN`/`\u{NNNN}` forms.
- `lazare image --resume` refuses a resume state whose unreadable ranges
  cover bytes the partial copy holds, or start past the checkpoint, instead
  of skipping those bytes in the source comparison and marking them
  unreadable in the map.
- E01 `volume`/`data` sections are read from their declared payload: a short
  section is refused instead of being read into the next section, and the
  94-byte SMART layout's 32-bit sector count is read correctly.
- An E01 that stores two different MD5 (or SHA-1) values no longer reports
  one of them as matching when a later section repeats it.
- `lazare image --map` fails before the copy when the map's directory is a
  file or does not exist, instead of after the whole image was copied.
- **ZIP archives of many streamed entries are carved.** An intact
  archive whose entries store their sizes after the data (common for JAR
  files and for archives written to a pipe) used up `--max-work-per-candidate`
  after a few hundred entries and was reported as `WORK_LIMIT` instead of
  being written. The limit now counts the bytes actually searched.
- **`--validate decode` no longer drops intact PDFs with many objects.** The
  check searched up to 64 KiB behind every object without a stream, so a few
  thousand objects used up `--max-work-per-candidate` and the file was reported
  as `WORK_LIMIT` instead of being written. The check now reads each object
  once, up to its own end.
- **A made-up PDF can no longer stall `--validate decode`.** Many
  cross-reference entries behind one long run of white space could keep the
  check of one file busy for more than an hour, and neither `--time-budget` nor
  Ctrl-C could end it. The white space now counts towards `--max-work-per-candidate`.
- **E01 images in the original EWF and the SMART layout open.** Images
  written with `ewfacquire -f ewf` or `-f smart`, in one segment or several,
  were refused with "EWF table entries … Adler-32", although `ewfverify`
  accepts them. These layouts store no checksum there.
- **Files that lie between the pieces of a fragmented file are carved.** A
  fragmented PDF looks complete when any later `%%EOF` follows it, and every
  file between its pieces was dropped as if it were embedded in the PDF. A
  file inside a larger one is now dropped only when its position shows that
  the larger file stores it: after a `stream` keyword in a PDF, before the
  first scan of a JPEG, in a PNG whose CRCs all match, away from a page start
  in an SQLite database, anywhere in a ZIP, Office, RAR or MP4 file. The new
  note `NESTED_KEPT` counts the files that are kept for this reason.
- **A cut ZIP is written once.** Every entry of a ZIP archive without its end
  became a file of its own that ran to the same cut, so an archive of 300
  entries gave up to 300 files, and on one disk image such copies used up
  `--max-output` before most complete files were written. The archive is now
  written once, from its first entry. `stats.suppressed_zip_parts` in the JSON
  report counts the entries left out.
- **ZIP archives with many entries are carved much faster.** The rest of the
  archive was read again from every entry. A 200 MB archive of 2,000 entries
  takes 0.3 s instead of more than 25 s.
- **A ZIP longer than `--max-size` is named as such.** The `TRUNCATED_TOO_LARGE`
  warning, or the note of the first piece, now says that the archive is
  complete and how long it is.
- **`--repair` no longer loses the end of a damaged ZIP.** A cut ZIP, DOCX,
  XLSX or PPTX is repaired from the entries in front of the first damaged one.
  The intact entries behind it were then dropped as if they were part of the
  repaired file. They are now written as an archive of their own, and the
  damaged part as it is in the image.
- **Large E01 images need far less memory.** The chunk table took 40 bytes per
  chunk, and more while the image was opened. It now takes 4: a default scan
  of a 512 GB disk image peaks at 273 MiB instead of 1.6 GiB.
- **E01 images over 683 GiB open with the default limits.** The table was
  counted as 48 bytes per chunk, so a 1 TB disk was refused with "E01 chunk
  table needs …" unless `--max-memory` was raised. The default now allows
  about 8 TB with 32 KiB chunks. When the limit is too low, the message names
  the memory that the whole image needs.
- **The JSON report needs no memory of its own.** It was built whole before it
  was written, which took more than 5 KiB per file on top of `--max-memory`. A
  raw scan of a 512 GB disk image that writes 122,292 files peaks at 644 MiB
  instead of 1.3 GiB. The text of the report is the same.
- **A scan of very many files needs less memory.** The records of the carved
  files were held twice after the carve. A scan of 492,576 files, the most that
  the default `--max-memory` allows, peaks at 1.2 instead of 1.5 GiB.
- **Images with many small files are scanned much faster on Linux.** With the
  default `--sync batch` the output was flushed to disk after every 64 files.
  Small files are now flushed once per 1,024: 24,225 files of a 512 MiB image
  take 7.8 s instead of 13.6 s, no longer than with `--sync none`. Files still
  reach the disk before they get their final name.
- **A stopped scan keeps its files.** Nothing was written before the whole
  carve was done, so a Ctrl-C or `--time-budget` during a long scan left an
  empty directory. Complete files are now written while the carve goes on: a
  scan of a 26 GB image stopped after 200 s keeps 47,093 files. The
  `INTERRUPTED` and `TIME_LIMIT` warnings say how many carved files were not
  written, and how many of those are complete. A stop during the header
  search, the first part of a scan, still leaves no files.
- **An error in the middle of a scan no longer hides the files before it.**
  The exit code is still 1, but the report and the manifest list the files
  that were written, with the new warning `SCAN_FAILED`. That includes an
  error in `--recover free-stream` or `metadata`, which run after the scan. A
  file that these cannot write, for example on a full disk, now gives the
  warning `OUTPUT_WRITE_FAILED` and exit code 3, as in the scan itself.
- **One config file works for every image of a case.** A config file with
  `recover = ["metadata"]` ended the run with exit code 1 on an image without
  a file system, and nothing was recovered. The scan now runs without that
  pass and says so (`METADATA_SKIPPED`, or `FREE_STREAM_SKIPPED` for
  `free-stream`, exit code 3). Typed on the command line, a method that cannot
  run is still refused before anything is written.
- **`lazare verify` accepts the report of a scan that found nothing.** It
  exited 1 with "lists no file", which stopped scripts on every image without
  results. It now exits 0 and says that there is nothing to check. An empty
  `SHA256SUMS` by itself is still an error.
- **A damaged ext superblock is reported.** An ext2/3/4 volume read through its
  backup superblock now gives the warning `FS_SUPERBLOCK_BACKUP_USED` with the
  position of the backup. Only a detail of the volume said so before. The exit
  code does not change.
- **`--recover fragments` finishes on large images.** The stage read most of the
  volume again for every file it tried to join, and on a 26 GB image
  `--fragment-time-limit` stopped it after the first of 48. What it found then
  depended on the speed of the machine. It now reads only the free space that
  a file can be joined to, and tries all 48 in about 3 s. The joined files are
  the same as those of a run that was not stopped.
- **`--recover fragments` no longer passes over files without a warning.** It
  looked for the ends of files once, up to 4,096 of each type in the whole
  image. On a 476 GB image the ends of JPEG files filled that list in the first
  1.4 GB, so no JPEG behind it was joined, and nothing said so. Each file now
  has a list of its own, of the ends behind it.
- **`--fragment-max-candidates` goes to one file after the other.** All
  candidates were checked before the first join, which could use up the limit
  and join nothing. When it is reached now, the files in front have been tried
  completely, and the ones behind them have not.
- **A PDF that lists objects at offset 0 is no longer `suspect`.** Some writers
  mark deleted objects that way, and readers handle it. With
  `--validate decode` such a file is now `structural`, and `validity_reason` is
  `not_checked:xref_entries`.
- **One unreadable place no longer stops fragment recovery.** It ended the
  search for the ends of files, and nothing that needs one was joined. Only the
  files that end at that place are lost now, and
  `FRAGMENT_FOOTER_SCAN_FAILED` names it.
- **The static Linux build needs less memory for long files.** Its allocator
  copied the buffer of a file whenever it grew, and kept freed blocks for a
  second or longer. A scan of an 86 GB disk image with `--max-size 512M` peaks
  at 0.85 GiB instead of 1.1 to 1.3 GiB, about as much as with the glibc build.
  In return it reserves about 1 GiB more address space, which matters where
  that is limited (`ulimit -v`, see `docs/LIMITATIONS.md`).
- **The static Linux build passes over empty space much faster.** It compared
  empty pages with zeros byte by byte. A scan of an 86 GB disk image takes 29 s
  of CPU time instead of 64 s, a scan of a 512 GB disk image 651 s instead of
  856 s.
- **`--recover metadata` finds the deleted files of large ext3 and ext4
  volumes.** From about 16 GB on, the journal is so long that reading its
  headers used up the work limit. The run then said that there were no deleted
  files, with exit code 0. On a volume with some 8,000 directories, the walk
  over them used up the limit, and no inode was read.
- **Split files on exFAT come back.** exFAT leaves the cluster chain of a
  deleted file in its table, and `--recover metadata` now follows it. It took
  the clusters behind the first one before. On a test volume, all 42 deleted
  files that were in pieces are now whole; none was.
- **Many split files on FAT come back.** FAT clears the chain. Lazare now looks
  for the rest of the file around the clusters that other files hold or held,
  and uses such a layout only when the file format confirms the whole file. On
  a FAT32 test volume 32 of 42 files in pieces are now whole; none was.
- **A deleted entry no longer names the wrong file.** `--recover metadata` gave
  its name to the carved file with the same start and size, and dropped the
  file it had read itself. For a split SQLite database the carved file was the
  wrong one. Lazare now compares the bytes; if they differ, both files are
  kept, and `metadata_notes` links them with `differs_from_seq_N`.
- **`--recover free-stream` works on a disk with several volumes.** It asked for
  exactly one, so a disk with an EFI or a recovery partition was refused. It
  now reads the free space of each volume as a stream of its own.
- **Every file is in the folder of its volume.** When several volumes are
  scanned, their files are written to `part1/`, `part2/` and so on. The files of
  `--recover metadata` were not put there; now they are. Files from the space
  between the partitions were put into `part1/`; now they lie beside the folders.
- **Space behind the end of a file system is scanned.** If a file system is
  smaller than its partition, the rest was left out without a word. It is now
  scanned like the space between partitions, and `--no-gaps` leaves it out with
  a warning.
- **Long names of deleted FAT files are complete.** The checksum that ties a
  long name to its file was computed wrongly. On a test volume 30 of 96 names
  were dropped for that reason, and the files were labelled `partial`.
- **NTFS on disks with 4,096-byte sectors.** Deleted files could come back with
  a wrong name or wrong clusters, because the check numbers inside an `$MFT`
  record were put back at the wrong places.
- **`--recover metadata` says what it did not read.** Directories of FAT and
  exFAT below the eighth level or beyond a limit were left out without a word,
  and so were deleted files beyond the 4,096th on every file system but NTFS.
  Now the limits are higher, and `METADATA_MFT_LIMIT` or
  `METADATA_MFT_SKIPPED` (exit 3) names what a limit or a damaged place leaves
  out. An unreadable directory cluster costs only the files in it.
- **NTFS volumes over 2 TiB.** Their cluster map was longer than a limit, so it
  was unknown for every deleted file whether its clusters had been used again.
- **Deleted XFS files in many pieces or in an inode used before.** The kernel
  clears the number of pieces when it deletes a file. If other data followed the
  list of pieces directly, the list was called incomplete, and `--recover
  orphans` left the file out. That is the case with 12 pieces on a volume with
  parent pointers, or when the inode had belonged to another file. The list now
  ends where the next record no longer fits it. XFS version 4 inodes have no
  checksum that would confirm this, so there the note stays.

#### Removed

- **Archived review harnesses and orphaned records.** `docs/guide.md`,
  the `docs/*harness*.md` files, gate logs and baselines that nothing cites,
  and six one-off scripts were removed; files in the evidence manifest stay.
- **The committed `dist/` binaries.** The repository no longer keeps
  prebuilt Linux and Windows binaries; the release assets are the only
  binaries the project publishes. `scripts/check_dist.sh`, its gate step and
  the CI steps that ran the committed binaries were removed, so a source
  change no longer needs a binary rebuild commit. `dist/` is now a
  git-ignored output directory of the release workflow. The old binaries
  were later removed from the git history as well.
- **Leftover one-off scripts.** The early prototypes, the lockbox
  and full-benchmark runners, and probes that only frozen records cite were
  removed; the git history keeps them.

[Unreleased]: https://github.com/logosnexus/lazare/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/logosnexus/lazare/releases/tag/v0.1.0

#### Security

- A VMDK extent is checked after it is opened, so a symlink swapped in
  while the image opens cannot point it outside the descriptor's directory.
- The same-device check recognises `\\?\C:`, `//./PhysicalDrive0`, `C:` and
  `C:\` as the device behind `\\.\C:`.
- `install.sh` verifies the GitHub build attestation whenever the GitHub CLI
  is signed in, and `LAZARE_SHA256` pins the archive's checksum.
- Output subdirectories are created one level at a time, and a symlink in
  the path is refused.
- Recovered files are created owner-only (0600) and the directories a run
  creates, report and session directories included, 0700.
- A partition table that repeats one start is probed once, and retained FAT
  tables are capped.
- A warning names each output the same-device check could not verify, and
  each safety switch a `--config` file turns on.
- A VMDK descriptor with more than 4096 extents is refused.
- `--log-file` is opened only after the image's own files are known, so it
  can no longer truncate a later segment of the image; a missing log file is
  created only then.
- The free-stream scratch directory is owner-only whatever the umask.
- A partition of a stacked device (for example LVM or dm-crypt) is matched to
  the disk below it by the same-device check.
- New fuzz targets cover the `lazare verify` manifest and report reader and the `lazare image` resume state.

#### Documentation

- README, FAQ, SECURITY, USAGE, LIMITATIONS and the technical report now
  match the code on optional reports, output locations, the `--recover`
  stages, memory held outside `--max-memory`, and E01 acquisition hashes,
  which are not verified.
- UI, report, benchmark, architecture, dependency and install documents
  match the code again; the report schema lists `options.metadata_history`.
- `docs/LIMITATIONS.md` says which steps of `--recover metadata` finish before `--time-budget` or Ctrl-C is seen.
- `scan --help` says that `--mode auto` scans the free space of the detected volumes, or the whole image when none is found.
- SECURITY.md: the fuzzing line counts the two new targets.
- `docs/HOW_IT_WORKS.md` describes the ext2/3/4 and XFS free-space sources and
  metadata recovery, and fragment recovery on any detected volume.
- `docs/LIMITATIONS.md`: index-guided reassembly works on any detected volume;
  files added by the recovery stages count toward `--max-memory`; new entries
  on scale limits and on the metadata notes that keep exit code 0.
- `docs/USAGE.md`: `fragments` and `images` need a detected filesystem;
  `--time-budget` takes whole seconds only; `--color always` gives colour and
  the banner in a pipe.
- `docs/REPORTS.md` lists every join method the report schema allows.
- Limitations: a cut-short ext4 journal map and an incomplete file map are
  described; a stale ext backup group descriptor's inode table is searched
  only as far as it says it was used.
- How it works, usage and limitations: FAT copies are compared and copies
  that disagree leave the allocation unknown; an exFAT bitmap or directory
  counts as one read against `--max-memory`; report: which row keeps the
  bytes of overlapping volumes.
- `docs/LIMITATIONS.md` says how the PNG chunk-CRC probes are bounded and
  that `--fragment-time-limit` covers fragment recovery and image reassembly
  together.
- `docs/LIMITATIONS.md` says that `--max-work-per-candidate` applies to
  `--recover metadata` too.
- `docs/HOW_IT_WORKS.md`: the PDF score adds 10 once when objects are
  present, not per object; when a RAR 2.x archive counts as complete; the
  SQLite in-page junction rule. `docs/LIMITATIONS.md`: when a RAR 2.x
  archive counts as complete.
- `docs/REPORTS.md`: `VOLUME_UNSUPPORTED` means a partition `--no-gaps` kept
  out of the scan; `FS_DETECTION_FAILED` is the raw-fallback warning.
- `docs/examples/lazare.toml`: the default of `max-work-per-candidate` is 8
  × `max-size` (512M at the default), at least 256M.
- The benchmark documents list every corpus prerequisite (`exiftool`,
  ImageMagick `convert`, `numpy`, `Pillow`) and what `--allow-missing-tools`
  does.
