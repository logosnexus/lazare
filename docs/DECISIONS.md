# Technical decisions (Decision log)

Records decisions when the guide documentation and the actual repo differ, or
when several approaches are all valid. Each item states the context, the
decision, and the consequences.

## D-01. `guide.md` is truncated — use the guide-v1/v2/v3 set

- **Context:** `guide.md` stops at §3.5 but references §4–§12 (task ID, finding
  register, gate, phase). There is no content for the later sections.
- **Decision:** use `guide-v2.md` as the primary source for phase/task/acceptance;
  `guide-v1.md` and `guide-v3.md` for cross-checking findings and baseline. Do
  not extrapolate the missing parts.
- **Consequences:** every task ID in `docs/PROGRESS.md` comes from `guide-v2.md`.
  Parts that cannot be done are recorded as `OPEN`/`SKIPPED` instead of inventing
  new acceptance criteria.

## D-02. MSRV 1.85, no dependency downgrades

- **Context:** `Cargo.toml` 0.0.1 states `rust-version = "1.74"` but the lockfile
  pulls `clap 4.6.8`, `rayon 1.12.0`, `serde 1.0.229` — these versions do not
  guarantee a build on 1.74.
- **Decision:** raise the MSRV to **1.85**, keep the lockfile. 1.85.0 is installed
  and `cargo +1.85 check --locked` passes. CI has a separate MSRV job.
- **Consequences:** users need Rust ≥1.85; `README` and CI reflect this correctly.

## D-03. `panic = "abort"` → unwind; enable `overflow-checks` in release

- **Context (F-03):** a corrupt MFT makes the parser panic; abort turns a data
  error into exit code 134 with no fallback possible. The guide requires
  `catch_unwind`.
- **Decision:** remove `panic = "abort"`; keep the default `panic = "unwind"`; enable
  `overflow-checks = true` for release; `fs::detect_guarded` wraps
  `catch_unwind` and returns `Err`, the CLI falls back to raw with a warning
  (exit 3).
- **Consequences:** the binary is slightly larger and slower; data errors become
  controlled errors. No `unsafe` is used.

## D-04. Report schema v2, backward compatible via `--report-schema 1`

- **Context (F-13):** the 0.0.1 report lacks image hash, argv, options, commit,
  LBA/cluster, ISO timestamps, case/examiner.
- **Decision:** the current schema is **2**; all old fields keep their names and
  meanings. `--report-schema 1` removes the v2 fields from the JSON (and
  `too_large_truncated` from `stats`) so old consumers are not surprised.
- **Consequences:** the default is v2; `docs/report.schema.json` documents v2 and
  notes schema 1. The test `report_schema_one_has_the_v01_shape` locks the key
  set.

## D-05. `status` keeps the meaning "structurally complete"; add `validation`

- **Context (F-04):** `status=complete, score=100` was once read as "the file is
  usable", while a stitched-tail JPEG is still `complete`.
- **Decision:** keep `status` for compatibility; add
  `validation ∈ {structure, decoded, partial, unverified}` and
  `validated_bytes`; add `--validate decode`.
- **Consequences:** `complete` = header/footer found and structure valid, **does
  not** guarantee decodability. The README states this clearly.

## D-06. `FsInfo.data_start` and the real cluster number

- **Context:** the 0.0.1 report derived clusters from `offset - fs.offset`, which
  is wrong for FAT32 (cluster 2 starts after the FAT tables) and NTFS.
- **Decision:** add `data_start` = absolute offset of the first data cluster
  (FAT32: after reserved+FAT; NTFS: start of volume). The reported `cluster` is
  the on-disk number: FAT32 = index + 2, NTFS = index.
- **Consequences:** cluster numbers match `istat`/`fsstat`; the test
  `filesystem_aware_scan_uses_free_extents_only` checks cluster 3.

## D-07. PDF boundary: `%PDF-` only after `%%EOF`

- **Context (F-02):** an uncompressed embedded PDF containing `%PDF-` was treated
  as a new document, cutting off the outer PDF.
- **Decision:** a `%PDF-` starts a new document only when it immediately follows
  `%%EOF` (ignoring whitespace); `%PDF-` inside a stream/attachment belongs to
  the current document.
- **Consequences:** R3 passes; a PDF containing a PDF is carved intact, the inner
  PDF is subject to nested suppression.

## D-08. PDF early-EOF: read more when the tail "may still contain a revision"

- **Context (F-01):** the first read window hit the `%%EOF` of the first part
  (linearized) or of an older version in an incremental update and finalized
  too early.
- **Decision:** in `smart` mode, if the selected `%%EOF` touches the end of the
  buffer, or the tail to the end of the window consists only of ASCII
  whitespace, or the tail contains `xref/startxref/trailer/ obj`, return
  `Need::More` instead of complete. Do not read more if NUL/JPEG/garbage follows
  `%%EOF`.
- **Consequences:** linearized/incremental PDFs are carved fully; the NUL padding
  after a PDF is not swallowed. R1, R2 pass; early EOF + incremental tests.

## D-09. PNG salvage: valid prefix instead of discarding everything

- **Context (F-05):** a PNG missing IEND or with a corrupt chunk was discarded
  entirely, losing the still-good leading part.
- **Decision:** if a valid IHDR + IDAT is present and an invalid chunk type is
  encountered, return the prefix ending at the last valid chunk; status
  `truncated`, write `validated_bytes`.
- **Consequences:** R4b passes; the output can be partially opened. Do not mark
  `decoded` if IEND has not been passed.

## D-10. Check baseline JPEG with a self-written MCU count

- **Context (F-04):** `jpeg-decoder` may forgive a stitched image; splice detection
  is needed.
- **Decision:** write `strict_baseline_scan` that reads the file's own Huffman
  table, counts MCUs and compares with SOF; apply only to single-scan baseline
  sequential. Progressive/arithmetic/multi-scan cases return `None` (no
  conclusion).
- **Consequences:** stitched JPEG → `validation=partial`; valid corpus images
  remain `decoded`. `jpeg-decoder` is used only for `--validate decode`, not used
  as an oracle in the benchmark.

## D-11. Remove `ScanStats.trimmed_tail`

- **Context:** this field was never incremented (dead field) and is not in the
  published schema.
- **Decision:** remove it from the struct and from schema 1; schema 2 does not
  have it either.
- **Consequences:** no behavior change; one less misleading field.

## D-12. Keep historical defaults

- `--align none`, `--validate structure`, `--max-truncated-size 16M`,
  `--min-score 50`, `--chunk-size 4M` (CLI 0.0.1), `--pdf-eof smart`.
- **Rationale:** the requirement is to preserve the CLI and the published results.
  The new improvements (decode, align, schema v2) are optional or additive.

## D-13. `--chunk-size` default 4 MiB

- **Context:** guide A-03 suggests starting at 4–64 KiB; the 0.0.1 code uses 4
  MiB for the parallel scan phase.
- **Decision:** keep 4 MiB so as not to change historical performance/results;
  the parser still reads incrementally within the `--max-size` budget. Tests use
  64 KiB to run faster.
- **Consequences:** default behavior is unchanged; users can lower it to save
  memory.

## D-14. Nested suppression before writing

- **Context (F-14):** 0.0.1 wrote files and then deleted nested files, leaving
  dangling output and wrong logs.
- **Decision:** sort candidates by offset/size, decide nesting in memory before
  `write_outputs`; the console prints only final files.
- **Consequences:** no temporary files are deleted; `stats.suppressed_nested`
  still counts.

## D-15. Do not use a library as an oracle for the benchmark

- **Context:** guide A-04 forbids using the same library both as validator and
  as oracle.
- **Decision:** the benchmark scores by original SHA-256 and footer
  normalization; Pillow is used only for manual checks/CFReDS, not to compute
  Lazare TP/FP.
- **Consequences:** exact/usable metrics are independent of Lazare's validator.

## D-16. Published figures remain unchanged; 0.0.2 does not re-run the full benchmark

- **Context:** `bench/results/final` is the source of every number in
  README/REPORT. Re-running all 5 configurations × 3 times takes time and may
  skew the numbers due to the environment.
- **Decision:** freeze the old baseline (`bench/results/baseline-v0.1/`), **do
  not** modify `final/`. Verify that the carving regression on 4 images (1 run)
  matches ground truth byte-for-byte before release. Do not publish new
  benchmark numbers for 0.0.2.
- **Consequences:** the README states clearly that the figures are from 0.0.1
  and have been verified to leave carving behavior unchanged; all
  report/validation improvements are additive.

## D-17. Fuzz/coverage/CI: record SKIPPED instead of claiming

> Historical status. Local fuzz, coverage and supply-chain runs and a GitHub
> Actions run were later executed; see D-25/D-26/D-28 and `docs/VALIDATION.md`.

- **Context:** the environment initially had no nightly/cargo-fuzz,
  cargo-llvm-cov, actionlint, cargo-deny or cargo-audit, and has no GitHub
  runner. `cargo-audit` and `cargo-deny` were later installed locally.
- **Decision:** write the full targets/CI/config, compile-check what can be
  checked, but **do not** claim that fuzz/coverage/CI was run. Record SKIPPED in
  PROGRESS and REVIEW_RESPONSE.
- **Consequences:** reviewers can clearly see what has not been verified.
  Local `cargo audit` and `cargo deny check` results are recorded in PROGRESS
  and DEPENDENCIES; no GitHub Actions run is claimed.

## D-18. Do not create a lockbox before a frozen protocol exists

> Historical status. The repository was later tagged `protocol-v1` and
> `protocol-v1.1`, and the lockbox was executed once at D-26/D-28.

- **Context:** C-10 requires tagging the protocol before running the lockbox once.
  The repo is not a git repo so it cannot be tagged; the lockbox dataset (seed
  1001–1020) has not been generated.
- **Decision:** do not run the lockbox, do not publish any lockbox numbers.
  `docs/BENCHMARK_PROTOCOL.md` states the status clearly: "pre-registered, not
  executed".
- **Consequences:** avoid "burning" the lockbox; conclusions are based only on
  the D1 dev-set.

## D-19. A-07 (step 1): keep the default `--partition largest`, coded warnings, exit 3

> Historical status of step 1. Step 2 was approved by the user and implemented
> at **D-23**; the lines below describe the behavior before the default was changed.

- **Context:** guide §6 A-07 (step 1) requires that no volume/gap be skipped
  without notice; changing the default to "scan all" is STOP-AND-ASK (§3.5). At
  that time there was no confirmation to change the default.
- **Decision:**
  - `--partition largest|all|<N>` (default `largest` = historical 0.0.1 behavior).
  - `--include-gaps` raw-scans the gap regions + unsupported partitions.
  - Report schema v2 adds `volumes[]` and `regions[]`
    (`kind = free|allocated|gap|unsupported`, `offset`, `len`, `scanned`,
    `partition_index`) and `warnings` becomes an object `{code, message}`.
  - Coded warnings for "not fully scanned": `VOLUME_NOT_SCANNED`,
    `GAP_NOT_SCANNED`, `VOLUME_UNSUPPORTED`, `FS_DETECTION_FAILED`,
    `IMAGE_MODIFIED` ⇒ exit **3** (finished but incomplete). `--partition all`
    writes to `part1/`, `part2/`, …
  - `--no-fs` / `--offset` are deliberate user choices ⇒ no region computation,
    no warnings.
  - Within a *selected* volume, free/allocated is decided by `--mode` — that is
    mode semantics, not a warning (the principle "warning = evidence skipped",
    not "skipped by design").
- **Consequences:** a default run on the benchmark MBR image (gap 2 MiB) now
  exits 3 with `GAP_NOT_SCANNED`; `bench/run_benchmark.py` accepts codes 0 and 3
  for lazare. The carved file counts remain 30/30/20/20, matching the published
  SHA-256.

## D-20. `RAW_SCANS_ALLOCATED` no longer causes exit 3

- **Context:** 0.0.1 pushed the warning "raw mode also scans allocated clusters"
  into the general list ⇒ exit 3. In A-07, exit 3 means "evidence skipped"; raw
  mode reads *everything*, so nothing is skipped.
- **Decision:** keep the warning (code `RAW_SCANS_ALLOCATED`, informational) in
  stderr/report but **do not** put it in the `incomplete()` group.
- **Consequences:** `lazare scan --mode raw` on an image with no filesystem now
  exits 0 instead of 3. This is a deliberate behavior change from 0.0.1,
  documented here as required by guide §7 (every change must have a decision).

## D-21. NTFS: sector count = field + 1 (off-by-one)

- **Context:** the NTFS boot sector (offset 0x28) stores "number of sectors of
  the volume − 1" because the backup boot sector is in the last sector. The old
  parser used the value directly ⇒ the volume was 1 sector short, `$Bitmap`
  (1,984 B = 15,872 clusters) was larger than the computed cluster count
  (15,871) and `regions[]` did not tile the image completely.
- **Evidence:** on `bench/images/all-deleted_ntfs.img`: field = 126,975,
  partition = 126,976 sectors; the backup boot sector (OEM `NTFS`) is at sector
  126,975 of the partition, sector 126,974 is zeros.
- **Decision:** `volume_sectors(field, available) = field + 1` clamped by
  `available` (a truncated image must not be read past its end). There is a unit
  test (`volume_sector_count_includes_the_backup_boot_sector`).
- **Consequences:** `regions[]` tiles the image completely; FAT32/NTFS carving is
  unchanged (verified 100/100 files matching the published SHA-256).

## D-22. Naming deviations from guide §8.1/§8.4 (trusted repository)

- **Context:** guide §0.5 allows keeping a trusted repository's conventions
  instead of forcing mass renames; §8.1/§8.4 are architecture suggestions.
- **Decision — keep the current names:**
  - `--validate structure|decode` instead of `structure|deep`; the default mode
    remains `structure` (D-05/A-04).
  - Field `validation` (0.0.1) instead of renaming it to `validity` — renaming
    would break JSON compatibility, contrary to "additive only".
  - Flat module layout (`src/fs`, `src/signatures`, `src/scan.rs`,
    `src/report.rs`, `src/cli.rs`) instead of `volume/format/engine/report/cli`.
    Behavior and the public API do not depend on file paths.
  - `unreadable_regions[]`, `checks[]`, `src/volume/` do not exist yet: they
    belong to A-08 (`--on-read-error`) and A-04 (validity model), which are not
    at that stage yet.
- **Consequences:** REVIEW_RESPONSE records these items as OPEN/on-schedule, not
  omitted.

## D-23. A-07 step 2: change the default to "all volumes + all gaps" (approved)

- **Context:** guide §6 A-07 step 2 and §3.5/§3.4 require user confirmation, a
  **Changed** entry in the CHANGELOG, a flag to restore the old behavior, and a
  minor bump. The user answered "Flip default to all+gaps" when asked directly
  on 2026-11-19; D-19 records the step 1 status before this decision.
- **Decision:**
  - Default `scan`: `--partition all` + gap/unsupported extents are included in
    `plan_extents`; `info` also reports all volumes/gaps as `scanned=true`.
  - New flag `--no-gaps` to exclude gap/unsupported; `--include-gaps` remains
    accepted (meaning unchanged) for compatibility with old scripts. The two
    flags conflict with each other.
  - `--partition largest --no-gaps` restores exactly the 0.0.1/step 1 results:
    one volume, coded warnings, exit 3.
  - Coded warnings and exit 3 still apply to every run that *actually* skips
    evidence (including deliberate exclusions).
  - The minor version is already **0.0.2** (0.0.1 → 0.0.2); the CHANGELOG
    **Changed** entry documents the behavior change and the restore flag.
- **Benchmark consequences:** `bench/run_benchmark.py` explicitly passes
  `--partition largest --no-gaps` to every Lazare command to keep the search
  space and the published 0.0.1 figures unchanged; no `--full` re-run, no figure
  changes. `scripts/review_repro.py` R8 checks all four modes (default, restore,
  `all --no-gaps`, `--include-gaps`). New green baseline:
  `docs/baseline/A-07_green_v0.0.2_step2.txt`.
- **Other consequences:** `docs/REVIEW_RESPONSE.md`, README, ARCHITECTURE and
  PROGRESS are updated; the CLI contract tests add a case for restoring the old
  behavior. No subcommand/field/file-name format names are changed.

## D-24. English-only documentation and report rename

- **Context:** the user requested that Lazare use English for all documentation,
  comments and reports, and that the technical report be renamed to
  `docs/REPORT.md`.
- **Decision:** translate the remaining prose in README, release docs, `docs/`
  and `bench/results/cfreds/README.md`; keep every command, flag, ID, hash,
  version, date, count, benchmark figure, URL, DOI and citation unchanged; and
  update all references to the report path. Source comments and user-facing
  report strings were already English.
- **Consequences:** `docs/REPORT.md` is the sole technical report. Table
  captions use `Table 1…16`, and numbers use English separators. CLI behavior,
  JSON/CSV fields, warning codes and frozen benchmark results are unchanged.

## D-25. Fuzz, coverage and CI: replace SKIPPED with measured evidence

- **Context:** D-17 recorded fuzz runtime, coverage and GitHub CI as SKIPPED
  when the tools or runner were unavailable.
- **Decision:** install `cargo-fuzz` with nightly, `cargo-llvm-cov` and
  `actionlint`; run seven fuzz targets for 60 seconds each, measure line
  coverage with `scripts/coverage.sh`, and record the real GitHub Actions runs.
  Because measured coverage is 63.42%, set the honest CI/local floor to 60%
  rather than the aspirational 80%.
- **Consequences:** 18,520,025 fuzz executions with no crashes; 2859/4508 lines
  covered; GitHub run `44548142275` succeeded. Evidence is in
  `docs/VALIDATION.md`; no 80% coverage claim is made. GitHub's scheduled fuzz
  matrix remains skipped on push events, so local fuzz evidence is the actual
  runtime evidence.

## D-26. Freeze protocol-v1, then disclose the pre-execution v1.1 builder fix

- **Context:** the protocol required a tag before any lockbox result was
  viewed. The first generation attempt showed that 19 of the fixed seeds
  1001–1020 failed the existing corpus builder's own 4096-byte NTFS
  non-residency guard for `pdf_08_small_text.pdf`.
- **Decision:** keep `protocol-v1` as the frozen protocol record; with user
  approval, change only that builder padding value from 6 to 10, create
  `protocol-v1.1` before regenerating or viewing the dataset, and disclose the
  correction in PROGRESS and VALIDATION. No carving, scoring, runner, config or
  protocol-text change was made.
- **Consequences:** all 20 seeds pass the guard; the lockbox was generated from
  the v1.1 builder. Results are single-use evidence, never a tuning signal.

## D-27. Replace invalid actionlint GitHub Action with a pinned direct install

- **Context:** the first two GitHub runs failed because
  `rhysd/actionlint-action@v1` resolves to a non-existent repository.
- **Decision:** install actionlint 1.7.12 from its release tarball in the
  workflow and run `actionlint .github/workflows/*.yml` directly.
- **Consequences:** the CI-fix commit's GitHub run `44548142275` completed with
  all jobs successful. The local gate uses the same actionlint version.

## D-28. Run the lockbox and full benchmark into new result directories

- **Context:** protocol execution evidence was still missing, and the 0.0.1
  figures in `bench/results/final` had to remain frozen.
- **Decision:** run `scripts/lockbox_run.sh` exactly once into
  `bench/results/lockbox-v1`, and `scripts/benchmark_full.sh` into a fresh
  `bench/results/full-0.0.2`; verify dataset and result checksums; compare the
  full run with `bench/results/final` but do not change published figures or
  code.
- **Consequences:** lockbox 100/100 runs and full benchmark 60/60 runs were
  successful; all 20 full-run rows are metric-identical to 0.0.1. Frozen result
  directories are untouched; D2–D7, same-search-space baselines, ablations,
  block metrics and advanced statistics remain OPEN.

## D-29. Add B-04 evidence sources without changing the raw path

- **Context:** B-04 required E01, split raw, VHD, VMDK and stdin support, while
  the frozen benchmark/lockbox evidence and the published raw-image behavior
  had to remain untouched.
- **Decision:** keep `RawFile` as the default for ordinary raw images and add
  new read-only `ImageSource` implementations under `src/image/`. `open_image()`
  selects a container by magic bytes and segment naming, and
  `--input-format` forces an explicit choice. Stdin is spooled to a temporary
  file because the scanner requires random access. Unsupported container
  variants fail explicitly instead of returning partial data.
- **Consequences:** five fixture tests verify byte-for-byte reads, stable source
  identity for disk-backed containers, and stdin report identity; the full gate
  and benchmark smoke stay green. Recognized EWF2/Ex01, L01/Lx01, LVF,
  differencing VHD, ESX/COWD and compressed streamOptimized VMDK variants fail
  explicitly. Encrypted E01 is not supported and is not guaranteed to be
  detected before parsing; the dynamic VHD reader ignores the per-sector
  presence bitmap inside an allocated block. Frozen results, figures, protocol
  text and dist binaries are unchanged.

## D-30. B-06 stays opt-in and deep-validates every stitch

- **Context:** B-06 required bounded bifragment gap carving, while the frozen
  0.0.1 benchmark results, published figures and default raw-image path had to
  remain unchanged.
- **Decision:** add `--fragment-recovery` (off by default) plus `--max-gap`,
  `--max-frag-candidates` and `--frag-time-limit`. A stitch is attempted only
  between two cluster-aligned fragments inside a detected volume. Head and tail
  boundaries are enumerated under the stated bounds; candidate joins are scored
  by explained filler/header evidence and bounded by a work-unit budget. A
  stitch is written only when the authoritative `validity` is `verified`.
  Stitched records use `source="bgc"` and add optional `fragments[]`, `checks`,
  `confidence` and `alternatives`; those JSON fields are omitted when the stage
  is disabled. D-53 supersedes the original increasing-gap ordering and
  `validate_deep == Decoded` acceptance rule after H-29.
- **Consequences:** S12-style interleaved JPEG, PNG and PDF fixtures recover both
  source files byte-exactly, and no stitched file is reported as verified
  without the validator. The implementation is limited to two fragments, has no
  metadata/runlist-assisted reassembly, and remains opt-in. A D1-style
  development profile now supplies recall, splice-rate and junk-FP evidence;
  see D-53. The default scan, frozen results, protocol text and dist binaries
  are unchanged.

## D-31. Enforce `--max-memory` before allocation and retention (R-01)

- **Context:** `--max-memory` was previously compared with the summed size of
  retained outputs only after carving had completed. A dense or hostile image
  could therefore allocate many carve buffers and retain every carved result
  before the limit was checked.
- **Decision:** introduce a shared `MemoryBudget`/`BudgetGuard`. Carve buffers
  reserve their bytes before allocation and before each growth step; a carved
  result keeps its reservation while retained and is released when
  post-filtering discards it; kept results stay charged through output writing.
  B-06 join buffers and accepted stitches use the same budget. Carve
  work is batched by budget and worker count; a shared counter stops candidate
  collection as soon as `--max-candidates` (default 1,000,000) is exceeded, and
  `--time-budget` bounds long-running scans.
  The new options are additive and recorded in report schema v2; schema 1 is
  unchanged.
- **Consequences:** budget exhaustion aborts the scan instead of allowing
  unbounded retention, and three `tests/memory_budget.rs` tests cover early
  failure and the candidate bound. Carving, scoring, output naming and the
  frozen raw-image path are unchanged. `--max-memory` is a scan-time budget for
  carve buffers, retained outputs and B-06 stitches, not a total process-RSS
  allocator cap; JPEG/PDF decoder internals are not fully instrumented.

## D-32. Bound PNG decode validation before inflation (R-02)

- **Context:** the PNG decode validator copied every IDAT payload into one
  `Vec`, inflated into a second `Vec` with `read_to_end`, compared the decoded
  length only after decompression, and built a row-offset `Vec<usize>`. A
  compressed image with hostile dimensions or a high expansion ratio could
  exhaust memory even when `--max-memory` was set, because that budget did not
  cover the validator.
- **Decision:** derive the expected filtered-scanline size from IHDR and check
  it against a validator budget before creating an inflater. The default is
  `DEFAULT_MAX_PNG_DECODE_BYTES` = 256 MiB; `--max-decode-bytes` configures it
  and `ValidationLimits::new(0)` selects the default rather than disabling the
  guard. A larger image is downgraded to `Validation::Partial` before any IDAT
  byte is inflated. Accepted images are inflated incrementally with
  `flate2::Decompress` into a fixed 64 KiB buffer, with filter bytes checked by
  a lazy row cursor that also handles Adam7 without a row-offset vector. The
  old `validate_deep` signature remains and uses the default limit;
  `validate_deep_with_limits` is used by the scan and B-06 paths.
- **Consequences:** four `tests/png_decode_budget.rs` tests cover extreme
  dimensions, an explicit small budget, a 50,335,744-byte expansion with a
  peak-RSS assertion, and an invalid filter byte. Report schema v2 records the
  effective `options.max_decode_bytes`. The PNG path no longer retains the full
  IDAT copy, decoded image or row offsets. JPEG/PDF decoders are outside this
  bound and are not claimed to be fully instrumented. `--validate structure`
  remains the default; the frozen benchmark, lockbox results, figures, protocol
  text and dist binaries are unchanged.

## D-33. Adopt `harness.md` as the remediation baseline (supersedes D-01)

- **Context:** `harness.md` (745 lines, SHA-256 recorded by the user in the
  harness header check) was supplied on 2026-11-21 as the unified remediation
  harness merged from five independent reviews. `docs/guide.md` is not present
  in the repository at the time of adoption; the harness is self-contained for
  the work it requires, and the user was asked to supply `docs/guide.md` (924
  lines, expected sha256 `2a7307e1a4503d0830a5cdbc5d469ea347255414357b10e62405ad3f3afb1cc5`).
- **Decision:** Place `harness.md` at the repository root and follow its phase
  order. D-01 remains historical context for the pre-harness guide-v1/v2/v3
  work; from this point the harness is the active instruction set. HEAD is
  `0.0.3-dev` (P0.9/ADR-H9) to distinguish it from released 0.0.2.
- **Consequences:** Phase 0 baseline work starts from commit `606863d` (clean
  tree, one commit ahead of `a6203c4` with R-01/R-02 already applied). Any
  finding not reproduced is recorded as `NOT-REPRODUCED` with evidence, not
  silently dropped.

## D-34. H-19 stage 1 PDF validation honesty vs B-06 stitch acceptance (E-1)

- **Context:** H-19 stage 1 changes PDF deep validation to return
  `Validation::Unverified` with an explicit lexical-only note, never
  `Validation::Decoded`, because the current check validates startxref/xref
  structure but not PDF content. The B-06 fragment recovery path
  (`try_fragment_join` in `src/scan.rs`) and S12 acceptance test
  (`tests/fragment_recovery.rs`) previously required `Validation::Decoded` for
  all stitched outputs.
- **Decision:** Keep H-19 honest. B-06 accepts `Validation::Decoded`, or for
  PDF only `Validation::Unverified` when the validation notes include
  "startxref target validated" (lexical-validated case). S12 is updated with an
  E-1 comment: PDF BGC stitches assert `Unverified` plus the lexical-validation
  note; JPEG/PNG still assert `Decoded`. No PDF carve is labeled Decoded.
- **Consequences:** B-06 PDF recovery remained possible with an honest label
  during stage 1. D-46 supersedes the stage-1 label for PDFs that pass the new
  structural checks. D-53 later removes the lexical-validated `Unverified`
  B-06 acceptance path entirely: stage 2 permits a clean PDF to be `verified`,
  but a B-06 stitch must still be `verified` after deep validation.

## D-35. E01 chunk cap and read-error policy (H-11, H-22)

- **Context:** an E01 header can declare a chunk size derived from
  `sectors_per_chunk × bytes_per_sector`. A hostile value of 2^27 sectors at
  512 bytes/sector previously drove a 64 GiB allocation in `load_chunk`. Real
  EWF images use 32 KiB or 64 KiB chunks. Separately, a damaged or short final
  chunk aborted the entire scan, losing results already obtained.
- **Decision:** cap declared chunks at `MAX_EWF_CHUNK = 64 MiB`, validate
  `bytes_per_sector` as a plausible power of two in 128…65,536, and allocate
  with `try_reserve_exact`. The default `--on-read-error` is `zero-fill` as
  confirmed by the user in harness §3.6; `abort` restores the old behaviour and
  `skip` is reserved for candidate-level skipping. Unreadable ranges are
  recorded in `OpenedImage.unreadable_regions` for report surfacing.
- **Consequences:** `info` and `scan` reject a 64 GiB-declaring E01 in a few
  milliseconds with a typed error. A short final chunk is read at its logical
  length; both short-checksum and full-chunk-checksum variants are accepted.
  The frozen benchmark, default raw path, output naming and schema 1/2 legacy
  fields are unchanged.

## D-36. Shared decode-validator memory budget (H-05)

- **Context:** R-02 bounded PNG inflation with `--max-decode-bytes`, but the
  harness requires one flag to cover every decode validator, including the
  JPEG frame allocation addressed by H-06. Keeping the old name as the only
  public option would leave the documentation and report semantics split.
- **Decision:** `--max-validator-memory` is the authoritative name (default
  256 MiB). `--max-decode-bytes` stays as a visible alias for compatibility.
  `ValidationLimits` carries the effective value in both fields; report schema
  2 adds `options.max_validator_memory` while retaining
  `options.max_decode_bytes`. Zero selects the default rather than disabling
  the bound.
- **Consequences:** PNG and JPEG validators share one deterministic budget and
  no decode validator may claim more than that budget for one candidate. The
  legacy report field keeps its type and meaning, and schema 1 is unchanged.

## D-37. JPEG frame-claim budget and entropy plausibility (H-06)

- **Context:** `jpeg-decoder` allocates the frame from SOF dimensions before
  consuming entropy data. A v2 runtime test with a 65,535×65,535 SOF was
  killed at 5,948 MiB RSS. The existing `--max-memory` could not prevent it
  because decode validators were outside that budget.
- **Decision:** before invoking the decoder, compute
  `width × height × components` with checked arithmetic and compare it with
  `--max-validator-memory`; an excess is `validation=unverified` with a note
  naming the budget. For Huffman-coded frames only, also reject claims above
  twice the optimistic entropy capacity: each 8×8 block needs at least two
  bits (DC symbol plus EOB), i.e. at most 256 samples per entropy byte, so the
  guard uses 512 samples per input byte. Arithmetic-coded SOF9+ frames are
  exempt from the entropy check because they do not use Huffman tables.
- **Consequences:** locally measured 20,000×20,000 and 65,535×65,535 patched
  JPEGs both finish in ≤ 0.01 s at about 9 MiB RSS and are labelled
  `unverified`; structure mode is unchanged. The plausibility rule is an
  anti-OOM guard, not a general JPEG authenticity test.

## D-38. `--max-memory` as a working-memory budget (H-08)

- **Context:** R-01 retained every carved byte until a post-hoc sum was
  compared with `--max-memory`. Hostile inputs therefore allocated the whole
  output before the check, and an excess exited 1 with no report. The harness
  requires streaming writes, typed coded warnings and exit 3 for limit events.
- **Decision:** the flag now bounds concurrent working buffers only. Carving
  produces `(source ranges, transformation, analysis, SHA-256)` descriptors;
  the write stage re-reads ranges with a bounded scratch buffer, hashes while
  writing to a temporary file, verifies the digest, then atomically renames.
  A digest mismatch yields `SOURCE_CHANGED` and no output file. The budget is
  a blocking permit pool: a request bigger than the whole budget is a
  deterministic `CANDIDATE_SKIPPED_BUDGET`; otherwise the caller waits, and
  growth first drops the old buffer and permit to avoid deadlock. Decode
  validator scratch remains governed by `--max-validator-memory` and cannot
  raise the shared ceiling.
- **Consequences:** cumulative output may exceed `--max-memory` without being
  discarded; no result depends on `--threads` or scheduling. Every budget or
  source-change event is a coded warning in the JSON report and makes the CLI
  exit 3. The double-read cost is measured under G8 rather than hidden behind
  a hybrid retain/stream path.

## D-39. Work-unit and wall-clock budgets (H-09)

- **Context:** the old `--max-candidates` and `--time-budget` aborted with
  exit 1 and no report, and there were no limits on per-candidate analyzer /
  validator work or cumulative output. Reviews require deterministic work-unit
  limits, a flagged wall-clock safety net, coded warnings and a partial report.
- **Decision:** `--max-candidates` (default 1,000,000) uses a two-pass
  deterministic allocation: fixed tasks from `--chunk-size` (never `--threads`)
  are counted in a cheap lexical pass, then the exact global budget is handed
  out in task order before candidate records are built. An over-budget image
  therefore keeps the same prefix regardless of scheduling, while a limit at
  or above the true candidate count never drops candidates spuriously.
  `--max-work-per-candidate`
  (default 256 MiB; `0` = unlimited) counts bytes handed to analyzers and deep
  validators. `--max-output` (default 4 GiB; `0` = unlimited) stops before the
  next output that would exceed the cap. These limits are deterministic and
  emit `CANDIDATE_LIMIT`, `WORK_LIMIT` and `OUTPUT_LIMIT`. `--time-budget SECS`
  remains wall-clock (`0` = unlimited by design); expiry is latched across all
  stages, emits `TIME_LIMIT` and sets `nondeterministic_stop: true`. Every
  event writes a report and exits 3.
- **Measurements (release build, 2026-11-21):** D0 `bench/images` cases used
  27–41 candidates and wrote 6,327,552–14,259,990 bytes; the lowest
  `--max-work-per-candidate` that avoided `WORK_LIMIT` on the largest raw D0
  case was 8,323,072 bytes. S9-4M flood16 produced 262,144 candidates, 0 bytes
  written and needed at least 65,536 bytes of per-candidate work; S10
  flood512/64 MiB produced 129,804 candidates, 0 bytes written and also needed
  65,536 bytes. No default limit triggered on any measured scenario.
- **Residual evidence gap:** CFReDS RM#2 artefacts are not present in the tree
  and were not re-run for this decision; the defaults leave roughly 30× headroom
  over the largest measured per-candidate work and 280× over the largest
  measured candidate count, but no claim is made about that unavailable data.

## D-40. Panic containment boundary (H-10)

- **Context:** the independent reviews found `catch_unwind` only in filesystem
  detection. Candidate analysis/validation inside rayon, B-06 join attempts and
  container opening had no containment. No natural panic fixture was available;
  v2/v5 mutation runs only recorded exit codes, so this was a latent
  defence-in-depth gap rather than a reproduced crash.
- **Decision:** each candidate's work is wrapped in
  `catch_unwind(AssertUnwindSafe(…))`; a panic becomes an `InternalError`
  record with source offset, file type and message, increments
  `stats.internal_errors`, adds a `CANDIDATE_PANIC` incomplete warning and exits
  3, while the remaining candidates are still carved. Each B-06 join attempt is
  wrapped separately. `open_image_with_options` wraps all container parsers and
  converts a panic into an `anyhow` error, so `info`/`scan` fail with an error
  instead of unwinding. `Cargo.toml` now explicitly keeps `panic = "unwind"` in
  the dev and release profiles, with a test that reads the manifest.
- **Test seam:** a `#[doc(hidden)]` static and, for the Python repro, the
  `LAZARE_TEST_PANIC_AT_OFFSET` environment variable inject a panic into one
  candidate. There is no visible CLI flag and production never sets the seam.
  X06 now asserts a report with one `internal_errors[]` record, one counted
  error, the `CANDIDATE_PANIC` warning, exit 3 and the healthy candidate still
  written. No claim is made about fuzz execution or natural panic discovery.

## D-41. Parser fuzz coverage and fixtures (H-14)

- **Context:** four independent reviews found fuzz coverage only for the seven
  original targets. The new E01, VHD, VMDK, split-raw, `open_image` dispatch and
  B-06 join paths accept attacker-controlled bytes but had no target, and
  `tests/evidence_formats.rs` contained one-off container builders that could
  not be reused by a fuzzer or by property tests.
- **Decision:** a hidden `src/image/fuzz_support.rs` module owns bounded
  builders and mutators. Fuzz bytes choose small, plausible variants of the
  same on-disk layouts used by the evidence-format tests; all sizes are capped
  before allocation. When fuzz input already has recognised EWF, VHD or VMDK
  magic it is written through unchanged, so committed seeds reach the real
  parser paths. `examples/gen_fuzz_seeds.rs` regenerates the deterministic
  seeds, including the hostile X07 huge-chunk sample and the X08/X09 VMDK
  samples. The global `*.E01` ignore rule is narrowed only for
  `fuzz/corpus/**` so those seeds are committed source fixtures.
- **Boundary:** `fuzz_fragment_join` intentionally calls `try_fragment_join`
  without the production `catch_unwind` wrapper so libFuzzer can report a
  panic. This changes no CLI behaviour; H-10 containment remains at the scan
  boundary. Real-tool E01 and VMDK fixtures were SKIPPED rather than invented
  because `ewfacquire`, `ewfexport` and `qemu-img` are unavailable. No crash
  was found, so no entry was added under `tests/fixtures/crashes/`.
- **Evidence:** six targets ran 60 s each with 235,272 executions and no
  crash, timeout, OOM or artifact; five structured-mutation property tests
  exercise the shared builders. The original seven-target run remains a
  historical result and is not presented as a post-change run. Full counts
  are in `docs/PROGRESS.md` and `docs/VALIDATION.md §4`.

## D-42. H-15 parallel-carve performance scope

- **Context:** the reviewer recorded a ~1.6x parallel slowdown in the 0.0.2
  musl package, while several source-build reviews did not reproduce it. X23
  was re-timed on 2026-11-22 with three runs per arm.
- **Decision:** close H-15 as a measured, packaged-release issue. The current
  glibc source build is faster with the default thread count (0.489 s at
  `--threads 1` versus 0.156 s default on the X23 flood image); only the
  stale 0.0.2 musl dist binary is slower (0.694 s versus 2.436 s, 3.51x).
  That binary predates the streaming-write and buffer-reuse work in H-08, so
  no source change is justified by this evidence.
- **Constraint:** no allocator change is made without STOP-AND-ASK, and no
  performance tuning is done on lockbox or published results. The approved
  end-of-harness 0.0.3 dist rebuild must be timed separately before claiming
  anything about the packaged 0.0.3 binary.

## D-43. Authoritative validity model (H-16)

- **Context:** the legacy `status=complete` and `score=100` fields were being
  read as a content guarantee, while default `--validate structure` never
  checked payload bytes. Existing `validation` has a compatibility contract
  (D-22), so renaming or changing it is not acceptable.
- **Decision:** add required, additive per-file `validity` and `checks[]`
  fields. `validity` follows ADR-H1 (`verified`, `structural`, `suspect`,
  `partial`, `repaired`); checks are `{name, ok: true|false|null, note}` and
  describe only work actually performed. Summaries, console lines, the CSV's
  final column and manifest comments use the new label; `structural` is always
  printed as "content not checked". `validated_bytes` is the contiguous
  prefix whose content was checked, not the carved length.
- **Field conflict:** a B-06 integer field was already named `checks` in the
  unreleased 0.0.3 schema. The Rust field name is retained for source
  compatibility, but its JSON key becomes `fragment_checks`; the H-16 array
  owns `checks`. Schema 1 omits all three additive keys.
- **Boundary:** score and emission are deliberately unchanged. This commit
  does not claim full PNG CRC coverage, strict JPEG scan support or real PDF
  xref validation; those are H-17–H-19. No repair is claimed to re-validate
  until H-21.

## D-44. PNG CRC integrity failure (H-17)

- **Context:** the structural PNG parser already recomputed every chunk CRC
  and only lowered the score; decode mode returned `Partial` but did not say
  which chunk failed, and `validated_bytes` was zero. Reviewers could therefore
  see a bad-CRC PNG as `complete/decoded`.
- **Decision:** a CRC mismatch is an integrity failure in both modes: the file
  keeps its historical score and is still emitted, but `validation=partial`
  and `validity=suspect`. Both modes attach a `chunk_crc` check naming the
  chunk type and byte offset. Decode mode recomputes all CRCs and sets
  `validated_bytes` to the contiguous prefix ending at the last good chunk;
  structural mode still reports zero because it does not claim decoded bytes.
- **Compatibility:** no score, emission, CSV prefix, schema shape or published
  benchmark figure changes. The earlier H-17 partial fix is retained and
  extended rather than reverted.

## D-45. Residual JPEG splice acceptance (H-18)

- **Context:** after the partial fix and the already-present RSTn, MCU-count
  and exact-EOI checks, the 4,000-pair property run still accepted 5 byte-aligned
  tail swaps (0.0013, Wilson 95% [0.0005, 0.0029]). Each accepted output has
  identical SOF/quantisation/Huffman headers to one input and is a completely
  self-consistent baseline bitstream, so no parser error exists to detect.
- **Decision:** close H-18 with the measured point estimate and confidence
  interval disclosed in `docs/baseline/jpeg_splice_v0.0.2.txt`; do not add a
  statistical change-point or suffix heuristic. Such a rule could only be
  calibrated against this corpus and would risk downgrading clean high-contrast
  JPEGs, contradicting the mandatory-check definition of `verified` (ADR-H1).
- **Compatibility:** no score, emission, label mapping or clean-file behaviour
  changes. Unsupported variants remain `unverified`/`structural`; progressive
  JPEGs are never `verified`. The residual rate is a known limitation, not a
  claim that the 0.1% upper-CI boundary was met.

## D-46. H-19 stage 2 bounded PDF structure validation

- **Context:** stage 1 removed the false `decoded` label but left PDF decode
  mode lexical-only. The review oracle showed xref and `/Root` errors that
  `qpdf --check` rejects being accepted by Lazare. `qpdf` and `pdftoppm` are not
  installed here, so their control matrix is SKIPPED and not claimed; `pypdf`
  6.9.2 was used only to sanity-check generated fixtures.
- **Decision:** decode mode runs a bounded structural validator. Classic xref
  entries must point at the matching `N G obj`; xref streams must declare
  `/Type /XRef`, direct `/W`, `/Size` and a direct `/Length` that ends exactly
  before `endstream` (a trailing EOL is outside the stream); `/Root` resolves
  through xref entries or `/ObjStm` to `/Type /Catalog`; `/Prev` is cycle-safe
  with depth 8 and `/XRefStm` is followed; `/Encrypt` is flagged. Inflate work,
  entry count and dictionary scans are bounded by
  `--max-validator-memory`/the shared budget and fixed caps. Implemented
  checks that pass yield `decoded`/`verified`; any mismatch yields
  `partial`/`suspect` while the file and score stay unchanged; unsupported or
  budget-limited checks yield `unverified`/`structural`, never `suspect`.
  `validated_bytes` stays zero because these checks visit scattered offsets
  and are not a contiguous decoded payload.
- **Evidence:** eight red-first tests in
  `tests/pdf_structure_validation.rs` cover a valid minimal PDF, bad xref
  offset, bad `/Root`, xref stream, compressed catalog in `/ObjStm`, bad stream
  length, `/Prev` cycle and a tiny validator budget. All ten corpus PDFs scan
  `verified`/100 with no suspect result. X11 now checks a clean PDF and both
  corruption modes; the `qpdf --check` oracle controls remain SKIPPED.
- **Compatibility:** scores, emission, output names, CLI/JSON/CSV schema,
  warning codes and the default raw path are unchanged. B-06 still requires
  deep validation and now accepts complete stitched PDFs as `Decoded`; the
  stage-1 `Unverified` lexical case is still accepted when present.

## D-47. Repair revalidation and original-byte hash (H-21)

- **Context:** `--repair` appended a static PDF `%%EOF` and labelled the result
  `repaired` without re-opening it. X14's 70%-cut PDF still failed pypdf with
  "startxref not found", and no report field distinguished the repaired bytes
  from the bytes read from the source.
- **Decision:** a candidate is `repaired` only if the reconstructed bytes pass
  revalidation. PDF repair rebuilds a bounded classic xref table and trailer
  from scanned `N G obj` headers plus `/Root` or `/Type /Catalog`; JPEG repair
  appends `FF D9`; PNG repair appends the real length-zero IEND chunk with its
  CRC. PDF revalidation runs the H-19 structural validator even in default
  mode, because a bare `%%EOF` is exactly the false repair being corrected.
  The original score, `carved_size`, output naming and bytes read are
  preserved; only the footer/status changes after successful revalidation.
- **Failure path:** if reconstruction or revalidation cannot prove the repair,
  no suffix is written. The row keeps `status=truncated`, `validation=partial`,
  `validity=partial`, unchanged bytes and the exact note
  `repair attempted, not validated`. A `repair` check records the outcome.
- **Reporting:** optional `sha256_original` is additive in JSON and is appended
  as the final CSV column after `validity`. It is present when output bytes
  differ from bytes read (a successful repair) and absent otherwise. Schema 1
  strips it with the other additive v2 fields. A repaired file never counts as
  exact in the benchmark, and the published figures are untouched.
- **Salvage `[SHOULD]`:** no generic `--salvage` flag was added. The already
  accepted prefix-salvage behavior in B-07/A-05 remains, but cutting arbitrary
  files at the last valid marker/chunk and introducing a new partial-file
  policy is outside X14's contract. The `[SHOULD]` is therefore explicitly
  skipped rather than silently ignored; it should be revisited as a separate
  finding with its own acceptance cases.

## D-48. Abort reports and raw read-error scope (H-22)

- **Context:** `--on-read-error abort` stopped the process with exit 1 before
  the CLI built a report, so the reviewer's requirement for a partial report
  was not met. Raw and split sources also had no read-error policy: a failing
  `ImageSource` returned a plain I/O error without an unreadable range.
- **Decision:** E01 and raw/split readers record the failed range before
  aborting. Raw and split sources are wrapped in a policy source that retries
  the failing request one 512-byte sector at a time; good sectors keep their
  bytes, bad sectors become zeroes under `zero-fill` (the default) or are
  recorded for `skip`. E01 is not wrapped because it already knows its chunk
  granularity. VHD and VMDK retain their container-specific error semantics.
- **Partial report:** when an abort occurs and at least one unreadable range is
  logged, the CLI writes a schema-2 report with no carved files, the recorded
  `unreadable_regions[]`, `UNREADABLE_REGION`, and a new `READ_ABORTED` warning
  naming the first failed offset and reason. It then returns the original error
  so `main` still exits 1. `READ_ABORTED` is marked incomplete for report
  consistency, but the abort exit code is deliberately not converted to 3.
- **Compatibility:** default `zero-fill`, scores, emission, output names, CSV
  columns, warning-code meanings, published figures and the ordinary raw path
  are unchanged. The additive warning only appears on an aborted run with a
  recorded unreadable range. Real libewf and `.E02` controls remain SKIPPED
  because `ewfacquire` is unavailable; synthetic E01 fixtures and mock-source
  unit tests are the executed evidence.

## D-49. Container identity fields (H-25)

- **Context:** schema-2 `input.size` is the logical image length while
  `input.size_after` is the aggregate physical size of the backing files. For
  containers these differ, yet the report had no field naming that distinction,
  no resolved format, and no list of the backing files. Stdin had a null mtime
  but asserted `unchanged: true`, which implied a comparison that did not exist.
- **Decision:** keep every legacy field and its meaning. Add additive schema-2
  fields `input.logical_size`, `logical_size_after`, `physical_size`,
  `physical_size_after`, `format` and `files[]`. `format` is the resolved format
  and never `auto`. `files[]` contains each backing file's path, size and mtime
  as observed when the image was opened. For raw and split sources the logical
  size follows the current backing size; for E01/VHD/VMDK containers it remains
  the capacity fixed when the descriptor was parsed.
- **Stdin:** there is no stable backing path or comparison to perform, so
  `unchanged` is now `null` (JSON), not `true`. Logical and physical sizes both
  describe the temporary spool and `files[]` is empty.
- **Compatibility:** CSV columns, scores, emission, output naming, warning
  codes, published benchmarks and the default raw path are unchanged. Schema 1
  still removes the whole `input` object, so the legacy JSON shape is intact.
- **Evidence:** compressed E01, monolithicSparse VMDK and stdin are exercised
  by the Rust fixture tests and X22. Real libewf-made multi-segment E01/.E02
  containers remain SKIPPED because `ewfacquire` is unavailable.

## D-50. Unparsable volumes are explicit (H-26)

- **Context:** `VolumeSet` already collected one parse error per unrecognised
  or broken partition, but `scan` ignored those errors when another volume
  parsed. The S8 disk therefore exited 0, printed no warning, and reported the
  damaged NTFS range as `unsupported, scanned=true` without saying that raw
  carving there mixes allocated and deleted bytes. With no healthy companion
  volume, the warning and `info` error said only "no FAT32/NTFS filesystem
  found" even though an NTFS boot sector had been recognised.
- **Decision:** store parse failures as structured `VolumeParseError` values
  with `partition_index`, byte `offset` and the underlying `reason`. Wrap
  recognised FAT32/NTFS parse failures with the boot-sector offset and the
  affected metadata, e.g. `NTFS boot sector at byte 1048576 but $MFT
  unreadable`. Every detected parse error becomes a `VOLUME_PARSE_FAILED`
  warning in the report and on stderr; the code is incomplete, so a finished
  scan exits 3 even when other volumes are healthy.
- **Regions:** append an additive `may_contain_allocated` boolean to every
  `regions[]` row. It is true only for an `unsupported` fallback region backed
  by a parse error. The kind, offset, length and scanned flag keep their
  existing meanings; no region is removed or merged.
- **Info:** `info` continues to exit 1 when no supported volume can be selected
  (guide S8b), but `no_volume_message` now uses the structured parse errors
  instead of the misleading generic text. Explicit `--partition` and
  `--offset` views keep their existing error paths.
- **Compatibility:** S8/S8b do not abort. No new filesystem reconstruction,
  backup-boot-sector fallback, score, emission rule, output name, CSV column
  or published benchmark changed. The new warning code and region field are
  additive schema-2 details; schema 1 removes `warnings` and `regions`
  entirely.
- **Evidence:** three red-first CLI tests in `tests/volume_parse_errors.rs`
  and the strengthened X19 control. X19 uses real `mkfs.vfat`/`mkntfs`
  fixtures; the deterministic tests use an in-memory NTFS boot sector whose
  `$MFT` record cannot be parsed.

## D-51. Regions are a plan-backed coverage map (H-27)

- **Context:** `VolumeSet::regions` emitted one `free` and one `allocated` row
  spanning the entire volume for every filesystem. The rows overlapped, the
  sum of scanned row lengths exceeded `bytes_scanned`, and `info --json`
  reported the whole volume as free even when most clusters were allocated.
- **Decision:** make `scan::plan_extents` the single source of read extents and
  pass it to `VolumeSet::regions_with_plan`. Regions are now the merged free
  extents, their allocated complement, gap extents and unsupported partitions,
  sorted and made non-overlapping, with holes in malformed metadata filled as
  unscanned gap rows. The union always covers the logical image. A scanned
  row's `extent_id` is the index of the scanner extent that reads it; unscanned
  rows use `null`.
- **Summarisation:** `--max-regions` defaults to 4096, accepts 0 for unlimited
  detail, and merges adjacent rows that share a `scanned` state. Merged rows
  set `summarized: true`; different kinds merge to the additive `mixed` kind.
  Coverage and `Σ len(regions where scanned) == bytes_scanned` are hard
  invariants. If scanned/unscanned states alternate more often than the
  requested cap, exact accounting takes precedence over the numeric cap and
  the cap is treated as best-effort rather than silently corrupting the map.
- **Compatibility:** carved bytes, scores, emission, output names, CSV columns,
  warning-code meanings, schema 1 and the default raw path are unchanged.
  Schema 2 gains `options.max_regions`, `regions[].extent_id`,
  `regions[].summarized` and the `mixed` kind; all are additive.
- **Evidence:** three red-first CLI tests in `tests/region_coverage.rs` and the
  strengthened X20 control. X20 now checks full-image coverage, exact
  report/stats byte sums, real free extents and a raw-mode cap run; it was
  removed from xfail.

## D-52. Cooperative interruption instead of signal death (H-28)

- **Context:** the documented exit 4 for SIGINT was never implemented. The
  scanner had an unused atomic stop flag; a signal terminated the process with
  `rc -2`, leaving no report and no deterministic boundary between completed
  and half-written outputs.
- **Decision:** add a process-wide `ctrlc` handler (version 3.5.3, MIT OR
  Apache-2.0, MSRV 1.71). The first SIGINT/Ctrl-C latches a shared `Interrupt`
  state; a `Stop` controller folds it into the existing wall-clock stop check
  at candidate counting, candidate carving, fragment recovery and output
  writing. Work-unit limits remain separate, so deterministic budgets keep
  their existing semantics.
- **Exit behaviour:** a completed interrupted scan writes a schema-2 report
  with `interrupted: true` and an `INTERRUPTED` warning, then exits 4. The
  read-error `abort` partial-report path also records the flag if a signal
  arrived before it stopped. A second signal calls `process::exit(130)`
  immediately, preserving the operator's escape hatch. On Windows the same
  handler observes the Ctrl-C event; no Windows binary execution is claimed.
- **Output safety:** output writes remain temp-file-plus-rename. The stop flag
  is checked only between complete atomic renames, so no partially written
  output remains. A signal can omit later outputs, which is why the report is
  marked partial.
- **Compatibility:** no flag, score, emission rule, output name, CSV column,
  warning-code meaning or schema-1 field changed. Schema 2 gains the additive
  `interrupted` boolean; `INTERRUPTED` is a new warning code. The default
  scan path and frozen benchmarks are untouched when no signal is received.
- **Evidence:** the X21 control was red against the release binary with
  `exit -2 after SIGINT (expected 4)`. After the fix it passes with exit 4,
  schema 2, `interrupted: true`, an `INTERRUPTED` warning and no `.tmp` files.
  A direct two-signal control exited 130 without writing a report. X21 was
  removed from `scripts/repro_xfail.txt`.

## D-53. Measured, bounded B-06 fragment recovery (H-29)

- **Context:** the original B-06 acceptance fixtures used one-byte-different
  copies in tiny images. On a realistic 64 MiB FAT32 image with three real
  corpus files split in half and separated by three-cluster gaps, 0/3 files
  were stitched and the 5 s wall-clock budget was consumed. The same budget was
  burned on ordinary non-fragmented images, and a near-footer join could accept
  a plausible but incorrect PDF splice. The stage also accepted a lexical PDF
  label that was weaker than the authoritative `validity` model.
- **Heads and joins:** a contiguous, gap-free carve is not deep-probed; a
  truncated carve, a carve containing filler, or a PDF carve with more than one
  footer is probed. Footer indexing is deferred until a head actually needs a
  join. Skipped clusters are classified once per head as filler or another
  file's header; joins are ranked by unexplained gap, then evidence strength,
  gap size and tail position. Head/tail filler-boundary checks exempt the
  head's own first cluster and short zero-padded tails so compact fixtures
  still work. The contiguous filler scan inspects the same cluster samples
  with bounded block reads instead of one syscall per cluster. At most 32 join
  attempts per head and 16 validated alternatives are counted.
- **Budgets:** `--max-frag-candidates` is authoritative work units across head
  probes and join attempts; reaching it emits `FRAGMENT_CANDIDATE_LIMIT`,
  writes a partial report and exits 3 deterministically. `--frag-time-limit` is
  only a wall-clock safety net; reaching it emits `FRAGMENT_TIME_LIMIT`, sets
  `nondeterministic_stop: true`, writes a partial report and exits 3. Every
  probe and join runs inside the H-10 panic boundary and the H-05/H-06
  validator budgets.
- **Acceptance:** a stitch is emitted only when `validity == verified`; D-34's
  lexical `Unverified` PDF exception is rejected here. Accepted records gain
  the additive `alternatives` count in JSON and CSV; schema 1 strips it and the
  published CSV prefix is preserved.
- **Evidence:** red tests first failed with the missing schema property, the
  CSV header mismatch, S12 `file A not recovered exactly` and X15
  `realistic: 1 stitched output(s) are not the source files`. After the fix the
  D1-style profile measured recall 4/6 (Wilson 95% [0.3000, 0.9032]), splice
  rate 0/4 (Wilson 95% [0, 0.4899]) and junk-FP 0/24 (Wilson 95%
  [0, 0.1380]) in `bench/results/d1_fragment_profile.json`. X15 passes: bait
  produced 0 stitches, the ordinary image had no `FRAGMENT_*` warning, output
  hashes matched the plain scan, runtime stayed within 10%, the realistic
  supported filler-gap layout recalled 3/3 exact source files, and `--threads
  1` matched the default. The profile is development evidence, not the frozen
  lockbox; D-71 records the observed gap classes separately.

## D-54. Enforce G0-G9 locally and in CI (H-30)

- **Context:** G8 and G9 existed only as scripts or prose, fuzz smoke ran on a
  schedule rather than every push/PR, the packaged Windows executable was never
  run, and coverage remained at a 60% floor. The gate had to prove that earlier
  fixes were actually protected.
- **Decision:** `scripts/gate.sh` is the single entry point for G0-G9. It runs
  `scripts/perf_gate.py` (G8), `bench/render_docs.py --check` (G9), coverage at
  70%, fuzz smoke for all 13 targets, G7 golden, X01-X24 repro and benchmark
  smoke. `scripts/perf_gate.py` reports relative baseline regressions by
  default and fails on them only with `--strict`; absolute thresholds remain
  blocking. CI adds full-gate, repro, Windows-packaged, musl, SBOM and coverage
  jobs, and runs fuzz smoke on push and pull request as well as nightly.
- **Documentation check:** the README scan flag table is generated from
  `lazare scan --help` between explicit markers; `bench/render_docs.py --write`
  refreshes it and `--check` fails on any stale flag or default. Other numeric
  claims continue to come from committed generated results; no frozen result is
  regenerated.
- **Efficacy:** reintroducing H-05, H-07, H-08 and H-17 in a scratch worktree
  each turned the gate red at the corresponding Rust test or X control. The
  exact failures are recorded in `docs/PROGRESS.md`.
- **Consequences:** X15 timing now compares the median of nine paired
  B-06/plain runtime ratios after one discarded warm-up pair, because
  independently sorted medians can pair a cold plain run with a warm B-06 run
  and three pairs still produced a false failure on a shared runner. No output, score, default, CLI field,
  CSV column or frozen benchmark changes. A GitHub Actions run ID will be
  appended to `docs/VALIDATION.md` after HEAD is pushed; until then no CI run
  at HEAD was later recorded as `45035152791` and failed (8 success / 18
  failure); the remote failure causes were not observable through the public
  API and are not claimed.

## D-55. Reconcile status labels mechanically (H-31)

- **Context:** several guide items were marked DONE/FIXED in one document while
  residual defects were still described, the two status tables disagreed (for
  example A-03 and C-09), and the duplicate H-xx tables in `PROGRESS.md` were
  incomplete. A reader could not tell which status was authoritative.
- **Decision:** A-03, A-04, A-06, A-10, A-13, A-14, D-01, D-03, B-05 and C-01
  are labelled PARTIAL; C-09 is PARTIAL in both documents. `scripts/check_status.py`
  requires exactly one row per A-01…D-03 and H-01…H-34 in both documents,
  requires the statuses to agree, and permits `DONE`/`FIXED` only when every
  linked H-xx is CLOSED with a commit hash and an existing test/control path.
  The checker runs from `scripts/gate.sh` and a dedicated CI job.
- **Evidence:** the checker failed before the H-xx table was added and failed
  again when a temporary copy incorrectly marked A-10 as fixed; the real tree
  reports `STATUS GREEN` for 38 guide IDs and 34 harness IDs.
- **Consequences:** no scan behavior, score, default, CLI field, CSV column,
  warning code or frozen result changed. H-01 remains BLOCKED pending the
  user-supplied guide. H-34 was later closed in `2dfd06d`; H-04 is PARTIAL
  after the 0.0.3 release only because no Windows runner was available.

## D-56. Publish an evidence manifest and disclose unbacked figures (H-32)

- **Context:** `docs/VALIDATION.md` cited lockbox, benchmark, fuzz, coverage and
  CI results whose raw artefacts were either ignored by `.gitignore` or kept
  only at transient `/tmp` paths. No manifest connected those claims to
  digests, and `bench/lockbox.log` did not exist.
- **Decision:** `bench/results/EVIDENCE.md` and `bench/results/EVIDENCE.sha256`
  list 47 artefact digests, and `bench/results/evidence-bundle-0.0.2.tar.gz`
  prepares them for user publication. The 1.8 GiB lockbox dataset is not
  bundled; its checksum files and one-shot execution results are.
  `bench/lockbox.log` is a documented reconstruction, not an independent
  observation. Historical figures without retained raw logs are labelled
  **author-reported** in `docs/VALIDATION.md`.
- **Evidence:** the static red check showed the ignored paths and missing
  files; after the change all 47 bundled files passed `sha256sum -c` in an
  empty extraction directory. Quoted lockbox, full-benchmark, protocol,
  config and dist digests matched the computed values.
- **Consequences:** no lockbox dataset, benchmark, published figure, score,
  CLI/JSON/CSV field or warning code changed. The bundle is prepared locally;
  publication is the user's action. Remote job logs remain unavailable, so no
  CI failure cause is claimed.

## D-57. Correct README claims and retain historical paths (H-33)

- **Context:** static `grep` found an unsourced speed sentence and a Pillow
  wording that implied pixel verification. Review items about missing flags,
  the PNG CRC limitation, the fragment-recovery test and the missing `validity`
  field had already been fixed, and `docs/REPORT.md` line 853 still
  carries historical Pillow wording. Generated ground truth and frozen benchmark
  reports contain `/home/kali` absolute paths from the original author machine.
- **Decision:** the speed sentence is replaced by a reference to the generated
  timing table; the CFReDS wording now says the files were structurally parsed,
  not verified (see `validity`), and preserves the published counts and hashes.
  The README tree now lists `fuzz/`; the flag table remains generated from
  `lazare scan --help` by `bench/render_docs.py --check`. Corrected or
  `NOT-REPRODUCED` review items are recorded with their grep output in
  `docs/baseline/h33_static_red.txt` and `docs/PROGRESS.md`.
- **Evidence:** the pre-fix grep output is committed as
  `docs/baseline/h33_static_red.txt`. After the change,
  `python3 bench/render_docs.py --check` is green and the full gate remains
  green. No generated result, benchmark figure, score, warning code, CLI field
  or output name was changed.
- **Consequences:** `/home/kali` paths in committed ground truth, logs, reports
  and historical documentation are provenance, not required local paths. They
  are deliberately not rewritten: doing so would alter frozen 0.0.1/0.0.2
  artefacts and their SHA-256 values. Portable rebuild scripts create new
  fixtures with their own paths; frozen results stay byte-identical. The
  historical Pillow sentence in `docs/REPORT.md` is retained as a published
  figure, with an added honesty note that it records a structural check rather
  than pixel verification; no count, hash or conclusion changed.

## D-58. Apply A-10 quality limits as behavior-preserving stages (H-34)

- **Context:** the reviewer's function lengths were heuristic, so H-34 required
  a tool check first. With `too-many-lines-threshold = 120`, clippy reported 15
  non-test functions over the limit (largest `cli::scan` 360 lines) plus one
  121-line test. Enabling `missing_docs`, `pedantic` and `too_many_lines`
  together produced 698 warnings. The repository had no public `missing_docs`
  lint and no staged pedantic configuration.
- **Decision:** long functions are split only by moving code into named helpers;
  no branch, read, budget check, warning, score or output-path logic is
  rewritten. `clippy.toml` fixes the threshold at 120 lines for non-test
  functions. `src/lib.rs` enables `#![warn(missing_docs)]` and documents the
  whole public API. Pedantic linting is staged: stage 1 enables
  `cloned_instead_of_copied`, `doc_markdown`, `field_reassign_with_default`,
  `manual_let_else`, `map_unwrap_or`, `redundant_closure_for_method_calls`,
  `stable_sort_primitive` and `uninlined_format_args`. Stage 2 (numeric casts)
  and stage 3 (API ergonomics such as `must_use` and argument-count redesign)
  are deferred so no cast needs a blanket `allow` and each stage stays
  reviewable. Every retained `too_many_arguments` allow has a comment explaining
  that the argument order preserves provenance; the sole `too_many_lines` allow
  is test-only and justified at the test.
- **Evidence:** the verbatim red inventory is in
  `docs/baseline/h34_static_red.txt` and `docs/baseline/h34_static_red_all.txt`;
  the clean checks are in `docs/baseline/h34_static_green.txt`. The `WORK_LIMIT`
  string was byte-compared with `HEAD:src/scan.rs`, and the multiset of string
  literals in that file is unchanged. `FragmentScanState` takes its start time
  at `recover_fragments` entry so head-classification reads still consume the
  `--frag-time-limit` safety net. G7 golden output and the full G0-G9 gate are
  green after the refactor.
- **Consequences:** no CLI flag, default, JSON/CSV field, warning code or
  meaning, score, emission, output name, frozen benchmark, published figure or
  raw-image path changed. The H-34 commit-hash backfill was committed
  separately; D-03 remains PARTIAL because H-01 is blocked and H-04 is only
  PARTIAL for Windows-runner execution.
- **H-22 closure (last item):** all 13 `#[allow(clippy::too_many_arguments)]`
  attributes were removed by local stage/parameter structs: `RegionPlanSpec`
  for region planning, `CandidateScanCtx` for header discovery, a report
  assembly spec, repair/finalize specs, three B-06 stage contexts, and an
  output-writing context. Two pre-existing clippy `too_many_lines` overflows
  were split into `finalize_analyzed_candidate` and `pdf::complete_analysis` in
  the same pure refactor. No test file was edited for H-22. clippy's code-line
  metric is the gate of record and reports 0 findings; `scripts/fn_len.py`
  remains informational and reports 3 raw-line findings because it also counts
  comments, blank lines and struct literals. G7 golden output is byte-identical
  to the pre-refactor log, and G8 is `PERF GREEN` with `rand64m` at 1.051x of
  the committed baseline.

## D-59. Release 0.0.3 with local tag and disclosed execution limits

- **Context:** harness §7 asks for a Windows-runner execution of the packaged
  executable and a green CI run at HEAD. The final source commit `6411fea`
  had a green local G0-G9 gate, but public GitHub API run `45095456201` at
  that HEAD completed `failure` (9 success/18 failure) and the job-log
  endpoint returned `403 Must have admin rights to Repository.`. A real
  Windows runner was not available locally; Wine 10.0 was installed and could
  execute the PE binary on Linux.
- **Decision:** version `0.0.3` was committed as `ace2795` and tagged
  `v0.0.3` locally only; the tag was not pushed. Both `dist/` binaries were
  rebuilt from that tag with `--locked`, executed, stripped as appropriate,
  and checksummed. The musl binary ran natively and the Windows binary ran
  under Wine 10.0; no Windows-runner or CI-green claim is made. The release
  step changes no source after the tag: publish changes are limited to
  `dist/` and documentation.
- **Evidence:** `dist/README.md`, `dist/SHA256SUMS` and `docs/VALIDATION.md §8`
  record the build environment, commands, both binary SHA-256 digests, the
  `--version`/report commit `ace2795e9622`, the absolute G8 results, and the
  full repro result on the musl binary (2 failures: X23 and R5). CI run
  `45095456201` is recorded in `docs/VALIDATION.md §3`.
- **Consequences:** H-04 remains PARTIAL solely because the packaged Windows
  binary was not executed on a Windows runner. H-15 remains CLOSED as a
  measured musl/release-binary behaviour with no allocator change. H-30 is
  not green remotely; no fuzz, coverage, lockbox, full-benchmark or Windows
  result is inferred from the failed remote jobs. No binary, source flag,
  score, warning code, frozen benchmark or published figure was tuned.

## D-60. CI-only fixes after the 0.0.3 publish push

- **Context:** pushing `1f8ca62` produced public Actions run `45102520898`,
  which failed with the same five job classes as the previous final-head run.
  Job logs remained unavailable (`403 Must have admin rights to Repository.`).
  Three causes were reproduced locally: the pinned `1.100.0` toolchain rejects
  cargo-fuzz's `-Z` flags unless `+nightly` is explicit; the GitHub Ubuntu image
  does not list `musl-tools`; and `bench/images/*.img` is git-ignored, so the
  packaged smokes and repro job passed paths to files that a clean checkout
  never contains.
- **Decision:** change only `.github/workflows/ci.yml` and add the no-root
  fixture generator `scripts/make_smoke_image.py`. Fuzz jobs use
  `cargo +nightly fuzz run`; the musl job installs `musl-tools`; the musl and
  Windows packaged smokes and the repro job generate the committed-corpus FAT32
  smoke fixture instead of depending on ignored images. The Windows `Tests`,
  `release gate` and `review repro` steps tee their logs and emit failure-tail
  annotations so the next public run can expose details through the API. No
  source, CLI default, output name, JSON/CSV field, score, warning code, frozen
  benchmark, published figure or binary is changed, and the local-only `v0.0.3`
  tag stays at `ace2795`.
- **Evidence:** local red `cargo fuzz run` log and green
  `cargo +nightly fuzz run` control; public runner-image package list;
  `git check-ignore` on `bench/images/mixed_fat32.img`; generated-fixture `info`
  and `scan` runs on both the Linux release binary and the Windows binary under
  Wine 10.0; and a green clean-checkout `scripts/gate.sh` (`GATE GREEN`, 34
  scenarios/0 failures/5 SKIPs). Run `45102520898` and the step conclusions are
  recorded in `docs/VALIDATION.md §3`.
- **Consequences:** these are CI/tooling changes only. The remaining three
  failure classes are still unresolved and are tracked as N-38/N-39; no green
  CI claim is made until a new run is observed.

## D-61. CI annotations, byte-exact fixtures, and explicit musl target

- **Context:** run `45110520472` at `39bc802` still had four failing jobs.
  Public annotations exposed `error[E0463]: can't find crate for 'core'` in
  the musl build, four Windows `pdf_structure_validation` failures, and
  generic `PASS` lines in the gate/repro annotations that obscured the real
  failing control.
- **Decision:** install the musl target explicitly for the pinned `1.100.0`
  toolchain (`827ea90`, N-40); mark `*.pdf` as `-text` so PDF byte offsets
  survive Windows checkout (`3299bcb`, N-39); and emit only `FAIL`/`XPASS`
  lines plus the scenario summary from gate/repro failures (`4db7edd`).
  The X05 flood fixture was also grown from 64 MiB to 256 MiB and streamed
  (`cd5e986`) so the one-second time-budget control could expire on faster
  hosted runners. These are workflow, checkout-attribute and repro-harness
  changes only.
- **Evidence:** local CRLF conversion reproduced exactly the four Windows PDF
  test failures, and a simulated `core.autocrlf=true` checkout with
  `*.pdf -text` restored all eight tests. `case_x05` returned no error against
  a fresh 256 MiB fixture in 1.672 s. A full `RUSTFLAGS='-D warnings'
  bash scripts/gate.sh` was green before each commit (`GATE GREEN`, 34
  scenarios/0 failures). Public run `45116318679` then showed 25 successes
  and two failures, both annotated with the X05 time-budget error, and run
  `45118790273` showed 26 successes with only the repro job failing.
- **Consequences:** musl and Windows `Tests` became green remotely. The X05
  failure remained, so no green CI claim was made at this step.

## D-62. Repro fixture cache isolation and observed green CI

- **Context:** the 256 MiB X05 fixture in `cd5e986` did not change the remote
  failure in `45118790273`. The repro workdir was `target/repro-ci`, which
  `Swatinem/rust-cache@v2` restores; `case_x05` only generates the flood
  fixture when it is absent, so CI kept reusing an older 64 MiB fixture.
- **Decision:** move the CI repro workdir to `$RUNNER_TEMP/lazare-repro` and
  delete/recreate it before the smoke fixture is generated (`7b570bd`, N-38).
  Backfill the public run IDs, commit hashes, N-35…N-40 and the observed
  conclusions in `docs/VALIDATION.md`, `docs/PROGRESS.md` and this file. No
  source, CLI default, output name, JSON/CSV field, score, warning-code
  meaning, frozen benchmark, published figure or binary is changed.
- **Evidence:** public run `45121233267` at `7b570bd` is `completed` /
  `success` with 27 of 27 jobs successful: all 13 fuzz targets, both packaged
  smokes, `MSRV`, `SBOM`, `actionlint`, `benchmark smoke`, `coverage (≥70%)`,
  `dependencies`, `release gate (G0-G9)`, `review repro assertions`,
  `status labels (H-31)`, `test (macos-latest)`, `test (ubuntu-latest)` and
  `test (windows-latest)`. Job-log bodies remained unavailable (`403`), but
  run status, step conclusions and annotations were observed directly.
- **Consequences:** N-35…N-40 are closed as CI-green. The local annotated
  `v0.0.3` tag remains at `ace2795`; it was later pushed to origin (remote tag
  `271026578c532cfe4fb7e8600205558caa818c78` points at commit
  `ace2795e9622e563f5cc4ce4f445297d29acf5f2`, confirmed 2026-11-23). This is
  the first observed green public run and the sole basis for a CI-green claim.

## D-63. Acceptance guide added verbatim (H-01)

- **Context:** R2-05/H-01 required `docs/guide.md` to be added to the repository
  exactly as supplied by the user: 924 lines, SHA-256
  `2a7307e1a4503d0830a5cdbc5d469ea347255414357b10e62405ad3f3afb1cc5`. The
  pre-fix state was `docs/guide.md` absent (`/tmp/opencode/h01_red.txt`).
- **Decision:** copy `/home/kali/guide.md` to `docs/guide.md` without editing,
  reflowing or reconstructing it; verify line count, digest and byte equality;
  close H-01. D-01 remains the historical record of the truncated pre-harness
  guide, and D-33 remains the record of the earlier missing-file state; the
  complete guide is now the acceptance baseline the harness refers to.
- **Evidence:** `wc -l docs/guide.md` = 924; `sha256sum` matches the expected
  value; `cmp docs/guide.md /home/kali/guide.md` is silent (byte-for-byte
  identical). No source, CLI, score, warning code, frozen result or binary
  changed.

## D-64. Lazy scan task planning (ADR-H11, H-12b)

- **Context:** round-2 X08b reproduced a CRIT regression in the released
  0.0.3 code: a 512 TiB VMDK `ZERO` extent made `prepare_scan_plan` push one
  `Task` per 4 MiB chunk before any budget was consulted. The plan grew by
  about 10 MiB/TiB, reaching 5.9 GiB and SIGKILL; `--time-budget 20` was
  ignored during planning. The same path is reached by every container whose
  logical size is declared in a header.
- **Decision:** replace the eager `Vec<Task>` with a `TaskPlan`/`TaskIter` view
  over resolved extents. Candidate counting, quota assignment and scanning
  proceed in bounded 64-task batches; totals and `bytes_in_extents` come from
  extent arithmetic, and fragment footer scanning uses the same iterator.
  The order of tasks and the deterministic global candidate quota are
  unchanged, so output bytes, scores, warnings and G7 results are unchanged.
  The existing wall-clock stop is now checked while planning and produces the
  usual `TIME_LIMIT`/`nondeterministic_stop` partial report instead of an
  abort. No default, threshold, frozen result or scoring rule changed.
- **Evidence:** red observations are in `docs/PROGRESS.md` (task H-12b). After
  the change, `scripts/repro_x08b.py --lazare target/release/lazare` reported
  `exit=3`, `5.01 s`, `28.0 MiB` peak RSS with a report under `RLIMIT_AS=1 GiB`;
  `scripts/repro_x26.py` reported typed errors and ~10 MiB RSS for the VHD,
  E01 and 100,000-segment split declarations; the Rust regression test aborted
  before the fix and passes afterwards. `G7`/`G8` are rechecked by the commit's
  full gate run.

## D-65. Image parser deny-lints (ADR-H11, R2-11)

- **Context:** round-2 R2-11 required `src/image/{mod,e01,split,vhd,vmdk}.rs`
  to deny `clippy::indexing_slicing`, `clippy::unwrap_used` and
  `clippy::expect_used`, because hostile container fields must not panic on
  unchecked indexing/unwrap. The hidden `fuzz_support` fixture module inherits
  module lints and is not production parsing code.
- **Decision:** add `#![deny(...)]` to the five image parser modules. Replace
  production indexing with checked access (`get/get_mut`, `starts_with`,
  `try_into`, iterator-safe patterns) and return typed I/O or parse errors.
  Keep `fuzz_support` behind a narrow module-level `#[allow(...)]` with an
  H-11 justification, and keep test modules under justified `#[allow(...)]`
  where fixed fixtures intentionally use direct indexing. No parser behavior,
  default, score, warning code, or accepted output changes on valid inputs.
- **Evidence:** `cargo clippy --all-targets --all-features --locked -- -D warnings`
  passes with the denies enabled; `cargo test --all-features --locked` passes.
  The full gate run for the R2-11 commit records G0-G9.

## D-66. Worker scratch reuse for scan/carve (ADR-H15, R2-02)

- **Context:** R2-02/H-15 reported musl parallel carve slowdown. Profiling and
  harness evidence indicated per-task/per-candidate buffer allocation churn in
  count, scan and carve workers. The user approved allocator/glibc remedy work
  under R2-02 conditions.
- **Decision:** reuse per-worker scratch buffers in scan count/scan passes and
  carve workers via `rayon::map_init`. `count_task` and `scan_task` take
  `&mut Vec<u8>` scratch and `resize/read_exact_at` into it; `carve_one`
  reuses scratch for the initial buffer and `grow_carve_buffer` preserves the
  drop-buffer/release-permit/reserve/resize sequence so waiting workers hold no
  permit during growth. Retained carve scratch is capped at 1 MiB after each
  candidate.
- **Evidence:** `cargo test --all-features --locked` passes. Dev release
  measurement on this host (not a shipped musl binary): X23 default 0.168s vs
  1-thread 0.591s (0.28x), R5 0.280s, rc 0. Shipped Linux/musl 0.0.4 binaries
  must be measured at R2-10 before claiming the harness X23/R5 targets.

## D-67. JPEG content-continuity check (ADR-H18, R2-03, supersedes D-45 disclosure)

- **Context:** R2-03 required a deterministic content-continuity check for
  baseline JPEGs, superseding D-45's disclosure-only closure. D-45 remains
  historical record. R2-03 target: eval Wilson 95% upper bound <= 0.1% and
  clean-file control >=1000 with 0 false `suspect`.
- **Decision:** add a conservative pixel-domain seam check in
  `src/signatures/jpeg.rs::content_continuity_check`, invoked from
  `validate_jpeg_detail` only for baseline sequential JPEGs that decode and
  pass strict scan. It computes 8-row boundary edge scores and 8-row band-mean
  steps, flags only strong outliers, and returns `content_continuity` checks
  (`ok true/false/null`). Failed check maps to `validation=partial`,
  `validity=suspect`, `status` unchanged, score unchanged. Progressive/
  arithmetic/unsupported variants remain not applicable.
- **Evidence:** clean-file control 1000 generated baseline JPEGs: 0 suspects.
  Corpus baseline JPEGs: 0 suspects, progressive JPEGs remain structural. Dev
  splice set (disjoint, 500 generated, same-dim/quality compatible header
  tail swaps): 0/499 verified. Eval splice set (disjoint, 4000 generated):
  2/3997 verified (`suspect` 3987, `partial` 8), Wilson 95% upper bound
  0.182% (> 0.1% target). The check improves over D-45 disclosure but does
  not meet the R2-03 upper-bound acceptance criterion on this eval set; the
  residual accepted splices are low-contrast/flat boundary cases where the
  conservative threshold avoids clean false positives.
- **Compatibility:** no score, status, emitted bytes, or benign fixture
  validity changes observed on corpus/clean control; G7 must remain green.
- **User decision (2026-11-23, option A):** accept R2-03 as PARTIAL for 0.0.4
  release with measured evidence recorded honestly; authorize aggressive
  content-continuity heuristic as a measured follow-up prototype (not a
  default change without FP/upper-bound evidence). R2-10 may proceed.
- **Follow-up investigation (2026-11-23):** D-67-style clean control
  (1000 baseline JPEGs, gradient/noise/photo, 256x256, q90) re-confirmed 0
  suspects. A harder synthetic hard-edge/text control (1010 images including
  corpus JPEGs) produced 44/1010 suspects, all in hard-edges/text class; this
  is not the D-67 control class and indicates FP sensitivity to sharp synthetic
  edges. No aggressive threshold/configuration was promoted to default because
  no measured configuration met both clean-control and eval Wilson 95% upper
  <= 0.1% criteria without FP risk. R2-03 remains PARTIAL.
- **Re-measurement (2026-11-24):** deterministic eval on current release binary
  (`jpeg_splice_property.py --pairs 4000`, seeds 20261121/70612, same pool
  classes): 3/4000 verified, Wilson 95% upper 0.22%. Accepted residuals
  (cases 940, 1131, 2006) were all gradient_noise low-contrast/flat boundary
  splices; edge/variance pixel-domain signals showed no clean separation.
  The clean-control criterion is met; the upper-bound criterion remains unmet.
- **External H-09 reopen (2026-11-26):** the authority file
  `/home/kali/harness.md` scopes H-09 to the point-estimate accepted fraction
  (`<= 0.1%`) plus static confirmation of the unsupported-variant fall-through,
  which is weaker than R2-03/D-67's Wilson upper-bound rule. Re-measurement on
  HEAD `6e49806` gave 3/4,000 = 0.0008 (upper 0.0022); the assertion passes the
  external rule and `tests/jpeg_unsupported_validation.rs` pins progressive
  JPEGs to `unverified`. This does not change D-67 acceptance: repo H-18 stays
  PARTIAL. Evidence: `docs/baseline/jpeg_splice_h09_reopen.txt`.

## D-68. `--repair` supports PDF, PNG and JPEG footers (harness §9 Q11)

- **Context:** the honesty fix stopped labelling 60 %-cut PNG/JPEG files
  `repaired`, but footer-only PNG/JPEG repairs still pass decode revalidation
  (`tests/repair_validation.rs`). Harness §9 Q11 offered "PDF only" versus a
  decode-proven PNG/JPEG repair.
- **User decision (2026-11-25):** document all three formats as supported.
  `--help`, README and REPORT now state that only a rebuilt footer that passes
  revalidation is labelled `repaired`; a cut through the payload stays
  `partial`. No output bytes, thresholds or benchmark results change.
- **Regression pin:** `mid_stream_png_and_jpeg_repair_stays_partial` covers the
  S-REPAIR-style 60 % rows for both formats; the existing footer-repair test
  covers the successful PNG/JPEG cases.

## D-69. Low-score drops emit `BELOW_MIN_SCORE` (harness H-02)

- **Context:** with `--validate decode`, three bad PNG IDAT CRCs score 35,
  below the default `--min-score 50`; the candidate was discarded with only a
  stats counter as evidence.
- **Decision:** aggregate withheld candidates into one `BELOW_MIN_SCORE`
  warning carrying the count and first offsets. The code is intentionally not
  in `Warning::incomplete()`, so the run still exits 0 and `--min-score`
  semantics are unchanged. Whether `suspect` files should be exempt from the
  threshold remains open (§9 Q3); the repository already emits CRC-bad PNGs as
  `suspect` when they pass the threshold.

## D-70. Last verified byte ends a truncated file (harness H-25)

- **Context:** zero padding was trimmed, but `0xFF`/random/text padding after a
  60 % cut was swallowed by JPEG segment lengths, PNG IDAT declared lengths and
  PDF `search_end`. A truncated JPEG next to a complete JPEG was rejected
  outright, and a 48 MiB `0xFF` run pushed the candidate over
  `--max-truncated-size` with no warning.
- **Decision:** for an incomplete candidate, end at the last byte the parser
  can prove. JPEG ends at the first invalid continuation once SOF is present.
  Between entropy scans a real DHT/DQT/DNL/DRI/SOS marker is resumed only when
  its payload is structurally valid; a random `FF xx` ends the file there.
  Requiring the whole remainder to parse to EOI was rejected because it wrongly
  cut progressive JPEGs at their first intermediate marker when trailing
  padding was present. A trailing `0xFF` run is never entropy data because a
  literal FF is stuffed as `FF 00`. PNG ends at the last IDAT byte whose
  inflated scanline has a valid filter byte; inflation is bounded by the
  validator budget and fed in 64-byte pieces so zlib lookahead is not claimed
  as verified data. CRC-failing complete chunks remain `suspect` (D-67/Q4)
  and are not silently promoted. PDF ends after the last complete top-level
  `endobj` (keeping its own line terminator), or at the bounded Flate or
  `DCTDecode` prefix of an open stream; with no complete object only the
  header/object header is kept. Long zero/FF fill is left to the generic
  O(tail) trimmer so zero-padded rows stay byte-identical. `tail_trimmed_bytes`
  records the removed bytes.
- **Warning shape:** `TRUNCATED_TOO_LARGE` is a structured warning with `type`,
  `offset` and `size`, is in the exit-3 set, and keeps the existing stat. All
  other warnings keep their two-field shape via `skip_serializing_if`.
- **Consequences:** complete files, zero-padded results and scores/labels are
  unchanged. A cut before the first complete object is conservative and may be
  shorter than the raw prefix; a cut through a compressed stream keeps only the
  provably inflatable prefix. `--repair` appends at the new end and still
  revalidates (D-68). Regression guards are in `tests/regress_tail_padding.rs`
  and `tests/properties.rs`; frozen benchmark artifacts were not touched.

## D-71. B-06 keeps precision over recall on unsupported gaps (harness H-17)

- **Context:** the S-B06 residual asked for a final decision on random and
  other-file gaps. On `2d26829`, a false PDF stitch made with raised limits was
  accepted without a decode proof; the current join path rejects that stitch,
  but a random gap still leaves the three S-B06 files unrecovered. The two B-06
  limit flags also did not bind on that fixture because the stage stopped
  before consuming a work unit.
- **Decision:** precision over recall is the intended final design. Supported
  gaps are (1) filler — all-zero bytes, at most eight distinct byte values, or
  a repeated byte pattern with period ≤ 32 — and (2) an embedded file header
  at the gap start, which is only ranking evidence. Random/high-entropy gaps
  and arbitrary other-file bytes are not supported gap classes. A stitch is
  never `verified` without the deep validator; the lexical PDF exception is
  permanently rejected here. This closes the H-17 scope without changing the
  join algorithm, defaults or frozen benchmark.
- **Evidence:** `scripts/h17_gap_matrix.py` regenerates the S-B06 fixture and
  writes `bench/results/h17_gap_matrix.json`. The current release binary
  recovered 3/3 zero-gap files, 0/3 random-gap files and 2/3 embedded-header
  files, with zero spliced stitches and no `FRAGMENT_*` warning. The current
  A.2 row is retained as the historical `2d26829` observation; the generated
  matrix is the current measurement. `tests/fragment_recovery.rs::h17_fragment_limits_bind_on_a_hostile_layout`
  plants 64 distinct truncated heads and valid footers: `--max-frag-candidates
  1` emits `FRAGMENT_CANDIDATE_LIMIT` deterministically, a 1 ns
  `--frag-time-limit` emits `FRAGMENT_TIME_LIMIT` with
  `nondeterministic_stop=true`, and raised limits emit neither. The existing
  X15/S12 controls and the exit-3 Q4 answer are unchanged.
- **Documentation:** `scan --help` and the README now name the supported gap
  classes; the harness A.2 row carries the closure note. No test result,
  report value or output byte from the frozen benchmark changed.

## D-72. Repairs require a deep proof in both validation modes (external H-04 item 0)

- **Context:** the external harness revision for `5885162` re-measured the
  S-REPAIR rows and found a remaining over-claim: a JPEG cut mid-scan was
  labelled `repaired`/`repaired` in default `--validate structure` mode after
  appending EOI. Pillow could open the result, but rows ≥ 271 of 480 were grey
  decoder fill; the structural parser could not distinguish those invented
  pixels from recovered content. The acceptance test uses the full
  `jpeg_01_baseline_640x480.jpg` corpus file cut at 30/60/90 %.
- **Decision:** a repair changes output bytes, so both `--validate structure`
  and `--validate decode` now run the same deep validator on the rebuilt
  bytes. `Validation::Decoded` is the only accepted outcome;
  `Validation::Unverified` is not a proof. A failed repair keeps the carved
  prefix byte-identical, stays `truncated`/`partial`, and records
  `repair attempted, not validated`. This narrows D-68's footer-repair
  acceptance but does not change any default scan path.
- **Evidence:** `tests/repair_validation.rs::jpeg_mid_stream_repair_structure_mode_stays_partial`
  was red before the fix (the 60 % cut was reported `repaired`) and green
  after it. The footer controls and the PDF repair rows remain green.
- **Residual:** this decision removed the false label; the remaining gap was
  recovery of mid-stream PNG/JPEG cuts. That gap is addressed by D-73 and
  closed by the user's 2026-11-27 confirmation of §9 Q12.

## D-73. `--repair` crops PNG/JPEG to the recovered rows (external H-04 items 1–7 / §9 Q12)

- **Context:** the user answered §9 Q11 with "repair PNG and JPEG too, with
  verification". D-68 implemented the narrower footer-only reading, which is
  honest but leaves a truncated PNG/JPEG — the common case — unrecoverable.
  External H-04 items 1–7 define a crop-to-recovered-rows design; Appendix C.3
  (`scripts/repair_ref.py`) demonstrates it on the corpus. §9 Q12 asked which
  reading is intended; the user confirmed the recommended crop design on
  2026-11-27.
- **Decision:** implement the crop design behind the existing `--repair` flag.
  PDF keeps the xref/trailer rebuild. Non-interlaced PNG keeps complete
  scanlines and rewrites IHDR; baseline sequential, interleaved, single-scan
  JPEG without restart intervals keeps complete MCU rows and rewrites SOF.
  Progressive/non-interleaved/restart-interval JPEG and interlaced PNG stay
  `partial`. Missing pixels are never invented: full-canvas fill is rejected,
  no `--repair-fill` flag is added, and no output is labelled `repaired` without
  a deep validator proof in both `--validate` modes (D-72). This supersedes the
  narrower "mid-stream cuts stay partial" wording of D-68; the user confirmed
  this choice under §9 Q12 on 2026-11-27.
- **Evidence:** `src/signatures/repair_image.rs` ports the Appendix C.3
  algorithm with checked arithmetic and decode budgets. `tests/regress_repair_images.rs`
  checks at least three corpus files per format at 30/60/90 %, both validation
  modes on two formats, a cut in the next PNG chunk header, padding after the
  cut, unsupported variants and intact controls. The independent Pillow oracle
  verifies output and compares retained rows with the original (JPEG ignores
  the last two rows for chroma edges). `tests/repair_validation.rs` retains the
  item-0 regression name but now asserts the no-invented-rows invariant. A full
  corpus sweep repairs the same 9/10 PNG and 8/10 JPEG files as Appendix C.3 at
  all three cut points; the interlaced PNG and two progressive JPEGs stay
  `partial`.
- **Report fields:** validated crops emit `repair_validated`, `recovered_rows`,
  `total_rows`, `recovered_fraction`, `sha256_original` and `sha256_output`,
  plus the note `repair cropped to N of M rows`. Schema 1 omits these additive
  fields. CSV columns and the frozen benchmark inputs and metrics are unchanged.
- **Residual:** none for the confirmed crop target. The user rejected the
  footer-only alternative under §9 Q12 on 2026-11-27, so H-04 is closed with
  this implementation; unsupported image variants remain honestly `partial`.

## D-74. H-27 is an opt-in complement, not a replacement for content oracles

- **Context:** Appendix C.4 E1 showed that a deleted file split around a live
  allocated island is invisible to default carving and to B-06, while the same
  layout is 40/40 recoverable when the free extents are concatenated into one
  logical stream. The opposite layout, where the island is the interior of
  another deleted file, produced 0/40 exact results with that stream: adjacency
  in free space is not proof of content.
- **Decision:** add `--free-stream` as a second, opt-in pass over the free
  extents of exactly one selected volume. The pass uses the unchanged scanner
  on a read-only logical `ImageSource`; physical provenance is restored by
  translating logical ranges back to free extents before reporting. Results
  already produced by the normal pass are suppressed by SHA-256. Files split
  backwards (second fragment at a lower LBA) are explicitly unsupported.
  `--no-fs` and `--mode allocated` are rejected with this flag.
- **Evidence:** `tests/free_stream.rs` proves exact recovery past a live island,
  physical `fragments[]` containment, no false `verified` on a dead island, and
  an unchanged default report. `scripts/part_t/h27_free_stream.py` records
  80/80 exact live-island trials (Wilson lower 0.954), 0/80 dead-island false
  `verified` trials, and the measured extra pass cost. The `free_stream` fuzz
  target exercises hostile extent maps.
- **Consequences:** default runs, golden D0, schema-1 output, CSV header and
  frozen benchmark metrics are byte-identical. Only `options.free_stream` and
  a `FREE_STREAM` warning are added; accepted rows use `source="free-stream"`
  with physical `fragments[]`. H-27 complements, and does not replace, B-06 and
  the PNG/JPEG content-oracle items H-30/H-32.

## D-75. H-28/H-29 metadata is opt-in evidence, never a validity shortcut

- **Context:** deleted FAT directory entries and NTFS MFT records can supply a
  name, a start extent or an exact runlist, but a deleted entry proves neither
  that the data survived nor that a reused record still belongs to the same
  file.
- **Decision:** one `--metadata` flag enables both parsers. FAT entries require
  a plausible data-area cluster, bounded size and a signature match; LFN names
  are bound by the checksum of the original 8.3 name and a mismatch drops only
  the name. Live subdirectories and bounded deleted directories are traversed.
  NTFS records require `FILE`, a clear in-use bit, a plausible sequence/parent,
  valid fixups and in-volume runlists. `$ATTRIBUTE_LIST`, extension records,
  compressed or encrypted data, sparse/zero tails and overwritten clusters are
  reported as unsupported or partial. Metadata never sets `verified`; the deep
  validator still does. Rows that match an existing carved row by offset and
  exact size are annotated, not duplicated. Output filenames never use
  recovered names. All normal CLI filters and `--max-memory`,
  `--max-candidates`, `--max-output` and `--time-budget` bound the pass;
  `--verified-only --metadata` writes no rows. A zero time budget is unlimited.
- **Evidence:** `tests/metadata.rs` (22 tests, including a 10,000-case runlist
  round-trip property, fixup/hostile-record paths, deleted/out-of-order LFN
  slots and checksum failure, live-subdirectory traversal, reallocated FAT
  cluster, CLI filters/bounds, manifest coverage and unchanged default output)
  and `bench/results/h28_h29_metadata.txt` (100/100 FAT exact, Wilson lower
  0.963; 10/10 NTFS exact, Wilson lower 0.722). New fuzz targets `fat32_dir`
  and `ntfs_deleted_mft` cover both parsers. CI exposed the mkntfs dependency:
  the five mkntfs-dependent tests now fail loudly when the tool is missing on
  Linux and are visibly `#[ignore]`d with a reason on Windows/macOS; CI run
  `45945194205` completed success (30/30) after the portability fix and `dist/`
  rebuild.
- **Consequences:** default reports, schema-1 output, CSV header, golden D0 and
  frozen benchmark metrics stay byte-identical. Only `options.metadata` and
  additive per-file fields appear when the flag is enabled; B-01 is now
  PARTIAL (FAT32/NTFS only; no exFAT metadata).

## D-76. H-31/H-32 prototypes do not authorize production promotion

- **Context:** the classic-xref PDF prototype recovered 100/100 random-gap
  trials but only 39/100 other-PDF-interior trials, with 61 false accepts
  (Wilson 95% [0.300, 0.488]). The JPEG seam experiment recovered 12/100
  random-gap and 0/100 other-JPEG-interior trials, with 19 and 22 false accepts;
  the X1 prefilter itself remained 572/572 on baseline JPEG clusters but 0/2293
  PNG, 0/2047 random and 0/255 zero clusters.
- **Decision:** no H-31 or H-32 production source change is promoted. Xref
  offsets alone are not a unique oracle for another PDF's interior, and seam
  continuity with a margin is insufficiently reliable for JPEG. The archived
  scripts and evidence remain design/experiment records only.
- **Evidence:** `bench/results/h31_pdf_xref_prototype.txt`,
  `bench/results/h32_jpeg_join_experiment.txt`,
  `bench/results/x1_cluster_rule_current.txt` and the summary appended to
  `bench/results/part_t_prototypes.txt`.
- **Consequences:** no new join method, report field or fuzz target is added for
  H-31/H-32. Any later production proposal needs a new accepted experiment
  with n, Wilson bounds and zero false `verified` results for each gap kind.

## D-77. H-30 PNG chunk-CRC joins are a bounded exception to D-71

- **Context:** the archived prototype found a unique PNG chunk-CRC stitch in
  200/200 random-gap and 200/200 other-PNG-interior trials, while the existing
  filler/header-only B-06 recorder missed both classes. D-71 deliberately kept
  precision over recall and excluded random/high-entropy gaps.
- **Decision:** a single bounded exception is promoted: under
  `--fragment-recovery --validate decode`, a PNG head split inside a chunk may
  be joined when a CRC-32 over `type || head-prefix || tail-suffix` matches the
  stored CRC. The oracle only proposes candidates; deep decode validation is
  still mandatory. A unique `(cut, gap)` keeps `verified`; multiple solutions
  are reported once as `suspect` with `join_alternatives[]`.
- **Evidence:** `scripts/part_t/h30_png_crc.py`: 200/200 exact (100 random,
  100 other-PNG-interior), Wilson 95% [0.963, 1.0] for both kinds, 0 false
  `verified`, controls clean, mean 0.085–0.088 s per scan inside the 5 s
  fragment time limit. New coverage lives in `tests/fragment_recovery.rs` and
  `fuzz/fuzz_targets/fuzz_fragment_join.rs`.
- **Consequences:** no other format, entropy class or metadata source gains a
  join oracle. Allocated clusters are never read in unallocated/auto mode;
  schema 1 strips `join`/`join_alternatives` and CSV columns are unchanged.

## D-78. H-33 coverage work remains design-only

- **Context:** external harness §7.4 lists H-33 (exFAT/FAT12/16 and ZIP/OOXML,
  guide B-03/B-10) as NEW and **[NOT PROTOTYPED]**. No fixture image, ZIP/OOXML
  corpus, independent validator or decompression-cap test was run in Phase H5.
- **Decision:** no H-33 production source change is promoted. The external design
  sketch is retained as a future experiment only; B-03 and B-10 remain
  unimplemented and no recall number is claimed.
- **Evidence:** external harness §7.4; the H-33 record and Phase H5 report in
  `docs/PROGRESS.md`.
- **Consequences:** no parser, CLI flag, report field, fuzz target, fixture or
  `dist/` rebuild is added for H-33. A later proposal needs per-filesystem
  fixtures where a deleted JPEG is carved exactly, `regions[]` tiling, no
  FAT32/NTFS or golden D0 regression, plus independent OOXML content-type
  validation and ZIP-bomb caps.

## D-79. H-04 R1 scores validated repairs by default after §9 Q13 (2026-11-28)

- **Context:** the external harness measured eight of 30 truncated PNG cuts
  scoring 40 before repair (`ihdr` found, IDAT not yet complete), so the
  historical `--min-score 50` gate dropped them before `--repair` ran; with
  `--min-score 0` all eight crop-repair correctly. §9 Q13 asked whether to
  score the validated repair instead, which changes the repaired output set
  from 19/30 to 27/30 without changing `--min-score`.
- **Decision:** the user answered Q13 **yes** on 2026-11-28. `ScanOptions::score_repaired`
  now defaults to `true`: with `--repair`, the pre-repair score gate is deferred
  for a candidate that will be repaired and applied to the rebuilt bytes' score
  (`rebuilt_analysis.score`), or to the original score when no repair validates.
  The historical behaviour is available as `--no-repair-rescore`; the earlier
  `--repair-rescore` flag is accepted for compatibility and is a no-op. The
  report's `analysis.score` and all report/CSV fields stay unchanged; no
  threshold or metric definition was altered. **Q13 is closed.**
- **Evidence:** `tests/regress_repair_images.rs`:
  `low_pre_repair_score_is_recovered_by_default` (red before the default flip,
  green after; `png_04` cut at 30 %, default `--min-score`),
  `low_pre_repair_score_is_recovered_with_opt_in_rescoring` (compatibility flag
  still accepted), and `no_repair_rescore_keeps_the_legacy_drop` (red before
  the new flag, green after; `BELOW_MIN_SCORE` plus
  `stats.below_min_score >= 1`). The pre-Q13 default-drop test was adapted to
  this opt-out; its assertions were not loosened.
- **Consequences:** default `--repair` runs now recover small truncated PNGs that
  are independently Pillow-verified, without lowering `--min-score`. Users who
  need byte-for-byte historical selection can pass `--no-repair-rescore`.
  Golden D0 holds only intact files and is unaffected; q1 did not use
  `--repair`, so no archived benchmark cell is re-run or edited.

## D-80. A rebuilt PDF must still have a readable page (H-04 R2, 2026-11-28)

- **Context:** a 30 % cut of `pdf_01_image_1page.pdf` keeps the catalog and
  `/Pages` node but removes the only `/Type /Page` object. Rebuilding the
  trailer produced a file that passed structural checks but had zero readable
  pages (`pypdf`: 0 pages), and Lazare labelled it `repaired`/`decoded` — the
  over-claim of H-04 R2. The control `pdf_02_image_3pages.pdf` cut at 30 %
  retains a page and is a genuine repair.
- **Decision:** the repair revalidation path now walks the catalog's page tree
  with hard limits (64 nodes, 256 kids per node, depth 8) and requires at least
  one resolvable `/Type /Page` when `/Count > 0`. If none resolves, the repair
  is rejected: the carved prefix is written byte-identically with
  `status=truncated`, `validation=partial`, `validity=partial`, `repaired=false`
  and the existing note `repair attempted, not validated`. A tree declaring
  `/Count 0` claims no page and is exempt; this preserves the synthetic
  `/Count 0` repair fixtures without rewriting any test. Ordinary decode
  validation remains purely structural, so no non-repair `Decoded` result
  changes.
- **Evidence:** `tests/repair_validation.rs`:
  `pdf_repair_with_no_readable_page_stays_partial` (red with the old dispatch,
  green after) and `pdf_repair_with_a_readable_page_stays_repaired` (control).
- **Consequences:** no new report field, threshold or CLI flag; the stricter
  check is confined to `--repair --validate decode` PDF revalidation. Golden D0
  and G8 are unchanged because no intact file or benchmark profile is affected.

## D-81. FAT reuse is reported, not silently cut (H-28, 2026-11-28)

- **Context:** the deleted-entry recovery assumed a contiguous run but checked
  only the start cluster's FAT entry, treating end-of-chain as free. A deleted
  file whose middle or last cluster had been reused was emitted as `complete`
  with `overwritten_clusters = 0`, even though live bytes were inside the
  output.
- **Decision:** check every cluster of the assumed run. Any non-zero FAT value,
  end-of-chain included, counts as reused; `overwritten_clusters` is the
  number of such clusters and each contiguous reused run adds one
  `fat_cluster_reallocated` note (hard-capped at 64 notes). The existing
  metadata downgrade turns the row into `partial` with
  `validity_reason = overwritten_clusters`. The output is deliberately not
  truncated at the first foreign cluster: the directory entry is evidence of
  an extent, not an oracle for its bytes, and the additive provenance fields
  must describe the whole recovered candidate.
- **Evidence:** `tests/metadata.rs` covers index 1, middle and last for JPEG,
  PNG and PDF, an end-of-chain value at the start cluster, and five foreign
  clusters in three runs. All three new tests failed before the fix with
  `overwritten_clusters = 0` and pass after it.
- **Consequences:** no default change, no new CLI flag, no report schema
  change, and no golden D0 change; metadata rows are never `verified` (D-75).

## D-82. NTFS fixture tests are explicit SKIPs by default (H-29, 2026-11-28)

- **Context:** the five end-to-end NTFS metadata tests require `mkntfs`. On a
  machine without `ntfs-3g` they used to panic, turning `cargo test` red for an
  environmental reason; an earlier version printed `SKIP` and returned, which
  was a silent pass. The harness (H-26 and H-29) forbids both.
- **Decision:** `build.rs` declares `cfg(lazare_has_mkntfs)` and enables it only
  when `LAZARE_REQUIRE_MKNTFS=1` on Linux. The five dependent tests carry an
  `#[ignore]` reason naming the env var, so a normal `cargo test` prints a
  visible SKIP; CI installs `ntfs-3g`, sets the variable and therefore fails if
  the tool is missing. Three new synthetic `$MFT` tests (resident bytes,
  fragmented runlist with a negative delta, fixup mismatch) run on every
  runner and exercise the same recovery path without external tools.
- **Evidence:** `bench/results/h29_ntfs_mkntfs.txt` records the default run
  (`23 passed; 5 ignored` for `tests/metadata.rs`) and the opt-in run with
  `LAZARE_REQUIRE_MKNTFS=1` (`28 passed; 0 ignored`), including all five
  `mkntfs` fixtures passing locally.
- **Consequences:** no production recovery path, CLI flag, report field or
  default changes; golden D0 and G8 are unaffected. The repository's n = 10
  recall claim remains [REPORTED]; these tests do not enlarge that corpus.

## D-83. NTFS record provenance and `$MFT` coverage are explicit (H-35, 2026-12-02)

- **Context:** the deleted-record scan reported `ctx.offset + index *
  record_size`, i.e. the volume start plus the offset inside `$MFT`, never the
  `$MFT` start or its runlist. On a `mkntfs` volume whose `$MFT` starts at LCN 4
  a record at index 8 was reported at 8,192 instead of 24,576, and that value
  feeds `offset`, `lba`, the output file name and the physical provenance
  fallback. The same loop also capped the *scan* at `max_entries` (4,096), so
  later records were never examined, and it silently dropped read/fixup
  failures.
- **Decision:** map record byte `i * record_size` through the parsed `$MFT`
  runlist (volume offset + LCN × cluster size + within-run offset). A sparse or
  unmapped record yields no physical offset rather than a false one. The scan
  bound is `min($MFT data_size / record_size, max_mft_scan_bytes /
  record_size)`; `max_entries` now bounds **emitted** entries only, matching
  FAT. Records left beyond the byte budget are counted as `mft_unscanned` and
  reported with `METADATA_MFT_LIMIT`; a `FILE` record with a read error or
  update-sequence mismatch is counted as `mft_skipped` and reported with
  `METADATA_MFT_SKIPPED`. Both codes are in the exit-3 incomplete set. Zeroed
  or unused `$MFT` slots are not damage and stay silent. `pick_data` now
  filters on attribute type `0x80` so a non-`$DATA` attribute cannot be
  mistaken for the `$MFT` stream.
- **Counters:** the counts live in `MetadataPassStats` and in the existing
  `METADATA` summary text (`; NTFS $MFT records: X scanned, Y skipped, Z
  unscanned`). No JSON `stats` key was added: the report schema and the
  exact-key default-report tests stay unchanged, and a FAT run emits no suffix.
- **Evidence:** `tests/metadata.rs` covers the A.5 probe (8,192 → 24,576 and
  LBA 16 → 48), a second `$MFT` run (417,792/LBA 816), a 5,000-record `$MFT`
  with record 4,500 emitted, a 200 KiB scan bound (4,800 unscanned), and a torn
  fixup (1 skipped). Red evidence is `/tmp/opencode/h35-red-evidence.log`; the
  green suite is `/tmp/opencode/h35-metadata-all.log` (33/33).
- **Consequences:** no default-scan change, no new CLI flag, no report-schema
  change, and no golden D0 change (D0 has no NTFS metadata rows). FAT `S-META`
  exact/name counts are unchanged. NTFS metadata file names and `offset`/`lba`
  values change by design because the old values were wrong.

## D-84. Stopped scans report finished coverage (H-34, 2026-12-02)

- **Context:** `scan_throughput` derived `bytes_scanned` from the declared plan
  whenever SIGINT had not arrived, even when `--time-budget` had stopped the
  scan pass. The A.5 *S-TIMEBUDGET* probe therefore reported
  `bytes_scanned == image_size` and a throughput derived from it while the
  same report carried `TIME_LIMIT` and `nondeterministic_stop: true`.
- **Decision:** coverage comes from finished work whenever the stop controller
  reports that the **scan pass** was cut short by SIGINT or by an expired
  wall-clock budget. `bytes_scanned = min(scan_progress.done, planned bytes)`
  and `throughput_mib_s = bytes_scanned / elapsed`; in-flight chunks are never
  counted. If the scan pass completed, full coverage is kept even when a later
  stage stops, because all planned bytes were read. `TIME_LIMIT`,
  `nondeterministic_stop`, the exit-3 behaviour and the SIGINT exit-4 path are
  unchanged.
- **No new key:** the existing report fields already express the distinction
  (`bytes_scanned` vs `image_size`, `nondeterministic_stop`, `TIME_LIMIT`), so
  schema 1 and the exact-key report tests are untouched.
- **Evidence:** `tests/work_budgets.rs` adds a sleep-per-read `ImageSource`
  (`time_budget_reports_only_finished_scan_bytes`) and a completed-scan
  control (`completed_scan_keeps_full_coverage`); `tests/time_budget_cli.rs`
  is the A.5 SIGSTOP/SIGCONT probe on a 4 GiB sparse image. Red variant that
  ignored `stop.expired()`: `/tmp/opencode/h34-red-lib.log` and
  `/tmp/opencode/h34-red-cli.log` both fail with "time-budget stop claimed
  full coverage". Green: `/tmp/opencode/h34-green-lib.log` (6/6) and
  `/tmp/opencode/h34-green-cli.log` (1/1).
- **Consequences:** no default-scan change; the golden D0 run completes well
  inside the budget and is byte-identical. The A.5 row 10 measured on the
  pre-fix build remains recorded as the before value.

## D-85. Container gaps, short E01 streams and VHD policy are explicit (H-36, 2026-12-03)

- **Context:** the evidence-container readers bypassed `--on-read-error` for
  VHD and VMDK; a compressed E01 chunk that inflated to fewer bytes than
  declared left a silent zero tail; split discovery stopped at the first
  missing segment without naming it; unreadable ranges were keyed by a reason
  string containing the request offset, so contiguous failures never merged;
  `--max-stdin-bytes u64::MAX + 1` panicked; and the VHD allocated-block branch
  was not clamped to the declared disk size. The review's L21 "wraps to zero"
  claim is false because the release profile checks overflow; the panic is
  still a defect.
- **Decision:** (1) VHD and VMDK are wrapped in `PolicySource`. E01 is not
  double-wrapped: it applies the policy at chunk granularity, and a second
  wrapper would record the same failure twice; its compressed short tail is
  routed through the same helper. (2) A short read that reaches the source's
  declared length remains normal EOF; a short read before it is an unreadable
  tail. (3) Split discovery scans every numeric sibling, reads only the
  contiguous prefix, emits `SPLIT_SEGMENT_GAP` naming the missing numbers and
  exits 3; it never invents a missing segment's size or concatenates across the
  gap. This is the §9 Q17 recommendation; Q17 remains open. (4) The coalescing
  key is stable and offset-free; the first full error text is the additive
  optional `detail` field, and range arithmetic is checked. (5) The stdin probe
  uses `checked_add(1)` and returns a typed error. (6) The VHD allocated-block
  read is clamped to `len - pos`. (7) The VHD sector bitmap is implemented only
  behind `--vhd-sector-bitmap honour`; the default remains `ignore` pending
  §9 Q15 and a real-tool VHD check. Bits are read LSB-first.
- **Evidence:** `tests/evidence_formats.rs` covers the `.001/.002/.004` gap
  (`SPLIT_SEGMENT_GAP`, exit 3, prefix length), VHD and VMDK short reads under
  `zero-fill`/`abort`, the explicit bitmap option, the stdin typed error and
  the VHD end clamp. `tests/regress_e01_safety.rs` covers a complete zlib
  stream that inflates to 16,384 of 32,768 bytes (default: `UNREADABLE_REGION`
  over the tail and exit 3; `abort`: exit 1 with `READ_ABORTED`). The merge and
  checked-add unit test is in `src/image/mod.rs`. Red evidence:
  `/tmp/opencode/h36-red.log` (eight failures with the fixes disabled) and
  `/tmp/opencode/h36-red-merge.log` (merge disabled); green:
  `/tmp/opencode/h36-green.log` (13 + 6 + 3 tests).
- **Consequences:** a gapped split image now exits 3 with a warning and reads
  only the prefix; a complete split set, default raw scan, scores, output names,
  CSV and golden D0 are unchanged. The optional `detail` field is additive in
  schema 2. VHD bitmap default and stdin limits are unchanged. Q15 and Q17 stay
  open; Q16 is untouched.

## D-86. Unreadable metadata is unknown, not empty (H-43, 2026-12-03)

- **Context:** the round-2 review listed 29 `unwrap_or_default()` sites. Most
  are formatting, slice or `Option` uses where an absent value is genuinely
  empty. Five were I/O sinks: the FAT32 deleted-file head, the NTFS deleted-file
  head, the NTFS `$Bitmap`, and the two partition-table reads in
  `fs/mod.rs`. A failed head read made the file look like it had no signature
  and dropped it silently; a failed `$Bitmap` produced an empty bitmap, so
  `bitmap_used` was false for every cluster and `overwritten_clusters` stayed
  zero — an optimistic "not overwritten" for an unknown state. The PDF
  xref-stream decoder also read past a short payload as type 0 (free) and
  treated `/W[0] = 0` as type 0 instead of the spec default type 1.
- **Decision:** (1) Every site is classified in the H-43 table in
  `docs/PROGRESS.md`; only the five I/O sinks changed. (2) `MetadataReads`
  carries the existing `RegionLog` and `--on-read-error` policy into the
  filesystem parsers. `read_or_unreadable` records a failed read with
  `record_unreadable_detail` and returns `Ok(None)` for `zero-fill`/`skip`
  (or `Err` for `abort`); no failed read becomes valid-looking zero bytes.
  (3) The FAT32 head length is clamped to the readable volume prefix before the
  read, so a file at the volume edge keeps its prefix and its
  `truncated_by_volume` note. (4) An unreadable NTFS head records the region,
  annotates the entry with `metadata_head_unreadable`, and keeps the row
  instead of dropping it. (5) An unreadable or structurally absent `$Bitmap`
  becomes `allocation_unknown`: the entry gets the
  `allocation_state_unknown` note, the `overwritten_clusters` check is
  `ok: null`, the JSON field is absent, and the row's reason is
  `allocation_state_unknown` rather than a zero-cluster claim. (6) The PDF
  xref decoder requires `payload.len() >= entries × stride`, fails with the
  `xref_entries` check otherwise, and defaults a zero-width type field to 1 as
  PDF 32000-1 7.5.8.2 requires.
- **Evidence:** the 29-site table and the red/green logs are in
  `docs/PROGRESS.md` under H-43. Red `/tmp/opencode/h43-red.log` fails six tests
  with the fixes disabled (FAT32 clamp, three metadata reads, both PDF
  fixtures); green `/tmp/opencode/h43-green.log` and
  `/tmp/opencode/h43-green2.log` pass the unit, metadata and PDF suites. The
  PDF oracles are `qpdf --check`: the `/W [0 2 1]` fixture is accepted (with
  unrelated page warnings) and the shortened fixture reports
  "Cross-reference stream data has the wrong size; expected = 12; actual = 9".
- **Consequences:** default scans, scores, output names, golden D0 and the 24
  benign sites are unchanged. Only metadata or PDF validation that actually
  hits an unreadable/truncated structure changes: it becomes explicitly
  unknown or suspect instead of empty/free. `overwritten_clusters` remains an
  optional JSON field, so the schema is unchanged. Metadata rows are still
  never promoted to `verified` by metadata alone.

## D-87. Region flattening and free-stream lookup are linear (H-37, 2026-12-03)

- **Context:** the report builder subtracted every already-covered extent from
  every tagged region (`flatten_regions` / `subtract_extents`), so a FAT32
  volume with N alternating free and allocated runs cost O(N²): the A.5 probe
  took 0.67 / 2.53 / 10.19 / 39.19 s at 5 k / 10 k / 20 k / 40 k runs (about
  ×4 per doubling) and region lookup used `plan.iter().position()`. On the same
  host the reproduced baseline was 1.262 / 4.793 / 17.374 / 72.728 s.
  `FreeStreamSource::locate` also restarted at extent 0 on every read, and the
  FAT table was read once while parsing and again by the metadata pass.
- **Decision:** (1) `flatten_regions` keeps one `covered_end` instead of a
  growing `covered` vector. Because the tagged rows are sorted by offset, every
  earlier row that crosses the current row's start covers it continuously up to
  the largest covered end, so only one suffix can survive. Gap insertion is a
  second ordered pass over the already sorted rows. (2) The old quadratic
  `subtract_extents` stays in the test module as the oracle; a 2,000-case
  proptest compares the two implementations over nested, adjacent, overlapping
  and out-of-image layouts, and a 20 k-run timing test guards the slope.
  (3) `extent_id` is assigned with `partition_point` on the sorted, merged scan
  plan instead of a linear `position()`. (4) `FreeStreamSource` stores the
  prefix-sum logical start of each extent and uses a stateless
  `partition_point` lookup. The review's FIX-04 mutable/shared cursor is
  rejected: `ImageSource::read_at(&self)` is shared by rayon workers and reads
  are not monotonic. (5) The FAT table read by FAT32 parsing is stored as
  `Arc<[u8]>` on `FsInfo` (not serialized) and shared through
  `VolumeCtx::fat`; a standalone metadata call falls back to reading it.
- **Consequences:** the `regions[]` rows, their order and the `--max-regions`
  merge rules are unchanged; default scans, scores, output names, CSV and golden
  D0 are unchanged. The measured after times are 0.133 / 0.241 / 0.373 / 0.758 s
  with the same N+3 region counts, and the 40 k / 20 k ratio falls from 4.19 to
  2.03. Peak memory holds one FAT copy per parsed volume instead of re-reading
  it; H-43's unreadable-metadata policy still governs every metadata read.

## D-88. B-06 cost and memory are bounded without changing its joins (H-39, 2026-12-04)

- **Context:** four B-06 (bifragment) costs, all only reachable with
  `--fragment-recovery`. (1) `find_footers` collected every footer hit in the
  image and truncated to `min(4 × max_frag_candidates, 8192)` only after
  sorting, so a free area filled with repeated `IEND` chunks grew peak RSS
  linearly: 158 / 287 / 541 MiB at 192 / 384 / 768 MiB against a 76–77 MiB
  baseline, and `--max-memory 64M` did not bind. (2) `tail_window_plausible`
  was a 32-byte read per footer × tail start and was never cached: one
  truncated JPEG head in a random free area issued 7.8–8.5 M `pread64` and hit
  `FRAGMENT_TIME_LIMIT`. (3) The kept-file re-read (`contiguous_range_has_gap`)
  and the multi-footer probe had no stop check and no scan cap. (4) The join
  enumeration had no wall-clock safety check, unlike the rest of the stage.
- **Decision:** (1) `find_footers` keeps at most the `cap` smallest offsets per
  type while scanning (an ordered append that stops a type once full), stops
  reading chunks once every type is full, and charges the bounded lists to
  `MemoryBudget`. The result is exactly sort-then-truncate, so the earliest
  `cap` footers — the observable B-06 behaviour — are unchanged. The scan also
  stops at a `scan_end` derived from the heads: a usable footer must sit inside
  a head's `max_size + max_gap × cluster + max_size` window, which keeps sparse
  multi-GiB volumes flat. (2) `gap_cluster_flags` now returns a third
  `tail_plausible` vector derived from the same 32-byte prefix it already
  reads (with one fallback read when the 64-byte filler sample crossed the
  extent end), so the per-footer tail probe is an O(1) lookup instead of a
  syscall. The flags are computed once per volume extent and shared by all
  heads. (3) Filler-join enumeration keeps the best `max_frag_candidates`
  joins in an exact `BinaryHeap<RankedJoin>` ordered by `join_rank`. For a
  fixed tail `unexplained_gap = gap - matches` is monotone non-decreasing as
  the cut moves backwards, so the scan stops once it exceeds the worst retained
  rank; this is exactly equivalent to enumerating, sorting and truncating.
  (4) `contiguous_range_has_multiple_footers` is capped at 16 MiB and
  `contiguous_range_has_gap` at `cluster_size × 4096`, both with `stop.check()`.
  (5) The inner loops check a per-run `frag_deadline`; a wall-clock stop still
  sets `nondeterministic_stop` and work-unit counts remain authoritative.
- **Non-decisions:** the head and join budgets are not split (no starvation was
  measured; D-71/D-77 semantics stay), `--max-memory`, `--max-size`,
  `--max-gap`, the footer `cap` and every B-06 scoring/threshold are unchanged.
- **Evidence:** `scripts/h17_gap_matrix.py` on the pre-H39 and final binaries
  is byte-identical after ignoring run metadata: zeros 3/3, random 0/3,
  otherfile 2/3, 0 spliced stitches, same exits, warnings and file hashes in all
  three gap classes (§A.4 B-06). *S-FOOTERMEM* `VmHWM`: pre 158 / 287 / 541 MiB
  → post 92 / 93 / 93 MiB at 192 / 384 / 768 MiB (baseline 76 / 77 / 77), flat
  across sizes and stable over three repeats at 192 MiB. *S-TAILPROBE* at
  192 MiB and defaults: pre rc=3 after 41.7 s with `FRAGMENT_TIME_LIMIT`, post
  rc=0 after 1.3–1.4 s with no warning and the identical output SHA-256
  `8183a016…`; `pread64` under `strace -f -c` fell from >8.1 M (pre timed out
  at 600 s) to 49,326. *P4 scale* (one head, 1 / 2 / 4 / 8 GiB): pre
  3.66 / 6.02 / 11.89 / 23.52 s with `FRAGMENT_TIME_LIMIT` at 2 / 4 / 8 GiB;
  post 1.31 / 2.04 / 3.15 / 5.67 s with no warning. Targeted
  `fragment_recovery` is 11/11 and the new `scan.rs` unit tests cover the
  footer bound, the cached tail flag and the top-K equivalence; the full
  `scripts/gate.sh` is green.
- **Consequences:** footer memory is now the bounded `cap` lists plus the
  existing 16 MiB stitch allowance (the measured delta over the no-fragment
  baseline is that allowance, ~1 MiB of footer state on top); the dominant
  syscall disappears; sparse volumes no longer scan to the end for footers.
  Every change is opt-in, so default scans, scores, output names, golden D0 and
  `scripts/repro_xfail.txt` are unchanged. Both known-good B-06 oracles (the
  Appendix-C fixtures and the A.4 gap matrix) report the same joins and hashes
  as before.

## D-89. Output durability is an explicit policy; candidate discovery is one pass (H-38, 2026-12-04)

- **Context:** the A.5 *S-FSYNC* fixture (256 MiB raw image, 3,000 JPEGs,
  `--threads 1`) issued one `fsync` per output (3,000), plus 3,001 `rename` and
  3,006 `openat`; every output also called `create_dir_all` (3,001 `mkdir`,
  3,000 of them failing with `EEXIST`) and `exists()` before `rename` (6,005
  `statx`). `write_file_atomic` (the manifest / report path) did not flush at
  all, so its durability disagreed with the carved-file path. Discovery read
  the image twice (`count_task` + `scan_task`): *S-READAMP* was 504.0 MiB of
  chunk reads plus 187.7 MiB of small re-reads = 691.7 MiB (2.70× the image);
  with `--max-candidates 1` the count pass still read 252.0 MiB. The two write
  paths, the per-file directory calls and the unfused passes are the P1/P2/P3/
  P7/A6/A7 findings. §9 Q14 is open, so the default durability must not change.
- **Decision (mechanism only; default stays `each`):** (1) `SyncMode { each,
  batch, none }` behind `--sync`, with `each` as the default. `each` keeps the
  historical order: flush the temporary file, then `rename` it into place, with
  no directory fsync. `batch` writes and flushes up to 256 temporary files,
  renames them all, then flushes each touched directory once, so the guarantee
  holds after every batch. `none` skips data and directory flushes and is only
  an explicit opt-out. (2) One `publish_file(tmp, final)` is used by the
  carved-file, manifest and atomic-write paths; `write_file_atomic` and
  `write_manifest_with_sync` take the same policy, closing the A7 split.
  `write_manifest` remains as an `each` wrapper for API compatibility. (3)
  Cleanup failures are no longer discarded: `discard_output_tmp` emits
  `OUTPUT_CLEANUP_FAILED` (visible in the report; D-188: not in the exit-3 set) while a
  normal `NotFound` stays silent. (4) Candidate discovery is one pass:
  `count_scan_task` reads each chunk once, counts every plausible header and
  keeps the first `SCAN_HITS_PER_TASK = 4096` candidates for that task. Quotas
  are still assigned in task order after the parallel pass, so selection and
  `--max-candidates` are independent of scheduling. If a task's quota exceeds
  its stored list, only that task is re-read with the historical `scan_task`.
  The worst-case hit lists are reserved in `MemoryBudget` (64 tasks × 4096
  entries) for the duration of discovery. (5) `create_dir_all` is cached per
  distinct parent, and the POSIX replace path relies on `rename` replacing the
  destination (no `statx` + `remove_file`); Windows keeps the remove first.
- **Non-decisions:** the default remains `each`; Q14 (a/b/c) and any sharding
  of output directories are not chosen here. Batch mode still flushes each
  data file serially; issuing those flushes concurrently from the worker pool
  is the Q14 (b)-with-(a) extension and is not enabled. Output names, the
  report schema and rows, `SHA256SUMS` bytes, thresholds, scoring and
  `scripts/repro_xfail.txt` are unchanged.
- **Evidence:** *S-FSYNC* (`strace -f -c`, same fixture, pre `eec1262` vs
  mechanism tree): `mkdir` 3,001 (3,000 errors) → 2 (1 error), `statx` 6,005
  (3,001 errors) → 6 (1 error), `openat` 3,006 → 3,006, `fsync` 3,000 → 3,000,
  `rename` 3,001 → 3,001. `--sync batch` is 3,000 data `fsync` + 12 directory
  `fsync` (12 batches) and 3,018 `openat`; `--sync none` is 0 `fsync`. The
  repeated `mkdir`/`statx` work disappears, and `mkdir` ≤ distinct directories
  + 2. *S-READAMP*: chunk reads 504.0 MiB → 252.0 MiB; the 187.7 MiB of small
  validation/write re-reads is unchanged, so the total falls from 691.7 MiB
  (2.70×) to 439.7 MiB (1.72×); `--max-candidates 1` stays at 252.0 MiB
  (0.98×) with identical selection. All 3,001 files (3,000 carves + the
  manifest) and every report row are byte-identical between the pre binary and
  `each`/`batch`/`none`. Golden G7 (eight matrices, TP=30/30 or 20/20, FP=0,
  FN=0), the A.4 B-06 gap matrix and the full `scripts/gate.sh` are green.
  `tests/write_durability.rs` covers byte equality across the three modes and
  `--threads 1/2/8`, a counting `ImageSource` at ≤1.1× the image (few hits and
  `--max-candidates 1`), SIGINT exit 4 with no `.tmp` leftovers, and an
  optional `strace` check that no rename precedes its data flush. One existing
  test, `memory_budget::changed_source_is_detected_before_a_file_is_written`,
  now corrupts the third full-source read instead of the fourth because the
  count and scan passes were fused; its assertions (SOURCE_CHANGED warning,
  no output, no `.jpg`) are unchanged.
- **Consequences:** the default scan reads the image once without changing a
  single candidate, and the repeated directory syscalls are gone. Durability
  remains the documented historical one (`each`) until Q14 is answered; the
  `batch`/`none` mechanisms are available for the A/B and for the eventual
  default decision. The residual *S-READAMP* small reads are the validator and
  write-stage re-reads of each candidate, not a second discovery pass.

## D-90. Batched, concurrent durable output is the default (H-38/§9 Q14, 2026-12-04)

- **Context:** D-89 shipped `--sync {each,batch,none}` with `each` as the
  default and with the batch data flushes still serial. §9 Q14 asked which
  output durability Lazare should ship and whether the flat output layout
  should be sharded. The user answered on 2026-12-04 with option **(b)** —
  bounded batches with concurrent data flushes and one directory fsync per
  touched directory — and did not ask for sharding.
- **Decision:** `batch` is the default (`SyncMode::Batch` is `#[default]`;
  `ScanOptions::default`, the CLI `--sync` default and the shared test helper
  all use it). A batch holds up to 256 staged temporary files. Their data
  `sync_all` calls run concurrently on the scan's existing Rayon worker pool;
  every handle is then closed, the whole batch is renamed, and each distinct
  touched directory is `fsync`ed once. `each` stays selectable with its
  historical per-file flush-before-rename order (and no directory flush);
  `none` stays the explicit opt-out. The flat layout is unchanged. The public
  `write_manifest` helper remains an `each` wrapper for API compatibility;
  `run_scan` and the CLI call `write_manifest_with_sync(..., opts.sync)` so the
  manifest follows the selected policy. Output writing keeps a separate
  `accepted` byte counter so `--max-output` selects the same candidates while
  `written` lags behind the current batch; batch staging cannot overshoot the
  limit before the `OUTPUT_LIMIT` warning.
- **Guarantee:** after a completed batch every renamed output is durable: its
  bytes were flushed before the rename and the directory entry is flushed
  afterwards. A crash can lose the current batch's un-renamed temporaries and
  (before the directory flush) the batch's names, but it cannot publish a
  short or empty renamed file. `each` retains the stricter per-file guarantee
  for callers that need it.
- **Non-decisions:** no output sharding (Q14 kept the flat layout). Q15, Q16,
  Q17, Q18 and the other open questions are untouched. Thresholds, scoring,
  candidate selection, output names/bytes, `SHA256SUMS`, report rows, golden
  D0 and `scripts/repro_xfail.txt` are unchanged.
- **Evidence:** *S-FSYNC* on the A.5 256 MiB / 3,000-JPEG fixture (same
  invocation as D-89): default and explicit `batch` both issue 3,012 `fsync`
  (3,000 data + 12 directory), 3,001 `rename` and 3,018 `openat`; `each` issues
  3,000/3,001/3,006; `none` issues 0/3,001/3,006. `mkdir` is 2 (1 `EEXIST`) and
  `statx` 6 (2 `ENOENT`) in all post modes, independent of the output count.
  Wall time on ext4 (`target/q14-bench`, 3-run median, same fixture) is
  2.401 s for concurrent `batch` with the default 4-worker pool versus 5.751 s
  for the serial mechanism and 5.747 s for `each`; with `--threads 1` the
  concurrent batch is unchanged at 5.821 s, and `none` is 0.648 s. All 3,001
  output files (3,000 carves + the manifest), `SHA256SUMS` bytes and JSON
  `files[]` rows are byte-identical for the pre binary and
  `default`/`each`/`batch`/`none`. *S-READAMP* is unchanged at 439.7 MiB
  (1.72×) and 252.0 MiB (0.98× with `--max-candidates 1`). The six
  `tests/write_durability.rs` tests pass; the new
  `output_limit_is_independent_of_sync_mode` pins the gate-found case where
  batch staging could overshoot `--max-output` before the `OUTPUT_LIMIT`
  warning. Because batch flushes run on worker threads, the optional `strace`
  check resolves descriptors process-wide while still proving that every
  rename follows its temporary file's data flush.
  Evidence files: `q14_measure.py`, `q14-measure.json`, `q14_fsync_clean.py`,
  `q14-fsync-counts.json`, `clean-*` and `identity-*` in `/tmp/opencode/h38`.
- **Gate:** the full `scripts/gate.sh` run on this tree exits 0 (`GATE GREEN`):
  240 tests, G9 55 options / 240 tests, status green, golden 8/8, and the only
  skip is the allowed stale `dist/` item.

## D-91. Repair limits, constants and PDF labels say what they enforce (H-40/§9 Q16, 2026-12-04)

- **Context:** review-v6 L9 (repair revalidation ignored
  `--max-validator-memory`), P15 (`inflate_png_prefix` had no cumulative cap),
  A8 (the 256 MiB CLI defaults were duplicated strings), L22 (PDF
  `Validation::Decoded` maps to `verified` although pages are not rendered) and
  L23 (`has_xref` credited any revision). All five were [CONFIRMED-STATIC].
  §9 Q16 asked whether to change the PDF label or score defaults. The user
  answered on 2026-12-04 with the recommended option: keep `verified` for the
  object-graph definition, make the reason explicit, and fix the xref score
  only if golden D0 shows no score or validity change.
- **Decision:** (1) `signatures/repair.rs::validate` now calls
  `analyze_with_limits(kind, data, true, pdf_mode, limits)` through a small
  `analyze_repair` helper, so the configured validator budget bounds both the
  rebuilt-file analysis and the later deep revalidation. (2)
  `inflate_png_prefix` tracks the declared raw size, appends at most the
  remaining bytes per inflate step and stops at `expected`; a crop never
  accumulates `expected` bytes per 64 KiB step. (3) The CLI
  `--max-validator-memory` and `--max-work-per-candidate` defaults use
  `default_value_t` from `DEFAULT_MAX_VALIDATOR_MEMORY` and
  `DEFAULT_MAX_WORK_PER_CANDIDATE`; the generated flag table now renders the
  numeric byte values (`268435456`). The two constants stay separate because
  validator memory and per-candidate work are different limits; the MFT scan
  cap and PNG chunk-length limits remain unrelated constants. (4) PDF
  `Validation::Decoded` keeps `validity=verified` (object graph, xref and page
  tree, not rendered content), but its carved-row `validity_reason` is now
  `decoded_object_graph` and `lazare scan --help` says so. Other formats keep
  `validator_passed`. (5) The +10 xref score is computed from the chosen
  revision only: `chosen.xref_target`, or `/XRef` inside the chosen revision
  (after the previous `%%EOF`), never from an earlier revision.
- **Evidence:** P15's 16x16 fixture declares 272 raw bytes; a 64 MiB IDAT
  inflated to 278,528 bytes before the fix and exactly 272 after it. L9's
  truncated 1x1000 RGBA PNG cut inside IDAT gives analysis end 968 with the
  default budget and 361 with a 256-byte budget; before the fix `validate`
  used the default 968, after it uses 361. Decode-mode runs over all 19 PDF
  corpus/fixture files show zero `score`, `validation` or `validity` changes;
  14 verified rows changed their reason from `validator_passed` to
  `decoded_object_graph` by design. A crafted two-revision PDF whose chosen
  revision has an invalid `startxref` but an earlier valid xref scores 85
  before and 75 after (validity unchanged). Golden D0 is byte-identical.
  `tests/limit_defaults.rs` pins the CLI defaults to the library constants;
  the repair and PNG bounds are unit tests in `signatures/repair.rs` and
  `signatures/repair_image.rs`.
- **Non-decisions:** no threshold, candidate-selection, output-name or
  `SHA256SUMS` change; no change to which PDFs are `verified`, only how the
  reason is worded. Q15, Q17 and Q18 remain open; Q5, Q8 and Q9 remain open.
  `fs/mod.rs` MFT cap and `png.rs` chunk sanity limits were deliberately left
  alone because they are different concepts.
- **Gate:** the full `scripts/gate.sh` run on this tree exits 0 (`GATE GREEN`):
  245 tests, G9 55 options / 245 tests, status green, golden 8/8, and the only
  skip is the allowed stale `dist/` item.

## D-92. Cluster alignment uses the volume's real data-area base (H-41/§9 Q18, 2026-12-04)

- **Context:** review-v6 L3 (S-ALIGN) showed that `aligned()` measured the
  cluster grid from `fs.offset` (the volume start), while B-06's
  `is_cluster_boundary` uses `cluster_base(fs) = max(data_start, offset)`. On
  a FAT32 volume whose data area does not start on a cluster boundary, a file
  at the true start of a data cluster was rejected by `--align auto` and
  `--align cluster`. L5 observed that join-vs-join duplicate bytes are always
  collapsed while `--dedupe-hashes` only seeds the kept-file hashes. §9 Q18
  asked whether to switch to the volume's real cluster base. The user answered
  on 2026-12-04 with the recommended option: yes, update `--help` and the
  CHANGELOG; the default `--align none` does not change.
- **Decision:** `aligned()` now calls `is_cluster_boundary(offset, fs)` for
  `--align auto` (inside a detected volume) and `--align cluster`, so both use
  the same cluster base as B-06. The `AlignMode::Cluster` help text says
  "Cluster boundary of the volume's data area" instead of "relative to the
  volume start". For NTFS `data_start == offset`, so its grid is unchanged.
  L5 is documented, not changed: identical join-vs-join bytes are always
  collapsed; `--dedupe-hashes` additionally collapses a join that duplicates
  an earlier contiguous carve. The `--dedupe-hashes` help and REPORT §3.6/§3.7
  say so.
- **Evidence:** the S-ALIGN layout (`mkfs.vfat -a -F 32 -s 8 -S 512 -f 2
  -R 33`, data start 147,968 = 512 bytes past a 4,096-byte boundary) with a
  baseline JPEG at the true start of cluster 50 (344,576) carved 1 file with
  `none` and `sector` but 0 with `auto` and `cluster` before the fix, and 1
  file with every mode after it. The `none` and `sector` output directories,
  carved bytes and report rows are byte-identical before and after. The new
  `cluster_alignment_uses_the_fat_data_area_base` test pins `none`, `auto` and
  `cluster` on the fixture FAT32 volume (data start 9,728). No default output,
  candidate range, score or validity changes.
- **Non-decisions:** `--align none` stays the default and is untouched;
  `--align sector` is untouched; no warning, exit code or report field was
  added. Q15 and Q17 remain open; Q5, Q8 and Q9 remain open.
- **Gate:** the full `scripts/gate.sh` run on this tree exits 0 (`GATE GREEN`):
  246 tests, G9 55 options / 246 tests, status green, golden 8/8, and the only
  skip is the allowed stale `dist/` item.

## D-93. Waiter-aware budget, indexed unreadable regions and compact warnings (H-42, 2026-12-05)

- **Context:** review-v6 P8 found that `MemoryBudget::reserve` called
  `notify_all()` after a *successful* reservation (which frees nothing) and
  that `release` always signalled. P17 measured `apply_unreadable_regions` as
  O(kept × unreadable × ranges) over a completion-ordered snapshot. P16
  reported per-candidate warnings and retained result descriptors, but the
  62 k-output case had not been measured. The review's FIX-06 sketch
  (`notify_one` on release) is unsafe: waiters request different sizes, so the
  woken waiter may not fit while one that does fit stays asleep with nothing
  left to release.
- **Decision:** (1) a waiter increments `waiters` under the same mutex that
  guards `used` before it parks; a successful reservation no longer signals;
  `release` signals `notify_all` only when `waiters > 0`. (2) `UnreadableIndex`
  sorts the snapshot by `(offset, len)` and stores a prefix maximum end, so one
  overlap query is a binary search even when region ends are not monotone.
  (3) the 62 k-output case was measured first; see the evidence below. Warnings
  are aggregated at report assembly by `(code, type)`: the first occurrence
  keeps its message, offset and size, later occurrences only increment an
  additive `count`, and `count` is omitted for a single warning. The JSON
  report is written with `serde_json::to_writer_pretty` through a `BufWriter`
  into the atomic temporary file instead of materialising a second full pretty
  byte vector. `tests/memory_budget.rs` is unchanged.
- **Evidence:** on the H-42 fixture (62,169 633-byte JPEGs at 4 KiB strides in
  a 243 MiB raw image, `--threads 4`, JSON report unless stated), peak `VmHWM` was
  **18,776 → 17,728 KiB** for 1,500 outputs and **638,396 → 542,540 KiB** for
  62,169 outputs. The same 62,169-output run without a report is
  **178,360 → 178,228 KiB**, so retained descriptors dominate the no-report
  peak and the serialized report was the removable extra copy. The new
  report's `files[]` array is identical to the saved pre-change report's
  (62,169 rows, zero warnings); the streaming writer reproduces the saved
  79,589,404-byte JSON report byte-for-byte. Under a temporary `notify_one`
  patch the guard test times out after 10 s ("only the 10-byte waiter fits
  after the 5-byte release"); with `notify_all` the stress, guard, unreadable
  index and warning aggregation tests pass. A same-machine A/B against the
  pre-H-42 Q14 binary (five interleaved runs) measured `s9_4m` **0.917×** and
  `rand64m` **1.046×** (both within the G8 10 % bound).
- **Non-decisions:** no new CLI flag or warning code; a warning that occurs
  once keeps its pre-H-42 JSON shape (`count` omitted); `--max-candidates`
  remains the hard bound on retained records; `notify_one` is not used. H-44
  and H-45 remain open.
- **Gate:** the full `scripts/gate.sh` run on this tree exits 0 (`GATE GREEN`):
  250 tests, G9 55 options / 250 tests, status green, golden 8/8, perf green,
  and the only skip is the allowed stale `dist/` item. `tests/memory_budget.rs`
  is unchanged and its 4 tests pass.

## D-94. Linear PDF validator passes, a metered work budget and a byte-capped E01 cache (H-44, 2026-12-05)

- **Context:** review-v6 P13a–g named quadratic PDF/PNG repair-validator paths
  and P12 the E01 chunk cache. Only P13a and (on run A) P13d/P13e had been
  reproduced; P13b/P13c/P13f/P13g and P14 were static or unmeasured, and the
  A.5 row 18 contradicted run B on the token floods. H-44 therefore measured
  first on the `e8a6f6d` tree (release, this 4-vCPU host) with N, 2N, 4N
  fixtures: `--validate decode` on tiny stream objects (P13a), `--repair
  --validate decode` without `/Root` (P13c), an object-stream-heavy PDF
  (P13g), cut PDFs with `endobj` / `stream` floods (P13d/P13e), a many-object
  one-xref-section PDF (P13f), repeated PNG/JPEG candidates (P14), and E01
  images with 32 KiB and 4 MiB chunks (P12). Only paths above 2.5× per
  doubling were changed.
- **Decision:** (1) Add `WorkMeter`/`WorkExhausted` and `Need::WorkLimit` to
  the signature layer. The scanner's existing `WorkCounter` hands each
  analyzer/validator a meter over the remaining `--max-work-per-candidate`
  budget and absorbs the used bytes afterwards, so read retries, analyzer
  token loops and validator loops share one per-candidate total (D-194: the
  JPEG, PNG and SQLite paths and reassembly `judge` take no meter and are
  bounded by size and memory limits instead). Exhaustion is
  `CARVEOUT WorkLimit`, which already becomes the coded `WORK_LIMIT` warning,
  a partial report and exit 3. (2) P13a merges xref sections through a
  `HashSet` plus a number→index `HashMap`; P13d precomputes the first ` obj`
  once and uses `rfind` for the final one; P13e precomputes the last
  `endstream`; P13c sorts the object offsets once and binary-searches the next
  header with `partition_point`; P13g sorts one offset list per object stream
  and adds a validation-wide `StreamCache` bounded by
  `--max-validator-memory`, charging decoded stream bytes to the work meter
  and counting the decoded+parsed footprint against the cache bound.
  (3) P12 caps the E01 cache at 256 KiB *and* at
  eight chunks: evict while a new chunk would exceed either cap, then always
  insert the new chunk. Eight 32 KiB chunks retain the historical working set;
  a chunk larger than 256 KiB is retained alone. (4) P13f and P14 are
  documented as measured linear/acceptable and are not changed; P13b was not
  isolated by any fixture and is unchanged.
- **Evidence:** release, seconds per N. P13a decode: **0.047 / 0.087 / 0.159 /
  0.300** at 32 k/64 k/128 k/256 k (before **0.425 / 1.511 / 6.275 /
  27.898**), so the acceptance 256 k ≤ 2 s holds and time(4N)/time(N) is
  3.4–3.5. P13d `endobj`: **0.012 / 0.017 / 0.024 / 0.039** at 50 k…400 k
  (before **2.426 / 9.817 / 39.368 / 156.051**). P13e `stream`: **0.019 /
  0.028 / 0.059 / 0.104** (before **0.680 / 2.266 / 7.979 / 30.603**).
  P13c repair-catalog: **0.016 / 0.027 / 0.041 / 0.077** at 8 k…64 k (before
  **0.036 / 0.107 / 0.345 / 1.308**). P13g object streams: **0.014 / 0.020 /
  0.033 / 0.056** (before **0.036 / 0.103 / 0.368 / 1.590**). P13f (512 /
  1,024 / 2,048 objects) 0.238 / 0.560 / 0.994 s and P14 repeated JPEG
  2.587 / 5.123 / 10.380 s and PNG 0.308 / 0.563 / 1.163 s at 1×/2×/4× are
  linear, so both stay as they are. A 1 M-token `endobj` PDF with the default
  budget completes in 0.087 s; with `--max-work-per-candidate 4M` the same
  input ends in 0.036 s with `WORK_LIMIT` and exit 3 (stream: 0.239 s; 0.025 s
  and exit 3). E01 64 MiB JPEG-filled image: 32 KiB chunks keep p50/p90/max
  32,772-byte reads and the same read count/bytes and peak RSS
  (t1 2.586→2.543 s, 4,168 KiB; t4 1.029→0.889 s, 4,176 KiB). With 4 MiB
  chunks the cache no longer retains 8 × 4 MiB: t1 0.485→0.350 s and
  57,656→24,860 KiB; t1 with `--max-memory 16M` 57,540→24,820 KiB; t4 with
  16M 104,620→72,036 KiB. The differential digest over the ten Appendix-C PDFs
  (both `at_limit` values), the A.5 corpus and 10,000 seeded mutations is
  byte-identical before/after: `cases=10020 bytes=9023050 digest=ba5431…34cf5`.
  `tests/regress_h44.rs` pins the corpus part of that oracle and the three
  time(4N)/time(N) ≤ 6 families; `src/image/e01.rs` pins the cache cases. The
  PDF, JPEG and PNG fuzz targets each ran 60 s with no crash; the full
  `gate.sh` run repeats every target for 60 s.
- **Non-decisions:** no sharding or output-layout change; `--sync each` and
  `--sync none` stay selectable; no threshold, baseline, metric or existing
  test was changed; P13b is not isolated and P13f/P14 are not optimised; the 10⁶-token flood with the
  default 256 MiB budget is not forced to warn (it completes, and the low
  budget shows the warning path). Q15/Q17 (H-36) and Q5/Q8/Q9 remain open.
- **Gate:** the full `scripts/gate.sh` run on this tree exits 0 (`GATE GREEN`):
  259 tests, G9 55 options / 259 tests, status green, golden 8/8, perf green,
  and the only skip is the allowed stale `dist/` item.

## D-95. H-45 hygiene: checked indexing, AnalyzeOptions, cleanup accounting and advisory casts (2026-12-06)

- **Context:** review-v6 A1/A3/A4/A5/A9/A10/L4/L6 found lint asymmetry
  (`scan.rs`, `cli.rs`, `io.rs` and `util.rs` did not deny the panic lints used
  by `fs/`, `image/` and `signatures/`), two no-op statements kept otherwise
  unused fields alive, discarded progress-printer join results, silently
  discarded temporary-file cleanup errors (already turned into
  `OUTPUT_CLEANUP_FAILED` by H-38), a four-scalar `analyze` signature, 188
  `as usize` / 230 `as u64` casts, an allegedly unreachable growth-reserve
  mapping (L4), and an output-limit claim (L6) that both review runs refuted.
  D-58 had explicitly staged numeric-cast lints after the A-10 cleanup so no
  blanket allow would be needed.
- **Decision:** (1) A4 extends `deny(indexing_slicing, unwrap_used,
  expect_used)` to `cli.rs`, `io.rs`, `util.rs` and `scan.rs`, one file per
  commit. Production sites use `get`/`get_mut`/`split_at_mut`; the only new
  allows are on the existing fixed-fixture test modules. (2) A5 replaces the
  positional `at_limit` + `pdf_eof` pair with
  `AnalyzeOptions { at_limit, pdf_eof }`; the single direct caller is updated.
  (3) A9 removes the unused `EofCandidate::marker_pos` field and uses
  `_generation` for the irrelevant xref-stream header generation. (4) A1
  reports a progress-printer panic under `--verbose` instead of discarding the
  join result; no worker result was ever discarded. (5) A3 keeps the H-38
  `OUTPUT_CLEANUP_FAILED` warning and adds `stats.cleanup_failed`, serialized
  only when nonzero and stripped from schema-1 reports like every other v2
  stat, plus one verbose count line. (6) A10 enables the three
  numeric-cast lints as a **non-gating advisory** gate step; the current tree
  reports 203 warnings. Fixing them wholesale is D-58 stage 2, not this
  hygiene item, and no blanket `allow` is added. (7) L4 is documented: after
  the growth pre-check only the u64 accounting overflow can make the
  reservation fail, and that remains an authoritative error rather than a
  skip. (8) L6 needs no production change (the output-limit `break` is
  correct); a new test pins `skipped_output` through the warning text.
- **Evidence:** the A4 conversion covered all 43 `scan.rs` sites; clippy with
  `-D warnings` and the H-22 lint step are clean. The A10 advisory count is
  203 (`cargo clippy --all-targets --all-features --locked -- -W
  clippy::cast_possible_truncation -W clippy::cast_sign_loss
  -W clippy::cast_possible_wrap`). `output_limit_reports_the_skipped_candidate_count`
  passes; the existing output-limit test is untouched. The full gate is green
  with 260 registered tests (253 passed, 7 ignored), G9 55/260, golden D0
  8/8 and `PERF GREEN`. Same-image A/B against the pre-H-45 `fe2f765` release
  build: 0.039 s → 0.037 s (seven alternating runs, 0.948×); `s9_4m` is 0.545×
  of its committed baseline. The gate's non-strict `rand64m` ratio (1.802× on
  a 54 ms median against a frozen 30 ms baseline) is the same tiny-median
  observation recorded for H-41/H-42/H-44, not an H-45 regression.
- **Non-decisions:** no existing test, threshold, baseline, metric, score,
  warning code or default output changed; `cleanup_failed` is invisible while
  zero; L6 production code is unchanged; the cast lints stay advisory and no
  cast cleanup outside code touched by Part R is attempted; `--sync each` and
  `--sync none` remain selectable. Q15/Q17 (H-36) and Q5/Q8/Q9 remain open.

## D-96. Part R questions closed: frozen metrics, VMDK extents, H0 mismatches, VHD bitmap and split gaps (Q5/Q8/Q9/Q15/Q17, 2026-12-06)

- **Context:** five §9 questions remained open after H-45. The user answered
  all five on 2026-12-06. Four confirm existing behaviour or staging; Q8 also
  requires the VMDK refusal text to name the opt-in flag.
- **Decision:** (1) **Q5** — benchmark metric definitions, thresholds and the
  committed baseline stay frozen. New benchmark work is a separate task;
  metrics are never redefined after seeing results. (2) **Q8** — VMDK external
  extents stay disabled by default. Both refusal paths (absolute path and
  directory escape) name `--allow-external-extents`, and
  `external_extent_refusal_names_the_flag` pins the hint. (3) **Q9** — an
  Appendix-A mismatch is recorded, not forced. The affected item is re-derived
  from the repository using ratios and counts; absolute wall times and RSS
  remain observations, not thresholds. (4) **Q15** — the VHD dynamic-reader
  sector bitmap keeps `ignore` as the default. `honour` becomes the default
  only after a VHD written by a real tool validates the difference, and the
  number of differing sectors is then reported as a note. (5) **Q17** — a
  split image with a missing middle segment keeps the implemented behaviour:
  `SPLIT_SEGMENT_GAP` names the missing numbers, the run exits 3, and only the
  contiguous prefix is read. The size of a missing segment is never guessed,
  and no zero-fill option is added.
- **Evidence:** the user's answers of 2026-12-06; `cargo test --all-features
  --locked --test regress_vmdk_safety` passes 5/5 including the new hint test;
  the full gate result is recorded in the matching `docs/PROGRESS.md` entry.
- **Non-decisions:** no metric, threshold, baseline, score, emission rule,
  output name or default output changes. The VHD bitmap default and the
  split-gap policy are unchanged; `honour` is not promoted without a real-tool
  fixture, and no gap-filling flag exists. H-45 and the rest of Part R remain
  as recorded in D-95.

## D-97. Part O questions answered: library API, inflate backend and E01 cache (Q19/Q20/Q21, 2026-12-08)

- **Context:** round 3 of the harness raises three questions for Part O. The
  user answered all three on 2026-12-08 after the recommendations were
  presented: Q19 (library API stability), Q20 (a faster inflate dependency)
  and Q21 (E01 cache memory).
- **Decision:** (1) **Q19 — library API.** Lazare is documented as a "CLI +
  library", not as CLI-first; the public `Need` enum is therefore library API.
  H-47 states the contract in the existing doc comment and changes no variant.
  H-48 may add an exact-need lower bound only through a private analyzer
  channel; no public `MoreAtLeast(n)` variant is added, so no semver break and
  no `#[non_exhaustive]` migration is needed. (2) **Q20 — inflate backend.**
  First remove avoidable E01 work (exact-length reads, a reused inflater per
  worker). Adopt a faster backend only if it beats `miniz_oxide` by at least
  1.3× on `O-E01-T1`, is pure Rust by preference, passes `cargo deny` and
  `cargo audit`, builds on MSRV 1.85 and keeps the E01 differential tests
  green. The measured choice and its dependency record are written in a
  follow-up decision. (3) **Q21 — E01 cache.** The chunk cache is charged to
  the same `--max-memory` accounting as the carve buffers, sized
  `min(2 × threads × 4 MiB, --max-memory / 4)`, with a 256 KiB floor when the
  budget is small. It never bypasses the reserve-before-allocate rule.
- **Evidence:** the user's 2026-12-08 answers; the H-46 baseline
  (`bench/perf/baseline-7a712a7-deletedimage.json`) and the Part O protocol
  (`docs/PERFORMANCE.md`); H-47 states the `Need` contract without an API
  change and its soundness test pins it.
- **Non-decisions:** no public enum variant, no new dependency and no cache
  accounting change is made by this record; H-49/H-48 implement their parts
  under the measured acceptance rules above. Q5/Q8/Q9/Q15/Q17 (D-96) remain in
  force and the frozen benchmark files are untouched.

## D-98. H-49 E01 reader: exact reads, reused inflater, budgeted cache; zlib-rs rejected; interim container ratio (Q20/Q21, 2026-12-09)

- **Context:** H-49 rewrites the EWF chunk path. The harness proposes a
  container-read ratio ≤ 1.2× and a faster inflate back-end only when it beats
  `miniz_oxide` by ≥ 1.3× on `O-E01-T1`. The reader is measured with the
  Part O counters; wall time remains advisory (D-96 rule 11).
- **Decision:** (1) **Reader.** Each `ChunkRef` carries a stored extent: the
  distance to the next distinct chunk offset, and for the last chunk the next
  section descriptor or the segment end. A compressed chunk is inflated inside
  that extent through one reused `flate2::Decompress` and one bounded input
  window per worker; a stored chunk is read once as
  `min(stored_len, chunk_size + 4)` payload plus the Adler-32 trailer. The
  decoded-chunk cache is sized `min(2 × threads × 4 MiB, --max-memory / 4)`
  with a 256 KiB floor and the applied size is subtracted from `--max-memory`
  before any carve buffer is reserved. No public `Need` variant is added
  (Q19 / D-97). (2) **Q20.** `flate2` with the `zlib-rs` feature is
  **rejected**: 1.031 s versus 1.118 s wall (1.08×, below 1.3×) and its
  carved digest `c4c32469…` differs from the required `6b40d716…` (reproduced
  twice). The default `miniz_oxide` back-end stays; no dependency or
  `Cargo.lock` change is committed. (3) **Threshold.** The measured
  one-thread `O-E01-T1` ratio is 1.33× (89,516,138 / 67,343,534 container
  bytes). The remaining 22,172,647 bytes are 499 chunks re-read twice or three
  times by the carve-window growth in `carve_one_with_scratch`, which re-reads
  the whole prefix after each doubling; that is H-48's delta-read scope. The
  Part O threshold is therefore tightened from 5.0× to 1.35× now, and H-48
  tightens it again to ≤ 1.2×.
- **Evidence:** `cargo test --test e01_exact_reads` 4/4 (seeded differential
  over compressed/stored, short-final and one-chunk images; exact-read
  counting; cache resizing), E01 unit tests 3/3, `regress_e01_safety` 6/6 and
  `evidence_formats` 13/13. The focused Part O run on the release binary
  SHA-256 `c70d9001722e931405af50a84a3c1963bf6f54f43e24791a2831daf2bc696e2d`
  (`/home/kali/gate-logs/parto-h49-final.log`, parent `7a712a7` built at
  `a3ad016c…`) reports O-SYNTH 1.05×/8.8 MiB, O-RAW-T1 1.19×/13.0 MiB and
  O-E01-T1 1.33×/25.9 MiB, exit 0, with advisory wall 3.73× raw and 11.18×
  E01 in that interleaved session. The full `scripts/gate.sh` is GATE GREEN
  with 273 tests (266 passed, 7 ignored), golden G7 8/8, review repro 0
  failures/2 skips and the 16-target 60 s fuzz smoke. The Q20 A/B
  used `bench/perf/bench_o.py --reps 5` with both binaries in one session.
  The H-46 self-check was made cold-runner safe (warm-up plus the median of
  three runs) after CI run `48228617407` failed it at 0.30× on a cold runner.
- **Non-decisions:** no golden digests, scan semantics, warning codes, frozen
  benchmark file or existing test changed; H-49 adds only
  `tests/e01_exact_reads.rs` and the defaulted `ImageSource` cache hooks.
  `zlib-rs` is not added; the cached bytes are charged through the existing
  `--max-memory` budget, not outside it. The 1.2× proposal stays the H-48
  target rather than being declared met now.

## D-99. H-51 durable-write cadence: 64-file batches on ext4; concurrency and fdatasync rejected (2026-12-10)

- **Context:** the H-47/H-49 tree leaves a raw one-thread scan at
  `--sync batch` 0.290 s against 0.216 s for `--sync none` (1.343×), above
  the H-51 proposal of ≤ 1.25×. The durable guarantee (D-90) requires every
  staged file to be fsynced before its rename and the touched directories to
  be flushed after the batch. The harness arms are `sync_data`, the batch
  size 64/256/1024, per-worker staging, and the existing directory flush.
- **Decision:** `SYNC_BATCH` becomes 64 (was 256). The policy and its order
  are unchanged; only the cadence at which a batch is flushed and published
  changes. Two candidate arms are rejected: (1) **concurrent data flushes**
  on scoped threads sized by the available cores were measured at 1/2/4/8/16
  workers and never improved the ratio (1.32–1.36×; ext4 serialises the
  journal commits), and they make the frozen
  `tests/write_durability.rs::strace_order::data_flush_precedes_rename`
  flaky because the rename is traced on the writer thread while the fsync
  runs on a flush thread (reproduced once in five runs). The arm is reverted.
  (2) **`File::sync_data`** (fdatasync) cannot be committed under the Part O
  no-test-edit rule: the frozen strace test traces only `fsync(` and asserts
  `flushes > outputs`, so the arm cannot be adopted without editing a test.
  It is not used, and the durability semantics are not weakened.
- **Evidence:** ext4 on `/dev/sda1` (VMware, 4 vCPUs), raw twin of
  `DeletedImage`, `bench/perf/bench_o.py --reps 5`, interleaved rounds.
  One thread: 64-file default 0.247 s vs none 0.220 s = **1.123×**; the
  256-file binary measured 0.282 / 0.225 s = 1.253× in the same session.
  Four threads: 0.145 / 0.127 s = 1.142×. All runs wrote 254 files and
  digest `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  (10,543,163 bytes). The sweep measured 32/48 files at 1.00×, 64/96 at
  1.09×, 128 at 1.18× and 256 at 1.27×. E01 default/none is 1.007×.
  Thread-scaling medians and the 4-vCPU written reason are in
  `docs/PERFORMANCE.md` §9 and the H-51 PROGRESS entry.
- **Non-decisions:** no change to `SyncMode`, `publish_file`,
  `sync_directory`, the manifest write, the `each`/`none` paths or any
  warning/exit code; no test, frozen benchmark file, golden digest or
  output byte changes. `Cargo.toml`/`Cargo.lock` stay unchanged. Wall time
  remains advisory under D-96 rule 11 and session-local; the ratio is the
  recorded result.

## D-100. H-48 carve windows: delta reads and a 16 KiB PNG first window; E01 1.20x deferred (2026-12-10)

- **Context:** after H-47/H-51 a raw one-thread scan of the `DeletedImage`
  twin read 311,627,443 bytes for 261,628,416 (1.191x): the 128 MiB discovery
  pass plus 39.5 MiB of carve-phase reads for 319 candidates. Every growth
  step dropped the buffer and its `MemoryBudget` permit and re-read the whole
  prefix. On E01 the carve phase caused about 1,100 container chunk loads
  beyond one per chunk (9,085 reads for 7,985 chunks, 14%). The 1,500-PNG
  fixture read 0.74x of the image in the carve phase. The harness arms are a
  delta/growing window, an exact-need jump, discovery-chunk reuse, initial
  windows by type, and a ≤ 1.20x E01 target.
- **Decision:** growth keeps the already-read prefix and reserves only the
  additional bytes. `MemoryBudget::try_reserve` is a non-blocking delta probe
  and `BudgetGuard::absorb` extends the guard after it succeeds; when the
  delta does not fit, the old path drops the buffer, releases the permit and
  performs the blocking reserve, so a waiter never holds a permit
  (ADR-H15). The first window is 16 KiB for PNG (134 of 149 benchmark PNGs
  are ≤ 16 KiB, median 1.7 KB) and stays 64 KiB for JPEG and PDF. Measured
  limits: O-SYNTH 1.25x → **1.10x** (measured 1.04x) and O-RAW-T1 1.25x →
  **1.15x** (measured 1.119x). O-E01-T1 stays **1.35x**.
- **Evidence:** 1,500-PNG fixture (64 MiB, 15,049-byte PNGs, 44,739-byte
  slots): carve reads 24,592,368 bytes = **0.366x** (was 0.74x; proposed
  ≤ 0.5x), total 114,274,732 = discovery 67,108,864 + written 22,573,500 +
  carve. Raw DeletedImage strace: **292,802,227 bytes = 1.119x** (was
  1.191x); with `--max-output 1`, 301,084,280 → 282,259,064, so carve reads
  fell **39.5 → 20.7 MiB** (-47.6%) while the write stage still re-reads
  10,543,163 bytes. Preads rose 815 → 833 because delta growth issues more,
  smaller reads; the gated metric is bytes. E01: 89,516,138 / 8,880 preads →
  **89,233,584 / 8,855 = 1.325x**; with `--max-output 1`, 79,295,445 /
  8,469. Delta growth saved only 0.28 MiB on E01 because prefix chunks were
  cache hits: the residual is **484 carve initial-window loads + 386
  write-stage loads**, not growth. Wall, interleaved with the H-51 binary:
  raw 5 reps 0.247 → 0.235 s = **1.051x**; E01 3 reps 1.042 → 1.052 s =
  0.99x (advisory). VmHWM 14.2 MiB raw / 26.4 MiB E01 (limit 32). Every run
  wrote 254 files, digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`,
  10,543,163 bytes. Focused Part O: O-SYNTH 1.04x / 8.5 MiB, O-RAW 1.12x /
  1.15x / 14.2 MiB, O-E01 1.33x / 1.35x / 26.4 MiB; `PERF GATE: PASS`.
- **Deferred:** the E01 ≤ 1.20x target is not reachable with this change.
  The over-read beyond each carved end is 8.37 MiB, mostly power-of-two
  JPEG/PDF windows, and closing the remaining ≈ 5.0 MiB needs cross-phase
  discovery-chunk reuse, retaining prefixes across phases, or writing from
  the carve buffer; those couple discovery with carve and the
  `--max-candidates` quota (H-38) or raise the 32 MiB VmHWM. The exact-need
  jump needs a private analyzer channel (D-97) and cannot close it alone.
  Smaller PNG/JPEG first windows (4 KiB / 32 KiB) simulate about 3 MiB more
  but over-fit the benchmark and add growth rounds on the corpus. All are
  recorded and skipped; the 1.35x limit still binds the H-49 result and is
  not weakened.
- **Non-decisions:** no public `Need` API change, no `MoreAtLeast`, no
  `flate2`/`zlib-rs`, no `Cargo.toml`/`Cargo.lock` change. No change to
  candidate/quota determinism, warning/exit codes, the `--max-memory`
  protocol, D-90 durability, golden output or semantics. No frozen file
  (`scripts/perf_gate.py`, `bench/perf/thresholds.toml`,
  `bench/perf/baseline-0.0.2.json`) was edited, and no existing test was
  modified; the new `tests/read_amplification_small.rs` and the
  `try_reserve`/`absorb` unit test are additions. Wall time stays advisory
  under D-96 rule 11.

## D-101. H-50 zero-page discovery walk kept below the proposed 1.10x (2026-12-10)

- **Context:** discovery used one `memchr::memmem` pass per enabled type over
  each 4 MiB task. 49.6% of the `DeletedImage` pages are all-zero; the
  harness profiles the phase before changing it and requires the candidate
  list, candidate order and `--max-candidates` quota to stay identical. The
  H-50 proposal is a raw full-scan wall ratio of ≥ 1.10x against the H-47
  build, with S9/S10 flood timings inside 10%.
- **Decision:** keep the zero-page walk. `HeaderWalker` records the maximal
  runs of non-zero 4 KiB pages once per task and shares them across the
  types; each type still runs `memmem` in type-major order, so the candidate
  list and quota are unchanged. A needle containing a zero byte falls back to
  a whole-buffer search. A single `memchr`/`memchr3` multi-type pass and
  `aho-corasick` are rejected: they would interleave the type-major order or
  add a dependency, and the profile shows the discovery read, not matching,
  dominates (`--types png` discovery 0.120 s for 261.6 MiB).
- **Evidence:** raw `DeletedImage`, `bench/perf/bench_o.py`, interleaved with
  the H-48 parent: full 0.244 → 0.237 s = **1.030x**; `--max-output 1`
  0.185 → 0.174 s = **1.063x**; discovery with one candidate 0.152 →
  0.131 s = **1.160x**; E01 full 1.099 → 1.051 s = **1.046x**. VmHWM
  14.3 / 12.5 / 8.2 / 27.1 MiB, unchanged. S9 4 MiB 0.159 → 0.164 s
  (1.033x slower) and S10 64 MiB 0.300 → 0.313 s (1.046x slower), inside the
  10% guard. Differential (raw and E01 at threads 1/2, S9, S10, all 30
  corpus files as images): candidate/carved/file counts identical; the full
  runs keep the 254-file digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`.
- **Missed bar:** the proposed full-scan ≥ 1.10x is not met. H-48 and H-51
  landed before H-50 in this tree, so the default wall is now dominated by
  the carve windows and the 64-file durable write stage, not by the header
  passes. The item is closed with the measured 1.030x/1.063x/1.160x rather
  than by weakening the proposal; the walk stays because it moves the
  discovery counter with an exact candidate list and no flood regression.
- **Non-decisions:** no change to the match order, quota assignment,
  `count_scan_task`/`scan_task` agreement, warning/exit codes, output bytes,
  `--max-memory` protocol or durability. No new dependency, no frozen
  threshold/baseline edit, and no existing test modified; the three
  `h50_tests` unit tests are additions. Wall time remains advisory under
  D-96 rule 11.

## D-102. H-52 decode-mode JPEG validation: strict scan first, scaled verify, no note changes (2026-12-10)

- **Context:** `--validate decode` on the raw `DeletedImage` twin cost 4.84x
  the default wall; JPEG dominated at 6.23x. A profile of 62 strict scans and
  72 decodes put the strict baseline scan at 632 ms and the pixel decode at
  308 ms. Cross-tabulating the two results showed 46 files that decode
  successfully and are then rejected by the strict scan (35 of them only for
  "extra entropy data after the last MCU"), 3 strict `None`, 13 strict `Ok`
  and 10 decoder errors. The harness requires the same digest, labels,
  scores and notes, with the splice rate at or below 0.001.
- **Decision:** three changes, all inside the JPEG validator:
  1. The strict scanner's per-bit `HashMap<(length, code), symbol>` lookup
     becomes canonical arrays (`counts`, `first_code`, `first_symbol`,
     `symbols`) plus a 10-bit prefix table. The entropy reader keeps a
     committed bit window of at most 23 bits and a 4-slot ring of input
     offsets, so each byte is loaded once; `take_marker` resumes at the byte
     after the padding and still reports the first non-marker byte.
  2. The strict scan runs before the pixel decode. The pixel decode is
     skipped only when the strict rejection is exactly the final post-scan
     "extra entropy data after the last MCU" and the next marker after the
     rejected trailer is the analysed EOI. jpeg-decoder 0.3.2's
     `read_marker` deliberately skips extraneous bytes to the next marker
     (libjpeg compatibility), and `read_info()` has already succeeded, so
     the full decode can only reproduce the same Partial note. Any other
     marker keeps the decode authoritative.
  3. When the strict result is `Err` or `None`, pixels are never consulted:
     the validator confirms decoder success at 1/8 scale
     (`Decoder::scale(1, 1)`), capturing `info()` before scaling so the
     dimension note is unchanged, and falls back to a fresh full decode if
     scaling itself fails. Strict `Ok` files still decode fully for the
     content-continuity check.
  The trailer position is converted from entropy-relative to file-relative
  before `trailer_marker_is_eoi` uses it. A snapshot/restore 9-bit peek was
  measured first and rejected (JPEG decode 0.400 -> 0.469 s).
- **Evidence:** raw twin 261,628,416 B, `bench/perf/bench_o.py`, one thread,
  medians of 21 reps over three interleaved rounds: default 0.227-0.231 s,
  decode 0.432-0.435 s, ratio **1.879-1.908x, median 1.903x** (CPU ratio
  2.05-2.10x; VmHWM 14.3-14.4 MiB, unchanged). JPEG-only wall 0.163-0.174 ->
  0.369-0.384 s; PNG and PDF stay at 1.0-1.4x. The 254-file
  `--validate decode` JSON has zero validation-field diffs against the H-48
  build and keeps digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  (254 files, 10,543,163 B) with identical counters. The splice guard is
  3/4,000 = 0.0008 (limit 0.001); both PNG bomb guards pass.
- **Non-decisions:** no label, score or note changed; the differential
  compares `validation`, `validity`, `notes`, `checks` and
  `validated_bytes` per file. No frozen threshold, baseline, metric or
  `scripts/repro_xfail.txt` edit, no dependency change (`miniz_oxide` stays,
  D-98), no existing test changed. One new unit test
  (`h52_trailer_eoi_skip_keeps_the_strict_note`) pins the note and the
  absolute trailer position. Wall time remains advisory under D-96 rule 11.

## D-103. H-34 credits every finished chunk read after a budget stop (2026-12-10)

- **Context:** D-84 stopped claiming full coverage after an expired
  `--time-budget`, but the 8 GiB sparse probe (`rv_misc.py l2`, `--threads 1
  --time-budget 1`) still reported `bytes_scanned = 0` and throughput 0 after
  a second of discovery. `scan_progress.done` was credited only for tasks
  that reached a candidate-quota branch or the fallback `scan_task`; a batch
  of zero-candidate chunks credited nothing, and a batch cut by the stop was
  dropped as a whole. D-84's rule is finished tasks only, never in flight;
  the lower bound must not round to zero.
- **Decision:** `BatchScan` records whether its `read_exact_at` finished.
  `find_candidates` credits `task.scan_len` for every finished read in three
  places: (1) the `quota == 0` branch, where the combined pass has already
  read and counted the chunk; (2) the stop check after the parallel pass,
  where every joined entry with `read = true` is credited before leaving;
  (3) the per-task stop check in the quota loop, where the current and all
  later joined reads are credited before the break. `scan_task` keeps its
  own `examined` credit, so a task is counted exactly once. In-flight chunks
  are never credited because the parallel pass is joined before any of
  these credits. `bytes_scanned` stays `min(done, planned bytes)` and the
  schema is unchanged. A completed scan pass now always reaches
  `done == total`, so a later-stage expiry keeps full coverage, as D-84
  already required.
- **Evidence:** plain 8 GiB sparse image on the workspace ext4 filesystem
  (the probe's workdir class), `--mode raw --no-fs --threads 1
  --time-budget 1`: three runs exit 3 with `TIME_LIMIT`,
  `nondeterministic_stop = true`, `interrupted = false`, and
  `bytes_scanned` 595,591,168 / 704,643,072 / 796,917,760 B
  (0.55-0.74 GiB) of 8,589,934,592 B; `duration_ms` 1012 / 1009 / 1069 and
  `throughput_mib_s` 560.7 / 665.4 / 710.4 against
  `bytes_scanned / duration` 561.3 / 666.0 / 710.9. The same scan finishes
  in 0.93 s on a tmpfs workdir (H-50 skips matching over zero pages), where
  the probe correctly reports exit 0 and full coverage; the stop evidence
  therefore comes from ext4, the filesystem of the probe workdir. The new
  `tests/time_budget_cli.rs` case runs the plain 8 GiB probe in a tempdir
  and checks exit 3, `TIME_LIMIT`, `interrupted = false`,
  `0 < bytes_scanned < image_size`, and throughput inside the interval
  implied by the truncated `duration_ms` for `bytes_scanned / duration`.
  The existing `SlowSource` and
  completed-scan controls in `tests/work_budgets.rs` still pass.
- **Non-decisions:** no report key, label, score or note changed; no frozen
  threshold, baseline, metric or `scripts/repro_xfail.txt` edit; completed
  runs and the golden digest are unchanged. No new dependency.

## D-104. H-53 removes budget hold-and-wait with interruptible waits and an atomic exchange (2026-12-10)

- **Context:** `--repair` on two 7.3 MB truncated JPEGs hung forever at
  `--max-memory` 16M, 20M and 28M with `--threads 2` (6/6 runs, all threads
  in `futex_do_wait`). A worker kept its carve-buffer permit while
  `attempt_repair` called the blocking `BudgetGuard::reserve` for the rebuilt
  file; two workers could therefore each hold a permit and each wait for the
  other's release (classic hold-and-wait). The untimed `Condvar::wait` also
  ignored `Stop`, so `--time-budget` and the first SIGINT could not end it.
  H-48's `try_reserve` stop-gap was rejected because it silently drops one of
  two repairable files and depends on scheduling.
- **Decision:** (1) `MemoryBudget::reserve_impl` polls with
  `wait_timeout(50 ms)` when a `Stop` is supplied and returns a typed
  `BudgetWaitError::Interrupted`; `reserve` keeps the old untimed interface
  for phases with no stop controller and no competing holders. (2) Added
  `MemoryBudget::exchange(held, want, what, stop)`: it gives back `held`,
  wakes any waiters, and then waits for `want` **holding no permit**; the old
  permit is consumed on success and on failure, signalled by
  `BudgetGuard::disarm`. `attempt_repair` now exchanges the carve permit for
  the rebuilt-file permit (`BudgetGuard::assume`) instead of reserving while
  holding. The prefix stays readable in `scratch`; only its accounting is
  transferred. (3) A `want` above `--max-memory` is an explicit
  `CANDIDATE_SKIPPED_BUDGET` outcome with exit 3, never a silent per-file
  note; `Interrupted` maps to `CarveOutcome::TimeLimit`. (4) The initial carve
  reserve, carve growth, B-06 head initial/growth and B-06 stitch reserve now
  use `reserve_interruptible`; the optional B-06 gap-flag cache insert uses
  `try_reserve`. The carve-growth path already dropped its buffer and permit
  before blocking (H-48), so it was not converted to `exchange`; doing so
  would only copy or re-read a buffer the current code legitimately resets.
- **Evidence:** fixture `mk_big_trunc.py OUT 2 2000 0.9`
  (17,850,731 B; two 7,295,339 B truncated JPEGs). Before the fix the HEAD
  binary times out at 16M / 20M / 28M and completes at 24M / 32M. After the
  fix, 5 runs at each of 16M, 20M, 24M, 28M and 32M all exit 0 with
  `files = 2` and `stats.repaired = 2`, no warnings (25/25). `--time-budget 3`
  at 16M exits 3 in 3.4 s with a report (`TIME_LIMIT`,
  `nondeterministic_stop = true`); one SIGINT at 16M exits 4 with a report
  (`INTERRUPTED`) in under a second. `tests/memory_budget.rs`
  `repair_with_tight_budget_does_not_deadlock` times out on unfixed HEAD
  (20 s `recv_timeout`) and passes after the fix (2.81 s), repairing both
  files at 16M. Unit tests: `exchange_breaks_the_hold_and_wait_cycle`
  (two holders of 40/100 each request 90) and
  `interruptible_reserve_returns_within_one_poll_after_stop` (a parked
  waiter returns within 200 ms of `Interrupt::request`). The harness's
  illustrative numbers for the exchange test (two 60-byte holders of a
  100-byte budget) cannot coexist; the repository test uses the smallest
  shape that does (40 + 40 fits, 40 + 90 does not). `bench_o.py` on the raw
  `DeletedImage` twin still writes 254 files with digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  and 10,543,163 B.
- **Non-decisions:** no report key, label, score, note or exit code changed
  for runs that complete; repaired lengths that exceed the budget now skip
  the candidate with the existing `CANDIDATE_SKIPPED_BUDGET` warning.
  Discovery hit-list, footer-list and write-buffer reservations keep the
  untimed `reserve`: they run in phases with no second holder (the first is
  released before carving) and are off the H-53 blocked path. No frozen
  threshold, baseline, metric or `scripts/repro_xfail.txt` edit; no
  dependency change.

## D-105. H-54 restarts the JPEG trailer scan at a wholly unread byte's start (2026-12-11)

- **Context:** H-52's committed-window reader speculatively fills up to four
  input bytes and records each unit's end offset. `take_marker` restarted the
  byte-wise marker scan at the end of the oldest unconsumed unit. When the
  window length was a multiple of eight that unit was **wholly unread**: the
  byte-at-a-time reference reader would not have advanced past it, so the
  restart at its end skipped one junk byte that preceded `FF D9`. The H-52
  differential compared output files on a corpus with no junk-before-EOI
  case, so the regression was invisible.
- **Decision:** record `unit_start` next to `unit_end` in the same ring.
  `take_marker` chooses the table by `window_bits % 8`: a wholly unread unit
  (`0`) restarts at its start, a partially consumed unit restarts at its end
  because the remaining padding bits belong to that byte. The
  pending-marker/end-of-data paths are unchanged. Nothing else in the
  validator changed: one junk byte still produces
  `suspect` / `partial` / score 80 with the existing
  "extra entropy data after the last MCU" note.
- **Evidence:** the regression reproduces with
  `scripts/jpeg_trailer_diff.py --n 300 --seed 7` against the frozen parent
  `7a712a7`: 88 of 600 one-junk-byte variants differed (44 each for `00` and
  `41`; clean, two-byte and cut variants were identical). Three red tests
  fail on the pre-fix build: the deterministic
  `[0x12, 0x41, 0xFF, 0xD9]` stream, a 2,000-case seeded comparison against
  a byte-wise reference reader, and the committed `jpeg_02` corpus JPEG with
  one junk byte (`0x00` or `0x41` before EOI). After the fix all three pass
  and the differential is **0 / 1,500 variants for seed 7 and 0 / 1,500 for
  seed 11**. `jpeg_splice_property.py --pairs 4000 --assert-max-rate 0.001`
  reports 3 / 4,000 = 0.0008 (unchanged). Decode/default wall on the raw
  `DeletedImage` twin, five interleaved single-rep rounds on tmpfs:
  default 0.252 s, decode 0.444 s, ratio **1.762x** (limit 1.8x); on ext4
  the same medians are 0.754 s and 0.926 s, ratio 1.228x. Both modes keep
  digest `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  with 254 files and 10,543,163 B. `cargo test --all-features --locked`:
  286 registered, 278 passed, 8 ignored, 0 failed.
- **Non-decisions:** no score, label, note, threshold or golden output
  changed; the one-byte-junk class keeps its pre-H-52 label. The differential
  script is committed as a regression guard, but the gate keeps its existing
  runtime; it can be run manually or in a nightly job. No dependency change.

## D-106. H-55 bounds E01 open-time metadata and makes stored lengths logarithmic (2026-12-11)

- **Context:** H-49's `assign_stored_lengths` found the next section boundary
  with a linear scan for every chunk, so a hostile table of C entries and S
  padding descriptors cost O(C x S). `parse_sections` also had no cap on the
  number of sections or table entries and did not charge any of the
  `ChunkRef` table to `--max-memory`: a 4.7 MB hostile file with 400k chunks
  and 40k sections opened in 17.4 s on the H-49 build, and a 4M-chunk file
  reached 309 MiB RSS while the user may have asked for 16 MiB.
- **Decision:** three bounds, all additive:
  1. `assign_stored_lengths` uses `boundaries.partition_point(|b| *b <=
     chunk.offset)` on the already-sorted boundary list (the `starts`
     duplicate search was already logarithmic). A unit test compares the
     binary result with the old linear `find` on 500 seeded boundary sets.
  2. `ContainerLimits { max_sections, max_bytes, stop }` threads through
     `OpenOptions` and `E01Image::open_with_limits`. `max_sections` defaults
     to 2^20 and is exposed as `--max-container-sections` on `scan` and
     `info` (0 = unlimited). `max_bytes` is the existing `--max-memory` on
     `scan` and a new `--max-memory` on `info`; 0 = unlimited. The estimate
     per chunk is 40 B for `ChunkRef` plus 8 B for the sorted `starts` copy,
     and it is checked before the table entries are read and before
     `try_reserve_exact`, per segment and across segments. A hard
     `MAX_EWF_CHUNKS = 2^26` guard (64M chunks = 2 TiB of 32 KiB chunks)
     stays even when the byte budget is unlimited.
  3. The stop closure is polled for every section descriptor and every 4,096
     table entries. `scan` passes SIGINT plus the `--time-budget` deadline;
     opening time now counts against that budget, so a scan that starts after
     the deadline stops on its first check instead of receiving a fresh one.
     `info` passes SIGINT only.
- **Evidence:** the red ratio test (20k chunks / 2k sections versus 80k / 8k)
  took 0.689 s -> 11.13 s before the fix (**16.16x**, fails the 6x limit) and
  17.8 ms -> 75.1 ms after (**4.22x**). `mk_hostile_e01.py OUT 400000 40000`
  (4.6 MB) now opens in 0.118 s. The 4M-chunk / 40k-section fixture
  (19.0 MB) fails at `--max-memory 16M` with
  "E01 chunk table needs 183 MiB (> --max-memory 16.0 MiB)" in 6 ms with
  0.2 MiB VmHWM, and opens at 1G with 309 MiB VmHWM (within 1G + 16 MiB).
  `scripts/fuzz.sh 60 fuzz_e01` is green. The VHD/VMware/open-image fuzz
  corpus output was not committed. Both the raw twin and `DeletedImage.e01`
  keep digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  with 254 files and 10,543,163 B. `cargo test --all-features --locked`:
  290 registered, 282 passed, 8 ignored, 0 failed.
- **Non-decisions:** table checksums, section checksums and acquisition
  hashes are still not verified (separate integrity work, H-59); container
  metadata is charged but decoded-chunk caching keeps its existing H-49
  accounting. The library-level `open_image` keeps an unlimited byte budget
  (no CLI value to inherit); the CLI always supplies `--max-memory`. A
  legitimate acquisition whose chunk table exceeds the default 1G budget now
  needs a larger `--max-memory`; that is the §3.1 rule, and the error names
  both the need and the limit. No label, score, note, carved byte, frozen
  threshold or dependency changed.

## D-107. H-58 creates private temporary names with `O_EXCL` and warns on writable output directories (2026-12-11)

- **Context:** carved outputs, the `SHA256SUMS` manifest and the JSON report
  built `<final>.tmp<pid>-<n>` and opened it with `File::create`
  (`O_CREAT|O_TRUNC`), which follows a symlink planted between the
  output-directory emptiness check and the first write. The frozen A POC
  overwrote the victim file and published the final output as a symlink to it;
  `--force` was not needed.
- **Decision:** one shared `util::create_private_temp` is used by carved
  outputs (`stage_output`), `write_file_atomic` (manifest) and
  `write_json_atomic` (JSON report):
  1. The name keeps the historical `.tmp` infix:
     `<ext>.tmp<pid>-<16 hex>`, where the suffix comes from
     `std::hash::RandomState::new().build_hasher().finish()` (OS-seeded, no
     new dependency). It is unpredictable, not a cryptographic secret.
  2. The file is opened with `OpenOptions::write(true).create_new(true)`
     (`O_CREAT|O_EXCL`) and mode `0o644` on Unix, so any existing entry,
     including a symlink, is refused instead of followed or truncated.
  3. `ErrorKind::AlreadyExists` retries a fresh random name up to 8 times, so
     a stale temporary from a crashed run or a planted name cannot block the
     output path. Other errors keep their path context.
  4. The final POSIX `rename` already replaces a destination symlink rather
     than following it and is unchanged.
  5. Q23: an output directory whose mode has any group/world write bit
     (`0o022`) emits a non-incomplete `OUTPUT_DIR_INSECURE` warning naming
     the mode, but the run continues. There is no refusal for a writable
     directory and no symlinked-output-directory check.
- **Evidence:** before the fix, the two new `tests/write_durability.rs` tests
  failed (the victim held the PNG bytes; the warning was absent). After it,
  all 8 write-durability tests pass. `scripts/symlink_poc.py` on frozen A
  reports the victim starting with `\x89PNG\r\n\x1a\n`, `final_is_symlink:
  true` and exits 1; on the fixed build it reports `PRECIOUS`,
  `final_is_regular: true` and exits 0. The raw twin and `DeletedImage.e01`
  both keep digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  with 254 files, 10,543,163 B and rc 3. `cargo test --all-features --locked`:
  292 registered, all non-ignored pass; fmt and clippy clean; G9 reports 56
  scan options.
- **Non-decisions:** the temporary suffix, cleanup glob (`*.tmp*`), output
  bytes, manifest bytes and report bytes are unchanged; no new dependency or
  format field was added. Randomness prevents name prediction, it does not
  make a shared directory a trusted store. Refusing writable output
  directories, refusing symlinked outputs and using a cryptographic RNG are
  deliberately not adopted (Q23).

## D-108. H-57 keeps a partial report and manifest when output writes fail (2026-12-11)

- **Context:** a write failure inside the staged output path returned `Err`
  before the report was built. On a 6 MiB tmpfs (`enospc.sh`) the frozen A
  build published 122 carved files, then exited 1 with no JSON report and no
  `SHA256SUMS`; a failure inside `flush_output_batch` also drained the pending
  list without recording the files already renamed. The report is the only
  index of the evidence, so losing it makes the published tree unverifiable.
- **Decision:**
  1. `flush_output_batch` records every successful rename (bytes, stats,
     `CarvedFile`) before it returns the first publish or directory-flush
     error. It removes the failed item's temporary and every temporary of the
     rest of that batch, but never deletes a renamed output.
  2. `write_outputs` returns `WriteOutcome { files, warnings, error }`. A stage
     failure first flushes the finished files of the pending batch, then keeps
     the error for the report instead of returning early. The final flush is
     skipped once a failure is recorded.
  3. `publish_scan_outputs` pushes the additive `OUTPUT_WRITE_FAILED` warning
     (now an incomplete code, so the run exits 3), then writes the manifest on
     a best-effort basis. A manifest failure pushes its own
     `OUTPUT_WRITE_FAILED` message. The metadata-pass manifest follows the
     same rule.
  4. The existing report path still writes the JSON/CSV report after the
     warning is attached. Exit 1 remains only for a run where the report
     itself cannot be written; interrupted runs keep exit 4 and a second
     SIGINT is H-60's concern.
  5. `LAZARE_TEST_WRITE_FAIL_FILE` plus `LAZARE_TEST_WRITE_FAIL_AFTER` inject a
     deterministic `Write` error after N bytes when the basename or relative
     path matches. The seam is inert unless both variables are set; it lets
     the CLI test reproduce a partial stream without a size-limited mount.
- **Evidence:** the two new `tests/write_durability.rs` cases failed before
  the fix (exit 1, no report) and pass after it. The fixed release on a 6 MiB
  tmpfs with `--manifest` exits 3, publishes 122 files, writes a report whose
  `files` list is byte-for-byte the 122 files on disk, writes `SHA256SUMS`,
  leaves 0 `*.tmp*` files, and warns `OUTPUT_WRITE_FAILED: ... No space left
  on device`. The frozen A binary on the same command exits 1 with 122 files
  and neither report nor manifest. The raw twin and `DeletedImage.e01` keep
  digest `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  (254 files, 10,543,163 B, rc 3). `cargo test --all-features --locked`:
  294 registered, all non-ignored pass; fmt and clippy clean.
- **Non-decisions:** a failed output is not retried, truncated or zero-filled;
  already-published evidence is never removed; `--manifest` remains opt-in;
  a report that cannot be written still exits 1. The warning code and the
  test variables are additive, and the success-path bytes are unchanged.

## D-109. H-60 finishes cleanup and the report after a second SIGINT (2026-12-11)

- **Context:** the second SIGINT called `std::process::exit(130)` from the
  `ctrlc` handler. That path runs no destructors, removes no temporary output
  and writes no report: the frozen A probe exits 130 with 171 `*.tmp` files and
  no report. The interrupt state was a process-global `OnceLock` reset on each
  install, so a signal could stop a later library scan. Separately,
  `count_scan_task` returned `read: true` for a header walker aborted by the
  stop, and H-34 credited that chunk as scanned although it was not completely
  searched.
- **Decision:**
  1. `Interrupt` gains `force: AtomicBool`. The first signal sets `requested`;
     a later signal sets `force` and returns from the handler. It never calls
     `exit`. `forced()` is read only on the main thread.
  2. `finish_scan_report` writes the report first, then returns 130 when
     `forced` is set (Q24), before the single-SIGINT exit-4 branch. If the
     report itself cannot be written the existing error path still exits 1.
     `--free-stream` and `--metadata` are skipped after the second signal so
     the report is not delayed.
  3. The handler forwards through `INTERRUPT_TARGET`, a `Mutex<Option<Weak<_>>>`
     holding the newest scan. `install_interrupt_handler` always creates a
     fresh state and retargets it; the `ctrlc` handler is registered once. A
     finished scan's weak target no longer upgrades, so it stops nothing.
  4. `count_scan_task` returns `read: !stopped`, where `stopped` is a walker
     aborted by the stop controller. Only completely header-searched chunks
     are credited to `bytes_scanned`.
  5. No temporary registry is needed: staged outputs are either published or
     removed by the H-57 write path, the report is written with its own
     temp+rename, and the second signal no longer bypasses that path.
- **Evidence:** the walker unit test failed before the fix and passes now; the
  handler-target unit test proves one dispatch stops only the newest scan and a
  second dispatch sets `force` without exiting. The 24-file CLI test holds the
  fsyncs with `strace -e inject=fsync:delay_enter=...`, sends two SIGINTs to
  the process group, and asserts exit 130, `interrupted: true`, an
  `INTERRUPTED` warning, no temp files and a report listing exactly the
  published files. `scripts/sigint_probe2.py` on the raw twin: frozen A exits
  130 with 171 temp files and no report; the fixed build exits 130 with 0 temp
  files and a report listing exactly the 64 files on disk. The raw twin and
  `DeletedImage.e01` keep digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  (254 files, 10,543,163 B, rc 3). `cargo test --all-features --locked`:
  297 registered; fmt and clippy clean.
- **Non-decisions:** one SIGINT still exits 4; the second signal does not
  preempt an in-flight `fsync` or interrupt a batch midway, so a slow flush is
  finished before 130. No signal-handler filesystem work is attempted (the
  handler only sets atomics). Exit 130 is reported only after the report is on
  disk; a failed report write remains exit 1. No output byte, report field or
  default changed.

## D-110. H-47 prefix guard: a cut object header keeps a PDF undecided (2026-12-11)

- **Context:** the H-56 gate's sampled H-47 proptest found a PDF mutation whose
  prefix (5,458 of 5,825 bytes) ended just after a `%%EOF` followed by the
  first two bytes of a new object (`8 `). The analyzer declared the earlier
  revision complete at 5,456; the full window parsed nine objects and two
  `%%EOF` candidates and selected revision 2 at 5,817. That violates the H-47
  contract: a final verdict must not change when the window grows.
  `looks_like_more_revision` recognised complete `xref`/`startxref`/
  `trailer`/` obj` text but not a marker cut by the window, and not the
  beginning of an object header.
- **Decision:** in Smart mode, while the window may still grow, a tail whose
  last line is a proper prefix of a revision marker (`%%EOF`, `%PDF-`,
  `xref`, `startxref`, `trailer`) or of an object header (`N`, `N G`,
  `N G o`, `N G obj`, whitespace-separated) returns `Need::More`. The scan is
  bounded to the same 64-byte tail window as before. `at_limit` behaviour and
  the `--pdf-eof` modes are unchanged.
- **Evidence:** the proptest regression seed now passes and is committed as
  `tests/regress_h47.proptest-regressions`; eight further 2,000-case runs
  passed. A unit test asserts the helper accepts `8 `, `8 0`, `8 0 o`,
  `12 3 obj`, `%`, `%%E` and `startxre`, rejects `8 x`/`8 0 x`/junk, and that
  the cut prefix returns `Need::More` while the completed marker still
  analyses. Raw and E01 scans of `DeletedImage` keep digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  (254 files, 10,543,163 B). fmt and clippy clean.
- **Non-decisions:** no prompt rule, weight, `--min-score` or output path
  changes; no new `Need` variant or API; the exhaustive prefix test and the
  image differential are unchanged. No performance claim is made here; the
  Part O read gate is re-run with H-56.

## D-111. H-56 adopts one `syncfs` per batch on Linux behind Q22 (2026-12-11)

- **Context:** the durable default cost 2.8× `--sync none` on ext4
  (0.709 s vs 0.248–0.268 s) while the repository reported 1.12× because
  `bench_o.py` defaulted its work directory to `/tmp`, which is tmpfs here
  and therefore does not pay for fsync. D-99's 64-file cadence did not change
  that: per-file fsync and per-file-fsync batching measured the same on ext4.
  Q22 required measuring the order *temp write → `syncfs` → rename →
  directory fsync* before changing the policy, with adoption only if it is
  ≤ 1.3× `--sync none` on ext4.
- **Decision:**
  1. `bench_o.py` records the work directory's file system as `workdir_fs`
     from `/proc/mounts`. A durable scenario (anything except `--sync none`)
     on `tmpfs`, `ramfs` or `overlay` is refused with exit 2 and a message
     that asks for a disk work directory or `--sync none`; `--sync none` on
     tmpfs stays allowed and is labelled. The image hash and digest protocol
     are unchanged.
  2. On Linux, `SyncMode::Batch` replaces the per-file `fsync` with one
     `rustix::fs::syncfs` on an output-directory handle per batch, then
     renames the batch, then flushes each touched directory once. The order
     D-90 requires — data durable before its rename, directory flush after
     the renames, manifest durable before it is published — is unchanged.
     The manifest keeps its own per-file `fsync` before its rename.
  3. `SyncMode::Each` keeps the serial per-file flush. Non-Linux `batch`
     keeps the previous per-file `sync_all` fallback (the design note names
     `FlushFileBuffers`/`F_FULLFSYNC`, but those paths are not built or
     measured on this host); no `unsafe` code is added.
  4. The dependency is `rustix = { version = "1", features = ["fs"] }`.
     `rustix` 1.1.6 was already in `Cargo.lock` through another dependency;
     only the direct declaration is new. `#![forbid(unsafe_code)]` stays.
  5. `tests/write_durability.rs` now traces `syncfs(` as well. In `batch`
     every data rename must follow a `syncfs` on the output directory, the
     manifest rename must follow its own `fsync`, and a directory `fsync`
     must follow the last rename; `each` and `none` keep their assertions
     (no `syncfs`).
- **Evidence:** the write-stage replay of the 254 outputs (64-file batches,
  ext4) measured none 0.043 s, each 0.529 s, per-file-fsync batch 0.524 s and
  one-`syncfs` batch 0.088 s. The full raw scan on ext4 (`--threads 1`,
  `--reps 9`, three separated rounds) measured `none` 0.216/0.216/0.217 s and
  `batch` 0.282/0.278/0.280 s — ratios 1.306/1.287/1.290, overall ≈ 1.29×,
  inside the Q22 bar. `each` measured 0.694 s (3.2×). Every run wrote 254
  files with digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  (10,543,163 B). Protocol checks: tmpfs + durable → exit 2 with
  `workdir_fs=tmpfs`; tmpfs + `--sync none` → rc 0, `workdir_fs=tmpfs`;
  ext4 + durable → rc 0, `workdir_fs=ext4`. The strace order test passes in
  all three sync modes, including the double-SIGINT test whose injected
  delay now targets `syncfs`.
- **Non-decisions:** `each` and `none` keep their meaning; the default stays
  `batch`; no output byte, report field, warning code or exit code changes;
  the 64-file cadence and D-99's rejected arms are unchanged. `syncfs`
  flushes unrelated dirty data on the same file system, including the
  previous run's deletions; that whole-filesystem behaviour is accepted for
  an acquisition tool and documented in `docs/PERFORMANCE.md` and
  `docs/REPORT.md`. XFS, btrfs and NFS were not measured, and no cross-file-
  system ratio is claimed. Absolute wall times remain session-local under
  D-96 rule 11; the ratio is the claim.

## D-112. H-59 replaces the split-blind read counter, adds a 24-row identity matrix and generates the CI E01 fixture (2026-12-11)

- **Context:** `bench/perf/strace_reads.py` matched only complete one-line
  `pread64(...) = n` records. With `strace -f` and `--threads 2/4` a blocking
  call is written as `<unfinished ...>` plus `<... pread64 resumed>`, so the
  script under-counted: on `DeletedImage.raw` at 2 threads it reported 0.495×
  where `strace_reads2.py` reads 1.119×, and on the 64 MiB synthetic fixture it
  reported 0.762×/0.101× for raw at 2/4 threads and 0.461×/0.316× for the E01
  container. The A/B oracle compared only the default output files, not the
  report or non-default options, and CI skipped every real-image E01 scenario
  because `DeletedImage.e01` is untracked. The helper named `peak_rss_mib`
  returned KiB.
- **Decision:**
  1. `bench/perf/strace_reads2.py` replaces `strace_reads.py`. It parses the
     complete, `<unfinished ...>` and `<... pread64 resumed>` forms, keeps the
     image descriptor selection (largest `pread64` total) and the
     hash/digest protocol, and adds `--self-test`: synthetic readers with a
     known total at 1, 2 and 4 threads must attribute every byte and call.
     `scripts/perf_gate_o.py` runs that self-test unconditionally and uses the
     new scanner for O-SYNTH, O-SYNTH-E01, O-RAW and O-E01 counters.
  2. `bench/perf/ab_bench.py` gains `--matrix`: the H-59 option set (24 rows,
     threads 2, `--sync none`) runs against the frozen parent and compares
     exit code, file count, tree digest, leftover temporaries and the report
     JSON with timing/path keys stripped. A difference exits 1 unless the row
     is named in `bench/perf/identity-exceptions.toml`; the matrix runs in
     about 40 s. The two recorded rows are `--max-work-per-candidate 1M` and
     `--max-memory 16M`, both consequences of H-47: B carves 267 files with 2
     `WORK_LIMIT` where A carved 229 with 41, and B fits all 254 files in
     16 MiB where A skipped a PNG needing 32.0 MiB. These are improvements
     under non-default limits; default output is unchanged.
  3. `bench/perf/mk_e01.py` generates a deterministic 64 MiB logical E01 with
     32 KiB stored chunks plus its raw twin from committed corpus files and
     the fixed xorshift filler of `tests/read_amplification.rs`. The container
     and raw hashes and the output-tree digest are pinned in
     `thresholds_o.toml`; `perf_gate_o.py` always runs O-SYNTH-E01 (threads 2),
     checks E01/raw identity, and bounds container reads by both a 1.2× ratio
     and the raw twin's read bytes. The independent `e01raw.py` parser
     extracts the same raw twin, so the fixture is not self-certified.
  4. `bench_o.py` renames `peak_rss_mib` to `peak_rss_kib`; the caller still
     divides by 1024. No report field or default output changes.
- **Evidence:** the self-test returns 409,600/819,200/1,638,400 bytes for
  1/2/4 threads × 100 reads × 4,096 bytes, all calls attributed. The old
  scanner reported 0.762× (raw, 2 threads) and 0.101× (4 threads) on the
  synthetic fixture against the new 1.109× at 1/2/4 threads; on its E01
  container the old scanner reported 0.461×/0.316× against 1.095×/1.083×/
  1.056×. The 24-row matrix is 22 identical, 2 recorded exceptions, 0
  unrecorded differences (about 40 s). The generated E01 has container
  sha256 `96070a1d…` (67,126,645 B), raw sha256 `9965032f…` (67,108,864 B),
  40 files, 1,974,295 B and digest `d9836d9d…`; the raw twin produces the
  same tree. `DeletedImage` defaults stay at `6b40d716…`.
- **Non-decisions:** no scoring, carving, report schema (apart from the
  separately decided H-62 field), warning or exit code changes; the real
  image remains an optional job; the old scanner is deleted rather than
  kept as a second code path. The synthetic E01 is 64 MiB, not the 250 MiB
  sketch: it runs on every gate and already spans about 2,000 stored chunks,
  so it exercises the E01 path without adding minutes to CI.

## D-113. H-61 fused discovery and parallel staging are measured rejections; the serial write path stays (2026-12-11)

- **Context:** H-61 lists three throughput proposals and asks each one to
  clear the Part O A/B protocol before adoption: the raw 4-thread wall must
  reach ≥ 1.25× the pre-change binary, the output digest stays
  `6b40d716…`, VmHWM stays ≤ 40 MiB raw / 100 MiB E01, and
  `--max-memory` semantics must not change. Two of the three were built and
  measured; the third (E01 inflate ahead of the scan) was not attempted after
  the write-stage result.
- **Decision:** reject the fused-discovery and parallel-staging proposals and
  adopt no H-61 code change. Keep the three per-type header walks and the
  serial stage/publish loop. Record the measured ceilings so the next attempt
  starts from the phase split rather than from the estimate in the harness.
- **Evidence — fused discovery:** one `memchr3` pass over the union of the
  three first bytes (`FF`, `89`, `%`) replaced the three `memmem` passes. The
  first version measured A 0.139 s / B 0.181 s (0.78×, 10 reps) and a version
  with precomputed headers and a second-byte filter measured A 0.153 s /
  B 0.178 s (0.84×). Both kept 254 files / 10,543,163 B / digest
  `6b40d716…`. A standalone microbenchmark over the same 260 MB image found
  471 headers in 44.3 ms with the three `memmem` passes and 119.2 ms with
  `memchr3`: the first-byte union triples the candidate density (3/256 instead
  of roughly 1/256 per pattern), so the fused scan is 2.7× slower in its hot
  loop. The patch was reverted.
- **Evidence — parallel staging:** the write stage staged 64-file windows on
  the scan pool (write + SHA-256 per worker, ordered publish, `each` kept at
  one file), with the same per-window `--max-output` selection and the H-57
  failure cut. All 11 `tests/write_durability.rs` tests and all 5
  `tests/memory_budget.rs` tests passed, and every A/B run kept 254 files /
  10,543,163 B / `6b40d716…` at 30.4 MiB VmHWM. The A/B protocol nevertheless
  measured A 0.137 s / B 0.148 s = 0.91× (10 reps, 4 threads, `--sync none`),
  and a separate 8-rep phase split measured full 0.1246 → 0.1445 s,
  scan-only (`--max-output 1`) 0.0867 → 0.0876 s, discovery-only
  (`--max-candidates 1`) 0.0564 → 0.0602 s. The serial write stage therefore
  grew from 0.038 s to 0.057 s: parallel creates and pool wakeups cost more
  than the whole 10.5 MB stage, and the publish renames stay serial in every
  design. The patch was reverted.
- **Evidence — scaling and ceiling:** on the pre-change binary the raw twin
  measured 1 → 4 threads full 0.2501 → 0.1433 s (0.573×), `--max-output 1`
  0.1823 → 0.0849 s and discovery-only 0.1494 → 0.0621 s, so the proposed
  4-thread ≤ 0.75× red test is already met. Discovery is about 60 % of the
  1-thread wall and the serial write stage is 0.068 s at one thread / 0.038 s
  at four: clearing 1.25× requires hiding the re-read, verify and write under
  the carve stage, not parallelising it after carving has finished.
- **Non-decisions:** no source, test, threshold, baseline or default-output
  change; the H-59 matrix and digest oracle, D-110…D-112 and the frozen Part O
  files stand. Revisit only with a measured design that overlaps staging with
  carving and still clears the same A/B bar.

## D-114. H-62 names the inflate back-end and pins its corrupt-stream cut; the default digest stays (2026-12-11)

- **Context:** Q20 (D-98) rejected `zlib-rs` because the carved digest changed
  to `c4c32469…`, but left the cause unexplained. H-62 shows exactly four
  files differ, all PNGs with corrupt IDAT streams: offset 26,272,069
  (miniz_oxide 2,656 B / zlib-rs 665 B), 26,352,874 (4,509 / 4,504),
  135,526,115 (16,499 / 16,478) and 136,621,582 (414 / 428). The labels are
  identical; only the end of the truncated candidate moves. `png_inflate_end`
  maps `zlib_prefix_valid_rows`' consumed count back to a file offset, so the
  cut is the decoder's own error position. The harness offers two fixes: make
  the end structural (chunk CRC / IEND / next chunk) or fix the back-end in
  the report and test that intact streams are back-end-independent.
- **Decision:** keep the locked `miniz_oxide 0.9.1` back-end through
  `flate2 1.1.11` and keep the default digest `6b40d716…`. Record the decoder
  in every schema-2 report as `tool_info.inflate_backend =
  "miniz_oxide 0.9.1 (flate2 1.1.11)"`, derived from `Cargo.lock` by
  `build.rs`, and pin the current corrupt-stream cut in a unit test. A
  back-end change must update that pin deliberately and re-derive the four
  PNG sizes. The structural fix is not taken in this run because it would
  change four default outputs and the frozen digest, which needs its own
  Q-decision and a legacy-digest record.
- **Evidence:** the pinned fixture is 256 five-hundred-byte rows compressed
  at level 1 with one bit flipped at compressed byte 452. Reference zlib
  rejects that byte ("invalid distance too far back"); the current
  miniz_oxide consumes 2,189 of the 2,195 bytes and stops at the last complete
  row. The contract test compares `tool_info.inflate_backend` with the versions
  read from `Cargo.lock`, so a lock bump cannot silently keep the old label.
  Intact-stream output is unchanged: every A/B run and the H-62 focused tests
  keep 254 files / 10,543,163 B / `6b40d716…`. This resolves the unexplained
  part of D-98's Q20 result.
- **Non-decisions:** no PNG end, default digest, dependency, feature, warning
  or exit-code change; `zlib-rs` stays rejected. The structural chunk-boundary
  cut remains open for a future digest-version decision.

## D-115. H-63 partial debt cleanup: interrupt module, real value help, documented budget scope (2026-12-11)

- **Context:** H-63 lists seven architectural smells. The 8 k-line `scan.rs`
  split, the 77.9 MiB of `dist/` history, the untracked fuzz corpus and
  lock-file churn each need separate work. The interrupt seam is
  self-contained, the placeholder enum help is user-visible in `scan --help`,
  and the E01/thread-inflate memory exclusions were undocumented next to
  `--max-memory`.
- **Decision:** move `InterruptInner`, `Interrupt`, the handler statics,
  `dispatch_interrupt` and `install_interrupt_handler` verbatim into
  `src/scan/interrupt.rs`; `scan` re-exports `Interrupt` and
  `install_interrupt_handler`, so `cli.rs` and library users see no API
  change. Give every `FileType`, `ScanMode` and `PdfEofMode` variant a real
  `#[value(help)]` string so `scan --help` no longer prints "The `First`
  variant of ..." placeholders. Document that `--max-memory` excludes the E01
  chunk table (40 bytes per chunk), the per-thread inflate buffers (at most
  1 MiB each) and allocator/page-table overhead, and that the 1.100.0 pin is
  the build/test/lint toolchain while every report carries the compiler that
  actually ran in `tool_info.rustc`.
- **Evidence:** the move adds no test and changes no test count (299 before
  and after); the help text was checked from the built binary; the golden
  digest stays `6b40d716…` and `clippy -D warnings`, `fn_len.py` and the gate
  stay green. The interrupt-target unit test still runs, now through the
  child module's dispatcher.
- **Non-decisions:** no `MemoryBudget::charge_fixed` call, no split of the
  budget/write/repair sections, no history rewrite, no fuzz-corpus move and no
  dependency change. Those H-63 directions stay open; the pure move follows
  the one-module-per-commit rule and is the only H-63 change with an identity
  oracle that does not need a product decision.

## D-116. H-53 follow-up: a rebuilt file above the budget is skipped without leaking the carve permit (2026-12-12)

- **Context:** review of the H-53 build (`b4b7bd5`) found that `attempt_repair`
  called `carve_guard.disarm()` on `BudgetWaitError::TooLarge` although
  `MemoryBudget::exchange` returns that error *before* it gives the old permit
  back. D-104 clause 3 chose the right outcome (`CANDIDATE_SKIPPED_BUDGET`,
  exit 3), but the disarm made the carve permit (the whole carve buffer, up to
  `--max-memory`) a permanent charge: every later reservation waited for memory
  nothing would release. The untimed `reserve` sites (discovery hit lists,
  footer lists, the write buffer) never poll `Stop`, so `--time-budget` and
  SIGINT could not end it, and since H-60 a second SIGINT does not exit
  either. A closed-object PDF of 16 MiB - 116 bytes at `--max-memory 16M
  --repair` reproduces it (the rebuilt file is the PDF plus a trailer of
  roughly 120-216 B; 16,777,100 and 16,777,200 byte inputs hang, 16,777,000
  does not). A small PDF placed after the large one is lost or hangs the scan.
  The frozen parent `4bcc09c` hangs on the same family of inputs only when the
  rebuilt file *fits* (`held + want > limit`, the original H-53 defect) and
  carves the file unrepaired when it does not.
- **Decision:** the `TooLarge` arm no longer disarms the guard. `exchange`
  keeps its order and its `TooLarge` result is documented as a precondition
  failure that consumes nothing (`Interrupted` and `Overflow` consume the old
  permit and the caller disarms). The outcome is unchanged from D-104: the
  candidate is skipped with `CANDIDATE_SKIPPED_BUDGET` and the run exits 3; the
  armed guard releases its permit when the caller drops it.
  **Amended by D-120:** the oversized repair is now declined and the file is
  carved unrepaired instead of skipped; the leak fix stands.
- **Evidence:** `tests/repair_budget.rs`
  `repair_that_cannot_fit_the_budget_is_skipped_without_leaking_its_permit`
  (its own binary: the 16 MiB fixture would otherwise move the process RSS that
  `memory_budget.rs` asserts on) puts a 238-byte complete PDF after the large
  one and expects exactly one skip warning plus that PDF carved; with the
  `disarm()` restored it times out after 20 s. The unit tests
  `exchange_too_large_leaves_the_held_permit_untouched` and
  `exchange_interrupted_consumes_the_old_permit` pin the contract. CLI on the
  final build: the 16,777,100 and 16,777,200 byte PDFs (`--threads 1` and `2`)
  exit 3 with one skip warning (`b4b7bd5` is killed after 30 s); the composite
  image exits 3 with the small PDF carved at offset 16,777,200 (`b4b7bd5` hangs
  after 30 s). The H-53 matrix (`big_trunc2.img`, `--threads 2 --repair`,
  16/20/24/28/32M, 2 runs each) exits 0 with 2 repaired files in 10/10 runs.
- **Non-decisions:** the untimed `reserve` sites keep their behaviour (they
  wait only on holders that always finish once nothing leaks); no warning code
  is added. **Open proposal for the maintainer:** an opt-in `--repair` that
  cannot fit the budget drops a file the same scan carves without `--repair`
  (and `4bcc09c` carved it unrepaired with a note). Carving it unrepaired with
  `repair reason: ... exceeds --max-memory` is a one-line alternative (record
  the message in `state.reason` instead of returning `SkippedBudget`), but it
  reverses D-104 clause 3 and needs an explicit decision.
- The repair working set (about 600 MiB for two 7.3 MB JPEGs at any
  `--max-memory`, identical on `7a712a7` and `4bcc09c`) stays outside the budget:
  the scope statement D-115 documented and `--max-validator-memory`.

## D-117. Q23 follow-up: only a world-writable output directory warns (2026-12-12)

> **Superseded by D-121:** the rule below is reverted to D-107 clause 5 and the
> noise is removed at its source (lazare creates its directories `0755`).

- **Context:** D-107 clause 5 warned on any group/world write bit (`0o022`).
  On user-private-group systems (Debian, Ubuntu, Kali, Fedora; `umask 002`) the
  directory the run creates itself is `0775`, so every default scan printed
  `OUTPUT_DIR_INSECURE` and the 24-row identity matrix reported 22 rows as
  `DIFF` (`report keys: warnings`) while the tree digests were identical.
  Under `umask 022` all 22 rows are identical.
- **Decision:** `insecure_output_dir_warning` tests `mode & 0o002` only
  (amends D-107 clause 5). For a directory the run creates, or one the user
  made with the same umask, the group is the invoking user's private group on
  those systems; the temporary names are unpredictable and opened with
  `O_EXCL` either way. The warning stays non-incomplete and the message says
  "world-writable". **Known gap:** a pre-existing setgid team directory
  (`2775`) passed with `-o` no longer warns although its group has other
  members; telling the two cases apart needs the process's group list, which
  this change does not attempt. Restoring `0o022` is a one-line revert and
  `ab_bench.py` could instead run its children under `umask 022`.
- **Evidence:** `d117_tests::only_a_world_writable_output_directory_is_reported`
  (0700-0775 silent; 0707, 0757, 0777, 1777 warn) and
  `tests/write_durability.rs::group_writable_output_directory_does_not_warn`;
  the former `group_writable_...warns_but_runs` test is renamed
  `world_writable_...` and keeps mode 0777. `ab_bench.py --matrix` under the
  default `umask 002`: 22 identical, 2 documented exceptions, exit 0.
- **Non-decisions:** no refusal of a writable directory, no check of who is in
  the group, no change to the warning code or exit code.

## D-118. H-55 follow-up: `--max-memory` limits the E01 chunk table, the absolute cap only guards an unbudgeted caller (2026-12-12)

- **Context:** D-106 kept `MAX_EWF_CHUNKS = 2^26` "even when the byte budget is
  unlimited" and the source comment promised that a larger image "needs an
  explicit larger `--max-container-sections`/`--max-memory`". Neither flag
  moved the constant: a generated 70,000,000-chunk E01 (a 2.1 TiB acquisition
  at 32 KiB chunks) failed with `E01 declares 70000000 chunks (limit
  67108864)` at `--max-memory 1G` *and* at `8G`, so no E01 above 2 TiB (a 4 TB
  disk is 131 M chunks) could be opened at any setting. The table entries must
  exist in the segment (the range check precedes the reservation), so the
  chunk count is bounded by the file size anyway.
- **Decision:** `check_chunk_budget` applies the absolute cap only when
  `ContainerLimits::max_bytes == 0` (the library default, no budget). With a
  budget, the 48 B-per-chunk estimate against `--max-memory` is the limit and
  its message names both the need and the limit, so a 4 TB image opens with
  `--max-memory 8G` and the default 1 GiB budget still caps it near 22 M
  chunks (about 700 GiB at 32 KiB).
- **Evidence:** unit tests
  `d118_without_a_byte_budget_the_absolute_chunk_cap_applies` and
  `d118_a_byte_budget_not_the_absolute_cap_limits_a_large_acquisition`; the
  70 M-chunk fixture now fails at 1G with `E01 chunk table needs 3.13 GiB (>
  --max-memory 1.00 GiB)` and proceeds past the cap at 8G (it reached 1.2 GiB
  before a 3 s `--time-budget` stopped the open; the 3.4 GiB table was not
  completed on the 5.8 GiB test machine). The 4M-chunk fixture still fails
  at 16M in 6 ms.
- **Non-decisions:** the table is still not charged to the carve budget as a
  pool, and checksums are still unverified.

## D-119. H-47 follow-up: a cut object header is judged at the window end (2026-12-12)

- **Context:** `looks_like_partial_revision` (D-110) looked at the *first* 64
  bytes of the tail after the chosen `%%EOF`. A tail whose byte 63 is `%`, a
  digit run, `x`, `s` or `t` after a newline answered `More` for every window
  size, because the examined bytes never change when the window grows: the
  window doubled to the hard limit. A complete 4 KiB PDF followed by `\n` + 62
  x `A` + `\n%` + 40 MiB of `B` was read 2.002x (83,966,444 B of 41,947,219)
  on `b4b7bd5` versus 1.003x on `4bcc09c` and on the same tail ending in `Z`.
  The same blindness missed a header cut after a long whitespace run
  (`%%EOF` + 200 newlines + `8 0 o` was accepted, and a longer window then chose
  another revision: the H-47 failure itself).
- **Decision:** the guard reads the last 64 bytes of the tail, requires the
  tail to reach the window end (`search_end == data.len()`), and treats a
  last line longer than 32 bytes as data (`startxref` is 9 bytes, a full
  object header 21).
- **Evidence:** unit tests
  `marker_lookalike_far_from_the_window_end_does_not_keep_asking_for_more`,
  `cut_object_header_after_long_whitespace_requests_more` and
  `a_long_digit_run_is_not_a_cut_object_header` fail on `b4b7bd5` and pass;
  `regress_h47` (including the 10,000-mutation differential with `--ignored`)
  passes; `strace_reads2.py` on the crafted image reads 42,084,760 B (1.003x)
  and the default digest is unchanged.
- **Non-decisions:** `looks_like_more_revision` still reads the start of the
  tail (an incremental update begins right after `%%EOF`); no label, score or
  note changed.

## D-120. H-53 follow-up: an oversized repair is declined, the file is still carved (2026-12-12)

- **Context:** D-104 clause 3 made a rebuilt file larger than `--max-memory` an
  explicit `CANDIDATE_SKIPPED_BUDGET` skip (exit 3) rather than a per-file
  note. D-116 fixed the permit leak behind that skip but left its cost: the
  skip drops a candidate that the same scan carves without `--repair` (its
  carve buffer fits; only the rebuilt file, original plus a trailer of a few
  hundred bytes, does not). An opt-in enhancement therefore reduced recall.
  Every other repair failure in `attempt_repair` (`cannot reserve repair
  validation memory`, an accounting overflow, a rejected plan or a validator
  rejection) already degrades to the unrepaired carve with `repair attempted,
  not validated` and a `repair reason:` note, and `4bcc09c` handled this case
  the same way. D-104's objection to H-48's `try_reserve` stop-gap was a drop
  that depended on scheduling; `want > --max-memory` is deterministic. The
  maintainer asked for the best-practice option on 2026-12-12 (the question
  left open by D-116).
- **Decision:** (amends D-104 clause 3 and D-116) the `BudgetWaitError::TooLarge`
  arm of `attempt_repair` stores `state.reason = error.to_string()` and falls
  through. The repair is declined, the carve guard stays armed (nothing was
  exchanged) and is released by its owner, and the file is carved unrepaired
  exactly as without `--repair`, with the notes `repair attempted, not
  validated` and `repair reason: validating a repaired file requires N which
  exceeds --max-memory M`. `CANDIDATE_SKIPPED_BUDGET` keeps its other sources
  (initial carve reserve, carve growth, B-06 head and stitch reservations).
- **Evidence:** `tests/repair_budget.rs`
  `repair_that_cannot_fit_the_budget_keeps_the_file_and_does_not_hang`: a
  16 MiB - 16 B closed-object PDF without a trailer followed by a 238-byte
  complete PDF, `--max-memory 16M --repair --threads 1`; it expects two files,
  the large one `repaired: false` with both notes, no skip warning, and fails
  (20 s timeout, "leaked budget permit") when a `carve_guard.disarm()` is put
  back in the arm. CLI on the release build, `--threads 1` and `2`: PDFs of
  16,777,100 and 16,777,200 B exit 0 with one file and the note above
  (`b4b7bd5` is killed after 30 s, `7a41707` exits 3 with one skip warning);
  the composite image exits 0 with both files (`b4b7bd5` hangs).
- **Non-decisions:** no warning code, exit code, flag, default or report field
  is added or changed. The signal stays per file (`repaired`, `repair_validated`,
  `notes`), like every other repair failure; a report-level warning would
  need a new `CarveData` field and aggregation and is left to the maintainer
  if operators need it. A run that used to exit 3 only because of this skip
  now exits 0.

## D-121. H-58 follow-up 2: create output directories 0755 and restore the group/world rule (2026-12-12)

- **Context:** D-117 silenced `OUTPUT_DIR_INSECURE` on default runs under the
  user-private-group `umask 002` by narrowing the rule to the world-write
  bit. The noise came from the other side of the check:
  `prepare_output_dir` (and `ensure_output_parent` for per-volume
  sub-directories) called `create_dir_all`, which asks for `0o777`, so
  `umask 002` produced `0775`, a directory lazare created itself that failed
  lazare's own check (22 of 24 identity-matrix rows differed on `warnings`).
  Narrowing the rule hid that and opened D-117's known gap: a pre-existing
  setgid team directory (`2775`) passed with `-o` no longer warned although
  its group has other members. The maintainer asked for the best-practice
  option on 2026-12-12.
- **Decision:** (amends D-117, restores D-107 clause 5) `util::create_output_dir_all`
  creates the directory and every missing parent with
  `DirBuilder::recursive(true).mode(0o755)` on Unix (`create_dir_all`
  elsewhere); `prepare_output_dir` and `ensure_output_parent` use it. A
  umask can only remove bits, so `umask 002` gives `0755` and `umask 077`
  gives `0700`. `insecure_output_dir_warning` tests `mode & 0o022` again and
  its message is the one of D-107. An existing directory keeps its mode. The
  warning stays non-incomplete and the run continues.
- **Evidence:** `d121_tests` (0700, 0750, 0755 and 0555 are silent; 0770, 0775,
  0707, 0757, 0777, 1777 and 2775 warn; a nested directory created for the
  run is never wider than `0755`; an existing `0775` directory keeps its
  mode). CLI tests `created_output_directory::*` run the binary through
  `sh -c 'umask 002 && exec ...'` into a missing nested path: the directory
  and its created parent are `0755`, there is no `OUTPUT_DIR_INSECURE` and the
  outputs are written; under `umask 077` the directory is `0700`. With
  `create_dir_all` put back the `umask 002` test fails (`left: 509, right:
  493`) and so does the unit test. `group_writable_output_directory_warns`
  (a chosen `0775` directory warns, not incomplete) replaces D-117's
  `..._does_not_warn`.
- **Non-decisions:** a directory the user made with `mkdir` under `umask 002`
  (`0775`) still warns on each run; that is a true statement about a directory
  the caller chose, and `chmod 755` silences it. A team that relied on
  lazare creating group-writable output directories must pre-create them.
  Output files keep mode `0644`; the manifest, report and CSV parents are
  created as before.

## D-122. H-60 follow-up (L5): the third SIGINT exits at once (2026-12-12)

- **Context:** D-109 removed the exit from the second SIGINT so that a double
  Ctrl-C still finishes the report and the cleanup (the frozen A probe left 171
  temporary files and no report). It also removed every SIGINT way to end a
  run that is blocked where no stop check can run: a blocking read of a hung
  mount or pipe, a stalled `syncfs`. Reproduction on `b4b7bd5` (equivalent to
  the red probe of the test below): `lazare scan -` with a stdin pipe nobody
  writes to; after three SIGINTs the process is still alive 15 s later and
  printed nothing. Only SIGTERM or SIGQUIT (not caught) and SIGKILL
  still end it, and an operator at a terminal pressing Ctrl-C does not think
  of them. The maintainer asked for the best-practice option on 2026-12-12.
- **Decision:** (amends the D-109 non-decisions) the third SIGINT of a scan
  calls `process::exit(130)` from the handler registered with `ctrlc`
  (`on_sigint`), after the second printed a notice naming the escape. The
  first SIGINT stays silent. `Interrupt::request` returns its saturating
  signal count and `dispatch_interrupt` forwards it; neither exits, so the
  library API and the unit tests that dispatch repeatedly are unaffected, and
  the `u8` counter no longer wraps. The escape gives up what D-109
  guarantees: no report, and `*.tmp*` files may remain (no temporary registry
  was added; the next run's `--force` handles them). A handler thread never
  panics on a closed stderr.
- **Evidence:** `scan::interrupt::tests` (count, saturation, only the third
  signal asks for the escape, notices) and `tests/sigint_escape.rs`: the binary
  reads its image from a stdin pipe that stays open and silent, two SIGINTs
  leave it running for 800 ms, the third ends it with exit 130 and both
  notices on stderr. With the `exit` removed the test fails after 16 s ("the
  third SIGINT did not end the run").
- **Non-decisions:** one SIGINT still exits 4 and two exit 130 after the
  report; exit codes, report fields and output bytes are unchanged for every
  run that is not interrupted three times. No handler-time filesystem work.
  Windows behaviour is the `ctrlc` event handler calling the same function
  (source-level claim only).

## D-123. H-60 follow-up: the exit status reads the SIGINT latch after the report is written (2026-12-12)

- **Context:** D-109 made a second SIGINT return 130 after the report, but
  `scan()` sampled `forced()` once, right after the scan, to skip the optional
  passes, and handed that `bool` to `finish_scan_report`. A second signal that
  landed afterwards (during `--free-stream`, `--metadata`, the summary or the
  report write) was missed. The review measured exit 4, 130 and 4 for the same
  two signals sent 0.25 s apart at three start delays, and with `strace`
  holding the report's rename two SIGINTs gave exit 0 in 3 of 3 runs.
- **Decision:** `finish_scan_report` takes the `&Interrupt` and the pure
  `scan_exit_code(interrupted, incomplete, interrupt)` reads `forced()` after
  `write_reports`: 130 if forced, else 4 if interrupted, else 3 if incomplete,
  else 0 (the documented precedence). The early sample stays only as the gate
  of the optional passes. The status therefore reflects every signal received
  before the decision; a signal after it is too late by definition.
- **Evidence:** unit tests `cli::exit_code_tests` (the precedence table and a
  second signal after the sample) and `tests/write_durability.rs`
  `double_sigint::second_sigint_while_the_report_is_written_exits_130`:
  `strace` holds the report's rename for 3 s, two SIGINTs go to lazare only,
  the status must be 130. With the latch read replaced by the old early value
  the test fails (`left: Some(0), right: Some(130)`); a hand run of the same
  probe gave 0, 0, 0 on `0f6865a` and 130, 130, 130 after the change.
- **Non-decisions:** no report field, warning, output byte or flag changes. The
  report may say `interrupted: false` while the exit is 130 when both signals
  arrive after the scan: the report describes the scan, the exit describes the
  process (this was already possible when two signals arrived before a scan
  noticed the first).

## D-124. H-22 follow-up (L7): remove the five too_many_arguments allows and guard the policy (2026-12-12)

- **Context:** H-22's closure (D-58, "all 13 `#[allow(clippy::too_many_arguments)]`
  attributes were removed by local stage/parameter structs") set the policy to
  zero such allows. H-44 (`fe2f765`) re-introduced four (`validation_detail_for`
  in `scan.rs`, `object_bytes`, `check_page_tree` and `check_root` in
  `pdf_validate.rs`) and H-56 (`df777bc`) a fifth (`flush_output_batch`), none
  with a justification. The gate stayed green because an item-level `allow`
  overrides the `-D clippy::too_many_arguments` flag of `scripts/gate.sh`, so
  the lint itself can never catch the erosion. The review (L7) had counted
  four of them; a truncated search hid the three in `pdf_validate.rs`.
- **Decision:** the five functions take parameter structs, the repository's
  existing H-22 pattern. `scan.rs`: `DetailInputs` (the read-only inputs of
  `validation_detail_for`; `repair` and `work` stay explicit because the step
  mutates them) and the existing `WriteCtx` for `flush_output_batch`, which now
  derives the durability policy, the pool and the output directory from it
  (6 arguments). `pdf_validate.rs`: `XrefView { data, entries, lookup, limits }`
  shared by `object_body_bytes`, `object_bytes`, `check_root` and
  `check_page_tree` (4 or 5 arguments each). `scripts/gate.sh` gains a step
  that fails when `allow(clippy::too_many_arguments` appears under `src`,
  `tests`, `examples` or `fuzz/fuzz_targets`.
- **Evidence:** a pure refactor: no validation order, label, note, budget
  accounting or output byte changes. `clippy --all-targets --all-features -D
  warnings` and the `--lib` H-22 lint are clean, the guard reports nothing on
  the repository and detects a synthetic allow, the full suite passes, and the
  default digest on the raw twin and `DeletedImage.e01` is the same
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
  (254 files, 10,543,163 B).
- **Non-decisions:** no `allow` with a justification string was adopted: the
  policy is zero, and the structs are cheaper than the explanations. The
  lint's threshold (more than 7 arguments) is unchanged.

## D-125. H-55 follow-up (L8): a stop while the image opens exits with the stop's status (2026-12-12)

- **Context:** H-55 made the E01 open cooperative: `ContainerLimits.stop` (the
  SIGINT latch or the `--time-budget` deadline, which starts before the open) is
  polled while the section and table walks run. When it fired, the reader
  returned `bail!("opening the EWF image was interrupted")`, which `main` printed
  as `error: ...` with exit 1. Exit 1 is the runtime-error status, while the
  first SIGINT is documented as 4 and an expired budget as 3, so an interrupt
  during a long open looked like a corrupt image to a script. The review (L8)
  measured exit 1 for both.
- **Decision:** a typed error `image::OpenStopped` replaces the three `bail!`
  sites in `e01.rs`; `cli::scan` downcasts the open error and answers with the
  stop's own status through the pure `open_stopped_outcome`, using the D-123
  precedence: 130 after a second SIGINT, else 4 after one, else 3 (the budget
  expired). One stderr line says that nothing was scanned and no report was
  written, naming `--time-budget` when that is the cause. **No report is
  written:** there is no scan input, volume list or coverage map to describe,
  and an invented empty report ("0 files, complete") would be read by tooling as
  a clean result of a scan that never happened. The README exit-code section
  documents this.
- **Rejected:** a partial report with `interrupted: true` and zero coverage (it
  needs an invented source description and weakens the rule that every report
  describes a real scan); keeping exit 1 with a better message (scripts that
  tell 3 and 4 from failures would still be wrong).
- **Evidence:** `tests/e01_hostile.rs` runs the CLI under `strace` holding the
  image's first `openat` (`-P` keeps the hold off every other file), so the stop
  is pending when the parser first polls, whatever the machine speed or build
  profile: SIGINT gives exit 4 and `--time-budget 1` gives exit 3, both without
  a report and with the new message. With the downcast arm disabled both fail
  with exit 1 and `error: opening the image was interrupted`, the old behavior.
  `h55_stopped_open_is_a_typed_error` pins the typed error (and that a malformed
  image is not mistaken for a stop) and
  `cli::exit_code_tests::a_stop_while_opening_exits_with_the_status_of_the_stop`
  the 130/4/3 mapping. The tests skip, with a message, without `strace`.
- **Known limit:** only the E01 reader polls the stop while opening. VHD, VMDK,
  split raw and a stdin spool run to the end of the open once started (the
  third-SIGINT escape of D-122 still ends them). Teaching them to poll would be
  a separate change with its own cost model.

## D-126. Terminal UI redesign: one presentation layer, no engine change (2026-12-12)

> **Amended by D-134:** item 11 (ASCII only) no longer holds for the banner: a
> terminal that is known to draw them gets a banner of block and box-drawing
> characters, chosen from the environment without an unsafe call, and every
> other terminal keeps the ASCII banner and logo described here. On a terminal
> that shows a banner the configuration block no longer repeats `Version` and
> `Started` (item 4), and the colours listed in `docs/UI.md` changed to gray and
> green; a pipe and the log file are unchanged. The text below records the
> decision as it was taken.

- **Context:** the console output was `println!`/`eprintln!` calls spread over
  `cli.rs`, `scan.rs`, `fs` and `signatures`, two progress-printer threads that
  wrote `\r` frames over each other's text, and a first-20 cap on the `[+]`
  lines. A request asked for the look of sqlmap, nmap and ffuf: banner,
  aligned run configuration, timestamped log lines, one in-place status line,
  a `[+]` line per finding, a results table and a footer, with the engine,
  the report files and the exit status untouched.
- **Decision:** everything the terminal shows lives in `src/ui/` (see
  `docs/UI.md`). One renderer thread owns both streams; callers send events
  and the scan only increments atomics, which the renderer samples about ten
  times a second. `lib.rs` and `main.rs` deny `clippy::print_stdout` and
  `print_stderr`, and `scripts/gate.sh` fails on a direct `io::stdout()` or
  `io::stderr()` outside `src/ui/`. Choices that changed visible behaviour,
  each listed so none is silent:
  1. **Streams.** The human display (banner, log, status, tables, footer) is
     stderr; stdout is command output and `--json`. The scan summary and the
     "JSON report:" / "CSV report:" lines moved from stdout to stderr; a grep of
     tests, scripts, bench and docs found nothing reading them from stdout.
  2. **`-q` keeps warnings.** `-q` is findings, warnings and errors, because
     exit status 3 and `scripts/review_repro.py` (`warning[CODE]`) depend on the
     warning lines; every other line is hidden. `-v` still lists rejected
     candidates (now `[-]` lines) and `-vv`/`--debug` add signature matches.
  3. **Findings.** One `[+] ` line at column 0 per published file at every
     verbosity, emitted where the file is renamed into place, plus a catch-up
     for free-stream and metadata rows at the end, so the lines equal the
     report. The old cap (`idx < 20`, from the benchmark-protocol commit
     `21c8eb2`, no recorded reason) is gone; `tests/cli_contract.rs` still
     counts exactly three `[+] ` lines with `--verbose`. The format changed
     from `[+] PNG  offset=4096 size=2678 score=100 structural (content not
     checked) name` to `[+] PNG   0x00001000 (4096)  2.62 KiB  structural  name`
     (type, offset in hex and decimal, human size, validity class, name); the
     score is no longer on the line and stays in the reports and `--json`.
     Nothing in the repository parsed the old fields.
  4. **Header, clock and footer.** The one-line header (`Lazare 0.0.4 | image
     ... | types ... | mode ...`) is replaced by the banner (terminal only) and
     the configuration block, whose first row `Version` keeps the version in
     plain output. Log lines carry the UTC time (`[HH:MM:SS]`; the
     `Started` row and the footer say UTC). The summary is a block: the old
     `Scanned` and `Throughput:` lines are one `Scanned` row with the rate; a
     new first `Status` row reads `finished`, `incomplete: evidence may be
     missing (see the warnings)` (any warning that sets exit status 3) or
     `interrupted (Ctrl+C): the report is partial`; the `Filtered` row lists
     only the filters that removed something (the old line printed all seven
     counters, zeros included, and still appears only when one is non-zero);
     the results table headers read `STRUCT` and `SIZE` (were `STRUCTURAL` and
     `BYTES`) and end with a total row; the footer ends with `[*] ending @
     HH:MM:SS UTC /date/`.
  5. **Errors.** A fatal error is `[HH:MM:SS] [ERROR] <message>` plus a
     `hint:` line from a small table (`src/ui/hint.rs`); the text of the message
     is unchanged, only the `error: ` prefix is gone (nothing matched it).
     Backtraces and cause chains need `--debug`.
  6. **Progress.** `Progress` gains two display-only counters, `hits` and
     `live` (bytes of finished chunk reads, one relaxed add per chunk). `done`
     and its crediting rules are untouched, so `bytes_scanned` is the same;
     `live` exists because `done` is credited once per 64-task batch and a
     250 MiB image showed 0 % until the end. The two printer threads and their
     `stop` flag are removed.
  7. **Signals.** The first SIGINT still prints nothing (the existing test pins
     it) and now only marks the status line `(stopping)`. The second and third
     notices (asserted by `tests/sigint_escape.rs`) are written directly from
     the signal thread through `ui::urgent`, so the exit-130 path never waits
     for the renderer. Exit statuses are unchanged.
  8. **Closed pipes.** A write error on a stream stops output on that stream
     only (silently for `BrokenPipe`); the scan finishes and the exit status is
     the scan's.
  9. **Flags (all additive).** `--no-banner`, `--json` (NDJSON built from the
     final `files[]`), `--log-file` (append, plain text), `-vv`/`--debug`,
     `--color`, `--no-color` (the last three global). `-v` became a counting
     flag; `--quiet` and `--verbose` conflict. `--help` is grouped; `-h`/`-V`
     are declared by hand so they sit under "Misc" (`mut_arg("help")` panics in
     clap 4.6 because the flag is created lazily), `Cli::command().debug_assert()`
     is a unit test, and `bench/render_docs.py` accepts `-v, --verbose...`.
  10. **Table.** Five validity columns, not "validated/corrupted": collapsing
      them would call structural output validated, which the project rule and
      `tests/validity_model.rs` forbid. The legend keeps "content not checked".
  11. **ASCII only.** No box-drawing or braille variant: telling a UTF-8 console
      from a legacy one on Windows needs an unsafe Win32 call (or one more
      dependency), and ASCII is identical everywhere.
- **Dependencies:** `anstream` and `anstyle` become direct (already in the tree
  through clap, no new package); `terminal_size` 0.4.4 is the one new package,
  the safe way to read the console width on Linux and Windows without `unsafe`
  in this crate. Runtime packages 56 to 57, workspace 97 to 98. The separate
  `fuzz/Cargo.lock` builds `lazare` by path, so it was regenerated too: +13
  lines (the three direct dependencies and `terminal_size`), no other version
  moved, `cargo metadata --locked` passes and `cargo check --locked --bins` of
  the fuzz targets is clean (`cargo fuzz` itself is not installed here).
- **Rejected:** `indicatif` (its own draw thread and a hot `inc` call per
  update, plus its dependency tree, for one line of text); `comfy-table` (a
  hundred-line ASCII table is enough and keeps the legend and widths under our
  tests); `crossterm`/`ratatui` (a full-screen model, hide-cursor and raw-mode
  state to restore on every exit path); keeping the first-20 cap; printing the
  summary on stdout.
- **Evidence:** `scripts/gate.sh` is green on the working tree: 401 passed,
  0 failed, 2 ignored (326 to 403 registered tests), no existing test edited.
  New: `tests/ui_output.rs` (22) and 55 unit tests under `ui::` and
  `cli::display_flag_tests`, including pseudo-terminal runs at 60 and 80
  columns, a status line replayed through a carriage-return model,
  `NO_COLOR`/`TERM=dumb`/`-q` on a terminal, a closed stdout and a SIGINT
  mid-scan. `bench/perf/ab_bench.py --matrix` against a binary built from
  `4a3b6c3` reports 24 of 24 rows identical (default digest `6b40d716...`,
  254 files). A second A/B of 19 option sets over a FAT32, an NTFS and the E01
  image is identical in exit status, tree digest, file count, leftover
  temporaries and stripped report (the `--free-stream` warning embeds the random
  temporary output path, which the comparison masks), with one `[+]` line per
  report file and nothing on the new binary's stdout. `--time-budget 1` exits 3
  and one SIGINT exits 4 on both binaries, with the same warning codes
  (`TIME_LIMIT`, `INTERRUPTED`). Interleaved timing, same machine: 9 runs on
  the E01 image 0.436 s (baseline) versus 0.426 s (new) median, 15 runs on a
  64 MiB random image 0.031 s versus 0.031 s, same report and digest. The
  gate's non-strict `rand64m` row printed `1.210x` against its frozen 30 ms
  baseline, the tiny-median effect D-95 already records (the A/B above shows no
  difference). Clippy `-D warnings` is clean for the host,
  `x86_64-pc-windows-gnu` and `x86_64-apple-darwin`; `cargo check` passes for
  `x86_64-unknown-linux-musl` and `cargo +1.85 check --locked` (MSRV) passes.
  The A10 advisory cast count is unchanged at 225: the float-to-integer
  conversions in `ui::status` go through `Duration` and integer arithmetic
  instead of `as`. Skipped in the gate because the tools are not installed:
  actionlint, cargo-deny, cargo-audit, coverage and the fuzz smoke; `check_dist`
  skips because the committed `dist/` predates this work (as before).
- **Known limits:** the Windows console path (VT enable, wincon fallback) was
  compiled and linted but not run; a real terminal resize while a scan runs
  was not exercised; the log lines are not wrapped (a long warning wraps in the
  terminal, and stays one line in the log file); `-vv` signature-match lines are
  printed after the scan sorts its candidates, not as the parallel loop finds
  them.

## D-127. H-47 follow-up: a footer after bytes that are no revision is not part of the document (2026-12-12)

- **Context:** the proptest `sampled_final_prefix_verdicts_are_stable` in
  `tests/regress_h47.rs` failed in two CI runs (Linux on `a1b8725`, macOS on
  `576e53c`) and passed when rerun; 40 local runs (80,000 cases) never failed,
  because a case needs one particular shape. Replayed from its seed
  (`kind_index = 2, seed = 3753486133321194020, fraction = 917, second = 0`)
  it fails every time. The input is a PDF whose first revision ends at byte
  6,450, then 227 bytes of stray page text, then an incremental update with its
  own `%%EOF` at 7,037. Every prefix from 6,455 to 6,920 bytes got a final
  verdict (end 6,450, score 100, "selected revision 1"); the whole input got
  another (end 7,038, score 75, "2 %%EOF candidate(s), selected revision 2").
  `smart` took the last plausible footer anywhere in the window, while the
  guard that lets the window stop growing looks only at the 64 bytes after the
  chosen footer. With 64 or more unrelated bytes in between, the verdict
  depends on how far the window reached, and so does the carved file: on
  `576e53c` the same bytes were carved 258 bytes longer (stray text and update
  included) when the first revision ended at the window end or one byte before
  it, as the first revision alone (65,534 to 65,336 bytes) when it ended 2 to
  200 bytes before it, and 258 bytes longer again at 300 bytes or more. A
  search of 3,000,000 generated PDFs on `576e53c` (67,072,748 prefixes: every
  footer end plus 0..4,096 bytes, and every 191 bytes) found 159 that break the
  property, and they are three members of one family:
  1. 102 of them are the shape above (a later footer after 64 or more bytes
     that are no revision);
  2. 57 have the marker inside the 64 bytes after the footer and a window that
     ends before it is seen. Either the cut falls in front of the marker (for
     example `\n8` + backtick + `0 obj`: the marker is at byte 5 and the prefix
     ends at byte 3) and the guard called the footer final, or the first
     revision has no objects and `PDF has no object headers` was returned
     before the guard looked, so a window that ended right after it rejected a
     file whose update came next;
  3. the generator does not produce this one, reading the guard shows it: the
     64 bytes were counted from the footer, whitespace included, so a window
     ending inside an update that follows more than 64 blank lines kept the
     first revision only (65,216 of 65,674 bytes with the footer 320 bytes
     before the window end).
- **Decision:** in `smart` mode (`src/signatures/pdf.rs`) a `%%EOF` belongs to
  the document only while the footer before it is followed, after any amount of
  ASCII whitespace, by a revision marker (`xref`, `startxref`, `trailer`,
  ` obj`, or another `%%EOF`) within the next 64 bytes. This is the test the
  guard already used (`looks_like_more_revision`), now also skipping leading
  whitespace and counting a following `%%EOF`, and it is used for both the
  choice and the guard, so they cannot disagree. The footers that follow one
  another form a chain (`attached_footer_count`); `smart` takes the last
  plausible footer of the chain, and the note counts the chain's footers
  (`1 %%EOF candidate(s)` where it used to say 2). The guard asks about the last
  footer of the chain, not the chosen one: only a longer chain can change the
  choice, and when the chosen footer is an earlier, plausible one (the later
  footers are not plausible) its own tail holds the attached update by
  construction, so a guard keyed to it would answer "more" at every window size
  up to the extent or `--max-size`. A window that shows fewer than 64 bytes
  after the footer's whitespace is not final until the image or the extent ends,
  and the object-less rejection comes after the guard. This changes a value, not
  only when it is emitted, for one input shape: a later footer that follows 64
  or more bytes that are no revision is not reached, in a short window or a long
  one. That is what `docs/guide.md` A-01 and Appendix B say ("conclude only when
  what follows is not PDF continuation (zeros, other signature, garbage)").
  `first` and `last` keep their literal meaning. B-06 (`--fragment-recovery`
  only): `smart` used to carve the head of an interleaved PDF through another
  file's footer and the slack after it to the head's own footer, and the two
  footers inside that carve were what made `classify_fragment_heads` look for
  the real tail (H-29, `contiguous_range_has_multiple_footers`). The carve now
  ends at the first footer, so `footer_follows_carve` flags a PDF carve when
  another `%%EOF` follows it before the next `%PDF-` header, within 64 KiB (the
  initial window, the distance `smart` could see) and the candidate's extent.
  The first version of this change did not have it and failed
  `s12_interleaved_fragments_are_recovered_exactly` in the gate; the test is
  unchanged and passes.
- **Evidence:** of 3,000,000 generated PDFs, 159 break the property on `576e53c`
  (67,072,748 sampled prefixes); the same prefixes give 0 violations on the fix.
  Every prefix of 300,000 other generated PDFs (1,133,458,764 prefixes) gives 0,
  and JPEG and PNG, whose code is untouched, give 0 for 100,000 inputs each
  (391,910,762 prefixes each). The CI seed runs as the saved `cc` line and, with
  three more failing inputs, as
  `d127_every_prefix_of_the_known_violating_pdf_inputs_is_stable` (every
  prefix); both fail on `576e53c`. Seven unit tests in `signatures::pdf` (six
  fail on `576e53c`; the seventh pins that a footer repeated straight away is
  still the end; one of the six, the later-revision probe below, also fails with
  a guard keyed to the chosen footer), `tests/pdf_window_independence.rs` (the
  scanner, one first revision at 17 distances before the 64 KiB window end; two
  of its three tests fail on `576e53c`, the third, an update right after the
  footer, pins that real updates are still carved),
  `tests/pdf_interleaved_footers.rs` (B-06 on `A0 B0 A1 B1`: the test for a head
  that runs into another file's footer fails with the analyzer change alone, the
  test for the carve that ends at the first footer fails on `576e53c`) and three
  unit tests for `footer_follows_carve` (reach, next header, extent). The value
  change, measured: the corpus oracle and the 10,000-mutation differential
  against the 7a712a7 parsers
  (`corpus_and_10000_mutations_match_the_pre_h47_oracle`, run with `--ignored`)
  pass with their hashes unchanged; of 1,000,000 generated PDFs analysed at the
  limit, 27 changed, all from revision 2 or 3 to revision 1 (none to or from a
  rejection). B-06, three interleaved layouts (the files differ in the first
  fragment, in the second, in both): with `--fragment-recovery` the exact
  recoveries are the same on `576e53c` and on the fix (A and B for the first and
  the third; A only for the second, where the head's carve and the real file
  validate alike); without it the carve at B's head is one 4,342-byte document
  where `576e53c` wrote 8,438 bytes holding two. B-06 cost (the look runs with
  `--fragment-recovery` only; the reads of a default scan are given below):
  `footer_follows_carve` reads up to 64 KiB past each PDF carve. On a 64 MiB
  FAT32 volume holding 326 deleted corpus PDFs back to back, bytes read go from
  539,509,637 to 558,580,613 (+3.5%, all of it from this look; a binary with
  only the `smart` change reads the old amount) and interleaved wall time (15
  runs) from 2.738 s to 2.786 s (+1.8%); on `mixed_fat32.img` 139,107,701 to
  139,312,415 bytes (+0.15%) and 0.287 s to 0.284 s, on `all-deleted_fat32.img`
  182,083,246 to 182,563,612 (+0.26%) and 0.362 s to 0.358 s. On the dense
  volume the exit code goes from 0 to 3: 35 of its PDFs are the corpus's
  incremental PDF (two footers joined by an update), which
  `contiguous_range_has_multiple_footers` flags before and after this change,
  and B-06 spent 977 of its 1,024 default work units on the previous dist. Two
  of those heads, intact adjacent copies of the same 6,812-byte file, used to be
  replaced by a join that is no copy of the file (10,547 and 8,212 bytes,
  labelled `verified`: the copy, its zero fill and the tail of another copy);
  they now carve exactly the 6,812 bytes (`structural`), B-06 accepts no join
  for them, and the run's work passes 1,024 (`FRAGMENT_CANDIDATE_LIMIT`;
  `--max-frag-candidates 1500` completes with exit code 0). A binary with only
  the `smart` change shows this; one with only the B-06 look does not. Reads of
  the guard (`strace_reads2.py`, a 6 MiB image: a first revision with a valid
  xref and no `/Root`, a later footer that is not plausible, 6 MiB of `B`): with
  the guard keyed to the chosen footer this input read 12,651,820 bytes (2.011x)
  where the previous dist read 6,425,431; with no blank line before the later
  footer the previous dist already read 12,651,420, because the same hole was
  there. The fix reads 6,425,231 and 6,425,431 (1.021x). Through the binary,
  against the previous dist (`11092be`): 120 of 120 `ab_bench.py --matrix` rows
  identical on the four benchmark images and on a 64 MiB image of 325 corpus
  PDFs; tree digest `6b40d716...` (254 files, 10,543,163 bytes) unchanged for
  `DeletedImage.e01` and its raw twin; on an image of 48 PDFs in the shapes
  above the old binary carves 9 with a size other than the new rule gives, the
  new one none. Timing, interleaved, 15 runs each: the 64 MiB PDF image 0.288 s
  versus 0.284 s (same digest), `--types pdf` 0.241 s versus 0.245 s,
  `DeletedImage.e01` 0.427 s versus 0.425 s. Bytes read from the image in a
  default scan (`strace_reads2.py`, one thread): the same for the previous dist
  and the fix on `mixed_fat32.img` (72,986,421), `all-deleted_fat32.img`
  (100,324,819), the 326-PDF FAT32 volume above (336,366,648) and the 64 MiB
  image of 325 PDFs (230,073,618, `--mode raw --no-fs --types pdf`); 11,409,659
  versus 11,933,057 (+4.6%) on the 48-PDF image, whose first revisions end 0 to
  4,096 bytes before the 64 KiB window end, where the window grows once more
  because the verdict now needs the 64 bytes after the footer.
- **Non-decisions:** the fix does not read ahead to the next footer, which would
  be unbounded (H-07) and is the only way a value could be preserved; the B-06
  look past a carve is bounded the same way and is not a search for the next
  footer. It is a signal, not a proof, and it also fires where the
  multiple-footer test did not: after a plausible first revision whose attached
  update is not plausible, and for a PDF followed within 64 KiB and before any
  `%PDF-` by other data that holds `%%EOF` (a PostScript file ends with it).
  Such a head costs B-06 one more probe and its carve is kept when no join
  validates. The look reads its 64 KiB whole instead of stopping at the first
  header or footer in cluster-sized steps; the measured cost is above.
  `looks_like_partial_revision` (the cut-token guard of D-119), the JPEG and PNG
  parsers, labels and scores are unchanged; the proptest keeps its fresh seed
  per run (the CI case is saved as a `cc` line and as a deterministic test). No
  existing test was changed.


## D-128. `--extended-fs`: FAT12/16, exFAT, backup boot sectors and NTFS attribute lists, opt-in (2026-12-12)

> **Amended by D-133:** the filesystem support below is the default since
> D-133 and `--extended-fs` no longer exists (it was never released). The text
> records the decision as it was taken.

- **Context:** the first lesson of a comparison with commercial recovery tools
  (the comparison is not part of this repository) is that they read
  file-system structure, not only signatures. Lazare read FAT32
  and NTFS and nothing else, with three consequences: a FAT12, FAT16 or exFAT
  volume was `unsupported` (exit 1 for `info`); a volume whose boot sector had
  been wiped was `unsupported` although the copy the format wrote was intact;
  and an NTFS file whose `$DATA` runs spill into extension records
  (`$ATTRIBUTE_LIST`) could not be judged from its metadata.
- **Decision:** one opt-in flag, `--extended-fs`, on `info` and `scan`
  (`conflicts_with --no-fs`; default off). `DetectOptions { extended }` is the
  only way into the new code, so a default run reads the same bytes and writes
  the same report as before. With the flag: (1) FAT12 and FAT16 are recognised
  by cluster count, with their 12- and 16-bit FATs, the fixed root directory,
  subdirectories and long names (`src/fs/fat32.rs`); (2) exFAT is read from its
  boot sector, allocation bitmap and directory entry sets (`src/fs/exfat.rs`);
  a deleted file keeps its stream-extension entry, so a `NoFatChain` file is
  recovered exactly (`exfat_no_fat_chain`) and a FAT-chained one is carved from
  the first cluster as an assumption, said so in the row
  (`exfat_chain_assumed_contiguous`); a `ValidDataLength` shorter than the
  length reads as zeros; clusters since reallocated are counted against the
  file; (3) when the primary boot sector is unusable the backup is used
  (FAT32 sector 6, exFAT sector 12, NTFS the last sector of the volume;
  `src/fs/backup.rs`), only when sector 0 carries no boot-sector content (a
  zeroed or wiped sector) and the copy is a boot sector of the same family (FAT32
  with its backup-sector field equal to 6, exFAT whose sector-size shift matches
  the place it was found, NTFS with its signature and a sector size of at least
  512), and the run says so with the informational warning
  `FS_BOOT_BACKUP_USED`; (4) for NTFS a `$DATA` run list spread over extension
  records is merged by `start_vcn` (`resolve_attribute_list`), accepted only
  when every extension record belongs to the base record (base reference and
  sequence number) and the VCNs are contiguous; a gap, a foreign extension or a
  garbled list stays `unsupported_mft_feature`.
  The report schema's volume `kind` enum gains `fat12`, `fat16` and `exfat`.
- **Evidence:** `tests/exfat.rs` (13 tests and one ignored fixture export; one
  of the 13 is a proptest that corrupted metadata never panics),
  `tests/fat_legacy.rs` (11 tests, one of them the same proptest), and in
  `tests/metadata.rs` seven added tests, a proptest on random attribute-list
  bytes and one ntfs-3g test (the sequence numbers accepted are exactly the ones
  a free produces).
  Each family has a test that a default scan and `info` do not see it. Oracles
  outside the test builders: three `mkfs.fat` volumes (FAT12 1.4 MiB, FAT16
  16 MiB with the default and with 1 KiB clusters) filled with `mcopy`, four
  files each deleted with `mdel`, one inside a subdirectory, one with a long
  name: default `info` exits 1, `--extended-fs` detects them and 4 of 4 files
  per volume are carved byte-exact with their names; `fsck.exfat -n` accepts
  the exFAT volume the test writer produces and its free-cluster count equals
  `dump.exfat`'s; a real ntfs-3g volume (hard links give a real
  `$ATTRIBUTE_LIST`) is judged by its real attributes. A test of the exFAT
  allocation bitmap found an indexing error in the first version of the reader,
  fixed before the suite passed. Default identity against the shipped binary (`dist/`, built
  from `a02bbb1`): `ab_bench.py --matrix` 24 of 24 rows identical on
  `mixed_fat32.img`, `mixed_ntfs.img` and the raw twin of `DeletedImage.e01`
  (report without timing keys, tree digest and exit code; the default digest of
  the twin is `6b40d716...`), and 32 of 32 filesystem-aware rows (default,
  `--metadata`, `--mode unallocated|allocated|raw`, `--fragment-recovery
  --validate decode`, `--metadata --repair`, `--partition all --no-gaps`) on the
  four benchmark images; bytes read by a default scan are the same (72,986,421
  on `mixed_fat32.img`, 72,093,394 on `mixed_ntfs.img`) and 15 interleaved
  runs show 0.172 s against 0.166 s (raw twin), 0.639 s against 0.642 s (E01)
  and 0.047 s against 0.047 s (`mixed_fat32.img`).
- **The bar D-78 set (H-33, design only until now):** promotion needed a
  fixture per filesystem with a deleted file carved exactly, `regions[]`
  tiling, and no FAT32, NTFS or golden D0 regression. (1) Carved exactly: on
  each of the three `mkfs.fat` volumes the 4 deleted files (JPEG and PNG, one in
  a subdirectory, one with a long name) are carved with the same SHA-256 as the
  source files in the default and `--metadata` runs, and the one live file is
  not among them (it is found by `--mode allocated` and `--mode raw`); for exFAT
  `deleted_no_fat_chain_files_are_recovered_byte_exact_with_names_and_times` and
  `the_cli_scans_an_exfat_volume_only_with_extended_fs` compare hashes with the
  originals. (2) Tiling: new tests
  `regions_tile_a_fat12_and_a_fat16_image_in_every_mode` and
  `regions_tile_an_exfat_image_in_every_mode` run the default, `--mode
  allocated`, `--mode raw` and `--metadata` scans and require rows that are
  sorted, non-empty, disjoint and cover the whole image, with the scanned rows
  adding up to `bytes_scanned`; in the two unallocated runs every byte of a
  deleted file must also lie in a scanned row and no scanned row may start in the
  metadata area. A bogus free extent over the boot area, put into the FAT12/16
  reader and into the exFAT reader, fails them. A volume length 4,096 bytes too
  long does not: `regions()` normalises what a reader returns, so the tiling
  alone cannot catch a wrong extent list, and the content checks and the
  free-space tests above do. The same checks by script on five oracle volumes
  (the three `mkfs.fat` volumes, the exFAT writer volume and the
  `fsck.exfat`-clean fixture) in the same four modes: 20 of 20 runs sorted,
  disjoint, covering and equal to `bytes_scanned`, with 4 rows on FAT12/16 and 2
  on exFAT. The two exFAT volumes held no deleted file at scan time, so for
  exFAT that run proves tiling only; its deleted-file evidence is the in-test
  writer. (3) No regression: the 24 of 24 and 32 of 32 identity rows below, and
  the golden D0 step of the gate. The ZIP/OOXML half of D-78 (an independent
  content-type check, ZIP-bomb caps) is not part of this decision and stays
  design only.
- **Finding, not changed here:** while checking the NTFS rules on real
  ntfs-3g volumes two defects showed in the default metadata pass.
  `lowest_vcn` is read at attribute offset 0x28 (the allocated size) instead of
  0x10, and `parent_sequence_mismatch` compares the parent reference in
  `$FILE_NAME` with the record's own sequence number instead of the parent's.
  The result is that every real non-resident deleted file is annotated
  `unsupported_mft_feature` and `parent_sequence_mismatch`: on the NTFS
  benchmark images 30 of 30 and 20 of 20 deleted files, with the warning
  `METADATA_UNSUPPORTED` ("30 deleted metadata candidate(s) used unsupported
  features"); with `--extended-fs` the notes are empty and the warning is gone,
  and the carved files, their offsets and hashes are the same. The shipped
  `dist/` binary behaves like the default. The default path was left alone
  because changing it changes default reports; it needs its own decision.
- **Non-decisions:** not implemented, designed only: the orphan-MFT scan
  (records whose directory is gone), the orphan FAT-directory scan (directory
  clusters found in free space) and the known-size two-fragment carve (joining
  two pieces with the size a deleted entry records). The attribute-list rules are verified against our own
  builder (synthetic records and the sequence-number matrix) and one real
  ntfs-3g volume; no file deleted by a real driver with several extension
  records was available. exFAT is verified against the test writer, `fsck.exfat`
  and `dump.exfat`, not against a volume written by another implementation.
  ext4, APFS and HFS+ are untouched.

## D-129. `--html-report`: a page to choose what to keep, opt-in (2026-12-12)

- **Context:** lesson 2 of the same comparison: the commercial tools let a person pick
  files from previews grouped by camera and day; Lazare wrote a JSON/CSV report
  and a folder of numbered files.
- **Decision:** `lazare scan ... --html-report FILE` writes one self-contained
  page after the other reports (`src/html/`). It has no script, its content
  security policy is `default-src 'none'; img-src data:; style-src
  'unsafe-inline'`, every preview is a `data:` URI and every string that came
  from the image (original name, EXIF text, notes) is escaped. JPEG and PNG
  previews are decoded from the carved file with a box filter to at most 128
  pixels (a half-overwritten JPEG still gets a preview of what survives);
  PDFs, CMYK JPEGs and interlaced PNGs get a placeholder card. Photos are
  grouped by EXIF camera make and model and by capture day (a small bounded
  EXIF reader: make, model, `DateTimeOriginal`, orientation). Bounds
  (`HtmlOptions`): 400 previews, 64 MiB per source file, 256 MiB of carved
  bytes read for previews in total, pixel counts capped before allocation and
  PNG inflation stopped at the size the header promises; a file that went
  missing is still listed. The page is written atomically and the flag changes
  nothing else.
- **Evidence:** 16 unit tests (EXIF bounds, hostile segments, thumbnails) and
  `tests/html_report.rs` (8 tests: grouping and working links, no active
  content and no external load, hostile text inert in every field, the preview
  budget enforced and reported, a missing carved file, the CLI creating its
  directory, an empty scan, a damaged JPEG). Outside the tests, EXIF fields
  were compared with `exiftool` and thumbnails with Pillow on generated photos;
  on the real NTFS benchmark image `all-deleted_ntfs.img` the page lists 30
  files with 18 previews (697,271 bytes). The default scan is untouched (see
  D-128 for the identity runs).
- **Non-decisions:** the page does not let a person select anything: it is a
  viewer, and "choosing" is done outside it. No PDF page rendering, no CMYK or
  interlaced PNG preview, no GPS or maker-note parsing. The page links to the
  carved files by relative path, so it is meant to stay next to `-o`.

## D-130. `--save-session` / `--resume`: keep the result of header discovery (2026-12-12)

- **Context:** lesson 3 of the same comparison: commercial tools save a scan session and
  reopen it. Finding header candidates is the stage that reads the whole
  planned image; carving, scoring and validating read only the candidates. A
  second look at the same image with another `--min-score`, `--validate
  decode`, `--repair` or `--min-size` repeated the first stage for nothing.
- **Decision:** `--save-session FILE` writes the discovery result (a JSON file,
  `lazare-session` version 1: the discovery settings, the volume keys, an image
  fingerprint and, per candidate, offset, extent, type and the first 8 bytes)
  after a complete discovery; `--resume FILE` (conflicts with
  `--save-session`) loads it and starts at the second stage (`src/session.rs`,
  `discover_candidates` in `src/scan.rs`). The file is read as untrusted input
  and is refused, with an error and no partial use, when it was written by
  another tool version, for another image length or fingerprint (the length
  and 4 KiB blocks from the start, the end and 64 evenly spread positions,
  SHA-256), with other chunk size, alignment, mode, extents or volumes, for a
  set of types that does not contain the requested ones, with more candidates
  than the limit, with a candidate outside the planned extents, or when the
  first bytes recorded for a candidate are no longer what the image holds
  there. A session saved after the candidate limit was hit serves only the same
  types and the same limit. A resumed run reports `SESSION_RESUMED`
  (informational) and `bytes_scanned` 0; a discovery cut short by SIGINT or
  `--time-budget` is not saved and says `SESSION_NOT_SAVED` (exit 3, like an
  unwritable path, which does not discard the scan). The file is written
  atomically next to its name. Discovery itself moved out of `run_scan` into
  `setup_scan` and `discover_candidates` (the function stays under the
  120-line limit); a default run takes the same path as before.
- **Evidence:** 6 unit tests in `session.rs` (one image has a block the
  fingerprint does not sample, so the per-candidate prefix check is the thing
  that fails) and `tests/session.rs` (9 tests): `files[]` and the written bytes
  of a resumed run equal a fresh run; the second-stage variants (`--min-size`,
  `--min-score`, `--repair`) equal fresh runs; a subset of types equals the
  fresh subset; the candidate-limit case reproduces and a wider limit is
  refused; other image, chunk size and alignment are refused; empty, truncated,
  garbage, wrongly shaped and hostile files are errors; a cut-short discovery
  writes no file; an unwritable path warns and the scan completes; the CLI
  round trip. Mutation checks: a resume that drops the last candidate fails 5
  tests, a disabled prefix check fails its unit test. Measured, release
  build: a 1 GiB image holding 40 embedded files, fresh 0.65 s and resumed
  0.06 s with identical `files[]` (the session is 3,303 bytes); the real E01,
  fresh 0.56 s and resumed 0.26 s, 254 files identical (15,950 bytes).
- **Non-decisions:** nothing is resumed from the middle of an interrupted
  discovery; the nested `--free-stream` scan neither saves nor resumes; the
  fingerprint and the recorded prefixes catch a wrong or changed image, not
  someone who can rewrite both the session and the image.

## D-131. `--max-fragments`: chained PNG chunk-CRC assembly of three to eight pieces (2026-12-12)

> **Amended by D-133:** the default stays 2; D-133 records the measurement that
> was made for a default of 4 and what would promote it.

- **Context:** lesson 4 of the same comparison: commercial tools assemble
  files of more than two fragments; Lazare's B-06 joins two (D-71) and the
  PNG chunk-CRC oracle (H-30) is a single junction. Measured first, on a
  synthetic FAT32 corpus (one corpus image per volume cut at random cluster
  boundaries, gaps of 1 to 12 clusters filled with mid-file pieces of other
  images, `--fragment-recovery --validate decode --max-gap 16`): PNG with two
  pieces 16 of 16 exact, three pieces 0 of 16, four pieces 0 of 16; JPEG with
  two, three and four pieces 0 of 18 each; no wrong stitch in any.
- **Decision:** `--max-fragments N` (2 to 8, default 2; needs
  `--fragment-recovery`, and above 2 also `--validate decode`) lets B-06 chain
  PNG junctions (`src/scan/png_chain.rs`): after a chunk whose CRC fails or a
  piece that ends on a chunk boundary, a depth-first search tries every
  cluster-aligned cut and forward gap up to `--max-gap`, reads one window per
  gap, and accepts a junction only when the chunk's CRC-32 matches (hasher
  states are kept per cut, so a candidate costs a window read, not a re-read of
  the chunk). A chain is emitted only when it is the single solution (two
  chains, or more than four solutions, make it ambiguous and nothing is
  written), the deep validator verifies the whole file and its end equals the
  chain's end. It is one work unit for the search and one for the validation
  against `--max-frag-candidates`; the stitch is `source="bgc"` with N entries
  in `fragments[]` and `join_evidence.method` still `png_chunk_crc`. The report
  records `options.max_fragments` only when it is above 2. Two-piece joins and
  everything with the default 2 take the old code.
- **Evidence:** `tests/png_chain.rs` (8 tests): three and four pieces exact
  only with the option (default 2 and N-1 recover nothing), a cut on a chunk
  boundary, a duplicated piece is ambiguous (the control without the copy
  finds it), `--max-gap` is a limit, two-piece and contiguous files give the
  same `files[]` JSON, a chunk interrupted twice fails closed, flag validation
  (exit 2 or 1), and a proptest on random free space. Mutation checks: ignoring
  ambiguity fails the duplicate test, ignoring `--max-gap` fails the limit test,
  not checking the junction CRC fails 4. Measured with
  `scripts/fragment_chain_profile.py` (8 PNGs x 2 seeds = 16 cases per piece count,
  `bench/results/d131_png_chain_profile_*.json`): corpus as shipped (Pillow
  writes IDAT chunks of about 64 KiB): three pieces 0 -> 10 of 16, four pieces
  0 -> 9 of 16, and every one of the 13 failures is a chunk interrupted by two
  cuts (a documented limit); the same PNGs with 8 KiB IDAT chunks (libpng's
  default): three pieces 16 of 16, four pieces 16 of 16; 0 splices and 0
  unexplained failures in both; two-piece results unchanged (16 of 16).
- **Non-decisions:** JPEG is not implemented: the content-based path search
  and the CED metric (Tang et al. DFRWS 2016) were examined and left,
  because the measured baseline is 0 of 54 and any JPEG multi-fragment output
  would have to stay `suspect` (D-71); `strict_baseline_scan` and
  `content_continuity_check` are the pieces a later attempt would start from.
  PNG limits that are documented and tested: forward gaps only, at most one cut
  per chunk, a cut inside a chunk header, chunks above 1 MiB, duplicated
  pieces (no output). Verified only against our own corpus builder.

## D-132. `lazare image`: a read-error-tolerant raw copy (2026-12-12)

- **Context:** lesson 5 of the same comparison: the commercial tools image a failing disk
  first and work on the copy, with an error map. Lazare read evidence in
  place and could not write one raw file out of an E01, VHD, VMDK or split
  image either.
- **Decision:** a fourth command, `lazare image SOURCE -o FILE [--map FILE]`
  (`src/imaging.rs`, `src/cli/image_cmd.rs`). The source is opened with the same
  readers as `scan`, copied in `--chunk-size` reads (4 KiB to 256 MiB, default
  1 MiB) and hashed (SHA-256 of the full logical image) as it is written. A
  range the reader cannot return is zero-filled and recorded; the run then
  exits 3 and warns `IMAGE_UNREADABLE_RANGES`. `--on-read-error abort` stops
  at the first one. `--retries N` (0 to 16, default 2) gives a failing
  512-byte sector N more attempts inside the reader (`PolicySource`; E01 chunk
  failures are deterministic and not retried), and `--sparse` leaves holes for
  all-zero blocks. The image is written to a private temporary file, flushed
  and published at the end, so an error, `abort` or a first or second SIGINT
  (exit 4, or 130 after the second) leaves no partial image and no temporary
  file; a third SIGINT ends the process at once (D-122) and can leave the
  temporary file (`<output>.<ext>.tmp<pid>-<hex>`, next to the destination),
  never a file under the destination's name; an existing
  output or map needs `--force`, an output that is, links to or is the same
  inode as a source file, or that is the map, is always refused, and an output
  that appears during the copy is not replaced without `--force`. The map is a
  JSON file (`lazare-image-map` version 1: source, format, size, SHA-256,
  `complete`, `unreadable_regions[]` with offset, length, reason and first
  detail, chunk size, retries, seconds); `--json` prints the same document.
  More than 1,048,576 distinct unreadable ranges end the copy with an error
  (a source that damaged needs a dedicated imager). `scan` and `info` open
  images exactly as before: the retry count is 0 for them.
- **Rejected on the way:** retrying a whole chunk after a failed read. It was
  the first design, and `tests/imaging.rs` caught it: the E01 reader caches the
  zero-filled chunk it returns for a bad checksum, so a second read answered
  from the cache without recording the failure and the range vanished from the
  map while staying zero in the image. The retry now sits where the failure is
  detected, per sector, and re-reading a whole 1 MiB chunk of a failing disk
  to retry one sector is gone with it.
- **Evidence:** `tests/imaging.rs` (16 tests), 5 unit tests in `imaging.rs` and
  1 in `image/mod.rs`. A real read error is injected under the actual reader
  with `strace -e inject=pread64:error=EIO` (Linux; the tests skip visibly
  where strace cannot trace, and `LAZARE_REQUIRE_STRACE=1` makes that a
  failure): two consecutive failures are retried away with the default and
  listed (one 512-byte range, exit 3) with `--retries 0`; a source that fails
  from some point on is one zero-filled range to the end, and every byte of the
  image is either the source byte or a listed zero; `abort` publishes nothing.
  An E01 with a chunk that fails its Adler-32 gives exit 3, one 4,096-byte range
  at the chunk's offset and an image equal to the payload with that chunk zeroed;
  compressed and stored E01 convert to the same bytes. Mutation checks: the
  sector retry ignored, the same-file refusal disabled, the early `--force`
  refusal removed, the temporary file left behind and the running tally broken
  each fail tests; one mutation survives (the exclusive hard-link publish
  replaced by check-then-rename), because the two differ only under a race.
  Real data: `DeletedImage.e01` (250 MiB) to raw in 1.3 s (194 MiB/s), SHA-256
  `9a416974...199b`, equal to the raw twin made by the independent decoder
  `bench/perf/e01raw.py`; `--sparse` gives the same hash and 158,224 KiB of disk
  instead of 255,504 KiB; SIGINT on a 40 GiB sparse source exits 4 with no
  output file. One, two and three SIGINTs sent while a read was held with
  `strace -e inject=pread64:delay_enter`: exit 4 with no temporary file, exit
  130 with none, and exit 130 with the temporary file left (and no image under
  the destination name). Default identity (D-128) holds for this change too: the same 24
  and 32 identical rows, the same bytes read and the same timings were measured
  with the final build, which includes the `PolicySource` change.
- **Non-decisions:** it is one pass. There is no trimming, reverse or scraping
  pass, no resume of an interrupted copy, no retry pass at the end, no ddrescue
  map interoperability (no ddrescue was available to check the format against),
  no verify-after-write read, no pre-check of free space, and no direct I/O. The
  copy is only as good as what the reader returns; a failing device needs a
  dedicated imager first. Block devices are opened like any file (the length
  comes from seeking to the end); none was available to test with.
- **Limit found late (E01 and I/O errors):** the E01 reader applies the
  read-error policy to chunks that fail their Adler-32 or inflate, not to an
  I/O error on the segment file itself. Measured with
  `strace -e inject=pread64:error=EIO`: on a 16 MiB stored-chunk E01
  (`bench/perf/mk_e01.py`) one `EIO` ends the copy with exit 1 ("short EWF
  chunk") and nothing is published, with the default zero-fill policy too;
  the shipped `scan` stops the same way on that input (exit 1). On
  `DeletedImage.e01` a single `EIO` inside a compressed chunk is zero-filled
  and listed (exit 3, one 64 KiB range, labelled "cannot decompress EWF
  chunk" although the cause was the read), but an error that persists from
  some point on reaches a stored chunk and ends the copy (exit 1). The reader
  was not changed here: it also serves `scan`, so changing it would change
  `scan`'s error behaviour and needs its own decision. Raw, split, VHD and VMDK
  sources go through `PolicySource` and are tolerant (sector re-reads, zero
  fill, a listed range). The second and third SIGINT notices are the text
  `scan` prints ("writing the report", "output directory"); they were not
  reworded for `image`.

## D-133. Filesystem support is the default; the other four extras stay explicit (2026-12-13)

- **Context:** D-128 to D-132 put five features behind a flag or a command so
  that a default run could not change. The request that followed was to merge
  them "per best practice, not only opt-in". The rule applied here: a feature
  goes into the default when it makes the default result more correct without
  adding an output file, an input or a cost nobody asked for, and when its
  evidence does not come from the feature's own writer alone. `--extended-fs`
  was never released, so removing it breaks no caller. This decision amends
  D-128 and D-131 (their text is unchanged) and is one commit of its own, so
  `git revert` of that commit brings the opt-in state back.
- **Decision:**
  1. **D-128 becomes the default, with no flag.** A volume the reader cannot
     parse costs the user a raw scan of the whole image with
     `FS_DETECTION_FAILED` and exit 3, which is the reverse of what `auto` is
     for; the feature adds no output and no input; the NTFS part fixed a defect
     (below); the measured price is 3,072 bytes read and no time. The switch was
     removed, not defaulted to true: `DetectOptions`, the `*_with` functions,
     `EXTENDED_MARKER` (`"extended_recovery"` in `FsInfo.details`), `--extended-fs`
     and the `extended` parameter of the NTFS reader are gone, so there is one
     code path. Probe order is NTFS, FAT32, exFAT, FAT12/16, then the backup boot
     sectors only when the primary one identifies nothing; FAT32 and NTFS volumes
     are therefore found by the code that found them before. Two rules of the
     NTFS reader change for everybody: the starting VCN of an attribute is read
     at offset 0x10 (it was read at 0x28, the allocated size) and a
     `$FILE_NAME` parent is compared with the parent record's own current
     sequence number (it was compared with the file's own); extension records
     (a non-zero base reference) are skipped as files and `$ATTRIBUTE_LIST` is
     resolved. With both old rules every ordinary non-resident deleted file got
     `unsupported_mft_feature` and `parent_sequence_mismatch` (30 of 30 on
     `all-deleted_ntfs.img`, 20 of 20 on `mixed_ntfs.img`) and the run a
     `METADATA_UNSUPPORTED` warning, which D-128 found and left alone.
     **New in the default path:** a FAT12/16 volume is accepted only when the
     first FAT entry carries a media descriptor (low byte 0xF0 or more). The boot
     sector alone was weak evidence: in a soak (below) 986,284 of 1,000,000
     random sectors with every BPB field in range, in front of a zeroed area,
     were accepted. A volume that fails the check is scanned raw, as before.
     The same check was not added for FAT32: its default output has to stay
     identical to the shipped binary. exFAT needs the eight-byte name and 53 zero
     bytes of its boot sector, so no check was added there.
  2. **D-129 `--html-report` stays a flag.** It writes one more file into the
     output tree and decodes a thumbnail per JPEG and PNG on every run. Every
     report Lazare writes is requested (`--json-report`, `--csv`, `--manifest`).
  3. **D-130 `--save-session` / `--resume` stay flags.** Saving writes a file the
     user did not ask for and adds fingerprint reads that the Part O read-ratio
     gate counts; resuming is an explicit input by nature.
  4. **D-131 `--max-fragments` stays at 2.** The candidate default was 4 when
     `--fragment-recovery --validate decode` is on. Measured with the D1 profile
     (30 scans) and `--validate decode`: 2 and 4 give the same result (exact
     recall 5 of 6, splice rate 0 of 5, junk false positives 0 of 24) in 8.2 s
     and 8.1 s; without decode the shipped and the new binary agree (4 of 6, 0,
     0 of 24); X15 does not use `--validate decode`, so a default tied to decode
     cannot reach it. It was not promoted because the evidence for three or more
     pieces is our own corpus builder (D-131 says so), the help text still calls
     it experimental, and what the search costs on a PNG-rich image with many
     broken heads (`FRAGMENT_TIME_LIMIT` is exit 3) was not measured. It would
     be promoted by a corpus fragmented by an allocator that is not ours and a
     timing on such an image.
  5. **D-132 `lazare image`** is a command already.
- **What a default run now does differently:**
  - A FAT12, FAT16 or exFAT volume, bare or in an MBR/GPT, used to give
    `mode: raw`, `FS_DETECTION_FAILED`, exit 3 and every file in the image,
    live ones included; it now gives `mode: unallocated`, exit 0 and the deleted
    files, like FAT32 and NTFS. Measured on `mkfs.fat` volumes (FAT12 1.4 MiB,
    FAT16 16 MiB, the latter also behind an MBR) with four deleted files and one
    live carvable file: five files before, four now, all four deleted files
    present, with their names under `--metadata`; `--mode raw` returns the same
    five as before, with exit 0 and a `RAW_SCANS_ALLOCATED` notice; `--no-fs` is
    identical to the shipped binary. The exFAT fixture of `tests/exfat.rs`
    (two deleted files and one non-carvable live file, bare and behind an MBR)
    gave two files in `raw` mode with exit 3 before and gives the same two (equal
    SHA-256 sets) in `unallocated` mode with exit 0 now, with their names under
    `--metadata`.
    `info` exits 0 for these volumes where it exited 1.
  - A FAT32, exFAT or NTFS volume whose primary boot sector is unusable is found
    through its backup (`FS_BOOT_BACKUP_USED`, informational, exit 0) instead of
    falling back to raw.
  - NTFS `--metadata`: the two false notes and the `METADATA_UNSUPPORTED`
    warning are gone for ordinary files; the files, their hashes, validity and
    exit status (0) are the same. `METADATA_UNSUPPORTED` is not in
    `Warning::incomplete()`, so no exit status changes.
  - Messages: the "no filesystem" errors keep their first words ("no
    FAT32/NTFS filesystem found ...", which `tests/fs_detect.rs` pins) and add
    "(FAT12/16 and exFAT were tried too)"; other mentions of FAT32/NTFS in
    errors, `--help` and the hint now name all supported filesystems.
  - Not changed: any image with no supported filesystem (`DeletedImage.e01`
    among them: still raw, exit 3), every FAT32 and NTFS scan without
    `--metadata`, `--no-fs`.
- **Evidence:** against the shipped `dist/lazare-linux-x86_64`, release build of
  the final tree.
  - `ab_bench.py --matrix` (24 rows, report without timing keys, tree digest,
    exit code): 24 of 24 identical on each of `mixed_fat32.img`,
    `mixed_ntfs.img` and the raw twin of `DeletedImage.e01`. Note that the
    matrix runs `--mode raw --no-fs`; the filesystem-aware check is the next
    item.
  - Filesystem-aware rows (four benchmark images times eight option sets): 28
    of 32 identical; the four that differ are the NTFS `--metadata` and
    `--metadata --repair` rows, with the same file sets (SHA-256), validity and
    exit status, and without the notes and the warning described above.
  - Default scan, 15 interleaved runs: output tree identical on the raw twin, the
    E01 and `mixed_fat32.img`; the report of an image with no filesystem differs
    in one place, the wording of `FS_DETECTION_FAILED`. Medians 0.163 s (shipped)
    and 0.169 s (raw twin), 0.637 s and 0.637 s (E01), 0.052 s and 0.048 s
    (`mixed_fat32.img`). Bytes read: +3,072 (six 512-byte backup-boot reads;
    +0.004%) on each of `mixed_fat32.img` (72,986,421 to 72,989,493),
    `mixed_ntfs.img` (72,093,394 to 72,096,466) and the raw twin (292,803,251 to
    292,806,323); read ratios unchanged.
  - `--metadata` on the NTFS images, nine interleaved runs: 0.243 s to 0.239 s
    (`mixed_ntfs.img`) and 0.403 s to 0.403 s (`all-deleted_ntfs.img`).
  - False positives: `fs::probe` at every 512-byte offset of the raw twin
    (510,993 sectors) and of the four benchmark images (524,288 sectors) accepted
    nothing but their real boot sectors (the FAT32 backup copy included; this
    run came before the media-descriptor check, which can only refuse more); a
    million random sectors with the 0x55AA signature planted, none; a million
    with every BPB field forced into range in front of a zeroed area: 986,284
    accepted without the media-descriptor check, none of 300,000 with it; with
    noise instead of zeros after the sector the rule lets 19,727 of 300,000
    through (about 1 in 16: the first byte is 0xF0 or more), which is what the
    boot-sector fields plus that byte can promise and why the limit below is
    stated. The soak program was throwaway and is not in the repository; the
    permanent tests below pin the property.
  - `fsck.exfat` reports "clean" on both exported exFAT fixtures, the live one and
    the one with two deleted files (the latter is new: `export_fixture_for_fsck_exfat`
    now writes `deleted.img` as well).
- **Tests:** the full suite with the defaults flipped and the tests only adapted
  mechanically to compile (`probe_with` became `probe`, the flag left their
  arguments) gave 517 passed and 7 failed of 524; the seven were tests of this
  branch that asserted the opt-in, and no test that existed before the branch
  failed. They
  were rewritten, not loosened: `an_exfat_volume_is_invisible_to_default_detection`
  became `an_exfat_volume_is_recognised_by_default_detection`;
  `the_cli_scans_an_exfat_volume_only_with_extended_fs` became
  `..._by_default_and_no_fs_opts_out` (it keeps a `--no-fs` case that must give
  `mode: raw` and no volume); `fat12_and_fat16_are_invisible_to_default_detection`
  became `..._are_recognised_by_default_detection`;
  `the_cli_recovers_names_from_a_fat16_volume_only_with_extended_fs` became
  `..._by_default_and_no_fs_opts_out`;
  `a_wiped_fat32_boot_sector_is_recovered_from_its_backup_only_when_asked` lost
  its "default sees nothing" half; `ntfs_attribute_list_extents_merge_into_one_exact_file_only_when_extended`
  and `ntfs3g_files_are_judged_by_their_real_attributes_when_extended` lost their
  "default mode keeps the old rules" halves (the second now checks the real
  ntfs-3g files for the absence of both notes). Renamed without other change:
  `extended_detection_*` (two), `a_wiped_primary_boot_sector_is_replaced_by_the_backup_when_asked`,
  `ntfs_extended_rules_reach_volumes_inside_a_partition_table`,
  `ntfs_garbage_attribute_list_stays_unsupported_when_extended`,
  `ntfs_extended_parent_check_follows_the_parent_record`, the proptest
  `ntfs_extended_attribute_lists_never_panic` and the helper `extended_rows`.
  Committed tests that pin related behaviour and pass unchanged:
  `tests/fs_detect.rs::rejects_images_without_a_supported_filesystem` (message
  prefix), `tests/volume_parse_errors.rs` (three; one asserts that the NTFS cause
  replaces the generic message), the `FS_DETECTION_FAILED` fixtures in
  `tests/evidence_formats.rs` and `tests/ui_output.rs`, `tests/cli_contract.rs`,
  and `tests/metadata.rs::ntfs_unsupported_attribute_list_is_never_verified`
  (a garbage `$ATTRIBUTE_LIST` is still unsupported and never verified). New:
  `a_boot_sector_over_an_area_without_a_fat_is_not_taken_for_a_volume` (first FAT
  byte 0x00 and 0xEF refused, 0xF0 and 0xF8 accepted),
  `a_fat16_volume_whose_fat_was_wiped_is_scanned_raw_with_a_warning` (CLI) and
  `sectors_of_other_formats_are_not_taken_for_a_fat_volume` (an MBR, a GPT
  protective MBR, a BitLocker-style header and 20,000 random signed sectors).
  Removing the media-descriptor check fails the first two.
- **Limits:** FAT12/16 and exFAT readers are verified against `mkfs.fat`,
  `fsck.exfat`, `dump.exfat` and our own writers, not against volumes written by
  other implementations or by cameras; a real volume whose first FAT entry holds
  less than 0xF0 is scanned raw, as before. The FAT32 and NTFS probes keep
  boot-sector plausibility only. B-06 was exercised on FAT32 and NTFS only. The
  E01 stored-chunk I/O-error behaviour found with D-132 is unchanged and needs
  its own decision because it also changes `scan`. Not run for this change: a
  proptest soak beyond the built-in case counts (each block fixes its count with
  `with_cases`, so `PROPTEST_CASES` does not scale them), the fuzz targets
  (cargo-fuzz and nightly are not installed; the fuzz crate was only compiled),
  the Wine runs, and anything on macOS (Windows and macOS got `clippy -D
  warnings` only).

## D-134. Terminal UI: the carving-window banner and the designed layout, with an ASCII fallback (2026-12-13)

- **Context:** The request was to redo the terminal UI after the design in
  `ui-artifacts.zip` and to make sure it does not break on other environments
  such as Windows and macOS. The package holds a banner function (a
  `FF D8 FF` ... `FF D9` frame around an "ANSI Shadow" wordmark and two text
  rows) and two screenshots: the banner, and a whole run with its colours, a
  column header over the findings and green headings. The design is Unicode;
  D-126 item 11 had chosen ASCII only, because telling a UTF-8 console from a
  legacy one on Windows needs an unsafe Win32 call or one more dependency. This
  decision amends item 11 (D-126's own text is unchanged) and is meant to be one
  commit, so that `git revert` brings the D-126 look back. No flag, no
  dependency, no `unsafe` and no engine change: the carved files, the reports
  and the exit statuses are untouched.
- **Decision:**
  1. **Two banners, chosen once at start-up.** `src/ui/banner.rs` keeps the
     D-126 ASCII banner as it was (`LOGO`, `banner_lines`) and adds
     `window_lines` for the design. `CharsetPolicy` (`src/ui/term.rs`, beside
     `ColorPolicy`) is a plain value read from the environment once in
     `ui::init`; its `charset()` is a pure function, so every platform's rules
     are unit-tested on any host. The window banner needs all of: stderr is a
     terminal (a pipe stays ASCII even with `--color always`, because whatever
     reads it may decode it with a legacy code page); `TERM` is not `dumb`; no
     locale (`LC_ALL`, else `LC_CTYPE`, else `LANG`) that is non-UTF-8 or
     Japanese, Korean or Chinese (those terminals often draw box characters two
     columns wide); and then, on Unix, a UTF-8 locale or, with no locale set, a
     known terminal (`TERM_PROGRAM` Apple_Terminal, iTerm.app, vscode, WezTerm,
     ghostty, Hyper or WarpTerminal; `WT_SESSION`; `ConEmuPID`; `MSYSTEM` with an
     xterm `TERM`); on Windows only the known terminals, because a console has no
     locale variable and telling a Unicode font from a raster one needs the
     unsafe call D-126 declined. It also needs 59 columns: the frame is 58 wide
     and a row as wide as the terminal wraps early on a legacy console. A
     narrower terminal gets the D-126 banner, which itself falls to a title row
     below 59 columns.
  2. **Characters are confined to the banner.** Every non-ASCII character of
     the window banner is on a whitelist (box drawing, block elements and `·`)
     that a test enforces, and widths are counted in `char`s over that set, never
     with `display_width` (it counts every non-ASCII character as two columns,
     right for truncating text and wrong for a frame). Log lines, tables, rules
     and the status line stay ASCII. `--no-banner` is the escape for a console
     the policy misjudges.
  3. **Layout.** A terminal gets the designed layout: green heading rules 78
     columns wide (the table's width; less on a narrower terminal), no `Version`
     and `Started` row while a banner is on screen, a blank line after the
     configuration block instead of a closing rule, a gray column header
     (`TYPE OFFSET SIZE VALIDITY FILE`, in the columns of the finding lines) once
     above the first finding (not with `-q`), a blank line before `-- Results`,
     tones in the summary (`Status` green when finished and yellow when
     incomplete or interrupted, `Recovered` green when files were written) and a
     gray closing rule. A pipe and the `--log-file` keep the D-126 layout
     (60-column rules, `Version` and `Started`, a closing rule, no header): the
     terminal layout is a second path chosen by `tty`, and the plain builders
     keep their signatures. `ui::Row` and `ui::Tone` carry the tones;
     `ui::footer` is generic over `Into<Row>`, so `(String, String)` callers
     (`lazare image`) compile unchanged.
  4. **Colour: the sixteen basic ANSI colours.** Gray is bright black (`90`),
     green `32`, yellow `33`. `[*]`, `[-]`, the timestamp, the offset and the
     frames are gray; `[+]`, the headings, the status line and the wordmark are
     green; the ASCII banner uses the same gray and green. The Windows console
     API (`anstream`'s fallback when virtual-terminal processing is not
     available) maps only the sixteen and drops dim, so D-126's `dimmed()` text
     became gray and its cyan became gray or green. A unit test rejects any SGR
     parameter outside the basic set, and dim outside `[DEBUG]`. The screenshot's
     exact tones are its terminal theme; basic colours follow the user's own.
  5. **Copy.** The design's last row said `FAT32 · NTFS`; since D-133 detection
     also reads FAT12/16 and exFAT, so it says `FAT/exFAT · NTFS`.
- **Deviations from the mock, each on purpose:**
  - the status line keeps its 30-column bar limit and its `candidates N`
    counter (the mock draws a 20-column bar without it); D-126 and its tests
    pin both;
  - `[-] reject ...` lines stay at `-v` (the mock shows one at the default
    level, which would change what a default run prints for a reason the design
    does not give);
  - one blank row above the frame, as in the package's `print_banner`; the
    screenshot shows two, the second being the gap the mock leaves after the
    command;
  - `FAT/exFAT · NTFS` instead of `FAT32 · NTFS`;
  - `Version` and `Started` are dropped only while a banner is on screen: kept
    with `--no-banner`, on a pipe and in the log;
  - a pipe and the log keep 60-column rules, the closing rule, `Version`,
    `Started` and no column header (committed tests pin them and scripts read
    them);
  - ASCII, not the design, for a classic Windows console, a non-UTF-8 or East
    Asian locale, `TERM=dumb`, a pipe and a terminal narrower than 59 columns;
  - sixteen ANSI colours instead of the screenshot's RGB values.
- **Rejected:** a `--charset` or `--ascii` flag (the brief was no new option;
  `--no-banner` already removes the banner); reading the Windows console font
  with `GetCurrentConsoleFontEx` (unsafe, or `windows-sys` as a dependency); the
  `unicode-width` crate (a dependency to measure a fixed whitelist whose glyphs
  are one column wide except under East Asian ambiguous width); sending Unicode
  to a pipe when colour is forced; 256-colour or true-colour sequences for the
  screenshot's exact tones (the console API cannot draw them); one layout for
  everything (it would change the bytes of every pipe and log).
- **Evidence:**
  - `scripts/gate.sh` is green on the working tree (`LAZARE_REQUIRE_MKNTFS=1`):
    fmt; clippy `-D warnings` on all targets; size and argument limits; A10 225
    (unchanged, there is no `as` cast in the new code); 570 passed, 0 failed,
    3 ignored (573 registered, 49 binaries); rustdoc `-D warnings`; MSRV 1.85
    (library and binaries); G9 66 options / 573 tests; status green; PERF GREEN
    (`s9_4m` 0.363x of the committed baseline, limit 1.10x); Part O pass; review
    repro 34 scenarios, 0 failures, 2 skipped; golden; benchmark smoke. Skipped,
    tools not installed: actionlint, cargo-deny, cargo-audit, coverage, fuzz
    smoke. `check_dist` reports DIST STALE at the source commit, which is allowed
    outside CI (D-133); `dist/` is rebuilt in the commit after it. Also clippy `-D warnings` on all targets for
    `x86_64-pc-windows-gnu` and `x86_64-apple-darwin`; it found two Linux-only
    test helpers that were dead code on the other systems, now gated.
  - New tests, 43 (530 to 573 registered): 10 in `ui::term` (the policy, one
    case list per platform rule), 10 in `ui::banner` (frame widths, the
    whitelist, no row at the last column for every width from 59 to 200,
    wrapping, roles), 15 in `ui::lines` (every colour, only the sixteen basic
    ones, no dim outside `[DEBUG]`, the column header over the finding columns,
    both block layouts, the banner's glyphs through `strip_str` and `StripStream`
    fed in 1 to 4096-byte pieces) and 8 in `tests/ui_output.rs`: two that run on
    every OS (a pipe never receives a non-ASCII byte, with `--color always` and
    every variable that asks for Unicode, and keeps the plain layout) and six on
    a pseudo-terminal (the designed layout at 100 columns; the ASCII banner under
    `LC_ALL` C, POSIX and ISO-8859-1 and under three East Asian locales;
    `NO_COLOR` with the glyphs intact; 59, 60 and 64 columns and the fallback at
    58; a dumb terminal, `--no-banner` and `-q`). No existing test was edited:
    the diff of every test module is additions only, and the committed
    `tests/ui_output.rs` passes unchanged under `LC_ALL` C, C.UTF-8 and
    en_US.UTF-8.
  - Against the D-126 binary (`dist/lazare-linux-x86_64`, built from a02bbb1):
    `scan` of the first 4 MiB of `bench/images/mixed_fat32.img` with
    `--mode raw --no-fs`, in a pipe, as the default, with `-q`, `-v`,
    `--log-file`, `--json`, `--color always` and `--color always --no-banner`
    gives the same stderr, stdout, log file and exit status after masking the
    clock, the date, `Elapsed`, the rate and the output path (the two
    forced-colour runs after removing the SGR sequences). The SGR parameters of
    `--color always` went from {0 1 2 33 36 92 94 96 97} to {0 1 32 33 90 97}.
    The `--log-file` written during a run on a UTF-8 terminal 100 columns wide
    (tmux, `LC_ALL=C.UTF-8`) is identical too, pure ASCII and free of escape
    sequences.
  - In a terminal emulator (tmux, 20 to 250 columns): the layout, the glyphs and
    the colour runs of real output were compared with the screenshots of the
    package, row by row by eye and with a listing of the colour runs; the window
    banner appears at 59 columns and the fallback at 58, no banner row reaches
    the last column at 59, 60 and 64, `LC_ALL=C` and `TERM=dumb` give pure ASCII,
    `NO_COLOR` keeps the glyphs and removes the sequences, and nothing panics at
    20 columns. `lazare image` renders in the new style too.
  - The Windows executable (`x86_64-pc-windows-gnu`) under Wine 10 in the same
    emulator: without `WT_SESSION` it printed the ASCII banner, with it the
    window banner with every glyph intact, and at 58 columns the fallback. Wine's
    console breaks rows well short of the terminal width and repaints on its own,
    short ASCII rows included: at 60 columns the 58-column frame came out in two
    pieces, at 58 the 57-character ASCII title row did, and the D-126 executable
    from `dist/` breaks its ASCII rows the same way at 58, 60 and 100 columns.
    The bytes Wine wrote for the banner were identical at 60 and 100 columns
    except for the disclaimer, which lazare wraps itself. So these runs show
    that the executable starts, chooses the banner the policy says and writes
    the glyphs; they say nothing about wrapping on a real Windows console.
- **Limits:** the Windows console path was not run on Windows and nothing was
  run on macOS; CI's two jobs are the first chance (unit tests and the
  non-terminal integration tests run there; the pseudo-terminal tests are
  Linux-only). A classic Windows 10 console, and any console the policy cannot
  vouch for, gets the ASCII banner and has no opt-in; Windows 11 opens `cmd` and
  PowerShell in Windows Terminal by default, which sets `WT_SESSION`. A UTF-8
  terminal that draws ambiguous-width characters two columns wide under a
  non-CJK locale would misalign the frame; a console of another kind that
  inherited `WT_SESSION` or `TERM_PROGRAM` (a `cmd` window opened from a VS Code
  terminal) would be taken for a UTF-8 terminal; `--no-banner` removes the
  banner in each case. The locale test reads names (`UTF-8`, `utf8`), not the
  installed locales. A live terminal resize during a run was not exercised (as
  in D-126).

## D-135. Fixes from the review of the D-134 branch (2026-12-14)

- **Context:** A review of `ui-d134-terminal-ui` found seven bugs in code the
  branch carries from D-128 to D-133. Each is fixed in its own commit with a
  regression test that names D-135.
- **Decision:**
  1. **FAT width from the declared size.** `parse_geometry_legacy` types the
     volume (FAT12/16/32) from the cluster count the boot sector declares; the
     clamp to the bytes present in a truncated image is applied after, and only
     bounds the clusters read. (`tests/fat_legacy.rs`)
  2. **`scan` never writes over its input.** Before `ui::init` opens the log,
     every `--save-session`, `--json-report`, `--csv-report`, `--html-report`
     and `--log-file` path is compared with the image (`imaging::refuse_same_file`,
     the D-132 check: same resolved name, or same inode on Unix), and with each
     other; after the image opens, the same check runs against every backing
     file (split, E01, VHD, VMDK segments). (`tests/cli_contract.rs`)
  3. **Preview decodes are bounded.** `HtmlOptions::max_decode_memory` defaults
     to `DEFAULT_MAX_VALIDATOR_MEMORY` and the CLI sets it to
     `--max-validator-memory`, capped by `--max-memory`. A JPEG is decoded only
     if its scaled output (and, when progressive, its full coefficient buffer)
     fits, and only if its frame claims at most 512 samples per byte of data; a
     PNG only if its inflated size fits and is at most 64 times its IDAT bytes
     (or 32 MiB). A refused preview is a card without a thumbnail.
  4. **`--resume` respects `--max-candidates`.** A session that holds more
     candidates of the requested types than the run's limit is refused, not
     cut: a fresh scan's per-chunk quotas and deduplication cannot be replayed
     from the saved list, so any cut would differ from a fresh run.
  5. **One boot sector for both passes.** `FsInfo` keeps (not serialized) the
     offset of the backup boot sector detection used, and the deleted-entry
     pass (`deleted_entries_for`) reads the same one. `deleted_entries`
     without a volume decides the way detection does.
  6. **A backup boot sector belongs to its volume.** Detection looks for a
     backup only inside the partition (`VolumeEnd::Bound`); the declared end is
     used only where no partition bounds it. An NTFS copy must carry the NTFS
     name, a sane sector size, and a total sector count that puts it exactly
     where it was found.
  7. **Abort after retries.** `PolicySource` re-reads a failed range sector by
     sector with the `--retries` attempts under every policy; under `abort` it
     records only the first sector that still fails and stops there. The
     re-read unit is the source's `sector_size()` (D-136).
- **Consequences:** default output on intact images is unchanged (the full
  test suite passes unchanged); a resume that used to over-carve now exits
  with an error that names the limit; a report that names the image now exits
  with an error instead of destroying it.

## D-136. Windows raw disks and volumes; one isolated `unsafe` crate (2026-12-14)

- **Context:** `lazare image \\.\PhysicalDrive2 -o E:\case\disk.raw` failed at
  once with "cannot stat image ... Incorrect function. (os error 1)".
  `File::metadata` on a Windows disk or volume handle fails; `seek(End)` does
  not give the device size either; and such a handle accepts only reads whose
  offset and length are multiples of the logical sector size (512, or 4096 on a
  4Kn disk), while lazare reads at any byte offset. The device size and sector
  size are available only through `DeviceIoControl`, an `unsafe` FFI call, and
  the crate forbids `unsafe` (D-126 item 11 declined an unsafe Win32 call for a
  cosmetic reason; this one is needed for the tool to work at all).
- **Decision:**
  1. **A separate crate holds the only `unsafe`.** `crates/winio`
     (`lazare-winio`, a workspace member, `publish = false`) is a dependency on
     Windows only, through `windows-sys` 0.61 (already in the lock file). It
     exposes two safe functions: `device_geometry` (`IOCTL_DISK_GET_LENGTH_INFO`
     and `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX`) and `allow_extended_volume_reads`
     (`FSCTL_ALLOW_EXTENDED_DASD_IO`, so a volume can be read past the end of
     its file system). Each `unsafe` block is one synchronous call with a
     written safety argument. The `lazare` crate keeps `forbid(unsafe_code)`.
  2. **`RawFile` asks the device.** On Windows, when `metadata()` fails or does
     not describe a regular file, `RawFile::open` queries the handle; a disk
     or volume gets its length and read unit from the device. A device that
     reports no usable sector size is read in 4 KiB units (512 if its length is
     not a multiple of 4 KiB). Regular files are opened exactly as before.
  3. **Aligned reads.** A device read is widened to whole sectors, read into a
     bounce buffer aligned in memory to the larger of 4 KiB and the sector, and
     the requested bytes copied out (at most 4 MiB per call); an already aligned
     request goes straight through. `read_aligned` is platform independent and
     unit-tested against a simulated device that rejects unaligned reads.
  4. **`ImageSource::sector_size`.** A new defaulted trait method (512) lets
     `PolicySource` re-read a failed range in the device's own sectors, so a
     4Kn disk is retried in 4 KiB units instead of failing every 512-byte
     attempt.
  5. **Identity.** `util::file_identity` sizes a Windows device from the
     device too (no mtime), so the open-time snapshot and `IMAGE_MODIFIED`
     check work.
- **Consequences:** imaging and scanning a Windows disk or volume (as
  Administrator) can work. Verified here: `cargo check` and `cargo clippy
  -D warnings` for `x86_64-pc-windows-gnu` on all targets, and the alignment
  tests on Linux. Not verified: a run against a real Windows disk or volume,
  a 4Kn disk, a volume whose geometry query fails, and the BitLocker or
  dynamic-disk cases. CI's `windows-latest` job compiles and tests the crate
  on Windows but has no raw device to read. `dist/` binaries are not rebuilt
  by this change.

## D-137. Opt-in DOCX, XLSX and SQLite carving (2026-12-14)

- **Context:** the owner asked to extend lazare to Word DOCX, Excel XLSX and
  SQLite files. Until now the registry held JPEG, PNG and PDF only, and every
  gate (golden digests, the `ab_bench` matrix, PERF) was measured on those.
  OOXML files are ZIP archives: every entry starts with the same `PK\x03\x04`
  header, so an interior entry looks like the start of a file, and plain ZIP,
  PPTX, XLSB, JAR and EPUB share the signature. SQLite has a clear 16-byte magic
  and its length in the header, but no footer.
- **Decision:**
  1. **Three new `--types`, off by default.** `docx`, `xlsx`, `sqlite`
     (alias `sqlite3`) are accepted by `--types`; the default stays
     `jpeg,png,pdf`, so default runs, golden digests and benchmarks do not
     change. The report schema's `type` enum gains the three names (additive).
  2. **ZIP walk, no new dependency** (`src/signatures/zip.rs`). Local entries are
     walked in order; a data descriptor (bit 3) is found by searching for the
     next signature whose distance matches the descriptor's compressed size.
     Then the central directory and end record are cross-checked against the
     local entries. Rejected: encryption, ZIP64, multi-disk archives, methods
     other than stored and deflate, and any candidate the end record shows to
     be inside a larger archive (its directory offset does not match), so an
     interior entry is never carved as a file of its own.
  3. **Word or Excel by content.** The main part's content type in
     `[Content_Types].xml` decides (document, template and macro-enabled
     variants; `.xlsb` and PowerPoint are rejected); folder names `word/` and
     `xl/` are only a fallback. A first entry outside the right folder or the
     shared package parts is not a candidate for that type.
  4. **Decode level.** `--validate decode` inflates every entry with
     `flate2` and checks its CRC-32 and size (`zip_entry_crc`) and that the main
     part is XML (`ooxml_main_part`). Declared sizes beyond
     `--max-validator-memory` leave the file `unverified`.
  5. **Repair.** A truncated DOCX/XLSX whose `[Content_Types].xml` and main part
     survived is rebuilt from its complete, CRC-verified entries with a new
     central directory and end record; the result is analysed and decoded again
     before it is reported `repaired`.
  6. **SQLite** (`src/signatures/sqlite.rs`). The header must hold a power-of-two
     page size, file format 1 or 2, the fixed payload fractions, a zero reserve
     beyond page size and a page count that is valid (`change counter ==
     version-valid-for`); the length is page size × page count. Page 1 must be
     a table b-tree page. A header written before SQLite 3.7.0 has no
     trustworthy size and is rejected. `--validate decode` walks the schema,
     every table and index b-tree, overflow chains (each must end in a zero
     link), the freelist, pointer-map pages and the lock-byte page, and
     requires every page to be used exactly once (`sqlite_pages`); each record
     header must add up to its payload size and table rowids must increase
     within a page. Row values and index/table agreement are not checked
     (SQLite has no checksums), so `verified` means a sound page structure,
     not proven row contents. There is no SQLite repair: missing pages cannot be
     rebuilt, so a truncated database stays `partial` in whole pages.
  7. **No B-06 fragment join** for the new types (`FileType::supports_fragment_join`).
     Superseded by D-152.
- **Consequences:** verified on files written by LibreOffice, python-docx,
  openpyxl and SQLite 3.45 (rollback journal, WAL, auto-vacuum, incremental
  vacuum, 512-byte and 64 KiB pages): carved byte-identical and `verified`
  in a raw image, interior entries not carved, Word and Excel told apart.
  A stress run of 600 mutated copies (bit flips, cuts, deletions, insertions)
  in four raw images: no crash or internal error; every DOCX/XLSX reported
  `verified` or `repaired` (58) passes Python's `zipfile.testzip`; 24 of 87
  SQLite files reported `verified` fail `PRAGMA integrity_check`, all through
  changed row values, index entries or key order inside a sound page
  structure. The stress run found and fixed three gaps first: a false
  declared size skipped the ZIP decode check, an overflow chain was not
  required to end, and record sizes were not checked.
  Limits: LibreOffice and openpyxl write `[Content_Types].xml` last, so when
  their tail is lost the kind is guessed from folder names, the score is 20
  (below the default `--min-score`) and no repair is possible; a WAL database
  is carved without its `-wal` file (noted); a truncated database's end is the
  end of whole pages up to the medium's end, because filler cannot be told
  from pages without them; not tested on Office files written by Microsoft
  Office itself, or on real deleted-file images.

## D-138. `lazare image` writes E01; `info` and `image` show the banner (2026-12-14)

- **Context:** the owner reported that `./lazare.exe image` shows no banner and
  asked for E01 as an output of `lazare image`, then that `lazare info` has no
  banner either. Since D-126 only `scan` called `ui::banner()`; `ui_config`
  forced `no_banner` for every other command, so this was by construction, not
  a Windows console problem. `lazare image` (D-132) could read E01 but wrote
  only raw files.
- **Decision:**
  1. **Banner.** `info` and `image` call `ui::banner()` like `scan` and take
     `--no-banner` (Display group). The rules of D-134 are unchanged: terminal
     only, never on a pipe unless `--color always`, stderr only, so `info`'s
     stdout and `image --json` are unchanged. `signatures` stays plain.
  2. **Output format.** `--output-format auto|raw|e01`, `auto` by default: an
     output named `*.E01` (any case) is an E01, every other name raw.
     `--output-format e01` requires the `.E01` name, because readers find the
     first segment by its extension. E01-only options (`--compression` and the
     five case fields) on a raw image, and `--sparse` on an E01, are errors
     before anything is opened, so no option is silently ignored.
  3. **Writer** (`src/ewf_write.rs`, no `unsafe`, indexing denied). One segment
     file laid out as `header2`, `header2`, `header`, `volume`, then groups of
     `sectors`/`table`/`table2`, then `data`, `error2` (only when ranges were
     unreadable), `hash`, `done`, following the libyal EWF specification:
     - 64 sectors of 512 bytes per chunk; zlib (`fast` = level 1, the default;
       `best` = 9; `none` stores every chunk) and a chunk is stored with its
       Adler-32 whenever zlib would not make it smaller. All-zero chunks reuse
       one compressed block. Chunks of one read are compressed in parallel
       (rayon) and written in order.
     - A group holds at most 16 375 chunks, the limit every EWF reader accepts;
       its `table` carries the base offset (EnCase 6 layout) and its relative
       offsets stay far below the 31-bit limit (a group is < 513 MiB).
     - `header2` is the EnCase 4 layout in UTF-16LE with a BOM (any script);
       `header` is ASCII with CR LF and `r` (compression), other characters as
       `?`. Dates are UTC (`header`) and Unix seconds (`header2`). `av` is the
       lazare version, `ov` the OS. Fields may not contain a tab or line break
       and are limited to 2 999 characters (EnCase's limit).
     - `volume`/`data`: fixed media, "image file" flag, compression level,
       error granularity 64, a version-4 set identifier from SHA-256 of the
       time, the process id and the output path.
     - `error2` lists the unreadable byte ranges as merged sector ranges (a
       range past sector 2^32 - 1 is left to the map). `hash` holds the MD5
       of the media; `done` points at itself with size 0, as EnCase and FTK
       Imager 2.9+ write it.
     - A source that is not whole 512-byte sectors is padded with zeroes; the
       summary warns (`IMAGE_E01_PADDED`) and the SHA-256 and MD5 cover the
       padding, i.e. what the E01 holds.
  4. **Same publishing rules as D-132.** The E01 goes to a private temporary
     file and is published by a hard link at the end; an error or interrupt
     leaves nothing. The map gains `output_format`, `image_size` and `md5`
     (E01 only); `size` stays the source length. New dependency `md-5` 0.10
     (RustCrypto, MIT/Apache-2.0, same `digest` family as `sha2`).
- **Rejected:** several segment files (needs the libyal `.E01`..`.E99`,
  `.EAA`.. naming; lazare's own reader decoded the two suffix characters as
  base 36, so it would not find `.E10` of such a set: fixed in D-139); the
  SHA-1 `digest` section (no SHA-1 dependency for an optional section);
  writing EWF2/Ex01; local time in `header` (no time-zone database).
- **Evidence:** `tests/imaging_e01.rs` (6) walks every written file by the
  specification (every descriptor, table, table2 mirror, chunk Adler-32 or
  zlib stream, `error2` and `hash` checksum) and reads it back with lazare's
  reader: odd-length source with UTF-16 case fields, the three compression
  levels, a 16 378-chunk source split into two tables, a damaged source chunk
  listed in `error2` as sectors 128..192, the format and option rules, and a
  scan of the E01 that finds the same three files as the raw scan. Unit tests
  (4) cover the section chain, the headers, refused fields and the sector
  merge. An independent Python walk (zlib, hashlib) agreed on a 5.4 MiB image.
  libewf, EnCase and FTK Imager were not available to open the files.

## D-139. E01 sets of ten or more segments open (2026-12-14)

- **Context:** the owner asked to fix the limit recorded in D-138: an E01 set
  of ten or more segments does not open. `segment_paths` read the two
  characters after the first letter of the extension as a base-36 number, so
  `.E10` was segment 36, `.E0A` segment 10, and discovery from `.E01` stopped
  at `.E09`; the set then failed with a chunk-count error. Real sets (libewf,
  EnCase, FTK Imager) number `.E01` to `.E99` and continue at `.EAA`.
- **Decision:**
  1. Segments 1 to 99 are `?01`..`?99`; from 100 on, three letters count in
     base 26 from `?AA`, where `?` is the set's first letter and itself
     advances (`.EZZ` is 775, `.FAA` 776, `.ZZZ` 14 971 for an `E` set). A
     lower-case set keeps its case (`.e01`, `.s01`, `.eaa`).
  2. Opening a three-letter segment finds the set's first letter as the
     nearest letter at or below the extension's own whose `?01` file exists
     beside it (so `.FAA` belongs to the `.E01` set); with none, the
     extension's own letter starts the set.
  3. Discovery is unchanged otherwise: from the named segment down to 1 and
     up until the first missing file. A gap still leaves the set short and
     fails on the chunk count instead of skipping ahead. Mixed-case or mixed
     digit-letter extensions (`.E0A`, `.EaA`) are refused.
- **Rejected:** keeping base 36 as a fallback (no tool writes it, and `.E10`
  cannot mean both 10 and 36).
- **Evidence:** `tests/e01_segments.rs` (4): a 12-segment set opens from
  `.E01`, `.E10` and `.E12` and reads back byte for byte; a 103-segment set
  opens from `.E01`, `.EAA` and `.EAD`; a missing `.E11` still fails; `lazare
  image` turns the 12-segment set back into the same raw bytes. Three of the
  four fail on the previous reader. Unit tests (2) pin the names `E09`, `E10`,
  `E99`, `EAA`, `EBA`, `EZZ`, `FAA`, `ZZZ` and their round trip. The writer
  (D-138) still writes one segment.

## D-140. E01 set integrity and bounded open files (2026-12-14)

- **Context:** an independent review of D-139 (owner's request) found, by
  running the reader: (1) every segment stays open, so with the usual
  descriptor limit (1024 Linux, 256 macOS) a set of about 1000 segments fails
  with "Too many open files" (a 2 TB disk in 1.5 GB segments is ~1400 files);
  (2) the header segment number is only used to sort, so a segment of another
  acquisition with the same geometry reads silently and wrong; (3) a missing
  segment is reported as a bare chunk-count mismatch; (4) `lazare image -o
  case.E01` writes beside an old `case.E02`, giving an image no reader opens;
  (5) an EWF file renamed `.001` no longer opened after D-139. The owner asked
  to fix them following best practice.
- **Decision:**
  1. Segments are opened, parsed and closed at open time; reads go through a
     least-recently-used pool of at most `MAX_OPEN_SEGMENTS` (64) files, as
     libewf/libbfio bound theirs. A reopened file must still have the length
     it had when parsed.
  2. Before any chunk is used, the set must be whole and one acquisition:
     each header number equals the number its name stands for; numbers run
     from 1 without a gap; only the last segment ends with `done` and it does
     not end with `next`; every segment that records a set identifier (offset
     64 of a 1052-byte `volume`/`data` section, non-zero) records the same.
     Each failure names the file: the missing segment, the renamed one, or
     the one left over after `done`.
  3. A file not named like a segment (`.001`, `.E0A`, or three letters with no
     `?01` beside it and a header that disagrees, such as `.bin`) opens alone
     with the `E01_UNNAMED_SEGMENT` warning. A one-segment image whose header
     number is 0 is accepted, as before. A missing named file fails as such.
  4. The writer refuses an output whose `.E02` (either case) exists: readers
     stop at the first missing name, so segment 2 decides.
- **Rejected:** raising `RLIMIT_NOFILE` at start (needs a platform dependency
  and still fails past the hard limit; the pool removes the dependence);
  skipping a left-over segment with a warning (it may be the set's real tail
  with a damaged `done`; refusing and naming it is safer for evidence).
- **Evidence:** `tests/e01_segments.rs` now builds sets the way libewf lays
  them out (`volume` then `data`, `next`/`done`, one set identifier;
  `fuzz_support::build_e01_segment`) and has 14 tests: the D-139 four, a
  lower-case set, missing first/middle/last segments named, a left-over
  `.E13`, a foreign `.E05`, swapped `.E03`/`.E04`, a 259-segment set whose
  open handles stay within the pool, a 400-segment set imaged back to raw by a
  child under `ulimit -n 128` (fails with the pool cap raised past the set
  size), and `.001`/`.bin`/`.E0A` opening alone with the warning. Writer:
  `ewf_write::tests::d140_output_beside_an_old_second_segment_is_refused`.
  Not opened with libewf, EnCase or FTK Imager (not available).

## D-141. Multi-format banner and default scan of every signature (2026-12-14)

- **Context:** the owner asked that the banner say multi-format rather than
  `JPEG · PNG · PDF`, and that a scan without `--types` check every signature
  Lazare supports. D-137 had made DOCX, XLSX and `SQLite` opt-in to keep the
  old default byte-for-byte; the owner now overrides that default.
- **Decision:**
  1. `FileType::defaults()` and `ScanOptions::default()` are every registered
     type, in registry order: JPEG, PNG, PDF, DOCX, XLSX, `SQLite`. The CLI's
     `--types` default is the same six, so the help text and a library scan
     agree. `--types` still narrows the set exactly as before.
  2. The window banner's format row reads `multi-format`; the effective list
     stays visible under `Signatures` in the run configuration and in `lazare
     signatures`.
  3. Deleted-entry extension guessing does not use the full default set: DOCX
     and XLSX share the ZIP local-file header, so the first match would name an
     XLSX `.docx`. It uses the new `FileType::header_named()` (JPEG, PNG, PDF,
     `SQLite`), which keeps the previous classic behaviour and adds only the
     unambiguous `SQLite` magic.
- **Rejected:** keeping the three classic formats as the library default while
  only changing the CLI (a programmatic scan would disagree with the command
  line); guessing ZIP types from the header (wrong for XLSX and DOCX, D-137);
  listing all six in the banner (it would no longer fit the 58-column frame and
  would duplicate the run configuration).
- **Evidence:** the default run on `target/DeletedImage.raw` (261,628,416 B)
  still produces the pinned digest `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`:
  254 files, 10,543,163 B, the same as an explicit
  `--types jpeg,png,pdf,docx,xlsx,sqlite` run and as the pre-D-141 default, so
  the Part O gate thresholds did not move. `bench/images/mixed_fat32.img` is
  also unchanged (`0747b3fa0f81ef926188904dff71e1729211fd8b5d4170ee1066efc1bdd21b63`,
  20 files) for no `--types`, the six-type explicit list and the old
  three-type list. Tests: the defaults/all registry equality, the CLI default
  set, the `header_named` exclusion, the banner assertions, a default scan
  that carves every D-137 fixture with the right type, and an explicit
  `--types` scan that still excludes them; the H-47 prefix oracle now names
  its three classic corpus types instead of following the growing default.

## D-142. PPTX, MP4, ZIP and RAR carving (2026-12-15)

- **Context:** the owner asked for recovery of PPTX, MP4, ZIP and RAR files.
  PPTX and generic ZIP share the local-file header with DOCX and XLSX; MP4 has
  no magic at offset 0 and no footer; RAR has two unrelated on-disk formats.
  The labels must keep the meaning D-137 gave them: `verified` only when every
  byte that carries content was checked.
- **Decision:**
  1. **ZIP ownership.** One ZIP walker serves two profiles. The OOXML profile
     names the package from its main part (`ppt/presentation.xml`, slide show
     and template variants included) and is `verified` as before. The archive
     profile (`zip`) refuses any package an OOXML type owns, so the same bytes
     are never carved twice and `--types zip` never yields a `.docx`. A plain
     ZIP is `verified` only when every entry is stored or deflated, not
     encrypted, and its CRC-32 matches; otherwise it is `structural` with a
     note that counts the entries not checked. `FileType::all()` keeps the
     Office types before `zip`, so the metadata pass names a package by its
     content.
  2. **MP4 is never `verified`.** The analyzer starts at the `ftyp` box (the
     needle sits at +4, the new `header_offset()`), accepts video and audio
     brands and refuses still-image brands (HEIC, AVIF, CR3 and similar). It
     walks known top-level boxes to the end; a `moov` or `trak` whose children
     do not tile it exactly marks the file damaged. Validation checks that
     every sample of every track lies inside an `mdat` payload and that
     H.264/H.265 samples split into NAL units whose lengths end exactly on the
     sample; fragmented files (`moof`) are only walked. A pass gives
     `structural`, a failure `suspect`. A bit-flip stress against ffmpeg
     showed corrupted slices that pass both checks, so without a frame
     decoder the label would overstate the evidence.
  3. **RAR.** RAR 1.5–4.x blocks are checked with their header CRC-16 and
     RAR 5 headers with CRC-32; the walk ends at the end-of-archive block, or
     after the last file of an archive whose entries all predate RAR 2.9,
     which wrote no such block. Stored, unencrypted, unsplit files are checked
     with their data CRC-32: all checked gives `verified`, any compressed,
     encrypted or split file gives `structural`, a mismatch `suspect`. An
     archive whose headers are encrypted is skipped: nothing past its first
     block can be checked.
  4. **No MP4 or RAR repair.** A cut MP4 cannot get its sample tables back and
     a cut RAR has no directory to rebuild; `--repair` reports them as not
     repairable. PPTX and ZIP use the existing ZIP directory rebuild.
  5. **Defaults.** Following D-141 the four types join the default set. A JPEG
     or PNG found inside a complete ZIP, PPTX, RAR or MP4 is suppressed as
     nested unless `--keep-nested` is given.
- **Rejected:** decoding MP4 frames (needs a codec library; out of scope);
  RAR decompression to check packed files (a RAR decoder is a large, risky
  dependency for a forensic tool); treating every ZIP local header as a
  separate type guess (would split Office packages); carving `.mov` files
  that have no `ftyp` box (no anchor to find them).
- **Evidence:** every fixture in `tests/fixtures/make_d142.py` is carved byte
  for byte from random filler with the expected label; public RAR test
  archives (RAR 2.x to 5, solid, volumes, comments) carve exactly and the
  header-encrypted ones are skipped; generated MP4 variants (fast-start,
  `moov` last, H.265, fragmented, M4A, MPEG-4 Part 2, MOV, 3GP) carve exactly.
  Mutation stress: 200 ZIP/PPTX mutants gave no `verified` file that Python's
  `zipfile` rejected; after the MP4 cap no MP4 mutant is `verified`.
- **Known effect:** an MP4 longer than the default `--max-size` (64 MiB) is
  carved `partial` at that size; raise `--max-size` for video. The pinned
  default-scan digest of `DeletedImage.raw` (D-141) was not re-measured on
  this branch because the image is not available here.

## D-143. Review of d07c7f6: budgets, atomic outputs and release hygiene (2026-12-15)

- **Context:** an external review of commit `d07c7f6` reported thirteen
  findings (LZ-01…LZ-13). Each was checked on `main` before any change;
  LZ-01 and LZ-02 were reproduced with crafted images that made
  `info --max-memory 1M` abort on a 1.2 GB allocation, LZ-06 and LZ-10 from
  the CLI, the rest by reading the code.
- **Decision:**
  1. **Container metadata is charged before it is read (LZ-01, LZ-02, LZ-03).**
     `ContainerLimits::check_metadata` charges a VHD block allocation table,
     a VMDK embedded descriptor and the VMDK grain directories against
     `--max-memory` (or the container metadata limit) and honours the stop
     check. A VHD reads only the BAT entries its disk size needs. A VMDK
     embedded descriptor is capped at 1 MiB. `read_vec_at` uses
     `try_reserve_exact`, so an impossible length is an error, not an abort.
  2. **B-06 gap flags are reserved before they are built (LZ-04).** A whole
     extent is cached only when the budget covers it; otherwise a bounded
     window is reserved for the probe and dropped after it. Cache hits share
     the flags through `Arc` instead of cloning them.
  3. **A racing grain-table load is counted once (LZ-08).**
  4. **Every output is a private temporary file plus a rename (LZ-05, LZ-06,
     LZ-07).** Metadata-only results and the CSV report now use the same path
     as carved files and the JSON report, so a symlink at the target is
     replaced, not followed. `publish_file` (now in `util`) no longer removes
     the old file first on any platform: `std::fs::rename` replaces it
     atomically on Windows too. CSV text cells that start with `=`, `+`, `-`,
     `@`, tab or CR get a leading apostrophe and are quoted.
  5. **`ScanOptions::default()` has fragment recovery off (LZ-09)**, as the CLI
     and D-30 describe; library callers opt in.
  6. **Sizes are parsed exactly (LZ-10).** `parse_size` uses integer
     arithmetic, keeps fractional sizes and rejects values above `u64::MAX`
     instead of saturating to "no limit".
  7. **Test hooks are a non-default `test-hooks` feature (LZ-11).** The panic
     and write-failure seams and their environment variables are absent from
     release builds; `cargo test --all-features` runs the tests that need
     them, and `review_repro.py` X06 uses a separate hooks build while the new
     X06b checks that the release binary ignores the variable.
  8. **CI uses the pinned toolchain (LZ-12)**, the same pinned action as
     `release.yml`, and stale `0.0.2` strings and the `example.invalid`
     schema `$id` were corrected.
- **Not changed:** LZ-13 (`src/scan.rs` is over 9,500 lines). Splitting it is
  a pure refactor and CONTRIBUTING keeps refactors out of behaviour changes;
  it is left for a separate change.
- **Known effect:** a library caller that relied on the old default must set
  `fragment_recovery: true`. A size such as `--max-memory 30000000000000000000`
  is now an error. The Windows `.exe` in `dist/` was not rebuilt here.

## D-144. Review of ca288a5: report durability, gap-flag windows and dist checks (2026-12-15)

- **Context:** the updated review of `ca288a5` confirmed D-143 and reported
  four new Low findings (LZ-14…LZ-17), kept LZ-13 deferred and noted three
  Info residuals of LZ-11 and LZ-12. Each was checked on `ca288a5` before any
  change: LZ-14 by finding two `LAZARE_TEST_` strings in the committed
  `.exe` and none in the Linux binary, the others by reading the code.
- **Decision:**
  1. **Reports follow `--sync` (LZ-15).** The JSON, CSV and HTML reports are
     flushed before their rename under `each` and `batch`, and the report
     directory is flushed after the renames; `none` skips both, as it does
     for carved files. The library gains `write_json_with_sync` and
     `write_csv_with_sync`; `write_json` and `write_csv` keep the default.
  2. **Head windows of B-06 gap flags are cached (LZ-16).** When an extent is
     too large to cache whole, the window starts at a span-sized block
     boundary and covers two blocks, so every head in that block shares it.
     The last four windows stay cached and charged to the budget; the oldest
     is evicted first, and all of them before a new window is given up. A
     window cut short by the deadline is not cached. The per-head window
     held by a guard (D-143) remains the fallback.
  3. **The CSV formula check skips leading whitespace (LZ-17).** A cell whose
     first non-blank character is `=`, `+`, `-` or `@` is neutralised too.
  4. **Dist binaries are checked without running them (LZ-14).** The binary
     stores its commit as the marker `lazare-build-commit=<commit>`.
     `check_dist.sh` rejects any dist binary that contains `LAZARE_TEST_`,
     and an `.exe` it cannot run must carry the marker, name an ancestor of
     `HEAD` and have no source change since. Both dist binaries were rebuilt
     with MinGW installed on the build host.
  5. **Residuals of LZ-11 and LZ-12.** `FailingWriter` is compiled only with
     `test-hooks`; `release.yml` fails a release binary that contains the
     hooks; plain `cargo test` lists `panic_containment` as an ignored
     placeholder; the MSRV job pins `dtolnay/rust-toolchain` like the others.
- **Not changed:** LZ-13 (`src/scan.rs` is now about 9,900 lines). It stays a
  pure refactor for a separate change, as in D-143.
- **Known effect:** with `--sync none` the HTML report is no longer flushed
  before its rename. A binary built before D-144 fails the static dist check
  until it is rebuilt.

## D-145. Split `src/scan.rs` into stage modules (2026-12-16)

- **Context:** review finding LZ-13: `src/scan.rs` held the whole scan
  pipeline in one file of 9,864 lines (about 1,040 of them unit tests), which
  made cross-cutting changes such as the budget and output rules of LZ-04 and
  LZ-05 hard to review. D-143 and D-144 deferred it as a pure refactor.
- **Decision:** move the code along its existing seams, unchanged, into
  `src/scan/`: `options.rs` (`ScanOptions`, modes, default limits),
  `budget.rs` (time, work and memory budgets), `model.rs` (report types,
  `ToolInfo` and the build-commit marker), `plan.rs` (validation, extent plan,
  task list, worker pool), `candidates.rs` (header search, sessions),
  `carve.rs` and `repair.rs` (one candidate), `fragments/` (B-06:
  `mod.rs`, `gap.rs`, `joins.rs`, `head.rs`), `filter.rs` (post-filter),
  `output.rs` (writing, `--sync`, manifest), `metadata.rs` (deleted-metadata
  pass) and `summary.rs` (console). `scan.rs` keeps the orchestration
  (`run_scan`, `partial_report`), the shared pipeline types and the test
  hooks; its unit-test modules moved to `src/scan/tests/` under the same
  module names. Public items are re-exported, so every `lazare::scan::` path
  is unchanged; items shared between stages are `pub(super)` (or
  `pub(in crate::scan)` inside `fragments/`), and the rest stay private.
  The B-06 section comment, every doc comment and every function body moved
  verbatim; only visibility and the per-file module comment were added.
- **Consequences:** no behaviour change. The test list (691 tests, 681 run
  and 10 ignored) is identical before and after; the rustdoc index of
  `lazare::scan` is identical; the release binary built before and after
  produced identical carved files, CSV reports and JSON reports (apart from
  timings and the commit) on seven scans of the smoke FAT32 image and a mixed
  raw image (default, metadata, B-06, `--max-fragments 4`, `--repair`,
  `--min-score`/`--max-output`, small work limits). The dist binaries were
  rebuilt because `check_dist.sh` compares the source tree with their commit.


## D-146. Publish an RPM and stop committing `dist/` binaries (2026-12-16)

- **Context:** the owner asked for an RPM in the release and for `dist/` to be
  dropped now that releases ship binaries. Since H-04 and R2-04 the
  repository kept a Linux and a Windows binary in `dist/`, and
  `scripts/check_dist.sh` (CI and `scripts/gate.sh`) failed whenever `src/`
  had changed since their build commit. Every source change therefore needed
  a second commit of about 6 MB of rebuilt binaries (D-144, D-145), and the
  Windows `.exe` needed a MinGW toolchain on the build host. The release
  workflow already builds, smoke-tests, checksums and attests the binaries
  for six targets plus a `.deb`, so the committed copies were no longer the
  binaries anyone installs (`docs/INSTALL.md` said so). `docs/guide.md`
  (A-12) and the harness question Q6 (H-21) had recommended this removal.
- **Decision:**
  1. Remove `dist/` from the tree, delete `scripts/check_dist.sh`, its step in
     `scripts/gate.sh`, the two CI steps that ran the committed binaries and
     `dist/README.md` from the `check_status.py` run-id scan. The CI jobs
     *Linux musl packaged binary smoke* and *Windows packaged binary smoke*
     keep running the binaries they build from the checked-out source. `dist/`
     becomes a git-ignored output directory of `release.yml` and
     `package_release.py`. History is not rewritten; the old binaries stay
     reachable in git.
  2. The release job for `x86_64-unknown-linux-musl` also builds
     `lazare-<version>-1.x86_64.rpm` with `cargo-generate-rpm` 0.21.1
     (`[package.metadata.generate-rpm]` in `Cargo.toml`): the same static
     binary as the `.deb`, README and licence, no requirements (`auto-req`
     off, no `/bin/sh`), archive times from the release commit. The job
     installs it with `dnf` in `fedora:latest` and `rockylinux/rockylinux:9`
     containers, runs `--version` and a raw scan, and removes it. The publish
     job requires exactly one `.deb` and one `.rpm` and lists the RPM in
     `SHA256SUMS`, so it is attested like the other assets.
  3. The `lazare-build-commit=` marker (D-144) stays in the binary: it costs
     nothing and still lets anyone read the commit of a binary they cannot
     run.
- **Consequences:** a source change is one commit again, and building
  releases needs no local MinGW. CI no longer executes a Windows binary built
  outside CI; the Windows job still runs the `.exe` it builds. The RPM is not
  GPG-signed (no signing key is configured), like the `.deb`; the checksum and
  the build attestation are the integrity checks. Every release tagged after D-146
  carries an RPM. Historical records that name
  `dist/` (DECISIONS, PROGRESS, VALIDATION, the harness files, `guide.md`)
  are left as written.

## D-147. Production hygiene for CI, release, packaging and the tree (2026-12-16)

- **Context:** the owner asked for the review findings on `main` acbd68c to be
  fixed to production standard. CI jobs had no time limits or concurrency,
  ran the gate steps twice, built release binaries eight times per push,
  installed cargo-fuzz in 18 jobs and re-ran all of CI on the nightly
  schedule. Some actions were pinned by tag, the toolchain version was
  written in nine places and actionlint was downloaded unchecked. A tag
  could be published before CI passed, the x86_64 macOS binary was never
  run, and no SBOM was shipped. The crates.io package was 28.9 MB (limit
  10 MB) and `lazare-winio` was `publish = false`, so `lazare` could not be
  published. Fuzz fixture builders were compiled into release builds. About
  1.9 MB of archived review harnesses and a set of unreferenced logs and
  one-off scripts sat in the tree. Wall-clock ratio checks failed on loaded
  runners (X15 on 2dc8ddc).
- **Decision:**
  1. Every workflow job has `timeout-minutes`; CI and fuzz cancel superseded
     runs except on `main`. Actions are pinned by commit SHA, the Rust setup
     is one composite action that reads `rust-toolchain.toml`, test
     dependencies are another, and actionlint 1.7.12 is checked against its
     SHA-256. Dependabot proposes Cargo and Actions updates weekly.
  2. `scripts/gate.sh --ci` skips the steps CI already runs as jobs (fmt,
     clippy, tests, docs, actionlint, cargo-deny, MSRV, coverage, fuzz).
     cargo-audit is dropped in favour of cargo-deny's advisory check. The
     review reproduction uses the smoke FAT32 fixture when the bench image is
     missing. With `LAZARE_TIMING_ADVISORY=1` the X15 and X23 wall-clock
     checks print an advisory instead of failing; CI sets it, local runs do
     not.
  3. Fuzzing moves to `fuzz.yml` with a dated nightly and cargo-fuzz 0.13.2.
     New inputs go to `fuzz/corpus-cache/<target>` (git-ignored) and are
     carried between nightly runs with `actions/cache`; the checked-in seeds
     stay read-only. The five targets without seeds get seeds from the D-137
     and D-142 fixtures and the FAT32 and NTFS corpora.
  4. `release.yml` publishes only a commit with a successful `ci` run, runs
     the x86_64 macOS binary under Rosetta 2 and fails if Rosetta is missing,
     and attaches `lazare-<version>.spdx.json` (listed in `SHA256SUMS`,
     attested).
  5. `Cargo.toml` gets an `include` list (76 files), a description of every
     format and container, and `[workspace.lints]` (adding `cast_lossless`
     and `redundant_clone`, whose warnings are fixed). `lazare-winio` is
     publishable. `image::fuzz_support`, `scan::fuzz_fragment_join` and
     `scan::fuzz_png_crc_oracle` are built only for tests and the new
     `fuzzing` feature.
  6. The harness files, `docs/guide.md`, logs and baselines nothing cites and
     six one-off scripts are removed. Files in the H-32 evidence manifest and
     the scripts that produced them stay so the manifest still verifies.
  7. Test files are named after what they check, the ticket stays in the
     doc-comment, and the remaining `mod.rs` files use the `name.rs` layout.
  8. The crate docs state that the library has no stable API; the CLI and its
     JSON report are the supported interface.
- **Not done:** history is not rewritten (the 31 MB of old `dist/` binaries
  stay in git) because that changes every commit hash;
  it needs its own decision. The numeric-cast lints that can truncate
  (`cast_possible_truncation`, about 180 sites) stay staged, as H-34 planned.
  The edition stays 2021. cargo-auditable is not used because its support for
  the zigbuild targets is unverified; the SBOM covers the dependency list.
  Private vulnerability reporting must be switched on in the repository
  settings for the SECURITY.md channel to work.
- **Consequences:** one CI run per push costs fewer runner minutes and cannot
  hang; a release needs CI green first. The crate can be published once
  `lazare-winio` is published. Library callers that used `fuzz_support`
  must enable the `fuzzing` feature.

## D-148. Rewrite history without `dist/` (2026-12-16)

- **Context:** D-146 stopped committing prebuilt binaries but kept them in
  history: about 31 MB of the 69 MB repository were old `dist/lazare-*`
  binaries that every clone downloads. D-147 left the rewrite for a separate
  decision because it changes every commit hash. The owner decided to rewrite
  the history.
- **Decision:**
  1. Before the rewrite, every branch was saved in a git bundle outside the
     repository.
  2. `main` is fast-forwarded to the D-147 branch, then `git filter-repo
     --path dist/ --invert-paths` rewrites every branch; commit messages and
     records that cite old short hashes are mapped to the new ones. Branches
     are force-pushed.
- **Consequences:** clones are about 31 MB smaller. Every commit hash
  changes; existing clones and forks must re-clone. Large evidence tarballs in
  `bench/results/` stay in history (H-32).

## D-149. sha2 and md-5 0.11 together; Rust version policy (2026-12-16)

- **Context:** Dependabot opened separate pull requests for `sha2` 0.11 and
  `md-5` 0.11. Neither builds alone: `ewf_write::set_identifier` called
  `Sha256::new()` through `md5::Digest`, so one bump mixes `digest` 0.10 and
  0.11. `sha2` 0.11.1 and later declare `rust-version = "1.88"`. The owner
  asked for a Rust version policy that holds up in production.
- **Decision:**
  1. Bump both crates in one change and import `sha2::Digest` where `Sha256`
     is used.
  2. Two versions, two jobs. `rust-toolchain.toml` pins the newest stable
     release (now 1.100.1), which builds, tests, lints and ships every
     release binary; it moves to each new stable release in its own change.
     The MSRV (`rust-version`) is the oldest Rust that builds Lazare from
     source; it rises to 1.88 here and rises again only when a dependency or
     a language feature needs it, as D-02 prefers a higher MSRV to a
     held-back dependency. CI checks both.
  3. `clippy.toml` follows the MSRV, so clippy suggests only what the MSRV
     can compile. At 1.88 that meant 28 rewrites to `is_multiple_of` and
     `as_chunks`, made in the same change.
- **Consequences:** users building from source need Rust 1.88 or newer.
  `README`, `CONTRIBUTING`, `INSTALL`, `clippy.toml` and both manifests say
  1.88; the CI MSRV job reads `rust-version`. Release binaries are built with
  1.100.1. Records of earlier runs that cite 1.85 or 1.100.0 stay as they
  were.

## D-150. Repository cleanup and documentation refresh (2026-12-16)

- **Context:** after D-148 and D-149 the owner asked for a sweep of the
  repository for leftovers, for the documentation that no longer matched the
  code to be brought up to date (for example the README still said the RPM
  would come in a later release),
  and for the merged branches to be removed.
- **Decision:**
  1. Remove one-off scripts that only frozen records cite: `scripts/part_t/`
     (ten Part T prototypes), `scripts/benchmark_full.sh`,
     `scripts/lockbox_run.sh`, `bench/lockbox.py`,
     `scripts/fragment_profile.py`, `scripts/h17_gap_matrix.py`,
     `scripts/jpeg_splice_property.py`, `scripts/sigint_probe2.py` and
     `tests/fixtures/fixtures.py`. Their outputs that the evidence manifest
     hashes (`bench/lockbox.log`, `bench/results/*`) stay; the git history
     keeps the scripts. `.gitignore` drops the entries for the directories
     only those scripts wrote.
  2. Fix the scripts and configuration that had drifted: `scripts/fuzz.sh`
     and the gate's fuzz check use the nightly pinned in `fuzz.yml` and keep
     the committed seeds read-only (D-147); `scripts/coverage.sh` defaults to
     the 70 % floor that CI and the gate use; the gate's golden check runs
     when the generated images exist; `scripts/check-msrv.sh` checks the
     workspace; the bench image manifests store paths relative to the
     repository instead of a developer's home directory.
  3. Bring the user and reference documentation in line with the code and
     the release: the RPM and SBOM are part of 0.1.0; `--repair` covers
     DOCX, XLSX, PPTX and ZIP (in `--help` too); `docs/report.schema.json`
     gains `warnings[].count` (H-42) and `stats.cleanup_failed` (H-45), which
     reports already wrote but the schema rejected; `DEPENDENCIES.md` lists
     the locked versions, `md-5`, `rustix` and `mimalloc`, and only
     `cargo-deny`; the architecture, performance, UI, CFReDS and evidence
     pages name files and limits that exist now. Frozen records are not
     edited (D-146, D-147).
  4. `CHANGELOG.md` folds the D-149 changes into the 0.1.0 section.
  5. After the change is merged, branches whose content is already on `main`
     are deleted. Before anything is deleted, every ref is saved outside the
     repository.
- **Consequences:** the test count and option count are
  unchanged (66 options, 691 tests).


## D-151. `--metadata` follows `--max-size`; a partial carve at the end of its extent is flagged (2026-12-16)

- **Context:** a user scanned an NTFS image for a deleted 501,597,639-byte MP4
  with `--max-size 600M --max-truncated-size 600M --max-memory 8G`. The carve
  wrote a 314 MiB `partial` file. The file lives in four NTFS fragments, and a
  carve ends where its free extent ends. `--metadata` follows the run list and
  could have recovered it, but it produced nothing, and the only trace was
  "1 deleted metadata candidate(s) could not be parsed". Three causes stacked:
  1. the NTFS reader limited one data attribute to a constant 64 MiB
     (`max_data_bytes`) whatever `--max-size` said, and made the whole entry
     `unsupported` when the file was larger instead of keeping a prefix;
  2. the pass had four more size limits that disagreed (`max_bytes`,
     `max_size` capped at 512 MiB, `max_memory`, and a cumulative
     `max_total_bytes` that stopped the pass although each entry is freed
     before the next is read);
  3. the MP4 analyzer said "tracks index samples but the file has no mdat box"
     for a buffer cut inside `mdat`, which describes the buffer, not the file.

  Nothing told the user that a partial carve ended exactly at its extent
  end, which is the sign of a fragmented file.
- **Decision:**
  1. `MetadataLimits` has one per-entry bound, `max_entry_bytes`. The pass
     sets it to the smallest of `--max-size`, `--max-memory` minus the
     container cache, and `--max-output`, which is the bound the normal carve
     applies to one file. The five fields it replaces (`max_bytes`,
     `max_size`, `max_data_bytes`, `max_total_bytes`, `max_memory`) are
     removed, a break of the library API that the two fuzz targets absorb.
  2. An entry above the bound is clipped, not dropped. The readers keep the
     first `max_entry_bytes` bytes, add the note `truncated_by_limits` and
     record the declared size in `DeletedEntry::clipped_from`. The row is
     `partial` with `validity_reason: truncated_by_limits`; `size` is the
     declared size and `carved_size` the bytes written. FAT32 and exFAT clip
     the same way instead of skipping an entry above `--max-size` unread.
  3. Each clipped file gets a named warning with its name, the MFT record or
     directory-entry offset, the declared size and the flag to raise:
     `METADATA_TRUNCATED_BY_LIMITS` (new) for `--max-size` and `--max-output`,
     `METADATA_MEMORY_LIMIT` (kept) for `--max-memory`, whose meaning changes
     from "the pass stopped at a total" to "an entry was shortened". Both are
     exit-3 codes. A pass lists at most 32 per code; the `METADATA` summary
     counts all of them. A clipped entry is not subject to
     `--max-truncated-size` (amended after review, see below). A deleted file
     that is truncated in the image itself and is larger than that limit
     produces the existing `TRUNCATED_TOO_LARGE`, now naming the file, and is
     no longer also counted as a parse failure.
  4. The cumulative total is removed. The pass holds one entry at a time, so
     its peak is one buffer of at most `max_entry_bytes` plus the validator's
     own working memory. There is no streaming analyzer: an entry is
     materialised whole, so raising `--max-size` raises the peak by the same
     amount, bounded by `--max-memory`.
  5. A metadata row that extends a carved row at the same offset (the carved
     bytes are an exact prefix of the metadata row) stays a separate row, and
     both are annotated: `extends_seq_N` on the new row and `extended_by_seq_M`
     on the carved one. The carve records what was found at the sector, the
     metadata row what the file system says the file is; neither is rewritten.
  6. A clipped entry is identified by its prefix hash and declared size, and
     never by the prefix alone. Two deleted files that start alike are two
     files, and the long one must not vanish behind the short one.
  7. The scan reports `PARTIAL_AT_EXTENT_END` when a `partial` carve was read
     to the end of its free extent and `--metadata` did not run. It is an
     informational warning outside the exit-3 set, so default exit codes do not
     move; `src/ui/hint.rs` handles fatal errors only and is not used. It is
     silent in `--mode raw` and without a volume, and it fires only when the
     analyzer consumed the carve to the extent end, so it does not cover, for
     example, a PNG whose decode stopped before `IEND`.
  8. The MP4 analyzer no longer reports a missing `mdat` when the walk ended
     inside an `mdat` or `moof` box. A file with no `moov` whose `mdat` is cut
     is still rejected.
- **Consequences:**
  - Exit codes: FAT32 and exFAT entries above `--max-size` were skipped with
    no warning (exit 0). Under the default `--max-size 64M` each now costs a
    read of up to 64 MiB and exits 3, as NTFS entries above the old 64 MiB
    constant already did.
  - The report only gains: two codes (`METADATA_TRUNCATED_BY_LIMITS`,
    `PARTIAL_AT_EXTENT_END`) and three `metadata_notes` values
    (`truncated_by_limits`, `extends_seq_N`, `extended_by_seq_M`).
    `warnings[].code` is free text and `metadata_notes` is a list of strings
    in `docs/report.schema.json`, so the schema is unchanged. The golden gate
    compares output hash sets and accepts exit 0 or 3, so the hint cannot
    move it; the D0 images need root and were not rebuilt for this change.
  - The real case: with the user's command plus `--metadata` the recovered
    file is 501,597,639 bytes, the first 498,073,600 identical to the original
    and the last 3,524,039 zero, which is what `icat` returns for inode 49
    because the file's initialised size ends there. It is labelled `partial`
    (`uninitialized_tail`). The carved row carries `extended_by_seq_2`, and the
    metadata row `extends_seq_1`. Without `--metadata` the hint appears and the
    exit code is 0. With default limits `--metadata` names the file and exits 3.
  - B-06 fragment recovery cannot recover this file: it has four fragments and
    the gaps are other files' data, not filler (D-152 extends B-06 to the
    other formats, with the same limit).
  - Tests: nine integration tests in `tests/metadata.rs` (seven fail on the
    build before this change; two are controls that pass on both) and unit
    tests in `src/scan/tests/metadata_limits.rs` and `src/signatures/mp4.rs`.
- **Amendment after review (2026-12-17):** the first version let
  `--max-truncated-size` drop a clipped entry. With the defaults
  (`--max-size 64M`, `--max-truncated-size 16M`) the readable front of a
  clipped video or archive is longer than 16 MiB, so the file this decision
  was made for was still dropped after a 64 MiB read, while the CHANGELOG
  said it was kept. A clipped entry is now kept whatever
  `--max-truncated-size` says: it is bounded by `--max-size`, the memory left
  and `--max-output` already, and it is the file system's own file, not a
  guess at where a file ends. `--max-truncated-size` still applies to a
  deleted file truncated in the image and to every carve. A clipped entry
  that `--max-output` stops is reported by `OUTPUT_LIMIT` only and is not
  counted or named as clipped. Tests: `d151_clipped_entry_is_kept_at_the_default_limit_ratio`
  and `d151_entry_stopped_by_max_output_is_not_counted_as_clipped` fail on the
  first version; `d151_too_large_truncated_warning_names_the_deleted_file`
  now uses a file truncated in the image.

## D-152. B-06 fragment recovery for every supported type (2026-12-16)

- **Context:** `FileType::supports_fragment_join` was true for JPEG, PNG and PDF
  only (D-127, H-29). D-137 recorded "No B-06 fragment join" for DOCX, XLSX
  and SQLite when it added them, and PPTX, ZIP, MP4 and RAR (D-142) had none
  either. A split file of those types was carved as a truncated prefix. The owner
  asked for the remaining types. They have no footer in common, and for some
  (SQLite, MP4, and ZIP or RAR with entries that are not stored or deflated)
  the validator cannot prove a stitch the way a decode proves a JPEG, so the
  work is as much about what B-06 must refuse as about what it can join.
- **Decision:**
  1. All ten types support the join. `supports_fragment_join` is an exhaustive
     `match`, so a new type has to be decided there. A `JoinProfile` per type
     (`src/scan/fragments/kinds.rs`) says how the end of a split file is
     found, which carve is a valid head, what a stitch has to show before it is
     written, and whether a second stitch that also passes is checked for.
     JPEG, PNG and PDF keep their profile and their behaviour.
  2. **ZIP, DOCX, XLSX, PPTX:** the end is the end-of-central-directory
     record (`PK\x05\x06`, a classic single-disk record, comment included).
     The stitch must be `verified`: the CRC-32 of every entry matches.
  3. **RAR:** the end is a plain end-of-archive block (RAR 4 after a CRC-16,
     RAR 5 after a CRC-32) whose header CRC is right. The stitch must be
     `verified`, which for RAR means every entry is stored and its CRC-32
     matches.
  4. **SQLite:** the head declares the length, `page_size * page_count`, so
     the geometry has one parameter. Every cluster of the gap must be filler or
     start another file. The stitch must pass the page walk and, in addition,
     both pages that touch the junction must be b-tree pages or freelist
     trunks (`junction_checked`, `Proof::JunctionPages`). The walk reads
     b-tree pages, overflow links and the freelist, but not overflow payloads,
     freelist leaves, pointer-map pages or unused space in a page. A
     sweep over every cut of the two D-137 databases, with one cluster of the
     tail missing, showed 23 stitches, all of the auto-vacuum database, that
     passed the walk, were labelled `verified` and were wrong: the gap or a
     skipped cluster fell inside overflow pages. With the junction rule the
     same sweep produced none.
  5. **MP4:** the end is the `moov` box when the index is last (the box must
     begin with `mvhd`), and when the index is first and the head holds
     both `moov` and `mdat`, the end of the last top-level box it can read.
     MP4 has no checksum and Lazare does not decode video, so a stitch is
     never `verified`. It is written as `structural` and only when
     (`Proof::NalAfterJunction`) the validator walked every H.264/H.265 sample
     as an exact sequence of NAL units, every cluster of the gap is explained
     (filler or another file's header), and the last walked video sample starts
     at or after the junction, so that bytes behind the junction were checked.
  6. A second stitch of a SQLite or MP4 head that also passes, with other
     bytes, cannot be told from the first: the best ranked is written as
     `suspect` with every alternative in `join_alternatives` and the check
     `sqlite_join_ambiguous` or `mp4_join_ambiguous`, as H-30 does for PNG.
     The row says what proved a stitch in `join.method`: `sqlite_page_walk` or
     `mp4_nal_walk`.
  7. The valid-head rule depends on the type. A JPEG, PNG or PDF carve is a
     head unless it decodes. A carve of another type that is `structural` is as
     valid as its format goes, is never replaced by a stitch, and is probed
     only when a cluster inside it starts with filler or, for SQLite and MP4
     whose analyzers call a carve complete from its header alone, with another
     file's header.
  8. The footer search runs only for types that have a head to join, accepts
     a footer longer than a few bytes in the chunk where it starts, and reads
     the rest of the record from the image. Tail plausibility now also knows
     the SQLite, RAR and MP4 signatures, so a tail that starts with one of
     them is refused (the ZIP local header is left out: a tail may begin with
     one).
  9. `--verified-only` is applied again after B-06, so a stitch that is not
     `verified` (every MP4 stitch, every `suspect` one) is withheld and counted
     in `skipped_verified_only`.
  10. `join.method` in `docs/report.schema.json` is an enum of
      `png_chunk_crc`, `sqlite_page_walk` and `mp4_nal_walk`; the report only
      gains values.
- **Consequences:**
  - What a stitch proves, by type. ZIP family and RAR: every entry's CRC-32.
    SQLite: every page is accounted for once and the pages next to the
    junction parsed; bytes the walk never reads (overflow payloads, freelist
    leaves, pointer-map pages, unused page space) are not proven, in a stitch
    as in any carve. MP4: the structure and the NAL units of every video sample;
    audio samples and other data are not checked.
  - Measured on the test fixtures, cutting each file at every cluster boundary
    that has data on both sides and leaving three clusters of zeros between
    the pieces: stitched exactly in 7 of 7 cuts of a deflated ZIP, 12 of 12
    and 75 of 75 of two DOCX files, 27 of 27 of an XLSX, 55 of 55 of a PPTX,
    8 of 8 and 7 of 7 of a RAR 4 and a RAR 5 archive, 145 of 149 of a SQLite
    database made of b-tree pages (the four misses are in its first 2 KiB),
    28 of 33 and 17 of 24 of two MP4 files, 10 of 131 and 3 of 93 of the two
    D-137 databases, which are mostly overflow pages and so rarely have b-tree
    pages on both sides of a junction. Nothing is stitched for a ZIP with a
    bzip2 entry or a RAR with compressed entries, which the validator cannot
    check. No stitch was ever wrong, and with one cluster of the tail missing
    none was written, in the 1,253 scans of the full sweep
    (`d152_every_cut_of_every_fixture_is_precise`): every cut of every
    fixture, with the tail whole and with its first cluster missing.
  - Limits, stated so they are not found by surprise. B-06 joins two fragments
    that lie in one extent and are separated by at most `--max-gap` clusters of
    filler or another file's first cluster; it tries at most 32 joins per head,
    so two files interleaved in several pieces are mostly out of reach. A
    cluster of a file that looks like filler (zeros, at most eight distinct
    bytes, a short repeated pattern) is taken for filler. An MP4 with its index
    first is assumed to end with the last box that its head reads, so a
    trailing box is lost from a stitch. An interior entry that the carver found
    as its own row (for example a ZIP local header inside the tail) is not
    suppressed after a stitch, because nested suppression runs before B-06.
  - Behaviour changes: B-06 now acts on the seven new types when
    `--fragment-recovery` is given; it was a no-op for them. `--verified-only`
    now also withholds stitches. Tail plausibility changes the ranking of JPEG,
    PNG and PDF joins whose tail starts with a SQLite, RAR or MP4 signature.
  - B-06 cannot recover the file of D-151: it has four fragments and the gaps
    are other files' data.
  - Tests: `tests/fragment_kinds.rs` (20 integration tests, one ignored full
    sweep), unit tests in `src/scan/tests/fragment_kinds.rs`,
    `src/scan/fragments/ambiguity_tests.rs` and the signature modules, and a
    new fixture, `tests/fixtures/d152_btree.sqlite` (`make_d152.py`). The
    D-137 fixtures were left as they are.
  - Library API: `FileType::supports_fragment_join` returns true for every
    type.
  - Fuzzing: `fuzz_fragment_join` calls `try_fragment_join` for every type
    (that function does not consult `supports_fragment_join`), so the stitch
    check `accepts_stitch`, with `sqlite::junction_checked` and
    `mp4::last_video_sample_start`, is within its reach, but only for inputs
    that get past the analyzer and the deep validation. The footer helpers
    (`zip::eocd_len`, `rar::is_end_block`, `footer_end`) are reached by the
    footer scan, which no fuzz target drives. A fuzz run was not available
    when this was written (`cargo-fuzz` is not installed here), so hostile
    bytes reach the new helpers only through unit tests:
    `d152_eocd_len_never_panics`, `d152_junction_check_never_panics`,
    `d152_join_helpers_never_panic` and the older `*_garbage_never_panics`.
- **Alternatives considered:**
  - Write MP4 stitches as `verified`: rejected, nothing decodes the video.
  - Trust the SQLite page walk alone, as for a carve: rejected after the sweep
    above, because a carve assumes contiguity and a stitch tests it.
  - Cross-check the pointer-map pages of an auto-vacuum database: it fixes the
    class and parent of each page, which the walk already derives, and says
    nothing of an overflow payload, so it would not have removed a single
    wrong stitch of the sweep.
  - Suppress rows nested in a stitch: left for a later change; it would also
    apply to the JPEG, PNG and PDF stitches of D-127.
- **Amendment after review (2026-12-17):**
  - The SQLite junction check keeps a second page map (pages whose content was
    parsed). The first version kept it for every validation and charged both
    maps to `--max-validator-memory`, which halved the largest database that
    plain validation accepts. Plain validation now keeps one map, as before
    D-152; only the junction check keeps and pays for two.
  - When the first new stitch of an ambiguity-checked head was not among the
    recorded solutions (its bytes had been emitted for another head when it
    was found, so a worse explained stitch became the result), the row's
    `join` described another stitch than its bytes. The row now carries the
    evidence of its own stitch, and that stitch is listed in
    `join_alternatives`, so the row is `suspect`.
  - DOCX, XLSX, PPTX and ZIP share one footer search (`footer_family`); the
    end-of-central-directory scan ran once per type. The length a SQLite or
    MP4 head declares is read once per head instead of twice.
  - Footers found by several needles in one chunk (RAR) are taken in image
    order, so when the bound is reached the first footers are the ones kept.
  - `fuzz_fragment_join` also runs `fuzz_fragment_footers`: the footer
    search with every footer reader, and the declared lengths. Before, no
    fuzz target reached those readers.

## D-153. `--metadata-history`: deleted NTFS files from `$LogFile`, `$UsnJrnl` and Volume Shadow Copies (2026-12-17, experimental branch)

- **Context:** `--metadata` reads deleted `$MFT` records. When a new file takes
  a freed record, its old runlist is gone from `$MFT` and the deleted file can
  only be carved, which for a fragmented file gives a prefix. NTFS keeps older
  copies of records in three places: `$LogFile` (the redo and undo data of
  recent `$MFT` changes, including the whole record image logged when a
  record is freed), the `$MFT` of each Volume Shadow Copy snapshot, and
  `$UsnJrnl:$J` (names, references and reasons, but no runlists). The owner
  asked for this direction to be tried on its own branch
  (`exp/ntfs-journal-vss-metadata`) and measured.
- **Decision:**
  1. A new opt-in flag, `--metadata-history logfile,usn,vss|all`, which needs
     `--metadata`. It sets `MetadataLimits::history` (`HistorySources`). A
     default scan and `--metadata` alone do not read any of the three.
  2. `$LogFile` (`src/fs/ntfs/logfile.rs`): restart pages give the log page
     size; record pages are fixed up (a torn page is counted and skipped) and
     walked by `next_record_offset`, records that span pages included. Client
     records whose target, VCN and cluster index name an `$MFT` record within
     `$MFT` are kept (bounded by operation count and redo+undo bytes). The
     replay keeps, per record, (a) the undo image of
     `DeallocateFileRecordSegment` when it is a whole record image, (b) the
     image of `InitializeFileRecordSegment` followed forward through
     `CreateAttribute`, `DeleteAttribute`, `UpdateResidentValue`,
     `UpdateMappingPairs` and `SetNewAttributeSizes`, and (c) a freed image
     taken backward through the same operations with their undo data, which
     restores a runlist that was cut before the record was freed. Of each
     chain the version whose runlist covers the most of `$DATA` is kept.
     Operations are trusted to address `$MFT` only under a target attribute
     that a whole record image was logged against.
  3. Shadow copies (`src/fs/ntfs/vss.rs`): the volume header at 0x1E00, the
     catalog (type 2 and 3 entries) and the block lists (copy, forwarder,
     overlay with its sector bitmap, not-used) are read as libvshadow
     describes them, bounded by catalog blocks, stores and descriptors and
     without following a loop. A snapshot is read through its own store, then
     the newer stores, then the current volume. Its `$MFT` is scanned with the
     ordinary record reader, records in use included (records 0-23 are
     skipped); an entry's pieces are mapped to where the snapshot's bytes are
     now, so a file overwritten after the snapshot is read as it was.
  4. `$UsnJrnl` (`src/fs/ntfs/usn.rs`): `$UsnJrnl` is found under `$Extend`
     through its `$I30` index root or, when the root does not name it (the
     entries are in an index allocation), as the record in use among the
     first 4096 whose `$FILE_NAME` is `$UsnJrnl` under `$Extend`. A volume
     without it has its change journal off, which the summary says and which
     is not a warning. The newest `max_work_bytes` of `$J` are read. V2 and V3 records give, per record number and sequence, the
     name and whether a deletion was seen. It names unnamed history entries
     (`usn_name`), adds `usn_delete_seen`, and counts deletions for which no
     source found a runlist.
  5. An entry from history is skipped when the record is in use now with the
     same sequence number (it is today's file) and when a piece list was
     already emitted. A `$LogFile` entry is checked against today's `$Bitmap`
     like any deleted record; a shadow-copy entry is not (its bytes are the
     snapshot's) and carries `vss_snapshot_copy`. A `$LogFile` image is
     "detached": its extension records and parent are not read
     (`attribute_list_unresolved`), and it has no record offset.
  6. Rows keep `source: metadata`; `metadata_source` is `ntfs_logfile` or
     `ntfs_vss`; a `history_source` check is added; the notes are
     `logfile_dealloc_image`, `logfile_replayed_image`,
     `logfile_attribute_only`, `vss_snapshot_copy`, `mft_record_reused`,
     `usn_delete_seen` and `usn_name`. As for every metadata row, nothing
     here makes a row `verified`. Names are reported, never used as paths.
  7. One `METADATA_HISTORY` warning counts what each source read and added;
     `METADATA_HISTORY_LIMIT` and `METADATA_HISTORY_UNREADABLE` (exit 3) say
     that a bound was reached or a source could not be read. The report's
     `options.metadata_history` lists the sources; no field was renamed.
  8. Bounds: the `$LogFile` read and the `$UsnJrnl` tail are each at most
     `max_work_bytes` (64 MiB by default); operations, record images, stores
     (16), catalog blocks (64) and descriptors are capped; entries share
     `max_entries` with the ordinary scan.
- **Evaluation:** no Windows-written image was available here (installing
  ntfs-3g or running a Windows CI job was left for the owner to approve), so
  `scripts/ntfs_history_fixture.py` builds NTFS images with fragmented PNG
  and JPEG files, a `$LogFile`, a `$UsnJrnl:$J` and a shadow copy store, and
  `scripts/ntfs_history_eval.py` compares `--metadata` with
  `--metadata --metadata-history all`. The script follows the same reading of
  the formats as the code, so it shows that the code does what that reading
  says, not that Windows writes what it says. Results (deleted files
  recovered whole, base / history):

  | Image | Deleted | `--metadata` | `+ history` |
  |---|---|---|---|
  | records not reused | 16 | 16 | 16 (no duplicates) |
  | reused, whole log | 16 | 0 | 14 (2 overwritten by new files) |
  | reused, half overwritten | 16 | 0 | 6 (10 overwritten) |
  | shadow copy, log wrapped, half overwritten | 16 | 0 | 16 |
  | log wrapped (8 delete-only, 4 nothing) | 16 | 0 | 10 |
  | 256 MiB, 120 deleted | 120 | 0 | 59 (61 overwritten) |

  Every deleted file whose bytes were still on the volume, or in the shadow
  copy, came back whole once there was a log record or snapshot of it. No
  row was wrong: no live file was reported as deleted, and no row whose bytes
  differ from the original was `structural`. Overwritten files gave `partial`
  or `suspect` rows, or none. History added at most 0.16 s of wall time and
  6 MiB of peak memory on these images (64 to 256 MiB, 2 MiB `$LogFile`); a
  full 64 MiB `$LogFile` was not timed.
- **Found on the way (not changed here):**
  - A deleted NTFS record is kept only when its first bytes name a type in
    `FileType::header_named()`, which leaves out the ZIP family (D-137), so
    `--metadata` does not recover deleted ZIP, DOCX, XLSX or PPTX files from
    `$MFT`. The fixture uses PNG and JPEG for that reason. Fixed in D-154.
  - `overwritten_clusters` tests only the first cluster of each run against
    `$Bitmap`; a new file inside a run is not counted. Validation still
    labelled those rows `partial` or `suspect` in the evaluation.
- **Tests:** unit tests in `src/fs/ntfs/logfile_tests.rs` (8),
  `src/fs/ntfs/vss_tests.rs` (6), `usn.rs` (2), `history.rs` (1) and
  `history_parsers_return_on_hostile_bytes`; `tests/metadata_history.rs` (8)
  on `tests/fixtures/d153_ntfs_history.img.gz` (8 MiB image, 82 KB gzipped,
  from the fixture script's `tiny` scenario). Fuzzing: the `ntfs_history`
  target feeds the same bytes to the log parser and replay, the shadow-copy
  reader and the journal index; `cargo-fuzz` is not installed here, so it was
  built but not run.
- **Alternatives considered:**
  - Replay the whole log as ntfs-3g's `ntfsrecover` does, including index
    and bitmap operations: more than recovery needs, and a wrong replay of an
    index could only add wrong names.
  - Make history part of `--metadata`: rejected, it reads up to two more
    64 MiB areas and its rows rest on a reading of formats that is not
    checked against Windows yet.
  - Read shadow copies through their own `$Bitmap`: the snapshot's bitmap
    says what was allocated then, not whether the bytes survive now; the
    snapshot view already returns the old bytes.

## D-154. Deleted ZIP-family files are kept by the metadata pass (2026-12-17)

- **Context:** D-153's evaluation found that `--metadata` never recovered a
  deleted ZIP, DOCX, XLSX or PPTX file from an NTFS `$MFT` record. The record
  scan kept an entry only when its first bytes matched a type in
  `FileType::header_named()`, which D-141 limited to the types whose header
  names one format, so the shared ZIP local-file header was left out. The
  FAT32 and exFAT directory walks used the same filter. The owner chose to fix
  this before testing on Windows-written images.
- **Decision:**
  1. The filter asks only whether the data starts like a supported file:
     the new `FileType::head_is_known()` checks every type in
     `FileType::all()`, the ZIP header included. NTFS records (live `$MFT`,
     `$LogFile` and shadow-copy images), FAT32 entries and exFAT entry sets
     all use it.
  2. Which type a ZIP head is stays the metadata pass's decision from the
     content (D-142): the Office analyzers run before the plain `zip` one,
     and only types in `--types` are tried. `header_named()` is unchanged.
  3. No report field changes; a deleted ZIP-family file gets the same row,
     notes and validity as any other deleted file.
- **Evidence:** on the evaluation images built by
  `scripts/ntfs_history_fixture.py` (16 deleted, fragmented files of DOCX,
  XLSX, PPTX, ZIP, PNG and JPEG, 3 of each ZIP-family type):

  | Scenario | Deleted | Before | After | After, `--metadata-history all` |
  | --- | --- | --- | --- | --- |
  | `z0`: records not reused | 16 | 4 | 16 | 16 |
  | `z1`: records reused, whole log | 16 | 0 | 0 | 16 (4 before) |

  Every recovered file has its exact SHA-256 and the type of its content
  (`docx`, `xlsx`, `pptx`, `zip`). No live file was reported as deleted and
  no history row was `verified`. The `s0` to `s4` and `big` results of D-153
  do not change (those images have no ZIP-family files). The images are
  synthetic, as in D-153.
- **Tests:** `d154_a_zip_head_is_a_known_head` (unit);
  `d154_fat_deleted_office_and_zip_files_are_recovered_and_named_by_content`
  (`tests/metadata.rs`);
  `d154_deleted_office_and_zip_files_are_recovered_from_exfat_entries`
  (`tests/exfat.rs`); `d154_plain_metadata_recovers_a_deleted_zip_from_its_mft_record`
  and `d154_history_recovers_every_deleted_office_and_zip_file_by_content`
  (`tests/metadata_history.rs`, on `tests/fixtures/d154_ntfs_zip_family.img.gz`,
  the fixture script's `ztiny` scenario, 8 MiB image, 127 KB gzipped). Each
  of these fails without the change.
- **Alternatives considered:**
  - Name ZIP-family heads from the record's file name extension: a name is
    a claim, not content, and D-137 already rejected naming from the header.
  - Add only `FileType::Zip` to `header_named()`: its callers would then name
    every Office file `.zip`.

## D-155. Experimental probabilistic reassembly of JPEG and PNG fragments (2026-12-17)

- **Context:** B-06 (D-127, D-131, D-152) joins a split file when the end of
  the file can be found and a deep check proves the stitch. For JPEG this
  means two fragments, a footer, and a gap made of filler or short enough to
  enumerate. Measured on synthetic FAT32 volumes (4 KiB clusters, random
  filler, see Consequences), B-06 joined a two-piece baseline JPEG only when
  the gap was at most three clusters, and no progressive JPEG and no JPEG in
  three or more pieces. A PNG in more pieces is joined only by its chunk CRCs
  with `--max-fragments`. The owner asked for an experiment in the style of
  Pal and Memon's sequential hypothesis testing and SmartCarving: choose each
  next cluster by how well the image continues across the cluster boundary,
  allow other files' data between the pieces, and keep the result `suspect`
  unless a checksum proves it.
- **Decision:**
  1. A new opt-in flag, `--image-reassembly`, requires `--fragment-recovery`
     and runs after B-06 over the JPEG and PNG heads B-06 did not join. The
     default scan, and a scan with `--fragment-recovery` alone, are unchanged.
     The code is `src/scan/prob_images.rs` with one incremental decoder per
     type (`prob_images/jpeg.rs`, `prob_images/png.rs`).
  2. Each decoder takes one cluster at a time, can be snapshotted and
     restored, and returns a score for the cluster: `Invalid` (the bytes cannot
     continue this file), `More(score)` or `End`. The JPEG decoder is its own
     Huffman decoder for baseline and progressive scans (restart markers
     included). Its score is the mean absolute difference between the pixels
     on both sides of every block edge that the cluster completed, normalised
     by a running mean of the same image so that a busy picture is not
     penalised (for progressive JPEG the statistics are reset at each scan).
     The PNG decoder inflates the IDAT stream with `miniz_oxide`, checks every
     completed chunk's CRC-32 (a matching CRC is a proof, score 0), and scores
     the byte difference between each filtered row and the row above it.
     The cost of a cluster is `(sum + 2) / (n + 2)`, which pulls a score made
     of few edges toward neutral; the first cluster of a component is neutral.
     A cluster of one repeated byte is `Invalid` without decoding, because a
     zeroed cluster decodes as a flat picture.
  3. The search keeps the contiguous next cluster when its cost is at most
     1.2. Otherwise it scores the clusters `k = 0 ..= --max-gap` after the
     current end, keeps those of cost at most 3.0 and takes the cheapest,
     preferring the nearest within 0.15 of it. A choice whose runner-up costs
     less than 1.25 times as much is counted as ambiguous. A dead end
     (`Invalid` everywhere, or nothing below 3.0) backtracks to the latest
     choices: each keeps its rollback point for six later choices, contiguous
     clusters only within the last eight, and at most 64 backtracks per head.
  4. A JPEG result is written only when it has at least two fragments, its
     costliest jump to a new fragment is at most 1.2, and its bytes decode in
     the deep validator (`verified`, or `structural` for a progressive file,
     which that validator does not decode). It is always `suspect`, because
     nothing proves the order. A PNG result is written only when the deep
     validator calls it `verified`, which means every chunk CRC matched; it is
     then `verified`. A head whose carve already decodes is not tried.
  5. Rows carry `join.method` `jpeg_boundary_match` or `png_boundary_match`,
     the fragments, `checks` (clusters fed), `alternatives` (ambiguous
     choices) and a note: `D-155 reassembled N fragments by boundary
     continuity (decisions, ambiguous, backtracks, costliest jump)`.
  6. Budgets: `--frag-time-limit` for the whole pass, `--max-frag-candidates
     x 64` clusters fed per head, `--max-gap`, `--max-size`, and a memory
     reservation of three times the decoder's size, capped by
     `--max-validator-memory` and charged to `--max-memory`. Rollback points
     are dropped oldest first to stay inside it. Hitting a budget adds the
     warning `IMAGE_REASSEMBLY_LIMIT`. A panic in a decoder is caught and
     reported as an internal error for that head.
  7. `fuzz_image_reassembly` runs both decoders and the search over arbitrary
     input cut into 512-byte clusters; seeds are split images.
- **Consequences:**
  - Measured with the harness in the experiment folder (synthetic FAT32
    volumes; each image cut into 1, 2, 3, 4 or 6 pieces with 1 to 8 clusters of
    random bytes, ASCII text or another image's data between them, plus pairs
    of images interleaved piece by piece). The thresholds were tuned on a
    development set of 630 cases (50 images, including the 20 of
    `bench/corpus`) and then measured once on 774 new cases (60 new pictures,
    other seeds):

    | held-out set | B-06 recall | D-155 recall | D-155 wrong joins |
    |---|---|---|---|
    | baseline JPEG | 29/289 | 287/289 | 0/267 |
    | progressive JPEG | 20/273 | 270/273 | 2/252 |
    | PNG | 183/260 | 260/260 | 0/240 |

    On the development set: baseline JPEG 212/239 (B-06 24), progressive
    151/157 (B-06 12), PNG 257/259 (B-06 172), one wrong join. Every wrong
    join is a progressive JPEG with ASCII text in the gaps and two or more
    ambiguous choices, labelled `suspect`. No wrong join was `verified`.
  - The development misses are mostly `bench/corpus` JPEGs whose gaps hold
    another JPEG's entropy-coded data, which decodes as plausibly as the right
    cluster; the gate then withholds the result rather than writing a wrong
    one.
  - Per scan of these small volumes the median time went from 0.008 s to
    0.036 s (p95 0.065 s to 0.085 s); peak RSS stayed at about 35 MiB.
  - Synthetic pictures are smoother than many photographs, so these figures
    are an upper bound for real evidence until measured on camera images.
  - Not handled: fragments stored out of order (the search only moves
    forward), interlaced PNG beyond what CRCs prove, arithmetic-coded and
    lossless JPEG, and JPEGs whose first fragment is shorter than the headers.
- **Alternatives considered:**
  - Label JPEG results `verified` when the stitched file decodes: rejected; a
    wrong cluster of entropy data usually decodes too.
  - Greedy search without backtracking: it followed the file's own later
    cluster past a gap and failed at the end; backtracking over the last six
    choices recovered most of those cases.
  - Drop progressive results with two or more ambiguous choices: it removes
    the three wrong joins seen but also 20 of 250 correct ones on the held-out
    set. Left to the owner, since the rows are already `suspect`.

## D-156. Index-guided reassembly of MP4, ZIP-family and SQLite files (`--index-reassembly`, experimental) (2026-12-17)

- **Numbering:** this was D-153 on its experimental branch
  (`exp/index-guided-reassembly`); D-153 went to `--metadata-history`, which
  reached main first, so it is D-156 here. Test names follow (`d156_*`).

- **Context:** B-06 (D-127, D-152) joins a head to one tail across a gap it
  can bound, so a file split into three or more pieces, or with other files'
  data between its pieces, is carved as a truncated prefix. Three of Lazare's
  formats say where their own parts are: an MP4 sample table (`stco`/`co64`,
  `stsc`, `stsz`) gives the offset and size of every sample, a ZIP central
  directory gives every entry's local-header offset, compressed size and
  CRC-32, and a SQLite database is a tree whose interior pages name their
  children. The owner asked for an experimental branch that follows such an
  index through a volume's free space, with no limit on the number of pieces,
  every written result proven as Lazare's validators prove a carve, anything
  ambiguous labelled `suspect`, behind an opt-in flag that leaves the default
  scan unchanged, and measured against B-06.
- **Decision:**
  1. A new stage, `--index-reassembly` (off by default), runs after B-06 and
     before `--verified-only`. It needs a detected FAT32, exFAT or NTFS volume
     and looks only in that volume's free-space extents. A head is a carve of
     MP4, ZIP, DOCX, XLSX, PPTX or SQLite that starts a cluster inside a free
     extent and that B-06 did not join. Without a detected volume the stage
     warns `INDEX_REASSEMBLY_SKIPPED` and does nothing.
  2. **One forward walk for every format** (`src/scan/reassemble/walk.rs`).
     A format's plan turns its index into checkpoints: file byte ranges, each
     with a check that proves its bytes, and, where one exists, a locator
     (bytes that can be recognised alone at a known in-cluster offset). The
     walk follows the current run of clusters while the checkpoints pass.
     When one fails, the break lies between the last byte a checkpoint proved
     and the failing checkpoint, and the walk sweeps the free space for the
     next locatable checkpoint at its in-cluster offset. Every place found,
     with every break position the extents allow, is a hypothesis; it holds
     when every checkpoint from the failing one up to the located one passes,
     and up to four more checkpoints rank the hypotheses. For a plan whose
     checks prove their bytes (a CRC), the first passing hypothesis is taken;
     otherwise a second hypothesis that passes as well is recorded as an
     ambiguity. Clusters that no checkpoint reads are placed by contiguity
     and counted in the row's notes.
  3. **ZIP, DOCX, XLSX, PPTX** (`zip.rs`): the end-of-central-directory
     records of the volume's free space are found once, with their
     directories; a head's directory is the one whose first entries the head
     holds. A checkpoint is one entry: local header, data that inflates to the
     directory's size with the directory's CRC-32 (stored data: the CRC-32),
     and the data descriptor if one is flagged. A deflated entry that holds
     two or more breaks cannot be located piece by piece, so the plan follows
     it with its inflater (`miniz_oxide` streaming state). Wrong data often
     inflates for a while before the inflater rejects it, so the break is
     looked for in the last four clusters (at least 4 KiB) before the cluster
     where the stream fails; a run of 256 equal bytes (a zeroed gap, which
     would otherwise inflate as one literal repeated) ends the data at once.
     At each break every free cluster is tried as the continuation and
     ranked by how far it inflates, then by whether it stops at filler (which
     says where its next break is), then, for those that reach the end of
     the entry, by how close the output came to the entry's size. The best
     three, and those tied with the third (at most 16), are followed, each
     with its share of a budget of 1,024 break positions per entry. The
     CRC-32 at the end of the entry decides. The search stops when more than
     three candidates inflate equally far for 24 clusters (a stored block
     inside the deflate stream carries no evidence) and is bounded in depth
     and work.
  4. **MP4** (`mp4.rs`): the index is the `moov` box, read from the head
     (`+faststart`) or found in free space where the head's `mdat` ends
     (index last). A checkpoint is one video sample, which must be an exact
     run of length-prefixed H.264/H.265 NAL units with valid headers; it
     proves its bytes up to the header of its last NAL unit. Audio and other
     samples are placed by contiguity. Clusters of low entropy inside the
     media data rank a place as foreign. A fragmented MP4 (`mvex`) is left
     alone.
  5. **SQLite** (`sqlite.rs`): the header gives the page size and count, the
     schema table every tree's root, and each interior page its children and the
     key range each may hold. A b-tree page proves itself by its own structure
     (cell pointers inside the page, records whose serial types add up to their
     payload, child page numbers inside the database), by its tree (a child of a
     table page is a table page, of an index page an index page) and by its
     keys: table rowids inside the range its parent gives, index records in
     ascending order and strictly between the two parent records that bound the
     child, compared as SQLite does with the BINARY collation and ascending
     columns. Without the index check, two index leaves of a database whose page
     is one cluster were placed in each other's slot and the result still
     deep-validated as `verified` (unit test
     `d156_sqlite_in_four_pieces_has_the_exact_bytes`): the page walk does not
     compare keys across pages. An index with descending columns or another
     collation fails the check, so its pages are not placed. Pages are first
     looked for where contiguity with placed pages puts them, then among the
     b-tree pages of free space, ranked by how many neighbouring placed pages
     agree. Overflow, freelist and pointer-map pages, which carry no structure
     of their own, are placed by contiguity between placed pages. A cluster
     placed twice makes the result ambiguous. Only a page size up to the cluster
     size is followed.
  6. **What is written.** The assembled bytes go through the same analyzer and
     deep validation as a carve. The ZIP family and SQLite must be `verified`,
     MP4 `structural` (nothing decodes the video, as in D-152); anything less is
     not written and is counted as rejected. A SQLite result with a junction its
     walk does not prove, or any result that more than one placement explains,
     is written as `suspect` with the reason in its notes. D-152's rule (both
     pages next to the junction were parsed) is widened here in two ways,
     because every b-tree page of an index-placed database was placed by its own
     checks rather than by one stitch: (a) an overflow page whose non-zero link
     the walk followed counts as proven, since the walk uses every page exactly
     once, so that link can only name the one page the rest of the database
     leaves for it, and a page from elsewhere passes only if it holds the same
     four bytes; the last page of a chain (link zero) and a freelist leaf still
     prove nothing; (b) a piece can break only at a cluster boundary, so the
     cluster on each side of a junction is proven when any page in it is (one
     walk serves every junction). B-06's own check is unchanged. The row has a
     `join` block whose `method` is `index_mp4_sample_table`,
     `index_zip_central_directory` or `index_sqlite_btree`, `fragments[]` lists
     every piece, and the carve of the head it replaces is removed. An
     `INDEX_REASSEMBLY` warning counts the heads followed, placed, written,
     `suspect`, rejected and not placed, with the reasons.
  7. Budgets: 30 s of wall clock per head and 120 s for the stage; the
     assembled buffer is charged to `--max-memory`; `--max-size` bounds the
     file length; a panic in a head is caught and reported as an internal
     error, like a validator panic.
- **Consequences:**
  - Measured on 186 synthetic images (FAT32, exFAT, NTFS; DOCX, XLSX, PPTX,
    ZIP, MP4, SQLite; 2, 3, 4, 6 and 8 pieces; gaps holding live files or
    deleted decoys; pieces in disk order or shuffled; 54 controls with the
    target missing, a piece swapped for a decoy, or the target contiguous).
    With --index-reassembly 94 of the 132 fragmented targets come back with
    the exact bytes (71.2%; B-06 alone: 0): DOCX 14/22, MP4 12/22, PPTX
    16/22, SQLite 16/22, XLSX 19/22, ZIP 17/22. No wrong join is labelled
    verified or structural. Six wrong MP4 joins are written as suspect, all
    with deleted decoy video in the gaps. The 18 intact controls are all
    recovered; the 36 missing and swapped controls give no join and no
    hybrid. Of the 94, 83 carry the label the stage asks for (verified for
    the ZIP family and SQLite, structural for MP4) and 11 are suspect: one
    MP4 and 10 of the 16 SQLite databases. Most pages of these test
    databases are overflow or freelist pages (for example 2633 overflow and
    447 freelist of 3732). With D-152's page rule alone only 2 of the 16
    were verified; the followed links and the cluster rule of decision 6
    bring that to 6. Of the 10 still suspect, 7 have a junction beside the
    last page of an overflow chain or a freelist leaf in a cluster with no
    other page (page size equal to cluster size), 2 have such a junction and
    were also placed ambiguously, and 1 was placed ambiguously: a deleted
    database of the same schema in the gaps matched some of its pages.
  - Cost: median wall time per scan 0.17 s against 0.066 s for B-06 alone, p90
    0.72 s against 0.32 s, p95 1.5 s against 0.42 s, longest 2.5 s against
    0.72 s; the 186 scans take 62 s together against 22 s. The longest are
    ZIP-family heads that end unplaced once the splice budget of 4,000,000
    cluster feeds is spent. Each candidate continuation is first tried on its
    first cluster only, read with up to 255 others in one call into a buffer
    kept from call to call, with the inflater state copied in place and the
    output buffer reused; a zeroed cluster is refused by one comparison before
    the inflater sees it. That made the same search about eight times faster
    (before it, 16 scans took 9 to 23 s) and changed no result in the 186
    scans. Peak RSS is unchanged (332 MiB against 334 MiB; the peak is the ZIP
    family reader, not this stage).
  - Limits, stated so they are not found by surprise. A stored (method 0) ZIP
    entry that holds two or more breaks is not placed: only its CRC-32 at the
    end could prove a choice, and the number of choices grows with every
    break. ZIP64, a SQLite page larger than a cluster and fragmented MP4 are
    not followed. A SQLite database whose free space holds another database
    of the same schema is often not placed, because the decoy's interior
    pages pass the b-tree checks and send the walk to wrong children; nor
    is one with an index whose columns are descending or use a collation
    other than BINARY. MP4
    results are never `verified`, and with deleted data between the pieces
    some `suspect` MP4 rows are wrong (see the numbers). The stage looks only
    in free space, so a file whose pieces were overwritten or are allocated to
    another file is not put back. Allocated-space and metadata-guided
    placement are the other directions of the owner's request and are not
    part of this decision.
  - Behaviour: a scan without `--index-reassembly` is unchanged (the stage is
    not entered and the report's `options.index_reassembly` is `false`).
  - Report: `options.index_reassembly` (boolean) and the three `join.method`
    values are new in `docs/report.schema.json`; the report only gains
    values.
  - Dependencies: `miniz_oxide` 0.9 becomes a direct dependency (it was in
    the tree through `flate2`), for the inflater state that can be cloned at
    a cluster boundary.
  - Tests: `src/scan/reassemble/tests.rs` (a DOCX in five shuffled pieces is
    `verified` and byte-exact, with noise and with zeroed gaps between the
    pieces; a ZIP with a lost piece is not written; a SQLite database in four
    pieces is byte-exact; an MP4 in three pieces is at best `structural`;
    noise never panics), unit tests of the ZIP and SQLite readers and of the
    index record order, in `src/scan/reassemble/zip.rs` and `sqlite.rs`.
  - Fuzzing: a new target, `index_reassembly`, runs the stage on arbitrary
    bytes laid out as one free volume (cluster size from the first byte) and
    fails on any internal error. The target builds on the pinned stable
    toolchain (`cargo check
    --manifest-path fuzz/Cargo.toml --bin index_reassembly`) but was not run:
    cargo-fuzz and the nightly toolchain are not installed here.
- **Alternatives considered:**
  - Try every permutation of candidate clusters and keep what validates:
    rejected, the number of orders grows factorially with the pieces, and
    deep validation at the end gives no guidance about where a wrong piece
    is. The index checks one entry or sample at a time, so a wrong place is
    found where it happens.
  - Accept a ZIP or SQLite result as `structural` when deep validation fails:
    rejected, the owner asked that every written result be proven.
  - Place stored ZIP entries over several breaks by trying every cluster
    combination against the CRC-32: rejected for now, the search is
    exponential in the number of breaks and a CRC-32 over many combinations
    no longer rules out a chance match.
  - Use B-06's gap evidence (filler, other headers) to bound where a piece
    may lie: not needed, the index places each piece by its own check, and
    a bound would have excluded the live-gap cases of the dataset.

## D-157. The command line is grouped by stage, and opt-in analyses become `--recover` methods (2026-12-18)

- **Context:** by the end of D-156 `lazare scan` had about 60 options in one
  flat list. Six opt-in analyses had arrived one decision at a time, each as
  its own switch (`--metadata`, `--metadata-history`, `--fragment-recovery`,
  `--image-reassembly`, `--index-reassembly`, `--free-stream`), and their
  tuning options did not say which analysis they belonged to (`--max-gap`,
  `--max-fragments`, `--frag-time-limit` in bare milliseconds). Some
  dependencies were checked after the image was opened (exit 1), some not at
  all (`--index-reassembly` with `--no-fs`), and two switches only restated
  the default (`--include-gaps`, `--repair-rescore`). The same input option
  was spelled and documented separately in `info`, `scan` and `image`, `info
  --partition` took only a number, `--case-id` in `scan` was `--case-number`
  in `image`, and the help cited internal ids (H-36, §9 Q14, D-138). The owner
  asked for a command line that is explicit, consistent, strict and the same
  across commands, because the options had little visible relation to each
  other and were hard to follow.
- **Decision:**
  1. **Sections follow a scan.** `scan --help` lists Input, Volumes, Find,
     Keep, Recovery, Output, Reports, Limits, Display, then the global
     options; `image` uses the same names where they apply (Input, Output,
     Reports, E01, Limits). The definitions live in `src/cli/args.rs`.
  2. **One option per concept.** The analyses are values of `--recover`
     (`metadata`, `ntfs-history`, `fragments`, `images`, `index`,
     `free-stream`), comma-separated or repeated. A method turns on what it
     depends on: `ntfs-history` implies `metadata`, `images` implies
     `fragments`. `--history-sources` picks the NTFS sources.
  3. **Names carry their scope.** A method's tuning options start with its
     name (`--fragment-max-gap`, `--fragment-max-candidates`,
     `--fragment-time-limit`, `--fragment-max-pieces`), report options with
     `--report-`, and `--case-number` is the spelling in both commands. A
     switch only turns something off (`--no-fs`, `--no-gaps`,
     `--no-repair-rescore`); there is no switch for a default.
  4. **Values have units.** Sizes take `K`/`M`/`G`; durations take
     `ms`/`s`/`m`/`h` (`--time-budget`, `--fragment-time-limit`).
     `info --partition` takes `all`, `largest` or a number, as `scan` does.
  5. **Dependencies are usage errors.** After clap parses, `ScanArgs::finish`
     rejects an option that belongs to a method not asked for, a method that
     needs the filesystem with `--no-fs`, one that works on free space with
     `--mode allocated`, and `--fragment-max-pieces` above 2 without
     `--validate decode`, with exit 2 and one line that names both options,
     before the image is opened. An option counts as given when it is on the
     command line, so restating a default is caught too.
  6. **Shared options are defined once** (`SourceArgs`, `ContainerArgs`) and
     flattened into the three commands; `--no-banner` joins `--color` and
     `--debug` as global options; `--no-color` stays accepted but hidden.
     Help text names no internal ids, and a test keeps it that way.
  7. **The old names keep working for this release.** `src/cli/legacy.rs`
     rewrites them before clap sees the arguments (skipping the values of
     options and stopping at `--`), and the run prints one
     `warning[DEPRECATED_OPTION]` per old name with the new one. A bare
     number given to `--frag-time-limit` becomes milliseconds. The two
     dropped switches are accepted and ignored with a notice. The report's
     `options` object, the JSON schema and the library API are unchanged;
     `ScanContext.argv` keeps the arguments as typed.
- **Alternatives considered:**
  - Subcommands per analysis (`lazare recover fragments IMAGE`): rejected, the
    analyses run in one pass over the same candidates and are combined in
    practice; splitting them would repeat every scan option.
  - Rename without keeping the old names: rejected, scripts written for the
    earlier builds call them; one release of warnings costs a small translation table.
  - Keep one switch per analysis and only regroup the help: rejected, the
    grouping alone does not say that `--max-gap` belongs to fragment recovery
    or that `--image-reassembly` needs it.
- **Tests:** unit tests in `src/cli.rs` (`d157_*`: each method and what it
  implies, eleven rejected combinations with exit 2, the old names with their
  notices, the shared options in every command, no internal ids in any help),
  `src/cli/legacy.rs` (values and other commands left alone) and
  `src/cli/args.rs` (text defaults match the engine constants); the
  integration tests use the new names, and `tests/ui_output.rs` checks the
  section order.

## D-158. Options can come from a TOML file (`--config FILE`) (2026-12-18)

- **Context:** after D-157 a scan for one case still meant a long command line
  typed again for every image of the case. The owner asked that Lazare also
  take its options from one file passed with `--config`, for example
  `--config config.toml`, besides the options typed one by one.
- **Decision:**
  1. **The file is the command line in another form.** Keys are the long
     option names without dashes, values are written as they are typed
     (`"10s"`, `"2G"`, a list for an option that takes several), global
     options come before any table, and each command has its own table
     (`[scan]`, `[info]`, `[image]`). An option can also be filed under a
     table named after its help section (`[scan.recovery]`), which must be
     its own section. So `--help` documents the file, and a new option is
     available in the file without any further code.
  2. **One parser, one set of checks.** `src/cli/config.rs` turns each entry
     into `--name=value` and inserts it after the command word, and clap and
     `ScanArgs::finish` check it like a typed option. Errors that come from the
     file name the file, the key and its line; the check messages of D-157
     gain the key and line of each option they name that came from the file.
  3. **The command line wins, option by option.** Before the file is read,
     the typed arguments are walked to find which options were given; the
     file's entry for any of them is dropped, so a typed list replaces the
     file's list as a whole and nothing is appended.
  4. **Strict.** Unknown keys, a key in the wrong section, a key set twice
     (directly and in a section table), a global option inside a command
     table, a switch with a string, a list for a single-value option, and a
     file that is not UTF-8, not valid TOML or larger than 1 MiB are usage
     errors (exit 2). The tables of every command are checked, not only the
     one that runs. The image, `--help`, `--version` and `--config` cannot be
     set; old names are refused with the new name.
  5. **Paths stay relative to the working directory**, as on the command line,
     so a path means the same whether it is typed or filed.
  6. **Reports:** `argv` keeps what was typed (with the `--config` path) and
     `options` records the values used, so a report still shows how its scan
     ran; the run summary gains a `Config` row. Schema unchanged.
  7. **Help section renamed:** "Recover" becomes "Recovery", so that the
     section table `[scan.recovery]` and the option `recover` can sit in the
     same `[scan]` table (TOML forbids a key and a table with one name).
- **Dependencies:** `toml_edit` 0.25 (parse only) becomes a direct dependency.
  It was already in the tree through `proc-macro-crate`, so `Cargo.lock` gains
  no package; MSRV 1.85, MIT OR Apache-2.0.
- **Alternatives considered:**
  - Deserialize the file into its own `serde` struct: rejected, every option
    would be declared twice and the two lists would drift; the help would no
    longer document the file.
  - Let the file win, or merge lists: rejected, a file is the base for a case
    and the command line is the change for this run; appending would make a
    typed `--types pdf` mean "also PDF".
  - Look for a default file (`./lazare.toml`, `~/.config/lazare`): rejected
    for now, an evidence run should not change because of a file nobody
    named.
  - Resolve paths against the file's directory: rejected, the same text would
    mean different paths in the file and on the command line.
- **Tests:** `src/cli/config.rs` (`d158_*`: file values reach the options and
  typed ones win, section tables, every kind of mistake with exit 2 and the
  file's name, `--config` after the command and values starting with `-`, the
  example file valid for every command).

## D-159. Internal record ids stay in source comments (2026-12-18)

- **Context:** a 0.1.0 scan printed
  `warning[FRAGMENT_TIME_LIMIT]: B-06 stopped after reaching the wall-clock
  --fragment-time-limit safety net`. The ids of this file, `PROGRESS.md` and
  the reviews (B-06, D-155, H-28 and the like) mean nothing to a user. The
  owner set the rule: they may appear only in source comments, never in a log
  line, a warning, an error or any other output.
- **Decision:**
  1. **Output names the method, not its record.** B-06 becomes "fragment
     recovery", D-155 "image reassembly" and D-156 "index-guided
     reassembly", in warnings, verbose lines, `notes` of report rows and the
     purpose of memory reservations that errors quote. The warning `code`
     values (`FRAGMENT_TIME_LIMIT`, `INDEX_REASSEMBLY` and the rest) are
     stable API and do not change.
  2. **User documents follow the same rule:** README, CHANGELOG, SECURITY,
     docs/README, QUICKSTART, INSTALL, USAGE, FAQ, HOW_IT_WORKS, LIMITATIONS,
     REPORTS, the report JSON Schema descriptions and the example config.
     The development records (DECISIONS, PROGRESS, REVIEW_RESPONSE,
     ARCHITECTURE, UI, VALIDATION, PERFORMANCE, the technical report and the
     benchmark files) define the ids and keep them, so a comment's id still
     leads somewhere.
  3. **Test assertion messages inside `src`** lose their ids too, so every
     string literal in the crate is held to one rule.
- **Also fixed:** the `WORK_LIMIT` message for ordinary candidates had a run
  of 18 spaces in the middle of its sentence (a lost line continuation).
- **Tests:** `tests/no_internal_codes.rs` reads every string literal of
  `src/`, `crates/` and `build.rs` outside comments, reads the user documents
  above, and runs the binary (help of every command, `signatures`, `info`,
  usage and config errors, an old option name, and three scans with every
  recovery method, `-vv`, the JSON, CSV and HTML reports and a log file,
  including the work-limit and no-volume warnings); it fails on any id.
- **Report schema:** unchanged; only free-text `message` and `notes` wording
  changes.

## D-160. The free-space stream pass follows the run's limits and write path (2026-12-18)

- **Context:** a production-readiness review found that the nested scan run by
  `--recover free-stream` (H-27) did not share the guarantees of the normal
  pass: its files were missing from `SHA256SUMS`, it got a fresh
  `--max-output` budget, it wrote scratch files to the system temporary
  directory (possibly another device, and outside the output the examiner
  chose), it copied accepted files with `std::fs::copy` instead of the atomic,
  symlink-safe publish path, and it reported the volume-level stages
  (`fragments`, `images`, `index`) as skipped because it ran them a second time
  on a stream that has no volume.
- **Decision:**
  1. **One output budget.** The nested pass gets only what is left of
     `--max-output` after the normal pass (0 stays unlimited). When nothing is
     left the pass is not run; when its results are cut, the merge skips the
     files past the limit, and one `OUTPUT_LIMIT` warning replaces the nested
     pass's own, so the run exits 3.
  2. **Scratch inside `-o`.** The nested pass writes to a hidden
     `.lazare-free-stream-*` directory inside the output directory, removed at
     the end, and accepted files are moved with `util::publish_file` (rename,
     no overwrite) followed by a directory sync unless `--sync none`.
  3. **One manifest.** The nested pass writes none; after the merge the run's
     `SHA256SUMS` is written again over all files, with the run's sync mode.
  4. **Volume stages run once.** The nested pass turns off manifest, fragment
     recovery, image reassembly and index reassembly; they ran in the normal
     pass, which owns the volume.
- **Known limit:** files of the nested pass that duplicate the normal pass
  still count against its budget before the merge drops them, so a tight
  `--max-output` can leave out free-stream results that would have fitted.
  This is reported (`OUTPUT_LIMIT`, exit 3), never silent.
- **Alternatives considered:** running the nested pass with no output limit
  and trimming at merge time (rejected: the pass could fill the disk before
  the merge); keeping the system temporary directory (rejected: another
  device, and the rename would become a copy again).
- **Tests:** `tests/free_stream.rs` (`d160_*`: manifest lists free-stream
  results, output stays within `--max-output` with exit 3 and `OUTPUT_LIMIT`,
  scratch stays inside `-o` with an unusable `TMPDIR`, no false `SKIPPED`
  warnings with `--recover=fragments,images,index`). The four fail on the
  previous code.

## D-161. Refuse outputs on the device being recovered (2026-12-18)

- **Context:** the only guard against writing onto the evidence was a same-file
  check (`refuse_same_file`). `lazare scan /dev/sdb -o /media/sdb1/out` was
  accepted and wrote carved files into the free space it was recovering from.
- **Decision:** a new `device_guard` module runs in `cli::run` before the log
  file is opened. Device sources are mapped to (disk, byte range) pieces and
  so is the file system of each output's nearest existing directory; any
  overlap is refused, naming the flag, the path and the source.
  1. Linux: `/sys/dev/block/MAJ:MIN`, a partition becomes its parent disk with
     `start`/`size` in 512-byte sectors, a stacked device (dm, md) follows
     `slaves/` to the disks under it (depth 8); anonymous device numbers
     (btrfs) are resolved through `/proc/self/mountinfo`.
  2. Windows: `IOCTL_STORAGE_GET_DEVICE_NUMBER` for `\\.\PhysicalDriveN` and
     `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS` for volumes, added to
     `lazare-winio`; handles are opened with no access rights.
  3. Other Unix: the output's `st_dev` against the source's `st_rdev` only.
  4. Unknown layouts are not refused: a false refusal blocks valid work and
     the override would be learned as a reflex.
  5. `--allow-same-device` on `scan` and `image` turns the check off.
- **Alternatives considered:** a warning instead of a refusal (rejected: the
  damage is done before anyone reads it); comparing only `st_dev` on Linux
  (rejected: misses the common whole-disk source with output on one of its
  partitions).
- **Tests:** `device_guard` unit tests (`d161_*`: overlap rules, `dev_t` split,
  a made-up sysfs with partitions and a dm device, mountinfo lookup); checked
  by hand on a mounted loop device for `scan -o`, `--json-report`, `image -o`,
  `--map` and the override.

## D-162. Name the joined-file source and clean the technical report (2026-12-18)

- **Context:** `files[].source` used `bgc`, an internal stage name, for a
  fragment join; the schema typed it as a free string, so a consumer could not
  know the values. `docs/REPORT.md` is linked from the documentation index as
  the technical report but carried decision and review numbers, and was not in
  the internal-ID test.
- **Decision:** the value is `joined`, the four values are constants in
  `scan::file_source` and an `enum` with a description in the schema. Schema 1
  does not carry `source`, so no mapping is needed. `docs/REPORT.md` names the
  work instead of its record number and is added to the user documents that
  `tests/no_internal_codes.rs` checks. The frozen benchmark results keep their
  original values.
- **Alternatives considered:** keeping `bgc` and documenting it (rejected:
  the name means nothing to a reader of the report, and 0.1.0 is the first
  version, so the change costs no consumer anything).
- **Tests:** `png_chain`, `fragment_kinds`, `pdf_interleaved_footers` expect
  `joined`; `no_internal_codes` covers `docs/REPORT.md`.

## D-163. Contain panics in HTML preview decoding (2026-12-18)

- **Context:** `--html-report` decodes carved JPEG and PNG bytes with
  third-party decoders to draw previews and reads their EXIF block. The scan
  contains a panic per candidate, but the report writer did not, so one
  hostile carved file could end the run after all the carving was done.
- **Decision:** each preview decode and each EXIF read runs under
  `catch_unwind`; a panic means no preview (or no camera line) for that file.
  A `test-hooks` seam, `html::set_test_panic_in_thumbnail`, injects a panic.
- **Alternatives considered:** running previews in a child process
  (rejected: a second binary mode for a report convenience).
- **Tests:** `tests/panic_containment.rs`
  (`d163_preview_panic_does_not_stop_the_html_report`).

## D-164. Show stage summaries as notes, not warnings (2026-12-18)

- **Context:** four codes only count what an opt-in stage read and added,
  yet they were printed as `warning[...]` next to real problems such as
  `OUTPUT_LIMIT`, which trains a reader to ignore the warning block.
- **Decision:** `scan::INFO_CODES` lists them; `Warning` gains an optional
  `severity` field, `"info"` for those codes and omitted otherwise, so the
  schema change is additive and existing entries are unchanged. The terminal
  prints them with `ui::info` as `note[CODE]`; the HTML report uses the
  `note` style. `Warning::incomplete` is untouched.
- **Alternatives considered:** a separate `notes[]` array (rejected: moves
  existing codes out of `warnings[]`, which a script may already read).
- **Tests:** `tests/metadata.rs` (`d164_metadata_summary_is_an_info_note`:
  exit 0, `note[METADATA]`, `severity: info` only on that entry).

## D-165. Fuzz the remaining untrusted parsers (2026-12-18)

Four parsers that read untrusted input had no fuzz target: exFAT directory
entries, the preview decoders used by the HTML report, session files read by
`--resume`, and TOML config files. Each now has a target with real seeds
(truncated exFAT images from the test writer, a small PNG and JPEG, a real
`--save-session` file, the example config). Session and config loading were
split so the parsers take bytes or text without touching the file system.

The library already denied panicking index, `unwrap` and `expect` through
inherited lint attributes; the crate root now states
`#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]`
so new modules cannot drop it by accident. `fuzz/Cargo.lock` had fallen behind
the main lock and is refreshed to the same versions.

## D-166. State what the E01 interop checks cover (2026-12-18)

The limitations page said the E01 reader had only been checked with generated
images and that Lazare's E01 output had never been opened by another tool.
With libewf 20140816 both directions were checked: a 48 MiB random source
acquired by `ewfacquire` as one segment and as a seven-segment set reads back
through `lazare scan --hash-image` with the source SHA-256, and `ewfverify`
reports SUCCESS with matching MD5 for the E01 written by `lazare image`. The
page now says exactly that and keeps EnCase and FTK Imager as untested.

## D-167. Count free-stream bytes once (2026-12-18)

The free-space stream re-reads clusters that the volume pass has already
scanned. Adding its byte count to `bytes_scanned` made the field larger than
the image and broke the rule that it equals the sum of the scanned regions,
which throughput and coverage checks rely on. The nested pass's duration and
result counters are still added; its byte count is not.

## D-168. A whole-image scan of an image with no filesystem is complete (2026-12-18)

Exit code 3 means evidence was left unscanned or the run was degraded. In
`auto` and `raw` mode a raw image with no filesystem (a memory card dump, a
wiped disk, a blank image) is read in full, yet every such run exited 3, so
scripts could not tell a clean raw scan from a skipped region.

`detect_all` now returns the typed `NoFilesystem` error (same message) only
when nothing at offset 0 is recognised, no partition table exists, and none of
a short list of foreign filesystem and encryption signatures matches. That case
becomes the info note `NO_FILESYSTEM_FOUND`. A supported volume that fails to
parse, or a foreign filesystem whose live files the raw scan cannot tell apart,
stays `FS_DETECTION_FAILED` with exit 3, and the message now names the foreign
filesystem. `unallocated` and `allocated` modes still fail with exit 1.

## D-169. One display contract for every command, and 0 limits warned (2026-12-18)

Only `scan` had `-q`, `-v` and `--log-file`, so a scripted `info` or a long
`image` run could not be quieted or logged the same way. A shared `RunDisplay`
group adds them to `info` and `image` without changing `scan`. The log file is
opened before the image, so it gets the same early checks as `scan`: it may
not be the source, the image or map being written, or (unless
`--allow-same-device`, now also on `info`) a path on the device being read.
`image` also checks it against every backing segment once the source is open.

For `--max-candidates` and `--max-validator-memory`, 0 meant "the default",
while 0 means unlimited for `--max-output`, `--time-budget` and
`--max-work-per-candidate`. Changing the meaning would surprise existing
scripts, so 0 keeps working, is warned about, and the help no longer
advertises it; a later release can reject it.

## D-170. Name a directory given as the image (2026-12-18)

Opening a directory reached the OS error without any path, so the message
did not say which argument was wrong. The image opener now checks for a
directory first (never for `-`) and names it, for `info`, `scan` and `image`.

## D-171. Fail the gate on unmaintained dependencies (2026-12-18)

`deny.toml` had `unmaintained = "none"`, so a dependency that RustSec marks
unmaintained would never stop a release. For a tool that parses hostile input
that is a supply-chain gap. The setting is now `all`; a reviewed exception
would go in `ignore` with its reason, and the list stays empty. Checked
against a current copy of the RustSec database: no dependency in Cargo.lock
has an unmaintained advisory. `jpeg-decoder` has no advisory, but its README
says it is in maintenance mode; DEPENDENCIES.md records that, how it is
confined, and that an advisory would mean replacing it.

## D-172. A volume ends at its partition, and overlapping volumes keep each other's files (2026-12-19)

The review of 2026-12-19 (High 1) found that a boot sector declaring more
sectors than its partition holds was trusted, so a scan read the next
partition as part of the volume, and where two volumes overlapped the plan
could treat bytes that one of them allocates as the other's free space. A
volume is now clamped to its partition, the plan never carves allocated bytes
of any volume as free, and `complement_extents` accepts unsorted input. The
latent mismatch noted as Low 17 is the same root cause and is covered here.

## D-173. A PDF object body ends at the next object header (2026-12-19)

High 2: a `/Root` or `/Pages` object with no `endobj` read on into the next
object and borrowed its dictionary, so a dangling catalog could be called
verified. An object body now stops at the next object header.

## D-174. Refuse a zeroed FAT32 table (2026-12-19)

Medium 1: a FAT32 table whose first entry is no media descriptor, or whose
root cluster is marked free, was used as if valid, so a wiped table made every
cluster look free. Such a table is refused and the next FAT copy is used.

## D-175. Cap free-space run lists and merge them in place (2026-12-19)

Medium 2: a crafted volume could list hundreds of millions of single-cluster
free runs. FAT32, exFAT and NTFS now stop with an error after 8 Mi separate
runs, exFAT builds extents directly without a run list, and
`merge_extents` works in place instead of copying its input.

## D-176. PNG join evidence describes the bytes that are written (2026-12-19)

Medium 3: a PNG head whose chunk-CRC stitches all failed could drop a stitch
that had succeeded, and the join evidence was taken from a stitch other than
the one written. The successful stitch is kept, the evidence comes from the
written stitch, and bytes that no oracle stitch produced make the head
ambiguous.

## D-177. SQLite layout search is linear and honours its deadline (2026-12-19)

Medium 4: the break search between two anchors rescanned the span for every
candidate split and never checked the deadline. Both bounds now take one
pass, each split's score is a running sum, and every loop checks the deadline.

## D-178. `--verified-only` keeps a verified carve over a suspect stitch (2026-12-19)

Medium 5: a verified carve that was still a forced head was replaced by its
stitch, and `--verified-only` then dropped the stitch when it was not
verified, losing both. A stitch that is not verified no longer replaces a
verified file under `--verified-only`, in fragment recovery and in
index-guided reassembly.

## D-179. Find a JPEG frame past 64 KiB of metadata (2026-12-19)

Medium 6: image reassembly read 64 KiB of a JPEG head to size its decoder and
gave up silently when the APPn segments ran past it. The read grows, up to
16 MiB, until the frame header is found.

## D-180. An unreadable VMDK grain table is a read error (2026-12-19)

Medium 7: a grain table past the end of its extent, a failed table read or a
poisoned cache lock read back as zeros, the same as unallocated grains, so
nothing recorded the bytes as unreadable. They are now read errors and go
through `--on-read-error`.

## D-181. Bare file names open split sets and VMDK descriptors (2026-12-19)

Medium 8: the parent of a bare name such as `disk.001` is the empty path,
which `read_dir` and `canonicalize` refuse. It now means the current
directory, and split siblings are matched by file name, so `./disk.002`
belongs to `disk.001`.

## D-182. Check the Adler-32 of E01 section descriptors and tables (2026-12-19)

Medium 9: only chunk data was checked, so a damaged section descriptor or
table header, or permuted table entries (which keep valid chunk checksums),
opened silently. The three stored checksums are compared and a mismatch is
refused. A stored zero still means no checksum.

## D-183. A flat JPEG with one hard edge is not a DC shift (2026-12-19)

Medium 10: the band-mean step test flagged a picture of flat regions with one
edge on an 8-row boundary, and repair then rejected the file. The test stands
down on flat content, as the boundary-score test already did.

## D-184. Empty Adam7 passes add no PNG rows (2026-12-19)

Medium 11: a pass with no columns still counted one filter byte per row, so a
small interlaced PNG such as 1x1 needed more data than a decoder writes.
Empty passes are skipped in the expected size and in the row walk.

## D-185. Release the decoder reservation before building (2026-12-19)

Bug B1: `attempt_one` kept the decoder's memory reservation while `build`
reserved the output buffer on the same thread, so a decoder holding the whole
budget made the second reservation wait for ever. The decoder is finished
once the search ends, so its reservation is released first.

## D-186. A failed allocation ends the scan, found by type (2026-12-19)

Bug B4: stage errors were sorted by whether their text held `--max-memory`,
so a failed allocation that the budget had allowed skipped the candidate
silently. `AllocationFailed` and the budget errors are found by type anywhere
in the error chain; the text check stays only for `bail!` errors.

## D-187. The image stage stops at once on a stop or its deadline (2026-12-19)

Bug B2: an `Attempt::Stopped` caused by a stop or the stage deadline moved on
to the next candidate, which the loop then refused one by one. The stage now
breaks there. A head that ran out of its own limits still lets the others run.

## D-188. Unfinished image reassembly and a failed footer scan exit 3 (2026-12-19)

Bug B5: `IMAGE_REASSEMBLY_LIMIT` and `FRAGMENT_FOOTER_SCAN_FAILED` leave
evidence unexamined but were not in `Warning::incomplete`, so such a run
could exit 0. Both are in the set and in the REPORTS.md table. The record no
longer says `OUTPUT_CLEANUP_FAILED` is in it: a leftover temporary file loses
no evidence.

## D-189. Contain a panic in deleted-metadata analysis (2026-12-19)

Bug B6: a panic while analysing one deleted entry aborted the scan with exit
101. The analysis and its deep validation run under `catch_unwind`, as the
carve stage does: the entry is skipped, named in `METADATA_PARSE_FAILED`, and
the run exits 3.

## D-190. One E01 cache order entry per chunk (2026-12-19)

Bug B7: two readers that loaded the same chunk at once added two order
entries, and the stale one later evicted the live chunk early. A duplicate
insert replaces the chunk and keeps its single place in the order.

## D-191. Fixed-VHD reads stop at the guest size (2026-12-19)

Bug B9: a read near the end of a fixed VHD could return the 512-byte footer as
disk data. Reads now stop at the guest size.

## D-192. Name the preview limits that were reached (2026-12-19)

Bug B10: the HTML note said the preview budget of N previews was reached even
when the per-file or total byte limit stopped the previews. It now names all
three limits.

## D-193. The report includes unreadable regions found after the carve snapshot (2026-12-19)

Bug B8: output writing, `--free-stream` and `--metadata` re-read the source,
but the report took the region log after the metadata pass only. It now takes
it after the last reader.

## D-194. Say which analyzers the work meter covers (2026-12-19)

Bug B3 was a documentation claim: `--max-work-per-candidate` does not meter
every analyzer. REPORT.md now names the ones it covers.

## D-195. Refuse symlinked output subdirectories (2026-12-19)

Security S1: output subdirectories such as `part1/` were created with
`create_dir_all`, so a symlink planted in a shared output directory could
redirect recovered files. They are created one level at a time beneath the
output root (`create_dir_beneath`), and a component that is a symlink or not
a directory is refused.

## D-196. Recovered files are owner-only (2026-12-19)

Security S4: carved files took the process umask. They are now created 0600
and the directories a run creates 0700, so recovered evidence is private by
default; a user who wants wider access can change it afterwards.

## D-197. Probe a repeated partition start once and cap retained FAT tables (2026-12-19)

Security S2: a partition table can repeat one start offset up to 4096 times,
and each copy parsed and retained the same FAT again. A repeat is listed as a
parse error naming the first partition with that start. Across volumes at
most `MAX_RETAINED_FAT_BYTES` of FAT tables stay in memory; a volume past the
cap reads its FAT again when the metadata pass needs it. The cap has no
dedicated test.

## D-198. Warn when the same-device check cannot run (2026-12-19)

Security S3: the same-device guard fails open when a layout cannot be worked
out, which is right for a valid run, but it did so silently. Each output it
could not check is now named in a `SAME_DEVICE_UNCHECKED` warning.

## D-199. Warn when the config file turns a safety check off (2026-12-19)

Security S5: `force`, `allow_same_device` and `allow_external_extents` set in a
`--config` file took effect without a word, so a file from someone else could
quietly let a run write onto the source disk, into a non-empty directory or
outside a VMDK's folder. Each such key is named with its line in a
`CONFIG_SAFETY_OVERRIDE` warning. The same switch typed on the command line
is not warned about.

## D-200. Refuse a VMDK descriptor with more than 4096 extents (2026-12-19)

Security S6: a descriptor could list an unbounded number of extents, each
opened as a file. More than 4096 is refused. S7 (what the installer checksum
covers, and the fuzz target count in SECURITY.md) was documentation only and
is fixed in INSTALL.md and SECURITY.md.

## D-201. Remove an unpublished temporary file when its stage is dropped (2026-12-19)

A staged output dropped before it was published, by a panic in the write stage
or an early return, left its temporary file behind. A guard now removes it on
drop. The handled paths still call `discard_output_tmp` first so a cleanup
failure is reported; the guard is the backstop.

## D-202. The third Ctrl-C exits even when stderr is stalled (2026-12-19)

The third Ctrl-C wrote its notice from the signal path, so a stalled stderr
(a paused pager, a full pipe) kept the process alive. The notice is written
from a helper thread and the process exits after at most 250 ms. The notice
also names the stdin spool file left behind. Not covered by an automated test,
because it needs a stalled terminal.

## D-203. Bound the UI shutdown when the renderer is stalled (2026-12-19)

A renderer stuck on a stalled stderr left its queue full, and the blocking
shutdown send kept the process from exiting after the report was written. The
whole shutdown, send included, takes at most `SHUTDOWN_WAIT`. Not covered by
an automated test, for the same reason as D-202.

## D-204. Honour Ctrl-C and `--time-budget` in the footer scan, PNG probes and `--hash-image` (2026-12-19)

These three loops never checked the stop flag or the deadline, so a long run
ignored both until they finished. They now check both. The footer scan also
reuses one chunk buffer instead of allocating 1 MiB per task, and the PNG head
comment no longer claims the bytes were already read.

## D-205. Report directories are owner-only, and session and map renames are flushed (2026-12-19)

Low 6, 8 and part of 24: the JSON and HTML report directories and the session
directory were created with the umask, unlike the output directory (D-196).
They now use `create_output_dir_all` (0700). A saved session and the imaging
map are renamed into place and the parent directory is then synced, so a
crash cannot leave the old file. The TOCTOU part of Low 24 on file systems
without hard links is not changed.

## D-206. Schema 1 drops the confidence score (2026-12-19)

Low 7: `--report-schema 1` promised the old field set but still wrote
`confidence`. It is in the schema-1 strip list now. A dead
`stats.remove("trimmed_tail")` (item 52) was removed at the same time.

## D-207. The metadata output-limit warning counts unwritten entries (2026-12-19)

Low 2: the warning counted only the entry that hit `--max-output`. It now
counts every entry of the volume that was not written. No dedicated test.

## D-208. A timed-out index reassembly marks the run nondeterministic (2026-12-19)

Low 3: `reassemble_by_index` stopped at its deadline without saying so, so the
report claimed a deterministic result. It now returns whether it timed out,
and the scan sets `fragment_nondeterministic`. No dedicated test.

## D-209. Count every reused cluster of an NTFS run (2026-12-19)

Low 4: the reuse check looked at one cluster of a run, so a run that another
file had partly taken over was undercounted. `bitmap_used_count` counts every
used cluster of the kept part of the run.

## D-210. Report the MFT records left unscanned at the entry limit (2026-12-19)

Low 5: stopping at `--max-candidates` left the records after it out of
`mft_unscanned`. They are added, and the warning says the scan stopped "at
the byte budget or the deleted-entry limit".

## D-211. A full session counts as limited (2026-12-19)

Low 1: a session that listed exactly `max_candidates` entries was reported as
complete when its own flag was not set. `limit_hit` is now true whenever the
listing is full.

## D-212. Check the session run limit before reading candidates (2026-12-19)

Low 9: the requested-type count was checked after every prefix had been read.
`refuse_over_limit` checks it first, so an over-limit request fails before any
bytes are read.

## D-213. A VSS store copy outside the volume is ignored (2026-12-19)

Low 10: a store descriptor could point its copy past the end of the volume.
`VolumeBytes` now exposes the volume length, and a non-forward descriptor
whose copy does not fit is dropped. The `below()` overlay folding is left as
documented.

## D-214. Read `$Bitmap` and `$MFT` from their VCN 0 extent (2026-12-19)

Low 11: `pick_data` could pick an attribute extent that starts past VCN 0 and
read the wrong clusters. It now takes only an extent whose first run is VCN 0.

## D-215. Keep declared-length joins after a footer-scan failure (2026-12-19)

Low 15: when the footer scan failed, fragment recovery skipped its second pass
entirely, losing joins for heads whose length is declared in the header. The
second pass now runs unless the time limit stopped the stage, and skips only
heads that need a footer; the warning says so. No dedicated test.

## D-216. A partial report resolves the auto scan mode (2026-12-19)

Low 16: a report written after an interruption printed the mode as `auto`.
It now records what auto chose: raw when no volume was found, otherwise
unallocated. No dedicated test.

## D-217. A PNG head needs 16 bytes before a CRC join is tried (2026-12-19)

Low 13 (part): `png_head_needs_crc_join` read past a head shorter than its
first chunk header. It now returns false below 16 bytes. The 64 KiB decoder
estimate read in `prob_images` is left as it is: it is only an estimate, and
bounding it to the head could drop reassembly.

## D-218. Bound the ZIP local-header scan window (2026-12-19)

Low 12: the scan read a fixed number of clusters at a time, so with large
clusters one window could be very large. It now reads at most 1 MiB per
window, and at least one cluster. No dedicated test.

## D-219. Meter classic PDF xref entries (2026-12-19)

Low 18: classic xref sections were parsed outside the work meter. Each in-use
entry now charges the meter, and the parsers return the meter's abort.

## D-220. All xref sections share one entry budget (2026-12-19)

Low 19: each xref section got the full entry limit, so a file with many
sections multiplied it. One budget is kept across sections and each section
gets only what is left.

## D-221. Count `obj` after any PDF whitespace (2026-12-19)

Low 20: object offsets and counts only found `obj` after a space or newline.
`obj_keywords` accepts every PDF whitespace byte (space, CR, LF, tab, FF and
NUL).

## D-222. Clamp a VMDK grain read to the sparse length (2026-12-19)

Low 21: when a descriptor extent was longer than the sparse header's capacity,
a grain read could return bytes past the extent's end. The read is clamped to
the sparse length.

## D-223. Warn about missing leading split segments (2026-12-19)

Low 22: a split set opened from a later segment (say `.003`) counted offsets
from that segment without a word. The missing earlier numbers are listed (up
to 64) and the warning says offsets are counted from the first segment found,
not from the disk start.

## D-224. Skip non-regular split siblings (2026-12-19)

Low 23: a directory or device named like a segment was opened as one. Siblings
that are not regular files are skipped, and a non-regular given path is
refused as "not a regular file".

## D-225. Reject a PNG palette after image data and a JPEG Ah above 13 (2026-12-19)

Low 25: both are invalid in their specifications but were accepted. PNG
analysis rejects `PLTE` after `IDAT`, and the JPEG progressive check rejects
an `Ah` above 13.

## D-226. Document the NTFS history memory peak (2026-12-19)

Item 43: the NTFS history readers can hold two to three times
`max_work_bytes` while they parse. Bounding it further would mean streaming
the parsers, so the peak is documented in `metadata_limits` and LIMITATIONS
instead.

## D-227. Document the `ScanOptions` defaults (2026-12-19)

Item 50: `impl Default for ScanOptions` did not say that its values are the
library's defaults, not those of `lazare scan` (a 4 MiB chunk, every
partition, gap scanning on, progress shown). Its doc comment now says so and
which fields only reach the report.

## D-228. Refresh the ignored 10,000-mutation PDF digest (2026-12-19)

The ignored differential test had failed since D-127, which ends a PDF at its
first footer when the bytes after it hold no object header. The analysis text
was dumped at the H-44 commit, before and after D-127, and on this branch. Only
mutations 7827 and 9397 differ, both stray page text followed by a copied
footer with no object between, which D-127 correctly cuts at the first footer.
The digest was refreshed; the code did not change.

## D-229. Find PDF keywords only outside strings, comments and hex strings (2026-12-19)

Review of 64807f4 (new finding, re-verification, second pass; fix-first 1 and 12): `obj`, `endobj`, `stream`, `startxref`,
`/Root` and the other keys were found by a byte search, so a keyword inside a
literal string `( … )`, a comment or a hex string `< … >` counted, and
`/Root` inside a string could make a file look verified. One small lexer,
`find_code`, skips literal strings (nesting and `\` escapes), comments and hex
strings and tracks dictionary and array depth. Tokens need a delimiter on both
sides; a key is matched only at the top level of its dictionary. An object's
body ends at `endobj` searched only before its `stream` keyword, so an
`endobj` inside stream data no longer cuts it.

## D-230. Undo PNG predictors in PDF streams (2026-12-19)

Review (second pass), fix-first 12: xref and object streams written with `/DecodeParms << /Predictor 12 … >>`
were inflated but not un-predicted, so their entries were read wrong. A
direct `/DecodeParms` dictionary is read: predictor 1 means none, 10 to 15
the PNG filters (None, Sub, Up, Average, Paeth) with `/Colors` 1 to 4,
`/BitsPerComponent` 1, 2, 4, 8 or 16 and `/Columns`. TIFF predictor 2, other
values and an indirect dictionary are `Unsupported`, as before, and data that
is not a whole number of rows fails.

## D-231. Accept a one-element filter array (2026-12-19)

Review (second pass), fix-first 12: `/Filter [/FlateDecode]` is the same filter as `/Filter /FlateDecode`
but was unsupported. A one-element array is read as its name; a longer chain
is still unsupported.

## D-232. Check a RAR4 comment's CRC over the part it covers (2026-12-19)

Review (new finding, re-verification), fix-first 2: a file header with the comment flag, and an old comment
block (0x75), were accepted with any CRC. RAR 2.x computes a comment header's
CRC over the header up to the file name (plus the salt when present), and an
old comment block's over its first 13 bytes. Those are accepted as well as the
full-header CRC; any other value fails, as for every other block.

## D-233. Warn about a config safety switch only when it is on (2026-12-19)

Review (new finding), fix-first 8: `force = false` in a `--config` file printed `CONFIG_SAFETY_OVERRIDE`.
The warning is given only for a switch whose effective value is `true`.

## D-234. Documentation matches the code (2026-12-19)

Review (new finding, second pass): the technical report said output directories were
0755 (they are 0700); UI.md left out the `scan` and `image` help groups and
the display options of `image`; BENCHMARK_PROTOCOL.md passed `--salvage`,
which does not exist; ARCHITECTURE.md named `--max-decode-bytes` as current;
DEPENDENCIES.md gave stale package counts (66 runtime, 81 with dev
dependencies, counted with cargo 1.100.1 on x86_64-unknown-linux-gnu);
INSTALL.md and CONTRIBUTING.md asked for Python 3.8, but the scripts use
`tomllib` (3.11).

## D-235. Gate the metadata panic test on `test-hooks` (2026-12-19)

Review (new finding), fix-first 3: `d189_metadata_analysis_panic_is_contained` needs the panic hook from
the `test-hooks` feature but ran in a plain `cargo test`, where it could not
pass. It is now compiled only with that feature.

## D-236. Benchmark gate scripts fail closed (2026-12-19)

Review (second pass): `perf_gate.py` caught every exception around `import tomllib` and
then skipped its thresholds; it now catches only `ImportError` and exits 2
when a thresholds file exists but cannot be read. `perf_gate_o.py` checked
E01 two-thread memory against the one-thread limit; `max_vmhwm_mib_t2 = 96`
is its own limit. `fetch_cfreds.sh` used `find | head`, which can fail
under `pipefail`; it uses `-print -quit`.

## D-237. The free-stream scratch directory is owner-only whatever the umask (2026-12-19)

Review (second pass): `tempfile` asks for 0777 and lets the umask narrow it, so under
umask 002 the directory was group-writable. It is created with 0700, like
every directory a run makes (D-196).

## D-238. Fuzz the JPEG, PNG and PDF validators with their limits (2026-12-19)

Review (re-verification), fix-first 9: the fuzz targets called the unbounded entry points, which production
never uses. They call `analyze_with_limits` and `validate_deep_detail` with a
1 MiB validator limit, and the PDF target runs the first, last and smart
xref strategies.

## D-239. An E01 segment cannot mix stored and empty checksums (2026-12-19)

Review (re-verification), fix-first 11: a zero Adler-32 was taken as "not stored" per section, so a forged
segment could zero the checksums it wanted to skip. A segment either stores
checksums or does not; one that mixes both is refused.

## D-240. Check the E01 `volume`, `disk` and `error2` checksums (2026-12-19)

Review (remaining issues), fix-first 7: `volume`/`disk` (at byte 1048 of its data) and `error2` (its 520-byte
header and its run array) were read without their Adler-32. Both are
checked like the other sections.

## D-241. Load one E01 chunk once (2026-12-19)

Review (second pass): two readers that missed the cache for the same chunk both read and
inflated it, and both reported it unreadable. A chunk being loaded is marked;
other readers wait for it, and an unreadable chunk is reported once.

## D-242. Format detection follows `--on-read-error` (2026-12-19)

Review (second pass): detection read the first bytes directly, so an unreadable sector there
failed the open even with `skip` or `zero-fill`. Detection reads through the
same policy, and the warning `FORMAT_DETECTION_UNREADABLE` says how many
ranges were read as zeros and which format was chosen.

## D-243. No separate cap on distinct VMDK grain tables (2026-12-19)

Review (second pass): a cap on the total of distinct grain tables refused real
sparse disks whose tables were all different, although each table is already
bounded and read on demand. The cap is removed.

## D-244. A VMDK of only ZERO extents opens (2026-12-19)

Review (second pass): a descriptor with only `ZERO` extents had no backing file,
so its identity was empty and the open failed. The descriptor itself is the
backing file.

## D-245. Pick one split segment when two share a number (2026-12-19)

Review (second pass): `disk.002` and `disk.0002` were both taken as segment 2.
The one that matches the given file's name, then its extension width, wins;
the other is ignored.

## D-246. A partition of a stacked device maps to the disk below (2026-12-19)

Review (second pass): a partition of a device-mapper or MD device was
not followed to the disks under it, so the same-device check missed them.
When the parent has `slaves`, the partition maps to those.

## D-247. Bound FAT32 directory walks by work and stop on any revisit (2026-12-19)

Review (second pass), fix-first 15: a looping cluster chain was stopped only when it returned
to its start, and reads were not counted. Each read is charged to
`max_work_bytes` and any cluster seen before ends the chain.

## D-248. Reject a `$LogFile` mapping longer than its buffer (2026-12-19)

Review (second pass), fix-first 14: a mapping-pairs update whose used length exceeded the
record buffer was applied past its end. It is rejected.

## D-249. A VSS forwarder must point inside the volume (2026-12-19)

Review (second pass): a forwarder target was followed without checks. It must
be block-aligned and inside the volume.

## D-250. A VSS overlay block is used only for its marked sectors (2026-12-19)

Review (remaining issues), fix-first 7: an overlay block replaced the whole block. Its sector
bitmap is checked; unmarked sectors come from the next layer.

## D-251. Resident NTFS pieces are told apart by their bytes (2026-12-19)

Review (second pass): two resident pieces had the same key, so the
second was dropped as a duplicate. The key includes the resident bytes.

## D-252. Charge `$ATTRIBUTE_LIST` reads to the MFT scan limit (2026-12-19)

Review (second pass): the attribute list and its extension records were read
outside `max_mft_scan_bytes`. Their sizes are charged to a budget of the same
size, and a list past it is not followed.

## D-253. Hold `--log-file` until the image's files are known (2026-12-19)

Review (second pass), fix-first 15: the log file was created and written before the image was opened, so
`--log-file disk.002` on a split image appended to a segment and only then
was refused. `scan`, `info` and `image` hold the log: an existing file is
opened but not written, a missing one is not created. Once every backing file
is known and none is the log, the held lines are written. A run that stops
before that writes a new log file but leaves an existing one unchanged.

## D-254. Each post-pass gets what is left of `--time-budget` (2026-12-19)

Review (second pass), fix-first 15: `--recover free-stream` and `--recover metadata` were given the budget
that was left when the main scan started, so a run could last nearly three
times `--time-budget`. Before each pass the budget left since opening began is
computed again; an expired budget is 1 ns, not 0.

## D-255. Refuse an impossible post-pass before scanning (2026-12-19)

Review (second pass): `--recover free-stream` with more than one volume, and `--recover
metadata` with none, failed after the main scan had written its files. Both
are checked before the scan.

## D-256. No overflow in the SQLite schema record (2026-12-19)

Review (second pass), fix-first 14: a header length or column size near `usize::MAX` overflowed while the
schema root was read, which aborts a release build. The additions are
checked and a root page column longer than 8 bytes is a miss.

## D-257. `options.metadata_history` is in the report schema (2026-12-19)

Review (second pass): the field was emitted but missing from `docs/report.schema.json`, so a
strict validator refused the report. It is an array of `logfile`, `usn` and
`vss`.

## D-258. A PNG CRC join's tail must lie in the searched region (2026-12-19)

Review (second pass): the CRC oracle and the chunk-boundary join checked only the first bytes
of the tail, so a join could run into clusters outside the free space. The
whole tail, up to its footer, must be inside one searched extent, as for the
other joins.

## D-259. The SQLite placer's cache is bounded in bytes (2026-12-19)

Review (second pass): 16,384 cached pages are 1 GiB at 64 KiB a page. The cache holds at most
64 MiB.

## D-260. ZIP central directories count against `--max-memory` (2026-12-19)

Review (second pass): up to 4096 directories of up to 16 MiB each were kept outside the budget,
and each head's entries were read for a package longer than `--max-size`.
Each kept directory is charged (twice its bytes, for the parsed entries) and
the search stops when the budget is full; a package longer than `--max-size`
is skipped; each entry read is charged while it is checked.

## D-261. An image reassembly time-out makes the run nondeterministic (2026-12-19)

Review (second pass): `--recover images` stops at a wall-clock limit, so what it joins depends
on the machine, but `nondeterministic_stop` stayed false. It is set when the
stage stops at its deadline.

## D-262. JPEG repair keeps one byte per input byte (2026-12-19)

Review (second pass), fix-first 13: un-stuffing kept one byte and one `usize` per bit and a `usize` per
input byte, about 80 bytes per input byte, beyond the validator limit. The
entropy bytes are kept packed and checked against the validator limit; the
byte that owns a bit is found from its index, and the input is walked again
to find where that byte ends.

## D-263. Skipped fragment or index recovery is incomplete (2026-12-19)

Review (re-verification), fix-first 10: `FRAGMENT_RECOVERY_SKIPPED` and `INDEX_REASSEMBLY_SKIPPED`
mean a recovery method the examiner asked for did not run, but the run exited
0. Both are in the exit-3 set. `METADATA_VERIFIED_ONLY` stays out of it: it
is the documented result of `--verified-only --recover metadata`, which the
examiner chose, not something left undone.

## D-264. Document that a too-large reservation is fatal (2026-12-19)

Review (new finding), fix-first 8: the budget docs called a request larger than `--max-memory` a
per-candidate skip, but `is_fatal` ends the scan on it. The docs say so.

## D-265. The second Ctrl-C's notice cannot hold the signal handler (2026-12-19)

Review (remaining issues), fix-first 5: the notice for the second Ctrl-C was written on the handler
thread, so a stalled stderr kept the third Ctrl-C from being seen. It is
written from a helper thread, as the third one's is (D-202).

## D-266. Guard an output's temporary file from its creation (2026-12-19)

Review (remaining issues): the guard that removes an unpublished temporary file was made
after the bytes were streamed, so a panic while streaming left the file. It is
made as soon as the file exists.

## D-267. Count fragment joins that failed with an error (2026-12-19)

Review (remaining issues), fix-first 6: a non-fatal error in one join (a read error, a stopped
budget wait) was shown only with `--verbose`, and image reassembly counted it as
a miss. `FRAGMENT_JOIN_FAILED` and `IMAGE_REASSEMBLY_FAILED` give the counts;
they do not change the exit code, since a read error is already reported as
an unreadable region.

## D-268. Refresh the ignored 10,000-mutation PDF digest after D-229 (2026-12-19)

The ignored differential test failed after D-229. The analysis text was dumped
at 64807f4 and on this branch: only mutations 6262 and 9042 differ, both on the
second (at-limit) analysis. In 6262 the trailer opens with `<` and a garbled
byte, so `/Size` and `/Root` sit inside a hex string; in 9042 an unmatched `(`
in the trailer opens a literal string that holds `/Root`. Neither trailer has a
direct key, so the new "no direct /Root" verdict is right. The digest was
refreshed; the code did not change.

## D-269. Bound and charge the PDF `startxref` target check (2026-12-20)

Review (2026-12-20), F1: each `%%EOF` candidate checked its `startxref`
target by walking an arbitrary run of whitespace, and only 16 bytes per EOF
were charged, so a file of thousands of EOFs pointing into one long run took
seconds and `--max-work-per-candidate` could not stop it. The target token is
read within 256 bytes (`STARTXREF_TOKEN_WINDOW`) and the window is charged.
The reproduction (3000 EOFs, 256 KiB of whitespace) fell from 5.7 s to 0.03 s.

## D-270. Charge the window scans of xref entries (2026-12-20)

Review (2026-12-20), F2: finding the end of each object named by a classic
table or a type-1 xref stream entry scanned windows that were not charged.
The bytes each search reads are charged.

## D-271. Bound a PDF predictor row by the validator memory (2026-12-20)

Review (2026-12-20), N2: a PNG predictor row was bounded by a 16 MiB constant,
not by `--max-validator-memory`. It is held in memory, so it is bounded by
that limit.

## D-272. An MP4 walk stopped by its box cap is not complete (2026-12-20)

Review (2026-12-20), T1: the top-level walk ended at `MAX_TOP_BOXES` as if the
file ended there, and an unknown well-formed box ended the walk. A cap now
stops as `Capped` and is not an end; an unknown box with a printable type is
stepped over by its size, as ISO BMFF readers do. A file is complete only
when its structural problem list is empty.

## D-273. Report MP4 tracks past the track limit (2026-12-20)

Review (2026-12-20): tracks past 256 were dropped silently, so their samples
were never checked. They are named in a note and the file is not called
complete.

## D-274. A PNG palette must be whole and fit the bit depth (2026-12-20)

Review (2026-12-20), T3: `PLTE` was not checked. An indexed image needs a
palette of whole RGB triples, at least one and at most what its bit depth
indexes; otherwise it is refused. In a truecolour image a bad palette is a
failed check, and a greyscale image with one fails a check too.

## D-275. PNG chunks may be as long as the specification allows (2026-12-20)

Review (2026-12-20), T5: a chunk longer than 256 MiB was refused although the
specification allows 2^31-1 bytes. A longer length is not PNG; a shorter one
that runs past the buffer is a cut chunk, decided by a longer read.

## D-276. Bound the PNG CRC failures kept as checks (2026-12-20)

Review (2026-12-20): every bad chunk CRC became its own check, so a crafted
file could make the report grow with its chunk count. Sixteen are kept
(`MAX_CRC_CHECKS`) and the note counts all of them.

## D-277. PNG image data is one run of IDAT chunks (2026-12-20)

Review (2026-12-20): IDAT chunks after another chunk were taken as part of the
image, and the image reassembly decoder accepted a second IHDR. A later IDAT
ends the image at the chunk before it, and a second IHDR is not part of a PNG.

## D-278. A JPEG has one frame unless it is hierarchical (2026-12-20)

Review (2026-12-20), T4: a second SOF was accepted, and a frame header was not
checked against the components it names. A second frame is refused unless
the file is hierarchical (differential frames); the header must name 1 to 4
components and hold 3 bytes for each.

## D-279. Filter a session's candidates while loading it (2026-12-20)

Review (2026-12-20), T2: `--resume` parsed the whole candidate list into
memory before filtering it. The list is filtered and bounded as it is parsed,
so a large or hostile session file cannot hold more than a scan would.

## D-280. Bound the E01 reader's unreadable-chunk record and report its cache (2026-12-20)

Review (2026-12-20), N5 and fourth pass: the set of chunks already reported unreadable grew
with every bad chunk. It holds at most `MAX_REPORTED_CHUNKS`; past the bound,
a chunk counts as reported only when the last logged range covers it, so the
log may at worst name a range twice. The chunk cache always keeps the chunk
it just loaded, so the size it reports for memory accounting is at least one
chunk, however low the cap is set.

## D-281. Share the ZIP index entries and check the deadline (2026-12-20)

Review (2026-12-20), N6: each ZIP plan copied its directory's entries, which
were charged once, so the memory held was larger than counted, and matching
heads against directories did not check the deadline. Entries and tails are
shared (`Arc`) and the loops check the stage deadline.

## D-282. MP4 and splice reads in reassembly allocate fallibly (2026-12-20)

Review (2026-12-20): sample reads in MP4 reassembly and the splice window
allocated with `vec!`. They use `try_reserve`; a read that cannot be
allocated is a miss, not an abort, and only the best placement is kept.

## D-283. Check an NTFS read against its runlist before allocating (2026-12-20)

Review (2026-12-20): an NTFS attribute read allocated its declared size before
checking that the runlist covered it, and the bitmap read could exceed the
volume. A read the runlist cannot cover is refused before allocation, and only
the bitmap bytes that cover the volume's clusters are used.

## D-284. NTFS data runs must start at VCN 0 and be contiguous (2026-12-20)

Review (2026-12-20): runs with gaps or overlaps between their VCNs were
accepted, so the pieces were written in the wrong place. The metadata reader
requires the runs to start at VCN 0 and follow one another.

## D-285. Checked arithmetic in SQLite record headers (2026-12-20)

Review (2026-12-20): crafted serial types and header sizes could wrap the sums
in the SQLite placer. The sums are checked; a record that would wrap is
refused.

## D-286. Map `$LogFile` operations by record (2026-12-20)

Review (2026-12-20): matching a deallocation to its allocation searched every
operation, so the history walk grew with the square of the log. Operations are
indexed by record.

## D-287. Use the backup GPT when the primary is damaged (2026-12-20)

Review (2026-12-20): the GPT header and entry CRC-32s were not checked. The
primary is used when both match, otherwise the backup (at the primary's
alternate LBA or the last LBA) when its CRCs match. When neither matches, the
primary is still read: its partitions are worth trying, and each volume found
is checked on its own.

## D-288. Refuse a VMDK NOACCESS extent (2026-12-20)

Review (2026-12-20): a NOACCESS extent line ended the extent list, so the disk
looked shorter. Such an extent is part of the address space and cannot be
read, so the descriptor is refused.

## D-289. Probe at most 128 partitions for a filesystem (2026-12-20)

Review (2026-12-20): a GPT may list thousands of partitions, and each probe can
read a whole FAT or MFT. At most 128 are probed (`MAX_PROBED_PARTITIONS`);
the rest are listed as not probed.

## D-290. The metadata pass stops at Ctrl-C and its deadline (2026-12-20)

Review (2026-12-20): the NTFS, FAT32 and exFAT walks and the NTFS
history readers did not poll the deadline or the interrupt. `MetadataReads`
carries a `MetadataStop` (deadline and interrupt) that the long loops poll;
the rest of the MFT is counted as unscanned and history sources are skipped.
A Ctrl-C that stops the pass marks the run interrupted
(`METADATA_INTERRUPTED`).

## D-291. The fragment footer scan reads only the heads' windows (2026-12-20)

Review (2026-12-20): the footer scan read one range up to the farthest head
window, a footer straddling two chunks could be missed, and the scan did not
check the deadline. The windows are merged and only chunks that meet one are
read; every footer that starts in a chunk is found with the plan's overlap;
the deadline is checked per chunk.

## D-292. A command-line argument that is not UTF-8 is escaped (2026-12-20)

Review (2026-12-20): `std::env::args` panics on an argument that is not valid
UTF-8. The report's argv is built from `args_os`; on Unix invalid bytes are
written as `\xNN`.

## D-293. Refuse a report named as the next image segment (2026-12-20)

Review (2026-12-20): a report, session or log written beside an E01 or split
set under the name of its next segment would be read as part of the image the
next time it is opened. That name (the next E01 extension, or a split number
below the first or one past the last) is refused.

## D-294. `info` escapes control characters (2026-12-20)

Review (2026-12-20): `info` printed volume labels and file names raw, so they
could drive the terminal. Each line is sanitized as `docs/UI.md` promises;
line breaks are kept.

## D-295. `info` reports volumes that failed to parse (2026-12-20)

Review (2026-12-20): a recognised volume that failed to parse disappeared from
`info`. Each is reported as `VOLUME_PARSE_FAILED` and the command exits 3.

## D-296. Compare output paths through missing directories (2026-12-20)

Review (2026-12-20): the guard that keeps outputs off the input compared
canonical paths only when the path existed, so `out/../disk.img` through a
missing `out/` was not seen. The longest existing prefix is canonicalized and
the rest is normalised by name.

## D-297. `--json` prints the partial report on an abort (2026-12-20)

Review (2026-12-20), F26: an aborted scan wrote its partial report but printed
no NDJSON lines. The lines are built from the partial report.

## D-298. `--no-fs` with a filesystem mode is a usage error (2026-12-20)

Review (2026-12-20): `--no-fs --mode unallocated` (or `allocated`) was refused
only after the image was opened, with exit 1. It is a usage error (exit 2)
before anything is opened.

## D-299. Release the held log once and say what was dropped (2026-12-20)

Review (2026-12-20), N1: a second release of the held log replaced an open log,
and bytes past the hold limit were dropped silently. Only a held log is
released, and the released log says how many bytes were not kept.

## D-300. Tooling fails closed (2026-12-20)

Review (2026-12-20), N7 and T6: `perf_gate.py` printed green when its binary,
thresholds or baseline were missing; `check-msrv.sh` passed without the
toolchain; `fetch_cfreds.sh` skipped SHA-1 checks without `sha1sum`. Each is
now an error; skipping the MSRV check takes `LAZARE_SKIP_MSRV=1`. The dead
`BASELINE` constant was removed from `perf_gate_o.py`.

## D-301. The schema counts four newer counters (2026-12-20)

Review (2026-12-20), F6: `report.schema.json` said five newer stats counters;
there are four.

## D-302. The work meter covers JPEG, PNG, SQLite and the index judge (2026-12-20)

Review (2026-12-20): the JPEG, PNG and SQLite analyzers and the JPEG and PNG
decode checks took no meter (D-194), and index-guided reassembly judged its
bytes with none. Each pass is charged before it runs: the JPEG walk once, the
PNG walk and inflate twice, the SQLite header, and the JPEG and PNG checks
twice. The judge uses one meter of `--max-work-per-candidate`; a spent budget
leaves the file unplaced and is named in the stage's warning. Decoded pixels
stay bounded by `--max-validator-memory`, not the meter, so a large valid
photo needs no larger work budget than before.

## D-303. Read an image head only within its extent (2026-12-20)

Review (2026-12-20): `decoder_bytes` read up to 16 MiB from the source, so an
unallocated scan could read allocated bytes past the candidate's extent. It
reads only up to the extent's end.

## D-304. Tests for D-254, D-258 and D-261 (2026-12-20)

Review (2026-12-20), N3: three fixes had no test although existing fixtures
reach them. `d254_*` checks what a post-pass gets of `--time-budget`,
`d258_*` allocates a cluster inside a PNG CRC join's tail, and `d261_*` runs
image reassembly past its deadline. The second and third were checked to fail
with their fix removed.

## D-305. Accept the E01 all-or-nothing checksum rule (2026-12-20)

Review (2026-12-20), N4: D-239 refuses a segment that stores some checksums
and leaves others zero. Genuine libewf and EnCase 6 output and the project's
writer store all of them, and no writer that mixes them is known; accepting a
mix would let a forged segment skip the checks it zeroes. The rule stays, and
LIMITATIONS.md names it. A sample from another writer would be added to the
corpus if one appears.

## D-306. Probabilistic image reassembly counts its rollback state (2026-12-20)

Review (2026-12-20, third pass), R2: the JPEG and PNG reassembly decoders
kept rollback snapshots, pending segments and row buffers that the
`held = need * 3` estimate did not cover. Each decoder now reports the bytes
it holds (snapshots, pending data, the current and previous PNG rows), the
search charges a reservation for them as it goes, and a branch that would
exceed it stops like any other over-budget branch. The number of snapshots
per run is capped.

## D-307. Charge the source's index and buffers before the working pool (2026-12-20)

Review (2026-12-20), R2: the E01 chunk table, VHD block table, VMDK grain
directories and table cache, the per-reader inflate buffers and the volume
maps lived outside `--max-memory`, so the option was not a cap on total
memory. `ImageSource::retained_bytes` reports what a container keeps for a
given number of concurrent readers, and the scan subtracts it, the container
cache, the volume maps and the scan plan from `--max-memory` before it sizes
the working pool. A scan whose pool would fall below 4 MiB stops at once
with a message that names each part and the value to use. The E01 inflate
input buffer is 256 KiB (four windows) instead of 1 MiB. The metadata pass
subtracts the same held bytes from its own limits.

## D-308. Bound filesystem detection reads by --max-memory (2026-12-20)

Review (2026-12-20), R2: a FAT table, an NTFS bitmap or a long `$MFT` run
was read whole during detection whatever `--max-memory` said, and the retained
FAT and free-run caps were constants. Detection now takes `--max-memory`:
one metadata read may use a quarter of it, the free-run maps and FAT tables
kept for the scan together a quarter more, and a volume that needs more is
reported as unparsed with a message that names `--max-memory`. The metadata
pass caps each read at the memory it has left.

## D-309. The candidate list and carve results are charged (2026-12-20)

Review (2026-12-20), R2: the candidate list, the discovery scratch buffers
and the carve result records were uncharged. Discovery reserves its hit lists
and chunk reads for the duration of the stage, and sizes its task batch (up
to 64 tasks) to fit three quarters of the pool, so at the 16 MiB minimum it
searches one chunk at a time. Batching never changes which candidates are
found (H-12b), so sessions stay compatible. The candidate list is capped at a
quarter of the pool and charged while carving runs; a longer list is cut with
`CANDIDATE_LIMIT`. Carve results are charged batch by batch, up to half of the
pool; when the next batch would not fit, the remaining candidates are not
carved and `CANDIDATE_LIMIT` says how many. These long-lived charges also
lower the largest request the pool accepts, so a request that only fitted
before them fails at once as too large instead of waiting for memory that is
never given back.

## D-310. Rebuild a crop repair when it is written (2026-12-20)

Review (2026-12-20), R2: a JPEG or PNG crop repair kept its whole replacement
in the carve record until the write stage, outside the pool. The record now
keeps only that the file is a crop repair; the write stage reserves the
memory, reads the prefix again and rebuilds the repair, which is
deterministic. The recorded SHA-256 proves the rebuild matches; a mismatch is
reported as `SOURCE_CHANGED` like any other changed source.

## D-311. NTFS history readers stay inside their memory (2026-12-20)

Review (2026-12-20), R2: the `$LogFile`, `$UsnJrnl` and VSS readers were
admitted at their read size but kept two to three times that while parsing.
Each reader splits its work memory between what it reads and what it keeps
(records, operations, images, names), so its peak stays inside the memory
the metadata pass has. The USN index counts each kept name.

## D-312. Index-guided reassembly reserves its working window (2026-12-20)

Review (2026-12-20), R2 and R5: the reassembly stage copied each volume's
free space, read MP4 indexes up to 64 MiB with their sample lists, kept a
SQLite page cache of up to 64 MiB and a ZIP splice chunk of at least one
cluster, all outside the pool. The copy of a volume's free space is charged
for the stage; each head reserves its planning and walking window first
(one sweep read plus the format's index, cache or splice buffer, each sized
from the pool) and then its file buffer, and a head that does not fit is
counted as over `--max-memory`. The ZIP splice no longer copies the extent
list.

## D-313. Imaging checks its buffers against --max-memory (2026-12-20)

Review (2026-12-20), R2: `lazare image` allocated its `--chunk-size` buffer
(up to 256 MiB) on top of the source's index. Before anything is written it
checks that the source's retained bytes, its cache and one chunk fit
`--max-memory`, and stops with a message otherwise.

## D-314. Fragment recovery charges its PNG heads (2026-12-20)

Review (2026-12-20), R2 and the fourth-pass addendum: the PNG chunk-CRC
oracle read an 8 MiB head per candidate outside the pool. The classification now reads every PNG head into one buffer charged for the
stage, and the join search charges the head it keeps. Both read at most a
quarter of the largest request the pool accepts, and 8 MiB at most. When the
pool cannot hold the buffer, `FRAGMENT_RECOVERY_SKIPPED` says the PNG heads
were not checked. A head buffer the allocator refuses after the pool granted
it ends the scan, as D-346 decided. The stage is sequential, so the outcome stays deterministic.

## D-315. A resumed session is read inside --max-memory (2026-12-20)

Review (2026-12-20), R2: a 103 MiB session took about 608 MiB while it was
parsed. D-279 already keeps only the requested candidates up to the limit.
A load now reserves half of the pool: the session file may be at most a
quarter of it, and the candidates kept while parsing take at most another
quarter (each counted with its strings). Later candidates are dropped and
`CANDIDATE_LIMIT` says how many were kept. The discovery's lists of extents,
volumes and types are kept no longer than this run's plus one, so a longer
list still fails the compatibility check without being held.

## D-340. Every budget wait honours the run's stop (2026-12-20)

Review (2026-12-20), R3: `MemoryBudget::reserve` waited with no stop, so a
writer, the footer scan or a stitch could sit on a full pool after Ctrl-C or
the time limit. Production code reserves through `reserve_interruptible` or
`reserve_or_stop`, which treats a stop as "nothing to do" and leaves no
permit held. `reserve` stays for tests only; `Stop::never()` stands in where
a caller has no stop.

## D-341. Session save and load stop on Ctrl-C (2026-12-20)

Review (2026-12-20), R3: the session fingerprint, the per-candidate prefix
checks on load and the write on save ran to the end after a stop. They poll
the stop before each block and each candidate. A stopped load loads no
candidates; a stopped save writes no session file and says so, because a
half-written session cannot be resumed.

## D-342. Display events never block the scan (2026-12-20)

Review (2026-12-20), R3: a blocking send on the 4096-event UI queue let a
slow terminal or log hold the scan. Display events are offered for up to
250 ms; while the queue stays full they are dropped and counted, and the
renderer says how many lines were dropped once it has caught up. A dropped
finding is not marked shown, and the closing list, sent after the scan
with a blocking send, prints it, so the findings still equal the report. A
dropped phase end is still applied. Output data (`--output -`) and the log release
keep a blocking send, because dropping them would lose content.

## D-343. Check the VMDK extent that was opened, not its name (2026-12-20)

Review (2026-12-20), R7: an extent was canonicalized, checked against the
descriptor directory and then opened by path, so a symlink swapped in
between could open a file outside it. The extent is opened first and the
opened handle's own path is checked (`/proc/self/fd` on Linux, `F_GETPATH`
on macOS, `GetFinalPathNameByHandleW` on Windows). Elsewhere on Unix the
handle must be the same file (device and inode) as the checked path. A
mismatch refuses the image.

## D-344. Normalise Windows device spellings in the same-device guard (2026-12-20)

Review (2026-12-20), R8: `\\?\C:`, `//./PhysicalDrive0`, `C:` and `C:\` were
not seen as the device behind `\\.\C:`, so an output there could pass the
guard. Forward slashes become backslashes, the `\\?\` and `\\.\` prefixes are
treated alike, and a bare drive letter or drive root means the volume.

## D-345. install.sh checks the attestation whenever it can (2026-12-20)

Review (2026-12-20), R9: SHA256SUMS comes from the same release as the
archive, so it only catches a damaged download. `LAZARE_VERIFY_ATTESTATION`
now defaults to `auto`: when the GitHub CLI is installed and signed in, the
attestation is verified and a failure stops the install. `1` requires it,
`0` skips it. `LAZARE_SHA256` pins the archive's checksum from a source the
user trusts. With neither, the installer says that only the release's own
checksum was checked. `scripts/test_install.sh` runs the cases against a
local fake release in CI and the gate.

## D-346. A failed fragment head allocation ends the scan (2026-12-20)

Review (2026-12-20), R4: in `fragments/head.rs` a failed `try_reserve_exact`
under a held permit returned a probe miss, so the candidate was passed over
without a word. It returns `AllocationFailed`, which ends the scan as D-186
does elsewhere. The `Option` paths in `joins.rs` and `gap.rs` keep their
miss: changing them touches the memory accounting being reworked under
D-306 to D-339.

## D-440. Resume an interrupted `lazare image` copy (2026-12-20)

An interrupted copy used to be thrown away, so a multi-hour acquisition
started over after a Ctrl-C, a crash or a full disk. The copy is now written
to `FILE.lazare-partial` beside the output, and a state file
(`FILE.lazare-resume.json`) records how far it got: the media bytes done,
their SHA-256, the unreadable ranges so far, the elapsed time and the source
it came from. The state is saved every `--checkpoint-every` bytes (1 GiB by
default), at least every two minutes, and at a stop, always after the image
bytes are flushed and synced, with an atomic rename. `--resume` continues from
the last state; the finished image, its hashes and its map are those of one
uninterrupted copy (the map adds `resumes`). The hashes are not serialized:
the copied part is read back on resume, which also proves it is intact. A run
without `--resume` refuses to start over a kept copy unless `--force`
discards it; stdin is never kept, because it cannot be read again.

## D-441. Resume an E01 at a chunk boundary (2026-12-20)

The E01 writer keeps a partly filled chunk and the open table in memory, so a
checkpoint is taken only at a chunk boundary, and the copy loop shortens its
read to reach one. The checkpoint records the writer's layout (the closed
section groups, the open group's chunks, the file length, and the length and
SHA-256 of the header sections, which hold the acquisition time and set
identifier of the first run). A resume replays the partial file: the header
must hash to the recorded value, every closed `sectors`/`table`/`table2` group
must re-encode to the bytes on disk, and every chunk is inflated (or its
Adler-32 checked) to rebuild the MD5, SHA-1 and SHA-256. The writer then
continues at the recorded file length; bytes after it (a crash between a write
and a checkpoint) are cut off. The case fields and compression belong to the
first run and cannot be given again.

## D-442. A resume state must describe this run (2026-12-20)

A state is used only when its format and version are known and it names the
same source size, source container format, output format and `--sparse`, and
the files backing the source still have the size and modification time
recorded for regular files. Anything else is refused with the reason and the
advice to start again with `--force`; nothing is changed by a refusal.

## D-443. One run per output (2026-12-20)

Two runs writing the same partial file would corrupt it silently. A lock file
(`FILE.lazare-lock`) is held for the whole run: `flock` on Unix (with a check
that the locked file is still the one at that path, so a removed and recreated
lock is not shared) and an unshared open on Windows. `rustix` is now used on
every Unix for this, not only on Linux.

## D-444. Compare the copied part with the source before continuing (2026-12-20)

A source with the same size and timestamp can still have changed (a device
has no timestamp at all). Before a copy continues, 16 windows of 1 MiB spread
over the copied part (the last one ending at the checkpoint) are read again
from the source and compared with the partial file; `--resume-check full`
compares every copied byte. A range recorded as unreadable, or unreadable now,
is skipped, and a check that compared nothing is refused.

## D-445. Reserved (2026-12-20)

Not used.

## D-446. Write the SHA-1 `digest` section in E01 output (2026-12-20)

E01 output now has a `digest` section (MD5, SHA-1, 40 bytes of padding and an
Adler-32) before the `hash` section, as libewf writes it. `ewfinfo` and
`ewfverify` read and match both hashes; the summary and map add the SHA-1.

## D-447. Check the hashes an E01 source stores (2026-12-20)

The E01 reader now reads the MD5 of the `hash` section and the MD5 and SHA-1
of the `digest` section. `lazare image` hashes the data it reads from such a
source with MD5 and SHA-1 as well and reports, in the summary and in the map's
`source_stored_hashes`, whether each stored value matches. A difference is
exit status 5 with a warning, unless ranges were unreadable (status 3; a
zero-filled range also changes the hash). A hash section whose own Adler-32
fails is not used and is reported; it does not stop the image from opening,
because the media is checked chunk by chunk. Two segments storing different
values are reported the same way. The EnCase 7 `xhash` section is not read.
Checked against an `ewfacquire` image in `tests/fixtures`.

## D-448. `lazare image --hash-only` (2026-12-20)

A stored hash is worth checking without writing a copy, as `ewfverify` does.
`--hash-only` reads the whole source, prints its SHA-256, MD5 and SHA-1, and
checks an E01's stored hashes, with the same exit statuses; it takes no `-o`
and writes nothing. It is an option of `lazare image`, not a subcommand, so
it does not overlap a general `verify` command.

## D-410. User-defined signatures in a TOML file (2026-12-20)

B-10 asked for custom signatures. `--signatures FILE` reads `[[signature]]`
tables with `name`, `extension`, `description`, `header`, `header-offset`,
`footer`, `require-footer` and `max-size`. TOML was chosen because `--config`
already reads it (D-158) and a hex string is easy to write and to review.
A header is 2 to 64 bytes of hex, `??` matches any byte, and it must start
with two fixed bytes, which are the bytes searched for; a footer is 2 to 64
fixed bytes. `max-size` is required, because a header with no footer and no
limit would carve to the end of the extent. The file is capped at 1 MiB and
64 definitions, `header-offset` at 4096 and `max-size` at 1 TiB; names are
lowercase, unique and cannot be a built-in type or `custom`. Any error is a
usage error (exit 2) that names the file, the line and the key. Custom
carves are reported under one new type, `FileType::Custom`, with the
definition's name beside it, rather than one type per definition, so the
type list, the schema and `--types` stay fixed. Schema 1 has no `custom`
type, so `--report-schema 1` with `--signatures` is refused.

## D-411. Carve custom signatures in a pass of their own (2026-12-20)

The built-in pipeline ranks, deduplicates and validates candidates by type,
and none of that applies to a byte pattern with no parser. Custom
signatures are searched in one more pass over the same extents after the
built-in carves are joined, reading 1 MiB windows (charged to
`--max-memory`) with an overlap of the longest header. A carve runs from the
header (less `header-offset`) to the end of the first footer, or, with no
footer found, to the smaller of the definition's `max-size`, `--max-size`,
`--max-truncated-size` and the extent's end; with `require-footer` such a
header is dropped. One definition's carves never overlap each other; they may
overlap built-in carves and other definitions', and `--dedupe-hashes`,
`--min-score` and nested suppression do not apply to them. A carve is never
`verified`: it is `structural` with its footer and `partial` without one,
with `validity_reason` `custom_footer_found`, `custom_footer_not_found` or
`custom_no_footer`, and a fixed score of 50. Header matches count toward
`--max-candidates` together with the built-in candidates, and the limit
leaves the run incomplete with `CANDIDATE_LIMIT`. `--verified-only` keeps
none, so the pass is skipped with `CUSTOM_SIGNATURES_SKIPPED`, which like
D-263 leaves the run incomplete (exit 3): a search that was asked for did not
run.

## D-412. Report the definition used (2026-12-20)

A custom carve's report entry has `signature` (the definition's name), its
NDJSON line the same field, and CSV a new last column `signature`, empty for
built-in types; schema 2 readers that ignore unknown fields are unaffected,
and the column is appended so earlier columns keep their positions. The file
name is `{seq}_{name}_{offset}.{extension}`. `options.custom_signatures`
records the file's path, its SHA-256 and every definition as parsed, so a
report shows exactly what was searched for. The JSON Schema lists all three.

## D-413. `lazare signatures --signatures FILE` (2026-12-20)

A definition file can be checked without a scan: `lazare signatures
--signatures FILE` prints the built-in table and then the file's definitions
with their header, footer and limit, or the same usage error a scan would
give.

## D-414. `lazare verify` (2026-12-20)

B-08 listed no way to check carved files later. `lazare verify DIR` reads
`DIR/SHA256SUMS` (written by `--manifest`) and, with `--report FILE`, the
report's `files[]` paths and hashes, and re-hashes every file listed. A file
is `OK`, `FAILED` (another hash), `MISSING`, `ERROR` (unreadable, not a
regular file, or a path that is absolute, has `..`, or goes through a
symlink) or, when both lists are given and disagree or only one names it,
`INCONSISTENT`. `--strict` also walks `DIR` and calls every other regular
file `UNLISTED`, the manifest and report themselves excepted. Paths are
never followed out of `DIR`, so a crafted manifest cannot read other files.
Only problems are printed unless `-v`; `--json` prints one NDJSON line per
file and a summary line. With neither a manifest nor a report it is an error
(exit 1).

## D-415. Exit status 5 for a failed verify (2026-12-20)

`lazare verify` exits 0 when every file matches and 5 when any does not, so a
script can tell a mismatch from a usage error (2) or a runtime error (1).
`lazare image` uses the same status when an E01 source's stored hash differs
from its data (D-447), so 5 means a hash mismatch for both commands; the
other statuses are unchanged.

## D-416. Shell completions and manual pages from the clap definition (2026-12-20)

`lazare completions SHELL` (bash, zsh, fish, PowerShell, elvish) and
`lazare man` are generated from the same clap command as `--help`, so they
cannot drift from the options. This adds `clap_complete` and `clap_mangen`
(and `roff`), all MIT OR Apache-2.0 from the clap project with MSRV 1.85,
rather than hand-written scripts. `lazare man` prints lazare(1); with
`--output DIR` it writes `lazare.1` and one `lazare-COMMAND.1` per command,
each atomically and owner-only like other outputs.
## D-370. Read ext2, ext3 and ext4 (2026-12-20)

Feature request (2026-12-20): ext4 was scanned raw, so live files were carved
again and nothing was known of deleted ones. The kind comes from the feature
flags: no journal and no ext4-only feature is ext2, a journal without one is
ext3, anything else ext4. Free space comes from the block bitmaps, and the
cluster numbers in the report count from block 0 (the bigalloc cluster where
there is one). APFS was dropped from the request; XFS follows separately.

## D-371. Validate the superblock geometry before any read (2026-12-20)

Every superblock field that sizes a later read or allocation is checked: the
block size (1 KiB to 64 KiB), the cluster size, blocks and inodes per group,
the inode size, the first data block and the block count. A volume of more
than 2^20 groups (128 TiB at 4 KiB blocks) is refused, since its descriptors
are kept, about 40 bytes each. An unknown incompatible feature and an
external journal device are refused, as the kernel refuses them.

## D-372. Detect ext at byte 1024 and check its checksums (2026-12-20)

The superblock leaves the first sector to the boot code, so detection reads
byte 1024 after the FAT and NTFS probes fail. With `metadata_csum` the
superblock, descriptors, bitmaps, inodes, extent blocks and directory blocks
carry CRC32C; with `gdt_csum` the descriptors carry CRC16. A bad superblock
checksum refuses the volume; a bad descriptor or bitmap makes its group count
as in use; a bad inode or extent block is noted on the entry. A bare ext magic
with no valid superblock is still named as a volume Lazare cannot read.

## D-373. Stream the block bitmaps group by group (2026-12-20)

No whole-volume bitmap is held: each group's bitmap is read, turned into
merged free extents and dropped, under the existing cap on free extents. A
`BLOCK_UNINIT` group's bitmap is computed as the kernel does
(`ext4_init_block_bitmap`): only its superblock backup, descriptor table and,
outside `flex_bg`, its own bitmaps and inode table are in use. The free
extents match `dumpe2fs` on nine fixtures: ext2, ext3, ext4 at 1 KiB and
4 KiB blocks, `meta_bg`, bigalloc, uninitialised groups, a volume left dirty
and two `debugfs` deletions.

## D-374. Replay a dirty volume's journal in memory (2026-12-20)

A volume with `needs_recovery` set was not unmounted cleanly, so its bitmaps
on disk are older than the journal. Committed transactions are read from the
jbd2 log (v2 and v3 tags, revoke records, escaped blocks, the fast-commit
area left out) and laid over the disk reads; nothing is written. At most
256 MiB of log is read. A journal that cannot be read, or an external one, is
named in the details, and free space is then as last written.

## D-375. What an ext volume keeps unread (2026-12-20)

Encrypted files are skipped, since their bytes are not the file. Inline data
up to 60 bytes is returned whole from the inode. Directories that are
encrypted or hold inline data are not searched for names. An extent tree
deeper than five levels, or a map of more than 4096 tree or indirect blocks,
is cut and the entry noted `ext4_block_map_incomplete`.

## D-376. Fall back to a backup superblock (2026-12-20)

When nothing is found at byte 1024, group 1's backup is tried for each block
size, with the default group of `8 × block size` blocks and then smaller
power-of-two groups down to 256 (`mke2fs -g`); a candidate counts only when
its own block size, group size and group number agree. The kernel does not
rewrite backup descriptors, so through a backup the primary descriptor table
is preferred wherever a descriptor checksum proves it right; a group known
only from the stale backup that says it was never used counts as in use. The
details name the backup.

## D-377. Read extent trees and indirect maps with bounds (2026-12-20)

Extent nodes are checked for their magic, entry count, depth (at most five)
and tail checksum; indirect blocks are walked to three levels. Every run is
checked against the volume, uninitialised extents read as zeros, and at most
4096 tree or indirect blocks are read for one file.

## D-378. Scan the journal for every committed transaction (2026-12-20)

The log is read as a ring from its first block. A transaction counts only
when its descriptor and commit blocks carry the same sequence at the places
the tags imply, no data block slot holds the journal magic, and a commit
closes it; with v3 checksums each tag's CRC32C must match its block. The scan
starts at the header whose predecessor in the ring has another sequence, so
an old transaction behind the head is not read as new. At most 65,536
transactions and 2^20 block copies are kept.

## D-379. Gather names from directory blocks and their slack (2026-12-20)

A directory entry removed by the kernel is merged into the record before it,
so its name stays in that record's slack. Directory blocks are walked
breadth first from the root, live records and the names in slack both taken,
with the checksum tail skipped; journal copies of directory blocks are read
the same way. A name is checked against the inode count and kept only for
the inode it names.

## D-380. Recover deleted inodes from journal copies (2026-12-20)

The kernel clears a deleted file's extents and size, so the inode table holds
nothing to read. The journal often keeps an older copy of the inode table
block, from before the deletion: each committed copy is decoded, the newest
copy whose inode is free now and still has a map is used, and its blocks are
read only if the bitmap shows them free and the first bytes are a known
signature. Such entries have `metadata_source` `ext4_journal_inode` and the
note `ext4_inode_from_journal`.

## D-381. Recover deleted inodes that kept their map (2026-12-20)

A deletion made with `debugfs` leaves the map
in place. The inode table is scanned, within `max_mft_scan_bytes`, for free
inodes with a map; they have `metadata_source` `ext4_inode`. The scan reports
through the same warning codes as the `$MFT` scan when it is cut short.

## D-382. Hostile ext volumes: tests and fuzz targets (2026-12-20)

On-disk data is untrusted. Tests cut each fixture at eleven lengths, flip
bytes in 216 copies with a fixed seed, and set six superblock fields to
impossible values with the checksum kept right; each must parse or be refused
without a panic, read nothing outside the image and finish in seconds. Two
fuzz targets, `ext4_volume` (detection, free space and replay) and
`ext4_metadata` (deleted-file recovery), run with the others, seeded with
small `mke2fs` images.

## D-383. The CLI scans ext volumes end to end (2026-12-20)

`lazare scan` on an ext4 image reports the volume, scans its free space by
default and, with `--recover=metadata`, writes every deleted file of the
fixture byte for byte under its original name in the report.

## D-384. Read XFS volumes (2026-12-20)

Feature request (2026-12-20, James): XFS, in its own branch after ext4. XFS
was scanned raw, so live files were carved again and nothing was known of
deleted ones. The superblock sits at byte 0 of the volume, so the probe tries
`XFSB` before the ext probe at byte 1024, and the magic leaves the list of
foreign signatures. The cluster is the filesystem block, numbered from 0 as
the volume's block addresses are when the groups are laid end to end.

## D-385. Validate the superblock before any read (2026-12-20)

Every field that sizes a later read or allocation is checked against its log
and its neighbours: the version (4 or 5), the block size (512 B to 64 KiB),
the sector size (at most the block size), the inode size (256 to 2048 bytes,
512 at least on version 5), the group size (at least 64 blocks), the group
count (1 to 2^20), the data block count against the groups and the directory
block size. A version 5 superblock must pass its CRC32C, and an unknown
incompatible feature refuses the volume, as the kernel refuses it.

## D-386. Walk every B+tree with bounds (2026-12-20)

The free-space, inode and block-map trees share one walker. Before a record
is used, each block is checked for its magic, its level against the parent's
and its record count against the room in the block; on version 5 also its
CRC32C, its own block number, the volume UUID and, for a block map, the
owning inode. A block is read once (a visited set), at most nine levels are
followed, and each walk has a block budget, sized from the group for the
group trees and from the run-list cap for a block map.

## D-387. Free space from the free-space trees and the free list (2026-12-20)

Each group's AGF gives the root of the tree of free extents by block number;
its records, plus the blocks on the group's free list, are the free space, as
`xfs_db freesp` counts it. A group whose AGF, free list or tree fails a check,
or whose runs overlap, is left out of the free map as a whole: its space is
not scanned, and the details name how many groups were dropped. A group whose
free count differs from its records is kept and named in a warning. The free extents match `xfs_db` on four
fixtures: version 5 at 4 KiB and 1 KiB blocks, a fragmented volume and a
version 4 volume.

## D-388. Check the log, never replay it (2026-12-20)

The newest log record is found by the cycle numbers of the log blocks and a
backward search for a record header. A clean volume ends with a single
unmount record. Anything else, an external log, or a log that cannot be read
is named in the details, and a dirty log adds a warning: free space and
deleted files are as last written to disk. Unlike ext (D-374), the XFS log
holds logical changes, not block copies, so replaying it would need most of
the kernel's recovery code; that is left out.

## D-389. Freed inodes keep their extent records (2026-12-20)

The kernel clears a freed inode's mode and size but leaves its fork, so the
extent records stay in the inode's literal area until the slot is reused.
Records are read from the start of the fork until a zero record; each must
lie inside the volume and follow the one before in the file.

## D-390. Freed inodes whose map is a B+tree (2026-12-20)

A file with more extents than the inode holds keeps the root of a block-map
tree in its fork. The format byte of a freed inode is not trusted, and the
fork split is gone, so each possible root size is tried and one is accepted
only when every child pointer leads to a block that passes the checks of
D-386 with the inode as owner. The entry is noted `xfs_block_map_tree`, and
`xfs_block_map_incomplete` when part of the tree could not be read.

## D-391. Names from directory blocks (2026-12-20)

Directory data blocks are found by walking the live directory tree from the
root, breadth first, within the directory's size. Live entries name the
inodes that are still in use. A removed entry becomes a free region whose tag
and length overwrite the high four bytes of the inode number, so only the low
32 bits survive; a name is kept for a freed inode whose number has those low
bits. Within a merged free region the kernel writes the region's tag at each
new end, so an entry is accepted when its tag points at itself or at the
start of its region. Short-form directories inside an inode keep no removed
names.

## D-392. Find freed inodes through the inode trees (2026-12-20)

Each group's AGI gives the root of its inode tree, whose records mark every
free slot (sparse chunks included). Only those slots are read, within
`max_mft_scan_bytes`, so a large volume is not read inode by inode, and the
scan reports through the same warning codes as the `$MFT` scan when it is cut
short. An inode that fails its checksum or its own number is counted as
skipped. Entries have `metadata_source` `xfs_inode`.

## D-393. A cleared size: run to the last block, then trim (2026-12-20)

With the size gone, an entry runs to the end of its last block and carries
the note `xfs_size_from_extents`. When the validator finds the end of the
content before that, the metadata pass trims the entry to that end, so a
recovered file is byte-exact rather than padded with the block's slack.

## D-394. Blocks still free, a known head (2026-12-20)

An entry is kept only when its first bytes are a known signature. Each of its
blocks is checked in the free map: blocks in use count as overwritten, and a
block in a group left out of the map (D-387) makes the allocation state
unknown rather than free.

## D-395. Hostile XFS volumes: tests and fuzz targets (2026-12-20)

Tests cut each fixture at eleven lengths, flip bytes in 120 copies with a
fixed seed (aimed at the group headers and the first 256 KiB), and set eight
superblock fields to impossible values with the checksum kept right; each
must parse or be refused without a panic, read nothing outside the image and
finish in seconds. Two fuzz targets, `xfs_volume` (detection, free space and
log) and `xfs_metadata` (deleted-file recovery), run with the others, seeded
with the heads of the fixtures.

## D-396. The CLI scans XFS volumes end to end (2026-12-20)

`lazare scan` on an XFS image reports the volume, scans its free space by
default and, with `--recover=metadata`, writes every deleted file of the
fixture byte for byte, with the original name where its directory kept one.

## D-470. ext4: keep only the group descriptors the image holds (2026-12-21)

A superblock can declare billions of groups. The descriptor table was sized from that count before any block was read, so a tiny hostile image could ask for gigabytes. Descriptors are now materialised only from descriptor blocks that are present, gaps filled only when a later block exists. Free clusters are counted from the clusters actually inside the image, so `free_clusters` and `free_extents` agree on a truncated volume, and groups past the readable end are counted and reported once ("group(s) past the end of the image counted as in use").

## D-471. ext4: check where a descriptor points, as the kernel does (2026-12-21)

A descriptor with a valid checksum could still name any block as its bitmap or inode table. Following `ext4_check_descriptors`, the block bitmap, inode bitmap and inode table must lie inside the volume, inside their own group unless flex_bg is on, and outside the holder group's superblock and descriptor blocks; two groups whose metadata ranges overlap are both refused. A bitmap that does not mark its own group's metadata in use (`ext4_valid_block_bitmap`) is not trusted: the group counts as in use and the report says how many. A refused descriptor drives no bitmap read and no inode read.

## D-472. ext4: scan inode tables group by group (2026-12-21)

The deleted-inode scan walked inode numbers up to the declared count, charging reads for groups whose descriptor was unusable. A huge declared inode count with default limits took about 20 s on a small image. The scan now skips a whole group when its descriptor is not usable and stops on the scan budget, so the declared count no longer drives the work.

## D-473. ext4: every candidate costs work, and the loop stops on it (2026-12-21)

Only extent runs were charged to `max_work_bytes`, and the candidate loop never looked at the budget. Tree nodes read for a map, inode reads for candidates and bitmap reads are now charged, and the loop ends when the work budget, the deadline or the entry cap is reached; candidates it did not reach are counted as unscanned.

## D-474. ext4: names on volumes without file types in directory entries (2026-12-21)

The name walk descended only into entries whose file type said "directory", so on classic ext2 (`^filetype`) it never left the root. An entry with an unknown type is now resolved through its inode, with the visited set bounded by the candidate cap.

## D-475. ext4: bitmap reads in recovery are cached and charged (2026-12-21)

The allocation check cleared its bitmap cache and re-read bitmaps without charging them. A small FIFO cache now holds recent bitmaps and every bitmap read is charged to the work budget.

## D-476. ext4: a journal replay that stopped early is reported as partial (2026-12-21)

A replay could end at the deadline, the read budget or the transaction limit and still be reported as if complete. The journal reader now records that it stopped (and refuses reads past the budget or after the stop), the details say the replay stopped before the end of the log, and block copies whose tag checksum failed are counted. A warning says free space and deleted files may be as last written to disk.

## D-477. ext4: a tree node with no old-enough journal copy is read from disk (2026-12-21)

When a historical view of an inode needed an extent-tree node and the journal had no copy old enough, the node was not read at all, so the old map was lost. It now falls back to the on-disk block, as the current view does.

## D-478. ext4: fixtures for 64 KiB blocks, ext2 without file types, external journals (2026-12-21)

Added `ext4_64k` (64 KiB blocks) and `ext2_nofiletype` fixtures, a test that an external journal is reported and not read, and invariant checks in the mutation test (extents sorted and non-overlapping, free clusters matching free bytes, free not above total). A checksum-v2 journal, backup superblock with meta_bg and 1 KiB bigalloc through a backup were not added: the first needs a kernel-written journal, the fixture for the second has a single group, and the third is not reachable because backups of bigalloc volumes are not searched (documented in LIMITATIONS).

## D-479. XFS: the name walk stops at the candidate cap and charges what it reads (2026-12-21)

`read_directory` gathered every name of every directory block before applying the cap, so one hostile directory could hold several times the work budget in names. The block loop now stops once the names held reach `max_candidates`, the walk stops when the cap is full, and the work budget is charged per directory block actually read instead of per block attempted.

## D-480. XFS: the inode scan ends at its budget and counts what it left (2026-12-21)

The scan broke out of one group at the budget or cap but went on reading every later group's inode tree, and slots past the cap were dropped without a count. The scan now ends at the scan budget, the work budget or the cap; free slots it did not read and every slot of the groups it did not reach count as unscanned, and groups starting past the image are counted once. Inode tree records whose chunk does not fit the group (`xfs_verify_agino`) are skipped, inode tree reads are charged, and a freed inode's possible tree roots read each child pointer once (the sizes overlap) with the stop polled between sizes.

## D-481. XFS: groups past the image counted once; free clusters from clamped runs (2026-12-21)

A tiny image declaring 2^20 groups drove a million failed AGF reads and set inserts. Groups lie in order, so the first group starting past the image marks it and every later group unknown in one step, with its own warning. `free_clusters` is now counted from the runs as clamped to the image, so it matches `free_extents`.

## D-482. XFS: refuse the metadata directory tree and zoned devices (2026-12-21)

The accepted incompat mask (0x3ff) included features the reader only named. The metadata directory tree (0x100) and zoned realtime devices (0x200) move structures the reader uses, so such volumes are refused, as a kernel that does not know a feature refuses to mount. File range exchange (0x40) adds only log items, which are not replayed, and parent pointers (0x80) are extended attributes, which are not read; both stay accepted.

## D-483. XFS: removed names keyed by the whole inode number (2026-12-21)

Only the first entry of a free region loses the high half of its inode number, yet every removed name was stored under the low 32 bits, one name per key, and a number that did not fit 32 bits was dropped. Removed entries that kept the whole number are now keyed by it; low-half-only entries are kept apart and give no name when two candidates share the low half; two different names for one key give none. On a volume whose inode numbers need more than 32 bits, a name matched by the low half carries the note `xfs_name_from_low_inode_bits`.

## D-484. XFS: find the log head as the kernel does (2026-12-21)

The head was a binary search for the first block whose cycle differs from block 0's, which is not monotone in a wrapped ring, and the state was taken from whatever record lay before it. The check now ports `xlog_find_head`: zeroed and partly zeroed logs, the binary search for the last cycle, the scan of the in-flight window for a hole of the previous cycle (in two parts when it wraps round the end), and the step back over a record that does not end at the head. The volume is clean only when the newest record before the head is an unmount record that ends exactly at the head. Record checksums are not verified, so a torn last write reads as dirty where the kernel would drop it.

## D-485. XFS: files of a volume with a realtime section are unsupported (2026-12-21)

A freed inode's realtime flag is cleared with the rest of its core, and extent start blocks are only checked against the data device, so on a volume with a realtime section a map may name realtime blocks. Entries recovered there are marked unsupported, with the note `xfs_realtime_volume`.

## D-490. One bad NTFS runlist spoils only its own record (2026-12-21)

Review, fix-first 3: a deleted record whose `$DATA` run starts at a VCN whose
byte offset overflows (`vcn × cluster size`) returned an error that left
`deleted_entries` and threw away every entry already found on the volume,
with only a generic parse warning. The overflow is now a malformed run of
that one record: its pieces are cleared and it is marked as a bad run, as
other broken runs are, and the walk goes on with the next record.

## D-491. The `$LogFile` reader stays inside its budget (2026-12-21)

The history reader split its work budget into log, operations and replay,
but copied every log page again to fix it up and kept an unbounded set of
the LSNs it had seen. The page fixups are now applied in place in the log
buffer, each kept operation is charged its redo and undo bytes plus its own
overhead, and the de-duplication set is bounded like the operations: once
it is full the walk stops and says so, instead of growing past the budget.

## D-492. An allocation map that frees its own metadata is no map (2026-12-21)

Review, fix-first 5: a zeroed `$Bitmap` or exFAT allocation bitmap made the
whole volume look free, the boot sector and the map itself included, and the
scan then treated allocated space as free. NTFS now requires the boot
cluster, the first run of `$MFT` and the runs of `$Bitmap` to be marked used,
and exFAT the bitmap's own first cluster and the root directory's; otherwise
the map is refused with a warning and allocation is treated as unknown, as
when the map cannot be read.

## D-493. A FAT32 root directory must be in the data area (2026-12-21)

A FAT32 boot sector whose root cluster is 0 or 1 (reserved FAT entries) or
past the last cluster was accepted, after which the root directory could
never be read and `--recover metadata` returned nothing without a word. The
geometry now refuses such a root cluster, as exFAT already did.

## D-494. A non-resident NTFS attribute must hold its own header (2026-12-21)

An attribute only 0x18 bytes long was accepted, and its non-resident fields
(start VCN, runlist offset, sizes) were then read from the bytes of the next
attribute. A non-resident attribute shorter than its 0x40-byte header is now
refused, in the live and the deleted-record parsers alike.

## D-495. FAT long names carry across directory clusters (2026-12-21)

Long-name slots were collected per directory cluster, so a deleted file
whose slots began at the end of one cluster kept only the part in the next,
and the checksum still matched, so the cut name looked whole. The slots read
so far now live in the directory walk's state (at most 20, cleared by any
other entry) and carry over to the next cluster.

## D-496. The metadata walks poll the deadline inside a volume (2026-12-21)

Review, fix-first 6: the metadata pass carried its deadline into the
filesystem readers, but the NTFS record walk polled it only every 256
records, and a long directory, attribute list or `$LogFile` walk not at all.
The NTFS record walk now polls it per record (one record can pull in an
attribute list of more), the attribute-list extension reads and the log walk
per step, and the FAT and exFAT directory walks per entry and per cluster.
What is left is counted as unscanned, as before.

## D-497. The default work limit follows `--max-size` (2026-12-21)

Review, fix-first 1: a valid 48 MiB PNG, under the default 64 MiB
`--max-size`, was refused by the fixed 256 MiB `--max-work-per-candidate`,
because validation reads a file more than once. When the option is not
given, the work limit is now eight times `--max-size`, never below 256 MiB;
an explicit value still wins.

## D-498. Custom signatures: every anchor, `--align` and stops (2026-12-21)

The custom-signature pass collected anchor hits without overlaps (so `41 41`
in a run of `41` missed every other start) into a vector of up to a million
offsets per window; it ignored `--align`; it carved a file whose header did
not fit `--max-size`; Ctrl-C and the time budget were not polled inside a
footer search or a hash; a space inside a hex pair regrouped the digits; and
a `require-footer` definition whose footer could never fit was accepted. The
hits are now walked one by one, overlaps included, with no vector; `--align`
applies to a custom file's start; a size limit shorter than the header
leaves no file; the stop is polled between footer and hash windows; a split
pair and an unfit required footer are usage errors. A run of a repeated
header without its footer stays linear: the stretch already searched for a
footer is not searched again for the next header.

## D-499. Custom and rejoined carve records are charged (2026-12-21)

The kept carve records are charged to `--max-memory` until the write stage,
but the charge was set before fragment recovery, index-guided reassembly and
the custom pass, which all add or replace records. Each custom carve is now
charged as it is kept, and the pass stops with a warning when the pool
cannot hold the next one; after fragment recovery and reassembly the charge
follows what is kept, and a growth that does not fit is reported.

## D-500. `lazare signatures` shows a definition's description (2026-12-21)

The `description` of a custom signature was parsed, checked and reported
but never shown by `lazare signatures`, though its field said it was. It is
now printed under the definition's row.

## D-501. A lowered custom carve gives the lowered reason (2026-12-21)

A custom carve over an unreadable region is lowered to `suspect`, but its
`validity_reason` still gave the custom footer reason. A later check that
lowered the validity now gives its own reason, as for the built-in types.

## D-502. The gap-flag cache's charge outlives the cache (2026-12-21)

The fragment pass returned the gap-flag cache's bytes to the pool before
image reassembly reserved its own buffers, while the cache was still alive,
so the peak could pass `--max-memory` by the cache's size. The cache and its
charge are now held together: dropping them frees the flags first and then
returns their bytes, also when the pass ends early with an error.

## D-503. A growing fragment head reads only its new tail (2026-12-21)

`deep_validate_head` grew its buffer by re-reading and re-charging the head
from its first byte at every step. It now keeps the bytes read so far and
reads only the new tail into the larger buffer, so a head costs its own
length in reads and work.

## D-504. PNG CRC tail probes: one charged buffer, the stage deadline (2026-12-21)

`png_broken_joins` allocated a new, uncharged tail of up to 1 MiB for every
cut and gap, and did not poll the fragment stage's deadline. One tail
buffer, sized for the longest tail and charged to `--max-memory`, now serves
every probe of a head (none are tried when it does not fit, as for the PNG
head itself), and the loop ends at the fragment deadline.

## D-505. The head pass's PNG CRC probes are bounded (2026-12-21)

The classification of PNG heads for a chunk-CRC join read up to 8 MiB for
every PNG candidate before the fragment pass's own limits applied. It now
probes only candidates the head pass can visit (in a volume, on a cluster
boundary), stops at the fragment stage's deadline (the head pass then
reports the time limit), and stops once `--max-frag-candidates` heads are
found, since each costs the head pass a work unit and it could not try more.

## D-506. Index reassembly does not wait for memory it holds itself (2026-12-21)

`follow_head` held the planning window while it blocked for the assembled
file's buffer. The stage is serial, so when the window and the file did not
fit the pool together the wait could only end at Ctrl-C. The buffer is now
tried once beside the window, and a head that cannot fit is a miss counted
"over --max-memory", as a window that does not fit already was (D-312).

## D-507. Refused fragment allocations end the scan (2026-12-21)

The gap flags of the fragment pass, the PNG CRC head and its tail buffer are
charged to `--max-memory` before they are allocated. An allocator that still
refuses them is the system running out of memory below the limit; as for a
fragment head (D-346), that is now an allocation failure that ends the scan,
instead of a gap left unexplained or a head passed over without a word.

## D-508. A file type's registry entry is checked at build time (2026-12-21)

`FileType::spec()` searched the format registry and fell back to its first
entry (JPEG) when a type was missing, so a registry mistake would have
silently carved one type as another. The lookup now goes through an
exhaustive slot per type, and a compile-time check fails the build when a
registry entry is not at its type's slot. The rest of the architecture debt
the review lists (`ScanOptions::default()` versus the CLI, the mixed modules,
the process-global UI sink, interrupts aimed at the newest scan) is a
redesign and stays as recorded.

## D-509. The signature-file fuzz target reaches the custom pass (2026-12-21)

The `signatures_file` fuzz target parsed definitions and matched headers
only, so the anchor walk, the footer search, the size limits and the hashing
had no fuzz coverage. The input is now a signature file, a NUL byte and an
image; the target runs the custom pass over that image with tiny and large
limits picked from its first byte, and checks that every carve lies inside
the image and that the pass returns all the memory it took.

## D-520. `lazare verify` bounds and streams its lists (2026-12-21)

Review (2026-12-21), P-V1, P-V2, P-V5, N-U3, F5: `verify` held the whole
manifest and the whole deserialized report before checking anything (a 40 MiB
manifest peaked near 255 MiB), a manifest of only malformed lines or an empty
`{"files":[]}` report either aborted with exit 1 or passed with "0 ok", and one
overlong line aborted the run. The manifest and the report are now read only
when they are regular files (not links, FIFOs or devices), the report's
`files[]` entries are taken one at a time through a deserializer seed, and what
a run keeps (each listed path, its digests and the unusable lines) is charged
against about 1 GiB, past which the run stops with an error. A list that names
nothing is refused (exit 1); a list whose every line is unusable, or an
overlong line, is an `ERROR` line per bad line with exit 5; lines are printed
as they are decided instead of being collected first.

## D-521. A listed path has one normal form, and `sha256sum` escapes are read (2026-12-21)

Review (2026-12-21), T1, T5, P-V3, F5: `./a` and `a` were different keys, so
`--strict` flagged a listed file as `UNLISTED`; a GNU `sha256sum` line for a
name with a backslash or a line break (a leading `\`, `\\`, `\n` in the name)
was rejected; raw non-UTF-8 bytes were converted lossily, so a real file was
`MISSING` and two names could share a key; and on Windows a drive prefix was
dropped, so `C:evil.bin` could hide a real `evil.bin` from `--strict`. Listed
and walked paths are now compared as bytes in one normal form (`/`-separated,
no `.` parts); escaped lines are decoded as coreutils writes them; on Unix any
byte but NUL is a legal name byte (a backslash too). An absolute path, `..`, a
NUL and, on Windows, a backslash, a drive or stream colon or a non-UTF-8 name
are refused before they become a key, so a refused entry can never hide a real
file.

## D-522. Listed files are opened beneath DIR, and an unlistable directory is one line (2026-12-21)

Review (2026-12-21), P-V4, P-V6: each component was checked with
`symlink_metadata` and the file then reopened by path, leaving a window for a
link swapped in; an unreadable subdirectory under `--strict` made the walk
fail and the run exit 1 without the lines it had already found. On Unix DIR is
opened once and every listed path is opened from it one component at a time
with `O_NOFOLLOW` (and `O_NONBLOCK` for the last), and the opened handle must
be a regular file. A directory the walk cannot list is an `ERROR` line and the
walk goes on. Links, special files and directories too deep to search stay
`UNLISTED` under `--strict`, each with a note: they are content no list names,
and the documentation now says so instead of promising "any file".

## D-523. The log file is created owner-only on every path and a link at it is refused (2026-12-21)

Review (2026-12-21), N-U1, F3, T4: the held log written when a run ended before
it was released was opened with no mode, so `scan /nonexistent -o out
--log-file run.log` left a 0664 log, and `--log-file` followed a symbolic link
at the named path. Every log open now goes through one opener: a new log is
created 0600 (before the umask), a link at the path is refused (on Unix by
`O_NOFOLLOW` in the open itself), and an existing file is appended to and keeps
its mode, since the user created it and chose who may read it.

## D-524. Manual pages are published readable by everyone (2026-12-21)

Review (2026-12-21), F4: `lazare man --output DIR` published through the
private temporary-file rule, so every page was 0600. The page is still written
to a private temporary file and renamed, but its mode is set to 0644 before
the rename; a failed mode change removes the temporary file.

## D-525. A session or config file is read only if it is a regular file (2026-12-21)

Review (2026-12-21), N-U4: `--resume-session` and `--config` opened the path
before any check, so a FIFO blocked the run forever and a device streamed
without end; the session's size check used pre-open metadata while the read
was capped at the larger fixed limit, not `--max-memory`. Both now open
without blocking and check the opened handle is a regular file, take the size
from that handle, and read no more than the smaller of the two limits even if
the file grows.

## D-526. The resume state is bounded and checked, and its time never panics (2026-12-21)

Review (2026-12-21), P-PR2, P-I1, N-I6, F11: the resume state was read whole
with no size limit, its `unreadable` list was copied into the region log
unchecked, a huge `elapsed_secs` was clamped to `Duration::MAX` and then
overflowed on the first addition (exit 101, at two sites), and `--resume`
followed a symbolic link at the partial copy. The state is read only when it
is a regular file that is not a link, and at most 256 MiB of it; its ranges
must be no more than a copy keeps and each inside the source; a recorded time
that is negative, non-numeric or over 100 years counts as no time, and every
addition of times saturates. The partial copy is opened with `O_NOFOLLOW` on
Unix and must be a regular file.

## D-527. Nothing `image` or `info` writes can be the source or its next segment (2026-12-21)

Review (2026-12-21), P-I2, N-U2: `lazare image out.lazare-partial -o out`
deleted its own source (and `--force` did the same through the state path),
and `image -o t.003`, `image --map t.003` or `info t.001 --log-file t.003`
planted a file the next open of `t.001` read as one more segment. The
partial copy, its state and its lock are refused when they are one of the
source's files, before anything is removed; `image`'s image, map and log and
`info`'s log go through the same next-segment refusal as `scan`'s outputs. A
held log whose path was refused is never created at shutdown either.

## D-528. The resume state records the source's identity (2026-12-21)

Review (2026-12-21), P-I6: a source was recognized by size and modification
time, so a same-size copy with matching sampled windows was taken for the
original. On Unix the state now also records each source file's device and
inode, compared when both runs recorded them; an older state without them is
still accepted on the other checks.

## D-529. A resume compares the source in one pass over its known-bad ranges (2026-12-21)

Review (2026-12-21), N-I5: each compared byte searched every recorded
unreadable range, so a state with many ranges made a 16 MiB sample cost
billions of comparisons. The ranges are merged into disjoint sorted ranges
once and a compared window is split at them, so the parts between are compared
as whole slices.

## D-530. An E01 resume survives a crash after a group close and refuses a misplaced open group (2026-12-21)

Review (2026-12-21), P-I3, P-I4: a group closed after the last checkpoint and
before a SIGKILL left its finished descriptor where the state expected an
all-zero placeholder, so `--resume` refused an intact partial; and a crafted
state with an empty open group, or one whose base lay past the checkpoint's
end, underflowed in `put_chunk`. A descriptor that is a valid `sectors`
descriptor ending at or past the checkpoint is now accepted as the same file
and turned back into a placeholder on resume; an open group must have at least
one chunk, sit right after its placeholder and start before the checkpoint's
end, or the state is refused.

## D-531. E01 compression works in bounded batches (2026-12-21)

Review (2026-12-21), P-I5: every full chunk of one write was compressed in
parallel and all results were held before any was written, so a write held a
second buffer as large as the charged read buffer. Chunks are now compressed a
few per thread at a time and written before the next batch, so the compressed
copies held stay small whatever `--chunk-size` is.

## D-532. The E01 `error2` list stays inside 32-bit sectors (2026-12-21)

Review (2026-12-21), N-I3: on media over 2 TiB a range crossing sector 2^32
was written as `(0xFFFF_FFFF, u32::MAX)` and the rest dropped. Only the part
of a range below sector 2^32 is listed, clipped to fit the field; the map
file still lists every range.

## D-533. An image is published without replacing an output that appeared (2026-12-21)

Review (2026-12-21), N-I4: where hard links are not supported, `publish`
checked that the output did not exist and then renamed, which replaced a file
created in between without `--force`. The fallback is now an exclusive rename
(`renameat2(RENAME_NOREPLACE)` on Linux, `RENAME_EXCL` on macOS); only where
the system or the file system has no such rename is the name checked first.

## D-534. A VMDK descriptor is read whole or refused (2026-12-21)

Review (2026-12-21), N-I1, R2: a separate descriptor was read only up to
64 KiB, so a longer one opened as a shorter disk without its later extents, or
failed with a confusing parse error. A descriptor is now read whole up to the
1 MiB already allowed for an embedded one (4096 extent lines need about
300 KiB), charged to the container budget, and a longer one is refused by
size. The 4096-extent limit stays: it is a supported limit that a real VMDK
does not reach, now reachable and documented.

## D-535. A split read picks the segment that holds the byte (2026-12-21)

Review (2026-12-21), N-I2: a binary search over segment starts could land on
an empty segment, whose read returned 0 and ended the whole read early.
Opening a set already refuses an empty segment, so this was not reachable from
the command line, but the read no longer depends on that: the segment is the
last one that starts at or before the offset, so an empty segment is never
chosen while a later one holds the byte.

## D-536. A finding line stays inside the terminal width (2026-12-21)

Review (2026-12-21), N-U6: the room for the name was computed from fixed
column budgets, but a type name longer than four characters, an offset past
eight hex digits or a long decimal offset widened their columns. The fixed
width is now taken from the rendered fields, and a line whose full form would
not fit drops the decimal offset as a narrow terminal does.

## D-537. The HTML report shows an examiner alone, and its EXIF reads share one bound (2026-12-21)

Review (2026-12-21), N-U7, R1: the case line was printed only when a case
number was given, so `--examiner` alone was lost; and every JPEG read up to
128 KiB for camera lines outside the preview budgets. The line is printed when
either value is given, and the EXIF reads share a total of 256 MiB per page,
as previews share theirs.

## D-538. The unreadable-region log is bounded (2026-12-21)

Review (2026-12-21), R1: the region log grew without bound on the scan path,
since alternating reasons defeated the coalescing and a scan has no
`max_regions` stop. The log holds at most 1,048,577 entries; further ranges
are folded into the last entry, whose reason becomes `many_unreadable_ranges`
and which spans them all and counts them. Imaging still stops one range
earlier, so it still sees its own overflow.

## D-539. The imaging output is documented, and `--hash-only` gets a usable hint (2026-12-21)

Review (2026-12-21), P-I7: `docs/UI.md` said an E01 write adds only `Format`
and `MD5` rows, did not list the `Resume` help group and did not describe the
`--hash-only` summary or its `lazare-hash` JSON; and `--hash-only
--compression` suggested adding `--output-format e01`, which `--hash-only`
conflicts with. The page now lists the SHA-1, stored-hash and `Resumed` rows,
the `Resume` group and the hash-only output, and an E01 option given with
`--hash-only` is refused with a message that names no conflicting flag.

## D-560. Gate skips are named, allow-listed and counted (2026-12-21)

Review (2026-12-21), C1, N-T1, P-T1, P-T14: `gate.sh` printed `SKIPPED` and
went on for the bench images, the golden check, Part O, coverage, fuzz,
actionlint and cargo-deny, and still ended `GATE GREEN`; `make_images.py`
returned early for every stem whose tracked manifest existed, so it never
built an image even as root; the NTFS scenarios (R7, and R8, which needs the
NTFS image as well) were SKIPs that counted as passes; the benchmark smoke
had a guard that could never fire. Every skip now goes through `skip KEY
REASON` (`scripts/gate_skips.sh`): it passes only when
`LAZARE_GATE_ALLOW_SKIPS` names the key (default `all`, for a local run
without root or optional tools), `LAZARE_REQUIRE_IMAGES=1` refuses the image
skips and `LAZARE_GATE_STRICT=1` refuses all; a skip outside the list fails
the gate on the spot. The gate ends `GATE GREEN` only with no skip, otherwise
`GATE GREEN WITH N ALLOWED SKIP(S): keys`, and on GitHub each skip is a
warning annotation. `review_repro.py` gains `--allow-skip ID` and
`--skip-log`, and the gate runs it with `--require-all` plus the allowed IDs.
`make_images.py` skips a stem only when both its manifest and its image
exist. CI's release gate allows exactly the steps a hosted non-root runner
cannot run (`bench-images golden repro:R7 repro:R8 repro:X17 perf-o-images`);
Pillow and, new, `strace` are installed there, so the synthetic Part O and its
read counter (`--require-counter`) are required in CI; if ptrace is refused on
a runner the job turns red and that list is the one place to adjust. A
rootless image builder (for example `mtools` plus `ntfs-3g` writing into a
file) and small committed fixtures would let golden, R7 and R8 run in CI;
that is proposed, not done. `scripts/test_tooling.py` covers the skip rules.

## D-561. The golden check fails closed (2026-12-21)

Review (2026-12-21), N-T4, P-T2: `golden.py` printed green with a missing
binary, with manifests whose images were absent, and with `--modes ""`. A
missing binary and an empty or unknown mode are errors; a manifest without
its image fails unless `--allow-missing`, which says `SKIPPED golden`.

## D-562. Part O checks only what it measured (2026-12-21)

Review (2026-12-21), N-T5, P-T3, P-T9: `perf_gate_o.py` compared read counts
that were both missing as equal, passed an unmeasured VmHWM, crashed without
`tomllib`, and `thresholds_o.toml` held keys nothing read
(`run_fixture_sha256`, `[raw] max_vmhwm_mib_t2`, `[wall]
synthetic_speedup_min`). A missing count is "not measured", an unmeasured peak
fails where `/proc` exists, `--require-counter` turns a counter SKIP into a
failure, a missing `tomllib` is a FAIL, and any unread key or a DeletedImage
pin that differs from the gate's own hash stops the gate (exit 2). The dead
keys were removed.

## D-563. X26 passes exit 1 only with its refusal (2026-12-21)

Review (2026-12-21), P-T4: `repro_x26.py` accepted exit 1 for any reason, so a
binary that only exited 1 passed. Exit 0 or 3 needs a report; exit 1 needs the
expected refusal text and no panic. The texts are those of `src/`, so a change
of wording there must be mirrored in the script.

## D-564. Status words are whole and known (2026-12-21)

Review (2026-12-21), N-T6, P-T5: `check_status.py` compared only a status's
first word, so `IN PROGRESS` equalled `IN REVIEW`, and a missing document was
a traceback. A status must be a known keyword of its table's vocabulary, DONE
only in PROGRESS, and a missing document is `STATUS FAIL`.

## D-565. Shell checks say why they stop (2026-12-21)

Review (2026-12-21), N-T7, P-T6: under `set -euo pipefail` a missing
`rust-version` ended `check-msrv.sh` and the CI MSRV job at `grep` without
their messages, and the release GLIBC check could end the same way. Each
lookup is guarded so the message is printed; CI's MSRV job reports an empty
version as an error.

## D-566. Windows smoke steps check exit codes (2026-12-21)

Review (2026-12-21), P-T7: PowerShell does not stop on a native command's
non-zero exit, so the Windows smoke steps in CI and the release passed with a
failing `lazare`. They stop on `$LASTEXITCODE`.

## D-567. perf_gate.py evaluates every threshold it holds (2026-12-21)

Review (2026-12-21), P-T8: `thresholds.toml` held scenarios (`s10`, `x04`) and
keys (`max_rss_mib`, `baseline_seconds`) the gate never read. `max_rss_mib`
is now measured with `wait4` and checked; the unimplemented scenarios and
`baseline_seconds` were removed, and an unknown scenario or key stops the
gate (exit 2).

## D-568. review_repro: a missing xfail list is an error, X08 measures (2026-12-21)

Review (2026-12-21), P-T10: a named `--xfail` file that did not exist silently
turned off XFAIL/XPASS accounting, and X08 always returned SKIP. The missing
list is an error; X08 runs `info` on its oversized fixture and fails above
128 MiB peak RSS (measured 21 MiB).

The peak is measured from a small helper interpreter that starts `lazare`, not
from the runner itself. On Linux `ru_maxrss` starts at the forking process's
own resident size, so a runner holding a few hundred MiB would make every
child look that large; the helper is small, so the number is the child's.

## D-569. The A/B harnesses neither hang nor count crashes (2026-12-21)

Review (2026-12-21), N-T2, N-T3: `ab_bench.py` and `bench_o.py` polled a child
whose stderr went to a pipe nobody read, so a child writing more than the pipe
buffer blocked forever; `ab_bench.py` compared a crash in both runs as
identical. stderr goes to a temporary file, and a run that exits other than 0
or 3 (or an `allowed_rc` of its exception) fails its row.

## D-570. ntfs_history_eval imports cleanly; the SBOM names its root (2026-12-21)

Review (2026-12-21), P-T11, P-T12: `ntfs_history_eval.py` ran `main()` on
import, and `sbom.py` described `resolve.root` even when cargo gave none. The
script has a main guard; the SBOM root falls back to the single workspace
member named `lazare` and is otherwise an error.

## D-571. render_docs keeps one-line help and refuses a stale binary (2026-12-21)

Review (2026-12-21), N-U5, P-T13: a help line with its `[default: …]` marker on
the same line lost its description (`--partition`, `--types` had empty
meanings in the usage table), and the default binary was
`target/release/lazare` whatever its age. The text before the marker is kept,
the default binary follows `CARGO_TARGET_DIR`, and a binary older than
`src/**/*.rs` or `build.rs` is refused unless `--allow-stale`. The table was
regenerated.

## D-572. fuzz.sh reads its targets from fuzz/Cargo.toml (2026-12-21)

Review (2026-12-21), F6: the local fuzz script listed 26 of the 30 targets,
missing the ext4 and XFS ones. The default list is the `[[bin]]` names of
`fuzz/Cargo.toml` (`--list` prints it); a test checks it against the CI matrix.

## D-573. Docs match the readers, the fuzz targets and winio (2026-12-21)

Review (2026-12-21), N-D1, N-D2, N-D4, N-D5, N-D9, F12: SECURITY.md listed the
readers without ext4 and XFS and the fuzz targets as an old count; the FAQ
said PNG chains were not recovered; CONTRIBUTING and ARCHITECTURE said winio
had two unsafe blocks (it has three); README's input table had no XFS; the
schema's `internal_error.type` enum lacked `custom`. Each is corrected.

## D-574. User and developer documents are both listed (2026-12-21)

Review (2026-12-21), N-D3: `docs/UI.md`, `docs/DEPENDENCIES.md`,
`docs/BENCHMARK.md` and `docs/CFREDS.md` carried internal IDs while
`no_internal_codes.rs` checked only some user documents. Those four were
reworded and added to the checked list; the documents written for developers
(CONTRIBUTING, ARCHITECTURE, PERFORMANCE, VALIDATION, BENCHMARK_PROTOCOL,
STYLE and the three records) are a second list, and a test fails on any
Markdown document in neither.

## D-575. The ignored tests run nightly (2026-12-21)

Review (2026-12-21), N-D6: no workflow ran `cargo test -- --ignored`, so the
mkntfs- and exFAT-dependent tests never ran. `ignored-tests.yml` runs them
daily and on demand with `LAZARE_REQUIRE_MKNTFS=1`, `exfatprogs` and an exFAT
fixture directory, then checks the fixtures with `fsck.exfat -n`. It is not a
pull-request check because the tests take long.

## D-576. Test fixtures and assertions say what they test (2026-12-21)

Review (2026-12-21), N-D7, N-D8, N-D10, N-D11: the ambiguous PNG CRC test did
not assert `Suspect`; a comment counted five mkntfs tests (there are seven);
`png_with_cluster_split` accepted a cluster too small for its chunks; one
schema-1 test checked one dropped counter of four. The test asserts the
validity, the comment says seven, the fixture refuses a cluster below 65
bytes, and the schema-1 test checks all four counters. Two new tests pin the
schema's description of what schema 1 drops (the D-301 regression) and the
`internal_error.type` enum against the file types.

## D-577. Regressions for the untested fixes of 2026-12-20 (2026-12-21)

Review (2026-12-21), R8: D-281, D-282, D-284, D-286, D-300, D-301 and D-305
had no test. D-284 is tested on the synthetic NTFS image (an extent that
starts at VCN 1 is not recovered; checked to fail with the check removed);
D-300 in `test_tooling.py` (missing perf binary or thresholds exit 2, missing
MSRV toolchain exits 1, `fetch_cfreds.sh` stops without a SHA-1 tool);
D-301 by D-576; D-305 already by `d239_one_zeroed_checksum_among_stored_ones_is_refused`.
D-281 (ZIP entries shared, not copied) and D-286 ($LogFile operations grouped
by record) change cost, not results, and a timing test would be flaky; D-282
needs an allocation failure that a test cannot force. Those three are
accepted risks.

## D-578. The journal replay keeps its revoke records inside a memory budget (2026-12-22)

Review (2026-12-22), S2: `revokes` pushed every record of every revoke block
into the transaction, and `replay_overlay` copied them all into a map, so a
crafted journal read to the 256 MiB replay budget could make one parse hold
tens of millions of records (hundreds of MB to a few GB), outside
`--max-memory`. The read itself already polled the deadline and interrupt
(D-476). Every copy and revoke record a replay keeps is now charged (80 and
48 bytes) against a replay memory budget of 64 MiB, or the memory one
metadata read may take under `--max-memory` when that is less; a transaction
that would pass it is not applied and the replay ends there, reported as
partial like a replay stopped at its read budget. The deleted-file scan of
the journal never applied revoke records and no longer keeps them. Test:
`d578_journal_revoke_records_stay_inside_the_replay_memory` (a transaction of
about 30 000 revoke records stops the replay under a 1 MiB allowance and is
read whole without one).

## D-579. The ext4 directory walk and liveness checks stop at the work budget (2026-12-22)

Review (2026-12-22), R3, R7: on a volume without file types in its entries
(classic ext2) the directory walk read every live child's inode to see
whether it is a directory, checking the work budget and the stop only once
per directory, and never remembered a child that is not a directory, so a
large crafted directory drove inode reads far past the budget; the reads were
charged (D-474) but nothing stopped them. The journal candidates' liveness
check read one inode per candidate, uncharged and unstoppable. The walk now
checks the budget and the stop before each child's inode read and remembers
up to `max_candidates` children found not to be directories; the liveness
read is charged, and once the budget or the stop is reached the remaining
candidates are left unchecked (the candidate loop, which stops at the same
point, reports them as not examined and emits none). Tests:
`d579_the_directory_walk_reads_no_child_inode_past_the_work_budget` (counts
reads on `ext2_nofiletype` with a rewritten root directory: 83 names of 83
inodes stop after three blocks of budget, 83 names of one inode read it
once) and `d579_journal_candidates_are_not_checked_past_the_work_budget`
(unit test on `ext4_kernel`: a budget spent by the journal copies reads no
inode after them).

## D-580. The ext4 inode-table scan reads each table block once (2026-12-22)

Review (2026-12-22), S4: `scan_current` turned `max_mft_scan_bytes` into an
inode count and read each inode through `Volume::inode`, which reads its
whole block with no cache, so with 4 KiB blocks and 256-byte inodes a
256 MiB budget caused 4 GiB of reads. The scan now keeps the last table
block it read and parses every inode of that block from it, and the budget
counts the bytes of those block reads, so the reads equal the budget. Test:
`d580_the_inode_table_scan_reads_each_block_once` (on `ext2_kernel`, a 64 KiB
budget scans about 256 inodes with at most 64 reads; before, one read per
inode).

## D-581. The XFS inode-tree walk ends at the cap and the work budget (2026-12-22)

Review (2026-12-22), R12, R13: the inode-btree leaf closure always returned
true, so once the candidate cap was reached the walk still visited every
leaf of the group (bounded only by its own `ag_len/8+16`-block budget), and
`max_work_bytes` was noticed only after the walk, when its blocks were
charged. After a stop, the groups not reached counted every remaining block
as inode room in `mft_unscanned`. The walk now ends at the first free slot
past the cap, and `Walk` gained a quiet stop point (`stop_at`, set from the
work budget left) that ends `leaves` before a block read with `truncated`
set, so the slots already listed are kept. The free slots a stopped walk did
not list are the AGI's free count less those listed; the groups never
reached count the superblock's free inodes (`sb_ifree`, a lazy counter, so
an estimate on a dirty volume) less the free slots of the groups reached.
Tests: `d581_the_inode_tree_walk_ends_at_the_cap_and_the_work_budget` (a
crafted two-level inode tree of 64 leaves costs the same reads as one of two
at a cap of one, and fewer than eight more under an eight-block work
budget), and `d480_the_inode_scan_ends_at_the_cap_and_counts_every_group_it_left`
now asserts the exact unscanned count instead of a lower bound.

## D-582. ext4 metadata ranges that run into the next group are checked there (2026-12-22)

Review (2026-12-22), R8: `MetaIndex::within` returned the metadata ranges
that start in a group, so the part of a bitmap or inode-table range that ran
on from an earlier group (possible with `flex_bg`) was never required to be
marked in use by the bitmap of the group it ran into, and that bitmap could
call those blocks free. Usable ranges never overlap (D-471), so the one range
just before the first range starting in the group is the only one that can
run into it; it is now included and clipped to the group. The second half of
the finding, that `usable()` ignores `stale`, is kept as is: a stale backup
descriptor (D-376) has old flags and checksums, but the locations of its
bitmaps and inode table do not change after mke2fs, and a wrong location
only makes the check stricter (the group counts as in use), never calls used
space free. Test: `d582_a_metadata_range_running_into_the_next_group_must_be_marked_there`
(on `ext4_uninit`, group 3's inode table moved across the group 0/1 boundary:
group 1's bitmap, which does not mark it, is refused and none of the table
is reported free).

## D-583. ext4 fixtures for meta_bg backups, 1 KiB bigalloc, csum-v2 and external journals (2026-12-22)

Review (2026-12-22), R2, C1: the ext4 fixture matrix had no checksum-v2
journal, no 1 KiB bigalloc volume, only a synthesized external journal, and
no backup-superblock read on a `meta_bg` volume (`ext4_1k_metabg` exists, but
an 8 MiB volume of 1 KiB blocks has one group, so it has no backup). Four
volumes are added to `scripts/make_ext4_fixtures.sh`, none of which needs a
kernel mount: `ext4_1k_metabg4` (debugfs-written, `meta_bg`, four groups of
2048 blocks), `ext4_1k_bigalloc` (debugfs-written, 1 KiB blocks in 16 KiB
clusters), `ext4_jcsum2` (one unreplayed transaction written by debugfs's
journal writer with jbd2 checksum v2; the commit block's time is set to the
fixed clock and resealed so the image repeats) and `ext4_extjournal` (made
by mke2fs with its journal on a loop device that is not kept, the recorded
device number cleared). All four join the `dumpe2fs` free-space matrix, the
two debugfs volumes the inode-recovery test. Tests:
`d583_a_meta_bg_volume_is_read_through_its_backup_superblock` (primary
superblock wiped: free space equals the oracle and both deleted files come
back through the group 1 backup),
`d583_a_checksum_v2_journal_is_replayed_and_its_bad_copies_left_out` and
`d583_a_volume_made_with_an_external_journal_is_reported_and_not_read`.

## D-584. ext4 and XFS tests assert what their names say (2026-12-22)

Review (2026-12-22), R40, R41: the truncated-ext4 free-space test had no
lower bound (its oracle loop passed with no extents); the XFS test of an
unmount record that does not end at the log head only asserted the state is
not "internal, clean"; the truncated-XFS test never checked that free runs
stay inside the image; the realtime test had no negative control; the
inode-scan cap test used `>=` for the unscanned count. The truncated ext4
test now asserts the free runs equal the oracle's runs clipped at the cut;
the XFS log test checks its control (head right after the unmount record:
clean) and that the state reads "needs recovery"; the truncated XFS test
asserts every run ends inside the image; the realtime test first checks that
the volume without a realtime section marks nothing unsupported; the
unscanned count is asserted exactly (D-581).

## D-585. A test for the charged ext4 bitmap cache (2026-12-22)

Review (2026-12-22), R35 (ext4 part): D-475 had no test of its own. A unit
test on `ext4_uninit` looks blocks of two groups up ten times each and checks
that each group's bitmap is read once, charged once and cached. The
eviction of the oldest bitmap when the 64-entry cache is full is not tested:
no fixture has more than 64 groups.

## D-586. An XFS fixture with 64-bit extent counters and attribute forks (2026-12-22)

Review (2026-12-22), R4: the XFS fixtures had no volume with `nrext64` and
no deleted file that had an attribute fork. `xfs_nrext64` is made like the
other kernel volumes (`-i nrext64=1`), with a short attribute on every
payload file and a 3 KiB one, kept in blocks, on two of them, then the
files are deleted; the kernel leaves the attribute format and the fork's
bytes in each freed inode and clears its fork offset. It joins the
`xfs_db` free-space matrix and the deleted-file test. Not done: a version 4
volume with deleted files (the kernel here refuses to mount version 4) and a
sparse inode chunk (two attempts at fragmenting the free space still got
whole 64-inode chunks). The log's newest records are still read without
their CRCs or UUID, as the module documents: a torn last write reads as
dirty, which is the safe side.

## D-600. An unusable allocation map leaves the volume, with allocation unknown (2026-12-22)

Review (2026-12-22), R6: since D-492 an NTFS `$Bitmap` or exFAT allocation
bitmap that marks the volume's own metadata free (or is too short) made
`parse()` fail, so detection dropped the volume: `info` failed, a bare volume
fell back to `FS_DETECTION_FAILED`, and `--recover metadata` could not run
although the `$MFT` or the directories were intact. The volume is now kept
with no cluster counted as free; its details carry `allocation: unknown` and
a `warning` with the reason, and `FsInfo::allocation_unknown()` reads that.
`info` and `scan` raise `VOLUME_ALLOCATION_UNKNOWN` (incomplete, exit 3). In
`--mode auto` the volume is read whole, as a volume that failed to parse is,
and its region carries `may_contain_allocated: true`; `--mode unallocated`
reads none of it (nothing is known to be free) and says so; `--mode
allocated` reads all of it. The metadata pass is unchanged: its entries are
`allocation_unknown`. Read errors under `--on-read-error abort` and a map
larger than `--max-memory` allows still fail the volume (D-308). The two
D-492 tests now assert the kept volume (renamed `d600_…`), and
`d600_untrusted_bitmap_keeps_the_ntfs_volume_with_allocation_unknown`
reproduces the review's case on `d154_ntfs_zip_family.img.gz` through the CLI.
The CHANGELOG line of 2026-12-21 described only the metadata path.

## D-602. A full `$LogFile` seen-set stops only at a new LSN (2026-12-22)

Review (2026-12-22), R9: the D-491 cap on the LSN de-duplication set was
tested before the insert, so once the set was full an LSN already in it (a
page the log repeats) also ended the page walk and set `limited`. The cap is
now checked only for an LSN not yet seen; a duplicate is skipped as before.
Test `d602_a_full_seen_set_skips_a_duplicate_lsn_without_stopping` (a log
whose only page is repeated, with the cap at the two LSNs it holds) failed
before the change.

## D-603. A long-name set ends where the next one begins (2026-12-22)

Review (2026-12-22), R10: FAT long-name slots were collected until the next
short entry and never reset when a new set started, so the slots of a set
whose short entry was overwritten were joined onto the next file's name
(`decode_lfn` concatenated both and took the last slot's checksum, which
then matched). A slot now starts a new set when it is live and carries the
`0x40` bit, when its checksum differs from the previous slot's (every slot
of a set carries the short name's checksum, and that is all a deleted slot
keeps), or when a live sequence number is not one below the previous live
one. Test `d603_fat_long_name_slots_of_an_orphaned_set_are_not_merged`
(an orphaned "orphan.txt" slot before the set of "real name.png", with live
and with deleted slots) gave "real name.pngorphan.txt" before the change.

## D-604. A FAT32 root past the readable image is named as such (2026-12-22)

Review (2026-12-22), R11: the D-493 check compares the root cluster with
the declared cluster count, while the FAT is read and the directories
walked only as far as the image holds clusters. The review expected a
silent empty metadata pass; in fact `parse` reads the FAT only for the
readable clusters, so the D-174 table check found no entry for the root and
refused the volume as one whose root cluster "is marked free", which is
wrong. The geometry now also refuses a root at or past the readable count
and says that it lies beyond the readable image. Test
`d604_fat32_root_beyond_the_readable_image_names_the_cause`.

## D-608. The `ntfs_mft` fuzz input sits where `$MFT` is (2026-12-22)

Review (2026-12-22), S18: `fuzz/fuzz_targets/common.rs` declared 512-byte
clusters and `$MFT` at LCN 1 (byte 512) but copied the fuzzer's bytes to
byte 4096, so record 0 always read as zeros and the target never reached the
record or attribute parser; the committed `FILE` seeds were never parsed.
The input now starts at byte 512 and a short input is padded with zeros to
hold the first 16 records. As for D-509, a non-fuzz test,
`d608_ntfs_mft_fuzz_seeds_reach_the_record_parser`, includes the fuzz
helper and checks that every committed seed starting with `FILE` gets past
record 0.

## D-606. A shadow copy's `$Bitmap` is not read (2026-12-22)

Review (2026-12-22), S5: `open_mft_scan` resolved and read each snapshot's
`$Bitmap`, which `vss_entries` then discarded because a snapshot's map says
nothing about today's clusters, for up to 16 stores. The review's second
point holds only under `--on-read-error abort`: otherwise `bitmap_for_scan`
already turns a failed read into "unknown" and an oversized map is skipped,
but with `abort` a failed read of the snapshot's map dropped a snapshot whose
`$MFT` was readable. `open_mft_scan` now takes `with_bitmap`; the live scan
passes true and the snapshot scan false. Test
`d606_an_mft_scan_without_its_bitmap_never_reads_it` (the d153 fixture with
its `$Bitmap` cluster failing under `abort`).

## D-607. Reused clusters are counted a byte at a time (2026-12-22)

Review (2026-12-22), S6: the overwrite checks of a deleted file
(`reused_clusters` for FAT, `overwritten_clusters` for exFAT,
`bitmap_used_count` for NTFS) tested each cluster of the kept part of the
file, up to `max_entry_bytes / cluster_size` (131072 at 512-byte clusters)
per entry, about 5×10⁸ iterations per pass at the limits, with no stop poll
and no work charge. The NTFS and exFAT checks now count the run with
`fs::count_set_bits`, a popcount over whole bytes (eight clusters per step),
and the FAT check walks the run's FAT entries as one slice instead of an
index computation and bounds check per cluster. The loops read no image
bytes, so they are not charged to `max_work_bytes`, which counts reads; the
callers poll the stop between entries, so a stop waits for at most one
entry. Tests `d607_byte_wise_bit_count_matches_a_per_bit_count` (property
test against a per-bit count) and `d607_bit_count_saturates_at_the_end_of_the_map`.

## D-605. The pieces one `$MFT` scan keeps are bounded (2026-12-22)

Review (2026-12-22), S3: a deleted record may hold `max_runlist_entries`
(4096) runs, each kept as a 64-byte `MetadataPiece`; the per-entry cap
bounds only their total length and the scan budget counts records, so 4096
entries could keep about 1 GiB of pieces outside `--max-memory`, and the
history pass copied every entry's pieces again into its duplicate set. Each
`MftScan` now holds a piece budget of `max_work_bytes / size_of::<MetadataPiece>()`
(`max_work_bytes` is already capped by the memory the pass has), shared by
the shadow-copy scans of `--metadata-history`. A kept entry takes its pieces
from it; the entry that reaches it keeps the prefix that fits, with
`truncated_by_limits` and `clipped_from`, as at the per-entry byte cap; the
records after it are counted as unscanned (`METADATA_MFT_LIMIT`), and the
snapshot walk stops as limited. The duplicate set keys each piece list by
its SHA-256. With the defaults (64 MiB) about a million pieces fit, far more
than real fragmented files need. Test
`d605_ntfs_pieces_kept_by_one_scan_are_bounded`.

## D-601. Long NTFS metadata reads poll the stop (2026-12-22)

Review (2026-12-22), R5: inside one filesystem parse, `--time-budget` and
Ctrl-C were polled by the record, attribute-list, `$LogFile` page and
directory walks, but one `NtfsCtx::read_logical` call (the `$Bitmap`, the
`$LogFile` window, the USN journal window) was one read per run of up to
`max_read_bytes`, and the shadow-copy record walk polled every 256 records.
`read_logical` now reads each run in 4 MiB slices and polls the stop between
them; a read cut short fails with a fixed "stopped" error that the history
pass counts as `limited` (not `unreadable`) and the metadata pass does not
count as a parse failure, since the pass reports the stop itself. The
snapshot walk polls every record, as the live walk does (D-496).
`MetadataLimits.time_budget` is still not read by the parsers: its doc now
says that the pass turns it into the deadline of `MetadataReads::stop`.
What remains: the runs of one `$MFT` record (at most `max_runlist_entries`,
counted byte-wise since D-607) and the in-memory indexing of a USN journal
already read finish before the stop is seen; `docs/LIMITATIONS.md` says so.
Test `d601_a_long_metadata_read_stops_between_slices` (a source that
requests the interrupt on its first read: one slice is read, then the read
stops).

## D-620. The custom footer search keeps what it learned (2026-12-22)

Review (2026-12-22), R14: `find_footer` ran once per header hit, and
`footer_clear` only shrank later searches to a read of about the footer's
length, so a run of headers whose required footer never came cost one read
per header (19 938 reads for 20 000 overlapping headers). The search now reads
whole windows up to the extent's end, even past the carve's limit; a window
without a footer moves `footer_clear` to its end, and the first footer seen is
kept in the signature's cursor until a header passes it. Later headers answer
from the cursor without reading, so a run of headers costs one read per
window. This is the per-window form of indexing the footers once per extent:
no list is held, and the carves are unchanged.
`d620_footer_search_reads_each_window_once` counts the reads (fewer than 100
for 20 000 headers; it failed with 19 938 before) and checks that a footer
past one header's limit is still found for the next.

## D-621. PNG chunk-CRC probes are counted work (2026-12-22)

Review (2026-12-22), R15: the head pass's PNG chunk-CRC probes read up to the
oracle cap for every PNG candidate, with no work unit, and stopped only after
`--fragment-max-candidates` heads were found. A PNG head that the pass visits
anyway is forced (PNG joins are legacy), so the oracle changes nothing for it:
only the PNG candidates the pass would otherwise skip are probed now, and at
most `--fragment-max-candidates` of them. The probes have their own allowance
of that size rather than the heads' and joins' units, so an image full of
clean PNGs cannot use up the joins of the broken ones; running out sets the
stage's candidate limit (`FRAGMENT_CANDIDATE_LIMIT`, exit 3).
`d621_png_crc_probes_are_counted_work` checks that two allowed probes stop
before the third candidate and say so, and that visited heads are never read;
`d505_png_crc_probes_are_bounded` now passes the head flags.

## D-622. Join enumeration ends at the fragment deadline (2026-12-22)

Review (2026-12-22), R16: `--fragment-time-limit` did not reach most join
enumeration. `png_boundary_joins` and `tail_gap_joins` checked only the stop,
`declared_cut_joins` checked nothing, `declared_gap_joins` checked every
4096th cut, and `filler_candidate_joins` checked every 4096th tail, with a
`break` that left its footer loop and the declared joins running. Every loop
step now asks `CandidateJoinsCtx::out_of_time` (the stop or the deadline;
`Stop::check` already reads the clock as often), an ended inner loop returns
`false` so its callers end too, and `png_crc_joins` asks before it reads the
head. `tail_gap_joins` also breaks instead of continuing once the cut reaches
the head: the cut only moves back as the gap grows.
`d622_join_enumeration_ends_at_the_fragment_deadline` caches the gap flags
with a live deadline and then shows that the footer joins, the declared-length
joins and the PNG chunk-boundary joins return nothing and read nothing with an
expired one; it failed before on the first two and read the PNG head.

## D-623. A PNG cut inside a chunk's CRC bytes (2026-12-22)

Review (2026-12-22), R17: for a cut inside a chunk's four CRC bytes the oracle
took the head up to the cut as payload, CRC bytes included, and read the
stored CRC from the tail alone, which then held fewer than four bytes, so that
join was never tried; the comment said the opposite. The payload now ends at
the chunk data, and the stored CRC is the head's CRC bytes followed by the
tail's. Only a lost join is affected, never a wrong one.
`d623_png_cut_inside_the_crc_bytes_is_joined` splits a chunk one CRC byte
after its data and finds the oracle join (it failed before).

## D-624. PNG oracle stitches with the same bytes are one solution (2026-12-22)

Review (2026-12-22), R18: the oracle results were deduplicated by cut, gap and
hash, so two geometries giving the same bytes made a verified join `suspect`
with two identical alternatives, against the comment that said a different
cut and gap with the same output are no second solution. They are keyed by
the hash alone now (`JoinAttemptState::note_oracle`), as the SQLite and MP4
solutions are; the row's fragments and join evidence are those of the first
stitch. The integration test `h30_ambiguous_png_crc_joins_are_suspect` built
exactly that case (the gap holds a copy of the missing bytes, so both stitches
give the original); it is now
`d624_png_crc_joins_with_the_same_bytes_are_one_verified_row` and asserts one
verified, unique row. No PNG gives two decodable stitches with other bytes, so
the library test `d624_png_oracle_stitches_with_the_same_bytes_are_one_solution`
checks both the same-bytes case and that other bytes still give `suspect`
with both rows.

## D-625. The record charge follows the unreadable-region pass (2026-12-22)

Review (2026-12-22), R19: the last `recharge_records` ran before
`apply_unreadable_regions`, which adds a check and a note to every output that
overlaps an unreadable region, so those bytes were never charged to
`--max-memory`. `flag_unreadable_outputs` runs the pass and refreshes the
charge, which also returns the charge of records `--skip-unreadable` drops.
`d625_unreadable_region_notes_are_charged`.

## D-626. The record charge counts custom names and the list's capacity (2026-12-22)

Review (2026-12-22), R20: `record_heap_bytes` had no arm for a custom carve's
definition name and extension, and `kept_record_bytes` counted the list by its
length rather than what it allocated. Both are counted now; the list's
capacity is passed with it. `d626_record_charge_counts_custom_names_and_list_capacity`.

## D-627. The index-guided walk polls the deadline and the stop (2026-12-22)

Review (2026-12-22), S7: for every break position (up to 4096) the walk
counted foreign clusters over `lo..p` with one cluster read each, `p` coming
from the file's own index and bounded only by the extent, with no deadline
check inside, and the walker had no `Stop`, so Ctrl-C and `--time-budget`
waited for the head's 30-second deadline. The walker now holds the run's
`Stop`, and the count asks it and the deadline before every cluster; the
range is left as it is, since it only ranks placements and the poll bounds
its cost. `d627_foreign_cluster_count_ends_at_a_stop` interrupts the run from
the tenth counted cluster of a placement about 2000 clusters away and sees the
walk end there.

## D-628. The MP4 tail plan ends at the deadline (2026-12-22)

Review (2026-12-22), S8: after the deadline-aware sweep, each of up to 64
`moov` places was read, parsed and scored by `head_score` (up to 64 samples of
up to 1 MiB) with no deadline check, and the plan's length and the box end
were unchecked additions (a caught panic with overflow checks on). The places
are scored in `best_tail`, which asks the deadline before each place;
`head_score` asks before each sample; both additions are checked; and a plan
the deadline cut short is counted as out of time rather than as a head with no
usable index. `d628_mp4_tail_plan_ends_at_the_deadline` shows that neither
loop reads past an expired deadline. The checked additions have no test of
their own: they need a parsable `moov` whose `mdat` declares about 2^64 bytes.

## D-629. The SQLite placer's page loops end at the deadline (2026-12-22)

Review (2026-12-22), S9: `search` read and scored every header place (up to
`MAX_HEADERS`, a million), each through `agreement` (up to nine clusters of
pages), and the retry of deferred pages called `predicted` for each, all
without a deadline check; a header sweep the deadline ended was also reported
as too many matches. `search` and the new `retry` ask the deadline before each
place or page, `agreement` stops between neighbours, and an ended sweep is out
of time. `d629_sqlite_page_loops_end_at_the_deadline`.

## D-630. The streaming write-failure test says what it saw (2026-12-22)

Review (2026-12-22), S16: `streaming_failure_writes_a_partial_report_and_cleans_temps`
failed once in a full parallel run. It was not reproduced (twelve runs of the
whole binary, two at a time), and the cause the review suggests does not hold:
the write stage publishes the kept records one at a time in their numbered
order, the records are sorted by offset before carving, and the names start
with the zero-padded number, so the expected first three names are
deterministic however the carve is parallelised. The test's assertions now
print the probe names, the run's stderr and its report, so a repeat can be
diagnosed; nothing else changed.

## D-631. The live-island test can fail (2026-12-22)

Review (2026-12-22), S22: `h30_live_island_is_not_read_in_unallocated_mode`
asserted that no joined row was allocated, but unallocated mode marks every
row unallocated, so it always passed. It now checks that no row's bytes come
from the allocated island and that the original PNG is not joined across it,
with two controls: the PNG is joined when the island is free, and when a raw
scan selects it.

## D-632. Regressions for the gap-flag charge and the PNG tail buffer (2026-12-22)

Review (2026-12-22), R35: D-502 and D-504 had no dedicated test.
`d632_gap_flag_charge_lives_as_long_as_the_cache` shows that the gap-flag
cache's charge is held while the cache holds its flags and that dropping the
holder frees both. `d632_png_crc_tail_buffer_is_charged_and_the_deadline_ends_the_probes`
gives the pool room for the PNG head but not the tail buffer (no tail is read,
no join offered), then one byte more (the join is found), checks that every
charge is returned, and that an expired fragment deadline reads nothing; it
fails with the tail buffer's charge removed.

## D-640. One compressed E01 chunk consumes a bounded input (2026-12-22)

Review (2026-12-22), S1: `assign_stored_lengths` gave every chunk-table entry
that shares a stored offset the whole distance to the next distinct start,
the decoded-chunk cache is keyed by chunk index, and `inflate_windows` kept
reading as long as the inflater consumed input, so a crafted segment whose
entries all point at one extent of empty stored deflate blocks made every
entry re-read the whole extent (work quadratic in the segment size, outside
any budget). One chunk now consumes at most twice its output plus 4 KiB,
which covers stored, fixed and dynamic deflate blocks with headers; a stream
that needs more ends as a short chunk. Test:
`d640_duplicate_table_entries_do_not_reread_a_crafted_extent` (32 duplicates
over a 1 MiB extent read 32 MiB before the cap, at most 2 MiB after).

## D-641. A resumed E01's closed groups are checked with checked arithmetic (2026-12-22)

Review (2026-12-22), R25: `read_closed_group` computed `group.table -
group.descriptor` from the untrusted resume state, which panics (overflow
checks stay on in release) when the descriptor links to a table before it;
the additions there, in `after_tables` and in `replay_chunks` were unchecked
too. Every one is `checked_sub`/`checked_add` and a mismatch is a clean
refusal of the state. Test: `d641_a_crafted_closed_group_is_refused_without_a_panic`.

## D-642. The exclusive rename falls back on EOPNOTSUPP (2026-12-22)

Review (2026-12-22), R26: `rename_no_replace` took the checked fallback only
on `EINVAL`/`ENOSYS`, so a file system that refuses `RENAME_NOREPLACE` with
`EOPNOTSUPP` (or `ENOTSUP` on macOS) failed the publish of a finished image.
Those answers mean "no exclusive rename here" too and take the fallback.
Test: `d642_a_refused_exclusive_rename_falls_back`.

## D-643. A resume state is read within --max-memory (2026-12-22)

Review (2026-12-22), R27: the resume state's read limit was the fixed 256 MiB
`MAX_STATE_BYTES`, whatever `--max-memory` said. The limit is now the smaller
of `--max-memory` and 256 MiB, and a larger state is refused before it is
parsed, with a message naming `--max-memory`. Test:
`d643_a_state_larger_than_max_memory_is_refused`.

## D-644. The held log is refused whenever it would become the next segment (2026-12-22)

Review (2026-12-22), R23: `refuse_outputs_as_segments` marked the held log
as refused only while it examined the `--log-file` entry, and stopped at the
first offending path, so a report refused first still let the log be created
as the next segment of the image. The log is checked before the loop. Test:
`d644_a_log_named_as_a_segment_is_not_created_when_a_report_is_refused_first`.

## D-645. A verify report string is capped while it is read (2026-12-22)

Review (2026-12-22), R24: the JSON reader of `lazare verify --report` held
each key and each `path`/`sha256` string whole before `Lists` could charge
it, and the report had no size cap, so one multi-GiB string peaked before
the 1 GiB list bound refused it. The report is read through a small reader
that follows JSON quotes and escapes and fails as soon as one string is
longer than 1 MiB (a carved file's relative path is far shorter). Tests:
`d645_a_report_with_an_overlong_string_is_refused`,
`d645_the_report_reader_refuses_an_overlong_string`.

## D-646. The HTML page's reads stay within --max-memory (2026-12-22)

Review (2026-12-22), R31: the HTML page read at most 256 MiB in total for
camera (EXIF) lines and up to 64 MiB of one carved file for its preview,
both fixed and outside `--max-memory` (only the preview decode was held to
it). An EXIF read holds one 128 KiB prefix at a time, so the first was a
read bound rather than held memory; the second is held. Both are now no
more than `--max-memory`, and docs/REPORTS.md states the page's bounds.
Test: `d646_html_reads_stay_within_max_memory`.

## D-647. The FIFO session test fails at its bound instead of hanging (2026-12-22)

Review (2026-12-22), R42: `d525_a_fifo_session_or_config_is_refused_without_blocking`
checked the elapsed time only after both runs had returned, so a FIFO that
blocked would hang the test rather than fail it. A shared helper,
`common::lazare_within`, runs the binary with output to files, kills it and
fails with a message once the bound passes; the test and the D-648 test use it.

## D-648. A FIFO named as the image or the log is refused without blocking (2026-12-22)

Review (2026-12-22), S11: `RawFile::open` and `open_log` used blocking opens,
so `lazare info <fifo>` or `--log-file <fifo>` hung until killed, Ctrl-C
included. On Unix both now open with `O_NONBLOCK`, refuse a FIFO or socket
through the opened handle, and clear `O_NONBLOCK` for what is kept, so
regular files and block and character devices (`/dev/sdX`, `/dev/null`)
work as before; a FIFO log with no reader (`ENXIO`) gets the same message.
The open stays an `openat` through `OpenOptions` (the strace-held open
tests of `tests/e01_hostile.rs` delay `openat`). Windows keeps `File::open`.
Test:
`d648_a_fifo_image_or_log_is_refused_without_blocking` (before: `info`
blocked until the 60 s bound).

## D-649. A --log-file that can no longer be written is reported and fails the run (2026-12-22)

Review (2026-12-22), S10: a write error on the log set `LogState::None`
without a word, so `--log-file /dev/full` (a full disk) exited 0 with an
empty log, although docs/UI.md calls an unwritable log path an error. The
renderer now says once on the terminal that the log can no longer be
written, and `main` turns an exit of 0 or 3 into 1, as for a report that
cannot be written; 2, 4, 5 and 130 stay. Exit 3 was not used because the
reports, already written, could not list the failure in `warnings[]`. Test:
`d649_a_log_that_cannot_be_written_is_reported_and_fails_the_run`.

## D-650. A report, log or session cannot replace a carved file (2026-12-22)

Review (2026-12-22), S12: reports are published by a rename after the carve
and nothing compared their paths with the carved files, whose names are
deterministic, so `--json-report OUT/00001_jpg_....jpg` replaced the carved
JPEG with the report that listed it. Before the scan, a report, log or
session path in `OUT` or `OUT/partN` with a carved file's name shape, or
`OUT/SHA256SUMS` with `--manifest`, is refused; before the reports are
written, each is checked against the actual `files[]`. Other names inside
`OUT` stay allowed. Tests: `d650_a_report_cannot_replace_a_carved_file`,
`d650_carved_names_are_recognised`.

## D-651. --no-fs conflicts with --offset and --partition (2026-12-22)

Review (2026-12-22), S13: `select_scan_regions` handled `--no-fs` before
`--offset` and never looked at `--partition`, so both were silently ignored.
Like `--mode unallocated/allocated`, they are now a usage error (exit 2)
with `--no-fs`. The benchmark's raw runs passed `--partition largest` with
`--no-fs`, so they now pass only `--no-fs`, which scans the same space. Test:
`d651_no_fs_conflicts_with_a_volume_choice`.

## D-652. --threads is bounded (2026-12-22)

Review (2026-12-22), S14: `--threads` took any `usize` and the rayon pool
creates every thread at once. The CLI accepts 0 to 1024 (`MAX_THREADS`);
`worker_pool` refuses more from a library caller and holds "one per CPU" to
the same bound. Tests: `d652_threads_are_bounded`,
`d652_the_worker_pool_refuses_too_many_threads`.

## D-653. --mode auto's help says what it scans (2026-12-22)

Review (2026-12-22), S15: the help said "detect volumes and scan all
regions", but `auto` resolves to the free space of the detected volumes
(and the gaps) when one is found, and to the whole image otherwise, as
docs/USAGE.md already said. The help and the doc comment say so. Test:
`d653_mode_auto_help_matches_what_it_scans`.

## D-654. The signature file is opened first and checked through the handle (2026-12-22)

Review (2026-12-22), N1: the `--signatures` loader checked the path with
`metadata` and then opened it, so a FIFO swapped in between blocked the open
and a symlink swap read another file. It now uses `util::open_regular_file`
like the session, config, verify and resume-state loaders. Test:
`d654_the_signature_loader_checks_the_opened_handle` (a directory, a FIFO
and a missing file; the swap race itself cannot be staged deterministically).

## D-655. The terminal and the log neutralise bidirectional marks (2026-12-22)

Review (2026-12-22), N2: `ui::term::sanitize` replaced only Unicode control
characters (Cc), so U+202E and the other bidirectional controls in a crafted
original name could reorder it on the terminal and in `--log-file`, while
the HTML page replaced them. One predicate, `is_reordering` (U+061C,
U+200E/200F, U+202A-202E, U+2066-2069, U+2028/2029), is used by both; the
terminal and the log show `\u{NNNN}`, the page U+FFFD. JSON and CSV keep the
raw string as data. Tests: `d655_sanitize_neutralises_reordering_characters`,
`bidi_overrides_and_controls_do_not_survive`.

## D-656. Regression test for the bounded E01 compression batches (2026-12-22)

Review (2026-12-22), R35: D-531 (one write compresses a few chunks per
thread at a time) had no dedicated test. A test-only per-thread peak counter
records the compressed copies one batch holds; one 64-chunk write on a
2-thread pool holds at most 8 (64 with the batching removed, checked), and
the image equals one written chunk by chunk. Test:
`d656_one_large_write_compresses_in_bounded_batches`.

## D-657. Fuzz targets for the verify lists and the resume state (2026-12-22)

Review (2026-12-22), S23: SECURITY.md said every parser has a fuzz target,
but the `lazare verify` manifest/report reader and the imaging resume state,
both listed there as untrusted files, had none. Two targets are added:
`verify_lists` (the first byte picks the manifest or the report reader, both
now reading from any reader) and `resume_state` (`ResumeState::parse`, then
a read-back of a fixed partial E01 file against the state's checkpoint, so
mutated seeds reach the group arithmetic of D-641). Each has seeds in
`fuzz/corpus`, a row in the `fuzz.yml` matrix, and `scripts/fuzz.sh --list`
reads it from `fuzz/Cargo.toml`; SECURITY.md counts 32 targets. Tests:
`d657_the_verify_lists_fuzz_entry_reads_both_lists`,
`d657_the_resume_state_fuzz_seed_replays`.

## D-670. The release gate builds the bench images and requires them (2026-12-22)

Review (2026-12-22), R21: the CI release gate allowed the `bench-images`,
`golden`, `repro:R7`, `repro:R8` and `repro:X17` skips and set
`LAZARE_REQUIRE_IMAGES` nowhere, so the golden check and the NTFS review
scenarios never ran in CI. `bench/make_images.py` now writes the FAT32
images with mtools (no mount, no root) and the NTFS images through a loop
device attached by offset and an ntfs-3g mount, so no udev partition node is
needed. The release-gate job installs `parted`, `mtools` and `qemu-utils`,
runs `sudo python3 bench/make_images.py --force` before the gate and sets
`LAZARE_REQUIRE_IMAGES=1`; the allow-list keeps only `perf-o-images`
(DeletedImage is not public). The images are not byte-reproducible (volume
serials, timestamps), but nothing needs them to be: golden compares the
carved files with the tracked corpus hashes, and R7/R8 only need the
structure. The tracked manifests are regenerated by the new builder. A fresh
local build gave GOLDEN GREEN (8 of 8) and PASS for R7, R8 and X17. Tests
`test_d670_fat32_images_need_no_root`,
`test_d670_fat32_image_is_written_without_a_mount`,
`test_d670_ci_builds_and_requires_the_bench_images`,
`test_d670_image_tool_check_lists_what_make_images_runs`.

## D-671. The Part O self-check fails on a missing read count (2026-12-22)

Review (2026-12-22), R22: when either self-check count lacked `read_bytes`,
`same_read_bytes` returned `None` and the check only printed `not
measured`. `self_check_reads` now fails the gate when a count is missing and
the counter is required (`--require-counter`) or reported OK for either run;
with no counter and none required it stays a note. Test
`test_d671_self_check_fails_when_a_count_is_missing`.

## D-672. Every performance limit is required and type-checked (2026-12-22)

Review (2026-12-22), R28: `perf_gate.py` rejected unknown thresholds but not
missing ones, so deleting `[scenarios.s9_4m]` removed its limits and the
gate stayed green; `perf_gate_o.py` accepted a missing key and then raised
`KeyError` instead of exiting 2. `perf_gate.py` now requires a table for each
implemented scenario with its limits (`REQUIRED_KEYS`), checks each value's
type, and requires a committed baseline median for a relative limit;
`perf_gate_o.py` requires every table and key of `THRESHOLD_KEYS` and checks
labels, 64-digit hex digests, whole numbers and positive limits. Either
exits 2 with the list. Tests
`test_d672_missing_or_mistyped_limit_is_an_error`,
`test_d672_deleted_scenario_stops_the_gate`,
`test_d672_relative_limit_needs_a_baseline`,
`test_d672_missing_or_mistyped_key_is_an_error`,
`test_d672_missing_key_exits_2_not_a_traceback`.

## D-673. A measured 0.0 MiB peak is a measurement (2026-12-22)

Review (2026-12-22), R29: `check_vmhwm` tested `if not peak`, so a measured
0.0 MiB failed as "not measured". It now tests `peak is None`. Test
`test_d673_measured_zero_peak_is_a_measurement`.

## D-674. X15 checks the median of its timed pairs (2026-12-22)

Review (2026-12-22), S19: X15 sorted its nine paired ratios and tested
index 1, so it fired only when eight of nine pairs were slow, while its
message called the value the median. `x15_slow_median` uses
`statistics.median` for the ratio and for the reported times. Test
`test_d674_x15_checks_the_median_pair`.

## D-675. Gate helpers kill a scan that does not finish (2026-12-22)

Review (2026-12-22), S21: `perf_gate.py`, `repro_x08b.py` and
`repro_x26.py` waited with `os.wait4(pid, 0)`, so a hanging scan hung the
gate that exists to catch hangs. `scripts/child_wait.py::wait4_deadline`
polls with `WNOHANG` and kills the child with SIGKILL at the deadline, still
reading the peak RSS from the final wait. `perf_gate.py` allows 300 s per
run (a timed-out run fails its scenario); x08b and x26 allow
`max(60, 4 × --max-seconds)` or `--kill-after`, well past the limit they
check, so a slow runner still fails with its measurement. Tests
`test_d675_a_hung_scan_is_killed_at_the_deadline`,
`test_d675_x26_child_is_killed_at_the_deadline`,
`test_d675_default_deadline_is_past_the_checked_limit`,
`test_d675_no_helper_waits_without_a_deadline`.

## D-676. X08 reaches the VMDK grain tables it tests (2026-12-22)

Review (2026-12-22), S20: the X08 fixture set the embedded descriptor offset
to 0 (the header) while writing the descriptor at sector 1, so `lazare info`
refused the file with "no embedded descriptor" before any grain directory
was read, and the scenario passed on any non-signal exit. The header now
matches `tests/regress_vmdk_safety.rs::sparse_image` (flags 0, descriptor at
sector 1, one sector), and `x08_reader_reached` requires exit 0 or the
"no filesystem found" refusal that only a read through the grain tables
produces. Tests `test_d676_x08_fixture_has_its_descriptor_where_the_header_says`,
`test_d676_x08_fails_when_the_vmdk_is_refused`.

## D-677. make_corpus.py does not fake its edge-case samples (2026-12-22)

Review (2026-12-22), S17: without exiftool, or ImageMagick's `convert`, or
when either failed, the EXIF-thumbnail JPEG and the interlaced PNG were
written without their property but kept their names and descriptions. The
script now stops unless `--allow-missing-tools` is given, in which case the
entry's description says what is missing; the manifest records which tools
were found (`tools`) and, for each edge-case entry, the property as read
back from the written bytes (`properties`). numpy and Pillow are imported
lazily so the checks can be tested without them. The tracked corpus already
has both properties (an 8648-byte thumbnail, Adam7). Tests
`test_d677_missing_tool_stops_the_corpus`,
`test_d677_properties_are_read_from_the_bytes`.

## D-678. The document check lists the repository's files (2026-12-22)

Review (2026-12-22), R36: d574 read the root and `docs/` directories, so an
untracked Markdown file (a working review) failed it. `markdown_documents`
takes the list from `git ls-files` (root and `docs/` only) in a checkout and
from the directory listing outside one or when git fails. Test
`d678_document_list_follows_git_and_falls_back_to_the_directory`.

## D-679. The generated flag table shows a computed default (2026-12-22)

Review (2026-12-22), R37: `--max-work-per-candidate` (and `--spool-dir`) have
no clap default, so `bench/render_docs.py` rendered `off` although their
help states the default as "(...; default: TEXT)". The renderer now takes
that prose default when clap prints no `[default: ...]`; clap's own default
still wins. The `docs/USAGE.md` table changes in two rows when regenerated.
Test `test_d679_computed_default_is_read_from_the_help`.

## D-680. The mkntfs tests run on every push (2026-12-22)

Review (2026-12-22), R38: the changelog said the mkntfs tests run in the
nightly workflow, but `LAZARE_REQUIRE_MKNTFS=1` in the ordinary test,
coverage and release-gate jobs makes `build.rs` enable the cfg that
un-ignores them, so they run on every push; the nightly sets it too, so its
`cargo test -- --ignored` covers only the slow sweeps and the exFAT export.
The workflows were right and stay as they are; the changelog wording is
corrected. Test `test_d680_mkntfs_tests_run_in_the_push_jobs` keeps the
push jobs running them.

## D-681. The schema-one check covers the case keys (2026-12-22)

Review (2026-12-22), R39: `d576_schema_description_matches_what_schema_one_drops`
scanned without case options, so `case_id` and `examiner` were never
written and never compared with the schema description. Both runs now pass
`--case-number` and `--examiner`, and the schema-2 report must contain both
keys.

## D-682. The user documents match the code (2026-12-22)

Review (2026-12-22), S24-S27: `docs/HOW_IT_WORKS.md` left ext2/3/4 and XFS
out of the allocation table and of metadata recovery and limited fragment
recovery to FAT, exFAT and NTFS; `docs/LIMITATIONS.md` limited index-guided
reassembly to the same three and said files added by fragment recovery are
not charged to the pool (they are, after each stage); `docs/USAGE.md` said
`fragments` and `images` need nothing (they skip with
`FRAGMENT_RECOVERY_SKIPPED` without a volume), that durations take `ms`
(`--time-budget` takes whole seconds only) and that a pipe never gets a
banner or colour (`--color always` gives both); `docs/REPORTS.md` named three
of the eight join methods of the schema. Each was checked against the code
and corrected. Test `test_d682_reports_names_every_join_method`.

## D-683. Scale limits, design debt and accepted risks are written down (2026-12-22)

Review (2026-12-22), R30, R32, R33, R34: confirmed in the code and not
changed in this round (each is an architecture change or an accepted
design choice). `docs/LIMITATIONS.md` gains a Scale entry (split segments
held open, serial writes through one 64 KiB buffer, the in-memory JSON
report, the fixed unreadable-range cap) and says that
`METADATA_VERIFIED_ONLY` and `METADATA_UNSUPPORTED` keep exit code 0;
`docs/ARCHITECTURE.md` gains section 8 with the known limits, the supported
VMDK caps, the structure debt and the accepted risks with their sources.

## D-684. ext4 block-map runs never overlap, and the overwrite check polls the stop (2026-12-23)

Review (2026-12-23), P1 (and its fix-first item 1): `Walk::push` merged only
exactly adjacent runs and took each extent entry's logical block as given, so
a damaged or crafted tree could hand `overwritten()` up to
`max_runlist_entries` (4096) runs that all cover the same logical blocks, and
that loop visited `run.len` blocks per run with no stop poll; `charge(1)` per
bitmap cache miss only grew a counter the loop never read. `push` now drops
an entry that starts inside or before what the map already holds and marks
the map incomplete (the rule the XFS map already follows), so the runs kept
are ascending and disjoint and the overwrite check visits each of at most
`want_blocks` blocks once. The check also polls the deadline and interrupt;
blocks it did not reach leave the overwrite state unknown
(`allocation_state_unknown`), never "not overwritten". The directory-name
walk, which reads the same runs, gains the same bound. Tests:
`d684_overlapping_or_backward_extents_are_dropped` (unit, inode),
`d684_the_overwrite_check_stops_at_the_deadline` (unit, recover).

## D-685. An incomplete ext4 block map gets no zero-filled tail (2026-12-23)

Review (2026-12-23), N14: after `block_map` stopped early (a node out of
range, unreadable or over a cap), `pieces()` still filled the bytes from the
last run to the declared size with a `Sparse` piece, which the materialiser
zero-fills, so the recovered file claimed its full size with made-up zeros.
Those bytes are unknown, not a hole: on an incomplete map the entry now ends
with its last run (`ext4_block_map_incomplete` was already noted and the
`block_map` check already fails). A complete map still ends in a sparse
tail, as the kernel reads a file whose size passes its last extent. A gap
between runs of an incomplete map is still filled as sparse, since a hole
and a lost child node cannot be told apart there; the entry is downgraded
for its non-physical piece. Test:
`d685_an_incomplete_map_gets_no_zero_filled_tail` (unit, recover).

## D-686. A journal replay cut short by its own map is reported as partial (2026-12-23)

Review (2026-12-23), N15: `journal::open` kept `BlockMap::incomplete` of the
journal inode's map but nothing read it; `fs_block` returned `None` for a
log block the map did not reach, the transaction walk ended there, and
`Overlay::capped` stayed false, so `lazare info` and the scan said the
journal was replayed cleanly. The log reader now records when it asks for a
log block it cannot map or cannot read, and both the replay overlay and the
log scan count that as stopping early, so the "only partly replayed" warning
and the journal detail appear. Test:
`d686_a_replay_cut_short_by_an_incomplete_journal_map_is_partial` (unit,
journal, on `ext4_dirty` with the map cut after log block 1).

## D-687. XFS groups whose inode tree or AGI cannot be read count as unscanned (2026-12-23)

Review (2026-12-23), N25: in `scan_inodes` a group whose `free_slots` failed
added one to `mft_skipped` and nothing else; once every group had been
passed, the final adjustment from the superblock free count did not run, so
the free inodes of that group were never reported as unscanned. A group
whose inode tree walk fails now reports the AGI's free count as unscanned
(still one skipped record); a group whose AGI itself cannot be read has no
count of its own, so the superblock's free count less the groups read is
added, as for groups not reached (D-581). Test:
`d687_a_group_with_an_unreadable_inode_tree_counts_its_free_inodes_as_unscanned`
(xfs, both cases).

## D-688. Staged XFS tests for a freed V4 inode and a sparse inode chunk (2026-12-23)

Review (2026-12-23), R-unix: `xfs_v4.deleted` is empty because the kernel no
longer mounts V4, and no fixture has a sparse inode chunk. The fixture
script needs `mkfs.xfs`, `xfs_db` and a kernel mount, none available where
this was done, so the two paths are staged on the existing images instead:
a free slot of `xfs_v4`'s inode chunk is given the extent record of one
block holding a PNG, as the kernel leaves a freed inode, and is recovered
through the V4 inode core; on `xfs_v5` (sparse inodes on) the top four
hole-mask bits of group 0's chunk mark its last 16 free slots as never
allocated, with the AGI free count lowered to match, and those slots are not
read. Both pass on the code as it was: they add coverage, not a fix. The
other two remaining items were checked and kept as documented: the XFS log's
newest-record CRCs are still not verified (D-484, `docs/LIMITATIONS.md`; a
torn last write reads as not cleanly unmounted, the cautious side), and
`GroupDesc::usable()` still ignores `stale` (D-582: locations do not move
after mke2fs, and a stale `BLOCK_UNINIT` is already refused); the user
limits now also say that a stale backup descriptor's inode table is read
only as far as that descriptor says it was used. Tests:
`d688_a_freed_v4_inode_that_kept_its_extent_is_recovered`,
`d688_the_holes_of_a_sparse_inode_chunk_are_not_read` (xfs).

## D-700. Every FAT copy is compared; copies that disagree leave allocation unknown (2026-12-23)

Review (2026-12-23), N3: `read_fat` read only the first FAT copy of a
FAT12/16 volume, `read_fat32_table` tried the second FAT32 copy only when the
first failed `fat32_table_problem` (media descriptor and root cluster), and
the metadata pass read FAT #1 again with no check when no table was kept. A
first copy that kept entries 0, 1 and the root but lost the other chains was
trusted, so live files were reported as free space and carved as deleted
under `--mode unallocated`; on the benchmark smoke image with FAT #1 cleared
past the root, 14 clusters of a live file became free. `choose_fat` now reads
the first copy that looks like a FAT (D-174's fallback, now for FAT12/16 too)
and compares every other copy that looks like a FAT with it, entry by entry
from cluster 2 (28-bit values; entries 0 and 1 hold the media descriptor and
the dirty flags), FAT32 in 4 MiB slices so the second copy never doubles the
memory. Nothing tells which of two disagreeing copies is right (a damaged
copy and an interrupted update look alike), so the volume is kept with
allocation unknown through `mark_allocation_unknown` (D-600), no table is kept
for the scan, and the metadata pass, reading the copies again, marks each
deleted entry's allocation state unknown instead of counting reused clusters;
the first usable copy still gives the directory chains. A copy that is
unreadable or no FAT cannot contradict the one in use. With FAT32 mirroring
disabled (`BPB_ExtFlags` bit 7) only the active copy is current, so it is read
first and not compared. Tests
`d700_fat32_copies_that_disagree_leave_allocation_unknown`,
`d700_fat32_with_mirroring_disabled_reads_the_active_copy` and
`d700_fat16_copies_that_disagree_leave_allocation_unknown` (FAT16 through the
CLI: `VOLUME_ALLOCATION_UNKNOWN`, nothing read in `--mode unallocated`, and
the second copy used when the first has no media descriptor).

## D-701. A too-short exFAT allocation bitmap keeps the volume (2026-12-23)

Review (2026-12-23), P4: `read_bitmap` `bail!`ed when the bitmap's recorded
length was shorter than the cluster count needs, and `parse` propagated the
error, so the volume was dropped although D-600, `docs/USAGE.md` and the
CHANGELOG promise to keep it with allocation unknown, as NTFS does for a short
`$Bitmap`. A short map now returns the reason as an untrusted map, and the
volume is kept with no cluster counted as free; the metadata pass already
treated an unusable map as unknown. A length above 128 MiB is still refused.
Test `d701_too_short_exfat_bitmap_keeps_the_volume_with_allocation_unknown`.

## D-702. exFAT bitmap and directory buffers are bounded by `--max-memory` (2026-12-23)

Review (2026-12-23), P9: `read_clusters` appends run after run to one buffer,
up to 64 MiB for the root and 128 MiB plus a cluster for the bitmap, while
`--max-memory` (`MetadataReads::check_read`, D-308) was applied to each read,
so a fragmented root or bitmap could hold far more than the limit. The
review's correction holds too: the deleted-entry walk's directory limit came
from `max_work_bytes`, not from `--max-memory`. The bitmap's recorded length
is now checked before it is read, every run is checked with what the buffer
already holds, and the walk cuts a directory at what `--max-memory` leaves for
one read (as at the work budget) instead of failing the pass. Test
`d702_exfat_bitmap_and_root_runs_are_charged_together_against_max_memory`
(three 4 KiB runs pass a 16 KiB limit and fail a 6000-byte one, for the root
and for the bitmap; without the per-run check the root case passed).

## D-703. Resident bytes and mapped shadow-copy pieces are charged to the piece budget (2026-12-23)

Review (2026-12-23), P5 and P11: the D-605 piece budget charged one piece per
`MetadataPiece`, so a resident value (up to the record size) cost as much as a
64-byte run (P11). For shadow copies, `record_entry` charged the snapshot
entry's pieces, then `snapshot_to_image` replaced them with one image piece
per run the snapshot keeps elsewhere (up to one per 16 KiB block) and the
entry was kept with no further charge (P5). `piece_units` now counts a
resident piece's bytes in piece sizes, and `record_entry` charges that.
`snapshot_to_image` takes the units the entry may hold (what it was charged
plus what the snapshot scan has left), cuts the mapped pieces there and marks
the entry `truncated_by_limits` with `clipped_from`, and `vss_entries` charges
the extra units. Tests `d703_ntfs_resident_bytes_are_charged_to_the_piece_budget`
and `d703_snapshot_pieces_are_bounded_once_mapped` (unit, with a test-only
`Store::with_copies`).

## D-704. An allocated row keeps bytes that overlapping volumes share (2026-12-23)

Review (2026-12-23), N13: `flatten_regions` sorted rows by start and let the
first one keep overlapping bytes; D-172 favoured allocated rows only at an
equal start. `plan_extents` subtracts every volume's allocated extents from
the free ones (D-172), so on an image whose partitions overlap, a free row of
the first volume covered the second volume's boot sector and FAT and was
reported as free and scanned though nothing read it. Rows are now flattened by
priority: allocated rows first, then free rows outside them, then gaps and
unsupported partitions outside both (a volume's free bytes are read whatever
partition or gap they also lie in), each class by start as before and still in
linear-logarithmic time. The differential oracle sorts by the same priority
and the property test now draws every row kind. Test
`d704_a_free_row_never_covers_another_volumes_allocated_bytes` (two FAT32
partitions, the second inside the first's free space: the second's boot
sector is in an allocated, unscanned row and every scanned row is in the
plan).

## D-720. SQLite index records kept by the placer are bounded (2026-12-23)

Review (2026-12-23), P2: the SQLite placer copied the local record of every
cell of each interior index page it placed into `keys` with no byte count,
and `btree_in` accepted a page whose cell pointers all led to one large
record, so one crafted 64 KiB page could cost hundreds of MiB of copies
outside `--max-memory`. `btree_in` now refuses a page whose cells overlap
(real b-tree cells never do; `cell_ok` returns where each cell ends), which
bounds the records of one page by its size, and the kept records are counted
in `IndexKeys` against `SqlitePlan::key_bytes`: `MAX_KEY_BYTES` (16 MiB) or a
sixteenth of the pool, reserved in the head's planning window with the page
cache. A record past the cap is not kept; the index page it would bound is
checked against its other neighbour only and the placement notes that it is
less proven, so the result is `suspect`.
`d720_a_page_whose_cells_share_one_record_is_refused` and
`d720_index_records_kept_stay_within_their_cap` check both.

## D-721. Index-reassembly sweeps tell their endings apart and planning honours the stop (2026-12-23)

Review (2026-12-23), P7 and N1: `Space::sweep` returned `None` for the match
cap, the deadline and an unreadable chunk alike and never polled `Stop`, and
`Walker::relocate_at` reported every `None` as "too many matches"; the SQLite
placer, the MP4 tail sweep, the ZIP directory search and the ZIP plan
matching polled only the head's deadline, so Ctrl-C and `--time-budget` were
seen only between heads. A `Clock` (the head's deadline and the run's
`Stop`) now goes to the walker, the bridge, the SQLite placer, the MP4 plan,
`ZipIndex::new` and `ZipIndex::plan`; `sweep` returns
`Result<_, Miss>` with `TooMany`, `Deadline`, `Stopped` or `Unreadable`, and
the walker passes the ending through. `Miss::Stopped` is reported as
"stopped by Ctrl-C or --time-budget" and does not mark the stage timed out
(the run reports the stop itself); a plan that fails after the stop is named
the same way. The D-627 test now expects `Stopped`.
`d721_sweep_tells_its_endings_apart`,
`d721_locator_sweep_at_the_deadline_is_not_too_many`,
`d721_sqlite_placement_ends_at_the_stop` and
`d721_mp4_tail_plan_ends_at_the_stop` check it.

## D-722. A ZIP index cut short by the deadline marks the stage timed out (2026-12-23)

Review (2026-12-23), P8: the ZIP central directories are searched once per
volume with the first ZIP head's deadline and cached; a search the deadline
ended returned a partial list with no flag, and later heads reused it, so a
head whose directory lay past the cut was "with no usable index" in a run
reported as deterministic. `Space::find_all` and `directories` now return how
the clock cut them, `ZipIndex::cut` keeps it, and every ZIP-family head
planned against a cut index marks the stage timed out
(`nondeterministic_stop`). The index is still reused rather than rebuilt:
rebuilding it with each head's own deadline would spend every later head's
time on the same search. `docs/LIMITATIONS.md` says so.
`d722_a_head_planned_against_a_cut_zip_index_marks_the_stage_timed_out`
checks that a complete index places the head and a cut one marks the stage.

## D-723. A fragment deadline reached while listing joins is the fragment time limit (2026-12-23)

Review (2026-12-23), P10: join enumeration ends at the fragment deadline but
`candidate_joins` returned the possibly empty list with no signal, and the
per-join loop that asks `time_exhausted` never ran for an empty list; for a
JPEG head the PNG chain fallback returned at its kind check before its time
check. On the last head `state.time_limit` stayed false: no
`FRAGMENT_TIME_LIMIT`, `nondeterministic_stop: false`. `attempt_head_joins`
now asks `time_exhausted` right after the enumeration, and
`attempt_png_chain` asks it first. `docs/REPORT.md` says so.
`d723_a_deadline_reached_in_join_enumeration_marks_the_time_limit` checks
both paths.

## D-724. Image reassembly shares the fragment stage's time limit (2026-12-23)

Review (2026-12-23), N2: `reassemble_images` started its own
`Instant::now() + --fragment-time-limit`, so the fragment stage could take
twice the limit, could add joins after `FRAGMENT_TIME_LIMIT` was earned, and
an overrun of the image pass alone never set `FRAGMENT_TIME_LIMIT`. It now
uses `FragmentScanState::deadline` (the B-06 start plus the limit), and a
stop at that deadline also sets the fragment time limit, so
`FRAGMENT_TIME_LIMIT` and `nondeterministic_stop` come with
`IMAGE_REASSEMBLY_LIMIT`. `docs/USAGE.md`, `docs/REPORT.md` and
`docs/LIMITATIONS.md` say that the limit covers both.
`d724_image_reassembly_shares_the_fragment_deadline` checks that a fragment
stage past its limit tries no image head and reports the limit.

## D-725. The PNG chunk-CRC probe allowance is written down (2026-12-23)

Review (2026-12-23), remaining items: the PNG head probes are capped by
count but not charged as work units. Confirmed and kept: D-621 gave them an
allowance of their own (`--fragment-max-candidates` probes, apart from the
join units) so that clean PNGs cannot use up the joins of broken ones; each
probe reads at most the oracle cap (8 MiB, at most a quarter of the pool)
into one charged buffer and stops at the fragment deadline and the stop.
`docs/REPORT.md` already described the allowance; `docs/LIMITATIONS.md` now
also says that the probes are not counted against
`--max-work-per-candidate`. No code change.

## D-740. The kept records leave the write buffer free, and a write buffer that does not fit is a warning (2026-12-23)

Review (2026-12-23), N5: the charge of the kept records (`recharge_records`
in `src/scan.rs`, the custom pass's `keep`) could grow until it pinned the
whole working pool, because `MemoryBudget::try_pin` accepted anything up to
the pool. `write_outputs` then reserved its 64 KiB buffer with `?`, the
`TooLarge` error ended `run_scan`, and the CLI wrote only the read-abort
partial report: no report of the finished scan and no carved file. Now the
kept records are a `HeldCharge::keeping(budget, WRITE_BUF_LEN)` whose
`try_grow` never pins the pool's last `WRITE_BUF_LEN` bytes (a growth past
that is the existing `CANDIDATE_LIMIT` warning, the records are kept), and a
write-buffer reservation that still fails is returned as the write stage's
failure, so `publish_scan_outputs` reports it as `OUTPUT_WRITE_FAILED` and the
report is written. Tests: `d740_kept_records_leave_the_write_buffer_free`,
`d740_write_buffer_failure_is_a_warning_not_a_lost_report`.

## D-741. A crop repair is rebuilt under the limits it was built with (2026-12-23)

Review (2026-12-23), N16: the carve stage built a crop repair with
`ValidationLimits::new(max_validator_memory.min(budget.limit()))` and the
write stage rebuilt it with the same expression, but at write time
`budget.limit()` is smaller (the kept records are pinned and the prefix and
output are reserved), so a rebuild under the smaller validator limit could
give other bytes or none and the file was dropped as `SOURCE_CHANGED` although
the source had not changed. `CarvedData::crop_repair` is now
`Option<ValidationLimits>`, holding the limits the repair was built under, and
`rebuild_crop_repair` uses them. Test:
`d741_crop_repair_rebuild_uses_the_recorded_limits` (it also checks that the
pool's smaller limit gives other bytes for the same prefix).

## D-742. The `--recover metadata` analysis and decode check are metered (2026-12-23)

Review (2026-12-23), N17: `metadata_analysis_for_entry` called
`analyze_with_limits` and `analyze_entry_contained` called
`validate_deep_detail`, both without a `WorkMeter`, so
`--max-work-per-candidate` did not bound the metadata pass while
`docs/LIMITATIONS.md` said it counts what each analyzer and validator reads.
Each type tried for an entry now gets a `WorkCounter` of
`effective_max_work`, as a carve candidate does, and the decode check shares
the accepted type's counter. An entry that reaches the limit is counted in the
new `MetadataPassStats::work_limited` (not as a parse failure) and the pass
adds one `WORK_LIMIT` warning (already in the exit-3 set). Test:
`d742_metadata_analysis_and_validation_are_metered` (analysis and validation
limits separately).

## D-743. A repaired row over an unreadable region is `suspect` (2026-12-23)

Review (2026-12-23), N18: `apply_unreadable_regions` set the row's validity
with `Validity::from_legacy(Partial, analysis.status(repaired))`, which is
`Repaired` for a repaired row because `from_legacy` checks the repaired
status first, so the row kept `validity: repaired` and
`validity_reason: repair_revalidated` while its own new
`overlaps_unreadable_region` check failed. A repaired row is now `suspect`
there, like a complete row that fails that check, and its reason is
`failed_check:overlaps_unreadable_region`; a truncated row stays `partial`.
Test: `d743_repaired_row_over_an_unreadable_region_is_not_repaired`.

## D-744. The results table and footer saturate the byte sums (2026-12-23)

Review (2026-12-23), N19: `type_row` and `footer_rows`
(`src/scan/summary.rs`) added `CarvedFile::size` with `Iterator::sum`; a
metadata row's size is the declared size a crafted image controls and release
builds keep `overflow-checks = true`, so two huge rows panicked after the scan
and before the reports were written. Both now use `total_size`, which folds
with `saturating_add`. The other sums in the report paths were checked: the
table's total already saturates (`src/ui/table.rs`), the `GAP_NOT_SCANNED`
total adds disjoint gaps of one image, and the carve-batch charge now folds
with `saturating_add` too (D-746). Test:
`d744_huge_declared_sizes_do_not_overflow_the_summary`.

## D-745. A metadata time-budget stop marks the run `nondeterministic_stop` (2026-12-23)

Review (2026-12-23), N22: `merge_metadata_report` (`src/cli.rs`) propagated
only `stats.interrupted`, so a `--time-budget` stop during `--recover metadata`
(`METADATA_TIME_LIMIT`) left `nondeterministic_stop: false`, contrary to
`docs/LIMITATIONS.md`. It now also ORs in `stats.time_limited`. Test:
`d745_metadata_time_stop_is_nondeterministic`.

## D-746. The carve `CANDIDATE_LIMIT` message counts files, and the let-go batch's other outcomes are kept (2026-12-23)

Review (2026-12-23), N26: when a carve batch's results no longer fitted,
`carve_candidates` said "holds the results of N carved candidate(s)" with N
counting every outcome (rejections and contained panics too), called the
batch that had just been carved and was let go "not carved", and dropped that
batch's rejections and contained panics before the post-filter, so they never
reached `stats.rejected` or `internal_errors`. The decision is now
`keep_carve_batch`: it counts only `CarveOutcome::Carved` in `KeptTally`, lets
the batch's carved files go and keeps its other (small) outcomes when they
fit, and `carve_results_limit_warning` says how many files are held, how many
carved files were discarded and how many candidates were not carved. Tests:
`d746_batch_over_the_cap_counts_files_and_keeps_other_outcomes`;
`d309_carve_results_are_charged_and_bounded` now looks for the new wording.

## D-747. The HTML page's total preview bytes are no more than `--max-memory` (2026-12-23)

Review (2026-12-23), N29: `html_options` clamped the per-file preview read and
the EXIF total to `--max-memory` (D-646) but left `max_decoded_bytes`, the
carved bytes read for previews in all, at its 256 MiB default, while
`docs/REPORTS.md` says every bound is at most `--max-memory`. It is clamped the
same way now, so the document is correct as written. Test:
`d747_html_preview_total_stays_within_max_memory`.

## D-760. Free PDF xref entries are tombstones (2026-12-23)

Review (2026-12-23), N4: the classic table dropped `f` entries and the xref
stream dropped type-0 entries, and the newest-first merge kept the first
in-use entry per object number, so an object a newer revision freed was
taken from an older revision and a `/Root` the newest xref freed still
validated as `decoded`. Each section now keeps its free object numbers; the
merge reads a section's in-use entries first, then marks its free numbers as
seen, so an older entry for a freed object is discarded whatever its
generation (inside one section an in-use entry still wins). The `/Root`
reference's generation must also match the in-use entry the xref holds
(zero for an object in an object stream), since `5 0 R` does not name
`5 1 obj`. Free entries now count against the shared entry budget. Tests:
`d760_an_object_freed_by_a_newer_revision_is_not_resurrected`,
`d760_root_reference_generation_must_match_the_xref`.

## D-761. A hybrid PDF's trailer is its classic trailer (2026-12-23)

Review (2026-12-23), N6: the section named by `/XRefStm` was pushed before
the classic section that referenced it, so it became the "newest" section
and its dictionary decided `/Root`, `/Size` and `/Encrypt`; a valid hybrid
file whose stream does not repeat `/Root` was suspect, and a stream without
`/Encrypt` hid the trailer's. Following ISO 32000-1 7.5.8.4, the stream is
now merged into its classic section: the classic trailer gives `/Root`,
`/Size` and `/Prev`, the stream's in-use entries come first (a reader that
supports streams finds the hidden objects there, which the table leaves out
or marks free), and `/Encrypt` in either part flags the file. The
`xref_stream` and `stream_length` notes say a stream was parsed. Test:
`d761_hybrid_file_uses_the_classic_trailer`.

## D-762. A PDF reference is not a direct integer (2026-12-23)

Review (2026-12-23), N10: `direct_int` parsed the first number after a key,
so `/Length 12 0 R` read as 12 and the "not a direct integer" unsupported
paths for xref-stream and object-stream lengths never fired. A number
followed by a generation and `R` is now refused. An indirect `/Prev` or
`/XRefStm` in a trailer is unsupported instead of silently ending the chain.
Test: `d762_direct_int_refuses_an_indirect_reference`.

## D-763. A cut PDF keeps its stream-bounded end (2026-12-23)

Review (2026-12-23), N8: in a PDF with no footer, after the end was set to
the last verifiable byte of the open FlateDecode or DCTDecode stream, a later
`" obj"` (stream data or padding) still moved the end past it while the note
still credited the stream. The `" obj"` extension now runs only when no
stream bound was set, takes only a real `N G obj` header, and ignores any
inside the open stream's data. Test:
`d763_a_later_obj_does_not_move_a_stream_bounded_end`.

## D-764. A RAR 5 vint that overflows 64 bits is refused (2026-12-23)

Review (2026-12-23), N7: the tenth vint byte was shifted by 63, so its high
bits were dropped and 2^64 + 5 read as 5. A tenth byte above 1 (which
includes a continuation bit) now makes the vint malformed. Test:
`d764_overflowing_vint_is_refused`.

## D-765. A damaged RAR 2.x walk is not an implied end (2026-12-23)

Review (2026-12-23), N9: for an archive whose files all need RAR 2.0, any
damaged stop became `Implied`, reported complete with score 100, including a
header CRC failure and a cut inside the next block header. The implied end
now needs a clean stop: nothing left, a zero tail shorter than a header, or
next bytes whose type byte names no block. A header that fails its CRC or a
cut inside a header stays incomplete (score 50, `rar_blocks` check). Other
data that happens to look like a block header after a whole archive now
reads as damage; the type byte rules most file headers out, and
`docs/LIMITATIONS.md` says so. Test:
`d765_rar2_implied_end_needs_a_clean_stop`.

## D-766. A SQLite junction inside a page needs the next page parsed (2026-12-23)

Review (2026-12-23), N11: when the junction of a stitched database fell
inside a page, the pages before and after it were the same page, so the
check only proved the mixed page was parsed; the second fragment's bytes in
it could be bytes nothing reads (a freelist trunk past its leaf list, free
space). For an in-page junction the next page, wholly the second fragment's,
must also be a page the walk parsed. A page-boundary junction is unchanged.
Test: `d766_in_page_junction_needs_the_next_whole_page_parsed`.

## D-767. PNG decode validation bounds its bad-CRC notes and checks (2026-12-23)

Review (2026-12-23), N12: decode validation kept one note and one check per
bad-CRC chunk with no cap, while the structural parser caps at 16 (D-276),
so a file of tiny bad-CRC chunks grew both with its size outside the
validator memory budget. Both now stop at the structural parser's bound and
one note counts the rest. Test:
`d767_decode_crc_notes_and_checks_are_bounded`.

## D-768. The PDF score row matches the code (2026-12-23)

Review (2026-12-23), N28: `docs/HOW_IT_WORKS.md` said the PDF score adds 10
per object; the analyzer adds 10 once when objects are present. The row is
corrected.

## D-780. `--json` output escapes control and reordering characters the JSON way (2026-12-23)

Review (2026-12-23), P3: every `--json` document and NDJSON line went through
`ui::out_line`, whose `term::sanitize` writes a reordering character as
`\u{202e}` and a C1 or DEL control as `\xNN`; neither is a JSON escape, so
`lazare info --json` on an image whose path held U+202E printed invalid JSON
(also `image --json`, `image --hash-only --json`, `scan --json` and
`verify --json`). `ui::out_json` now writes these documents through
`term::json_safe`, which turns each control or reordering character left by
`serde_json` (which already escapes C0 controls) into `\uNNNN`: the output is
valid JSON, decodes to the original text and still cannot drive or reorder a
terminal. Text output keeps `sanitize`. `docs/UI.md` says so. Tests:
`ui::term::tests::d780_json_output_is_neutralised_and_stays_valid_json`,
`ui_output::d780_json_output_stays_valid_json_for_hostile_paths`.

## D-781. A resume checks the unreadable ranges its state records (2026-12-23)

Review (2026-12-23), P6: `SourceCheck::new` took the state's `unreadable[]`
as known-bad ranges, `compare` skipped them with either `--resume-check`, and
`continue_partial` copied them into this run's log, so an edited or damaged
state could hide copied bytes from the comparison with the source and mark
them unreadable in the map (the SHA-256 check covers the partial copy, not
the range list). A copy zero-fills what it cannot read, so the read-back now
requires zeroes in every recorded range (`SourceCheck::check_known_bad`,
whatever `--resume-check` compares), and `check_matches` refuses a range that
starts at or past the checkpoint (a range is logged by a read of the copied
part). Reading those ranges from the source again would not help: a sector
that reads now legitimately differs from the zeroes written. Test:
`imaging_resume::d781_recorded_unreadable_ranges_must_match_the_partial_copy`;
`d529_many_recorded_ranges_are_compared_in_one_pass` now places its ranges on
zero bytes.

## D-782. The benchmark documents list every corpus prerequisite (2026-12-23)

Review (2026-12-23), P12: `docs/BENCHMARK.md` listed the image and comparison
tools but not `exiftool`, ImageMagick `convert` or Python's `numpy` and
`Pillow`, which `bench/make_corpus.py` needs (it stops without the two tools
unless `--allow-missing-tools`), and `docs/BENCHMARK_PROTOCOL.md` had no tool
list. Both now name them and what `--allow-missing-tools` does.

## D-783. The developer helpers parse their arguments with argparse (2026-12-23)

Review (2026-12-23), P13: `scripts/ntfs_history_eval.py --help` (or no
argument) raised `IndexError`, and `scripts/ext4_fixture_payloads.py --help`
wrote its payloads into a directory named `--help`. Both use `argparse` now:
`--help` prints usage and writes nothing, a missing argument exits 2 with a
message. Tests: `HelperArgsTest.test_d783_ntfs_history_eval_help_and_missing_arguments`,
`HelperArgsTest.test_d783_ext4_fixture_payloads_help_writes_nothing`
(`scripts/test_tooling.py`).

## D-784. The document check tells a git checkout from a git failure (2026-12-23)

Review (2026-12-23), P14: `markdown_documents` (`tests/no_internal_codes.rs`)
fell back to the directory listing whenever git's list was empty, so git
failing in a checkout and a checkout that tracks nothing were treated alike.
A `.git` entry at the root now decides: in a checkout git's list is used as
it is and a failing `git ls-files` fails the test with git's message; outside
one (or with no git binary) the directory is listed. `d574` also asserts the
list holds `README.md`, so an empty list cannot pass silently. Test:
`d678_document_list_follows_git_and_falls_back_to_the_directory` (empty
checkout and broken `.git` cases added).

## D-785. The X18 scenario's second run really auto-detects (2026-12-23)

Review (2026-12-23), P15: the second X18 run of `scripts/review_repro.py`
sat under an "auto-detect" comment but passed `--mode raw --no-fs`, so it
repeated the first run; neither run could find the 16x16 PNG, which is below
the default `--min-size`. The second run (`auto_x18_args`) now passes no
`--mode`, `--no-fs` or `--input-format`, adds `--min-size 1`, and fails unless
the report reads the image as raw and lists the PNG. Test:
`ReviewReproScenarioTest.test_d785_x18_second_run_leaves_detection_to_lazare`.

## D-786. An E01 volume section is read from its declared payload (2026-12-23)

Review (2026-12-23), N20: `Geometry::absorb` read `max(min(size, 1052), 24)`
bytes, treating the descriptor-inclusive section size as the payload length:
a section with fewer than 24 payload bytes was read into the next section,
the 32-bit sector-count branch could never run, so the 94-byte SMART layout
took bytes 20..24 as the high half of its sector count, and the set-identifier
test (`size >= 1052`) disagreed with the checksum test (`size >= 76 + 1052`).
The payload is now `size - 76`; one predicate (payload of at least 1052 bytes)
selects the EnCase layout for the Adler-32, the 64-bit sector count and the
set identifier, every other payload is read as the SMART layout with its
32-bit count, and a payload under 20 bytes is refused. Test fixtures that
wrote the payload length as the section size now write `76 + payload` as
libewf and Lazare's own writer do. Tests:
`regress_e01_safety::d786_a_smart_volume_reads_its_32_bit_sector_count`,
`regress_e01_safety::d786_a_volume_section_shorter_than_its_geometry_is_refused`.

## D-787. `--map` under a file or a missing directory fails before the copy (2026-12-23)

Review (2026-12-23), N21: `check_map_path` probed the map's directory only
when it was a directory, so `--map blocker/map.json` (or a missing directory)
passed the check, the whole image was copied, and only writing the map
failed. A parent that is not a directory, or cannot be read, is now refused
up front, and the probe always runs. Test:
`imaging::d787_a_map_under_a_file_or_a_missing_directory_fails_before_the_copy`.

## D-788. A stored E01 hash stays unusable once two values conflict (2026-12-23)

Review (2026-12-23), N23: `StoredHashes::merge` cleared the slot on a
conflict, so a third `hash`/`digest` section with one of the two values took
the empty-slot arm and was kept; `lazare image` then said the stored MD5
matched while also warning that two different values were stored. Each slot
now has a conflict flag that later values cannot clear, and `absorb` carries
a segment's conflict into the set. Test:
`image::e01::tests::d788_a_hash_repeated_after_a_conflict_is_not_kept`.

## D-789. Three documented defaults match the code (2026-12-23)

Review (2026-12-23), N24, N27, N30: `ContainerLimits::max_bytes` said
"0 = unlimited", but 0 selects each reader's fixed ceiling (E01 chunk cap,
VHD/VMDK fallback); the field doc says so. `docs/REPORTS.md` said
`VOLUME_UNSUPPORTED` means the region was scanned raw, but it is emitted only
when `--no-gaps` kept the partition out; it now has its own row, and
`FS_DETECTION_FAILED` keeps the raw-fallback meaning. `docs/examples/lazare.toml`
showed 256M as the default of `max-work-per-candidate`; the default is
8 x `--max-size` with a 256 MiB floor (512M at the default 64M), which the
line now shows. Test: `cli::config::tests::d789_the_example_shows_the_default_work_limit`.
VMDK's 4096-extent cap (`src/image/vmdk.rs:20`) was re-checked: it is
documented in `docs/LIMITATIONS.md` and unchanged.

## D-790. Re-pin the 10,000-mutation differential after D-275 (2026-12-23)

The nightly `ignored tests` run on 5923014 failed
`corpus_and_10000_mutations_match_the_pre_h47_oracle`: its pinned hash dated
from before D-275. The analysis text of 375ca86 (which matches the old hash)
and of this branch differ in three of the 10,000 mutated cases, all PNG
chunk lengths and all by D-275: 497525221 and 1318109782 are within 2^31-1,
so the files are now cut chunks (truncated, repair appends IEND) instead of
refused, and 2965225718 is refused as longer than 2^31-1. The corpus part
and every other mutated case are byte-for-byte the same, so the hash is
re-pinned to the current text. No source change.


## D-791. The banner, README images and user guides match 0.1.0 (2026-12-23)

The window banner's filesystem row still read `FAT/exFAT · NTFS`, from
before ext2/3/4 (D-370) and XFS (D-384) were read, and the README banner's
filesystem chips left them out too. The row now reads
`FAT/exFAT · NTFS · ext · XFS`: `ext` names the ext2/3/4 family because the
row has 28 columns beside the 22-column version string that
`a_long_version_cannot_push_the_text_rows_out_of_their_columns` allows, and
the frame and text width (58 and 50 columns) stay as designed. The README
banner gains `ext2/3/4` and `XFS` chips, and `scripts/readme_assets.py`
records the scan at 100 columns (was 96), because the `SQLite` finding line
is wider than the others (D-536) and its file name was shortened at 96.
`lazare --help` no longer says "raw disk images" (E01, VHD, VMDK and devices
are read) and names `--signatures`; the `--types` help says
`[default: every type]`, because `all` is not a value it accepts. The user
guides were checked against the 0.1.0 binary: `lazare verify`, custom
signatures, imaging resume, the E01 hash check, completions and man pages,
the ext backup superblock, exit code 5 and the `--no-fs` rules of each
recovery method are now described where users look for them. Tests:
`ui::banner::tests::the_text_rows_end_in_the_same_column_and_carry_the_version`
and `ui_output` window-banner tests updated to the new row.

## D-792. Finding a ZIP data descriptor costs the bytes searched (2026-12-24)

`find_descriptor` charged the whole rest of the carve buffer to
`--max-work-per-candidate` for every entry whose sizes follow its data
(general-purpose bit 3), although the search normally ends a few KB further
on. An intact archive of a few hundred such entries therefore passed the
512 MiB default and was not written: on a 26 GB case image two whole archives
(1,136 and 1,050 entries, 3.9 and 2.0 MB) were lost to 1,489 `WORK_LIMIT`
candidates. The search now charges the span up to each signature it looks
at, and the rest of the buffer only when it finds no descriptor, so a buffer
of false signatures still meets the limit.

Measured on that image: both archives are written with default options, and
the 80 MiB around them scan in 2.9 s without a `WORK_LIMIT` (2.6 s before,
with it). The entries inside an intact archive are still each walked to its
end before they are rejected, as they always were for archives that store
their sizes: a 17 MB archive of 8,000 entries takes 22 s when streamed (5 s
before, not written) and 30 s with stored sizes (unchanged). Skipping the
known entries of an archive already carved is left to the work on partial
archives. Tests:
`work_budgets::d792_a_zip_of_many_streamed_entries_fits_the_default_work_limit`,
`work_budgets::d792_a_missing_zip_descriptor_is_still_charged`.

## D-793. An E01 table that holds its chunks stores no entry checksum (2026-12-24)

`check_entries_adler` read the four bytes after a `table` section's entries
as their Adler-32. The original EWF layout and the SMART one (`ewfacquire -f
ewf`, `-f smart`) have no such checksum: their chunks lie inside the table
section and the first one starts right after the entries. Its bytes were
taken for a checksum, and the image was refused although `ewfverify` accepts
it. The entries are now checked unless the lowest chunk offset they name is
exactly that position. The lowest offset separates the layouts in all 13
that `ewfacquire` writes; in the others every chunk lies before the table,
so one damaged entry cannot switch the check off, and a permuted table is
still refused (D-182). A skipped check is not counted as an empty checksum
(D-239). In the two layouts a permutation of the entries cannot be seen at
open; the stored MD5 finds it. Measured with `lazare image --hash-only`: 13
one-segment images and six sets of 3 to 11 segments read back with the
SHA-256 of their source (13 of 19 before). Fixtures:
`tests/fixtures/make_d793.sh`. Tests:
`imaging_e01::d793_ewfacquire_ewf_and_smart_layouts_are_read`,
`e01_segments::d793_tables_that_hold_their_chunks_open`.

## D-794. A disk image that cannot be read is refused, not read raw (2026-12-24)

`detect` took every file it did not recognise for raw data, also when its
first bytes name another disk-image format. A VHDX, QCOW2 or VDI image was
then scanned as raw: exit 0, a few fragments at offsets that are not the
disk's, and at most a `NO_FILESYSTEM_FOUND`. The same happened to a VHD whose
footer checksum is wrong. Such an input is now an error (exit 1) that names
the format, says how to convert it, and names `--input-format raw`, which
still reads the bytes for whoever wants them. The signatures are
`vhdxfile` and `QFI\xfb` at byte 0 and `7f 10 da be` at byte 64.

For a VHD the cookie `conectix` alone is not enough: H-24 and repro X18 have
a raw disk whose last sector starts with it, and that stays raw. The sector
must also carry format version 1.0 and disk type 2 to 4, in the last sector
or, for a dynamic image that lost its end, in the copy at byte 0. The test
builder `vhd_footer` now writes the version real footers have.

Standard input is read as raw data by design, so under `auto` a container
there, supported from a file or not, is refused as well; `--input-format
stdin` reads its bytes. `info` and `image` share the code and refuse the
same inputs. Checked with VHDX (fixed and dynamic), QCOW2 and VHD files made
by other tools, one of them a 4.4 GB case image; VDI only with a hand-made
header. Tests: `evidence_formats::d794_*`.

## D-795. Only a file that the larger one stores is dropped as nested (2026-12-24)

`suppressed_flags` dropped every candidate that lies inside a larger complete
one, as an embedded image. But a fragmented PDF is complete as soon as some
`%%EOF` follows its head, and the files between its pieces went with it. On a
26 GB case image, scanned raw, 14 PDFs dropped 1,234 files; 1,167 of them
were not stored in those PDFs, and 34 files known from the volume were lost
that other carvers write.

The child's position now has to show that the parent stores it: right after
`stream` and an end of line in a PDF, before the first SOS marker of a JPEG
(a thumbnail or preview lies in a marker segment), in a PNG whose chunk CRCs
all match, not at the start of a page in an SQLite database (a page starts
with a header or a page number, never with a stored value). ZIP, Office, RAR
and MP4 parents are complete only when their entries, blocks or boxes follow
one another without gaps, so there every child counts as stored; a file that
overwrote the middle of such a parent is still dropped. Nothing is decoded:
the rule reads 11 bytes before a child of a PDF and walks the marker segments
of a JPEG once. When those bytes cannot be read the child is kept. A dropped
file now stays a possible parent, or the thumbnail of a photo in a PDF would
come out on its own. The note `NESTED_KEPT` counts what was kept by the type
of the innermost larger file.

Measured with the same options before and after:

- the case image: 1,167 more files, all from PDF parents, of which 1,138
  open in independent decoders; all 34 lost files are back; the 82,865 files
  written before are written unchanged;
- 36 smaller images, 28 of them with known files: 4 more exact files and 6
  unrelated ones, 26 more files on the images without known files, none
  lost; on four of them compared, the same files, order and warnings with 1,
  2 and 4 threads.

Letting only a parent that passes `--validate decode` drop files gave the
same exact files but 34 unrelated ones, and has to decode. The database rule
has no real case behind it: the eight nested pictures seen in databases are
stored values and stay dropped. An inline image of a PDF is not in a stream
of its own and is now written. Tests: `nested_files::*`; the older
`scan_integration::nested_images_are_suppressed_before_writing` is unchanged.

## D-796. `nested_in` is filled (2026-12-24)

The schema has described `nested_in` as the sequence of the containing output
since schema 2, but every record said `null`. Now that files inside a larger
one are written by default (D-795), the field says which one. It is computed
from the written records, by one sweep over their source ranges, and names
the innermost complete file: a sequence number exists only for a file that
was written, so a parent dropped by a filter leaves `null`. A truncated file
is no parent, because where it ends is not known. Joined, custom-signature
and metadata records keep `null`. Test:
`nested_files::nested_in_names_the_innermost_complete_file`.

## D-797. A stop warning counts the files that were not written (2026-12-24)

All outputs are written after the last candidate is carved, filtered and
joined, because the filters and the order of the files need the whole list.
So a Ctrl-C or `--time-budget` that comes during the scan leaves no carved
file, and the user guide promised the opposite ("keeps the files already
written"). On a large image that can be hours of work. This entry only makes
it visible: the guide says when files are written, and the write stage puts
the number of carved files it left out into the `INTERRUPTED` or `TIME_LIMIT`
warning. The number counts what was carved, filtered and ready to write;
candidates that were not carved yet are not in it. Writing files while the
scan runs is a separate change. Test:
`a_stop_before_writing_says_how_many_carved_files_were_not_written`.

## D-798. A part that was not checked keeps a PDF from `verified` (2026-12-24)

`verified` promises that every mandatory check for the format was implemented
and passed. The PDF validator reads the cross-reference graph, the trailer
and the catalog, but not the hint tables of a linearized file. On the
benchmark and case images, 353 PDFs were `verified`; `qpdf --check` warned
about 27 of them: 26 linearized files whose hint tables do not fit, and one
file with white space where `startxref` points. Six of the 27 are byte-exact
copies of a known original, so the label is wrong, not the recovery.

The validator now records an open check (`ok: null`) for each of the two:
`linearization` when the first dictionary in the first 1,024 bytes has
`/Linearized` and an `/L` equal to the file's length, and `startxref_target`
when white space precedes a section. With another `/L`, as after an
incremental update, a reader has to treat the file as an ordinary one, so the
check is not opened. `Validity::from_checks` makes a file with an open check
`structural` at most, and `validity_reason` is `not_checked:NAME`. The rule
holds for any format; the JPEG seam search is exempt, as a heuristic that
does not apply to small images. `validation` stays `decoded`, and a join of
PDF fragments is still accepted when every check that ran passed: the open
part says nothing against the join, only the label is lower.

The alternative, to keep the label and call hint tables out of its scope,
was dropped: a reader that trusts the tables can show a wrong page.
Checking the tables, which would give the label back to the linearized files
that are sound, is left for later. Measured on the same 36 images: the same
files are written; 274 PDFs stay `verified` and all of them pass
`qpdf --check`; 79 become `structural`, 78 for their hint tables (26 of them
fail `qpdf`) and one for its `startxref`. Tests:
`pdf_structure_validation::d798_*`,
`fragment_recovery::d798_split_linearized_pdf_is_joined_and_structural`.

## D-799. The default size floor holds for truncated files only (2026-12-24)

`--min-size` defaulted to 256 bytes for every file, a value kept since D-12. It
is a good floor for a file without an end, where a short prefix is hardly ever
of use. A complete file is another matter: its end was found and its structure
checked, and small icons are common. On the benchmark images this floor was the
whole gap in PNG recall to Foremost.

Without the option, a complete file is now written whatever its size, and a
truncated or repaired one still has to reach 256 bytes. `--min-size N` sets
one floor for both, as before, so `--min-size 256` gives the old result.
`options.min_size` keeps its meaning for truncated files and
`options.min_complete_size` is new in the report. Carving, custom signatures
and the metadata pass follow the same rule. The metadata pass now looks at
deleted entries from 32 bytes up; one under `--min-size` that is not a
supported type is left out for its size and no longer counts as a parse
failure, which would have turned every small text file into an error.

Dropping the floor for truncated files as well was not chosen: such a fragment
holds a header and little else. Measured against known files, PNG recall goes
from 20.8 points below Foremost to equal, no other type changes, and precision
does not fall (84.1 % to 84.3 %). All 65 new files on the T1 images are exact
copies. On a 26 GB case image it adds 18,378 files of 3.4 MB together and
loses none; 97.5 % of them pass an independent decoder, and the 461 damaged
PNGs among them are all labelled `suspect`.
Tests: `cli_contract::d799_*`, `metadata::d799_*`,
`custom_signatures::d799_*`.

## D-800. A repaired ZIP covers only the entries it holds (2026-12-24)

`--repair` rebuilds a cut ZIP from its leading entries and stops before the
first one whose data does not verify. The repaired file still counted as
covering everything up to the cut, so the nested-file rule dropped the intact
entries behind the damaged one: a ZIP with nine entries, the last cut and the
fourth damaged, came out as entries 0 to 2, and entries 4 to 7 were lost
without a word. The same scan without `--repair` keeps their bytes.

The record of such a repair now says how many of the carved bytes the output
holds, read from the rebuilt directory's offset, and the nested-file rule uses
that as the file's end. The damaged entry is written as it is in the image,
and the intact ones behind it are repaired into an archive of their own.
`carved_size` and `sha256_original` still describe all bytes read. PNG and
JPEG repairs are unchanged. Test:
`cut_zips::a_repaired_zip_does_not_hide_the_entries_behind_a_damaged_one`.

## D-801. The entries of a ZIP archive are followed once (2026-12-24)

Every local header inside a ZIP is a candidate, and each one was carved for
itself: the carver walked from there to the end of the archive. In an intact
archive that walk ended at a directory whose offset does not fit, so the
candidate was rejected, after up to `--max-size` bytes of reading. Where the
end is missing, or further away than `--max-size`, each walk gave a truncated
file. On the benchmark's `workstation.vmdk` this wrote 777 truncated files,
323 of them copies of one 15 MiB piece, 3.84 GiB together; they used up
`--max-output`, and 38 of the 44 complete files on the disk were not written.

Before anything is carved, a parallel pass now steps from every ZIP candidate
to the next entry and resolves where each run of entries leads
(`src/scan/zip_runs.rs`). It applies the analyzer's own rules for headers and
data descriptors (shared code in `src/signatures/zip.rs`) and reads each byte
at most once: the header of an entry, and the data only where the sizes stand
behind it. Then, for a candidate at offset `o`:

- No complete entry at `o`: rejected without a walk.
- The run leads to an end record within `--max-size` of `o`: rejected without
  a walk, unless the record says that the archive starts at `o`.
- The run is cut, or its end record is further away: carved, unless a file
  carved from an earlier entry of the same run holds `o` already. Those are
  counted in `stats.suppressed_zip_parts`.
- Not known (work limit, read error, ZIP64 without a start, no memory for the
  list): carved, as before.

What a file holds is taken from its outcome: a repaired one ends at its last
entry (D-800). With `--repair`, a file that could not be repaired hides no
later entry that can be, only copies of the damaged rest. A cut archive over
`--max-truncated-size` is reported once for all entries further from its end
than that limit. Under `--on-read-error skip`, a file that will be left out
for an unreadable region hides the entries in front of that region only. The
types that share one header are each carved, whatever the others gave, so the
result does not depend on the batches and the thread count.

An archive that is complete but longer than `--max-size` is not cut, and the
report said it was. The pass knows its length, so the `TRUNCATED_TOO_LARGE`
warning, or the note of the first piece, now gives it and names the limit.

Alternatives not chosen: recording the entries that a carve's own walk passes
costs nothing extra, but such a walk ends at `--max-size`, and a complete
archive that starts right behind a stale entry could be dropped as a part of
it. Comparing the finished files afterwards still writes nothing twice, but
pays for every walk.

Measured: a cut archive of 1,645 entries (5 MB) gave 1,645 files of 4.1 GB in
13.9 s and gives one in 0.1 s; an intact one of 2,000 entries (200 MB) took
more than 25 s and takes 0.3 s. On `workstation.vmdk` the default scan writes
636 files of 209 MB, all 44 complete ones among them. Every file it no longer
writes lies inside one that it writes. The other benchmark images give the
same files as before. Tests: `cut_zips`, and the unit tests
`zip_runs::tests::d801_*`, which compare the pass with the analyzer on 600
intact, cut, damaged and headless archives. A streamed entry whose descriptor
never comes is now rejected without a walk, so the D-792 test that such a
search is charged puts a complete entry in front of it.

## D-802. Complete files are written before truncated ones (2026-12-24)

Files were written in image order until `--max-output` was reached. One long
truncated file in front could take the room of every complete file behind it,
as on the benchmark's `workstation.vmdk` (D-801 removed the cause there, not
the rule). The writer now takes the complete files first (repaired and joined
ones among them), then the truncated ones, each in image order, and still ends
at the first file that does not fit. A stop during writing follows the same
order. The warning says how many of the files left out are complete.

A file keeps the number of its place among all kept files, so its name does
not depend on the limit, and the report lists files by that number. The gaps
this leaves were already possible (`SOURCE_CHANGED`), but the free-stream and
metadata passes continued at the file count plus one, which gave a number
twice after a gap. They now continue after the highest number.

Alternatives not chosen: going on to smaller files after the first that does
not fit would use the room better, but the files left out would no longer be
the last ones. Numbering in writing order would have no gaps, but the same
file would change its name with the limit.

Tests: `work_budgets::d802_*`, `metadata::d802_*`.

## D-803. The E01 chunk tables are kept as the file stores them (2026-12-24)

Opening an E01 turned each table entry into a 40-byte record and copied the
records of all segments into one list. A 512 GB disk (15.6 million chunks)
held 596 MiB for it and peaked at 912 MiB before anything was read; a default
scan of it peaked at 1.6 GiB. The list was charged at 48 bytes per chunk
against `--max-memory`, so images over about 683 GiB were refused by default.

The reader now keeps each table's entries in the buffer they were read into,
4 bytes per chunk, and never copies them. The rest of a record is looked up
when the chunk is read: the table and its base offset by binary search, and
the end of the stored bytes (H-49) from the next entry or the next section
descriptor. A segment whose tables do not list the chunks in the order they
are stored also keeps a sorted list of the chunk starts, 8 bytes per chunk,
which is what every segment needed while it was opened before.

The budget is charged for exactly what is held: the entries, the table and
section lists, the sorted starts. The error names what the whole image needs,
from its declared size, not what was read until then. Without a byte budget
the cap of 2^26 chunks stays (D-118).

The plan was a 16-byte record with the length worked out in advance. The
stored form is a quarter of that, needs no pass over all chunks, and a lookup
costs about 30 steps, far less than reading and checking a 32 KiB chunk.

Measured on the 512 GB image: opening it peaks at 85 MiB instead of 912 MiB
and takes 0.55 s instead of 2.6 s, and a default scan peaks at 273 MiB
instead of 1.6 GiB. A 1 TB disk needs 116 MiB, and the default limit allows
about 8 TB. Tests: `e01_hostile::d803_*` (the table of a 1 TB
disk), `e01_exact_reads::d803_*`, and the unit tests `e01::tests::d803_*`,
which compare every looked-up chunk with the definition of its extent on 600
seeded segment sets, ordered and not, with equal starts.

## D-804. A batch of small files is flushed once per 1,024 files (2026-12-25)

`--sync batch` flushed and renamed its output every 64 files. D-99 chose that
number when every file had an `fsync` of its own, where larger batches were
slower. Since D-111 one `syncfs` flushes a batch on Linux, and it costs nearly
the same for 64 small files as for a thousand, but the number had stayed. An
image with many small files spent most of its time there.

Median of five runs on 512 MiB with 24,225 files (ext4, warm cache, 4 threads,
glibc build), by the most files in a batch:

| 64 | 256 | 1,024 | 4,096 | `--sync none` |
|---|---|---|---|---|
| 13.36 s | 9.64 s | 8.41 s | 8.13 s | 8.22 s |

On Linux a batch now goes out at 1,024 files, or at 64 files once they hold
64 MiB, so a run with large files flushes no later than after that much data
and no more often than before. Other systems flush every file through its own
handle and stay at 64 files. The order is unchanged: data, rename, directory.
A cooperative stop still publishes what is staged; a crash or power loss can
now cost up to 1,024 small files that were staged instead of 64.

A staged file was kept open until its batch was flushed, which `syncfs` does
not need. It is now closed at once: 1,024 open files are the default limit of
a process on many systems, and with a limit of 40 even the old batch failed.

The check that no report replaces a carved file (D-650) resolved the path of
every carved file, 0.5 s here. It now resolves only those with the report's
own file name; a carved file is never a link, so no other can be the target.

Measured with all of it, seven alternating rounds: 13.58 s before, 7.81 s now,
7.79 s with `--sync none`. The benchmark of D-99 and D-113 (`DeletedImage`,
292 files today) goes from 0.393 s to 0.339 s with one thread and from 0.272 s
to 0.205 s with four, with the same output digest. Tests:
`write_durability::d804_*`, and the unit tests `d804_*`.

## D-805. Complete files are written while the carve goes on (2026-12-25)

A scan searched, carved, filtered, joined and only then wrote. A stop before
the last step left an empty directory: a raw scan of a 26 GB image that was
interrupted 25 s into its carve lost 22,278 files it had carved, and an error
in a late pass lost everything too.

After each batch the filter now decides the files that start before the next
candidate. That is final: the candidates come in the order of their offsets,
and each rule (nested suppression, duplicate hashes, `--verified-only`) looks
only at files that start earlier or at the same offset. The complete and
repaired files among them are numbered and written at once
(`src/scan/publish.rs`). These wait until the carve is done:

- Truncated files, which must not take the room of complete ones (D-802).
- Files that `--recover fragments`, `images` or `index` may replace by a
  joined file, by the test that the fragment stage itself uses for its heads.
- Custom signatures, which have a pass of their own.

A written file is never replaced or removed. A joined file takes the number of
the carve it replaces; one that replaces none is numbered after the last,
where it used to be sorted in. If a join should ever turn up for a file that
did not wait, both are kept.

The write itself is as before: the bytes are read from the source again,
hashed and compared with the carve (`SOURCE_CHANGED`). The plan was to write
from the carve buffer, but that would give up the check, and the second read
comes from the page cache. Writing takes place between two batches, not in a
thread of its own: D-804 had already met the time limit that would have
asked for one. The carve goes on when `--max-output` is reached or a write
fails, so that the counts in the report stay those of a full run.

An error that ends the scan after files were written still exits 1, but the
files are not left without a record: the report and the manifest list them,
with the warning `SCAN_FAILED`, and `READ_ABORTED` where that applied before.
That includes an error in `--recover free-stream` or `metadata`, which run
after the scan and whose errors used to discard its report. A file that one of
these passes cannot write is a warning now (`OUTPUT_WRITE_FAILED`, exit 3), as
in the scan's own write stage.

Not covered: a stop during the header search, which comes first and took 131 s
of 251 s on that image. `--save-session` keeps that part. Searching and
carving at the same time would need another order of candidates.

Measured on the 26 GB image: interrupted 25 s into the carve, 18,950 files are
in place instead of none, each with the name and hash of the full run, and
`lazare verify` accepts them; `--time-budget 200s` keeps 47,093. A full run
writes the same 101,901 files. Its carve and write take 118 to 123 s instead
of 140 to 142 s, because the second read of a file no longer goes to the disk,
and it peaks at 948 MiB instead of 963. The 24,225 small files of D-804 take
8.0 s instead of 7.8 s: the carve threads now pause while a batch is written.
On the 36 benchmark images with seven sets of options, the reports, files and
exit codes are those of the previous version, and with one thread they are
those of four. One image is an exception, as before: its fragment recovery
runs into the time limit. Tests: `publish_tests::d805_*` (one compares
deciding in batches with deciding at once on 400 random sets), `d805_*` in
`write_durability`, `regress_e01_safety`, `free_stream` and `metadata`, and
for the files that wait in `fragment_recovery` and `fragment_kinds`, with
`image_reassembly`.

## D-806. A pass from the config file that cannot run is left out (2026-12-25)

D-255 refuses `--recover metadata` without a volume, and `free-stream` without
exactly one, before the scan. That is right for a method that was typed: the
user finds the mistake at once. A config file, however, serves every image of a
case. With `recover = ["metadata", "fragments"]` in it, 20 of the 37 benchmark
images ended with exit 1 and no files, only because they hold no file system.

When the list comes from the file, the pass is now left out, the scan runs, and
the report says so with `METADATA_SKIPPED` or `FREE_STREAM_SKIPPED`. Both are
in the exit-3 set, like `FRAGMENT_RECOVERY_SKIPPED`: something that was asked
for did not run. A typed list replaces the file's, so it is refused as before.
Refusals of the command line itself (`metadata` with `--no-fs` or `--mode
allocated`) do not depend on the image and stay errors.

Tests: `free_stream::d806_*`, `d188_exit_three_set`.

## D-807. `verify` accepts the report of a scan that found nothing (2026-12-25)

D-520 made `lazare verify` fail when its lists name no file, because nothing
was compared. That also failed every scan that recovered nothing, although its
report states exactly that: a script that verifies each scan stopped there.

A report whose `tool` is Lazare's and whose `files[]` is empty is now accepted:
exit 0, with the line "the report lists no file, nothing to check". The report
is one JSON document, so one that was cut short does not parse. A file in the
directory is still found with `--strict`, and one that the manifest lists is
`INCONSISTENT`, as before.

The rest of D-520 stays: an empty `SHA256SUMS` without such a report exits 1,
since a manifest that was cut short looks the same, and so does another JSON
file with an empty `files[]`.

Test: `verify_and_docs::d807_*`.

## D-808. A warning when an ext backup superblock is used (2026-12-25)

A FAT32, exFAT or NTFS volume read through its backup boot sector raises
`FS_BOOT_BACKUP_USED`. An ext volume read through the backup superblock in
group 1 (D-376) only had a `superblock` detail in `filesystem` and `info`, so
the report did not tell the examiner that the primary one is damaged.

It now raises `FS_SUPERBLOCK_BACKUP_USED`, with the group and the byte of the
backup in the message. A code of its own, because a superblock is no boot
sector and ext has both. Like the other code it does not change the exit
status: the volume was read.

Test: `ext4::d808_*`.

## D-809. Deleted entries without content are counted, not warned about (2026-12-25)

`METADATA_PARSE_FAILED` said "N deleted metadata candidate(s) could not be
parsed" and set exit code 3. It counted every deleted entry whose content is
not a supported file, for whatever reason. On the 26 GB NTFS image that was 297
of 364 entries, and nothing in the report told whether something had gone
wrong. Counted by reason: 248 have clusters that other files use now, 49 use a
feature that Lazare does not support, none was unreadable, none was damaged
without such a cause. So nothing had gone wrong. A file system keeps an entry
long after its space was used again, and every used disk ended with exit 3.

The `METADATA` note now gives these four counts, and they do not change the
exit code. Unsupported features have their own warning already
(`METADATA_UNSUPPORTED`), and a sector that cannot be read raises
`UNREADABLE_REGION`, which is in the exit-3 set. An entry with more than one
cause is counted once, under the first of: unsupported, unreadable, clusters
in use, damaged.

`METADATA_PARSE_FAILED` stays in the exit-3 set for what it says: the entries
of a volume could not be read, or an analysis panicked and was contained. The
message now names the volume (or the entry) and the reason; for a volume it
used to be one more in the count.

Tests: `metadata::d809_*`.

## D-810. Fragment recovery reads what a head can reach (2026-12-25)

With `--recover metadata,fragments` the 26 GB image always ended at
`--fragment-time-limit` (5 s), so two machines could give two results. A limit
of ten minutes did not help: more than 87 GB were read and the stage was not
done.

There were 48 heads, in 44 free extents of 8 KiB (median). Three things cost
the time:

- The gap flags (H-39: is a cluster filler, does a file start there) were
  computed per extent, but from the start of the volume to the end of the
  extent: up to 6.5 million reads for one head that can reach two clusters.
- Footers were searched in all free space up to `2 * --max-size` behind a head,
  although a tail has to lie in the head's own extent and the joined file may
  not exceed `--max-size`.
- Every tail position was visited once per footer behind it.

Now one window of flags moves along with the heads, which come in image order.
It holds one byte per cluster, from the head to the last footer it can use, and
no cluster is read twice. The footer search ends with the extent. A tail is
visited once: joins with the same cut and tail rank in the order of their
footers, so only the first ones behind a tail matter. The pool keeps 32 joins,
as many as a head may try, instead of 1,024.

This replaces the caches of D-143 and D-144 for whole extents and blocks. With
no memory for the flags of a head they are unknown, as before.

The set of joins and their order do not change. The former code ran next to the
new one on 60,000 random layouts (clusters, extents, footers, declared lengths,
limits): the first 32 joins, or all if fewer, were the same each time. The 36
benchmark images give the same reports and files with two sets of options that
join fragments. `d810_the_enumeration_gives_the_best_of_all_joins` keeps the
rules as a plain list to compare with.

Measured from a saved header search with the default limits, none of which was
reached: the 26 GB image 3.8 s, a 476 GB image with 153 heads 5.6 s, an 80 GB
VMDK with one head 14 s. Before, the stage alone had not ended after ten
minutes on the first and after two on the second, and the third took 99 s with
the time limit raised.

## D-811. Fragment recovery goes from head to head (2026-12-25)

The stage had two passes. The first probed every head, one work unit each. The
second tried the joins with the units that were left. Between them, one search
collected the footers for all heads: in image order, and at most
`4 * --fragment-max-candidates` (4,096) per type.

Both bounds cut off the wrong heads, the second one without a word. On the
476 GB image the list of JPEG footers was full at 1.37 GB; the JPEG heads
behind it had none and were passed over. In a raw scan of the 26 GB image,
which is one extent with 615 heads, 596 of the 1,024 units went into probes.

Now there is one pass in image order: probe, footers and joins of one head,
then the next head. The footers move along with the heads, like the gap flags
of D-810: one list per family, continued where it stopped. So the bound of
4,096 holds for what lies behind one head, and since 32 joins are tried at
most, the nearest footers are the ones that count. Families share their reads.

- A chunk that cannot be read is left out, and `FRAGMENT_FOOTER_SCAN_FAILED`
  names the first one. It used to end the search, and with it every join that
  needs a footer. No room for a list in `--max-memory` gives the same warning.
- `FRAGMENT_CANDIDATE_LIMIT` is given when a head is left that needs a probe or
  a join. Candidates that need neither no longer set it.
- A footer may begin a few bytes in front of its tail, in a gap that ends in
  the same bytes. A PNG `IEND` chunk starts with four zeros, so one that is
  split there behind a gap of zeros is still found.

Without a limit in the way the footers and joins are the same as before: the
former and the new search agreed on 28,000 random cases, and the 36 benchmark
images and the three large ones give the same files. In the raw scan the limit
is reached after the first 32 heads, each of them tried with 32 joins.

## D-812. The time limit of fragment recovery is a safety net (2026-12-25)

`--fragment-max-candidates` (1,024 units) should be what ends the stage,
because it gives the same result on every machine. The time limit of 5 s came
first wherever a head has many joins to try: 1,024 units take 30 s on the 26 GB
image scanned as one extent. `--recover images` shares the limit and needs 8 s
for 122 MB of free space in one benchmark image, so its result there changed
from run to run.

The default is 5 minutes now, ten times what the units took in the slowest case
measured, to leave room for slower disks and processors. It does not make the
time limit unreachable, since a single unit may read up to `--max-size`; a run
that must end in time has `--time-budget`. The range stays 1 ms to 10 minutes.

## D-813. An object at offset 0 is a missing object (2026-12-25)

A 4 MB PDF of the 26 GB image was `suspect` under `--validate decode`. Its
cross-reference table lists 82 deleted objects as in use at offset 0, where the
check found no object header. qpdf calls this "a common error handled correctly
by qpdf and most other applications": it reads such an object as null.

An entry in use at offset 0, in a table or a cross-reference stream, is now a
missing object. Like a free one, it also hides an older revision's object of
the same number. The check `xref_entries` stays open, so the file is
`structural` with the reason `not_checked:xref_entries`. It is not `verified`:
the checks here do not follow every reference, so they cannot say whether the
file needs one of these objects, and qpdf itself gives a warning. A catalog at
offset 0 is absent, and the file stays `suspect`.

## D-814. The JSON report is written row by row (2026-12-26)

The whole report was turned into one `serde_json::Value` tree before it was
written. The tree took more than 5 KiB per file and was outside
`--max-memory`: a raw scan of a 512 GB disk image that wrote 122,292 files
peaked at 1,287 MiB under the default limit of 1 GiB.

Only the short part of the report goes through one tree now. `files`,
`regions`, `unreadable_regions` and `filesystem.free_extents` are written row
by row, each row through a `Value` of its own. So the keys stay sorted, and
schema 1 leaves out the same keys as before. The text is the same: 248 pairs of
reports of the 36 benchmark images (four sets of options, both schemas) differ
only in times and in the identity of the build.

`without_rows` names every field of `ScanReport` and `FsInfo`, so a new field
does not compile until somebody decides whether it is one of the long lists.

The scan above peaks at 644 MiB, and one of 24,225 small files in 512 MiB at 86
instead of 222 MiB. The rows themselves, `ScanReport::files`, stay in memory
until the reports are written, outside the limit: a little over 1 KiB per file.

## D-815. The end of a PDF object is found in one walk (2026-12-26)

`--validate decode` dropped an intact PDF of 1.5 MB on a benchmark image: the
check used up `--max-work-per-candidate` (512 MiB by default), and the run
ended with `WORK_LIMIT` and exit code 3. With a higher limit the same file is
`verified`.

To find where an object ends, three searches ran one after the other: for
`stream`, for `endobj` in front of it, and for the header of a next object. An
object without a stream has no `stream` to find, so the first search went on
through the 64 KiB behind it, and the charge was three times the window. About
2,700 such objects were enough to reach the limit.

One walk now stops at the first of the three. It ends an object at the same
place: the former search is kept in a test and compared on 40,000 random rows
of tokens. An object is charged what the walk read, so an intact PDF costs
about its own length, whatever its number of objects. An object that never ends
is still charged for the whole window.

## D-816. White space in front of a PDF object is charged (2026-12-26)

Found by reading the code of D-815, and then tried: a PDF made for it could
hold `--validate decode` for a long time. White space may stand between the
offset that a cross-reference entry gives and the header of the object. It was
read without a limit and without a charge. Many entries of one object behind a
long run of it made the check read the run once per entry for a few bytes of
work each. A file of 37 MB (32 MiB of white space, 200,000 entries) was still
being checked after 60 s with `--time-budget 5s`, because the clock and Ctrl-C
are not looked at inside the check of one file. At the rate measured with
smaller files it would have taken 1.4 hours.

The charge counts from the offset now, so `--max-work-per-candidate` ends the
check. That file takes 0.5 s and is reported as `WORK_LIMIT`. In an intact file
every run of white space is read once, so it adds no more than the length of
the file.

## D-817. The kept records are held once (2026-12-26)

After D-814, a scan that fills the share of `--max-memory` for carve results
(492,576 tiny files under the default 1 GiB) still peaked at 1,495 MiB. The
filter kept each record in an allocation of its own and moved those that stay
into a new list at the end. The allocator could not give the memory of the
single records back, so for the rest of the scan each record counted twice, 560
bytes each time.

The records go into one list as they come, and the dropped ones leave it in
place. The same scan peaks at 1,217 MiB.

They were boxed so that a growing list does not copy them (D-805). glibc moves
a large block by its pages and copies nothing. mimalloc, the allocator of the
static Linux build, does copy the list when it grows: for a moment that takes
at most what the second list took for the rest of the scan. A trial build with
mimalloc peaks at 1,162 MiB on the same scan.

## D-818. A long carve buffer takes its room once in the static builds (2026-12-27)

The static binary was measured beside the glibc one on images of real disks. One
run of an 86 GB image with `--max-size 512M` peaked at 1,373 MiB under the
default `--max-memory 1G`. Of 14 more runs, three passed 1,280 MiB. The glibc
binary of the same source needs at most 855 MiB and writes the same files.

A carve buffer doubles until the end of the file is in it (D-100). A `Vec`
grows by moving into a larger block. glibc moves the pages of a large block.
mimalloc, the allocator of the static builds, allocates the new block, copies,
and then frees the old one. The budget counts the new length only, so while a
buffer goes from 512 to 600 MiB, another 512 MiB are held that nothing counts.

In the static builds, the buffer now reserves the room up to its limit once it
passes 16 MiB (`--max-size`, the end of the extent or `--max-memory`, whichever
is less) and grows inside it. Pages that nothing was written to take no memory,
so the peak is what the buffer holds, which is what the budget counts. Shorter
files, that is nearly all, take the same path as before. A reservation that is
refused leaves the old path.

The room has a price: address space. Under a limit on that (`ulimit -v`) a
later allocation can fail, which ends the process without a report. Measured
with ten archives of 25 to 300 MiB, 4 threads and `--max-size 512M`, before and
after this change:

| build | address space without a limit (MiB) | runs that finish, by limit (MiB) |
|---|---:|---|
| static, before | 2,067 | 3,000: 5 of 5; 2,750: 3 of 3; 2,500: 3 of 4; 2,250: 2 of 2 |
| static, after | 3,142 to 3,176 | 3,000: 3 of 3; 2,750: 0 of 3; 2,500: 1 of 3; 2,250: 0 of 2 |
| glibc, before | 1,301 and 1,685 | 2,000: 2 of 2; 1,500: 2 of 2 |
| glibc with a room (first version) | 2,453 | 2,000: 0 of 1; 1,500: 0 of 1 |
| glibc, after | 1,429 | 2,000: 1 of 1; 1,500: 1 of 1 |

The kernel also counts the room as used under strict overcommit
(`vm.overcommit_memory=2`); that was not measured.

So only the static builds take the room; glibc has nothing to gain from it. For
them, 0.7 GiB less memory on this image is worth more than 1.1 GiB of address
space, which is rarely limited. Where it is, the glibc build is the better
choice.

Dropping the buffer and reading its start again, the path under contention,
would also hold one block at a time. It was not used because it reads and, for
E01, decompresses the same bytes again at every step.

## D-819. The test for an empty page does not call `memcmp` (2026-12-27)

The discovery pass skips empty 4 KiB pages (D-101). It compared each page with
a page of zeros. A comparison of two slices is a call to `memcmp` of the C
library, and the one in the static builds looks at one byte at a time: a
default scan of a 512 GB disk image took 856 s of CPU time, with the glibc
binary of the same source 575 s. On two other images the glibc binary was
given such a `memcmp`: that alone brought it to 92 and 97 % of the CPU time of
the static one, from 42 and 56 %.

`util::is_filled_with` ORs blocks of 64 bytes together, which the compiler
turns into vector instructions, and calls no library. The index-guided ZIP
search tested for filler by comparing a cluster with itself shifted by one
byte, for the same supposed speed. It uses the same function now. Section 14 of
`docs/PERFORMANCE.md` has the figures of the finished binaries.

## D-820. mimalloc gives large blocks back at once (2026-12-27)

D-818 is half of the memory problem. mimalloc also keeps a freed block for a
second or longer, in case it is wanted again, up to 2 GiB each. On an image
with ten archives of 25 to 300 MiB, the peak of a trial build (MiB):

| carve buffer | mimalloc as it comes | blocks over 16 MiB given back at once |
|---|---:|---:|
| before D-818 | 1,522 | 908 |
| after D-818 | 1,450 | 919 |

With one archive of 568 MiB it is the other way round: 1,148 and 1,084 before
D-818, 678 and 662 after it. Both changes are needed. The glibc build peaks at
926 and 622 MiB.

`MI_DEFAULT_ARENA_MAX_OBJECT_SIZE` is set in `.cargo/config.toml`, so every
build of the repository for a static target has it. The other two ways were
worse: the function that sets the option at run time needs `unsafe`, and an
environment variable would be up to the user. Waiting less before a block is
given back (`MIMALLOC_PURGE_DELAY`) did not help at 10 ms (up to 1,390 MiB on
the image of D-818) and cost 18 to 25 % more time at 0. With a limit of 1 or 4
MiB instead of 16, the scan took 14 % more CPU time.

A setting that reaches the binary through an environment variable of the build
can get lost without a trace. CI and the release workflow therefore ask the
finished binary for it, and measure the memory of a scan that finds a long file
(`scripts/long_file_memory.py`): 239 MiB with both changes, 476 MiB with
neither, limit 288 MiB.

## D-821. Release binaries are compiled without a cache (2026-12-27)

The release workflow restored the Cargo cache, so a release binary could hold
dependencies that an earlier run of the workflow had compiled. Their sources are
the ones in `Cargo.lock`, and Lazare's own code is compiled in the run. But the
provenance attestation says nothing about the run that filled the cache, and two
builds of one commit differ.

The jobs of `release.yml` now compile everything themselves. The other
workflows keep the cache.

## D-823. mimalloc 3.7.3 reserves no room for a block that grows (2026-12-27)

The `mimalloc` crate moves from 0.1.52 to 3.7.3, which takes the allocator
itself from 3.3.2 to 3.7.3. The crate is now kept in the repository of mimalloc;
its files are those of the tag `v3.7.3` there.

The new version grows a block in another way: from 32 MiB on, it reserves
address space for twice the new size, so that the block can grow again where it
is. A long carve buffer already takes the room for the longest file (D-818), so
a scan reserves that room twice. Ten archives of 25 to 300 MiB, 4 threads,
`--max-size 512M`, static binaries of the release workflow. The last three
columns count the runs that finish under a limit on the address space
(`ulimit -v`):

| mimalloc | peak memory, median (range) (MiB) | address space without a limit (MiB) | 3,000 MiB | 2,750 MiB | 2,500 MiB |
|---|---:|---:|---:|---:|---:|
| 0.1.52 | 930 (853-1,057) | 3,176 | 35 of 35 | 2 of 18 | 0 of 18 |
| 3.7.3 as it comes | 921 (760-976) | 5,173 to 5,224 | 1 of 5 | 0 of 3 | 0 of 3 |
| 3.7.3 with the setting | 928 (846-980) | 3,159 to 3,176 | 34 of 35 | 9 of 18 | 8 of 18 |

`MI_DEFAULT_REMAP_THRESHOLD=0` turns it off. It stands beside the setting of
D-820 in `.cargo/config.toml`, and CI and the release workflow ask the finished
binary for both. At 3,000 MiB one run in 35 still ended early, which 0.1.52 did
not do; under the lower limits more runs finish than with 0.1.52. The scan of an
86 GB disk needs the same memory with and without the setting (medians of 865
and 866 MiB) and writes the same files.

Dropping the room of D-818 and leaving the growth to mimalloc was not tried. It
would still reserve up to twice the size of a long file, and it would tie the
code to one version of the allocator.

## D-824. Two CI checks no longer depend on the speed of the machine (2026-12-27)

Two checks failed now and then in CI although the program had no fault. Both had
been adjusted once before, which made the failures rarer and left the cause.

- `time_budget_reports_only_finished_scan_bytes` gave a scan 50 ms and wanted at
  least one finished chunk. The clock starts before the scan is set up; on a busy
  machine the setup took longer than that, and nothing was read. The budget is
  now one second. Each read of the slow source takes at least 25 instead of 2 ms,
  so the whole image still needs more than three times the budget. With 48 busy
  loops on the same processor core the old test failed in 17 of 30 runs, the new
  one in none. It still fails if finished chunks are not counted, or if a stopped
  scan claims the whole image.
- `scripts/perf_gate_o.py --self-check` scans with the same binary twice and
  failed if the median wall times differed by more than a factor of two. A scan
  ends by waiting for the disk, so the ratio shows what other programs write:
  beside a program that wrote to the same disk, a scan took 0.5 to 2.3 s instead
  of 0.07 to 0.09 s, and with `--sync none` it stayed at 0.07 to 0.09 s. D-147
  says that CI prints wall-clock ratios and does not fail on them; this check did
  not follow. With `LAZARE_TIMING_ADVISORY=1`, which CI sets, it now prints the
  ratio and passes. Without the setting it fails as before. The output and the
  number of bytes read must be equal in both cases.

## D-825. A deleted entry annotates a file only when the bytes are the same (2026-12-28)

`--recover metadata` gave the name and the times of a deleted entry to the
carved file that starts at the same byte and has the same size, and dropped the
file it had read itself. For a file in one piece both hold the same bytes. For a
split SQLite database they do not: the header gives the size, so the carve has
the right length and, behind the first piece, the content of another file. The
validator does not see it, because it never reads the leaves of the free list.
On five volumes of 512 MB with 112 deleted files each, that kept 15 wrong
databases and dropped the right ones (3 on NTFS, 6 on ext4, 6 on XFS).

The bytes are now compared, by SHA-256. The same bytes: the entry annotates the
row, as before. Other bytes: both files are kept, and each row names the other
in `metadata_notes` (`differs_from_seq_N`). A file that starts with all of the
carved bytes and goes on still extends it (`extends_seq_N`, D-151). The
`METADATA` note counts the added files that differ from another row.

## D-826. Space behind the end of a file system is a gap (2026-12-28)

A file system may be smaller than its partition: it was made smaller, or the
partition was made larger without it. The bytes behind its end belonged to the
partition, so they were no gap, and to no cluster, so they were not free space.
They were neither scanned nor reported, and the run ended with exit code 0. A
JPEG put 64 KiB behind the end of an exFAT volume was not found.

A gap is now every part of the image outside all *volumes*. Such space is
scanned raw by default, has a `gap` row in `regions[]`, and is named in
`GAP_NOT_SCANNED` under `--no-gaps`. Space inside a volume that belongs to no
cluster, such as the reserved sectors of FAT32, is still listed as allocated.

## D-827. Other places for the clusters of a deleted FAT or exFAT file (2026-12-28)

A deleted FAT file keeps its first cluster and its size; its chain is cleared.
Lazare took the clusters behind the first one, which is right for a file in one
piece only. exFAT was treated in the same way, although deleting a file there
clears bits in the allocation bitmap and leaves the chain in the table. Of the
112 deleted files on each test volume, 42 were in pieces; none of the 42 came
back on either file system.

- **exFAT.** A chain that is still whole is followed: every link names a cluster
  of the volume, and the last one ends the chain after exactly as many clusters
  as the size needs. The row then has the note `exfat_fat_chain_intact`.
  Otherwise the file counts as one run, as before. Directories are read in the
  same way. All 42 files come back.
- **FAT, and exFAT without a chain.** A driver hands out the next free cluster,
  so a split file went around clusters that were taken at the time. Two kinds
  can still be told: clusters in use now, and clusters that another deleted
  entry names. Leaving out the first kind, and then both, gives two more
  layouts. The analyzer of the file type decides: a layout with gaps is used
  only when the bytes check out as one whole file. Its row has the note
  `layout_skips_allocated_clusters` or
  `layout_skips_clusters_of_deleted_files` and a `cluster_layout` check that
  says so. Of the 42 files on FAT32, 32 come back. The other ten lie
  around pieces of a longer deleted file, whose own places nothing names.

A layout is a guess that the content confirmed, so such a row is never
`verified`. At most 262,144 named runs are remembered for each volume.

## D-828. `--recover orphans` reads old records in free space (2026-12-28)

A quick format writes a new, empty file system and touches little else. The
deleted entries of the new volume are none, so `--recover metadata` found
nothing on a volume that had just been formatted, and split files and all names
were lost. What the old file system knew is still there, in free space now:
`$MFT` records, directory clusters of FAT and exFAT, XFS inodes.

The new method reads the free space of the volume once and remembers where such
a record begins; then it reads each record as if it belonged to the volume of
today. That is right only if the old volume began at the same byte. FAT, exFAT
and XFS records are therefore looked for on a volume of the same type, with its
layout. An `$MFT` record holds the allocated and the real size of the data, which
give the cluster size, so these are looked for on a volume of any type.

`mkntfs` begins the `$MFT` 16 KiB into the volume. When such a volume becomes
exFAT, that place lies in front of the first cluster, in space that aligns the
tables and that `mkfs.exfat` does not write. It is no free space, but nothing
else reads it either. The search for `$MFT` records therefore covers what lies in
front of the first cluster of FAT and exFAT as well.

Because the records describe another time, the rules are stricter than for
`metadata`. Every cluster has to be free now, and the bytes have to be one whole
file that ends where the record says: by the analyzer of its type or, for a file
that the analyzer does not judge, such as a progressive JPEG or an encrypted
archive, by its end alone. The `METADATA` note counts the records, the files
taken from them, and those left out. The rows have the note `orphan_record` and a
check of the same name whose result is open, and are never `verified` through the
record. A row that an entry of the volume itself describes keeps that
description. What the search remembers is bounded like the other lists;
`METADATA_ORPHAN_LIMIT` (exit 3) says when it had to stop.

On the five test volumes after a quick format, of 140 files each (112 deleted
before, 28 not):

| | without | `orphans` | with their names |
|---|---:|---:|---:|
| NTFS | 99 | 140 | 28 |
| exFAT | 98 | 140 | 140 |
| FAT32 | 98 | 119 | 106 |
| XFS | 98 | 124 | 96 |
| ext4 | 98 | 98 | 0 |

An NTFS volume with the same kind of files that was then formatted as exFAT gave
back 98 of 140 files without and 140 with `orphans`; 1,151 of its 1,155 old
records lay in front of the first exFAT cluster.

The names missing on NTFS were removed by the Linux driver `ntfs3`, which takes
the name out of the record of a file it deletes. On XFS, `mkfs.xfs` wrote its
own inodes over 46 of the old ones. XFS also gives a group of 64 inodes back
while the volume is in use, once all 64 are free. On a volume where that had
happened to 12 deleted files, `metadata` found none of them and `orphans` all.

Left out: NTFS files whose runs fill several records, XFS version 4 inodes (they
carry no number that says where they belong), and ext2/3/4. There `mke2fs`
clears the journal, where the kernel leaves the block map of a deleted file. It
may leave the old inode tables for the kernel to clear after the first mount;
they are not searched. The readers have a fuzz target, `orphan_records`.

## D-829. An `$MFT` record is protected in steps of 512 bytes (2026-12-28)

NTFS replaces the last two bytes of every 512 bytes of a record by a check
number and keeps the two bytes elsewhere in the record. Lazare put them back at
the end of each *sector*. On a disk with sectors of 4096 bytes a record is 4096
bytes long as well, and seven of the eight places kept the check number; a run
list or a name across one of them came out wrong. The step is 512 bytes whatever
the sector size is, in Windows, in ntfs-3g and now here.

## D-830. The checksum of a FAT long name is rotated to the right (2026-12-28)

The entries of a long name carry a checksum of the short name. Each step rotates
the sum by one bit to the right and adds a character. Lazare rotated to the
left, and so did the writer of the test images, so the tests agreed with each
other. The checksum ties a long name to a deleted entry whose short name has lost
its first letter: Lazare looks for the letter that makes the sum right. With the
wrong rule it often found another letter that can begin a name, which nobody
saw, because the long name is what is shown. Otherwise it dropped the long name
and labelled a whole file `partial`. On the FAT32 test volume 102 of the 112
deleted files come back; 61 of them had their name before and 88 have it now. The
other 14 never had a long name, only a short one without its first letter.

The rule was checked against the same volume, which Linux wrote: rotating to the
right fits all 50 long names of live files, rotating to the left none.

Also: a short name may start with any letter that the specification allows, and
the two bits that say "all lower case" (written by Windows and Linux for names
such as `photo.jpg`, which then need no long name) are used for display.

## D-831. Limits that a large volume passes (2026-12-28)

The search for deleted files was tested on volumes of up to a few gigabytes. On
larger ones fixed limits ended it early, in two cases without a word.

| File system | Limit | Effect |
|---|---|---|
| ext3, ext4 | 64 MiB of journal, for reading the log headers and then the transactions | `mke2fs` makes a journal of that size or more from 16 GB on; the headers took all of it, no transaction was read, and the run said that there were no deleted files (exit 0) |
| ext2/3/4, XFS | 64 MiB for the walk of the directories, which came first, and the inodes | with 4 KiB blocks, some 8,000 directories took all of it and no inode was read (`METADATA_MFT_LIMIT`, exit 3) |
| FAT, exFAT | 64 MiB of directories, eight levels, and no word about the rest | 512 directories with clusters of 128 KiB |
| all | 4096 deleted files of one volume | the others were left out; only NTFS said so |
| NTFS | 256 MiB of `$MFT` | 262,144 records (`METADATA_MFT_LIMIT`) |
| NTFS | a cluster map of 64 MiB | on a volume over 2 TiB with 4 KiB clusters it was unknown for every file whether its clusters are free |

Now each stage has a budget of its own, 4 GiB of metadata read. That bounds the
time; each stage holds one block or record at a time. What the search holds
follows `--max-memory`: the list of deleted files may take one sixteenth of it,
an NTFS cluster map one quarter. The directories of ext and XFS are read last and
only for the names of the inodes found; without a deleted inode they are not
read at all. An unreadable directory cluster of FAT or exFAT costs the files in
it, not the volume. Whatever a limit leaves out is counted and named in a
warning, with exit code 3.

Measured with volumes that the Linux drivers wrote, before and after:

| Volume | Deleted files | Found before | Found now |
|---|---:|---:|---:|
| ext4, 40 GB, journal of 256 MiB | 12 | 0 | 12 |
| ext4, 12,000 directories, blocks of 4 KiB | 6 | 0 | 6 |
| exFAT, 64 GB, 1,500 directories, clusters of 128 KiB | 12 | not measured | 12 |
| FAT32, 64 GB, 3,000 directories | 12 | not measured | 12 |
| NTFS, 3 TB | 12, state of the clusters unknown | 12 | 12, state known |

## D-832. `--fragment-time-limit` is the limit of `--recover index` too (2026-12-28)

The index method follows one head after the other through the free space, and a
head can take a second or more for every few hundred megabytes. It had a limit of
120 s that no option changed. On a test volume of 512 MB with 80 heads it needed
119 s, so the number of files depended on what else the machine was doing, and on
a larger volume the rest of the heads was left out whatever the user asked for.

The method now has the time that `--fragment-time-limit` gives, 5 minutes by
default and up to 10, counted from its own start; fragments and images keep
sharing theirs (D-724). One head still has 30 s. The option is accepted with
`--recover index` alone, and `options.frag_time_limit_ms` is reported then. A stop
at the limit is marked as before: `stage time limit reached` and
`nondeterministic_stop`.

## D-833. `--recover free-stream` reads every selected volume (2026-12-28)

The pass asked for exactly one selected volume (H-27, D-255). Most disks have
more than one: Windows adds an EFI and a recovery partition. On such a disk the
method could be used only with `--partition N`, once for each volume, and then
the other volumes were not scanned in that run.

The pass now runs once for each selected volume, in the order of the volumes.
Each volume keeps a stream of its own, because no file continues in another
volume, and a common stream would join the last cluster of one with the first of
the next. All passes share what is left of `--max-output` and `--time-budget`. If
the output limit is used up, one `OUTPUT_LIMIT` warning says on how many volumes
the pass was not run. The note `FREE_STREAM` gives the sum of all volumes. If the
pass fails on one volume, the files of the volumes before it stay in the report
and in the manifest (D-805).

Three things came to light with several volumes:

* A warning of the nested scan gave offsets of the stream as if they were offsets
  of the image. `offset` is now that of the image, and the message says that the
  offsets in its text count the free bytes only.
* Files of the scan go into `partN/` when more than one volume is scanned
  (A-07). Those of `--recover metadata` went beside these folders. Every pass now
  asks the same function for the folder.
* A file from a gap went into `part1/`, although it lies in no partition. It now
  lies in the output folder itself. Since D-826 the space behind the end of a
  file system is a gap too, so this had become more frequent.

An image without a volume is still refused, or the pass is left out when a
configuration file asked for it (D-806).

Tests: `free_stream::d833_*`, `metadata::d833_*`, `region_coverage::d833_*`.

## D-834. CI and releases cover Linux and Windows (2026-12-29)

The owner decided that Lazare provides no binaries for macOS.

- `release.yml` builds four targets: x86_64 Linux with glibc and with musl, ARM64
  Linux with musl, and x86_64 Windows. The publish job expects four archives. The
  step that ran the x86_64 macOS binary under Rosetta 2 (point 4 of D-147) is
  gone with the build.
- The test matrix of `ci.yml` is Ubuntu and Windows.
- `install.sh` stops on macOS before it downloads anything, and names the build
  from source.
- The code for macOS stays in the source: the path of an open device, the rename
  that does not replace a file, the terminal rules. It is small and separate, and
  a build from source needs it. But no job compiles or runs it, so
  `docs/LIMITATIONS.md` says that macOS is not tested.

Tests: `scripts/test_install.sh`, case `macos`.

## D-835. What ends the extent list of a freed XFS inode (2026-12-29)

Deleting a file on XFS clears the mode, the size, the number of extents and the
fork offset in its inode. The extent records stay, and nothing else says how
many of them there were. Lazare read them up to the first empty record. If other
bytes came first, it took the list for damaged: `--recover metadata` rebuilt the
file, but with the note `xfs_block_map_incomplete` and a failed `block_map`
check, and `--recover orphans` left the file out.

On an intact volume a list often ends without an empty record:

* **The data fork is full.** An inode of 512 bytes has 336 bytes for both forks.
  The attribute fork begins at byte 192, which leaves room for 12 records in
  front of it. `mkfs.xfs` 7.2 turns parent pointers on by default, and they give
  every file such a fork. Behind the twelfth record come the attributes.
* **The inode was used before.** The kernel does not clear the forks when it
  gives a freed inode to a new file. Behind the list of the new file lies what is
  left of the one before: a longer list, the target of a symbolic link, the
  entries of a small directory.

Now a record that cannot go on with the list ends it: one that names blocks
outside the volume, or that starts in front of the end of the record before it.
On version 5 the list then counts as complete, because the checksum of the inode
proves that these bytes are the ones the kernel wrote. Version 4 inodes have no
checksum, so there the doubt stays, and so does the note. A list that is longer
than the limit on pieces stays incomplete as well.

What cannot be told apart is a record of an earlier file that happens to go on
with the list. It is read as one more piece, as before. The size of the file is
gone too, so the end of the content decides in both cases.

Measured with volumes that the Linux 6.19 kernel wrote:

| Volume | Measured | Before | Now |
|---|---|---:|---:|
| the volume of D-828 after the format, 140 files | whole files with `orphans` | 124 | 128 |
| three more volumes of this kind, 420 files | whole files with `orphans` | 372 | 375 |
| the first four volumes before the format | lists wrongly called incomplete | 10 | 0 |
| 70 deleted files in inodes used before | lists wrongly called incomplete | 29 | 0 |
| 70 small files in inodes of files with 4 to 20 pieces | lists wrongly called incomplete | 20 | 0 |
| the last two volumes after a format, 44 old inodes left | files taken from their inode | 26 | 44 |

Every file counted here is byte for byte the one that was deleted. Apart from the
sequence numbers no other row of the reports changed, and nothing changed on
FAT32, exFAT, NTFS and ext4.

Tests: `xfs::d835_*`.

## D-836. A file inside an old NTFS record is whole without a run list (2027-01-01)

A small file lives inside its MFT record, as a resident `$DATA` value. The
reading of an orphaned record checked every value against the coverage of its
run list, which a resident value does not have, and called the file
unsupported. `--recover orphans` left such files out, and `--recover metadata`
kept the carved copy without its name. A resident value is now read as it is,
and the carved file with the same hash inside the record gets its name.

Tests: `metadata::d836_*`.

## D-837. A cut ZIP counts the entries it found, not complete ones (2027-01-01)

The note of a truncated ZIP said "N complete entries" when the content of the
entries had not been read. It now says how many entries were found and that
their content was not checked.

Tests: `zip::d837_*`.

## D-838. The first cluster of a deleted FAT32 file without its upper half (2027-01-01)

Windows clears the upper 16 bits of the first cluster number of a deleted file
on FAT32. On a volume of more than 65,536 clusters the lower half alone names
another cluster, often one of another file. Every cluster `start + k * 65536`
inside the volume is now tried, up to a bound, and the first one whose bytes
form one whole file of the type the name's extension gives is used; the row
carries the note `fat32_cluster_high_word_lost` and makes no claim about the
clusters it did not read. An entry with no such cluster counts as one whose
first cluster is not known. A name whose extension names another type than the
bytes is no longer `verified`: the row is `suspect` with the note
`name_extension_differs`.

Tests: `metadata::d838_*`, `metadata` unit test `d838_*`.

## D-839. A PDF join must read its tail and inflate across the junction (2027-01-01)

A split PDF was joined when the cross-reference walk of the stitched bytes
passed. That walk reads offsets and dictionaries, not stream content, so a gap
of the wrong length or a cluster of another file inside a stream still passed,
and the first such stitch was written as `verified`. Now:

* The revision the walk selects must read something at or behind the junction:
  its `startxref`, a `/Prev`, an `/XRefStm` or an object in use. A tail that
  the document never reads is no join.
* The last object in front of the junction is found. When its stream crosses
  the junction and is Flate, it must inflate to its Adler-32 checksum; when it
  does not, the stitch is dropped. A stream of another filter leaves the open
  check `junction_stream`, so the result is `structural`.
* A `/Linearized` dictionary whose `/L` differs from the joined length leaves
  the open check `linearization`.
* A second stitch of the same head that also passes, with other bytes, makes
  the first `suspect` with `join_alternatives[]` and the check
  `pdf_join_ambiguous`; `join.method` is `pdf_xref_walk`.

Tests: `pdf_validate::d839_*`, `pdf_joins::d839_*`.

## D-840. Behind one junction a PDF ends at its last revision (2027-01-01)

An updated PDF has one `%%EOF` per revision. The first footer that passed ended
the join, so the update was cut off, and a later footer that also passed was
counted as a second solution. Behind one junction (same cut, tail start and
gap) the last footer that passes now replaces the earlier one and is no second
solution. When a later footer behind the same junction fails, the open check
`later_revision` says that an update may be missing.

Tests: `ambiguity_tests::d840_*`, `pdf_joins::d840_*`.

## D-841. A whole PDF is never replaced by a join from its head (2027-01-01)

A PDF that was carved in one piece and passes the full check could be replaced
by a join of the same head with a later tail. The carve is now kept. A join
with the same bytes still replaces it, as before; a join with other bytes is
written beside it as `suspect` with the check `pdf_join_beside_whole_file`, and
`--verified-only` withholds it.

Tests: `pdf_joins::d841_*`.

## D-842. With decode, a PDF that failed its full check is probed (2027-01-01)

Fragment recovery probed a PDF only when it was truncated, had filler inside or
more than one footer. With `--validate decode` a split PDF whose head ends in
another file's cluster can carve as one piece with a broken object graph and
none of these signs, so it was never joined. Such a carve is now probed too,
and kept when no join passes.

Tests: `pdf_joins::d839_*`.

## D-843. The HTML report opens with a summary of the run (2027-01-01)

The page was a gallery under one line of facts. It now opens with a banner
with the Lazare logo, the image name and how the run ended, then the counts a
reader looks for first (files, verified, structural, repaired, to review,
bytes written), a bar of the labels, the evidence, the files by type and by how
they were found, the volumes and the warnings; the gallery follows. The logo
and banner are SVG drawn for the page in the colours of the README banner and
embedded as `data:` images, so the content security policy and "loads
nothing" stay as they were; no script was added. The page follows the light or
dark setting and prints without the contents list. The JSON report is
unchanged.

Fragment-recovery limit, documented with this change: of a gap that holds
another file, only the cluster with its header counts as explained, so from
about three clusters on the right join can rank behind the 32 a head gets.
Changing the rank would trade precision for recall, so only the documentation
changed.

Tests: `html_report::d843_*` and the existing page tests, which now allow the
three brand images and the new tags.

## D-844. `--version` names the commit (2027-01-01)

`lazare --version` printed only the version, so a binary could be matched to
its source only through a scan report. It now prints `lazare 0.1.0 (<commit>)`,
the commit the build script records for the reports; a build that does not
know it prints the version alone. `install.sh` matches the version anywhere in
the line, so it is not affected.

Tests: `cli_contract::d844_*`.
