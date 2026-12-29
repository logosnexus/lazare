# TECHNICAL REPORT

## Lazare — A FAT32/NTFS-Aware JPEG/PNG/PDF File Recovery Tool

| | |
|---|---|
| **Tool name** | Lazare |
| **Version** | 0.0.2 (benchmark figures taken from the 0.0.1 run — carving behavior unchanged, see `docs/DECISIONS.md`) |
| **Language** | Rust 2021 |
| **Platforms** | Linux x86_64 (static musl), Windows x86_64 (GNU) |
| **Source** | `$LAZARE` (repository checkout, e.g. `~/lazare`) |
| **Completion date** | 19/11/2026 |

---

## Abstract

Lazare is a command-line tool for recovering deleted files from FAT32 and NTFS disk images. Rather than merely searching for headers and footers, Lazare validates the internal structure of each JPEG, PNG, and PDF candidate, scores its structural quality, and writes only files that pass the threshold. Its core differentiator is the ability to read filesystem allocation metadata — the FAT32 table or NTFS's `$Bitmap` — to restrict scanning to unallocated clusters. The published benchmark uses a single raw image. An additive read-only source layer can also open split raw, E01, VHD, VMDK and stdin inputs without changing that raw path, the benchmark, or its figures.

On a benchmark suite of 4 64 MiB images (FAT32/NTFS, an all-files-deleted scenario and a mixed deleted/kept-files scenario), Lazare in `unallocated` mode correctly recovers **100/100** deleted files with **0 false positives**, achieving precision, recall, and F1 of **100%** under both the exact and usable measures. This is **100 data points on 30 unique files** (30 files × 4 contexts), not n = 100 independent samples: by the 95% Wilson confidence interval, 100/100 gives [96.3%; 100%] and 30/30 gives [88.6%; 100%] — "100%" holds only under the controlled conditions (contiguous files, no fragmentation, no overwriting, clean free space, 512 B FAT32 clusters, 64 MiB images), not as a guarantee for real-world images (see §6.4). In whole-image `raw` scan mode, the tool still achieves 100% recall but produces 20 false positives — exactly equal to the 20 files still kept in the two mixed images — demonstrating the quantitative value of filesystem awareness. The comparison tools Foremost 1.5.7, Scalpel 1.60, and PhotoRec 7.2 achieve usable F1 of 73.44%, 69.17%, and 87.85%, respectively; Lazare achieves 100% under the same conditions.

This report presents the tool's theoretical background, design, experimental methodology, detailed results, evaluation, and limitations.

---

## 1. Introduction

### 1.1. Background

Data recovery is an important problem in digital investigation and data salvage. When a file is deleted on FAT32 or NTFS, its content usually remains in unallocated clusters until it is overwritten. Traditional carving tools search for a file format's signature (magic bytes) and cut data from header to footer. This approach is simple but has three drawbacks:

1. **False positives:** a byte sequence that coincidentally resembles a header may be treated as a file.
2. **False positives from allocated space:** scanning the whole image also recovers files that were never deleted.
3. **Inaccurate file boundaries:** a false footer in embedded data (e.g. an EXIF thumbnail, `%%EOF` inside a PDF stream) can cut the file at the wrong place.

Lazare was built to address these three problems for three common formats — JPEG, PNG, and PDF — on two filesystems, FAT32 and NTFS.

### 1.2. Objectives

- Provide a stable Rust CLI that only reads the source image and supports JPEG/PNG/PDF.
- Detect FAT32/NTFS and accurately extract unallocated regions.
- Validate file structure rather than only matching header/footer.
- Parallel scanning, with JSON/CSV reports and statistics.
- Provide Linux/Windows binaries and a reproducible benchmark suite against Foremost, Scalpel, and PhotoRec.
- Provide documentation and instructions for testing on CFReDS data.

### 1.3. Scope

**In scope:**

- Raw/DD disk images, partition images, superfloppies.
- MBR and GPT.
- FAT32, NTFS.
- JPEG (baseline, progressive, EXIF), PNG, PDF.
- Recovery based on remaining content; original names/paths are not restored.

**Out of scope:**

- EWF2/Ex01, encrypted E01, L01/Lx01, AFF, differencing VHD, ESX/COWD and
  compressed streamOptimized VMDK (classic E01, split raw, fixed/dynamic VHD and
  flat/sparse VMDK are supported read-only; see §6.4 item 10).
- APFS, HFS+, Btrfs. (FAT12/FAT16, exFAT, ext2/3/4 and XFS are read by default, §3.17.)
- Reassembling a fragmented file by content alone beyond the opt-in stages.
  `--recover metadata` (§3.6b) reads the deleted file's NTFS runlist, which
  names every piece. The fragment-recovery stage in §3.6 joins two
  cluster-aligned fragments (up to eight PNG pieces), and the experimental
  `--recover images` stage joins JPEG and PNG files in more pieces.
- Decoding encrypted JPEG/PDF content.
- Graphical user interface.

### 1.4. Related Work and Lazare's Position

Carving methods are classified according to [13] and [16] into the following main branches:

1. **Pure header/footer:** cut from the first signature to the last signature, without inspecting the content. This is the principle behind Foremost [8] and Scalpel [12].
2. **Header + size limit (header/max-size):** add size and candidate-count thresholds to block "coincidentally matching" byte sequences.
3. **Structure/validation-based:** a second step checks the candidate's internal structure. Garfinkel [11] demonstrated that header/footer should be used only to *reject* candidates, that every candidate passing this gate must be re-confirmed by a slower validator, and described Bifragment Gap Carving for two-fragment files; Cohen [15] systematized advanced carving techniques (fragmentation, missing fragments).
4. **Content-based:** use statistical properties of encoded data to identify fragments — for example, matching bit sequences against the Huffman table to recover JPEG images with missing fragments [14].
5. **Filesystem-aware / metadata-assisted:** read the FAT table or `$Bitmap` to scan only unallocated regions, and use deleted-file metadata (MFT, directory entries) when available. This is the direction of metadata-based recovery tools (TSK `fls`/`icat`, `ntfsundelete`) and is where Lazare focuses.

**Feature comparison with reference tools:**

**Table 1.** Feature comparison with reference tools

| Feature | Foremost 1.5.7 | Scalpel 1.60 | PhotoRec 7.2 | TSK / ntfsundelete | Lazare |
|---|---|---|---|---|---|
| Branch (1) header/footer | yes | yes | yes | — | yes |
| Branch (2) max-size/threshold | yes | yes | yes | — | yes |
| Branch (3) structure checking | no (built-in) | no (built-in) | yes (dedicated validator) | metadata-based | yes (JPEG/PNG/PDF) |
| FAT32/NTFS awareness, scan only free regions | no | no | freespace/wholespace (by region) | yes (metadata) | yes (FAT/$Bitmap) |
| Suppress images embedded in PDF files (nested suppression) | no | no | no | no | yes (default) |
| Fully configurable JSON/CSV reports | audit txt | — | text report | raw CLI | schema v2 + JSON/CSV |

Categories (3)–(5) explain the results in §5: Lazare sits in branch 3+5 (structure checking *and* filesystem awareness), while Foremost/Scalpel sit in branch 1 and PhotoRec in branch 3 but scans the entire space.

---

## 2. Theoretical Background

### 2.1. File carving

File carving is the process of reconstructing files from raw data without relying on filesystem metadata. Two main families of methods:

- **Header/footer carving:** find the opening signature, then the closing signature. Fast but prone to boundary errors.
- **Structure-based carving:** parse the format to determine the endpoint and validity precisely.

Lazare uses a hybrid approach: locate headers with high-speed byte searching, then run a structural parser on each candidate. The parser both determines the real footer and assigns a confidence score.

### 2.2. FAT32

FAT32 consists of the following main regions:

**Table 2.** Main regions of FAT32

| Region | Contents |
|---|---|
| Reserved | Boot sector (BPB), typically 32 sectors |
| FAT #1, FAT #2 | Cluster linkage table, 32 bits per entry |
| Data | Clusters containing data and directories |

Lazare reads the BPB fields at offsets `0x0B`–`0x2F`: bytes/sector, sectors/cluster, reserved sectors, number of FAT tables, total sectors, FAT size, root cluster. Then:

1. Compute `cluster_size = bytes_per_sector × sectors_per_cluster`.
2. Determine that the data region begins after `reserved + num_fats × fat_size`.
3. Read the first FAT table with `(total_clusters + 2) × 4` bytes.
4. Iterate over clusters starting from 2; entry `0` denotes a free cluster.
5. Merge consecutive free clusters into **physical extents**.

Carving does not read directory entries, does not restore filenames, and does not rely on the deleted file's FAT chain (which is erased when the file is deleted). `--recover metadata` reads the directory entries.

### 2.3. NTFS

NTFS stores metadata in MFT (Master File Table) records. Lazare:

1. Reads the boot sector, obtaining bytes/sector, sectors/cluster, total sectors, `$MFT` LCN, clusters per MFT record.
2. Reads MFT record 0, applying the **update sequence array fixup** to restore the last sector.
3. Parses the unnamed `$DATA` attribute of `$MFT` to obtain its runlist.
4. Reads MFT record 6 (`$Bitmap`) via the runlist, whether resident or non-resident.
5. Each bit in `$Bitmap` corresponds to a cluster: `1` = allocated, `0` = free.
6. Merges consecutive free clusters into extents.

`$Bitmap` is NTFS's authoritative source of allocation information, more suitable than inferring from file sizes or directory entries.

### 2.4. JPEG

A JPEG is a sequence of markers:

```text
FF D8 (SOI) → segments → FF DA (SOS) → entropy-coded data → FF D9 (EOI)
```

Points to handle:

- **Marker stuffing:** in entropy data, `FF 00` represents the byte `FF`, not a marker.
- **Restart markers:** `FF D0`–`FF D7` appear in entropy data.
- **Progressive JPEG:** has multiple DHT/DQT/SOS pairs; must not stop at the first SOS.
- **EXIF thumbnails:** the embedded image has its own SOI/EOI; looking only for the first `FF D9` truncates the main image.
- **SOF:** gives the image dimensions; must appear before EOI.

Lazare walks the markers sequentially, skips entropy data correctly, and confirms SOF/SOS before accepting EOI.

### 2.5. PNG

PNG starts with a fixed 8-byte signature:

```text
89 50 4E 47 0D 0A 1A 0A
```

Each chunk:

```text
[4 byte length][4 byte type][length byte data][4 byte CRC-32]
```

Required chunks:

- `IHDR`: the first chunk, containing dimensions, bit depth, color type, compression, filter, interlace.
- `IDAT`: compressed image data.
- `IEND`: the final chunk, length = 0.

Lazare checks chunk ordering, IHDR validity, the presence of PLTE for indexed images, and each chunk's CRC-32. A bad CRC does not immediately reject the file but incurs a score penalty, since partial overwriting may damage only one chunk.

### 2.6. PDF

A PDF consists of a `%PDF-1.x` header, objects, an xref table or xref stream, a trailer, and a `startxref` pointing to the xref. A file may have multiple **incremental updates**, each ending with a `%%EOF`.

Challenges:

- `%%EOF` may appear inside a stream or comment.
- Multiple `%%EOF` markers in a multi-revision file; the last revision must be chosen.
- `startxref` must point to a valid `xref` or object stream.
- A `%PDF-` header may appear inside other file content.

Lazare counts objects, checks `/Root`, finds `startxref` near `%%EOF`, and validates the target. `smart` mode selects the last `%%EOF` with a valid `startxref`; if there is none, it selects the last `%%EOF`. Decode mode additionally runs the bounded structural validator described in §3.4.1: it follows classic xref tables and xref streams, verifies object headers, the catalog reference, `/Size`, `/Prev` and `/Encrypt`, and checks direct stream lengths against `endstream`. It does not render page content.

---

## 3. System Design

### 3.1. Overall architecture

```text
┌─────────────────────────────────────────────────────────────┐
│                        lazare CLI                           │
│  info            scan             signatures                │
└───────────────┬──────────────────────────┬──────────────────┘
                │                          │
                ▼                          ▼
┌──────────────────────────┐   ┌──────────────────────────────┐
│  fs::detect              │   │  scan::run_scan              │
│  - superfloppy           │   │  - select extents            │
│  - MBR / GPT             │   │  - split tasks, parallel scan│
│  - FAT32 / NTFS probe    │   │  - carve + validate          │
│  - free extents          │   │  - filter, write files, stats│
└──────────────┬───────────┘   └──────────────┬───────────────┘
               │                              │
               ▼                              ▼
┌──────────────────────────┐   ┌──────────────────────────────┐
│ fs/fat32.rs  fs/ntfs.rs  │   │ signatures/jpeg|png|pdf.rs   │
│ read FAT / $Bitmap       │   │ parser + score + repair      │
└──────────────────────────┘   └──────────────────────────────┘
```

Modules:

**Table 3.** Lazare modules

| File | Responsibility |
|---|---|
| `src/main.rs` | Entry point, error handling, and exit code |
| `src/cli.rs` | clap definitions, option validation, invokes `info`/`scan` |
| `src/io.rs` | `ImageSource` trait and the default read-only `RawFile` |
| `src/image/*` | Read-only split raw, E01, VHD, VMDK and stdin sources; `open_image()` selection |
| `src/fs/mod.rs` | Filesystem detection, MBR/GPT, `FsInfo`, print information |
| `src/fs/fat32.rs` | Parse BPB, FAT, create free extents |
| `src/fs/ntfs.rs` | Parse boot sector, MFT, runlist, `$Bitmap` |
| `src/scan.rs` | Parallel scan engine, carving, filtering, nested suppression, reporting |
| `src/signatures/*` | Per-format parsers and validators |
| `src/report.rs` | JSON/CSV output |
| `src/util.rs` | File reading, extents, SHA-256, size parsing |

### 3.2. Filesystem detection

Order:

1. If `--offset` is present, probe that offset directly.
2. Probe offset 0 (superfloppy or single-partition image).
3. Read the MBR; if partition type `0xEE` is present, try GPT first.
4. For each partition, probe NTFS, FAT32, exFAT and FAT12/16, and a backup boot sector when the primary one identifies nothing.
5. If `--partition` is not specified, select **all** valid volumes and also scan
   gaps/unsupported partitions; `--partition largest --no-gaps`
   restores the 0.0.1 behavior of selecting the largest volume.
6. If nothing is found and filesystem mode is not required, fall back to a raw scan.

The FAT32 probe relies on:

- Signature `0x55AA` at offset 510;
- String `FAT32` at offset `0x52`, or characteristic BPB fields (`sectors_per_cluster != 0`, `reserved != 0`, `root_entries = 0`, `total16 = 0`, `fat_size32 > 0`).

The NTFS probe relies on the string `NTFS` at offset 3 and the `0x55AA` signature.

### 3.3. Extent-based scanning

For each extent `[start, end)`, the engine splits it into tasks of size `--chunk-size` (default 4 MiB). Each task reads an extra 16 bytes to catch headers straddling a boundary. Tasks run in parallel via Rayon.

Each candidate stores:

```text
offset       : absolute header position
extent_end   : end of the containing extent
kind         : JPEG / PNG / PDF
```

The `extent_end` limit prevents the parser from reading into allocated clusters. This is important: a deleted file in free space may be truncated if the next cluster is allocated; Lazare records a truncated file rather than mixing in another file's data.

### 3.4. Carving and buffer escalation

For each candidate:

1. Read up to `min(extent_end - offset, --max-size)`, starting at 1 MiB.
2. Invoke the parser.
3. If the parser returns `Need::More`, double the buffer (up to 64 times) and retry.
4. If the parser returns `Analyzed`, check the score, size, and `--complete-only`.
5. If the parser returns `Reject`, discard the candidate.

This mechanism avoids reading the full 64 MiB for every small candidate while still handling large files.

Work and retained memory are bounded independently of the image. Before a carve
buffer is allocated or grown, the scanner reserves its bytes from a shared
`--max-memory` budget; fragment-recovery join buffers and accepted stitches use the same
budget. Carved results are descriptors rather than retained carved bytes, so
cumulative output can exceed the budget. A shared counter stops candidate
collection as soon as `--max-candidates` (default 1,000,000) is exceeded, and
`--time-budget` aborts after the configured wall-clock budget. The
62,169-output measurement attributes ≈174 MiB peak RSS to the retained
descriptors and scanner state without a report. `--max-memory` is not a
process-RSS cap: carve buffers and fragment-recovery stitch buffers are charged, while
retained descriptors, the E01 chunk table, the per-thread inflate buffers,
JPEG/PDF decoder internals and the JSON report are not fully instrumented.
The resource-limit work also caps the E01 chunk cache at 256 KiB as well as eight chunks, so a
4 MiB-chunk image no longer retains 8 × 4 MiB: the measured single-threaded
peak fell from 57.7 to 24.9 MiB, while real 32 KiB chunks keep the historical
8 × 32 KiB working set and read shape.

The scanner rework made candidate discovery one pass and made output durability explicit. The
scanner reads each chunk once, counts every plausible header and keeps the
first bounded hit list per task (at most 4,096 entries, reserved in
`MemoryBudget`); quotas are still assigned in task order after the parallel
pass, so `--max-candidates` selection and `--threads` determinism are unchanged.
Only a task whose quota exceeds its stored list is re-read. On the A.5 dense
fixture the chunk reads fall from 504.0 to 252.0 MiB; the residual small reads
are validator/write-stage re-reads of each candidate. `--sync {each,batch,none}`
selects the output policy: on Linux `batch` (the default after §9 Q14) stages
up to 1,024 temporary files (64 once they hold 64 MiB), issues one `syncfs` on
the output file system, renames the batch, then flushes each touched directory
once; non-Linux keeps one `fsync` per file before the renames, 64 files at a
time. `each` keeps the
historical flush-before-rename order for every file and `none` is an explicit
opt-out. A crash can therefore lose only un-renamed batch temporaries, never
publish a short renamed output. The manifest and atomic report share the same
`publish_file` and policy. Directories are created once per distinct parent,
POSIX `rename` replaces the destination without a preceding
`exists()`/`remove_file()`, and a failed temporary-file cleanup emits
`OUTPUT_CLEANUP_FAILED`. On the A.5 fixture `--sync each` issues 3,000 data
fsyncs, the Linux default replaces them with one `syncfs` per batch,
and `--sync none` issues 0.
`mkdir` falls from 3,001 to 2 calls and `statx` from 6,005 to 6; on ext4 the
four-worker batch flush takes 2.4 s versus 5.8 s for the serial mechanism. The
output tree, manifest bytes and report rows are byte-identical across `each`,
`batch` and `none`, and `--threads 1/2/8` select the same files.

A later change fixed the measurement and paid the batch durability point once. The
benchmark records the work directory's file system as `workdir_fs`; a durable
scenario on tmpfs, ramfs or an overlay is refused with exit 2 because those
file systems do not pay for fsync, while an explicit `--sync none` is still
timed and labelled. On ext4 the full raw scan now costs ≈ 1.29× `--sync none`
(0.280 s vs 0.216 s, nine reps, one thread) instead of 3.2× with per-file
fsync (0.694 s), with the same 254-file digest. One `syncfs` per batch flushes
the whole file system, including unrelated dirty data and the previous run's
deletions; that is accepted for an acquisition tool, and the data → rename →
directory order and the manifest's own fsync are unchanged. Non-Linux builds
keep the per-file flush; XFS, btrfs and NFS were not measured.

A later change removed the predictable temporary name from the write path. Every
temporary file — carved output, `SHA256SUMS` manifest and JSON report — is now
created as `<name>.tmp<pid>-<16 hex>` with an OS-seeded random suffix and
opened with `O_CREAT|O_EXCL`, so a symlink or file planted at a guessed name
is refused rather than followed or truncated; a collision retries a fresh
name. The final `rename` still replaces the destination atomically. When the
output directory is group- or world-writable (`mode & 0o022`), the report
carries the non-fatal `OUTPUT_DIR_INSECURE` warning naming the mode but the
run continues: the fix removes the follow race, it does not make
a shared directory a trusted store. A directory the run creates itself, and any
missing parent, is made owner-only, with mode `0700` before the umask, so a
default run under the user-private-group `umask 002` does not warn about its
own directory and another local user cannot list it; an existing directory
keeps its mode.

The report stays the index of evidence when the output media fills.
Every successful rename is recorded before a later write, rename or directory
flush fails; only the failed item's temporary and the unpublished remainder of
that batch are removed. The run then writes the report listing exactly the
files that exist, adds the incomplete `OUTPUT_WRITE_FAILED` warning and exits
3. `SHA256SUMS`, when requested, is written best-effort for the same files; if
the manifest itself cannot be written, a second `OUTPUT_WRITE_FAILED` message
says why. Already-published evidence is never deleted. The free-stream and
metadata passes treat a file they cannot write in the same way. Exit 1 remains
for a run whose report cannot be written. On a 6 MiB tmpfs the fixed build
publishes 122 files, exits 3, lists those 122 files in the report, writes the
manifest and leaves no `.tmp` file.

`--validate decode` uses format-specific validators. For PNG, the validator
checks the expected filtered-scanline size derived from IHDR against
`--max-validator-memory` (default 256 MiB) as soon as IHDR is available. If the
declared image exceeds that bound, the candidate is downgraded to
`validation=partial` before any IDAT data is inflated. Otherwise, IDAT payloads
are inflated incrementally through `flate2::Decompress` into a fixed 64 KiB
buffer; filter bytes are checked as rows arrive, Adam7 passes are tracked
without an offset vector, and the output length must equal the declared size
exactly. The full compressed IDAT payload, decoded image and row-offset vector
are never materialized. JPEG and PDF use their own bounded checks and are not
covered by the PNG-specific inflation bound; neither renders payload content.
The PNG/PDF zlib back-end chosen by `flate2` is recorded in
`tool_info.inflate_backend`. On a corrupt stream the cut is the decoder's
first error, so that end is back-end-dependent; a test pins the current
`miniz_oxide` answer instead of hiding it.

The resource-limit work made the measured PDF validator paths linear and put the
PDF, ZIP-family, MP4, RAR and repair loops under a deterministic per-candidate work
budget. The JPEG, PNG and SQLite analyzers and validators, and the index-guided
reassembly `judge` step, are charged for each pass over their bytes;
decoded JPEG and PNG pixels are bounded by `--max-validator-memory` and the JPEG
preflight instead. A meter charges xref merging, token scans, decoded object-stream bytes
and repair revalidation; when `--max-work-per-candidate` is exhausted the
candidate ends as `CARVEOUT WorkLimit`, which becomes the coded `WORK_LIMIT`
warning, a partial report and exit 3 (the default 256 MiB budget is unchanged).
Merged xref sections are deduplicated through a set and lookup map, the first
and last ` obj` and the last `endstream` positions are computed once, repair
object offsets are sorted and binary-searched, and a validation-wide
object-stream cache is bounded by `--max-validator-memory`. On the measured
fixtures a 256,000-object decode fell from 27.9 to 0.30 s, and 400,000-token
`endobj` / `stream` floods from 156.1 / 30.6 s to 0.039 / 0.104 s; a
1,000,000-token flood completes in 0.087 s by default or stops with
`WORK_LIMIT` in 0.036 s at a 4 MiB budget. P13f and P14 measured linear and
were left unchanged.

#### 3.4.1. Validity labels (ADR-H1)

Every file record carries an authoritative `validity` field and a `checks[]`
array whose entries are `{name, ok, note}`; `ok` is `true`, `false` or `null`
(not performed or unsupported). The legacy `validation`, `status`, `source`
and score fields keep their historical meanings and are not altered by this
model:

| `validity` | Legacy `validation` | Legacy `status` | Meaning |
|---|---|---|---|
| `verified` | `decoded` | `complete` | every mandatory check for the type was implemented and passed |
| `structural` | `structure` or `unverified`, or `decoded` with an open check | `complete` | structure parses; content, or a part of the file, not checked |
| `suspect` | `partial` | `complete` | footer/structure found but at least one integrity check failed; the file is still written |
| `partial` | `partial` | `truncated` | truncated, salvaged or prefix-only |
| `repaired` | `partial`/`decoded` | `repaired` | repair applied and the result re-validates |

For a PDF row whose `validity` is `verified`, `validity_reason` is
`decoded_object_graph`: the object graph, xref and page tree verified, not the
rendered page content. The report still carries the explicit check note
"page content was not rendered"; other formats keep `validator_passed`.
A PDF that passes every check but has a part that was not checked is
`structural` with `validation: decoded`, and `validity_reason` is
`not_checked:` and the name of the open check (`ok: null`): `linearization` for
the hint tables of a linearized file, `startxref_target` for a cross-reference
offset that points at white space before its section, `xref_entries` for
objects that are listed as in use at offset 0. Some writers mark deleted
objects that way. Readers take them for missing, and whether the file refers to
one of them is not checked. A linearization dictionary whose `/L` is not the
file's length counts for nothing, as in a reader. The JPEG seam check
(`content_continuity`) may stay open without lowering the label: it is a
heuristic that needs a large image.

A `repaired` row is produced only after the rebuilt bytes pass the deep
validator (§3.8); an unvalidated suffix is not represented by this label. The
optional `sha256_original` field records the source bytes when repair changed
the output, so the repaired and original hashes remain distinguishable. A
validated PNG/JPEG crop additionally records `repair_validated`,
`recovered_rows`, `total_rows` and `recovered_fraction`.
Only `verified` may be presented as complete or verified in a summary, count,
console line or benchmark. Default `--validate structure` output is therefore
`structural` and is printed as **content not checked**, even when its legacy
status is `complete` and its score is 100. `validated_bytes` counts only bytes
verified contiguously from offset zero; it is zero when no content check ran.
For PNG, every chunk-CRC mismatch adds a `chunk_crc` check naming the chunk
type and byte offset and sets `validation=partial`/`validity=suspect` without
changing the score or suppressing the file. Decode mode recomputes all CRCs
and reports the contiguous prefix ending at the last good chunk; structure
mode reports zero decoded bytes. For JPEG, unsupported strict-scan variants
are `unverified`/`structural`; a baseline tail swap between files with
identical headers can still be self-consistent and receive `verified`. The
measured residual rate and confidence interval are disclosed in
`docs/baseline/jpeg_splice_v0.0.2.txt`. An output intersecting an
unreadable source range is at best `suspect` and carries
`overlaps_unreadable_region: false`.

For PDF decode mode, the validator records `startxref_target`, `xref_entries`,
`xref_stream`, `stream_length`, `prev_chain`, `xref_size`, `encrypt` and
`root_catalog` checks. Every implemented check passing gives `verified`; a
mismatch gives `suspect` with the failing check named, and the file is still
written with its historical score. A check that is unsupported or exceeds the
validator budget is recorded with `ok: null` and gives `structural`, not
`suspect`; the compressed catalog path resolves `/ObjStm` entries. Because the
checks visit scattered offsets rather than a contiguous decoded payload,
`validated_bytes` remains zero for PDF even when `validation=decoded`. The
10-file PDF corpus all reached `verified`/100 with no suspect result. External
`qpdf`/`pdftoppm` oracles were unavailable, so that control matrix is SKIPPED;
`pypdf` 6.9.2 opened generated PDF fixtures and was used as a
non-strict oracle for a real corpus PDF cut at 70%; `qpdf`/`pdftoppm` remain
unavailable.

### 3.5. Scoring

Scores are used to filter junk candidates. The default threshold is 50.

**JPEG:**

**Table 4.** JPEG structure-check scoring scale

| Status | Score |
|---|---:|
| Complete, with SOF + SOS + EOI | 100 |
| Truncated but with SOF + SOS | 60 |
| Truncated, SOF only | 35 |
| Truncated, no SOF yet | 10 |

**PNG:**

**Table 5.** PNG structure-check scoring scale

| Status | Score |
|---|---:|
| Complete | 100 − 15 × number of chunks with bad CRC (max 45) |
| Truncated, with IHDR + IDAT | 60 |
| Truncated, IHDR only | 40 |
| Truncated, no IHDR yet | 10 |

**PDF:**

**Table 6.** PDF structure-check scoring scale

| Component | Score |
|---|---:|
| Base score when objects are present | 60 |
| `startxref` points to valid xref/object | +20 |
| `startxref` present but target invalid | +5 |
| `/Root` present | +10 |
| xref or `/XRef` present in the chosen revision | +10 |
| Truncated PDF with objects | 60 (+5 if xref present) |

### 3.6. Bounded bifragment gap carving

Bifragment Gap Carving (BGC) is available as an opt-in stage enabled by
`--recover fragments`. It is not part of the default scan and was not used for
the published benchmark. The stage works only inside a detected volume (tested
on FAT32 and NTFS), where cluster boundaries supply the fragment geometry. A header
candidate is treated as the first fragment; a later cluster-aligned offset is
treated as the start of the second fragment, which ends at a format footer.
Reads are confined to scanned extents.

The stage first classifies heads. A contiguous, gap-free carve is left alone;
a truncated carve, a carve with filler inside it, or a PDF carve with more than
one `%%EOF` is deep-probed even if the normal validator accepts it. Footer
indexing is deferred until a head needs a join, so ordinary intact images do
not pay for the fragment search. For each head, filler/header markers are
classified once per cluster with bounded block reads; candidate joins are then
ranked by unexplained gap, strength of filler/header evidence, gap size and
tail position. Joins with
a head ending in filler or a tail beginning in filler are rejected, except for
the head's own first cluster and short zero-padded tails used by compact
fixtures. At most 32 joins per head and 16 validated alternatives are examined.

`--fragment-max-candidates` is the authoritative work-unit budget for both head
probes and join attempts. Reaching it emits `FRAGMENT_CANDIDATE_LIMIT` and exits
3 deterministically. The PNG chunk-CRC check of heads that look complete has an
allowance of the same size, counted apart so that clean PNGs do not use up the
joins' units; reaching it emits the same warning. `--fragment-time-limit` is a wall-clock safety net; reaching
it emits `FRAGMENT_TIME_LIMIT`, sets `nondeterministic_stop: true`, and also
exits 3. It is reached as well when it ends the search for a head's joins
before any join is tried, and it is one limit for fragment recovery and
`--recover images` together (image reassembly stopped by it also emits
`IMAGE_REASSEMBLY_LIMIT`). Both paths write a partial report. Every probe and join is inside the
panic boundary and the validator memory and work budgets.

A cost bound limits the stage without changing a single join. The footer index
keeps only the earliest `min(4 × max-frag-candidates, 8192)` hits per type while
scanning, charges them to `--max-memory`, and stops once every type is full or
the remaining volume is past every head's usable window. The per-tail
plausibility probe is cached once per cluster from the same 64-byte block read
that classifies filler and headers, so it costs no extra syscall; the filler
join pool keeps the best joins in an exact bounded heap and prunes a tail once
its monotone unexplained gap can no longer enter. The kept-file gap sample and
the multi-footer probe are capped and stop-checked. On the A.5 probes the footer
peak is flat at 92–93 MiB across 192/384/768 MiB (was 158/287/541), the 192 MiB
tail-probe case finishes in ≈1.3 s with no warning (was 41.7 s and
`FRAGMENT_TIME_LIMIT`), and the sparse P4 case is 1.3/2.0/3.2/5.7 s at
1/2/4/8 GiB (was 3.7/6.0/11.9/23.5 s with the limit hit at 2 GiB and above).
The fragment-recovery fixtures and `scripts/h17_gap_matrix.py` return byte-identical
joins and hashes before and after.

A join is emitted only when the authoritative `validity` is `verified`; the
stage-1 lexical PDF exception is no longer accepted. Join buffers and accepted
stitches are charged to the same `--max-memory` budget, so budget exhaustion
aborts the scan instead of silently continuing. Identical join-vs-join bytes
are always collapsed; `--dedupe-hashes` additionally collapses a join that
duplicates an earlier contiguous carve. Each accepted record has
`source="joined"`, exactly two `fragments[]` entries, a `checks` count, a
`confidence` score and an `alternatives` count. These JSON fields are optional
and omitted when fragment recovery is off. Schema 1 strips `alternatives`; CSV appends
it as an empty trailing column for non-stitches.

A bounded PNG exception applies under `--validate decode`. When a PNG head
ends inside a chunk, the scanner tests cluster-aligned `(cut, gap)` candidates
whose chunk CRC-32 matches a suffix at the candidate tail. This is only a
candidate oracle: the resulting bytes still have to pass the ordinary deep
decode validator. A unique solution keeps `validity="verified"` and gains
`join` provenance (`method`, `cut`, `tail_start`, `gap_clusters`, `unique`). Two
or more distinct solutions are emitted once with `unique=false`,
`validity="suspect"`, `validity_reason="ambiguous_png_crc_join"` and the full
`join_alternatives[]` list; no geometry is guessed. The oracle is opt-in and
never reads allocated clusters in unallocated/auto mode. Schema 1 strips both
fields; CSV columns are unchanged. Bounded warnings are
`FRAGMENT_RECOVERY_SKIPPED`, `FRAGMENT_FOOTER_SCAN_FAILED`,
`FRAGMENT_CANDIDATE_LIMIT` and `FRAGMENT_TIME_LIMIT`.

**Update, 2026-12-25.** The cost bound described above still let the stage read
most of a large volume. It classified the clusters from the start of the volume
to the end of a head's extent, once for every extent with a head, and searched
all free space within two `--max-size` of a head for footers. On a 26 GB NTFS
image whose 48 heads lie in extents of 8 KiB (median) that took 15 to 25 s per
head, so `--fragment-time-limit` ended the stage after the first one. Now only
the clusters that a head can be joined to are read, each once, and footers are
searched only in the head's own extent. The joins of a head are found by
visiting every tail once instead of once per footer behind it. On that image
the stage tries every head within the default limits: a run with
`--recover metadata,fragments` from a saved header search takes 3.8 s, exits 0
and has `nondeterministic_stop: false`. The joins and their order are the same:
the old and the new search gave the same list for 60,000 random layouts, and
the benchmark's 36 images give the same files.

The stage also goes from head to head now, in image order, instead of probing
all heads, then indexing the footers of all types, then joining. The bound of
`min(4 × max-frag-candidates, 8192)` footers per type holds for the footers
behind one head. It used to hold for the image: on a 476 GB image the JPEG list
was full at 1.37 GB, and no JPEG head behind that was joined. When
`--fragment-max-candidates` is reached, the heads in front have been tried
completely, and the ones behind have not. The time limit is 5 minutes instead
of 5 s, so that the work units are what ends the stage: 1,024 of them take 30 s
on the 26 GB image scanned as one extent.

**Update, 2026-12-19.** `FRAGMENT_RECOVERY_SKIPPED` and
`INDEX_REASSEMBLY_SKIPPED` now put a run in the exit-3 incomplete set: the
method the examiner asked for did not run.

**Update, 2026-12-16.** Fragment recovery now joins every supported type, not only
JPEG, PNG and PDF, and the statements above that name those three describe the
earlier build; they are not edited. A stitch of a ZIP, DOCX, XLSX, PPTX, RAR or
SQLite file is `verified` as before; an MP4 stitch is `structural` and is
written only when the NAL units of the video samples behind the junction check
out. `join.method` gains `sqlite_page_walk` and `mp4_nal_walk`, and a second
stitch of a SQLite or MP4 head that also passes makes the first `suspect`,
with `join_alternatives[]` and the check `sqlite_join_ambiguous` or
`mp4_join_ambiguous`. `--verified-only` is applied again after fragment recovery. A sweep
of every cut of the test fixtures (1,253 scans) found no wrong stitch and
none when a cluster of the tail was missing. The S12 and D1 figures below
are not repeated for the new types: they are not part of the frozen benchmark.

The S12 acceptance case is an interleaved `[A1][B1][A2][B2]` FAT32 layout.
Generated fixtures for JPEG, PNG and PDF recover the source files byte-exactly,
including the PDF trailing line ending. The separate D1-style development
profile in `bench/results/d1_fragment_profile.json` measured recall 4/6 =
66.7% (Wilson 95% [30.0%, 90.3%]), splice rate 0/4 = 0% (Wilson 95% [0%,
49.0%]) and junk false positives 0/24 = 0% (Wilson 95% [0%, 13.8%]). X15
additionally recalled 3/3 larger real files with zero bait stitches, identical
plain and fragment-recovery outputs and no ordinary-image `FRAGMENT_*` warning; `--threads 1`
matched the default. These are development measurements, not lockbox results or
published benchmark claims. They cover two-fragment joins only; the
n-piece image stage and the NTFS runlist path were not measured here.

### 3.6a. Opt-in free-space stream

`--recover free-stream` adds a second scan pass over the free extents of each
selected volume. The extents of a volume are concatenated in ascending physical order into
a read-only logical stream; the scanner sees only that stream, so allocated
clusters are never read by the pass. The stream stores the prefix-sum start of
each extent and locates a logical offset with a stateless binary search, so a
read does not rescan earlier extents and the lookup stays correct for
non-monotonic reads from parallel workers. Only files whose fragments
appear in ascending LBA order can be recovered this way; backwards-fragmented
files are not supported. The flag is rejected with `--no-fs` and `--mode
allocated`.

Results from the second pass are deduplicated against the normal pass by
SHA-256. An accepted row has `source="free-stream"` and physical `fragments[]`
translated back to free extents; the report adds `options.free_stream: true`
and a bounded `FREE_STREAM` warning. No default output field, CSV column,
output filename or benchmark metric changes when the flag is absent.

The second pass shares the run's limits and write path: it may write
only what is left of `--max-output` (an `OUTPUT_LIMIT` warning and exit 3 when
results were left out), keeps its scratch files in a hidden directory inside
`-o` and moves accepted files into place with the same atomic, symlink-safe
rename as the normal pass, and its files are listed in `SHA256SUMS` when
`--manifest` is on. The volume-level stages (`fragments`, `images`, `index`)
run once, in the normal pass; the second pass does not report them as
skipped.

The acceptance run in `bench/results/h27_free_stream.txt` used 40 synthetic
FAT32 trials per family from the frozen JPEG/PNG corpus with a live allocated
island: 80/80 exact SHA-256 (Wilson 95% lower bound 0.954). The matching
dead-island series produced 0 false `verified` results. The second pass cost
was measured per family and is recorded with the same evidence.

### 3.6b. Opt-in deleted filesystem metadata

`--recover metadata` adds a bounded, opt-in pass over deleted FAT32 directory entries
 and NTFS `$MFT` records. It requires filesystem detection and at
least one selected volume; `--no-fs` and `--mode allocated` are rejected. FAT
directory chains are assumed contiguous from a plausible start cluster, while
NTFS runlists supply exact physical fragments, including signed backward deltas
and sparse runs. Long names are bound to the checksum of the original 8.3 name
(reconstructed from the deletion marker), NTFS update-sequence fixups must
match, and hostile or truncated records are skipped or downgraded. Live FAT
subdirectories are traversed in addition to the root and bounded deleted ones.
Metadata alone never grants `verified`: content validity still comes from the
format validator, and unsupported, overwritten, uninitialized, parent/sequence
inconsistent or partially readable candidates are downgraded. The pass applies
the normal `--types`, score, truncation, complete-only, candidate, memory,
output and time limits; `--verified-only --recover metadata` emits no rows and reports
`METADATA_VERIFIED_ONLY`. A zero `--time-budget` means unlimited here, and a
manifest generated with `--recover metadata` is rewritten after the merge so it covers
metadata-only files too.

A metadata-only row has `source="metadata"`. When an existing carved row starts
at the same offset and holds the same bytes, only the additive fields are
attached and the existing file, hash, path and output bytes are kept; the pass
never changes the normal scan order. Physical `fragments[]` remain in image coordinates;
resident bytes and NTFS sparse runs do not create false physical provenance.
The additive JSON fields are `original_name`, `mtime`, `contiguous_assumed`,
`overwritten_clusters`, `metadata_notes` and `sparse_bytes`; `options.metadata`
is emitted only when the flag is present. Schema 1 strips all six fields and
the CSV header is unchanged. Stable warnings are `METADATA`,
`METADATA_PARSE_FAILED`, `METADATA_UNSUPPORTED`, `METADATA_TIME_LIMIT`,
`METADATA_CANDIDATE_LIMIT`, `METADATA_MEMORY_LIMIT`,
`METADATA_VERIFIED_ONLY`, `METADATA_MFT_SKIPPED`, `METADATA_MFT_LIMIT` and
`METADATA_ORPHAN_LIMIT`.
`METADATA_TIME_LIMIT`, `METADATA_PARSE_FAILED`, `METADATA_MEMORY_LIMIT`,
`METADATA_CANDIDATE_LIMIT`, `METADATA_MFT_SKIPPED`,
`METADATA_MFT_LIMIT` and `METADATA_ORPHAN_LIMIT` are in the exit-3 incomplete
set because they indicate dropped evidence.

A file system keeps the entry of a deleted file long after its clusters went to
other files, so on a used disk most entries lead to nothing. They are not
warnings. The `METADATA` note counts the entries without a usable file by
reason: clusters that other files use now, unsupported features, unreadable
content (which also raises `UNREADABLE_REGION`), damaged content.
`METADATA_PARSE_FAILED` means that the entries of a volume could not be read at
all, or that the analysis of one entry panicked and was contained; it names the
volume or the entry and the reason.

With `--recover ntfs-history`, `options.metadata_history` lists the
sources read (`logfile`, `usn`, `vss`), history rows have `metadata_source`
`ntfs_logfile` or `ntfs_vss` and a `history_source` check, and their notes say
where the record came from (`logfile_dealloc_image`, `logfile_replayed_image`,
`logfile_attribute_only`, `vss_snapshot_copy`) and what was seen
(`mft_record_reused`, `usn_delete_seen`, `usn_name`). The warnings are
`METADATA_HISTORY` (what each source read and added),
`METADATA_HISTORY_LIMIT` (a bound was reached) and
`METADATA_HISTORY_UNREADABLE` (a source could not be read); the last two are
in the exit-3 set.

NTFS record provenance is physical, not index-based. For record `i` the
pass maps byte `i × record_size` through the parsed `$MFT` runlist to the
volume offset of the run that owns it; `offset`, `lba`, the output file name
and the physical fallback all use that mapping. A record in a sparse or
unmapped run gets no physical offset instead of a false one. The scan bound is
`min($MFT data_size / record_size, max_mft_scan_bytes / record_size)`, so a
grown `$MFT` is no longer truncated at `max_entries`; `max_entries` bounds
emitted entries only, as it already did on FAT. Records beyond the byte budget
are counted as unscanned and reported with `METADATA_MFT_LIMIT`; a record with
a `FILE` signature that cannot be read or fails its update-sequence fixup is
counted as skipped and reported with `METADATA_MFT_SKIPPED`. Zeroed or unused
`$MFT` slots are not damage and produce neither warning. The counts are
appended to the existing `METADATA` summary text (`; NTFS $MFT records: X
scanned, Y skipped, Z unscanned`) rather than new JSON keys, so the report
schema and exact-key default-report contract are unchanged. The directories of
FAT, exFAT, ext2/3/4 and XFS that a limit or a read error leaves out, and an ext
journal read only in part, are reported with the same two codes in their own
words.

**Update, 2026-12-16.** The size bounds above changed after a deleted
501,597,639-byte MP4 in four NTFS fragments could not be recovered. One
entry is now read up to the smallest of `--max-size`, the memory left under
`--max-memory` and `--max-output`; a larger one keeps its prefix as a
`partial` row (`validity_reason` `truncated_by_limits`, `size` the declared
size, `carved_size` the bytes written) instead of being dropped, and a named
`METADATA_TRUNCATED_BY_LIMITS` warning (exit 3) or `METADATA_MEMORY_LIMIT`
says which file and which flag. `METADATA_MEMORY_LIMIT` therefore means one
entry was shortened and no longer stops the pass. A metadata row that extends a
carved prefix carries `extends_seq_N` and the carved row `extended_by_seq_M`
in `metadata_notes`. The normal scan adds the informational
`PARTIAL_AT_EXTENT_END` when a partial carve ends at its free extent. The
figures in this section describe the earlier build and are not edited.

The acceptance run in `bench/results/h28_h29_metadata.txt` used 100 synthetic
FAT32 trials from the frozen corpus (deleted JPEG/PNG/PDF) — 100/100 exact,
Wilson 95% [0.963, 1.000] — and 10 `mkntfs` trials with a deleted JPEG — 10/10
exact, Wilson 95% [0.722, 1.000]. `tests/metadata.rs` additionally covers 33
tests: a 10,000-case runlist round-trip property with negative offsets and
sparse runs, fixup mismatch, hostile records, deleted/out-of-order LFN slots
and checksum failure, deleted files in live subdirectories, reallocated
clusters, CLI filters/bounds, manifest coverage, an unchanged default report,
and the physical-offset, second-run, 5,000-record coverage and
torn-fixup cases. The `fat32_dir` and `ntfs_deleted_mft` fuzz targets
exercise both parsers on hostile bytes. Golden D0, default reports and frozen
benchmark metrics are unchanged.

### 3.7. Filtering and deduplication

After carving:

- **`--min-size`:** discard files that are too small. By default only a truncated or repaired file has to reach 256 bytes (`options.min_size`); a complete one is kept whatever its size (`options.min_complete_size` is 0). The option sets both, and the metadata pass follows the same rule.
- **`--min-score`:** discard weak structures.
- **`--complete-only`:** discard files with no footer found (footer found is not a verification claim).
- **`--verified-only`:** discard files whose authoritative `validity` is not `verified`.
- **`--dedupe-hashes`:** keep the first record for each SHA-256, including a fragment-recovery join whose bytes duplicate an earlier contiguous carve. Identical join-vs-join bytes are always collapsed even without the flag.
- **Nested suppression:** discard candidates entirely contained within a larger complete file whose position shows that the larger file stores them ([how it is decided](HOW_IT_WORKS.md#7-nested-files)). For example, a JPEG image embedded in a PDF, or a PDF embedded in a PDF.
- **A candidate file is written only once** per `(offset, type)` pair.

When `--min-score` withholds candidates, the run emits one aggregate
`BELOW_MIN_SCORE` warning with the count and the first offsets. The
warning does not mark the run incomplete and does not change which files are
written; it only makes the discarded evidence visible in `warnings[]` and on
stderr.

Warnings are collapsed at report assembly by `(code, type)`: the first
occurrence keeps its message, offset and size, later occurrences only increment
an additive `count`, and a warning that occurs once has no `count`. This keeps
`warnings[]` proportional to the number of distinct warning kinds rather than
the number of skipped or truncated candidates. The JSON report is
streamed through a buffered writer into the atomic temporary file, so it is not
first materialised as a second complete byte vector; the emitted bytes are
unchanged.

Nested suppression applies only when the parent file has `status = complete` and a `carved_size` larger than the child, and never to a file that merely lies between the pieces of a fragmented parent. The parent ends at its parsed footer, not at the end of the cluster. That footer can belong to another file, as in a fragmented PDF, and then files of their own lie in between. They are written: `nested_in` names the parent, and the note `NESTED_KEPT` counts them. A repaired ZIP counts only up to the last entry it holds.

### 3.8. Repairing truncated files

With `--repair`, Lazare rebuilds only truncated candidates and then
deep-validates the complete result. There are three bounded strategies:

- **PDF:** scan the surviving prefix for `N G obj` headers and `/Root` or
  `/Type /Catalog`, rebuild a bounded classic xref table and trailer with
  `startxref` pointing at the rebuilt table, then append `%%EOF`.
- **PNG:** for non-interlaced files, inflate the readable IDAT prefix (the
  partial zlib output is kept), retain the `n` complete scanlines including
  their filter bytes, rewrite IHDR with height `n` and a recomputed CRC, keep
  the ancillary chunks before IDAT, re-deflate the retained bytes into one new
  IDAT, and append a real IEND chunk. Adam7-interlaced files stay `partial`.
- **JPEG:** for baseline sequential, interleaved, single-scan files without
  restart intervals, Huffman-decode MCU by MCU, stop at the first incomplete
  MCU, retain the complete MCU rows, patch the SOF height to the recovered
  extent, pad the last entropy byte with 1-bits (T.81 F.1.2.3; `FF` is stuffed
  as `FF 00`), and append EOI. Progressive, non-interleaved and restart-interval
  files stay `partial`.

The crop strategies emit a *shorter* image: every retained pixel comes from the
carved prefix, so no missing canvas is filled with decoder grey or invented
rows. The rejected alternative was full-canvas padding behind an explicit flag;
it is not implemented and would never be a default. Revalidation does not
change the original score or `carved_size`. If it fails, no rebuild is written:
the row remains `truncated`/`partial`, its bytes are unchanged, and it carries
the note `repair attempted, not validated` plus a failed `repair` check.

Only a result that passes revalidation is labelled `repaired`. Every rebuilt
file is deep-validated in both `--validate structure` and `--validate decode`
modes; `Unverified` is not accepted as a proof. Both the rebuilt-file analysis
and the deep revalidation use `--max-validator-memory`, and PNG crop
inflation stops at the declared raw size instead of accumulating that size per
inflate step. For PDF this means the
structural validator passes even in default `structure` mode; a bare `%%EOF`
without a resolvable xref/catalog is not sufficient. A successful repair emits
`sha256_original`, the hash of the bytes read from the image, and
`sha256_output`, the hash of the rebuilt bytes, alongside the normal `sha256`.
A validated PNG/JPEG crop also emits `repair_validated=true`, `recovered_rows`,
`total_rows`, `recovered_fraction` and the note `repair cropped to N of M rows`.
The legacy validation label becomes `decoded` for a repaired file; emitted
scores, output names and the benchmark's exact metric are unchanged. Use
`--repair` only when opening the recovered rows matters more than byte-exact
evidence.

### 3.9. Read-error policy

`--on-read-error {abort|zero-fill|skip}` defaults to `zero-fill`, the behavior
confirmed by the user during the review. E01 inflate/checksum failures and
raw, split, VHD and VMDK read errors are converted into a recorded
`{offset, len, reason}` range plus an `UNREADABLE_REGION` warning. E01 failures
are recorded at chunk granularity; a compressed chunk whose zlib stream ends
before the declared chunk size records the decoded prefix's unreadable tail.
Raw, split, VHD and VMDK reads are retried one 512-byte sector at a time, so
good sectors in a failed request are retained. A short read that reaches the
source's declared end is a normal EOF; a short read before it is handled as an
unreadable tail. Zero-filled bytes are never treated as evidence: any output
intersecting an unreadable range is not `verified` and carries an
`overlaps_unreadable_region: false` check. With `skip`, candidates needing the
unreadable bytes are dropped while unaffected files are unchanged.

The coalescing key in `reason` is stable and offset-free; the first full error
text is kept in the additive optional `detail` field (schema 2). Consecutive
failures with the same key and contiguous ranges merge into one region, and the
range arithmetic is checked. With `abort`, the reader records the failed range
before returning an error. The CLI then writes a schema-2 partial report with
the recorded `unreadable_regions[]`, `UNREADABLE_REGION` and `READ_ABORTED`,
and returns the original error so the process exits 1. The report has no
carved files, because the header search reads every planned byte before the
first file is written; with `--resume` a later pass can meet the range, and
then the files written before it are listed (section 3.13). A
completed run with unreadable ranges still exits 3 as an incomplete run. Real
libewf and `.E02` controls are SKIPPED because `ewfacquire` is unavailable.

### 3.10. Container identity in reports

Schema 2 keeps the historical `input.size` (logical image length) and
`input.size_after` (aggregate physical bytes of the backing files) unchanged,
and adds an explicit distinction: `logical_size` with `logical_size_after`,
`physical_size` with `physical_size_after`, the resolved `format`, and
`files[]` with each backing file's path, size and mtime. `format` is never
`auto`. The logical capacity of an E01, VHD or VMDK is fixed when its
descriptor is opened; raw and split sources have no separate physical layer, so
their logical size follows the current backing size when a change is observed.

For stdin, logical and physical sizes both describe the temporary spool,
`files[]` is empty, and `unchanged` is `null`: there is no stable backing path
to compare. Disk-backed sources still report a boolean `unchanged`. All new
fields are omitted by `--report-schema 1`, which removes the whole `input`
object. The executed controls use a compressed E01, a monolithicSparse VMDK
and a stdin PNG; real libewf-made multi-segment E01/.E02 containers are
SKIPPED because `ewfacquire` is unavailable.

### 3.11. Unparsable volumes

`VolumeSet.errors` now stores a structured `VolumeParseError` for each
partition whose boot sector was recognised but whose filesystem metadata could
not be parsed: the 1-based partition index, the absolute byte offset and the
underlying parser reason. `probe()` adds context such as `NTFS boot sector at
byte 1048576 but $MFT unreadable`, so the report no longer claims that no
filesystem was found when one was recognised and failed later.

`scan` emits one `VOLUME_PARSE_FAILED` warning per parse error in both
`warnings[]` and stderr. The code is incomplete, so a scan that finishes with
such a warning exits 3; it does not abort and other healthy volumes are still
scanned. Each `regions[]` row gains an additive `may_contain_allocated` boolean.
For a fallback `unsupported` region backed by a parse error it is true,
declaring that the raw scan mixes allocated and unallocated bytes. Other region
kinds keep `false`.

With no selectable volume, `info` keeps its documented exit 1 but reports the
specific boot-sector offset and failed metadata instead of the previous
generic "no FAT32/NTFS filesystem found" text. Explicit `--partition` and
`--offset` views retain their existing error paths. No filesystem
reconstruction, backup boot sector, `$MFTMirr` fallback or scoring change was
added.

### 3.12. Coverage regions

`regions[]` is now generated from the same `scan::plan_extents` result that
creates scanner work. A supported volume contributes its merged free extents
and the allocated complement inside that volume; gaps and unsupported
partitions contribute their own extents. The rows are sorted, disjoint and
cover the whole logical image. Where malformed partition metadata makes
volumes overlap, a volume's allocated row keeps the shared bytes, then a free
row, then a gap or unsupported partition, so a free row never claims bytes
another volume allocates (the scan plan leaves those out too). Holes left by
malformed partition metadata are filled with unscanned gap rows. `info --json` uses the same builder, so a
standalone FAT32 volume reports its real free extents rather than the whole
volume.

Each scanned region carries the `extent_id` of the scanner extent that reads
it, matching the `extent_id` used by carved-file records. Unscanned regions
have `extent_id: null`. Both steps are linear in the number of rows: the tagged
rows are sorted once and flattened with a single coverage end, and `extent_id`
is assigned by binary search on the already sorted scan plan. The rows,
their order and the `--report-max-regions` merge rules are unchanged. `--report-max-regions`
(default 4096, 0 = unlimited) merges adjacent rows with the same `scanned`
state and sets `summarized: true` on the result; a merge across different
original kinds uses the additive `mixed` kind. Coverage and `Σ len(scanned regions) == bytes_scanned` are never
relaxed. When the requested cap is smaller than the number of scanned/unscanned
alternations, the exact map is retained instead of inventing a lossy summary.

Carving itself is untouched: the extents, tasks, scores, digests, emission
rules, output names, CSV and schema 1 remain byte-for-byte compatible. Schema 2
adds `options.max_regions`, the two region fields and the `mixed` kind.

### 3.13. Cooperative interruption

`ctrlc` installs one process-wide handler for `scan`. The first SIGINT/Ctrl-C
latches this scan's interrupt state instead of terminating the process. A stop
controller combines that state with the existing wall-clock budget at the
candidate-count, candidate-carve, fragment-recovery and write stages; work-unit
limits are unchanged, so unaffected runs remain deterministic. The handler is
bound to the newest scan only: installing another scan retargets it, and a
finished scan drops its state, so a signal aimed at one scan cannot stop a
later one.

A second signal latches `force` and returns from the handler; it does not call
`exit` from the signal path. The normal unwind still finishes the
current output batch, removes its temporary files, writes the partial report
and manifest, and only then exits 130. Optional post-passes (`--recover free-stream`,
`--recover metadata`) are skipped after the second signal so the report is not delayed.

A third signal is the escape hatch: it exits 130 at once from the
`ctrlc` handler thread, without the report or the cleanup, and `*.tmp*` files
may remain in the output directory. It exists because a run blocked where no
stop check can run (a read of a hung mount or pipe, a stalled `syncfs`) ignores
the first two signals by design. The second and third signals print a one-line
notice on stderr that names what happens next. Only the handler exits;
`Interrupt` and `dispatch_interrupt` merely count.

The exit status is decided after the report is written, from the latch as it
is then: 130 if a second signal arrived, else 4 after a single SIGINT,
else 3 for an incomplete scan, else 0. The earlier single sample taken right
after the scan now only gates the optional post-passes.

Complete files are written while the carve goes on. The candidates are carved
in the order of their offsets, and no decision about a file (nested
suppression, duplicate hashes, `--verified-only`) depends on a candidate
behind it, so after each batch the files that start before the next candidate
are final. The complete and repaired ones among them are numbered and written
at once. Truncated files wait for the end, as do files that fragment recovery
or a reassembly method may still replace: a written file is never replaced or
removed. A stop during the carve therefore keeps the complete files in front of
it. The names, hashes and rows are those of a full run; the warning counts the
carved files that were not written, and how many of them are complete. An
error that ends the scan, or the free-stream or metadata pass behind it, after
files were written still exits 1, but the report, with a `SCAN_FAILED`
warning, and the manifest list those files. A stop during the header search
leaves no files.

A stop that lands while the image is still opening has no scan to
report: the E01 reader polls `ContainerLimits.stop` (the SIGINT latch or the
`--time-budget` deadline, which starts before the open) and ends with the typed
error `image::OpenStopped`, which `cli::scan` maps with the same precedence
(130, 4, else 3) and a one-line stderr message, writing no report. It used to
surface as the generic runtime error, exit 1, indistinguishable from a corrupt
image. No other container polls the stop while opening.

Coverage accounting never claims work that did not finish. When
SIGINT or an expired `--time-budget` stops the scan pass, `bytes_scanned` is the
sum of completely header-searched scan tasks (bounded by the planned bytes) and
`throughput_mib_s` is `bytes_scanned / duration`, so a report carrying
`TIME_LIMIT` cannot also state that the whole image was read. A task whose
header walker was aborted by the stop is not credited, even though its chunk
was already read. A run that completed the scan pass keeps
`bytes_scanned == Σ planned bytes` even if a later stage (candidate carving,
fragment recovery or writing) is stopped, because every planned byte was read.
No report key was added or renamed: the existing `bytes_scanned`,
`duration_ms`, `throughput_mib_s`, `nondeterministic_stop` and `TIME_LIMIT`
fields carry the distinction.

When the scan finishes after an interruption it writes a schema-2 report with
`interrupted: true` and an `INTERRUPTED` warning, then returns exit 4. The
read-error `abort` partial-report path carries the same flag and warning when a
signal arrived before it stopped. Output files are still written to a temporary
file and atomically renamed: the stop check occurs only between completed
renames, so no half-written output is left behind. Schema 1 drops the new field
along with the rest of its v2 additions; no score, emission rule, output name,
CSV column or default path changed.

The red X21 control killed the unmodified release binary with `rc -2` and no
report. After the fix, X21 observes exit 4, schema 2, `interrupted: true`, an
`INTERRUPTED` warning and no `.tmp` files. The frozen A double-SIGINT control
exits 130 with 171 leftover `.tmp` files and no report; the fixed build exits
130 with zero temp files and a report that lists exactly the 64 files published
before the stop. No Windows executable was available for execution; the handler
uses `ctrlc`'s Windows Ctrl-C event support but this is a source-level claim
only.

### 3.14. CLI and reporting

- Four commands: `info`, `scan`, `image` (section 3.17) and `signatures`.
- `--json-report` outputs all metadata and the file list.
- `--csv-report` outputs a flat table.
- `--quiet` and `--verbose` control the log level.
- The default output directory must be empty; `--force` allows overwriting.

The report-hygiene work kept every default report byte-identical while making the hygiene
signals explicit. A temporary-file cleanup failure still emits the coded
`OUTPUT_CLEANUP_FAILED` warning and is also counted in `stats.cleanup_failed`;
the field is omitted while zero, so reports from ordinary runs do not change.
A progress-printer panic is reported only under `--verbose`. The panic-free
`indexing_slicing`/`unwrap_used`/`expect_used` lints now cover the four
remaining top-level modules, and `signatures::analyze` takes a named
`AnalyzeOptions` instead of positional scalars. Numeric-cast clippy lints are
enabled as a non-gating advisory check (203 warnings on this tree).

### 3.15. Evidence containers: gaps, clamping and policy

Split discovery now lists every numeric sibling with the same stem and reads
the contiguous run starting at the lowest present number. If a number is
missing before the last sibling, the image is read only up to the gap, the scan
emits `SPLIT_SEGMENT_GAP` naming the missing numbers, and the run exits 3.
Later segments are never concatenated and the size of a missing segment is
never guessed. A complete segment set is unchanged. This is the user's Q17
answer of 2026-12-06: warn, exit 3, read only to the gap, and add no
zero-fill option.

A dynamic VHD read is clamped to the declared current size even when the
allocated block contains more bytes. The per-sector presence bitmap is still
ignored by default; `--vhd-sector-bitmap honour` makes a cleared bit return
zeroes, with bits read LSB-first inside each bitmap byte. This is the user's
Q15 answer of 2026-12-06: keep `ignore` as the default until a VHD
written by a real tool validates `honour`; then make `honour` the default and
report the number of differing sectors as a note.

`--max-stdin-bytes 18446744073709551615` is a typed "too large to probe" error
instead of an arithmetic-overflow panic. The optional `detail` field is the only
report-schema addition; no score, emission rule, output name or default path
changed.

### 3.16. Unreadable metadata is unknown, not empty

Filesystem metadata reads now carry the same `--on-read-error` policy and
`unreadable_regions[]` log as image reads. A failed FAT32 or NTFS deleted-file
head read is recorded and, for NTFS, the row keeps a
`metadata_head_unreadable` note instead of disappearing; the FAT32 head length
is clamped to the readable volume prefix first, so a file at the volume edge
keeps its prefix and `truncated_by_volume` note. An unreadable or absent NTFS
`$Bitmap` yields `allocation_state_unknown`: the `overwritten_clusters` check is
`ok: null`, the JSON field is absent, and the row's `validity_reason` is
`allocation_state_unknown`. It never reports zero overwritten clusters for an
unknown allocation state. The helper returns `Ok(None)` (or `Err` under
`abort`) rather than valid-looking zero bytes; only an actual failed read or a
malformed structure changes the result. Partition-table reads propagate their
error instead of substituting an empty table. PDF xref-stream decoding requires
the payload to cover `entries x stride`; a short payload fails `xref_entries`
and stays `partial`/`suspect`. A zero-width `/W[0]` now defaults each entry to
type 1, per PDF 32000-1 7.5.8.2.

### 3.17. Features from the comparison with commercial tools

Five features were added after comparing Lazare with commercial recovery tools.
The filesystem support is on by default; the other four stay
behind their own flag or command, for the reasons recorded in `docs/DECISIONS.md`. Against the shipped
binary, `ab_bench.py --matrix` gives 24 of 24 identical rows (report without
timing keys, tree digest, exit code) on `mixed_fat32.img`, `mixed_ntfs.img` and
the raw twin of `DeletedImage.e01`, and 28 of the 32 filesystem-aware rows on
the four benchmark images are identical; the four that differ are the NTFS
`--recover metadata` rows (below). A default scan writes the same tree on the raw twin,
the E01 and `mixed_fat32.img`; the report of an image without a supported
filesystem differs only in the wording of `FS_DETECTION_FAILED` (it now adds
"(FAT12/16 and exFAT were tried too)"); it reads 3,072 bytes more on each of
`mixed_fat32.img`, `mixed_ntfs.img` and the raw twin (six 512-byte reads of
backup-boot-sector locations, +0.004%) and, in 15 interleaved runs, the medians
are 0.163 s against 0.169 s (raw twin), 0.637 s against 0.637 s (E01) and
0.052 s against 0.048 s (`mixed_fat32.img`). Each feature is described
in `docs/DECISIONS.md` with its evidence and what it does not do.

- **Filesystem support (on by default).** FAT12, FAT16 and exFAT
  volumes, their deleted entries and names, the backup boot sector (FAT32
  sector 6, exFAT sector 12, NTFS last sector; warning `FS_BOOT_BACKUP_USED`,
  informational) and NTFS `$ATTRIBUTE_LIST` extension records. An exFAT
  `NoFatChain` file is exact, and so is a deleted file whose chain in the FAT is
  still whole (`exfat_fat_chain_intact`); without a whole chain it is taken as
  contiguous from its first cluster and says so
  (`exfat_chain_assumed_contiguous`). Checked against `mkfs.fat` volumes (4 of 4
  deleted files recovered with names on each), `fsck.exfat` and `dump.exfat` on
  the test writer's exFAT volumes (live, and with two deleted files), and one
  real ntfs-3g volume (the exFAT volumes written by `mkfs.exfat` held no deleted
  file, so their deleted-file evidence is the in-test writer only). Old `$MFT`
  records and directories in free space are read by `--recover orphans`. While
  checking NTFS on real volumes the metadata pass was found to flag every real non-resident
  deleted file `unsupported_mft_feature` and `parent_sequence_mismatch` (30 of 30
  and 20 of 20 on the NTFS benchmark images, with a `METADATA_UNSUPPORTED`
  warning); both rules were fixed at their source (starting VCN at offset
  0x10; the parent's own current sequence number), and the same files, hashes and
  exit status come out without the notes. A FAT12/16 boot sector is accepted only
  when the first FAT entry holds a media descriptor: in a soak of one million
  random boot sectors with every field in range in front of a zeroed area,
  986,284 were accepted without the check and none of 300,000 with it, and no
  sector of the 510,993 of `DeletedImage` or the 524,288 of the four benchmark
  images was taken for a volume (apart from their real boot sectors). A FAT12,
  FAT16 or exFAT volume that earlier releases scanned raw (exit 3,
  `FS_DETECTION_FAILED`, live files included) is now scanned `unallocated` with
  exit 0: on a 16 MiB FAT16 image with four deleted files and one live file, five
  files before and four now, the four with names under `--recover metadata`;
  `--mode raw` still returns the five.
- **`--html-report FILE`.** One self-contained page (no script, content
  security policy `default-src 'none'`, previews as `data:` URIs, every string
  from the image escaped), files grouped by EXIF camera and day. JPEG and PNG
  previews of at most 128 pixels within fixed memory and work bounds; PDFs, CMYK
  JPEGs and interlaced PNGs get placeholders. It is a viewer: nothing can be
  selected in it.
- **`--save-session FILE` / `--resume FILE`.** The result of header
  discovery (the stage that reads the whole planned image) is kept as a JSON
  file and a later scan of the same image with other second-stage options
  starts after it. The file is untrusted input: another tool version, image
  length or fingerprint, other discovery settings, a candidate outside the
  planned extents or changed candidate bytes are refused. A resumed run reports
  `SESSION_RESUMED` and `bytes_scanned` 0; a discovery that was cut short, or
  an unwritable path, gives `SESSION_NOT_SAVED` (incomplete, exit 3) and the
  scan still completes. Measured: 0.65 s fresh against 0.06 s resumed on a
  1 GiB image, 0.56 s against 0.26 s on the E01, `files[]` identical. There is
  no resume from the middle of an interrupted discovery.
- **`--fragment-max-pieces N`.** With `--recover fragments --validate decode`,
  fragment recovery chains PNG chunk-CRC junctions through three to eight pieces. On a
  synthetic FAT32 corpus (8 PNGs x 2 seeds per piece count) three pieces go from
  0 to 10 of 16 exact and four pieces from 0 to 9 of 16 with Pillow's 64 KiB IDAT
  chunks (the 13 failures are all a chunk cut twice, a documented limit), and
  16 of 16 each with 8 KiB chunks; no splice, no unexplained failure. A chain is
  written only when it is the single solution and the deep validator verifies
  the whole file. JPEG (content-based path search, CED) is not implemented; the
  baseline is 0 of 54 for two to four pieces. It stays at 2 by default:
  the D1 profile with `--validate decode` is the same at 2 and at 4 (recall 5 of
  6, 0 splices, 0 of 24 false positives, 8.2 s and 8.1 s), but the evidence for
  three or more pieces is our own corpus builder only.
- **`lazare image SOURCE -o FILE`.** A one-pass raw copy of an E01, VHD,
  VMDK, split or raw source through the same readers as `scan`: unreadable
  ranges are zero-filled and listed in a JSON map (exit 3), `--retries` gives
  a failing sector more attempts, `--sparse` leaves holes, the SHA-256 is of the
  full image, nothing is replaced without `--force`, the source can never be the
  destination, and an error or a first or second SIGINT (exit 4, then 130)
  leaves no partial image; a third SIGINT ends the process at once and can
  leave the temporary file. Real read errors were injected under the actual
  reader with `strace`. For an E01 only chunks that fail their checksum or
  inflate are zero-filled; an I/O error while reading a stored chunk ends the
  copy with exit 1, as it does for `scan` (the reader is shared and was not
  changed). It is not a multi-pass recovery imager (no trimming, reverse or
  retry pass, no resume).

---

## 4. Experimental Methodology

### 4.1. Environment

**Table 7.** Experimental environment

| Component | Value |
|---|---|
| Operating system | Linux 6.19.14 (Kali amd64) |
| CPU | 4 logical CPU |
| Python | 3.13.12 |
| Rust | stable, edition 2021 |
| Lazare | 0.0.1, release, LTO thin |
| Foremost | 1.5.7 |
| Scalpel | 1.60 |
| PhotoRec | 7.2 (2/2024) |

SHA-256 of the competing binaries (measured on the experimental machine): Foremost `/usr/bin/foremost` = `7ab32990bd84c7c3a1af94e8ec864f9ffa2d655c748bce0d5f3768d6e3275b30`; Scalpel `/usr/bin/scalpel` = `a655eddd4f837c718ede2c83b61ffad90132293150321385f3a66df74da35c3c`; PhotoRec `/usr/bin/photorec` = `681a31f01e5cc0f1e9d10fa81e989b206173dcaae720da54b7e75567c1ee1549`. The Lazare binary used for the benchmark is `lazare 0.0.1` built from this source (`cargo build --release --locked`); **the binary hash was not recorded at run time** — this is a documented shortcoming rather than a guess.

### 4.2. Corpus

The corpus comprises 30 files, totaling 14,259,990 bytes:

**Table 8.** Corpus composition (30 files)

| Type | Count | Variants |
|---|---:|---|
| JPEG | 10 | baseline, progressive, grayscale, low quality, portrait, CMYK, EXIF thumbnail, small, large |
| PNG | 10 | RGBA, RGB, grayscale, palette, 1-bit, interlaced, alpha, various sizes |
| PDF | 10 | images, multi-page, text, incremental update, scanned, large/small files |

The corpus was generated with Pillow (PDF files were built by an in-house PDF script, without an external PDF library) and saved with a JSON manifest containing SHA-256, size, and description. Manifest hash verification was performed before each benchmark run.

### 4.3. Test images

Each image:

- 64 MiB in size.
- MBR, primary partition starting at 1 MiB.
- FAT32: label `LAZAREFAT`, cluster 512 byte.
- NTFS: label `LAZARENTFS`, cluster 4096 byte.
- Files were copied into the `photos/` and `docs/` directories, then deleted according to the scenario.

**Table 9.** Four test images

| Image | Filesystem | Scenario | Deleted files | Kept files |
|---|---|---|---:|---:|
| `all-deleted_fat32` | FAT32 | all-deleted | 30 | 0 |
| `all-deleted_ntfs` | NTFS | all-deleted | 30 | 0 |
| `mixed_fat32` | FAT32 | mixed | 20 | 10 |
| `mixed_ntfs` | NTFS | mixed | 20 | 10 |

Mixed rule: in the 30-file list, positions `i % 3 == 0` (zero-based) are kept. The kept files:

```text
jpeg_01, jpeg_04, jpeg_07, jpeg_10
png_03, png_06, png_09
pdf_02, pdf_05, pdf_08
```

Files were deleted with `os.remove` after sync; no overwriting, no secure deletion. Therefore the content remains in free clusters and filesystem metadata accurately reflects the state.

### 4.4. Tools and configuration

**Lazare:**

```bash
lazare scan IMAGE -o OUT --mode unallocated --types jpeg,png,pdf --min-score 50 --quiet
lazare scan IMAGE -o OUT --mode raw --no-fs --types jpeg,png,pdf --min-score 50 --quiet
```

No `--repair`, no `--dedupe-hashes`, default nested suppression retained.

**Foremost:**

```bash
foremost -Q -c bench/foremost.conf -t jpg,png,pdf -i IMAGE -o OUT
```

`bench/foremost.conf` contains only comments so that Foremost uses its built-in signatures. Adding JPEG/PDF entries to the config would register a second signature and create duplicate output.

**Scalpel:**

```bash
scalpel -c bench/scalpel.conf -o OUT IMAGE
```

Minimal config:

```text
jpg y 20000000 \xff\xd8\xff \xff\xd9
png y 20000000 \x89\x50\x4e\x47\x0d\x0a\x1a\x0a \x49\x45\x4e\x44\xae\x42\x60\x82
pdf y 20000000 %PDF- %%EOF
```

**PhotoRec:**

```bash
photorec /log /d OUT /cmd IMAGE partition_i386,1,fileopt,everything,disable,jpg,enable,png,enable,pdf,enable,search
```

PhotoRec requires a separate working directory; the actual results are in `OUT.1`. The image is passed by absolute path.

### 4.5. Metrics

For each run:

- **TP:** an output file matching an unassigned original file.
- **FP:** output matching no original file, or a duplicate.
- **FN:** an original file with no matching output.

Greedy one-to-one assignment in output order; each original file is counted only once. Output without a valid magic is still counted as FP if it has a target extension.

$$P = \frac{TP}{TP + FP}, \quad R = \frac{TP}{TP + FN}, \quad F1 = \frac{2PR}{P + R}$$

Two matching methods:

1. **Exact:** the SHA-256 of the entire output equals the original file's SHA-256.
2. **Usable:** trim the output at the last real footer (JPEG EOI, PNG IEND, PDF `%%EOF`), then compare SHA-256. This ignores the padding/NUL/extra newline bytes that some tools append.

Timing is wall-clock, taking the median of 3 repetitions for each configuration. The 64 MiB images reside in the operating system's cache after the first run, so the figures reflect a warm-cache scenario.

### 4.6. Procedure

1. Create the corpus and verify the manifest.
2. Create 4 images using loop mounts; write a ground-truth manifest containing hashes, sizes, and the deleted/kept lists.
3. Verify image hashes before running.
4. Run 5 configurations × 4 images × 3 repetitions = 60 runs.
5. Collect outputs, classify by magic and extension, compute metrics.
6. Aggregate pooled results by tool and by file type.
7. Save logs, JSON, CSV, Markdown.

---

## 5. Results

### 5.1. Pooled results — usable

**Table 10.** Pooled results across 4 images — usable measure

| Tool | Space | Out | TP | FP | FN | Precision | Recall | F1 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Lazare | unallocated | 100 | 100 | 0 | 0 | 100.00% | 100.00% | 100.00% |
| Lazare | raw | 120 | 100 | 20 | 0 | 83.33% | 100.00% | 90.91% |
| Foremost | raw | 156 | 94 | 62 | 6 | 60.26% | 94.00% | 73.44% |
| Scalpel | raw | 166 | 92 | 74 | 8 | 55.42% | 92.00% | 69.17% |
| PhotoRec | raw | 114 | 94 | 20 | 6 | 82.46% | 94.00% | 87.85% |

### 5.2. Pooled results — exact

**Table 11.** Pooled results across 4 images — exact measure

| Tool | Space | TP | FP | FN | Precision | Recall | F1 |
|---|---|---:|---:|---:|---:|---:|---:|
| Lazare | unallocated | 100 | 0 | 0 | 100.00% | 100.00% | 100.00% |
| Lazare | raw | 100 | 20 | 0 | 83.33% | 100.00% | 90.91% |
| Foremost | raw | 78 | 78 | 22 | 50.00% | 78.00% | 60.94% |
| Scalpel | raw | 78 | 88 | 22 | 46.99% | 78.00% | 58.65% |
| PhotoRec | raw | 94 | 20 | 6 | 82.46% | 94.00% | 87.85% |

The difference between exact and usable shows that most Foremost/Scalpel errors on PDF files are **padding bytes after the footer**, not lost content. For Foremost, usable PDF files rise from 14 to 30 TP; for Scalpel, from 16 to 30 TP. PhotoRec is unchanged because its outputs already match exactly.

### 5.3. Per-image results — Lazare

**Table 12.** Lazare results per image

| Image | Mode | Out | TP | FP | FN | P | R | F1 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| all-deleted_fat32 | unallocated | 30 | 30 | 0 | 0 | 100% | 100% | 100% |
| all-deleted_fat32 | raw | 30 | 30 | 0 | 0 | 100% | 100% | 100% |
| all-deleted_ntfs | unallocated | 30 | 30 | 0 | 0 | 100% | 100% | 100% |
| all-deleted_ntfs | raw | 30 | 30 | 0 | 0 | 100% | 100% | 100% |
| mixed_fat32 | unallocated | 20 | 20 | 0 | 0 | 100% | 100% | 100% |
| mixed_fat32 | raw | 30 | 20 | 10 | 0 | 66.67% | 100% | 80.00% |
| mixed_ntfs | unallocated | 20 | 20 | 0 | 0 | 100% | 100% | 100% |
| mixed_ntfs | raw | 30 | 20 | 10 | 0 | 66.67% | 100% | 80.00% |

On all-deleted images, unallocated space is nearly the entire image, so raw and unallocated give identical results. On mixed images, raw recovers exactly the 10 kept files per image, producing 10 FP. Lazare unallocated does not read allocated clusters, so it avoids this error.

On all-deleted images, the engine saw 41 candidates, wrote 30 files, and discarded 11 nested candidates (images embedded in PDF files). In unallocated mode on mixed images, there were only 27 candidates in free space, 20 files written, and 7 nested candidates discarded. Nested removal did not lose any original files: exact TP remained 30/30 and 20/20.

### 5.4. Results by file type — usable

**Table 13.** Results by file type — usable

| Tool | Type | Deleted | Out | TP | FP | FN |
|---|---|---:|---:|---:|---:|---:|
| Lazare unallocated | JPEG | 32 | 32 | 32 | 0 | 0 |
| Lazare unallocated | PNG | 34 | 34 | 34 | 0 | 0 |
| Lazare unallocated | PDF | 34 | 34 | 34 | 0 | 0 |
| Lazare raw | JPEG | 32 | 40 | 32 | 8 | 0 |
| Lazare raw | PNG | 34 | 40 | 34 | 6 | 0 |
| Lazare raw | PDF | 34 | 40 | 34 | 6 | 0 |
| Foremost | JPEG | 32 | 76 | 30 | 46 | 2 |
| Foremost | PNG | 34 | 40 | 34 | 6 | 0 |
| Foremost | PDF | 34 | 40 | 30 | 10 | 4 |
| Scalpel | JPEG | 32 | 86 | 28 | 58 | 4 |
| Scalpel | PNG | 34 | 40 | 34 | 6 | 0 |
| Scalpel | PDF | 34 | 40 | 30 | 10 | 4 |
| PhotoRec | JPEG | 32 | 36 | 28 | 8 | 4 |
| PhotoRec | PNG | 34 | 38 | 32 | 6 | 2 |
| PhotoRec | PDF | 34 | 40 | 34 | 6 | 0 |

**Exact by type — notable points:**

**Table 14.** Results by file type — exact (TP/FP/FN)

| Tool | JPEG (TP/FP/FN) | PNG (TP/FP/FN) | PDF (TP/FP/FN) |
|---|---:|---:|---:|
| Lazare unallocated | 32/0/0 | 34/0/0 | 34/0/0 |
| Lazare raw | 32/8/0 | 34/6/0 | 34/6/0 |
| Foremost | 30/46/2 | 34/6/0 | 14/26/20 |
| Scalpel | 28/58/4 | 34/6/0 | 16/24/18 |
| PhotoRec | 28/8/4 | 32/6/2 | 34/6/0 |

### 5.5. Timing

The times below are the sums of medians across 4 images (median of 3 repetitions per image), not the time of a single combined run.

**Table 15.** Time and throughput (median across 4 images)

| Tool | Total time (s) | Image throughput (MiB/s) |
|---|---:|---:|
| Lazare unallocated | 0.443 | 577.3 |
| Lazare raw | 0.535 | 478.8 |
| Foremost | 1.500 | 170.7 |
| Scalpel | 1.896 | 135.0 |
| PhotoRec | 1.539 | 166.4 |

Lazare unallocated is fastest because it scans only 61–62 MiB per image instead of 64 MiB, while using 4 threads. The time difference between unallocated and raw is larger on mixed images because unallocated skips the region containing kept files.

### 5.6. Additional validation on NIST CFReDS RM#2

In addition to the synthetic benchmark, Lazare was run on the public DD image of the NIST CFReDS Data Leakage Case RM#2 (FAT32). The archive and the DD image match the SHA-1/MD5 published by NIST; the SHA-256 is recorded in [`CFREDS.md`](CFREDS.md).

**Table 16.** Results on NIST CFReDS RM#2

| Mode | Scanned region | Time | Throughput | JPEG | PNG | PDF | Files |
|---|---:|---:|---:|---:|---:|---:|---:|
| unallocated | 1,020 MiB | 1.609 s | 633.5 MiB/s | 113 | 205 | 0 | 318 |
| raw | 3.73 GiB | 3.418 s | 1,117.2 MiB/s | 113 | 205 | 0 | 318 |

- 318/318 files `complete`, score 100; Pillow successfully opened and verified all 318; 276 unique SHA-256 values.
  - Honesty note: the published "verified" wording records a historical structural check, not pixel decoding or a ground-truth precision/recall result. The current report field `validity` and the README state the distinction; this note does not change any published figure or hash.
- 73 JPEG candidates rejected; 38 JPEG images embedded in metadata blocked; no false PNG.
- Raw and unallocated outputs are identical because the 1 GiB partition was quick-formatted (261,119/261,120 free clusters).
- At least 178/318 files are media embedded in DOCX/PPTX (`word/media/`, `ppt/media/`), not standalone images. With no per-file ground truth, precision/recall cannot be computed; for details and limitations see [`CFREDS.md`](CFREDS.md).

---

## 6. Discussion

### 6.1. Why Lazare performs well on this corpus

1. **The structural parser determines file boundaries correctly.** For JPEG, walking the entropy data and skipping thumbnails avoids premature cuts. For PDF, checking `startxref` and selecting the last revision avoids false `%%EOF` markers.
2. **No scanning of allocated space.** On mixed images, this is the decisive factor in eliminating 20 FP.
3. **Extent limits.** Candidates do not read into other clusters, avoiding data mixing and reducing junk output.
4. **Nested suppression.** PDF files containing embedded images do not produce extra false output.
5. **Clean, unfragmented corpus.** Files were written contiguously before deletion, an ideal condition for linear carving.

### 6.2. Why Foremost/Scalpel have many FP

Foremost and Scalpel use built-in signatures without deep structure checking. For PDF files, they often write extra bytes after `%%EOF`, causing exact to fail while usable passes: Foremost achieves only 14/34 exact TP but 30/34 usable TP; Scalpel achieves 16/34 and 30/34. For JPEG, the two tools produce many non-matching outputs (Foremost 76 outputs for 32 original files; Scalpel 86 outputs) even though exact and usable are equal, indicating that the problem lies in boundaries/candidates rather than in trailing padding bytes.

**`unknown_fp` classification (re-verified by running the exact benchmark command on all 4 images; totals match `results.json`: Foremost 44, Scalpel 54):**

- **Foremost — 40/44 `unknown_fp` are JPEG byte ranges located inside the corpus's PDF files.** The image PDF files in the corpus (`pdf_01/02/05/07/10`) embed JPEG images as DCTDecode; Foremost cuts those JPEG ranges out into separate `.jpg` files. The remaining 4 `unknown_fp` are prematurely truncated PDF files (ending only at the `%%EOF` of the first revision in `pdf_04_incremental`), also artifacts of the corpus's PDF files — none of them is a "false footer" outside the data.
- **Scalpel — 40/54 `unknown_fp` are also JPEG images embedded in PDF files** (same mechanism as above); **4/54** are prematurely truncated incremental PDF files like Foremost's; the remaining **10/54** are JPEG sub-spans: 8 spans cut from the EXIF thumbnail of `jpeg_08_exif_thumb_900x700.jpg` (2 spans × 4 images — Scalpel matches the `\xff\xd8\xff`/`\xff\xd9` header/footer inside a larger JPEG file) and 2 empty 4-byte JPEG fragments (`FFD8 FFD9`) from the NTFS image.

That is, **none of Foremost's/Scalpel's FP in this benchmark suite are coincidental byte sequences outside the data**: they are all images embedded in PDF files, prematurely truncated PDF revisions, or sub-spans (thumbnails) — truly "embedded-object / boundary" in nature rather than simple footer errors. Lazare avoids these types through nested suppression (by default) and a structural parser that selects the correct final `%%EOF`. This classification is not yet automated in the benchmark runner (`unknown_fp` is still aggregated), as recorded in `docs/REVIEW_RESPONSE.md`; the 40/44 and 40/54 counts agree with the earlier assessment.

PhotoRec has its own validator and cleaner output, but it still scans the whole image, so it recovers the 20 kept files in mixed images and misses some JPEG/PNG files due to its internal validation conditions.

### 6.3. Meaning of exact and usable

- **Exact** is appropriate when byte-for-byte intact evidence is required.
- **Usable** is appropriate when the goal is to open the file and have untruncated content.

Reporting both avoids misjudging tools that append padding bytes. However, usable does not replace exact in forensic reporting.

### 6.4. Reliability and Threats to Validity

**Internal validity:**

- 3 repetitions per configuration, median timing.
- Image and corpus hashes verified.
- One-to-one metrics, no inflation of TP by duplicates.
- FP classification into kept/unknown to explain the causes.

**Threats:**

1. **Small, synthetic corpus.** 30 files, 4 64 MiB images are not representative of disk images of hundreds of GB.
2. **No fragmentation.** Files were written contiguously; results will drop on real, fragmented disks.
3. **No overwriting.** The images are freshly created and free space is intact; in practice, partial overwriting may occur.
4. **Warm cache.** Timing figures do not reflect cold I/O.
5. **Competitor configuration.** Foremost/Scalpel used minimal configs; different configurations may change the results.
6. **Tool versions.** Results are tied to Foremost 1.5.7, Scalpel 1.60, PhotoRec 7.2.
7. **Complex fragmented MFT.** The current NTFS parser reads `$MFT` through a single unnamed `$DATA` attribute; images with an attribute list or multiple `$MFT` extents may not be fully supported. Oversized FAT tables (> 512 MiB) are also rejected to avoid unbounded memory allocation.
8. **No real-world Windows testing.**
9. **Search-space confound.** Lazare `unallocated` scans only free space, while Foremost/Scalpel/PhotoRec scan the whole image; part of the recall/FP difference on mixed images is *definitional* of the mode, not just a matter of carving-algorithm quality. The full pair of modes (baseline on the same unallocated blob, Lazare on the whole image with and without the validator) has not been run to separate these two factors — the figures in §5 must be read under the stated conditions only and must not be generalized.
10. **Evidence-source scope.** The additional readers were verified with synthetic fixtures, not with acquired case images. They cover concatenated raw segments, classic EWF-E01 with compressed or Adler-32 uncompressed chunks, fixed and dynamic VHD, flat and sparse VMDK extents, and stdin via a temporary spool. Recognized EWF2/Ex01, L01/Lx01, differencing VHD, ESX/COWD and compressed streamOptimized VMDK variants are rejected explicitly by magic, cookie or descriptor inspection. Encrypted E01 is not supported: there is no decryption, and no claim is made that every encrypted variant is detected before parsing. E01 segment discovery handles the usual two-digit base-36 suffixes (up to `.ZZZ`, 14,971 segments). The dynamic VHD reader consults the block allocation table. It ignores the per-sector presence bitmap by default, so a partially written block may expose stale bytes; `--vhd-sector-bitmap honour` interprets the bitmap (LSB-first) but has not yet been checked against a real-tool VHD. No interoperability test with `ewfacquire`/`ewfexport` was possible because those tools were unavailable. These sources are outside the published benchmark; ordinary raw images retain the original `RawFile` behavior.
11. **Resource-budget scope.** `--max-memory` bounds carve buffers,
   retained carved outputs and fragment-recovery stitch buffers; it is not a total
   process-RSS allocator cap. The per-thread inflate buffers (at most 1 MiB
   each), JPEG/PDF decoder internals and allocator/page-table overhead are not
   fully charged or instrumented. The E01 chunk table (4 bytes per chunk,
   about 116 MiB for a 1 TB disk in 32 KiB chunks) is outside the
   concurrent-buffer pool but is checked against `--max-memory` when the
   image opens, so a very large acquisition needs a larger `--max-memory`.
   A `--repair` whose rebuilt file would exceed `--max-memory` is declined, not
   the file: it is carved unrepaired with `repair attempted, not validated` and
   a `repair reason:` note.
   PNG decode validation has an independent expected-size bound,
   `--max-validator-memory` (256 MiB default), and streams inflation through a fixed
   64 KiB buffer. Images above that bound are reported as `validation=partial`
   without being inflated. The default benchmark path does not use decode
   validation, so the frozen figures are unaffected.
12. **Repair scope.** PDF reconstruction is limited to classic xref
    tables whose object headers and `/Root` or `/Type /Catalog` survive in the
    salvaged prefix; xref-stream-only or heavily damaged documents may remain
    `truncated` rather than be repaired. PNG crop repair covers non-interlaced
    files; JPEG crop repair covers baseline sequential, interleaved, single-scan
    files without restart intervals. Unsupported variants stay `partial`. A
    validated crop proves that the emitted rows decode and match the carved
    prefix; it does not recover bytes beyond the cut and is not byte-exact.
    Repaired outputs are excluded from exactness claims and the published
    benchmark does not enable `--repair`.
13. **Read-error scope.** The executed evidence uses synthetic E01
    sections and a failing mock `ImageSource`; no libewf-made E01, `.E02`
    multi-segment image, real block device or Windows read failure was
    available. Raw/split sectors are retried at a fixed 512-byte granularity,
    which may be narrower or wider than a device's native failure unit. VHD and
    VMDK reads are wrapped by the same policy; E01 keeps its chunk-level policy
    because wrapping it again would record one failure twice. A compressed E01
    chunk that ends early records the decoded prefix's unreadable tail. Under
    `abort`, a read error in the header search or a later pass ends the run,
    but one that first shows while a single candidate is carved only rejects
    that candidate (`UNREADABLE_REGION`, exit 3). Split gap handling is tested with synthetic
    segment files; no acquired split set with a genuinely missing segment was
    available.

---

## 7. Conclusion and Future Work

### 7.1. Conclusion

Lazare meets its stated objectives:

- Working Rust CLI supporting JPEG/PNG/PDF.
- Accurate detection and exploitation of the unallocated space of FAT32/NTFS.
- Structural parser reduces false positives and determines the correct footer.
- Reproducible benchmark comparing the same corpus and ground truth against three popular tools (not an absolutely "fair" comparison: see the search-space confound in §6.4 item 9).
- Linux/Windows binaries and documentation.

On the test corpus, Lazare unallocated achieved a perfect 100/100 exact, 0 FP. This is the result of a controlled condition, not a guarantee for every real-world image, but it shows that the filesystem-aware design and the structural parser are the right direction.

### 7.2. Future work

1. **Metadata-assisted fragmented file reassembly:** extend the two-fragment recovery stage by reading the deleted file's runlist from the MFT (NTFS) or directory entries (FAT32) when metadata remains, and measure recall/splice rate on fragmented profiles.
2. **Additional formats:** HEIC, TIFF, DOCX, ZIP, MP4; prioritize formats with a clear structure.
3. **File systems:** exFAT, FAT12, FAT16, ext2/3/4 and XFS are read by default (verified against our own writers, `mkfs.fat`/`fsck.exfat`, `mke2fs`/`dumpe2fs` and `mkfs.xfs`/`xfs_db` with the Linux kernel, not against volumes written by other implementations); APFS, HFS+ and Btrfs are not supported.
4. **Broader container support:** add EWF2/Ex01, encrypted E01, L01,
   differencing VHD, ESX/COWD and compressed streamOptimized VMDK behind the
   same `ImageSource` interface, with real acquisition-tool interoperability
   tests.
5. **Deeper validation:** decode JPEG entropy data to detect errors, fully parse PDF xref streams, and extend PNG validation beyond chunk structure, filter bytes and decoded length.
6. **Speedups:** direct I/O, `io_uring`, or memory-mapping for large images.
7. **Evaluate on CFReDS and real-world images**, adding independent ground truth.
8. **Interface:** the terminal UI and a read-only `--html-report` exist; a page that lets a person mark files to keep does not.

---

## References

1. NIST, *CFReDS Data Leakage Case*, <https://cfreds-archive.nist.gov/data_leakage_case/data-leakage-case.html>.
2. NIST, *CFReDS Hacking Case*, <https://cfreds.nist.gov/all/NIST/HackingCase>.
3. Microsoft, *FAT32 File System Specification*.
4. Linux-NTFS Project, *NTFS Documentation*.
5. ITU-T Recommendation T.81, *Digital compression and coding of continuous-tone still images*.
6. ISO/IEC 15948:2004, *PNG (Portable Network Graphics) Specification*.
7. ISO 32000-1:2008, *Document management — Portable Document Format*.
8. Foremost, <https://foremost.sourceforge.net/>.
9. Scalpel, <https://github.com/sleuthkit/scalpel>.
10. PhotoRec, <https://www.cgsecurity.org/wiki/PhotoRec>.
11. S. L. Garfinkel, *Carving contiguous and fragmented files with fast object validation*, Digital Investigation, vol. 4, pp. S2–S12, 2007, DOI: [10.1016/j.diin.2007.06.017](https://doi.org/10.1016/j.diin.2007.06.017) (DFRWS 2007; DOI page opened).
12. G. G. Richard III, V. Roussev, *Scalpel: A Frugal, High Performance File Carver*, DFRWS 2005, New Orleans, pp. 71–77, <https://dfrws.org/presentation/scalpel-a-frugal-high-performance-file-carver/> (no DOI; DFRWS page opened).
13. A. Pal, N. D. Memon, *The evolution of file carving*, IEEE Signal Processing Magazine, vol. 26, no. 2, pp. 59–71, 2009, DOI: [10.1109/MSP.2008.931081](https://doi.org/10.1109/MSP.2008.931081) (DOI page opened; Pal–Memon author order matches IEEE Xplore).
14. H. T. Sencar, N. Memon, *Identification and recovery of JPEG files with missing fragments*, Digital Investigation, vol. 6, pp. S88–S98, 2009, DOI: [10.1016/j.diin.2009.06.007](https://doi.org/10.1016/j.diin.2009.06.007) (DFRWS 2009; DOI page opened).
15. M. I. Cohen, *Advanced carving techniques*, Digital Investigation, vol. 4, no. 3–4, pp. 119–128, 2007, DOI: [10.1016/j.diin.2007.10.001](https://doi.org/10.1016/j.diin.2007.10.001) (DOI page opened).
16. R. Poisel, S. Tjoa, *A Comprehensive Literature Review of File Carving*, ARES 2013, pp. 475–484, DOI: [10.1109/ARES.2013.62](https://doi.org/10.1109/ARES.2013.62) (DOI page opened).

All citations in entries 11–16 were opened and cross-checked (authors, year, volume, pages, DOI) on the publisher/DOI pages before being included in the report; nothing was cited from memory (guide §11, Appendix F).

---

## Appendix A — Reproduction Commands

```bash
cd $LAZARE   # repository checkout, e.g. ~/lazare

# Build and test
cargo build --release
cargo test

# Create corpus
python3 bench/make_corpus.py

# Create images (requires root)
sudo python3 bench/make_images.py --lazare target/release/lazare --force

# Run the official benchmark
python3 bench/run_benchmark.py --reps 3 --out bench/results/final

# View results
cat bench/results/final/BENCHMARK.md
```

## Appendix B — Usage Examples

```bash
# Filesystem information
lazare info disk.img

# Recover only free space
lazare scan disk.img -o recovered --mode unallocated

# Scan the whole image, with reports
lazare scan disk.img -o raw-out --mode raw --no-fs \
  --json-report raw-report.json --csv-report raw-report.csv

# Scan partition 2, repair truncated files
lazare scan disk.img -o out --partition 2 --repair

# Keep embedded content
lazare scan disk.img -o out --keep-nested

# Evidence sources (auto-detection normally suffices; explicit formats shown)
lazare scan disk.001 -o split-out --input-format split
lazare scan disk.E01 -o e01-out --input-format e01
lazare scan disk.vhd -o vhd-out --input-format vhd
lazare scan disk.vmdk -o vmdk-out --input-format vmdk
cat disk.img | lazare scan - -o stdin-out --input-format stdin
```
