# Architecture

This document describes the **current structure of the source code** (0.1.0).
The decisions *why* are in [`DECISIONS.md`](DECISIONS.md).

## 1. Overview

```text
             ┌──────────────┐
 argv ─────► │ cli.rs       │  parse args, orchestrate, exit code
             └──────┬───────┘
                    │ ImageSource + open_image()   ← source image: read-only
        ┌───────────┼───────────────────┐
        ▼           ▼                   ▼
   fs::detect*   scan::run_scan      report::write_*
   (partition,   (find candidates →  (JSON schema 2 / 1,
    FAT/exFAT/    validate → filter → CSV, atomic write)
    NTFS/ext/XFS, write files, report)
    free extent)
```

The source layer is selected once by `open_image()` in `src/image.rs`; the
default raw path opens the same `RawFile` as before B-04. The additional
containers are read-only `ImageSource` implementations, so detection and carving
are unchanged.

A `lazare scan` run consists of: (1) detecting filesystem/partition
(`fs::detect_all` → `VolumeSet`), (2) selecting volumes by `--partition` (default
`all`) and building the list of extents to read (`plan_extents`: free space, allocated,
gap/unsupported unless `--no-gaps` is used), (3) scanning each extent in parallel
(`scan::run_scan`),
(4) assembling the report consisting of `volumes[]`, `regions[]`, `warnings[]`, (5) exit code
according to the degree of completeness of the evidence.

## 2. Modules

| Module | Responsibility |
|---|---|
| `src/lib.rs` | Library crate; `#![forbid(unsafe_code)]`; exports all public modules. |
| `src/main.rs` | Thin `main()`: calls `cli::run()`, maps `Err` → exit 1, prints error messages. |
| `src/cli.rs`, `src/cli/args.rs` | clap arguments (`info`, `scan`, `image`, `signatures`, `verify`, `completions`, `man`) in `args.rs`; `cli.rs` maps selection → `ScanOptions`, generates coded warnings, decides the exit code. `src/cli/image_cmd.rs` holds `lazare image` (D-132). |
| `src/cli/{config,legacy,tools_cmd}.rs` | `--config FILE` (D-158); the old `scan` option names, rewritten before parsing (D-157); `lazare verify` (D-414), `lazare completions` and `lazare man` (D-416). |
| `src/io.rs` | `trait ImageSource { len, read_at }`; `RawFile` (pread by offset, no pointer sharing between threads); `sha256_source` for `--hash-image`. |
| `src/image/*` | Read-only B-04 sources: concatenated raw segments, classic EWF-E01, fixed/dynamic VHD, flat/sparse VMDK and a stdin spool; `open_image()`/``InputFormat`` selection and `SourceIdentity` for change detection. |
| `src/util.rs` | `Extent` (offset+len) + addition/subtraction/merge/complement with overflow checking; `parse_size`, `human_size`, `file_identity`. |
| `src/fs.rs` | MBR/GPT/superfloppy detection; `Partition`, `VolumeSet`, `PartitionSel`, `Region`/`RegionKind`; `detect` (historical, 1 volume) and `detect_all` (complete); `select_volumes`, `gap_regions`, `regions()`. |
| `src/fs/fat32.rs`, `src/fs/ntfs.rs` | Read BPB/FAT table (FAT12/16/32; a FAT12/16 volume needs a media descriptor in its first FAT entry); boot sector + `$MFT` + `$Bitmap` (fixup, runlist; `$ATTRIBUTE_LIST` extension records, D-128); returns `FsInfo` with `free_extents`. |
| `src/fs/exfat.rs`, `src/fs/backup.rs` | exFAT boot sector, allocation bitmap and deleted entry sets (D-128); backup boot sectors (FAT32 sector 6, exFAT sector 12, NTFS last sector), tried only when the primary sector identifies nothing. Both are part of ordinary detection since D-133 (probe order: NTFS, FAT32, exFAT, FAT12/16, XFS, ext). |
| `src/fs/layout.rs` | Other places for the clusters of a deleted FAT or exFAT file whose chain is gone (D-827): around the clusters in use, then also around those that other deleted entries name. The metadata pass keeps one only when the content checks out. |
| `src/fs/orphans.rs`, `src/fs/{ntfs,fat32,exfat,xfs}/orphans.rs` | `--recover orphans` (D-828): one pass over the free space of a volume that remembers where old records begin, and one reader for each kind of record. |
| `src/fs/ext4.rs`, `src/fs/ext4/*` | ext2/3/4 (D-370 to D-383): superblock and group descriptors with their checksums, block bitmaps streamed group by group (`BLOCK_UNINIT` groups computed), jbd2 journal scan and in-memory replay, extent trees and indirect maps, and deleted inodes from the inode table and from journal copies, with names from directory slack. A backup superblock is tried when the primary one is gone. |
| `src/fs/xfs.rs`, `src/fs/xfs/*` | XFS (D-384 to D-396): superblock checks, one bounded B+tree walker with version 5 checksum and owner checks, free space from each group's free-space tree and free list, a log check (never replayed), and deleted files from freed inodes that kept their extent records or block map root, with names from directory free regions. |
| `src/signatures.rs` | Format registry (`FileType`), `ValidationMode` modes (`structure`/`decode`), `PdfEofMode`, scoring and `Validation`/`Status` structures. |
| `src/signatures/{jpeg,png,pdf}.rs` | Per-format analyzers: walk the structure sequentially, select the correct footer, write `notes`/`score`. The cheap check that drops a header hit before analysis is `plausible_header` in `src/scan/candidates.rs`. |
| `src/signatures/pdf_validate.rs` | Bounded structural PDF validation for `--validate decode`: cross-reference graph, trailer, object headers and catalog chain. |
| `src/signatures/repair.rs`, `src/signatures/repair_image.rs` | `--repair`: repair planning and revalidation (PDF xref/trailer rebuild, ZIP directory) and validated PNG/JPEG crops; a file is labelled `repaired` only after the rebuilt bytes pass the deep validator. |
| `src/signatures/{zip,sqlite}.rs` | DOCX/XLSX/PPTX, plain ZIP and SQLite (D-137, D-142; default set since D-141): ZIP local entries, central directory and OOXML main part (with a repair that rebuilds the directory from verified entries); the SQLite header, page count and a decode walk that accounts for every page. |
| `src/signatures/custom.rs`, `src/scan/custom.rs` | User-defined signatures from `--signatures FILE` (D-410, D-411): the TOML definitions and their limits, and the pass that carves them over the same planned extents after the built-in carve. |
| `src/signatures/{mp4,rar}.rs` | MP4 and RAR (D-142): the MP4 top-level box walk, `moov` tracks and a decode check of sample tables and NAL lengths; the RAR 4/5 block walk with header CRCs and a CRC-32 check of stored files. |
| `src/scan.rs` | Orchestration (`run_scan`, `partial_report`) of the pipeline: extent → find header (memmem, with boundary overlap) → structure validation → filter (min-score/size/dedupe/nested) → write files → `ScanReport` (D-145, LZ-13: one submodule per stage; public items keep their `scan::` paths). The last three steps run batch by batch (D-805). |
| `src/scan/{options,budget,model}.rs` | `ScanOptions` and the default limits; the time, work and memory budgets; the report data model (`ScanReport`, `CarvedFile`, `Warning`, `ToolInfo`). |
| `src/scan/{plan,candidates}.rs` | Input validation, extent plan, lazy task list and worker pool; the parallel header search and `--save-session`/`--resume`. |
| `src/scan/{carve,repair}.rs` | Carving one candidate (buffer growth, analysis, validation); `--repair` and the validation detail. |
| `src/scan/fragments/` | B-06 fragment recovery: `src/scan/fragments.rs` orchestration and fuzz entry points, `gap.rs` footers and gap evidence, `joins.rs` join candidates and the PNG CRC oracle, `head.rs` head validation and `try_fragment_join`, `kinds.rs` what B-06 knows about each file type (D-152): how its end is found and what a stitch has to show. |
| `src/scan/{filter,nested,publish,output,metadata,summary}.rs` | Post-filter (suppression, warnings); whether a larger file stores a file found inside it; which kept files are written during the carve, and their numbers (D-805); file writing, `--sync`, output limit and manifest; the deleted-metadata pass; console summary through `crate::ui`. Unit tests of the scan module are in `src/scan/tests/`. |
| `src/scan/interrupt.rs` | Cooperative Ctrl-C state for one scan: the first interrupt stops after the current work and writes a partial report. |
| `src/scan/reassemble.rs`, `src/scan/reassemble/*` | `--recover index` (D-156): an MP4, ZIP family or SQLite file followed through any number of pieces by its own index. |
| `src/scan/prob_images.rs`, `src/scan/prob_images/*` | `--recover images` (D-155, experimental): probabilistic reassembly of JPEG and PNG files in many fragments. |
| `src/fs/ntfs/{history,logfile,usn,vss}.rs` | `--recover ntfs-history` (D-153): `$LogFile`, the USN journal and volume shadow copies as sources for deleted records whose `$MFT` record was reused. |
| `src/scan/png_chain.rs` | `--fragment-max-pieces` (D-131): chained PNG chunk-CRC assembly of three to eight pieces, called from B-06's `recover_fragments`. |
| `src/session.rs` | `--save-session` / `--resume` (D-130): the discovery result as an untrusted JSON file with an image fingerprint. |
| `src/html/*` | `--html-report` (D-129): self-contained page, bounded EXIF reader, thumbnails. |
| `src/image/free_stream.rs` | `--recover free-stream`: a read-only logical stream over one volume's free extents that never reads an allocated byte. |
| `src/cli/image_cmd.rs` | Option parsing and reporting for `lazare image`; the copy itself lives in `src/imaging.rs`. |
| `src/imaging.rs` | `lazare image` (D-132): chunked copy with a temporary file, SHA-256, the unreadable-range map and the same-file refusals; raw or E01 output (D-138). |
| `src/imaging/resume.rs` | `lazare image --resume` (D-440 to D-445): the `.lazare-partial` copy, its checkpoints and the check of the copied part against the source. |
| `src/device_guard.rs` | Refuses carved files, reports and logs on the disk being recovered (D-161). |
| `src/ewf_write.rs` | EWF-E01 writer (D-138): one segment, `header2`/`header`, `volume`, `sectors`/`table`/`table2` groups of up to 16 375 chunks compressed in parallel, `data`, `error2`, MD5 `hash`, `done`. |
| `src/ui/*` | Terminal presentation: banner, log lines, progress, findings, tables and footer on stderr through one renderer thread; the engine never prints (see [`UI.md`](UI.md)). |
| `src/report.rs` | JSON, NDJSON and CSV writers for the `ScanReport` model of `src/scan/model.rs`; atomic write (temp + rename, following `--sync`); the long lists of the JSON report are written row by row (`ReportJson`, D-814); schema 1 = schema 2 without the v2 fields (`strip_v2_fields`). |

## 3. Invariants

1. **The source image is opened read-only.** Carved files are written only
   below `-o`; reports, logs, sessions and maps go to the paths given, and
   output on the source (or, by default, on its device) is refused.
2. **Reads are bounded by the extent.** A candidate never reads past the end of
   its containing extent — this is the basis for `unallocated` not touching
   allocated data.
3. **No `unsafe`, no panic on image data.** (`crates/winio`, three `unsafe`
   blocks for Windows device and handle queries, is the one `unsafe` crate:
   D-136.) `src/fs/*` and
   `src/signatures/*` deny `unwrap_used`/`expect_used`/`indexing_slicing`;
   corrupt data returns `Err` (caught and turned into a fallback/warning) or
   is discarded at the filtering step.
4. **Allocation derived from the image is capped:** `--max-memory` is one
   pool: the container index and cache, the volume maps and the scan plan are
   taken off it first, and the rest bounds discovery, carve, join, reassembly,
   metadata and write buffers; `--max-candidates` and `--time-budget` bound
   work; `--max-size`/`--max-truncated-size` and chunk sizing cap per-candidate
   and scan buffers. All offset/length operations use checked/saturating
   arithmetic. Decode validation reserves a best-effort temporary budget. PNG
   decode validation additionally checks the expected raw size at IHDR against
   `--max-validator-memory` (legacy name `--max-decode-bytes`, 256 MiB default) before inflation, then streams IDAT
   through a fixed 64 KiB buffer with lazy row/filter checks; it does not retain
   a full IDAT copy, decoded image or row-offset vector. JPEG/PDF decoder
   internals are not fully instrumented.
5. **Deterministic results:** same image + same parameters ⇒ same file names
   (`NNNNN_<ext>_<offset16hex>.<ext>`) and same list; candidates are sorted
   by offset before the carve; nested suppression of a file runs **before**
   that file is written, and a written file is never replaced or removed.
6. **Evidence is not silently skipped:** anything not read must appear in
   `regions[]`/`volumes[]` with `scanned=false` and in `warnings[]` with a
   code; exit 3 (A-07, `DECISIONS.md` D-19/D-23).

## 4. Parallelism

- The image is divided by `--chunk-size` (default 4 MiB); each chunk reads an extra 16
  boundary bytes so headers straddling a boundary are not missed, then deduplicates by offset.
- Thread count = `--threads` (0 = number of CPUs); each thread has its own buffer and
  reads only via `ImageSource::read_at` (multithread-safe with `RawFile`).
- Results are merged by offset ⇒ file output order is independent of thread completion
  order.

## 5. Errors and exit codes

- Unrecoverable programming/user errors → `anyhow::Error` → `main` prints
  `error: …` → **exit 1**; clap syntax errors → **exit 2**.
- Completed but evidence was missed (coded warnings `*_NOT_SCANNED`,
  `IMAGE_MODIFIED`, `FS_DETECTION_FAILED`, `VOLUME_PARSE_FAILED`…) → **exit 3**
  (`Warning::incomplete()` in `src/scan/model.rs`).
- A hash that does not match → **exit 5**: `lazare verify` (a carved file
  missing, changed or, with `--strict`, unlisted) and `lazare image` (the data
  differs from the MD5 or SHA-1 an E01 source stores).
- Interrupted (SIGINT/Ctrl-C) → **exit 4** after an atomic partial report with
  `interrupted: true` and `INTERRUPTED`; a second signal exits **130** (H-28).
- Informational warning (`RAW_SCANS_ALLOCATED`) does not change the exit code (D-20).

## 6. Reports

- Schema **2** (default): adds `schema_version`, `tool_info`, `input`,
  `argv`, `options`, `case_id`, `examiner`, `started_at*`, `warnings[]`
  (`{code,message}`), `volumes[]`, `regions[]`, `interrupted`; published at
  [`report.schema.json`](report.schema.json).
- Schema **1** (`--report-schema 1`): the shape of the 0.0.x development builds
  (before 2026-12-15) — the test `report_schema_one_has_the_v01_shape` locks
  the key list.
- New fields must be additive; renaming/type changes/semantic changes are breaking
  changes (see `CONTRIBUTING.md`).

## 7. Extension points

- **Adding a format:** write an analyzer in `src/signatures/<fmt>.rs`, add a
  `FileType` variant and its `FormatSpec` entry in `FORMATS` (header, ext,
  footer, validation), wire it into `analyze`/`validate_deep`, give
  `plausible_header` in `src/scan/candidates.rs` a cheap check, and add a
  fixture, a CLI contract test and a fuzz target.
- **Adding a filesystem:** in `src/fs/<fs>.rs`, return an `FsInfo` (it
  needs `free_extents` + `length` so `regions[]` tiles the image completely)
  from one of two shapes: a boot-sector probe, `looks_like_<fs>()` and
  `parse(&VolumeCtx, &boot)` (FAT, exFAT, NTFS), or a superblock probe at an
  offset, `looks_like(source, offset, len)`, `superblock_valid(&ctx)` and
  `parse(&ctx)` (ext, XFS). Register it in `fs::probe`, and in
  `fs::probe_backup` if the format keeps a backup boot sector or superblock.
- **New data source:** implement `ImageSource`; the filesystem and scan pipeline
  are unchanged. `src/image/` holds the B-04 read-only sources (split raw,
  classic E01, fixed/dynamic VHD, flat/sparse VMDK and a stdin spool), selected
  by `open_image()` and `--input-format`. The default raw path opens a single
  `RawFile` directly, which also serves raw disk and volume devices opened
  read-only (D-136); unreadable ranges are listed in the report's
  `unreadable_regions[]` (A-08).

## 8. Known limits and design debt

Recorded so they are not mistaken for regressions (review of 2026-12-22,
R30, R32 to R34); none is a correctness bug today.

- **Scale.** `SplitRaw::open` (`src/image/split.rs`) opens every segment up
  front; carved-file writes are serial through one 64 KiB buffer
  (`src/scan/output.rs`); `volume_at` (`src/scan/candidates.rs`) is a linear
  scan of the volume list; the rows of the report (`ScanReport::files`) stay
  in memory, outside `--max-memory`, until the reports are written;
  `MAX_LOGGED_REGIONS` (`src/image.rs`) is a fixed cap outside
  `--max-memory`. `docs/LIMITATIONS.md` (Resources, Scale) states the
  user-visible effect.
- **Supported caps.** A VMDK descriptor lists at most 4096 extents and is at
  most 1 MiB (`src/image/vmdk.rs`, D-534); documented in
  `docs/LIMITATIONS.md` (Containers).
- **Structure.** `ScanOptions::default()` is the library's conservative
  default (64 KiB chunks, `largest` partition, no gaps, quiet), not the CLI's
  (4 MiB chunks, all partitions, gaps on) (D-227). `src/cli.rs`,
  `src/signatures.rs` and `src/fs.rs` each still mix several
  responsibilities. There is no tracing or metrics layer; the UI sink is
  process-global (`src/ui.rs`); a Ctrl-C goes to the newest scan
  (`src/scan/interrupt.rs`); the library API is unstable by design
  (`src/lib.rs`, D-147).
- **Accepted risks.** `METADATA_UNSUPPORTED` and `METADATA_VERIFIED_ONLY` are
  not in `Warning::incomplete()` and keep exit code 0 (documented in
  `docs/LIMITATIONS.md`, Metadata). Output data (`--output -`) and the log
  release keep a blocking UI send, because dropping them would lose content
  (D-342).
