# User guide

This guide describes every `lazare` command, the input formats it reads, how a
scan chooses what to read, and what each exit code means. If you have not used
Lazare before, start with the [quick start](QUICKSTART.md); for installation
see the [installation guide](INSTALL.md).

Run `lazare --help` or `lazare <command> --help` for the authoritative text of
the version you have installed.

## Contents

- [Commands at a glance](#commands-at-a-glance)
- [Input images and devices](#input-images-and-devices)
- [`lazare info`: inspect an image](#lazare-info-inspect-an-image)
- [`lazare scan`: recover files](#lazare-scan-recover-files)
  - [Scan modes](#scan-modes)
  - [Partitions and gaps](#partitions-and-gaps)
  - [File types](#file-types)
  - [Custom signatures (`--signatures`)](#custom-signatures---signatures)
  - [Validation, filtering and repair](#validation-filtering-and-repair)
  - [Reports and outputs](#reports-and-outputs)
  - [Resource limits](#resource-limits)
  - [Recovery methods (`--recover`)](#recovery-methods---recover)
  - [How the options are organised](#how-the-options-are-organised)
  - [Renamed options](#renamed-options)
- [`lazare image`: copy a source to raw or E01](#lazare-image-copy-a-source-to-raw-or-e01)
- [`lazare signatures`: list signatures](#lazare-signatures-list-signatures)
- [`lazare verify`: check carved files](#lazare-verify-check-carved-files)
- [Shell completions and manual pages](#shell-completions-and-manual-pages)
- [Configuration files (`--config`)](#configuration-files---config)
- [Terminal output and scripting](#terminal-output-and-scripting)
- [Exit codes](#exit-codes)
- [Recipes](#recipes)
- [Reference: all `lazare scan` options](#reference-all-lazare-scan-options)

## Commands at a glance

| Command | What it does | Writes |
|---|---|---|
| `lazare info IMAGE` | Detects partitions and filesystems and prints volume geometry, free clusters and the region map. | Nothing |
| `lazare scan IMAGE -o DIR` | Carves files from the image and writes them with optional reports. | `DIR`, report files |
| `lazare image SOURCE -o FILE` | Copies a disk, device or image to one raw file or one E01 segment, with a map of unreadable ranges. | `FILE`, the map |
| `lazare signatures [--signatures FILE]` | Lists the built-in signatures and their validators, and checks and lists a custom signature file. | Nothing |
| `lazare verify DIR` | Hashes a scan's carved files again and compares them with `DIR/SHA256SUMS` and, with `--report`, the JSON report. | Nothing |
| `lazare completions SHELL` | Prints a completion script for bash, zsh, fish, PowerShell or Elvish. | Nothing (stdout) |
| `lazare man [--output DIR]` | Prints `lazare(1)`, or writes one manual page per command into `DIR`. | The pages, with `--output` |

No command ever opens the source for writing. The display options
`--color`, `--no-banner` and `--debug` are accepted by every command, before
or after its name. An option that two commands share (the Input options,
`--max-memory`, `--max-container-sections`, `--json`, `--partition`,
`--offset`) has the same name and value syntax in each. Its help says what that
command does with it: `--partition` and `--offset` pick the volumes to describe
or to scan, `--json` prints that command's own JSON, and `--max-memory` is the
memory a `scan` may hold, bounds only container metadata for `info`, and for
`image` bounds the source's index and buffers plus one `--chunk-size` buffer.

## Input images and devices

`IMAGE` (and the `SOURCE` of `lazare image`) can be any of the following. The
container is detected from magic bytes and segment names; pass
`--input-format` to force one.

| Input | `--input-format` | Notes |
|---|---|---|
| Raw or dd image | `raw` | A single file, read directly. |
| Split raw image | `split` | Concatenated segments `disk.001`, `disk.002`, … Open any segment. |
| EnCase E01 set | `e01` | Segments `.E01` … `.E99`, then `.EAA` … `.ZZZ` (up to 14 971 files), or a SMART set (`.s01` …). Open any segment; at most 64 segment files are open at once. |
| VHD | `vhd` | Fixed or dynamic. The dynamic reader uses the block allocation table; `--vhd-sector-bitmap honour` also applies the per-sector bitmap. |
| VMDK | `vmdk` | A descriptor with flat or sparse extents. Extents outside the descriptor's directory are refused unless you pass `--allow-external-extents`. |
| Standard input | `stdin` (or `-`) | Spooled to a temporary file (random access is required) and removed when the command exits. Limit with `--max-stdin-bytes`, place with `--spool-dir`. |
| Physical device | `raw` | `/dev/sdb` on Linux; `\\.\PhysicalDrive2` or `\\.\E:` on Windows from an elevated shell. On Windows the length and sector size come from the device and reads are sector-aligned. |

Before reading an E01 set, Lazare checks that it is whole and from one
acquisition: segment numbers must match the file names and start at 1, the
last segment must end the set, and the set identifiers must agree. A missing
or foreign segment is reported by name.

Recognised but unsupported formats and variants are refused with an explicit
error rather than read partially: VHDX, QCOW and QCOW2, VDI, EWF2/Ex01, Lx01,
LVF/L01, encrypted E01, differencing VHD, a VHD whose footer is damaged or cut
off, ESX/COWD and compressed streamOptimized VMDK. Convert those with another
tool first, for example `qemu-img convert -O raw disk.vhdx disk.raw`. A
container on standard input is refused too: save it to a file and pass its
path. To read the container's own bytes as raw data all the same, pass
`--input-format raw` (`--input-format stdin` for standard input).

When the input is a device, Lazare refuses to put any output on it: the
carve directory, reports, session file, log file, and the image and map of
`lazare image` must be on another disk. Writing to the disk being recovered
reuses the free space that deleted files still occupy. A partition of the
source disk counts as the same disk, and so does a volume (LVM, dm-crypt, RAID)
built on it; another partition of a disk that is not the source does not.
Pass `--allow-same-device` to override, for example when imaging one partition
to another partition of the same disk. When Lazare cannot work out which disk a
device or an output is on (an unusual device stack, a network path, a platform
it cannot ask), it does not refuse the run; it prints a
`SAME_DEVICE_UNCHECKED` warning instead, and checking is then up to you.

When a byte range cannot be read, `--on-read-error zero-fill` (the default)
substitutes zeroes and records the range in `unreadable_regions[]`;
`--on-read-error skip` records it the same way and drops the candidates that
need those bytes; `--on-read-error abort` stops instead. `skip` applies to
`scan` and `info`; `lazare image` takes `zero-fill` or `abort`.

## `lazare info`: inspect an image

```text
lazare info IMAGE [--input-format FORMAT] [--partition WHICH | --offset SIZE] [--json]
```

`info` prints the filesystem type, partition offset, volume label, cluster
geometry, free clusters and free extents, followed by every detected volume
and the region map that a default scan would read. `--partition` takes the
same values as in `scan`: `all` (the default view), `largest`, or a partition
number to show that one volume; `--offset SIZE` forces the boot-sector offset, and `--json` prints
the same data as JSON on stdout (`volumes[]`, `regions[]`, `filesystem`).

```console
$ lazare info disk.img
Image          : disk.img
Filesystem     : FAT32 (8.00 MiB)
Partition      : none (superfloppy/volume image)
Volume label   : LAZARESMOKE
Geometry       : 512 B/sector x 8 sectors/cluster = 4096 B/cluster
Clusters       : 2028
Free clusters  : 2013 (99.3%, 7.86 MiB)
Free extents   : 2 (largest 7.80 MiB)
...
Volumes detected : 1 (default scan selects all volumes and gaps)
  [1] FAT32 at byte 0 (8.00 MiB), default scan: yes
Regions:
  allocated   offset=0            len=86016 (84.0 KiB) scanned=no
  free        offset=86016        len=65536 (64.0 KiB) scanned=yes
  allocated   offset=151552       len=57344 (56.0 KiB) scanned=no
  free        offset=208896       len=8179712 (7.80 MiB) scanned=yes
```

If `info` finds no supported filesystem or partition table, it says so and
exits 1; a scan can still run in `raw` mode. An unsupported filesystem does not mean there are no deleted files; it
means Lazare cannot use allocation metadata to limit the scan.

## `lazare scan`: recover files

```text
lazare scan IMAGE -o OUT [OPTIONS]
```

`OUT` must be empty or absent unless you pass `--force`. Each carved file is
streamed from the source, verified by SHA-256 and only then renamed into
place, so an interrupted run never leaves a half-written file under its final
name.

`lazare scan --help` lists the options in the order a scan runs: **Input**
(how the image is read), **Volumes** (which space is scanned), **Find** (which
signatures), **Keep** (which candidates are written), **Recovery** (opt-in
methods), **Output**, **Reports**, **Limits** and **Display**. The sections
below follow the same order; [How the options are
organised](#how-the-options-are-organised) explains the rules behind the
names.

### Scan modes

`--mode` selects which bytes are searched.

| Mode | Reads | Use it for |
|---|---|---|
| `auto` (default) | `unallocated` when a supported filesystem is found, otherwise `raw` | Everyday recovery |
| `unallocated` | Free clusters of every selected FAT12/16/32, exFAT, NTFS, ext2/3/4 or XFS volume | Deleted files only; fails if no filesystem is found |
| `raw` | The whole image | Unknown or damaged filesystems, comparison runs |
| `allocated` | The complement of the free extents | Auditing files that still exist |

`--no-fs` skips filesystem detection entirely, so the whole image is scanned
raw; it cannot be combined with `--mode unallocated`, `--mode allocated`,
`--offset` or `--partition`.
`--offset BYTES` forces the boot-sector offset of a volume that detection
misses.

### Partitions and gaps

By default Lazare reads MBR and GPT partition tables (or a superfloppy volume
with no table), scans the free space of **every** supported volume, and
raw-scans every gap and unsupported partition, so no region of the image is
skipped. A gap is any part of the image outside every volume: space between
partitions, and the space behind the end of a file system that is smaller than
its partition.

| Option | Effect |
|---|---|
| `--partition all` | Every supported volume (default). |
| `--partition largest` | The largest supported volume only. |
| `--partition N` | Partition `N` (1-based) only. On an image with no partition table (one volume), the selection is ignored and that volume is scanned. |
| `--no-gaps` | Do not scan gaps and unsupported partitions. |

When more than one volume is scanned, the files of partition `N` are written to
`OUT/partN/`, and files from gaps to `OUT` itself.

Anything you choose not to scan is still reported: `volumes[]` and `regions[]`
in the JSON report list every volume and region with a `scanned` flag, a
coded warning names each one, and the run exits with code 3. To reproduce the
earlier single-volume behaviour (largest volume only, no gaps) use
`--partition largest --no-gaps`.

When the boot sector of a volume is wiped, the backup copy that the format
keeps is used instead (FAT32 sector 6, exFAT sector 12, NTFS the last sector)
and the report says so with `FS_BOOT_BACKUP_USED`. An ext2/3/4 volume whose
primary superblock is unusable is read through the backup in block group 1;
the report says so with `FS_SUPERBLOCK_BACKUP_USED`, and the `superblock`
detail in `info` and in the report says `backup in group 1 at byte N`. XFS
secondary superblocks are not used. A partition that is recognised but cannot
be parsed raises `VOLUME_PARSE_FAILED` and is scanned raw; its regions carry
`may_contain_allocated: true`.

When a volume parses but its allocation map cannot be used (an NTFS `$Bitmap`
or exFAT allocation bitmap that is too short, or that marks the volume's own
metadata as free, as a zeroed map does, or FAT copies that disagree about
which clusters are in use), the volume is kept and no cluster in
it is counted as free. `info` and `scan` say so with
`VOLUME_ALLOCATION_UNKNOWN` and exit 3. `--mode auto` then scans the whole
volume, live files included, and its region carries
`may_contain_allocated: true`; `--mode unallocated` scans none of it;
`--mode allocated` scans all of it. `--recover metadata` still reads the
volume's deleted entries, each with an unknown allocation state.

### File types

Without `--types`, every signature is searched: JPEG, PNG, PDF, DOCX, XLSX,
PPTX, SQLite, MP4, ZIP and RAR. `--types` takes a comma-separated subset (`jpg`
is accepted for `jpeg`, `sqlite3` for `sqlite`, `m4v` for `mp4`). A ZIP that is a DOCX, XLSX or PPTX
package is carved only under that type, so `--types zip` alone skips Office
files:

```bash
lazare scan disk.img -o photos --types jpeg,png
```

A complete file is written whatever its size; a truncated one has to reach 256
bytes. `--min-size` replaces both rules with one size, so `--min-size 256`
also leaves out small complete files, such as icons. `--max-size` (default
64 MiB) bounds how far past a header Lazare looks for the end of a file. Raise
`--max-size` when looking for videos or large archives; a longer file is
reported truncated at the limit. A truncated file longer than
`--max-truncated-size` (default 16 MiB) is not written, so raise both for large
files. `--recover metadata` reads a deleted file up to the same `--max-size`, within
`--max-memory` and `--max-output`; a deleted file longer than that is kept as
a partial row of its first bytes, whatever `--max-truncated-size` says.

### Custom signatures (`--signatures`)

`--signatures FILE` adds formats Lazare has no validator for. The file is TOML
with one `[[signature]]` table per format;
[`docs/examples/signatures.toml`](examples/signatures.toml) is a commented
example:

```toml
[[signature]]
name = "gif"                  # a-z, 0-9, '-' and '_'; not a built-in type
extension = "gif"             # extension of the output files
description = "GIF image"     # optional
header = "47 49 46 38 ?? 61"  # 2 to 64 hex bytes; ?? matches any byte
header-offset = 0             # optional: bytes from the file start to the header
footer = "00 3B"              # optional: the carve ends after the first one
require-footer = false        # optional: true drops a header with no footer
max-size = "16M"              # required: the most bytes one carve takes
```

```bash
lazare signatures --signatures formats.toml      # check the file and list it
lazare scan disk.img -o out --signatures formats.toml
```

The built-in types are scanned as usual (`--types` still narrows them), then a
pass of its own reads the same regions for every definition. A custom carve
is one contiguous run of bytes: from the header, less `header-offset`, to the
end of the first footer after it, or without a footer the first `max-size`
bytes, lowered by `--max-size` and `--max-truncated-size` and stopped at the
end of the region. Its `type` is `custom` and `signature` names the
definition, in the JSON report, the CSV (last column), NDJSON and the HTML
page; the file is named `00012_<name>_<offset>.<extension>`.

Nothing inside a custom carve is parsed. One whose footer was found is
`structural` (`validity_reason` `custom_footer_found`); one cut at a size
limit is `partial` (`custom_footer_not_found` or, without a footer,
`custom_no_footer`). So `--verified-only` keeps none of them: the
search is skipped with the warning `CUSTOM_SIGNATURES_SKIPPED` and the run
exits 3. `--complete-only` keeps only those with a footer. `--min-score`, `--dedupe-hashes` and nested-file suppression do
not apply to them, a header inside an earlier carve of the same definition is
not carved again, and a footer that occurs inside the file (GIF's `00 3B` can)
ends the carve early. Custom headers count towards `--max-candidates`.

A mistake in the file (an unknown key, a bad hex byte, a missing `max-size`,
a name that is a built-in type, more than 64 definitions) is a usage error
(exit 2) that names the file, the line and the definition, before the image is
opened. The report's `options.custom_signatures` holds the file name, its
SHA-256 and the definitions, so a report says exactly what was searched for.
`--signatures` needs report schema 2.

### Validation, filtering and repair

| Option | Effect |
|---|---|
| `--validate structure` | Default. Walks the file structure (markers, chunks, xref, ZIP directory, SQLite header, MP4 boxes, RAR blocks). |
| `--validate decode` | Also checks the payload where supported: PNG inflation and CRCs, the PDF object graph and page tree, ZIP entry CRC-32 and sizes, the SQLite page graph, MP4 sample tables and NAL lengths, the CRC-32 of stored RAR files. PDF page content is not rendered and MP4 frames are not decoded. |
| `--min-score N` | Minimum structural score from 0 to 100 (default 50). |
| `--complete-only` | Write only files whose footer was found. |
| `--verified-only` | Write only files whose `validity` is `verified`. |
| `--dedupe-hashes` | Drop later files with an identical SHA-256. |
| `--keep-nested` | Keep images and PDFs embedded inside a complete carved file (removed by default to avoid duplicates). |
| `--pdf-eof smart\|first\|last` | How to choose among several `%%EOF` markers in a PDF. |
| `--align none\|auto\|cluster\|sector` | Accept only headers at the given alignment. |
| `--repair` | Rebuild a truncated PDF, PNG, JPEG, DOCX, XLSX, PPTX or ZIP, and keep the result only if the deep validator passes. SQLite, MP4 and RAR are not repaired. |
| `--no-repair-rescore` | With `--repair`, judge `--min-score` on the carved bytes instead of the repaired ones. |
| `--max-truncated-size` | Largest truncated file written without `--repair` (default 16 MiB). |

The difference between `status=complete` and `validity=verified`, and what a
repaired file records, is explained in [Reports and evidence](REPORTS.md).

### Reports and outputs

| Option | Writes |
|---|---|
| `--manifest` | `OUT/SHA256SUMS` with the hash and validity of each carved file. |
| `--json-report FILE` | The schema-2 JSON report ([schema](report.schema.json)). `--report-schema 1` writes the older schema-1 shape. |
| `--csv-report FILE` | One row per carved file. |
| `--html-report FILE` | A self-contained review page with previews, grouped by camera and day. |
| `--case-number`, `--examiner` | Case details stored in the report (`case_id` in the JSON). |
| `--report-max-regions N` | Rows of `regions[]` kept in detail before rows of the same state are summarised (default 4096). |
| `--hash-image` | A SHA-256 of the whole source, streamed (can be slow). |
| `--max-output` | Cap on bytes written by one scan (default 4 GiB). Complete files are written first, while the carve goes on; truncated ones follow at the end. |
| `--sync each\|batch\|none` | How often outputs are flushed to disk (default `batch`). |

A report, log or session may sit inside `OUT`, but not under the name of a
carved file (`NNNNN_<type>_<offset>.<ext>`, also in `OUT/partN/`) or, with
`--manifest`, as `OUT/SHA256SUMS`: one would replace the other, so the run is
refused before it starts.

### Resource limits

Every limit is enforced deterministically where possible; hitting one writes
a partial report, emits a coded warning and exits 3.

| Option | Default | Bounds |
|---|---|---|
| `--threads` | number of CPUs | Worker threads (at most 1024). |
| `--chunk-size` | 4 MiB | Read size per parallel task. |
| `--max-memory` | 1 GiB | Memory the scan holds: the image index and read buffers, volume maps and scan plan come off it first, and the rest bounds the carve, join, reassembly and write buffers, the candidate list and the carve results. Decode checks are bounded by `--max-validator-memory`. |
| `--max-candidates` | 1 000 000 | Header candidates evaluated. |
| `--max-work-per-candidate` | 8 × `--max-size` (512 MiB), at least 256 MiB | Analyzer and validator bytes for one candidate; the default grows with `--max-size`, so a valid file the size limit allows is not refused for work. |
| `--max-validator-memory` | 256 MiB | Working memory of one decode validator. |
| `--max-container-sections` | 1 048 576 | Sections in one container segment. |
| `--time-budget` | 0 (no limit) | Wall-clock time for the whole scan, such as `90s`, `10m` or `2h` (a bare number is seconds); marks the report `nondeterministic_stop: true`. Complete files are written while the carve goes on, so those finished before the limit are kept; the `TIME_LIMIT` warning says how many carved files were not written. A limit reached during the header search leaves none: `--save-session` keeps that part of the work. |

Sizes take `K`, `M`, `G` or `T` (`64M`, `1.5G`); durations take `ms`, `s`,
`m` or `h`, and a bare number is seconds. `--time-budget` must come to a whole
number of seconds (`2000ms` is accepted, `1500ms` is refused);
`--fragment-time-limit` takes any value from `1ms` to `10m`.

For `--max-candidates` and `--max-validator-memory`, `0` has always meant the
default limit, not unlimited. It still works but prints a `DEPRECATED_OPTION`
warning, and a later release will reject it; leave the option out for the
default.

### Recovery methods (`--recover`)

Header/footer carving always runs. Every method beyond it is one value of
`--recover`, given as a comma list or by repeating the option, so a run shows
in one place what it does on top of carving:

```bash
lazare scan disk.img -o out --recover metadata,fragments
lazare scan disk.img -o out --recover ntfs-history --history-sources logfile,usn
```

| Method | What it adds | Needs |
|---|---|---|
| `metadata` | Deleted FAT and exFAT directory entries, NTFS MFT records, ext2/3/4 inodes (journal copies included) and XFS inodes: names, sizes, times and exact fragments. | A detected filesystem |
| `ntfs-history` | `metadata`, plus old MFT records from `$LogFile` and shadow copies and deletions from `$UsnJrnl`. | A detected NTFS volume |
| `orphans` | `metadata`, plus old records in free space: the directories, MFT records and inodes that a quick format leaves behind. Reads the free space once more. | A detected filesystem |
| `fragments` | Joins a file split around a small gap. | A detected filesystem (its cluster boundaries) |
| `images` | Experimental. `fragments`, plus JPEG and PNG in any number of pieces. | A detected filesystem (its cluster boundaries) |
| `index` | Experimental. MP4, ZIP-based and SQLite files followed through their own index. | A detected filesystem |
| `free-stream` | A second pass over the free space of each volume, read as one stream. | A detected filesystem |

`metadata`, `ntfs-history`, `orphans` and `free-stream` read free space, so
they cannot be used with `--mode allocated`. `metadata`, `ntfs-history`,
`orphans`, `index` and `free-stream` cannot be used with `--no-fs` (exit 2);
`fragments` and `images` are accepted but join nothing without a volume, so the
run prints `FRAGMENT_RECOVERY_SKIPPED` and exits 3. An option that tunes one
method carries that method's name (`--history-sources`, `--fragment-*`); giving
it without the method is a usage error (exit 2), not a silent no-op.

- **`--recover metadata`** recovers deleted directory entries: names, sizes and
  times from FAT12/16/32, exFAT and NTFS (`$MFT`, including `$ATTRIBUTE_LIST`),
  and deleted ext2/3/4 inodes, read from the inode table or, when the kernel has
  cleared the block map, from older copies of the inode in the journal, and
  freed XFS inodes, whose extent records or block map tree stay in place. It
  annotates carved files and can add files the carver missed. Recovered names
  are reported, never used as output paths. NTFS run lists give the exact
  fragments, and so does the cluster chain that exFAT leaves in its table, so
  this is the way to recover a large file that is split into several pieces: a
  carve ends at the end of its free extent and the report says
  `PARTIAL_AT_EXTENT_END`. FAT clears the chain; there the rest of the file is
  looked for around the clusters that other files hold or held, and a layout
  with gaps is used only when the file format confirms the whole file. A file
  above `--max-size` keeps its first bytes as a `partial` row and a warning
  names it (exit 3). A row that extends a carved prefix is cross-referenced with
  `extends_seq_N` and `extended_by_seq_M` in `metadata_notes`; two rows that
  start at the same byte and hold different content are both kept and refer to
  each other with `differs_from_seq_N`.
- **`--recover ntfs-history`** (with `--history-sources logfile,usn,vss`,
  default `all`) looks further on NTFS for deleted files whose `$MFT` record a new file has
  taken. `logfile` rebuilds old record images from `$LogFile`, `vss`
  reads the `$MFT` of each Volume Shadow Copy snapshot (and the file's bytes as
  they were then), and `usn` names the deletions `$UsnJrnl` records, so a
  name can be put on a rebuilt record and a deletion that nothing could
  recover is counted. These rows have `metadata_notes` such as
  `logfile_dealloc_image`, `logfile_replayed_image`, `vss_snapshot_copy` and
  `mft_record_reused`; they are at most `structural`, never `verified`, and a
  `METADATA_HISTORY` note counts what each source read and added.
- **`--recover orphans`** also searches the free space for records of files
  that nothing in the file system leads to any more. A quick format writes a
  new, empty file system and leaves the old directories, `$MFT` records and XFS
  inodes where they were; XFS also gives groups of inodes back while it is in
  use. Such a record leads to a file by its name, size and clusters, split
  files included. It counts only if its clusters are free and hold one whole
  file that ends where the record says. The rows carry the note
  `orphan_record` and an `orphan_record` check and are never `verified` by the
  record alone. The free space is read once more, which adds to the time of the
  scan. What the old volume must have in common with the new one is listed
  under [limitations](LIMITATIONS.md#metadata).
- **`--recover index`** (experimental) follows the index of an MP4
  (its sample table), a ZIP, DOCX, XLSX or PPTX (its central directory) or a
  SQLite database (its b-tree pages) through the free space of a detected
  volume, so a file split into any number of pieces, in any order and with
  other data between them, can be put back together. Every piece is placed by
  a check of the format's own (a sample's NAL units, an entry's CRC-32, a
  b-tree page in its key range), and the result must pass the same deep
  validation as a carve: `verified` for the ZIP family and SQLite,
  `structural` for MP4. A result that more than one placement explains is
  `suspect`. Its row has a `join` block whose `method` is
  `index_mp4_sample_table`, `index_zip_central_directory` or
  `index_sqlite_btree`. The `INDEX_REASSEMBLY` note counts what the stage
  did. It runs after `--recover fragments` when both are given and leaves a
  head that `--recover fragments` joined alone.
- **`--recover fragments`** joins a file split into two fragments when the gap
  between them is filler (zeroes, a few distinct bytes or a short repeating
  pattern) or starts with another file's header; of a gap that holds another
  file only the cluster with its header counts as explained, so such gaps are
  joined reliably up to two clusters. It works for every type; a
  join is written only if the validator proves the result, as `verified` for
  JPEG, PNG, PDF, ZIP, DOCX, XLSX, PPTX, RAR and SQLite, and as `structural`
  for MP4, which nothing decodes (`--verified-only` withholds those). A PDF
  join must also read its tail, and a Flate stream across the junction must
  inflate; a PDF that is whole without a join stays, and a join from its head
  is `suspect`. Its row
  has `source: joined` and, for PNG, SQLite, MP4 and PDF, a `join` block that says what
  proved it. `--fragment-max-gap`, `--fragment-max-candidates` and `--fragment-time-limit` bound
  it. With `--validate decode`, PNG pieces are also joined by chunk CRC-32, and
  `--fragment-max-pieces N` (up to 8) chains more than two PNG pieces.
  The files are tried in image order, each with one check and up to 32 joins,
  until `--fragment-max-candidates` is used up. The warning
  `FRAGMENT_CANDIDATE_LIMIT` (exit 3) then says that files were left: raise the
  limit, above all for an image with large areas of free space, such as a
  quickly formatted disk. The time limit is only a safety net. What a run finds
  when it is reached depends on the speed of the machine.
- **`--recover images`** (experimental; turns on `fragments` too)
  reassembles JPEG and PNG files split into any number of fragments with other
  data between them, by how well the picture continues across each cluster
  boundary. JPEG results are always `suspect`; PNG results are kept only when
  every chunk CRC matches. `--fragment-max-gap` and the other `--fragment-*` limits bound it;
  `--fragment-time-limit` covers `--recover fragments` and `--recover images` together,
  not each of them; `--recover index` has the same time once more.
- **`--recover free-stream`** adds a pass over the free space of each selected volume,
  read as a single stream of concatenated free extents, to catch files
  fragmented in ascending order. It never reads allocated clusters. With several
  volumes there is one stream for each, because no file continues in another
  volume.

Sessions are in the Find section:

- **`--save-session FILE` / `--resume FILE`** store the result of header
  discovery, the stage that reads the whole image, so a later scan of the same
  image with other second-stage options (`--min-score`, `--validate decode`,
  `--repair`, `--min-size`, a subset of `--types`) skips it. A session is
  accepted only for the same tool version, image fingerprint and discovery
  settings.

How each of these works, and the evidence behind it, is in
[How it works](HOW_IT_WORKS.md).

### How the options are organised

The command line follows a few rules, so an option you have not used
before can be guessed:

- **One section per stage.** `--help` groups options in the order a scan
  runs, and `info` and `image` use the same section names.
- **`--X` turns something on, `--no-X` turns a default off**, and no feature
  has both. Gaps are scanned by default, so there is `--no-gaps` and no
  `--include-gaps`; repaired files are rescored by default, so there is
  `--no-repair-rescore`.
- **One switch for every opt-in method:** `--recover`. Options that tune a
  method start with its name (`--fragment-max-gap`) or say it
  (`--history-sources`).
- **Report options are about the report:** `--report-schema`,
  `--report-max-regions`, and the case details (`--case-number`,
  `--examiner`) use the same names as in `lazare image`.
- **Values read the same everywhere:** sizes with `K`/`M`/`G`/`T`,
  durations with `ms`/`s`/`m`/`h`, lists comma-separated.
- **Combinations are checked before anything runs.** A contradiction or an
  option that has no effect stops the command with a usage error (exit 2)
  that names both options.

### Renamed options

The old names still work: each is rewritten to the new form and the run
prints a `DEPRECATED_OPTION` warning. They will be removed in a later
release, so please move scripts to the new names.

| Old name | Now |
|---|---|
| `--metadata` | `--recover metadata` |
| `--metadata-history SOURCES` | `--recover ntfs-history --history-sources SOURCES` |
| `--fragment-recovery` | `--recover fragments` |
| `--image-reassembly` | `--recover images` (no longer needs `fragments` as well) |
| `--index-reassembly` | `--recover index` |
| `--free-stream` | `--recover free-stream` |
| `--max-gap N` | `--fragment-max-gap N` |
| `--max-frag-candidates N` | `--fragment-max-candidates N` |
| `--frag-time-limit MS` | `--fragment-time-limit DURATION` (`5000` was milliseconds, now write `5000ms` or `5s`) |
| `--max-fragments N` | `--fragment-max-pieces N` |
| `--max-regions N` | `--report-max-regions N` |
| `--case-id TEXT` | `--case-number TEXT` |
| `--max-decode-bytes SIZE` | `--max-validator-memory SIZE` |
| `--include-gaps` | removed: gaps are scanned by default (`--no-gaps` turns it off) |
| `--repair-rescore` | removed: it is the default (`--no-repair-rescore` turns it off) |

Two checks are stricter than with the old names: `--recover index` with `--no-fs`, and
any `--fragment-*` option without `--recover fragments`, used to be accepted
or failed with exit 1; both are now usage errors (exit 2). `--time-budget`
also takes units now; a bare number is still seconds.

## `lazare image`: copy a source to raw or E01

```text
lazare image SOURCE -o FILE [--output-format auto|raw|e01] [--map FILE]
             [--retries N] [--chunk-size SIZE] [--sparse] [--json] [--force]
lazare image SOURCE -o FILE.E01 [--compression none|fast|best]
             [--case-number T] [--evidence-number T] [--description T]
             [--examiner T] [--notes T]
lazare image SOURCE -o FILE --resume [--resume-check sample|full]
lazare image SOURCE --hash-only [--json]
```

`lazare image` makes a single-pass copy of anything `scan` can open (a raw,
split, E01, VHD or VMDK image, stdin, or a device) to one raw file or one
EWF-E01 segment.

- A range that cannot be read is written as zeroes and listed, with its
  reason, in the JSON map (`--map`). `--retries` (default 2) gives each failing
  sector more attempts; `--on-read-error abort` stops at the first sector that
  still fails. `--chunk-size` (4K to 256M, default 1M) sets the bytes read per
  request. `--sparse` leaves holes for zero blocks in a raw output and is
  refused for an E01 output. `--json` prints the map, or the `--hash-only`
  summary, as JSON on stdout.
- An output named `*.E01`, or `--output-format e01`, writes 32 KiB zlib chunks
  (`--compression`), an MD5 `hash` and an MD5 + SHA-1 `digest` section, an
  `error2` section for unreadable sectors and the case fields in `header2` and
  `header`. The summary and map add the MD5 and SHA-1. `--output-format raw`
  keeps a raw copy under any name.
- The copy is written to `FILE.lazare-partial` and published only when
  complete. Nothing is overwritten without `--force`, and the source can never
  be the destination.
- **Resume.** Every `--checkpoint-every` bytes (default `1G`), at least every
  two minutes, and when the copy is interrupted, Lazare saves how far it got in
  `FILE.lazare-resume.json`. Run the same command with `--resume` to continue:
  the copied part is read back and must match its saved SHA-256, then it is
  compared with the source (16 sampled 1 MiB windows, or every byte with
  `--resume-check full`), and a source of another size, format or modification
  time is refused. Ranges the state records as unreadable must hold the zeroes
  the copy wrote there, or the resume is refused. The finished image, its hashes and an E01's sections are
  the same as those of an uninterrupted copy. A run without `--resume` refuses
  to start over an interrupted copy unless `--force` is given, which discards
  it. A lock file keeps two runs from writing the same output. The saved
  state is read only if it fits `--max-memory` (and 256 MiB at most).
- **Stored hashes.** When the source is an E01 that stores an MD5 or SHA-1,
  the data read from it is checked against them; the summary and the map
  (`source_stored_hashes`) say whether each matches. `--hash-only` reads any
  source, prints its SHA-256, MD5 and SHA-1, and checks an E01's stored hashes,
  without writing an image (like `ewfverify`).

`lazare image` writes one E01 segment file (so a FAT32 destination limits the
image to 4 GiB) and does not write EWF2 (`.Ex01`) or passwords. Its E01 files
are checked against the libyal EWF specification, read back by Lazare's own
reader and verified by libewf's `ewfverify`; they have not yet been opened in
EnCase or FTK Imager. It is a single pass with sector retries, not a
data-recovery imager: for a failing disk, use a dedicated tool such as GNU
ddrescue first.

Exit status: `0` complete, `3` complete with unreadable ranges, `5` complete
but the data differs from the hash the E01 source stores, `4` interrupted (the
copy so far is kept for `--resume`; `130` after a second Ctrl-C), `1` error.

## `lazare signatures`: list signatures

```console
$ lazare signatures
Lazare built-in signatures and structural validators

TYPE   EXT   HEADER                       FOOTER                 VALIDATION
------ ----- ---------------------------- ---------------------- ------------------------------
JPEG   .jpg  FF D8 FF                     FF D9                  marker/segment walk, SOF, SOS, EOI
PNG    .png  89 50 4E 47 0D 0A 1A 0A      49 45 4E 44 AE 42 60 82 chunk walk, IHDR/IDAT/IEND, CRC-32
PDF    .pdf  25 50 44 46 2D               %%EOF                  xref/startxref, trailer /Root, revisions
DOCX   .docx 50 4B 03 04                  50 4B 05 06 (EOCD)     ZIP entries/central dir, OOXML main part
XLSX   .xlsx 50 4B 03 04                  50 4B 05 06 (EOCD)     ZIP entries/central dir, OOXML main part
SQLite .sqlite 53 51 4C 69 74 65 20 66 6F 72 6D 61 74 20 33 00 none (header page count) header, page count; decode: page walk
PPTX   .pptx 50 4B 03 04                  50 4B 05 06 (EOCD)     ZIP entries/central dir, OOXML main part
MP4    .mp4  @4 66 74 79 70               none (box sizes)       box walk, moov/mdat; decode: sample table, NAL lengths
ZIP    .zip  50 4B 03 04                  50 4B 05 06 (EOCD)     ZIP entries/central dir; decode: CRC-32
RAR    .rar  52 61 72 21 1A 07            end-of-archive block   block walk, header CRCs; decode: stored-file CRC
```

With `--signatures FILE`, the file is checked as `scan` would check it (a
mistake exits 2 and names the line) and its definitions are listed after the
built-in table.

## `lazare verify`: check carved files

`lazare verify DIR` hashes every file listed in `DIR/SHA256SUMS` (written by
`scan --manifest`) and compares it with the listed SHA-256. `--report FILE`
compares with the `sha256` of each `files[]` entry of a JSON report as well
(or instead, with `--no-manifest`); when both are read, a path listed in only
one of them, or with two different digests, is `INCONSISTENT`. `--strict` also
fails on anything in `DIR` that neither lists (the manifest and the report
themselves excepted): a file, and also a symbolic link, a special file or a
directory too deep to search, each shown with a note saying what it is. A
directory that cannot be listed is an `ERROR` line, and the other lines are
still printed. A manifest written by `sha256sum` for a name with a backslash or
a line break (a line that starts with `\`) is read as `sha256sum -c` reads it.

```bash
lazare verify recovered
lazare verify recovered --report report.json --strict
lazare verify recovered --json > verify.ndjson
```

Problems are printed one per line (`FAILED`, `MISSING`, `INCONSISTENT`,
`UNLISTED`, `ERROR`) and a summary line ends the output; `-v` lists the files
that match too, and `--json` writes one JSON object per file and a summary
object. A listed path must stay inside `DIR`: an absolute path, `..` or a
symbolic link anywhere on the way is an `ERROR` and is not opened (on Windows,
so is a backslash, a drive or a name that is not UTF-8). The exit code is 0
when every file matches, 5 when any line is not `OK`, and 1 when there is
nothing to compare with or a list cannot be read (a report that holds one
string longer than 1 MiB is refused as unreadable).

The report of a scan that recovered nothing lists no file. `verify` then says
that there is nothing to check and exits 0; `--strict` still finds files that
do not belong there. An empty `SHA256SUMS` without that report is an error
(exit 1), since a manifest that was cut short looks the same.

## Shell completions and manual pages

Both are generated from the same definitions as `--help`, so they list every
option of this version.

```bash
lazare completions bash > ~/.local/share/bash-completion/completions/lazare
lazare completions zsh > "${fpath[1]}/_lazare"
lazare completions fish > ~/.config/fish/completions/lazare.fish
lazare man | man -l -                       # read lazare(1) now
lazare man --output ~/.local/share/man/man1 # lazare.1, lazare-scan.1, ...
```

`--output` must name an existing directory; each page is written to a
temporary file and renamed into place, replacing a page of the same name.

## Configuration files (`--config`)

Any option can also come from a TOML file given with `--config FILE`, before
or after the command word. The file uses the long option names without their
dashes, so `lazare scan --help` documents every key and its values, and a
value is written as on the command line (`"10s"`, `"2G"`, a list for an option
that takes several):

```toml
no-banner = true                  # global options come first

[scan]                            # one table per command: scan, info, image, signatures, verify, man
mode = "unallocated"
recover = ["metadata", "fragments"]
fragment-max-gap = 32

[scan.reports]                    # optional: a table per help section
json-report = "report.json"
case-number = "2026-0042"
```

```bash
lazare --config case.toml scan disk.img -o recovered
lazare --config case.toml scan disk.img -o recovered --types pdf   # replaces the file's types
```

- **The command line wins.** An option typed on the command line replaces the
  file's value; for a list (`--types`, `--recover`) the whole list is replaced.
  Options the command line does not name keep the file's value.
- **Section tables are checked.** Under `[scan]` an option can be written
  directly or under a table named after its help section in lower case
  (`[scan.input]`, `[scan.volumes]`, `[scan.find]`, `[scan.keep]`,
  `[scan.recovery]`, `[scan.output]`, `[scan.reports]`, `[scan.limits]`,
  `[scan.display]`). The other commands use their own help sections the same
  way, for example `[image.resume]`, `[image.e01]` or `[verify.check]`. An option filed under another
  section, set twice, or unknown is an error.
- **The same checks apply.** Values go through the same parsing and the same
  dependency checks as typed options (`fragment-max-gap` without
  `recover = ["fragments"]` is refused), and every error is a usage error
  (exit 2) that names the file, the key and its line. The tables of the other
  commands are checked for names and shapes too, so a typo in `[image]` is
  found by a `scan` run.
- **One file for every image.** `metadata`, `ntfs-history`, `orphans` and `free-stream`
  need a volume. On an image without one, the file's
  `recover` list does not stop the scan: that pass is left out, and the run
  exits 3 with `METADATA_SKIPPED` or `FREE_STREAM_SKIPPED`. Typed on the
  command line, such a method is refused (exit 1) before anything is written.
- **What it cannot hold:** the image or source (a positional argument),
  `--help`, `--version` and `--config` itself. The old names are not
  accepted in a file; the error gives the new name.
- **Safety switches.** A file may set `force`, `allow-same-device` or
  `allow-external-extents`, but each one it sets prints a
  `CONFIG_SAFETY_OVERRIDE` warning naming the key and its line, so a file from
  someone else cannot turn a safety check off unnoticed.
- **Paths** are relative to the directory Lazare is started in, as on the
  command line. The file is read once, must be UTF-8 and at most 1 MiB.
- **Reports.** The report's `argv` keeps the command line as typed (with the
  `--config` path) and `options` records the values actually used, whether
  they came from the file or the command line. The run summary shows a
  `Config` row.

[`docs/examples/lazare.toml`](examples/lazare.toml) lists every option of
every command with its default, one commented line each, ready to uncomment;
tests check that the file lists each option once, under its own section, and
that every line is valid when set.

## Terminal output and scripting

Everything meant for people goes to **stderr**: the banner, the run
configuration, timestamped log lines (UTC), one live status line, a `[+]` line
per carved file, a results table by type and a summary. **stdout** is reserved
for machine output: `info`, `signatures`, `verify`, `image --json`, `man`,
`completions`, and with `scan --json` one JSON object per finding (NDJSON).

```bash
lazare scan disk.img -o recovered --json -q > findings.ndjson
```

In a pipe or a file there is no banner, colour or status line, unless
`--color always` is given: it turns on the colour and the banner there, never
the status line. `--color auto|always|never`, `--no-color` (and the `NO_COLOR` variable), `--no-banner`,
`-q`, `-v`/`-vv`, `--debug` and `--log-file PATH` change only what is shown,
never what is carved, the reports or the exit status. `lazare info` and
`lazare image` take `-q`, `-v` and `--log-file` too. A log file is refused when
it names the source, a file the run writes, or a path on the device being read
(unless `--allow-same-device`). A new log file is created readable by its
owner only (mode 0600 on Unix); an existing one is appended to and keeps its
mode; a symbolic link at the path is refused, not followed. The banner is drawn with
block characters on terminals known to render them and as ASCII elsewhere.
The full layout is in [Terminal output](UI.md).

## Exit codes

Exit codes are part of the CLI contract and are stable across releases.

| Code | Meaning | Report |
|---|---|---|
| `0` | Success: every planned region was scanned and no limit was hit. An image with no filesystem at all, scanned whole in `auto` or `raw` mode, is a success with the note `NO_FILESYSTEM_FOUND`. | Complete |
| `1` | Runtime error (I/O, no filesystem in `unallocated` mode, `info` with no filesystem or partition table, no volume for a typed `--recover metadata`, `ntfs-history`, `orphans` or `free-stream`, invalid image, a `--log-file` that could not be written to the end). | Partial, when files were written before the error (`SCAN_FAILED`) or `--on-read-error abort` ended the scan (`READ_ABORTED`) |
| `2` | Invalid command line. | None |
| `3` | **Finished but incomplete**: a region was skipped or a limit was reached. `warnings[]` says which. | Complete for what was scanned |
| `4` | Interrupted by the first Ctrl-C (SIGINT): the run stops cooperatively and keeps the files written until then. Complete files are written while the carve goes on, truncated ones at the end; the `INTERRUPTED` warning says how many carved files were not written. | Partial, `interrupted: true` |
| `5` | A hash mismatch: `lazare verify` found a file missing, changed, unlisted under `--strict`, or listed inconsistently; `lazare image` found that an E01 source's data differs from its stored hash. | None |
| `130` | A second Ctrl-C: the current output batch finishes, temporary files are removed and the partial report is written. A third Ctrl-C exits at once without a report and may leave `*.tmp*` files. | Partial |

A stop that arrives while a very large E01 is still opening has scanned
nothing, so no report is written; the exit code is that of the stop.

## Recipes

Recover only documents and databases from partition 2:

```bash
lazare scan disk.img -o docs --partition 2 --types pdf,docx,xlsx,sqlite
```

Compare unallocated and whole-image results:

```bash
lazare scan disk.img -o out-unalloc --json-report unalloc.json
lazare scan disk.img -o out-raw --mode raw --no-fs --json-report raw.json
```

Scan an E01 set read from another directory, with a case record:

```bash
lazare scan /cases/2026-041/disk.E01 -o /work/recovered \
  --case-number 2026-041 --examiner "J. Doe" \
  --manifest --json-report /work/report.json
```

Deep-validate, repair and keep only proven files:

```bash
lazare scan disk.img -o proven --validate decode --repair --verified-only
```

Run discovery once, then try stricter settings without re-reading the image:

```bash
lazare scan big.img -o pass1 --save-session big.session
lazare scan big.img -o pass2 --resume big.session --validate decode --min-score 80
```

Scan an image streamed from another machine:

```bash
ssh evidence-host 'cat /images/disk.img' | lazare scan - -o recovered --spool-dir /work
```

Convert an E01 set to a raw image, keeping holes for zero blocks:

```bash
lazare image evidence.E01 -o evidence.raw --sparse --map evidence.map.json
```

## Reference: all `lazare scan` options

This table is generated from `lazare scan --help` by `bench/render_docs.py`
and checked by the release gate; do not edit it by hand. After changing the
CLI, run `python3 bench/render_docs.py --write --lazare target/release/lazare`.

<!-- BEGIN GENERATED SCAN FLAG TABLE -->
| Option | Default | Meaning |
|---|---|---|
| `--input-format <FORMAT>` | `auto` | Image container |
| `--allow-external-extents` | `off` | Allow VMDK extents outside the descriptor directory (unsafe) |
| `--vhd-sector-bitmap <MODE>` | `ignore` | Dynamic VHD sector bitmap |
| `--max-stdin-bytes <SIZE>` | `0` | Maximum bytes spooled from stdin (0 = unlimited) |
| `--spool-dir <DIR>` | `the system temp directory` | Directory for the stdin spool file (default: the system temp directory) |
| `--on-read-error <POLICY>` | `zero-fill` | What to do when a byte range cannot be read |
| `--hash-image` | `off` | Hash the complete source image (streaming, can be slow) |
| `--mode <SPACE>` | `auto` | Space to scan |
| `--partition <WHICH>` | `all` | Volumes to scan: all, largest or a 1-based partition number |
| `--offset <SIZE>` | `off` | Scan one volume at this byte offset (suffix K/M/G allowed) |
| `--no-fs` | `off` | Do not detect filesystems; scan the image as raw bytes |
| `--no-gaps` | `off` | Do not scan gaps between volumes or partitions without a supported filesystem |
| `--types <TYPES>` | `every type` | File types to look for, comma-separated |
| `--align <ALIGN>` | `none` | Where a header may start |
| `--max-size <SIZE>` | `64M` | Bytes to inspect after a header before giving up |
| `--pdf-eof <RULE>` | `smart` | Which %%EOF ends a PDF |
| `--signatures <FILE>` | `off` | Also carve the user-defined signatures in this TOML file |
| `--save-session <FILE>` | `off` | Save the candidates found by discovery so a later run can skip it |
| `--resume <FILE>` | `off` | Skip discovery and carve the candidates saved by --save-session |
| `--validate <DEPTH>` | `structure` | Validate structure only, or also decode the payload |
| `--min-size <SIZE>` | `256 for a truncated file, any size for a complete one` | Smallest file to write (suffix K/M/G allowed; default: 256 for a truncated file, any size for a complete one) |
| `--min-score <SCORE>` | `50` | Lowest validation score to write (0-100) |
| `--max-truncated-size <SIZE>` | `16M` | Largest truncated file to write without --repair (0 = unlimited) |
| `--complete-only` | `off` | Only write files whose footer was found |
| `--verified-only` | `off` | Only write files whose validity is verified |
| `--repair` | `off` | Repair a truncated file when the repair can be proven (PDF xref rebuild, ZIP-based central directory from verified entries, JPEG/PNG cropped to the recovered rows); progressive JPEG and interlaced PNG stay partial |
| `--no-repair-rescore` | `off` | Score a repaired file on the carved bytes, not the repaired ones |
| `--dedupe-hashes` | `off` | Drop later files with an identical SHA-256 |
| `--keep-nested` | `off` | Keep images and PDFs embedded inside a complete carved container |
| `--recover <METHODS>` | `off` | Recovery methods beyond header/footer carving, comma-separated or repeated |
| `--history-sources <SOURCES>` | `all` | NTFS history sources read by --recover ntfs-history, comma-separated |
| `--fragment-max-gap <CLUSTERS>` | `16` | Largest gap between two fragments, in clusters (--recover fragments) |
| `--fragment-max-candidates <N>` | `1024` | Most candidate joins evaluated (--recover fragments) |
| `--fragment-time-limit <DURATION>` | `5m` | Wall-clock limit for joining fragments, 1ms to 10m (--recover fragments, images, index) |
| `--fragment-max-pieces <N>` | `2` | Most fragments joined into one PNG; above 2 needs --validate decode (--recover fragments) |
| `--output <DIR>` | `required` | Directory for the carved files (must be empty unless --force) |
| `--force` | `off` | Allow writing into a non-empty output directory |
| `--allow-same-device` | `off` | Allow outputs on the device being recovered (they can overwrite deleted data) |
| `--manifest` | `off` | Write SHA256SUMS for the carved files |
| `--sync <WHEN>` | `batch` | When carved files are flushed to disk |
| `--max-output <SIZE>` | `4G` | Most bytes written by one scan (0 = unlimited) |
| `--json` | `off` | Print one JSON object per finding on stdout (NDJSON); the display stays on stderr |
| `--json-report <FILE>` | `off` | Write the JSON report |
| `--csv-report <FILE>` | `off` | Write the CSV report |
| `--html-report <FILE>` | `off` | Write a self-contained HTML report with previews, grouped by camera and date |
| `--report-schema <N>` | `2` | JSON report schema: 2 (current) or 1 (legacy shape) |
| `--report-max-regions <N>` | `4096` | Most detailed regions[] rows before rows of the same state are summarised (0 = unlimited) |
| `--case-number <TEXT>` | `off` | Case number stored in the reports |
| `--examiner <TEXT>` | `off` | Examiner name stored in the reports |
| `--time-budget <DURATION>` | `0` | Stop after this long and write a partial report (0 = no limit) |
| `--max-memory <SIZE>` | `1G` | Memory the scan may hold: the image index and read buffers, volume maps and scan plan first, the rest for carve, join, reassembly and write buffers. Carved files are streamed, not held in RAM; decode checks are bounded by --max-validator-memory instead |
| `--max-candidates <N>` | `1000000` | Most header candidates evaluated |
| `--max-work-per-candidate <SIZE>` | `8 x --max-size, at least 256 MiB` | Bytes analysed and validated for one candidate (0 = unlimited; default: 8 x --max-size, at least 256 MiB) |
| `--max-validator-memory <SIZE>` | `268435456` | Working memory of one decode validator |
| `--max-container-sections <N>` | `1048576` | Maximum sections in one container segment (0 = unlimited) |
| `--threads <N>` | `0` | Worker threads (0 = one per CPU; at most 1024) |
| `--chunk-size <SIZE>` | `4M` | Bytes read per chunk for parallel scanning |
| `--color <WHEN>` | `auto` | When to use colour (`NO_COLOR` is honoured) |
| `--quiet` | `off` | Print only findings, warnings and errors |
| `--verbose` | `off` | More detail: -v lists rejected candidates, -vv adds offsets and signature matches |
| `--log-file <FILE>` | `off` | Append a plain-text copy of the run (no colour) to this file |
| `--no-banner` | `off` | Do not print the logo, tagline and disclaimer |
| `--debug` | `off` | Show full error chains and backtraces (implies -vv) |
| `--config <FILE>` | `off` | Read options from a TOML file; an option typed on the command line replaces the file's value |
<!-- END GENERATED SCAN FLAG TABLE -->
