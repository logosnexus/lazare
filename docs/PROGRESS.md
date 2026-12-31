# Implementation progress (Lazare 0.0.4; frozen benchmark figures remain 0.0.1/0.0.2)

> Last updated: 2026-12-13 (D-133: the filesystem support of D-128 is the
> default, the other extras of D-128…D-132 stay explicit; the 2026-12-12 and
> 2026-12-13 entries are at the end of this file; earlier rows are dated
> records). Every status below
> is verified
> by the command recorded with it; items that could not be run due to missing
> tools are marked `SKIPPED`, with no guessed results. IDs follow the
> consolidated guide §6 (A-01…A-15, B-01…B-11, C-01…C-09, D-01…D-03); old
> findings F-01…F-21 are cross-referenced in `docs/REVIEW_RESPONSE.md`.

## Environment

| Component | Value |
|---|---|
| Date | 2026-12-07 (Part R and Q5/Q8/Q9/Q15/Q17 closure; current-HEAD CI verification; earlier rows below are dated historical records) |
| OS | Linux x86_64 (Kali), running in a container |
| lazare | source `224ce77` (Part R H-34…H-45 and the Q5/Q8/Q9/Q15/Q17 closure, 0.0.4); `dist/lazare-linux-x86_64` rebuilt from `7a7d575fea6d`, SHA-256 `d2036a67f8fe10a2e353e522bd99c248597a0690ca38eed84045e833084eba66` (Windows: `1fb033dd419ec5511bf541c70c3ddd86462d70bba03b3573977ea99d0a56d149`), `CI=true scripts/check_dist.sh` = DIST OK. CI run `47734888640` at `224ce77` completed success (30/30, including `test (windows-latest)` with Tests and release gate G0-G9). The previous run `47730265442` at `44d00fe` failed only on the Windows clippy `PathBuf` warning and the stale dist; both were fixed in `7a7d575`/`224ce77` |
| rustc / cargo | 1.100.0 (0ef1bc386 2026-11-09) / 1.100.0 (pinned toolchain installed; no `RUSTUP_TOOLCHAIN` override needed) |
| MSRV | 1.85.0, installed via rustup; `cargo +1.85 check --locked` passes |
| Python | 3.13.12; Pillow 12.2.0; pypdf 6.9.2 |
| Audit tools | `cargo-audit-audit 0.23.0`, `cargo-deny 0.21.0` |
| Benchmark tools | foremost, scalpel, photorec, mkfs.vfat, mkfs.exfat, mkntfs, mcopy, ntfs-3g, blkls, fls, istat, tsk_recover, parted, losetup, mount, mtools, 7z |
| Validation tools | `actionlint 1.7.12`, `cargo-fuzz 0.13.2` with `nightly 1.102.0-nightly`, `cargo-llvm-cov 0.9.1`; `qpdf 12.4.2`, `ewfacquire`/`ewfexport`/`ewfverify` 20140816-2+b2 now installed |
| Missing | `pdftoppm`, `qemu-img`, a real Windows runner (Wine 10.0 available for packaged `.exe`) |

### H0 — round-2 harness archive and X17 runner fix (2026-12-02)

The external round-2 revision for `b54d722` was copied verbatim in two parts:
`docs/harness-b54d722.md` (SHA-256
`29fe2dc64310d622f0d827c7c7cfb6be802b3078376d21997957b7be559911c1`) and
`docs/addition-harness-b54d722.md` (SHA-256
`9c7fd2b6a60c6f70d736941a0e1f08ef8306fb0b1c2f9d123f70b4de28e4b029`).
The base revision carries H-01…H-33 and the earlier eight-item Part P; the
addition carries the twelve-item Part R (H-34…H-45) and its Phase H6 order.
For this round the addition is authoritative for H-34…H-45; the base remains
authoritative for H0–H5. The repository root `harness.md` was not changed.

```text
Task: H0 / H-26 — an installed qemu-img must not fail the review runner
Change: scripts/review_repro.py (X17 returns pass when the tool exists; summary
        reports "N skipped"), scripts/test_review_repro.py (new), scripts/gate.sh
        (runner unit test; --require-all under LAZARE_REQUIRE_IMAGES=1),
        docs/harness-b54d722.md, docs/addition-harness-b54d722.md, CHANGELOG.md,
        docs/PROGRESS.md
New tests: scripts/test_review_repro.py — X17 with a stub qemu-img; two missing
        fixtures are skips; --require-all promotes skips; a real failure still
        fails; an XPASS still fails
Evidence: red /tmp/opencode/h26-red.log (2 failures: X17 returned a non-empty
        string; summary omitted "2 skipped") -> green
        /tmp/opencode/h26-green.log (5/5 unittest cases)
Gate: python3 scripts/test_review_repro.py 5/5; review_repro with no images and
        no qemu-img -> 34 scenarios, 0 failures, 0 XPASS, 5 skipped; with a stub
        qemu-img -> X17 PASS, 34 scenarios, 0 failures, 0 XPASS, 4 skipped.
        The A.5 baseline and full gate are recorded in the H0 baseline row.
Measurement: no product behaviour or performance change; the X17 check remains
        covered by the deterministic Rust VMDK regression test.
Residual risk / next: the Python X17 scenario still does not execute a VMDK
        check itself; that is unchanged and the Rust test is authoritative.
```

### H0 — Appendix A.5 baseline on the `b54d722` build (2026-12-02)

The 21 rows of `docs/addition-harness-b54d722.md` Appendix A.5 were re-measured
on a release build of this checkout (Linux x86-64, 2 vCPU; the addition's A.5
used 1 vCPU, so seconds and RSS are machine-dependent and only counts, labels
and ratios are compared). Rows 1–6 and 19–20 were run with the Appendix C.5
scripts unchanged; rows 7–18 used the Appendix C.6 probes; row 21 is the full
release suite with `LAZARE_REQUIRE_MKNTFS=1`. Row 11 was captured **before**
the H-35 fix and therefore still shows the old provenance. Per §9 Q9 the
measured values are recorded here; the document's numbers were not forced.

| # | Scenario | A.5 baseline on `b54d722` | Measured 2026-12-02 | Verdict |
|---|---|---|---|---|
| 1 | S-META reuse | 25/25 `truncated`/`partial`, `overwritten_clusters > 0`, SHA ≠ original | JPEG 10 + PDF 6 + PNG 9 = 25/25 in both validation modes, same labels | match |
| 2 | S-META | contiguous `--metadata` exact/name 25/25; fragmented exact 0/25, name 25/25; reused exact 0/25, name/overwritten/no-`verified` 25/25; wrong-`verified` 0 | identical (30-file fixture set) | match |
| 3 | S-REPAIR | JPEG 24/30, PNG 27/30 in both modes; oracle failures 0 | identical; `ORACLE FAILURES: none` | match |
| 4 | S-REPAIR PDF | 40 carved, 8 repaired, 0 repaired with 0 pages, 32 partial | identical; `pdf_02` pages 1/1/2/2, `pdf_07` 1/2/2/3, `qpdf --check` rc 3 on the repaired rows | match |
| 5 | S-CONTROL | 14/14 intact controls `complete`, `repaired=false`; cut `pdf_02` repaired, `pdf_01`/`pdf_03` partial | identical | match |
| 6 | S-QUALITY | `fn_len.py` 0; no `too_many_arguments` allow; gate lint line present | `0 function(s) longer than 120 lines in src`; 0 allows; gate line present; `cargo fmt --check` and clippy `-D warnings` green | match |
| 7 | S-FSYNC | 3,000 `fsync`, 3,001 `rename`, 3,006 `openat`; one flat output directory | 3,000 `fsync`, **3,000 `rename`**, **3,005 `openat`**; 3,000 files in one directory, no subdirectories | deviation: one fewer `rename` and `openat` |
| 8 | S-READAMP | chunk 512.0 MiB + small 189.6 MiB = 701.6 MiB (2.74×); `--max-candidates 1` chunk 260 MiB | chunk **494,929,728 B (472.0 MiB)** + small **198,828,547 B (189.6 MiB)** = **693,758,275 B (661.6 MiB, 2.58×)**; `--max-candidates 1`: **251,659,184 B (240.0 MiB)** + 135,017 B small | deviation: 40.0 MiB fewer chunk bytes and 20 MiB less with the quota |
| 9 | S-REGIONQ | 0.67 / 2.53 / 10.19 / 39.19 s at 5 k/10 k/20 k/40 k; raw 20 k 9.27 s; `--no-fs` 0.02 s; regions N+3 | **1.191 / 4.444 / 17.492 / 68.682 s**; regions **10,002 / 20,002 / 40,002 / 80,002 (N+2)**; raw 20 k **16.684 s**; `--no-fs` **0.044 s** | deviation: N+2 regions, ≈1.7–1.8× slower wall (2 vCPU host under load); still quadratic |
| 10 | S-TIMEBUDGET | `TIME_LIMIT`, `nondeterministic_stop=true`, `duration_ms` 1,750, `bytes_scanned` 1.5 GB = image, `interrupted=false`, 817 MiB/s | `TIME_LIMIT` + `FS_DETECTION_FAILED`, `nondeterministic_stop=true`, `duration_ms` **1,753**, `bytes_scanned` **1,500,000,000**, `interrupted=false`, **815.87 MiB/s** | match |
| 11 | S-NTFSOFF | true offset 24,576; row `offset` 8,192, `lba` 16 | `offset` **8,192**, `lba` **16**, true record offset **24,576** (A.5 probe reproduced exactly) | match (fixed by H-35 below) |
| 12 | S-SPLITGAP | `image_size` 2,097,152, 2 carved, `input.files` 2, only `FS_DETECTION_FAILED` | identical, exit 3 | match |
| 13 | S-STDINMAX | exit 1, `image parser panicked: attempt to add with overflow` | exit 1, panic at `src/image/mod.rs:500:38`, `attempt to add with overflow` | match |
| 14 | S-FATZERO | clusters 3–7 chain `4,5,6,7,EOC`; after `mdel` all five entries 0 | identical; cluster 2 remains allocated | match |
| 15 | S-ALIGN | `auto` 0, `cluster` 0, `sector` 1, `none` 1; default `none` | identical (JPEG at 279,040, cluster 50) | match |
| 16 | S-FOOTERMEM | RSS 157 / 285 / 540 MiB, wall 0.6 / 1.1 / 1.8 s at 192/384/768 MiB; 192 MiB + 16M → exit 3, 28 MiB | RSS **160,776 / 293,252 / 552,956 KiB (157 / 286 / 540 MiB)**, wall **0.95 / 1.43 / 2.42 s**; 192 MiB + 16M → exit 3, **28,924 KiB**, 0.15 s | match within noise; RSS grows linearly, `--max-memory` does not bind |
| 17 | S-TAILPROBE | 7,816,948 × 32 B + 49,052 × 64 B reads; 13.2 s plain, 81.5 s under `strace` | plain **30,776 ms** with `FRAGMENT_TIME_LIMIT`, 1 file, 2 candidates; `strace` **aborted at 600 s** after **1,204,751 × 32 B** + **43,329 × 64 B** (+163 × 1 MiB, 39 × 4 MiB) reads | deviation: plain run 2.3× slower; traced read count not comparable (host I/O dominates) |
| 18 | S-P13PROBE | 0.01–0.04 s each, 1 candidate; quadratic paths not reached | `endobj` flood **0.09 / 2.04 / 8.16 / 33.4 s** at 10 k/50 k/100 k/200 k and no finish in 600 s at 1 M; `stream` flood 0.032 / 0.323 / 1.313 / 5.104 s | **contradiction: both floods are superlinear; `endobj` is quadratic** (H-44 input) |
| 19 | S-FREESTREAM / S-B06 | live: default 0/60, fragment 34/60, free-stream 60/60, both 60/60, metadata 0/60; dead: fragment 37/60, free-stream alone 0/60; wrong-`verified` 0 | identical in every arm (JPEG 26/26 and PNG 34/34 for free-stream; PNG 34/34 live and 37/37 dead for fragment) | match |
| 20 | S-X2 | random gap 30/30, other-PNG-interior gap 30/30; CRC oracle 200/200 each | identical | match |
| 21 | S-TESTS | 201 passed, 0 failed, 0 ignored in 28 test binaries with `LAZARE_REQUIRE_MKNTFS=1` | **201 passed, 0 failed, 0 ignored** (28 test binaries + 1 doc-test) | match |

Deviations and Q9 disposition:

- Rows 7 and 8 are lower by one `rename`/`openat` and by 40.0 MiB of chunk
  reads than the 1-vCPU A.5 host; the fix targets for H-38 are the *counts*
  (one `fsync` per output, two image passes), and those are reproduced.
- Row 9 reproduces the quadratic region flattening (≈4× per doubling) and
  differs by one region per run (N+2, not N+3). H-37 must drive the *slope*,
  not the absolute count; the earlier A.5 only recorded a before value.
- Row 16 reproduces linear RSS growth and the 16M early stop; row 17 confirms
  the 32-byte probe storm, but the 2-vCPU host is slower and the `strace` run
  is I/O-bound, so only the read shape is used as evidence.
- Row 18 contradicts A.5: the 10⁶-`endobj` input does not take 0.04 s; it was
  still running after 600 s, and 10 k→200 k scales ≈8× per 4× size. This is
  recorded as the measured H-44 baseline rather than a regression against A.5.
- Row 10 is the A.5 *before* value; it was measured before H-34. H-34 changes
  the same probe to report finished bytes (< `image_size`) with a matching
  throughput; the `TIME_LIMIT`, `nondeterministic_stop` and exit-3 contract
  is unchanged.
- Row 11 is the A.5 *before* value; H-35 changes it to 24,576/LBA 48 by design.
  FAT `--metadata` rows (rows 1–2) are unchanged.

### Part R H-35 — NTFS deleted-record provenance and coverage (2026-12-02)

```text
Task: H-35 — map NTFS MFT record offsets through the runlist and report scan
        coverage; stop capping the scan at max_entries
Change: src/fs/ntfs.rs (DataAttr type_id; pick_data filters 0x80; raw record
        read; physical $MFT mapping; scan bound min(data_size/record_size,
        max_mft_scan_bytes/record_size); emitted entries still max_entries;
        fixup/read skips counted; record_offset is None for sparse/unmapped),
        src/fs/mod.rs (MetadataScanStats, DeletedEntries, dispatch),
        src/scan.rs (per-volume counters, METADATA_MFT_SKIPPED and
        METADATA_MFT_LIMIT, both exit 3), src/cli.rs (METADATA summary appends
        "$MFT records: X scanned, Y skipped, Z unscanned")
New tests: tests/metadata.rs — physical offset/LBA at record 8 (A.5 probe);
        record 40 in the second $MFT run (417,792/LBA 816); 5,000-record MFT,
        record 4,500 emitted; 200 KiB bound → 4,800 unscanned + warning;
        torn-fixup record → 1 skipped + warning
Evidence: red /tmp/opencode/h35-red-evidence.log (5 failed: offset 8,192 vs
        24,576, 40,960 vs 417,792, record 4,500 not examined, no unscanned
        count/warning, no skipped count/warning) -> green
        /tmp/opencode/h35-metadata-all.log (33/33; ntfs_ 14/14 with
        LAZARE_REQUIRE_MKNTFS=1)
Gate: cargo fmt --check and clippy -D warnings green; full gate
        /tmp/opencode/h35-full-gate.log -> GATE GREEN (34 scenarios, 0
        failures, 2 skipped X08/X17, golden G7 green, `fn_len.py` 0, release
        suite 0 failures)
Measurement: default scans unchanged (no NTFS metadata rows in golden D0);
        FAT S-META exact/name counts unchanged and re-run after the fix
        (/tmp/opencode/h35-fat-meta.out, /tmp/opencode/h35-fat-reuse.out:
        contiguous exact/name 25/25, fragmented name 25/25, reused
        overwritten 25/25, wrong-verified 0). NTFS metadata
        names/offsets legitimately change because the buggy offset was in the
        file name. No new JSON report keys; counts are in MetadataPassStats
        and the METADATA text.
Residual risk / next: records beyond the byte budget are reported, not
        recovered; a multi-extent $ATTRIBUTE_LIST is still unsupported (A-09).
```

The warning names and the decision not to add JSON `stats` keys are recorded
in `docs/DECISIONS.md` D-83.

### Part R H-34 — time-budget coverage accounting (2026-12-02)

```text
Task: H-34 — an expired --time-budget (or SIGINT) must not report full scan
        coverage
Change: src/scan.rs — scan_throughput takes the `Stop` controller and treats
        the scan pass as stopped when `stop.interrupted() || stop.expired()`;
        bytes_scanned is the sum of finished scan tasks (min with the planned
        bytes) and throughput is bytes_scanned / elapsed. A run whose scan
        pass completed keeps full coverage even if a later stage stops.
New tests: tests/work_budgets.rs — SlowSource (sleep per read) proves
        `time_budget_reports_only_finished_scan_bytes`; a 512 KiB JPEG run
        proves `completed_scan_keeps_full_coverage`; tests/time_budget_cli.rs
        — the A.5 SIGSTOP/SIGCONT probe on a 4 GiB sparse image with
        `--time-budget 1`, asserting TIME_LIMIT, bytes_scanned < image_size
        and throughput == bytes_scanned / duration.
Evidence: red /tmp/opencode/h34-red-lib.log (8388608 of 8388608 claimed) and
        /tmp/opencode/h34-red-cli.log (4294967296 of 4294967296 claimed),
        both with the old call site -> green /tmp/opencode/h34-green-lib.log
        (6/6) and /tmp/opencode/h34-green-cli.log (1/1).
Gate: cargo fmt --check and clippy -D warnings green; full gate
        /tmp/opencode/h34-full-gate.log -> GATE GREEN (34 scenarios, 0
        failures, 2 skipped X08/X17, golden G7 8/8, 0 failed tests, fn_len 0)
Measurement: no default-scan change; a normal run completes the scan pass and
        keeps bytes_scanned == image_size (G7/golden D0 unchanged). No new
        report key; the existing fields carry the distinction.
Residual risk / next: scan_progress counts finished 64 KiB tasks, so the last
        in-flight chunk is reported as unscanned rather than guessed; this is
        the intended conservative lower bound.
```

The decision, including why no additive key was added, is D-84 in
`docs/DECISIONS.md`.

### Part R H-36 — evidence-container policy, gaps and clamps (2026-12-03)

```text
Task: H-36 — apply the read-error policy to every evidence container, stop
        silent split gaps and short E01 tails, stabilise unreadable-region
        coalescing, check the stdin probe, clamp VHD reads, and put the VHD
        sector bitmap behind an explicit option.
Change: src/image/mod.rs (PolicySource around VHD/VMDK; short-read-as-tail;
        checked stdin +1; VhdSectorBitmap option; OpenWarning; stable
        reason/detail and checked coalescing), src/image/e01.rs (short zlib
        tail records the decoded prefix; stable keys/details), src/image/split.rs
        (all numeric siblings; contiguous prefix; missing list), src/image/vhd.rs
        (bitmap honour, allocated-branch end clamp, LSB-first bit read),
        src/cli.rs (--vhd-sector-bitmap on info/scan; image warnings in the
        report; READ_ABORTED uses detail), src/scan.rs (SPLIT_SEGMENT_GAP in
        the exit-3 set), src/io.rs (re-export), docs/report.schema.json
        (optional detail).
New tests: tests/evidence_formats.rs — split_gap_warns_and_stops_at_the_gap,
        vhd_short_read_uses_the_read_error_policy,
        vmdk_short_read_uses_the_read_error_policy,
        vhd_sector_bitmap_option_is_explicit,
        max_stdin_bytes_overflow_is_a_typed_error,
        vhd_read_crossing_the_declared_length_is_clamped;
        tests/regress_e01_safety.rs —
        short_compressed_chunk_records_the_unreadable_tail and
        short_compressed_chunk_aborts_when_asked; src/image/mod.rs —
        unreadable_regions_merge_on_a_stable_key_and_keep_the_first_detail.
Evidence: red /tmp/opencode/h36-red.log (with the six fixes disabled:
        split gap, stdin, VHD clamp, bitmap, VHD/VMDK policy and both E01
        short-stream tests fail) and /tmp/opencode/h36-red-merge.log (merge
        disabled: 5 regions instead of 4) -> green
        /tmp/opencode/h36-green.log (13 evidence + 6 E01 + 3 image tests).
Measurement: A.5 S-SPLITGAP before 131,072 of 262,144 bytes, 0 files, no
        warning, exit 0 -> after 131,072-byte prefix, SPLIT_SEGMENT_GAP,
        exit 3. S-STDINMAX before "image parser panicked: attempt to add with
        overflow", exit 1 -> after a typed "too large to probe" error, exit 1,
        no "panicked". L14 short zlib before all three policies exit 0 with no
        warning -> after default exit 3 + UNREADABLE_REGION over the 16,384-byte
        tail, abort exit 1 + READ_ABORTED. VHD/VMDK before the policy was
        bypassed -> after zero-fill records the range and abort errors. VHD
        clamp before 512 bytes returned past a 1,024-byte disk -> after 24.
        Bitmap default remains byte-identical; honour zeroes the cleared sector.
        No score, emission rule, output name or golden D0 change; a complete
        split set is unchanged.
Gate: cargo fmt --check and clippy -D warnings green; targeted green logs
        above; full gate /tmp/opencode/h36-full-gate.log -> GATE GREEN
        (34 scenarios, 0 failures, 2 skipped X08/X17, golden G7 8/8,
        0 failed tests, fn_len 0).
Residual risk / next: Q15 (the LSB-first bitmap read needs a real-tool VHD
        check before `honour` can become the default) and Q17 (an explicit
        gap-filling option) remain open. Discovery starts at the lowest present
        sibling, so a missing leading segment is not inferred because numbering
        may conventionally start at .000 or .001. No acquired split set with a
        genuinely missing segment was available.
```

The decision is D-85 in `docs/DECISIONS.md`; the report text is §3.9 and
§3.15 of `docs/REPORT.md`.

### Part R H-43 — error fallbacks are unknown, not empty (2026-12-03)

```text
Task: H-43 — classify every unwrap_or_default() site; use one read helper for
        filesystem metadata I/O; stop converting failed metadata reads into
        empty data; make an unreadable NTFS $Bitmap explicitly unknown; and
        check PDF xref-stream payload length and /W[0] semantics.
Change: src/fs/mod.rs (MetadataReads; read_or_unreadable; VolumeCtx.reads;
        DeletedEntry.allocation_unknown; partition-table errors propagate),
        src/fs/fat32.rs (head length clamped before reading; helper),
        src/fs/ntfs.rs (reads on NtfsCtx; head helper and note; $Bitmap
        Result<Option>, allocation_unknown, no overwritten_clusters claim),
        src/scan.rs (MetadataPassSpec/read context; report refresh; optional
        overwritten_clusters; allocation_state_unknown reason/check),
        src/cli.rs (pass the RegionLog and --on-read-error; refresh regions
        and UNREADABLE_REGION after the metadata pass),
        src/signatures/pdf_validate.rs (payload >= entries x stride; /W[0]=0
        defaults type 1).
New tests: tests/metadata.rs — unreadable_fat32_head_is_recorded_not_silently_empty,
        unreadable_ntfs_head_is_recorded_and_noted,
        unreadable_ntfs_bitmap_is_allocation_unknown_in_the_report;
        src/fs/fat32.rs — head_is_clamped_to_the_volume_before_reading;
        tests/pdf_structure_validation.rs — zero_width_xref_type_defaults_to_one
        and short_xref_stream_payload_is_suspect.
Fixtures: tests/fixtures/pdf_xref_stream_w0.pdf and
        pdf_xref_stream_short.pdf (generated; qpdf 12.4.2 oracle).
Evidence: red /tmp/opencode/h43-red.log — with the fixes disabled all six
        tests fail (FAT32 clamp, FAT32/NTFS head regions, $Bitmap unknown, and
        both PDF fixtures); green /tmp/opencode/h43-green.log and
        /tmp/opencode/h43-green2.log — unit 1/1, metadata 30 passed + 6
        explicit tool SKIPs, PDF 10/10.
Oracle: qpdf --check accepts pdf_xref_stream_w0.pdf (operation succeeded with
        warnings; unrelated Resources warnings) and reports for
        pdf_xref_stream_short.pdf "Cross-reference stream data has the wrong
        size; expected = 12; actual = 9". Lazare before: both files used the
        short-payload path or type 0; after: w0 is decoded/verified and the
        short payload is partial/suspect.
```

The 29 sites found on `b54d722` (the review count is correct) are classified
below. Five were I/O sinks and were fixed; the other 24 are formatting, slice
or `Option` uses where an absent value really means absent. The current tree has
25 occurrences: the 24 benign sites plus the FAT32 line, which still applies
`unwrap_or_default()` only to the helper's already-recorded `Option` so the
failure has a region entry before the value is treated as empty.

| Site | Kind | Decision |
|---|---|---|
| `cli.rs:606` | formatting `Option` | unchanged |
| `fs/fat32.rs:553` | I/O `Result` (head) | clamp readable prefix; helper; record region |
| `fs/fat32.rs:774` | fuzz entry `Option` | unchanged |
| `fs/mod.rs:832` | I/O `Result` (partition table) | propagate with `?` |
| `fs/mod.rs:937` | I/O `Result` (partition table) | propagate with `?` |
| `fs/ntfs.rs:1092` | I/O `Result` (head) | helper; `metadata_head_unreadable` note |
| `fs/ntfs.rs:1160` | I/O/`Option` (`$Bitmap`) | `Result<Option>`; unknown allocation; no overwrite claim |
| `fs/ntfs.rs:1260` | fuzz entry `Option` | unchanged |
| `report.rs:121,122,129,130,132,142,143` | CSV formatting `Option` | unchanged |
| `scan.rs:2530` | replacement buffer `Option` | unchanged |
| `signatures/jpeg.rs:211` | slice `get` | unchanged |
| `signatures/pdf.rs:200` | slice `get` | unchanged |
| `pdf_validate.rs:323,331,492,503,852,1070,1211,1226,1367` | slice `get` after range checks | unchanged; `read_be` is now prechecked by the xref decoder |
| `pdf_validate.rs:877` | diagnostic `Option` | unchanged |
| `signatures/repair.rs:175` | max-object `Option` | unchanged |

Measurement: a failing source that returns `Err` for the FAT32 head records one
`UnreadableRegion` and emits no row; the NTFS head records one region and keeps
the row with `metadata_head_unreadable`; the unreadable `$Bitmap` row has no
`overwritten_clusters` key, carries `allocation_state_unknown` in its notes and
its `validity_reason`, and the `overwritten_clusters` check is `ok: null`. The
PDF `/W [0 2 1]` fixture is `decoded`/`verified`; the 9-byte payload fixture is
`partial`/`suspect` with the `xref_entries` check false. No default scan or
golden D0 change.

The decision is D-86 in `docs/DECISIONS.md`; the report text is §3.9 and §3.16
of `docs/REPORT.md`.

### Part R H-37 — linear region mapping and free-stream lookup (2026-12-03)

```text
Task: H-37 — remove the quadratic region flattening, the linear extent_id
        lookup and the restart-from-zero free-stream lookup; read each FAT once
        per volume and share it.
Change: src/fs/mod.rs (flatten_regions keeps one covered_end and inserts gaps in
        one ordered pass; subtract_extents is test-only as the oracle; Region
        derives PartialEq/Eq; FsInfo.fat_cache Arc<[u8]> without serialization;
        VolumeCtx.fat; extent_id via partition_point on the sorted plan),
        src/image/free_stream.rs (prefix-sum starts; stateless partition_point
        locate), src/fs/fat32.rs (parse stores the Arc; deleted_entries borrows
        VolumeCtx.fat or reads it), src/fs/ntfs.rs (no FAT cache),
        src/scan.rs (pass volume.fat_cache into the metadata VolumeCtx),
        tests/metadata.rs (empty FAT cache in the test context).
New tests: src/fs/mod.rs — flatten_matches_the_quadratic_oracle (2,000-case
        proptest over nested/adjacent/overlapping layouts against the old
        implementation) and flatten_regions_scales_to_20k_runs (40k rows, <2 s);
        src/image/free_stream.rs —
        prefix_sum_lookup_matches_the_linear_reference_on_50k_extents;
        src/fs/fat32.rs — the_metadata_pass_reuses_the_fat_read_by_parsing
        (counting source: exactly one FAT read).
```

Measurement on the C.6 `mkfat_runs.py` images (64,000,000 bytes, every second
cluster allocated, `--mode unallocated --threads 1 --max-regions 200000`):

| Free runs | Before | After | Speed-up | `regions[]` (both) |
|---:|---:|---:|---:|---:|
| 5,000 | 1.262 s | 0.133 s | 9.5x | 10,003 |
| 10,000 | 4.793 s | 0.241 s | 19.9x | 20,003 |
| 20,000 | 17.374 s | 0.373 s | 46.6x | 40,003 |
| 40,000 | 72.728 s | 0.758 s | 95.9x | 80,003 |

The 40 k / 20 k ratio fell from 4.19 to 2.03, so the slope is no longer
quadratic. The complete `regions[]` arrays in the before/after reports compare
equal at every size (10,003 / 20,003 / 40,003 / 80,003 rows, byte-identical
after JSON parsing); the only differing top-level report keys are run metadata
(`argv`, `output_dir`, `duration_ms`, `throughput_mib_s`, `started_at`,
`started_at_unix`), so scan results did not change.

Evidence: before `/tmp/opencode/h37/baseline.log`, after
`/tmp/opencode/h37/after.log`; the targeted suites are `cargo test fs::tests`
(6/6), `cargo test free_stream` (2/2) and `cargo test fs::fat32::tests` (4/4);
`cargo check --all-targets --all-features --locked` is clean. Full gate:
`/tmp/opencode/h37-full-gate.log` — GATE GREEN (exit 0), including G9 (54 scan
options and 228 tests), coverage ≥70 %, G7 (all eight golden cases green) and
the review-repro/X08b/X26 checks. G8 prints PERF GREEN; its informational
`rand64m` relative line reads 1.123x against the frozen 0.030 s baseline
(absolute 0.034 s, unrelated to H-37 and the same kind of noise recorded in
`bench/results/gate_h28_h29_final.log`). `dist/` was not rebuilt, so
`check_dist.sh` takes the allowed stale-dist skip outside CI.

The decision is D-87 in `docs/DECISIONS.md`; the report text is §3.12 and §3.6a
of `docs/REPORT.md`.

### Part R H-39 — bounded B-06 footer list, tail probe and inner loops (2026-12-04)

```text
Task: H-39 — bound the B-06 footer list and charge it to --max-memory, make the
        per-footer tail probe O(1), stop the inner loops and the sparse-volume
        footer scan, and keep every join identical.
Change: src/scan.rs (find_footers keeps the earliest cap hits per type while
        scanning, stops at a head-derived scan_end and charges the lists to
        MemoryBudget; gap_cluster_flags returns a cached tail_plausible vector
        derived from the same 32-byte prefix, shared once per extent; exact
        top-K BinaryHeap<RankedJoin> with monotone unexplained_gap pruning;
        GapJoinCtx/tail_gap_joins keep filler_candidate_joins within the
        120-line lint; cap + stop checks in contiguous_range_has_gap and
        contiguous_range_has_multiple_footers; frag_deadline checks).
New tests: src/scan.rs mod h39_tests —
        footer_scan_stops_at_head_window, cached_tail_probe_matches_uncached_probe
        and bounded_join_pool_matches_sort_truncate (exact sort-then-truncate
        equivalence over six limits). tests/fragment_recovery.rs stays 11/11.
```

`--fragment-recovery` is opt-in, so the default path is untouched. All numbers
below use the pre-H39 binary from `4ae7696` and the final binary after the gate.

**A.4 B-06 equivalence** (`scripts/h17_gap_matrix.py`; pre vs final, ignoring
`wall_s` and `binary_sha256`): the JSON is equal, with zeros 3/3, random 0/3,
otherfile 2/3 exact recall and 0 spliced stitches in every class. Exits,
warning codes and carved-file SHA-256 values are identical.

**S-FOOTERMEM** (`VmHWM`, repeated `IEND` + one truncated head, `--mode
unallocated --threads 1 --max-memory 64M`):

| Image | Baseline (no `--fragment-recovery`) | Before | After |
|---:|---:|---:|---:|
| 192 MiB | 76 MiB | 158 MiB | 92 MiB (92–93 over 3 runs) |
| 384 MiB | 77 MiB | 287 MiB | 93 MiB |
| 768 MiB | 77 MiB | 541 MiB | 93 MiB |

The list is flat across sizes. The remaining delta over the no-fragment
baseline is the pre-existing 16 MiB B-06 stitch allowance; the new footer state
adds about 1 MiB.

**S-TAILPROBE** (192 MiB, one truncated JPEG head, random free area,
`--fragment-recovery` at defaults):

| Run | Result | Wall | Output SHA-256 |
|---|---|---:|---|
| Before, defaults | rc=3, `FRAGMENT_TIME_LIMIT` | 41.7 s | `8183a016…` |
| After, defaults | rc=0, no warning | 1.3–1.4 s | `8183a016…` |
| Before, `--frag-time-limit 600000` | rc=0 | 42.9 s | `8183a016…` |
| After, `--frag-time-limit 600000` | rc=0 | 1.3 s | `8183a016…` |

Under `strace -f -c -e trace=pread64`, the after run issues 49,326 `pread64`
(the intentional per-cluster 64-byte gap samples); the before run exceeded
8.1 M in 600 s and was stopped.

**P4 scale** (sparse FAT32, one truncated head + one complete JPEG,
`--mode raw --min-size 1`, second value is with `--fragment-recovery`):

| Volume | Before default | Before fragment | After default | After fragment |
|---:|---:|---:|---:|---:|
| 1 GiB | 0.39 s | 3.66 s | 0.49 s | 1.31 s |
| 2 GiB | 0.50 s | 6.02 s (`FRAGMENT_TIME_LIMIT`) | 0.67 s | 2.04 s |
| 4 GiB | 1.06 s | 11.89 s (`FRAGMENT_TIME_LIMIT`) | 1.19 s | 3.15 s |
| 8 GiB | 1.59 s | 23.52 s (`FRAGMENT_TIME_LIMIT`) | 1.54 s | 5.67 s |

Evidence: `/tmp/opencode/h39/gap-pre.json`, `gap-post4.json`, `final/
footermem.log`, `final/tailprobe.log`, `final/tailprobe-strace.log`,
`final/p4.log`; the full gate log is `/tmp/opencode/h39/gate2.log` — GATE
GREEN (exit 0), including `cargo test`, both clippy size/argument lints,
rustdoc, cargo-deny/audit, MSRV, release build, G9, perf, review repro
34/0, X08b/X26, G7 golden and the benchmark smoke; the only non-green line is
the allowed stale-`dist` skip outside CI.

The decision is D-88 in `docs/DECISIONS.md`; the report text is §3.6 of
`docs/REPORT.md`.

### Part R H-38 — one-pass discovery and an explicit output durability policy (2026-12-04)

```text
Task: H-38 — stop reading the image twice, hoist the per-output directory work,
        unify the two write paths behind one durability policy, and keep the
        default (`each`) unchanged until §9 Q14 is answered.
Change: src/scan.rs (SyncMode {each,batch,none}; publish_file, sync_directory,
        discard_output_tmp, write_file_atomic(..., sync),
        write_manifest_with_sync, flush_output_batch, PendingOutput; one-pass
        count_scan_task with SCAN_HITS_PER_TASK = 4096 and scan_task fallback;
        hit lists reserved in MemoryBudget; per-parent create_dir_all cache;
        POSIX rename replaces without exists()/remove_file();
        OUTPUT_CLEANUP_FAILED warning; candidate_limit_warning,
        ensure_output_parent, stage_output and publish_scan_outputs extracted
        for the line/argument lints), src/cli.rs (--sync plumbing and manifest
        policy), tests/common/mod.rs (sync = Each).
New tests: tests/write_durability.rs — sync_modes_write_identical_outputs_and_
        manifest, thread_counts_produce_identical_outputs,
        read_budget::one_pass_reads_at_most_one_point_one_times_the_image,
        interrupted::sigint_mid_write_leaves_no_temp_files and
        strace_order::data_flush_precedes_rename (skipped without strace).
        src/scan.rs mod h38_tests — single_pass_keeps_the_scan_task_prefix,
        single_pass_caps_the_hit_list_but_not_the_count and
        cleanup_failure_is_reported.
```

The CLI default was `--sync each` at the mechanism commit; §9 Q14 was answered
afterwards (D-90) and the follow-up below makes `batch` the default. The A/B
below is the 256 MiB / 3,000-JPEG A.5 fixture (`many_jpeg.py`) with the
pre-H38 `eec1262` binary and the mechanism tree, `--mode raw --threads 1`.

**S-FSYNC** (`strace -f -c -e trace=fsync,fdatasync,rename,openat,mkdir,
mkdirat,statx,newfstatat,unlink,unlinkat`):

| Syscall | Pre `each` | Post `each` | Post `batch` | Post `none` |
|---|---:|---:|---:|---:|
| `fsync` | 3,000 | 3,000 | 3,012 (3,000 data + 12 dirs) | 0 |
| `rename` | 3,001 | 3,001 | 3,001 | 3,001 |
| `openat` | 3,006 | 3,006 | 3,018 | 3,006 |
| `mkdir` | 3,001 (3,000 errors) | 2 (1 error) | 2 (1 error) | 2 (1 error) |
| `statx` | 6,005 (3,001 errors) | 6 (1 error) | 6 (1 error) | 6 (1 error) |

`mkdir` is now ≤ distinct directories + 2 and `statx` ≤ 1.1 × outputs. The
counts are the same for the serial mechanism batch and the Q14 concurrent batch
below.

**S-READAMP** (`strace -f -s 0 -e trace=pread64`, sum of successful returns):

| Run | Chunk reads ≥1 MiB | Small reads | Total | Ratio |
|---|---:|---:|---:|---:|
| Pre, default | 504.0 MiB (126) | 187.7 MiB (4,826) | 691.7 MiB | 2.70× |
| Post, default | 252.0 MiB (63) | 187.7 MiB (4,826) | 439.7 MiB | 1.72× |
| Pre, `--max-candidates 1` | 252.0 MiB (63) | 0.0 MiB (1) | 252.0 MiB | 0.98× |
| Post, `--max-candidates 1` | 252.0 MiB (63) | 0.0 MiB (1) | 252.0 MiB | 0.98× |

The discovery pass now reads the image once. The remaining 187.7 MiB on the
dense fixture is the validator/write-stage re-read of each of the 3,000
candidates, not a second discovery pass. A sparse 256 MiB image with three
JPEGs reads ≤1.1× the image with the default limit and with
`--max-candidates 1` (the counting-source test).

**Output equivalence.** All 3,001 files in the output tree (3,000 carves +
`SHA256SUMS`) have identical names and SHA-256 values for pre `each` and post
`each`/`batch`/`none`; the JSON report `files[]` rows are equal. The full G7
golden matrix is green (TP=30/30 or 20/20, FP=0, FN=0 in all eight rows), as is
the A.4 B-06 gap matrix. The pre-existing
`memory_budget::changed_source_is_detected_before_a_file_is_written` test now
corrupts the third full-source read instead of the fourth because count and
scan are fused; its SOURCE_CHANGED/no-output assertions are unchanged.

Evidence: `/tmp/opencode/h38/many_jpeg.py`, `measure.json`,
`fsync_counts.json`, `cmp-pre/`, `cmp-each/`, `cmp-batch/`, `cmp-none/` and
`gate.log` — GATE GREEN (exit 0), including `cargo test`, both clippy
size/argument lints, rustdoc, cargo-deny/audit, MSRV, release build, G9,
G8, review repro 34/0, X08b/X26, G7 golden and the benchmark smoke. The only
non-green line is the allowed stale-`dist` skip outside CI.

The decision is D-89 in `docs/DECISIONS.md`; the report text is §3.4 of
`docs/REPORT.md`. Q14 was answered after this commit; the follow-up below
records D-90 and the new `batch` default.

### Part R H-38 Q14 — batched durable outputs are the default (2026-12-04)

```text
Task: §9 Q14 — choose the default output durability and layout. Answer
      (2026-12-04): (b) bounded batches with concurrent data flushes and one
      directory fsync per touched directory. The flat output layout stays.
Change: src/scan.rs (SyncMode::Batch is #[default]; ScanOptions::default sync
        = Batch; stream_file_digest returns the still-open temporary File and
        no longer flushes; PendingOutput keeps the handle; flush_pending_files
        issues batch sync_all calls concurrently on the scan's rayon pool,
        closes every handle, then renames; flush_output_batch and write_outputs
        take the pool), src/cli.rs (--sync default Batch), tests/common/mod.rs
        (sync = Batch), tests/write_durability.rs (the strace fd→path map is
        process-global because batch flushes run on worker threads; the module
        note now records the batch default).
```

`--sync each` stays selectable and unchanged (one data flush per file, no
directory flush); `--sync none` stays the explicit opt-out. Output names,
bytes, `SHA256SUMS`, report rows and the flat layout are unchanged.

**S-FSYNC** (same fixture and invocation as D-89, relative paths):

| Run | `fsync` | `rename` | `openat` | `mkdir` | `statx` |
|---|---:|---:|---:|---:|---:|
| Pre `eec1262`, `each` | 3,000 | 3,001 | 3,006 | 3,001 (3,000 errors) | 6,005 (3,002 errors) |
| Q14 default (`batch`) | 3,012 (3,000 data + 12 dirs) | 3,001 | 3,018 | 2 (1 error) | 6 (2 errors) |
| `--sync each` | 3,000 | 3,001 | 3,006 | 2 (1 error) | 6 (2 errors) |
| `--sync batch` | 3,012 (3,000 data + 12 dirs) | 3,001 | 3,018 | 2 (1 error) | 6 (2 errors) |
| `--sync none` | 0 | 3,001 | 3,006 | 2 (1 error) | 6 (2 errors) |

The default and explicit `batch` rows are identical. The directory work stays
constant and does not scale with the number of outputs. The `statx` error count
is 2 here because the relative JSON-report path is also probed and does not
exist (D-89's run did not create that path).

**Concurrent batch wall time** (256 MiB / 3,000 JPEGs, outputs on the ext4
workspace under `target/q14-bench`, `--json-report`, no manifest, median of 3):

| Run | Threads | Median |
|---|---:|---:|
| Mechanism `33a4c89`, `batch` (serial flushes) | 1 | 6.035 s |
| Mechanism `33a4c89`, `batch` (serial flushes) | auto (4) | 5.751 s |
| Q14 `batch` (concurrent flushes) | 1 | 5.821 s |
| Q14 `batch` (concurrent flushes) | auto (4) | 2.401 s |
| Q14 `each` | auto (4) | 5.747 s |
| Q14 `none` | auto (4) | 0.648 s |

With one worker the concurrent implementation is unchanged (there is no pool
parallelism); with 4 workers the total wall time of durable batch is 0.42× the
serial mechanism (5.751 → 2.401 s). `none` remains the opt-out and is ~9× faster
than durable batch on this fixture.

**Equivalence and reads.** All 3,001 output files (3,000 carves + `SHA256SUMS`)
and every JSON `files[]` row are byte-identical for the pre binary and Q14
default/`each`/`batch`/`none`. *S-READAMP* is unchanged: 439.7 MiB (1.72×) and
252.0 MiB (0.98× with `--max-candidates 1`). The six
`tests/write_durability.rs` tests pass; the new
`output_limit_is_independent_of_sync_mode` pins the gate-found bug where batch
staging could overshoot `--max-output` before the warning because `written` is
updated only at a flush. Its strace check keys file descriptors process-wide
and still proves every rename follows that temporary file's data flush.

Evidence: `q14_measure.py`, `q14-measure.json`, `q14_fsync_clean.py`,
`q14-fsync-counts.json`, the `clean-*` and `identity-*` directories in
`/tmp/opencode/h38`. The full `scripts/gate.sh` run exits 0 (`GATE GREEN`):
240 tests, G9 55 options / 240 tests, status green, golden 8/8, with only the
allowed stale `dist/` skip. The decision is D-90 in `docs/DECISIONS.md`; the
report text is §3.4 of `docs/REPORT.md`.

### Part R H-40 — repair limits, constants, PNG amplification and PDF labels (2026-12-04)

```text
Task: H-40 — make --max-validator-memory reach repair revalidation (L9), stop
      PNG repair prefix amplification (P15), source the CLI limit defaults from
      the library constants (A8), and resolve the PDF label/score question
      (§9 Q16, L22/L23).
Change: src/signatures/repair.rs (analyze_repair calls analyze_with_limits with
        the caller's budget; validate uses it), src/signatures/repair_image.rs
        (inflate_png_prefix appends only the remaining declared bytes and stops
        at expected), src/cli.rs (default_value_t for --max-validator-memory and
        --max-work-per-candidate; scan --help note for the PDF reason),
        src/scan.rs (PDF verified validity_reason = decoded_object_graph),
        src/signatures/pdf.rs (xref bonus uses the chosen revision only),
        tests/limit_defaults.rs (new), tests/pdf_structure_validation.rs (the
        explicit PDF reason and the not-rendered note).
New tests: src/signatures/repair.rs —
        repair_revalidation_uses_the_configured_validator_budget;
        src/signatures/repair_image.rs —
        png_prefix_never_exceeds_the_declared_size; src/signatures/pdf.rs —
        xref_bonus_uses_only_the_chosen_revision; tests/limit_defaults.rs —
        limit_defaults_match_the_library_constants; tests/pdf_structure_validation.rs —
        pdf_verified_reason_names_the_object_graph.
```

**Before/after measurements.** The P15 red run used a 16x16 greyscale fixture
(272 declared raw bytes) whose IDAT inflates to 64 MiB: the prefix was
**278,528 bytes** before the cap and **272 bytes** after it. The L9 fixture is
a 1x1000 RGBA PNG cut at three quarters of its IDAT payload; its analysis end
is 968 with the default budget and **361** with `--max-validator-memory 256`,
and `repair::validate` now uses 361 instead of the default 968. The A8 CLI
change makes `--help` render `[default: 268435456]` for
`--max-validator-memory` and `--max-work-per-candidate`, both equal to the
library constants; the generated README and G9 agree (55 options / 245 tests).

**PDF Q16 evidence.** All 19 PDF corpus and fixture files were scanned in
decode mode with the pre-H-40 Q14 binary and this tree. `score`, `validation`
and `validity` are unchanged for every row; 14 verified rows changed only
`validity_reason` from `validator_passed` to `decoded_object_graph`. A crafted
two-revision PDF whose chosen revision has an invalid `startxref` but whose
earlier revision has a valid xref scores **85 before and 75 after**; its
validity stays `structural`, as before. In default structure mode all 19 PDFs
remain score 100 / `structure_only`. The PDF remains `verified` only for the
object-graph definition, and the report note "page content was not rendered"
stays present.

The decision is D-91 in `docs/DECISIONS.md`; the report text is §3.3, §3.4 and
§3.8 of `docs/REPORT.md`. The full `scripts/gate.sh` run exits 0
(`GATE GREEN`): 245 tests, G9 55 options / 245 tests, status green, golden 8/8,
with only the allowed stale `dist/` skip.

### Part R H-41 — alignment uses the real cluster base; join dedupe documented (2026-12-04)

```text
Task: H-41 — `--align auto` and `--align cluster` must test the volume's real
      cluster grid (L3/S-ALIGN), and the join-vs-join dedupe semantics must be
      documented (L5). §9 Q18 asked whether to use the real cluster base.
Change: src/scan.rs (aligned() calls is_cluster_boundary for auto and cluster;
        AlignMode::Cluster help text names the data area),
        src/cli.rs (--dedupe-hashes help states that identical B-06 joins are
        always collapsed), docs/REPORT.md §3.6/§3.7 (join dedupe semantics),
        tests/scan_integration.rs (new S-ALIGN regression test).
New tests: tests/scan_integration.rs —
        cluster_alignment_uses_the_fat_data_area_base.
```

**Before/after measurement.** The S-ALIGN image is a FAT32 volume made with
`mkfs.vfat -a -F 32 -s 8 -S 512 -f 2 -R 33`; its BPB data start is byte
**147,968**, which is 512 bytes past a 4,096-byte cluster boundary, and a
640×480 baseline JPEG sits at the true start of cluster 50 (byte **344,576**).
Before the fix `--align none` and `--align sector` carved **1** file each,
while `--align auto` and `--align cluster` carved **0**. After the fix all four
modes carve **1**. The `none` and `sector` output directories, carved bytes and
report rows are byte-identical between the pre-fix Q14 binary and this tree,
so default output is unchanged. The library regression uses the fixture FAT32
volume, whose data area starts at 9,728 (not cluster-aligned): it carves the
cluster-50 JPEG with `none`, `auto` and `cluster`. NTFS keeps the old grid
because its `data_start` equals the volume offset.

The L5 review note is semantics, not a defect: identical join-vs-join bytes are
always collapsed, while `--dedupe-hashes` additionally seeds the kept-file
hashes and therefore collapses a join that duplicates an earlier contiguous
carve. The flag help and REPORT now state that; no code changed.

The decision is D-92 in `docs/DECISIONS.md`; the report text is §3.6 and §3.7
of `docs/REPORT.md`. The full `scripts/gate.sh` run exits 0 (`GATE GREEN`): 246
tests, G9 55 options / 246 tests, status green, golden 8/8, with only the
allowed stale `dist/` skip.

### Part R H-42 — waiter-aware budget, indexed regions, compact warnings (2026-12-05)

```text
Task: H-42 — drop the reserve-side notify_all, make release safe with waiters
      of different sizes (P8), index the unreadable snapshot (P17), and measure
      the 62 k-output case before deciding how to bound retained state (P16).
Change: src/scan.rs (MemoryBudget waiter count and notify_all only while a
        waiter is parked; UnreadableIndex with a sorted snapshot and prefix-max
        binary search; Warning.count and aggregate_warnings; h42_tests),
        src/report.rs (stream the JSON report with BufWriter/to_writer_pretty
        into the atomic temporary file instead of to_vec_pretty),
        README.md (generated test count).
New tests: src/scan.rs — concurrent_reserve_and_release_terminates,
        release_wakes_a_fitting_waiter_not_only_the_largest,
        unreadable_index_handles_unsorted_overlapping_regions,
        warnings_aggregate_by_code_and_type_with_a_count.
```

**Before/after measurement.** The fixture is a 243 MiB raw image holding
62,169 633-byte JPEGs at 4 KiB strides, scanned with `--mode raw --no-fs
--types jpeg --min-size 1 --min-score 0 --threads 4`. Peak `VmHWM`:

| case | before (KiB) | after (KiB) |
|---|---:|---:|
| 1,500 outputs + JSON report | 18,776 | 17,728 |
| 62,169 outputs + JSON report | 638,396 | 542,540 |
| 62,169 outputs, no JSON report | 178,360 | 178,228 |

The pre-change tree was also insensitive to `--sync none` (635,812 KiB),
`--threads 1` (575,996 KiB) and `--max-memory 32M` (638,228 KiB), so the target
was retained state and the report's second full serialization buffer, not the
flush policy. The 62 k run has no warnings, so warning aggregation does not
change its peak; it bounds the separate skipped/truncated-candidate flood. The
no-report peak attributes the retained descriptors and scanner state
(≈174 MiB); `--max-candidates` remains the hard record bound. The new report's
`files[]` array is identical to the saved pre-change report (62,169 rows, zero
warnings), and the streaming writer reproduces that 79,589,404-byte report
byte-for-byte.

**Guard evidence.** With a temporary `notify_one` patch, the guard test fails
after the 10 s timeout ("only the 10-byte waiter fits after the 5-byte
release"); the patch was reverted and the test passes with `notify_all`. The
stress test runs 8 threads × 2,000 random reservations under a 256-byte cap
and checks that permits and waiters return to zero. The unreadable-index test
covers unsorted, overlapping and non-monotone-end regions; the warning test
pins the first-message/offset/size rule, `count: Some(n)` for duplicates and
the omitted `count` for a single warning.

**G8 evidence.** A same-machine A/B against the pre-H-42 Q14 binary (five
interleaved runs per scenario) measured `s9_4m` **0.917×** and `rand64m`
**1.046×** old→new; both are within the 10 % bound. The committed-baseline
runner is green (`s9_4m` 0.496×; `rand64m` 1.250× on this 4-vCPU host, the same
small absolute median and non-strict observation as H-41). `tests/memory_budget.rs`
is unchanged and its 4 tests pass.

The decision is D-93 in `docs/DECISIONS.md`; the report text is the retained
memory paragraph in §3.3 and §3.7 of `docs/REPORT.md`. The full
`scripts/gate.sh` run exits 0 (`GATE GREEN`): 250 tests, G9 55 options / 250
tests, status green, golden 8/8, perf green, with only the allowed stale
`dist/` skip.

### Part R H-44 — linear PDF validator paths, metered loops, byte-capped E01 cache (2026-12-05)

```text
Task: H-44 — measure P12 and P13a–g/P14 first, then fix only paths slower
      than 2.5× per doubling: PDF xref merging, `endobj`/`stream` token
      floods, repair catalog lookup and object streams, and the E01 chunk
      cache.
Change: src/signatures/mod.rs (WorkMeter, WorkExhausted, Need::WorkLimit and
        the metered analyze/validate entry points),
        src/signatures/pdf.rs (P13a HashSet + number→index lookup when xref
        sections are merged; P13d one first-` obj` search and `rfind` for the
        last; P13e precompute the last `endstream`),
        src/signatures/pdf_validate.rs (P13c sorted offsets and
        partition_point; P13g sorted offsets per object stream and a
        validation-wide StreamCache bounded by --max-validator-memory;
        ValidatorAbort), src/signatures/repair.rs (RepairError and meter
        plumbing), src/scan.rs (WorkCounter::meter/absorb; every repair,
        B-06 and validation call site now shares the candidate's
        --max-work-per-candidate budget; exhaustion is CARVEOUT WorkLimit,
        which becomes WORK_LIMIT), src/image/e01.rs (byte-capped cache
        insertion), README.md (generated test count).
New tests: tests/regress_h44.rs — pdf_decode_scale_is_linear,
        pdf_endobj_flood_is_linear, pdf_stream_flood_is_linear,
        million_token_pdf_flood_ends_inside_the_work_budget,
        pdf_corpus_need_notes_and_validity_match_the_pre_fix_baseline,
        pdf_corpus_and_10000_mutations_match_the_pre_fix_baseline (ignored
        release differential); src/image/e01.rs —
        cache_keeps_eight_32k_chunks, cache_retains_one_oversized_chunk,
        cache_evicts_a_large_chunk_before_a_small_one. The existing
        progressive-JPEG test gained only a Need::WorkLimit panic arm.
```

**Before/after measurements.** Release binary, one fixture per run, this
4-vCPU host, seconds. Only the paths whose doubling ratio exceeded 2.5 were
changed; P13b was not isolated by any fixture and is unchanged.

| path (C.6A shape) | N | before | after |
|---|---|---:|---:|
| P13a tiny stream objects, `--validate decode` | 32 k / 64 k / 128 k / 256 k | 0.425 / 1.511 / 6.275 / **27.898** | 0.047 / 0.087 / 0.159 / **0.300** |
| P13d `endobj` flood, default structure | 50 k / 100 k / 200 k / 400 k | 2.426 / 9.817 / 39.368 / **156.051** | 0.012 / 0.017 / 0.024 / **0.039** |
| P13e `stream` flood, default structure | 50 k / 100 k / 200 k / 400 k | 0.680 / 2.266 / 7.979 / **30.603** | 0.019 / 0.028 / 0.059 / **0.104** |
| P13c repair catalog lookup, `--repair --validate decode` | 8 k / 16 k / 32 k / 64 k | 0.036 / 0.107 / 0.345 / 1.308 | 0.016 / 0.027 / 0.041 / 0.077 |
| P13g object-stream lookup, `--validate decode` | 8 k / 16 k / 32 k / 64 k | 0.036 / 0.103 / 0.368 / 1.590 | 0.014 / 0.020 / 0.033 / 0.056 |

The accepted 256,000-object run is 0.300 s (≤ 2 s) and time(4N)/time(N) is
3.4–3.5; P13d/P13e at 400,000 are 0.039 / 0.104 s (≤ 2 s) with 4N/N ratios
3.3 and 5.5; P13c and P13g are 4.8 and 4.0. All are ≤ 6. P13f (512 / 1,024 /
2,048 xref entries) measured 0.238 / 0.560 / 0.994 s and P14 repeated JPEG
(50 / 100 / 200 candidates) 2.587 / 5.123 / 10.380 s and PNG (25 / 50 / 100)
0.308 / 0.563 / 1.163 s; every doubling is below 2.5×, so both were
documented and left unchanged.

**Work budget.** `WorkMeter` charges the analyzer token scans, validator
loops, decoded object-stream bytes and repair revalidation to the same
`--max-work-per-candidate` counter that already covered read retries.
A 1,000,000-token `endobj` PDF completes in **0.087 s** with the default
budget (stream flood: 0.239 s), and with `--max-work-per-candidate 4M` it ends
in **0.036 s** (stream: 0.025 s) with exit 3 and
`warning[WORK_LIMIT]: 1 candidate(s) exceeded --max-work-per-candidate
4194304 bytes`; the partial report has no file and is not
`nondeterministic_stop`. The test checks both the low-budget warning and that
the default budget still matches `bytes_scanned` to the image size.

**E01 cache.** The chunk cache is now capped at 256 KiB as well as eight
chunks; a chunk larger than the cap is retained alone. Real 32 KiB chunks
keep the historical working set and read shape: 64 MiB JPEG-filled image,
t1 2.586 → **2.543 s**, 4,168 KiB peak, 4,106 `pread64` calls / 134,245,377
bytes with p50/p90/max 32,772 bytes; t4 1.029 → **0.889 s**, 4,176 KiB (the
read count varies 7,834–7,950 with scheduling, unchanged from before). With
4 MiB chunks the cache no longer retains 8 × 4 MiB: t1 0.485 → **0.350 s**
and 57,656 → **24,860 KiB**; t1 with `--max-memory 16M` 57,540 → **24,820
KiB**; t4 with 16M 104,620 → **72,036 KiB**.

**Differential and fuzz evidence.** The temporary differential harness
canonicalised `Need`, notes, checks and validity over the ten Appendix-C PDFs
(both `at_limit` values), the A.5 PDFs and 10,000 seeded mutations. Pre-fix
and post-fix outputs are byte-identical: `cases=10020 bytes=9023050
digest=ba5431361965f1f7e9d8ed6dd146fcd23a5c957eb2a6daddb1afae7223f34cf5`.
The fast regression pins the corpus part as `1b454dc7…af63f5607`, and the
ignored release test pins the full 10,000-mutation digest. The PDF, JPEG and
PNG fuzz targets each ran 60 s with no crash (logs under
`bench/results/fuzz/`); the fuzz corpus is not committed. A dedicated
`scripts/perf_gate.py --lazare target/release/lazare` run measured `s9_4m`
**0.553×** and `rand64m` **0.971×** of the committed baselines, both inside
the 10 % bound. The final `gate.sh` run also reports `PERF GREEN` (`s9_4m`
0.511×; its non-strict `rand64m` line reads 1.445× on a 29 ms median, the same
tiny-median scheduling observation recorded for H-41/H-42).

The decision is D-94 in `docs/DECISIONS.md`; the report text is §3.4 of
`docs/REPORT.md`. The full `scripts/gate.sh` run exits 0 (`GATE GREEN`): 259
tests, G9 55 options / 259 tests, status green, golden 8/8, perf green, with
only the allowed stale `dist/` skip.

### Part R H-45 — hygiene: deny lints, analyze options, cleanup accounting and advisory casts (2026-12-06)

```text
Task: H-45 — close the review's hygiene items A1, A3, A4, A5, A9, A10, L4
      and L6 without changing scanner output: no threshold, score, emission
      rule, warning code or existing test.
Change: src/cli.rs, src/io.rs, src/util.rs, src/scan.rs (A4: module-level
        deny(indexing_slicing, unwrap_used, expect_used); production
        indexing/slicing replaced with get/get_mut/split_at_mut plus explicit
        invariant guards; audited test-only modules carry a targeted allow);
        one file per commit: bce18b8, d400731, fb56fdf, e6de7f7, with 20f6270
        rustfmt-only for io.rs; src/signatures/mod.rs (A5: AnalyzeOptions
        { at_limit, pdf_eof }, analyze(kind, data, options)); repair.rs (the
        single direct analyze call); src/signatures/pdf.rs (A9: remove the
        unused EofCandidate::marker_pos and its no-op); pdf_validate.rs (A9:
        _generation instead of `let _ = generation`); src/scan.rs (A1:
        join_progress_thread reports a printer-thread panic under --verbose;
        A3: discard_output_tmp counts stats.cleanup_failed and keeps the
        H-38 OUTPUT_CLEANUP_FAILED warning, plus a verbose count line; L4:
        document why a growth-reserve error is still authoritative and is
        not mapped to a skip); tests/work_budgets.rs (L6: new skipped-output
        count test); scripts/gate.sh (A10: advisory numeric-cast clippy step).
New tests: tests/work_budgets.rs —
        output_limit_reports_the_skipped_candidate_count.
```

**A4 audit.** The four modules named by the review now deny the same three
panics as `fs/`, `image/` and `signatures/`. Every production slice was
replaced by a checked form; the only new `allow` attributes are on the
already-existing test modules (`h39_tests`, `h38_tests`, `h42_tests`,
`io::tests`, `util::tests`), which build fixed fixtures. The `scan.rs`
conversion had 43 flagged sites: progress buffers, B-06 head/join buffers,
footer-carrier windows, the filler probe, nested suppression, the stream
writer and the output-part lookup all now use `get`/`get_mut` with the same
success path and an explicit invariant fallback. The A4 commits keep one
source file each. No clippy suppression was added to production code.

**A5 and A9.** `signatures::analyze` takes `AnalyzeOptions::new(at_limit,
pdf_eof)` instead of two positional scalars; the only direct caller (a repair
test) was updated. `EofCandidate::marker_pos` was never read, so the field and
its assignment were removed rather than kept alive by a no-op; the xref-stream
branch names its unused generation with `_generation`.

**A1 and A3.** The joined handles are the progress printers. A panic is now
reported through the existing debug channel (`--verbose`) instead of being
discarded, and the carriage-return clear still runs only when a printer thread
existed. `discard_output_tmp` remains the H-38 warning path; it also increments
`stats.cleanup_failed`, which is omitted from JSON while zero and stripped
from schema-1 reports as a v2 stat, so default reports and golden D0 are
byte-identical. A verbose run prints the failure count once after the write
stage.

**A10, L4 and L6.** The numeric-cast lints are enabled as an advisory gate
step (`-W cast_possible_truncation -W cast_sign_loss -W cast_possible_wrap`):
this tree reports **203** warnings, printed in the gate log but never gating,
because D-58 stage 2 is pre-Part-R cleanup and a blanket `allow` would hide the
signal. No cast was introduced by H-45. L4 is documented at
`grow_carve_buffer`: after the `next > budget.limit()` check the reserve can
only fail on the u64 accounting overflow the review described, and it stays an
authoritative error. L6 was refuted by both review runs, so production code is
unchanged; the new test pins the existing `skipped_output` value by asserting
that a one-file `--max-output` limit reports exactly two skipped candidates on
a three-candidate image.

**Acceptance.** `cargo clippy --all-targets --all-features --locked -- -D
warnings` and the H-22 `too_many_lines`/`too_many_arguments` step are clean.
`cargo test --all-features --locked` is **253 passed, 0 failed, 7 ignored**
(260 registered). The full `scripts/gate.sh` run exits 0 (`GATE GREEN`): 260
tests, G9 55 options / 260 tests, status green, golden D0 8/8, `PERF GREEN`,
and only the allowed stale `dist/` skip. The gate's non-strict `rand64m`
line reads 1.802× on a 0.054 s median against the frozen 0.030 s baseline;
the same tiny-median observation appears in H-41/H-42/H-44. A same-image A/B
against the pre-H-45 `fe2f765` release build measured **0.039 s → 0.037 s**
(median of seven alternating runs, **0.948×**), so H-45 introduced no
regression; `s9_4m` is 0.545× of its committed baseline. No existing test was
edited and no golden row changed.

The decision is D-95 in `docs/DECISIONS.md`.

### Part R — Q5, Q8, Q9, Q15 and Q17 answered (2026-12-06)

```text
Task: close the five §9 questions that remained open after H-45. Four confirm
      current behaviour or staging; Q8 also adds the opt-in flag to the VMDK
      refusal text.
Change: src/image/vmdk.rs (absolute-path and directory-escape refusals name
        --allow-external-extents); tests/regress_vmdk_safety.rs (new
        external_extent_refusal_names_the_flag; the existing H-13 tests are
        untouched); docs/DECISIONS.md (D-96), docs/REPORT.md §3.15,
        docs/PROGRESS.md, CHANGELOG.md.
New tests: tests/regress_vmdk_safety.rs —
        external_extent_refusal_names_the_flag.
Evidence: cargo test --all-features --locked --test regress_vmdk_safety ->
        5 passed, 0 failed (the new test checks both refusal messages).
Answers: Q5 keep metric definitions/thresholds/baseline frozen; Q8 keep VMDK
        external extents off and name the flag; Q9 record an Appendix-A
        mismatch and re-derive with ratios/counts; Q15 keep the bitmap
        `ignore` default until a real-tool VHD validates `honour`; Q17 warn,
        exit 3, read to the gap and add no zero-fill option.
Gate: cargo fmt --check and clippy -D warnings green; full gate green
        (261 registered tests: 254 passed, 7 ignored; G9 55 options / 261
        tests; status green; golden D0 8/8; PERF GREEN; only the allowed
        stale-dist skip).
```

No scanner output, score, threshold, baseline or existing test semantics
changed; the only product-visible change is the added flag name in the two
VMDK error messages. The decision is D-96 in `docs/DECISIONS.md`.

### CI verification — run 47734888640 at `224ce77` (2026-12-07)

Remote CI run `47734888640` completed **success (30/30 jobs)** on the pushed
`224ce77` tree. `test (windows-latest)` now executes Format, Clippy, Tests,
Documentation and Release build, all success, so the H-38 durability tests are
exercised on Windows (they were skipped when run `47730265442` stopped at the
unused-`PathBuf` clippy warning). `release gate (G0-G9)` passed with
`DIST OK version=0.0.4` for the binaries built from `7a7d575`; the Windows and
Linux packaged-binary smoke jobs and all 16 fuzz jobs also passed. The earlier
failure in `47730265442` was limited to those two causes, fixed in `7a7d575`
(Windows import) and `224ce77` (dist rebuild).

### H0 verification — `harness-30beaa3` (2026-11-28)

The external revision for `30beaa3` was copied verbatim to
`docs/harness-30beaa3.md` (2950 lines, SHA-256
`946b9b427f3660d7d7ec0136da51b95c72c69b56745814129e6c0ad591535f3b`);
the repository's root `harness.md` was not changed. `git diff --stat b5d1da5
30beaa3 -- src Cargo.toml Cargo.lock build.rs` is empty. The binary was built
from source with `CARGO_NET_OFFLINE=true cargo build --release --locked`
(rustc/cargo 1.100.0, SHA-256
`c090268e3dd073543377a00d1a71ccde7ed895f968964322947334b3a50a4b4c`); `dist/`
was deliberately **not** rebuilt and retains SHA-256
`e740b20d560ab782803770cc194a369c09e5da50c21c4c476886ec54ed8e5011`.
`tool_info.commit` reads `30beaa314e5c` because this build is at HEAD, not at
`b5d1da5`; the A.4 value differs for that reason only.

`cargo test --all-features --locked`: **190 passed, 0 failed** (unlike A.4,
`mkntfs` is installed here, so the five NTFS metadata tests actually ran).
`scripts/golden.py` → GOLDEN GREEN (all eight D0 rows); `check_status.py` →
STATUS GREEN; `bench/render_docs.py --check` → G9 GREEN (51 scan options and
190 tests match README); `scripts/repro_x08b.py` and `scripts/repro_x26.py`
PASS. `scripts/perf_gate.py` exits green but prints informational regression
ratios (`s9_4m` 1.455×, `rand64m` 2.657× against the committed baselines;
measured medians 0.571 s and 0.080 s with the repro running in parallel, and
0.571 s / 0.080 s solo). These are observations on this 4-vCPU host, not new
thresholds; no baseline or metric definition was changed.

`scripts/review_repro.py --assert --xfail scripts/repro_xfail.txt` with both
benchmark images: **34 scenarios, 1 failure, 2 SKIP, 0 XPASS**. The failure is
R5 (`fake-header flood performance`, 1.90 s under parallel compilation and
1.27 s on a solo re-run against the script's 1.0 s target). A.4 records the
same S9-4M scenario at 1.37 s on the harness host, so this is timing-only, not
a behavioural mismatch. §9 **Q9 was raised**; the user answered on
2026-11-28: record the deviation and continue, leaving every threshold and
`scripts/repro_xfail.txt` untouched.

```text
Task: H0 — baseline and safety net (external harness revision `30beaa3`)
Change: docs/harness-30beaa3.md; this progress record
New tests: none (verification only)
Gate: 190/190 tests; G7 golden green; G8 perf green with informational ratios;
      G9/docs green; repro 34/1 timing failure/2 SKIP/0 XPASS
Measurement: see the commands and values above; all numbers are from this host
Residual risk / next: Q9 is closed by the user's 2026-11-28 answer (timing
      deviation recorded, no threshold changed); Q13 was answered "yes" later
      on 2026-11-28 and is closed in the Q13 record below.
```

```text
Task: H-04 R1 — score validated repairs on repaired bytes [repo H-21]
Change: src/scan.rs (ScanOptions::score_repaired, RepairState::post_repair_score,
        deferred/re-applied score gate), src/cli.rs (--repair-rescore),
        tests/common/mod.rs (struct literal), tests/regress_repair_images.rs,
        docs/DECISIONS.md (D-79), README.md, CHANGELOG.md
New tests: low_pre_repair_score_is_recovered_with_opt_in_rescoring (red:
        unknown flag/exit 2 → green: one repaired row with Pillow-verified
        crop); low_pre_repair_score_keeps_the_default_drop (green before and
        after: unchanged default drop with BELOW_MIN_SCORE)
Gate: targeted regress_repair_images 12/12 green; combined H-04 gate below
Measurement: png_04 cut at 30 % (49,960 B, pre-repair score 40): default 0
        repaired rows + 1 BELOW_MIN_SCORE; --repair-rescore 1 verified crop
Residual risk / next: Q13 stayed open at this R1 step; the user answered "yes"
        later on 2026-11-28 (see the Q13 closure record), so the default now
        uses the repaired score. Golden D0 holds intact files only and was not
        re-frozen.
```

```text
Task: H-04 R2 — rebuilt PDFs with no readable page stay partial [repo H-21]
Change: src/signatures/pdf_validate.rs (repair-only page-tree walk and bounded
        /Kids reader), src/signatures/mod.rs (repair-only dispatch),
        src/signatures/repair.rs (use it for PDF), tests/repair_validation.rs,
        docs/DECISIONS.md (D-80), README.md, CHANGELOG.md
New tests: pdf_repair_with_no_readable_page_stays_partial (red: the old dispatch
        repaired the 1-page corpus cut; green: truncated/partial, bytes equal
        to the carved prefix), pdf_repair_with_a_readable_page_stays_repaired
        (control: 3-page corpus cut stays repaired with an ok page_tree check)
Gate: targeted repair_validation 7/7 green; combined H-04 gate below (the H0
        R5 timing deviation remains recorded under Q9)
Measurement: pdf_01 30 % cut = 47,655 B with `/Count 1` but its only
        `/Type /Page` object beyond the cut; pypdf sees 0 pages in the previous
        repaired output. Bounds: 64 page-tree nodes, 256 kids/node, depth 8.
Residual risk / next: nested nonstandard `/Kids` layouts are treated as
        unreadable on the repair path only; no default, threshold, report field
        or metric definition changed.
```

### H-04 combined gate record (2026-11-28)

`scripts/gate.sh` was run on the R1 + R2 tree (equivalent to `05c69a3` and
`3e62196`) after the release build. Every gate section ran: fmt, clippy,
194 tests, rustdoc, actionlint, cargo-deny/audit, MSRV 1.85, release build,
G9 (52 options / 194 tests), status, performance, coverage, all 16 fuzz targets,
repro X08b/X26, golden and the benchmark smoke. The only failure was the known
environmental R5 timing deviation: `1.05 s` against the unchanged `<= 1.0 s`
target, with 33 of 34 scenarios passing and 2 SKIPs. Per §9 Q9 this is recorded
without changing `scripts/repro_xfail.txt`, any threshold or any metric
definition; no new speed or resource claim is made. Full details:
`bench/results/h04_gate.txt`.

```text
Task: H-28 — count every reused FAT cluster [30beaa3 H-28]
Change: src/fs/fat32.rs (bounded whole-run FAT scan, count and per-run notes),
        tests/metadata.rs (new fixtures), docs/DECISIONS.md (D-81), README.md,
        docs/PROGRESS.md
New tests: fat_reused_cluster_at_index_1_middle_and_last_is_counted (red for
        JPEG/PNG/PDF at index 1, middle and last with overwritten_clusters=0),
        fat_end_of_chain_at_the_start_cluster_counts_as_overwritten (red:
        end-of-chain was treated as free), fat_multiple_foreign_runs_count_
        every_cluster_and_note_each_run (red: 0 instead of 5 and 3 notes)
Gate: red/green evidence bench/results/h28_fat_reuse.txt; fmt/clippy release
        build, G9 (197 tests), 197/197 tests, golden D0 and status green; perf
        gate green with informational s9_4m/rand64m environment regressions
Measurement: five foreign clusters in three runs now report
        overwritten_clusters=5 and three fat_cluster_reallocated notes; all
        reuse rows are `partial` with validity_reason=overwritten_clusters
Residual risk / next: the harness's h28_reuse_f11.py is not in this checkout;
        the three red/green tests reproduce its layouts locally. G7 golden D0
        and G8 must stay unchanged.
```

```text
Task: H-29 — visible NTFS SKIPs and synthetic MFT tests [30beaa3 H-29]
Change: build.rs (cargo:rustc-check-cfg and LAZARE_REQUIRE_MKNTFS opt-in),
        .github/workflows/ci.yml (install ntfs-3g, opt in on Linux in test,
        coverage and release-gate jobs), tests/metadata.rs (cfg on the five
        mkntfs tests plus three synthetic recovery tests), docs/DECISIONS.md
        (D-82), docs/PROGRESS.md
New tests: ntfs_synthetic_resident_record_recovers_bytes_everywhere,
        ntfs_synthetic_fragmented_record_round_trips_with_negative_delta,
        ntfs_synthetic_fixup_mismatch_is_skipped_without_a_panic — all run in
        the default test command on every platform
Gate: default tests/metadata.rs 23 passed / 5 visible ignored; opt-in
        LAZARE_REQUIRE_MKNTFS=1 28 passed / 0 ignored. Full validation:
        fmt/clippy default and with lazare_has_mkntfs, actionlint, release
        build, G9 (200 tests), 200/200 tests, golden D0 and status green; perf
        gate green with informational s9_4m/rand64m environment regressions.
        Evidence: bench/results/h29_ntfs_mkntfs.txt
Measurement: all five mkntfs fixtures passed locally here with ntfs-3g:
        resident, fragmented negative delta, unsupported attribute list,
        fixup mismatch, full deleted-record recovery. The n=10 Wilson claim
        remains [REPORTED]; this work does not enlarge that corpus.
Residual risk / next: a machine without LAZARE_REQUIRE_MKNTFS sees five SKIPs
        by design; CI sets the variable so a missing tool fails loudly. No
        production path, flag, default or report field changed; golden D0 and
        G8 are unchanged.
```

```text
Task: H-30 — document the PNG CRC-gate [30beaa3 H-30]
Change: src/cli.rs (--fragment-recovery help), README.md (flag table and
        bounded-fragment-recovery section), docs/PROGRESS.md
Behaviour: none. This completes the COULD remainder: the help and README now
        say that PNG chunk-CRC joins require both --fragment-recovery and
        --validate decode, and that --fragment-recovery alone does not join them.
Evidence: bench/results/h30_png_crc.txt (archived N=100 per gap kind, 200/200
        exact, 0 false verified, 0 control failures, ACCEPTANCE=PASS);
        bench/render_docs.py --check G9 GREEN (52 scan options, 200 tests)
Gate: fmt/clippy/build/docs/tests/golden/perf/status green; no threshold,
        flag, report field or default changed; golden D0 and G8 unchanged.
```

```text
Task: H-22 — A-10 limits: oversized functions and allow(too_many_arguments) [30beaa3]
Change: scripts/gate.sh (clippy size/argument gate); src/scan.rs (candidate-join
        and metadata-pass contexts, head-join attempt state);
        src/signatures/repair_image.rs (PNG/JPEG crop helpers); src/fs/fat32.rs,
        src/fs/ntfs.rs (deleted-entry decode/build helpers); src/cli.rs
        (free-stream and metadata pass helpers); src/signatures/pdf_validate.rs
        (xref-section collector); src/signatures/jpeg.rs (marker, boundary and
        band-statistic helpers); docs/PROGRESS.md, docs/REVIEW_RESPONSE.md
New tests: none; no test file was edited for H-22.
Evidence: red clippy gate had 8 too_many_lines findings and 2
        too_many_arguments allows (/tmp/opencode/h22-red-clippy.log);
        scripts/fn_len.py went from 12 raw findings to 0; grep finds no
        too_many_arguments allow in src/.
Gate: 195 passed + 5 mkntfs opt-in SKIPs (200 registered); fmt, clippy
        (all targets plus the new size/argument lint), rustdoc, status, G9 and
        golden green; full gate re-run after the docs edits.
Measurement: 220 golden D0 output hashes are byte-identical to the H-30
        baseline (/tmp/opencode/golden-h30-before.sha256 vs
        /tmp/opencode/golden-h22-after.sha256). G8 medians: s9_4m 0.566 s vs
        0.666 s (0.85×), rand64m 0.094 s vs 0.095 s (0.99×); both within 10 %.
        The informational committed-baseline regression lines are unchanged.
Residual risk / next: none; the frozen q1 B4 benchmark, dist binary, flags,
        thresholds and report schema were not touched at H-22 time.
```

```text
Task: R2-10 — rebuild prebuilt binaries after q1 freeze lifted [2026-11-28]
Change: dist/lazare-linux-x86_64, dist/lazare-windows-x86_64.exe,
        dist/SHA256SUMS, dist/README.md, docs/PROGRESS.md
Behaviour: none; both binaries are rebuilt from the unchanged H-22 source at
        98e7651384be and report tool_info.commit = 98e7651384be. No source,
        flag, threshold, report field or test was changed.
Evidence: CI run 46175814422 failed only at scripts/gate.sh line 134 with
        DIST STALE for the previous binary built from 6a7e8aacaf97; the user
        lifted the temporary q1 freeze after the benchmark ended.
Gate: CI=true scripts/check_dist.sh -> DIST OK (Linux and Windows);
        CI run 46177821490 at a7ea1a7 completed success (30/30 jobs, including
        release gate G0-G9).
Measurement: Linux SHA-256
        3f79897a533f0780acc038cd3fec818401e7397c870be93287dda33281d74fe4;
        Windows SHA-256
        b3f35c24bbfe3b6fa147d7f5595d2aeb22ea393f7857a6f22dc89d2415b3f89e.
        G8: s9_4m 0.661s (1.687x committed baseline), rand64m 0.093s
        (3.110x); both PASS the gate with the informational Q9 regression
        lines retained.
Residual risk / next: the archived q1 results still reference the earlier
        frozen binary hash; no q1 cell was re-run or edited.
```

```text
Task: §9 Q13 — score validated repairs by default [H-04 R1, D-79]
Change: src/scan.rs (score_repaired defaults true), src/cli.rs
        (--no-repair-rescore opt-out; --repair-rescore kept as a compatibility
        no-op), tests/regress_repair_images.rs, README.md, CHANGELOG.md,
        docs/DECISIONS.md, docs/PROGRESS.md
Behaviour: with --repair, the default --min-score gate now uses the rebuilt
        bytes' score when a repair validates, or the carved-prefix score when
        it does not. --min-score stays 50; analysis.score, report/CSV fields
        and the repair validation proof are unchanged.
Evidence: red /tmp/opencode/q13-red.log (default test: 0 files; opt-out test:
        unknown --no-repair-rescore, 2 failures) -> green
        /tmp/opencode/q13-green.log (3/3 targeted tests).
Gate: fmt, clippy (all targets + size/argument limits), 201 registered tests
        (196 passed + 5 mkntfs opt-in SKIPs), rustdoc, actionlint, deny/audit,
        MSRV, release build, 16x60s fuzz smoke, status and G9 (53 flags / 201
        tests) green. The local full gate stopped at line 109 only because R5
        fake-header timing was 1.08s against the unchanged <= 1.0s target
        (solo reruns 1.19s / 1.28s); per the user's Q9 answer this is recorded
        and no threshold or scripts/repro_xfail.txt entry was changed. All
        sections after that line were re-run manually and are green: X08b/X26,
        golden, benchmark smoke and CI=true check_dist (/tmp/opencode/
        q13-gate-remainder.log). Remote CI run 46183092265 at dbed378 completed
        success with 30/30 jobs, including release gate G0-G9.
Measurement: png_04 cut at 30 % now yields one Pillow-verified repaired crop
        under the default --min-score 50; --no-repair-rescore still reports
        BELOW_MIN_SCORE and writes 0 files. Golden D0 is byte-identical to the
        H-22 baseline (220/220 output hashes). G8 source binary: s9_4m 0.657s
        (1.676x committed baseline), rand64m 0.072s (2.387x); shipped dist:
        0.650s (1.657x) and 0.084s (2.809x). All PASS with Q9 informational
        regression lines retained.
Residual risk / next: the pre-Q13 default-drop test was adapted to the new
        explicit opt-out; its assertions were not loosened. q1 did not use
        --repair, so no archived benchmark cell was re-run or edited. Q13 is
        closed after the green 30/30 CI run.
```

### H0 verification — `harness-5885162` (2026-11-26)

The external harness revision for `5885162` was copied verbatim to
`docs/harness-5885162.md`; the repository's root `harness.md` was not changed.
The baseline binary was rebuilt from `5885162` with
`cargo build --release --locked` (cargo/rustc 1.100.0). `cargo test --all-features
--locked` reports 148 tests; `scripts/review_repro.py --assert --xfail
scripts/repro_xfail.txt` reports 34 scenarios, 0 failures, 5 SKIP, 0 XPASS
(exit 0). The harness records 6 SKIP on its machine; the difference here is
environmental (`mkfs.vfat`/`mkntfs` are installed, `qemu-img` and two tools are
not), not a qualitative mismatch, so §9 Q9 is not raised. `scripts/golden.py`
→ `GOLDEN GREEN`; `scripts/perf_gate.py` → `PERF GREEN` (it prints an
informational `rand64m` 2.096× line against the committed 0.030 s single-run
baseline while staying inside the configured gate). `scripts/check_status.py`
→ `STATUS GREEN`; `bench/render_docs.py --check` → 49 scan options / 148 tests
match README. The previously recorded CI run `45749776522` remains green
(27/27); no new CI claim is made here.

```text
Task: H0 — baseline and safety net (external harness revision `5885162`)
Change: docs/harness-5885162.md; this progress record
New tests: none (verification only)
Gate: green for G2/G7/G8/G9 as recorded above; full gate re-run after each
      implementation item
Measurement: 148 tests, repro 34/0/5 SKIP/0 XPASS, golden green, perf green
Residual risk / next: H-04 item 0 (structure-mode JPEG repair label), then the
      Q12 crop implementation; Part T starts only when H1-H4 are green.
```

```text
Task: H-04 item 0 — no `repaired` label from a structural proof [repo H-21]
Change: src/signatures/repair.rs, src/scan.rs, docs/DECISIONS.md (D-72),
        docs/REPORT.md, CHANGELOG.md
New tests: jpeg_mid_stream_repair_structure_mode_stays_partial (red before /
        green after: yes; 30/60/90 % cuts of bench/corpus JPEG)
Gate: green for targeted repair tests; full gate pending end-of-phase
Measurement: before: 60 % cut = `repaired`/`repaired`, 116,427 B; after:
        `truncated`/`partial`, 116,425 B, bytes unchanged.
Residual risk / next: Q12 crop recovery was still unimplemented at this point;
        the following block records its implementation and the Pillow oracle.
```

```text
Task: H-04 items 1-7 — validated crop recovery for PNG/JPEG (Q12 target)
Change: src/signatures/repair_image.rs, src/signatures/repair.rs, src/scan.rs,
        src/report.rs, docs/report.schema.json, src/cli.rs, README.md,
        docs/REPORT.md, docs/DECISIONS.md (D-73), docs/PROGRESS.md,
        CHANGELOG.md, scripts/repair_ref.py (Appendix C.3 reference)
New tests: tests/regress_repair_images.rs (10 tests; >= 3 corpus files per
        format at 30/60/90 %, both validation modes, first-IDAT-boundary cut,
        padding after the cut, unsupported variants, intact controls);
        tests/repair_validation.rs updated to the no-invented-rows oracle.
Gate: targeted tests green (5 repair_validation + 10 regress_repair_images);
      full CI-env gate green locally (GATE GREEN) and remotely at `7d5c47a`
      (run `45929051498`, 27/27 jobs success).
Measurement: PNG png_02 = 180/359/539 of 600 rows; JPEG jpeg_01 = 8/17/27
      of 30 MCU rows at 30/60/90 %, identical in --validate structure and
      decode. Interlaced PNG and progressive JPEG stay truncated/partial.
      Pillow verify()+load() and top-row comparison pass; 4 KiB zero padding
      is trimmed before repair and does not add rows. Reference script exits
      0 with the same row counts. A full corpus sweep matches the reference's
      9/10 PNG and 8/10 JPEG repairable files at all three cuts.
Decision: D-73 keeps crop-to-recovered-rows behind the existing --repair flag;
      the user confirmed Q12 on 2026-11-27, closing it.
Residual risk / next: none. Q12 was confirmed by the user on 2026-11-27, the
      full gate and remote CI are green, and H-09 remains accepted as documented;
      Part T can start.
```

### Part T H-27 — free-space stream (new capability, 2026-11-27)

```text
Task: Part T H-27 — join free clusters across allocated islands (opt-in)
Commit: fa848e4 (implementation), evidence regenerated from this tree.
Change: src/image/free_stream.rs, src/cli.rs, src/scan.rs, src/io.rs,
        src/util.rs, docs/report.schema.json, docs/REPORT.md, CHANGELOG.md,
        README.md, fuzz/fuzz_targets/free_stream.rs, fuzz/Cargo.toml,
        scripts/fuzz.sh, .github/workflows/ci.yml,
        scripts/part_t/h27_free_stream.py
New tests: tests/free_stream.rs (live island exact + physical fragment
        property, dead island no false verified, default flag absent);
        fuzz target `free_stream` keeps the extents/offset translator panic-free.
Gate: targeted tests green (3/3); local full CI-env gate green; remote run
        `45935128607` failed only at `check_dist.sh` because the packaged
        binaries still came from `b834146c38d5`; after the dist rebuild,
        `45936082042` completed 28/28 green, including the new `free_stream`
        fuzz target.
Measurement: 80 live-island trials (40 JPEG + 40 PNG) exact 80/80, Wilson 95%
        [0.954, 1.000]; 80 dead-island trials with 0 false `verified`;
        recorded in bench/results/h27_free_stream.txt from the fa848e4 tree.
Decision: D-74 records that H-27 is a complement to B-06/H-30/H-32, uses one
        volume only, and never claims recovery when a dead island is present.
Residual risk / next: only ascending-LBA fragments are supported; the second
        pass costs one extra read of free space and is opt-in. H-28 follows.
```

### Part T H-28/H-29 — deleted filesystem metadata (new capability, 2026-11-27)

```text
Task: Part T H-28/H-29 — opt-in deleted FAT32 directory-entry and NTFS MFT
      recovery (B-01, FAT32/NTFS only)
Commit: a757ef1 (implementation); acceptance evidence regenerated from this tree.
Change: src/cli.rs, src/scan.rs, src/fs/{mod,fat32,ntfs}.rs, src/report.rs,
        docs/report.schema.json, docs/REPORT.md, docs/DECISIONS.md (D-75),
        CHANGELOG.md, README.md, fuzz/Cargo.toml, fuzz/fuzz_targets/fat32_dir.rs,
        fuzz/fuzz_targets/ntfs_deleted_mft.rs, scripts/fuzz.sh, CI,
        scripts/part_t/h28_h29_metadata.py
New tests: tests/metadata.rs (22 tests): exact SHA/size for deleted FAT
        JPEG/PNG/PDF, original-name LFN checksum binding including deleted and
        out-of-order slots, bad-checksum name drop, deleted file in a live
        subdirectory, reallocated cluster, corrupt directory, resident and
        negative-delta fragmented NTFS records, fixup mismatch, unsupported
        attributes, a real mkntfs deleted record, CLI rejection paths, filters,
        bounds, manifest coverage and unchanged default output. The five
        mkntfs-dependent tests fail loudly if the tool is missing on Linux and
        are explicitly `#[ignore]`d with a visible reason on Windows/macOS;
        neither case counts as a silent pass. Both new fuzz targets compile
        under nightly cargo-fuzz.
Gate: cargo fmt --all -- --check, git diff --check, clippy -D warnings and
      cargo test --all-features --locked --no-fail-fast green (185 tests,
      0 failed; metadata 22/22); nightly fuzz checks green. The full local
      `scripts/gate.sh` returned GATE GREEN (G5/G7/G8/G9, 16 fuzz smokers,
      review repro, golden and perf; only the expected stale `dist/` check was
      skipped outside CI). Remote CI run `45944059648` first failed only on a
      stale `dist/` plus five mkntfs-dependent tests on Windows/macOS; after
      the visible non-Linux `#[ignore]` fix (commit `b4eaf66`) and the `dist/`
      rebuild, run `45945194205` completed success (30/30).
Measurement: bench/results/h28_h29_metadata.txt records 100/100 exact FAT32
        trials (JPEG 33/33, PNG 23/23, PDF 44/44), Wilson 95% [0.963, 1.000],
        and 10/10 exact mkntfs NTFS trials, Wilson 95% [0.722, 1.000]. No
        default scan is counted; metadata fields stay additive and omitted
        without --metadata.
Decision: D-75 records that metadata is evidence only, never a `verified`
        shortcut, and that all normal filters and work bounds apply.
Residual risk / next: FAT chains are assumed contiguous and NTFS
        `$ATTRIBUTE_LIST`/extension/compressed/encrypted records are unsupported;
        B-01 is PARTIAL for FAT32/NTFS only. Packaged `dist/` binaries were
        rebuilt from `b4eaf66` (`bench/results/h28_h29_dist_rebuild.txt`).
        H-30 follows.
```

### Part T H-30 — PNG chunk-CRC bifragment joins (new capability, 2026-11-27)

```text
Task: Part T H-30 — opt-in PNG chunk-CRC oracle for --fragment-recovery
Commit: c058ba4 (implementation and documentation); the acceptance fixture
        fix and its red baseline are already recorded in bc1cf59.
Change: src/scan.rs, src/signatures/png.rs, src/cli.rs, src/report.rs,
        docs/report.schema.json, docs/REPORT.md, docs/DECISIONS.md (D-77),
        CHANGELOG.md, README.md, fuzz/fuzz_targets/fuzz_fragment_join.rs,
        tests/cli_contract.rs, tests/fragment_recovery.rs; the acceptance
        script scripts/part_t/h30_png_crc.py was fixed in bc1cf59.
New tests: tests/fragment_recovery.rs (11 tests total): interior gaps filled
        with random data or another PNG's bytes, at least three PNG colour
        types, intact/missing-tail/header-gap/live-unallocated controls, and
        ambiguity coverage. The existing fuzz_fragment_join target now calls
        fuzz_png_crc_oracle(); tests/cli_contract.rs checks the additive JSON
        schema fields. Default, golden and CSV output are unchanged.
Gate: cargo fmt, clippy --all-targets -- -D warnings, targeted
      fragment_recovery 11/11 and the full scripts/gate.sh all green before
      the implementation commit (GATE GREEN, G9 = 190 tests); source and
      acceptance commits are pushed, the packaged dist/ binaries are rebuilt
      and `CI=true scripts/check_dist.sh` is DIST OK; remote CI run
      `45955915197` at the dist commit completed success (30/30), and the
      final docs-only confirmation `45962680798` completed success (30/30).
Measurement: bench/results/h30_png_crc.txt, regenerated from the clean c058ba4
        release binary, records 100/100 exact joins for each of the random-gap
        and other-PNG-interior-gap kinds, Wilson 95% [0.963, 1.000] for both,
        0 false `verified`, 0 control failures and mean 0.088–0.090 s per scan
        under --frag-time-limit 5000. The corpus manifest SHA-256 is
        5d65badcbf7393096e540eae1777e77f0f52861cff1bde68386628292ad7eb54;
        the file is included in EVIDENCE.sha256.
Decision: D-77 records a bounded exception to D-71: the CRC-32 proposes
        candidates only, deep decode validation is authoritative, a unique
        (cut, gap) remains `verified` with additive `join` provenance, and
        multiple solutions are one `suspect` row with `join_alternatives[]`
        and validity_reason `ambiguous_png_crc_join`.
Residual risk / next: the assumption remains two forward, cluster-aligned
        fragments with the head cut inside a PNG chunk; breaks on chunk
        boundaries keep the earlier header-walk behaviour. Other formats,
        backwards fragments and metadata joins are not covered. The packaged
        dist/ binaries were rebuilt in bench/results/h30_dist_rebuild.txt;
        H-31/H-32 remain deferred.
```

### Part T H-31/H-32 — prototype deferral (new capability, 2026-11-27)

```text
Task: review archived H-31 PDF xref and H-32 JPEG seam prototypes before any
      production promotion.
Change: none in production source; D-76 records the deferral.
Measurement: H-31 recovered 100/100 random-gap trials (Wilson lower 0.963) but
      only 39/100 other-PDF-interior trials (Wilson 95% [0.300, 0.488]) with
      61 false accepts. H-32's X1 prefilter was 572/572 on baseline JPEG
      clusters but 0/2293 PNG, 0/2047 random and 0/255 zero clusters; the join
      experiment recovered 12/100 random-gap trials (Wilson 95% [0.070, 0.198],
      19 false accepts) and 0/100 other-JPEG-interior trials (Wilson 95%
      [0.000, 0.037], 22 false accepts). Evidence is archived in
      bench/results/h31_pdf_xref_prototype.txt,
      bench/results/h32_jpeg_join_experiment.txt and part_t_prototypes.txt.
Decision: D-76 — neither prototype authorizes a production join method. Xref
      offsets are not unique against another PDF's interior and seam continuity
      is unreliable for JPEG. Promotion needs a new accepted experiment with n,
      Wilson bounds and zero false `verified` results for each gap kind.
Residual risk / next: H-31 and H-32 remain experimental records only; H-30 is
      the next production item.
```

### Part T H-33 — exFAT/FAT12/16 and ZIP/OOXML coverage (design only, 2026-11-27)

```text
Task: review the external H-33 coverage proposal (guide B-03 and B-10) and decide
      whether any production promotion is authorized.
Commit: none in production source; this docs-only record adds D-78.
Change: docs/PROGRESS.md and docs/DECISIONS.md only. No parser, CLI flag, report
        field, fuzz target, fixture or dist rebuild was added.
New tests: none. The item remains [NOT PROTOTYPED] exactly as in external
       harness §7.4; no fixture image, ZIP/OOXML corpus or red test was run.
Measurement: none claimed. B-03/B-10 stay unimplemented; no exFAT, FAT12/16,
       ZIP or OOXML recall number is reported. The external design sketch
       (exFAT boot region/allocation bitmap/entry sets, 12-bit FAT entries,
       ZIP local headers + EOCD with per-entry CRC-32, independent `zipfile`
       validation and decompression caps) is retained only for a future
       accepted experiment.
Decision: D-78 — H-33 stays prototype/design-only. Promotion needs per-filesystem
       fixture images with a deleted JPEG carved exactly, `regions[]` tiling, no
       FAT32/NTFS or golden D0 regression, plus an independent OOXML content-type
       check and ZIP-bomb caps.
Residual risk / next: no real exFAT/FAT12/16 volume, ZIP/OOXML corpus, or ZIP-bomb
       control was measured here; Phase H5 closes without this capability.
```

### H0 preparation — `harness-2d26829` (2026-11-25, in progress)

```text
Task: H0 — baseline and safety net (docs/harness-2d26829.md §5)
Change: docs/harness-2d26829.md (copy of the supplied harness); scripts/fn_len.py
        (Appendix C.2); tests/fixtures/fixtures.py (Appendix C.1)
New tests: none yet; both new Python files pass py_compile; fixture builders
        are not executed yet because the frozen B4 benchmark is still running.
Gate: PENDING-BENCH (CPU-heavy build/test/A.2 re-measurement deferred until B4
        finishes; no heavy work is run concurrently with the benchmark).
Measurement: scripts/fn_len.py src --limit 120 → exactly the 4 expected raw-line
        findings (136/134/129/125), exit 1 as documented in A.2 / H-22.
        git rev-parse HEAD = 2d26829daff36e3c371c7a78b9865f68db2ba57a,
        Cargo.toml version = 0.0.4, dist SHA-256 unchanged.
Residual risk / next: after B4, run cargo build/test/clippy, scripts/review_repro.py
        --assert --xfail, and the A.2 scenario checks; any qualitative mismatch
        triggers §9 Q9 (STOP-AND-ASK). Verify (do not re-freeze) golden/perf baselines.
```

The benchmark freeze was honoured at H0 time: only source/docs were added;
`dist/` and the frozen benchmark binary were not rebuilt or modified. The
temporary q1 benchmark later ended and the freeze was lifted by the user on
2026-11-28; see the R2-10 rebuild record above.

```text
Task: H-01 — validity model, honest labels, missing report fields [repo H-16]
Change: build.rs, src/cli.rs, src/scan.rs, src/report.rs, docs/report.schema.json,
        README.md, docs/REPORT.md, CHANGELOG.md
New tests: verbose_prints_each_carved_file_exactly_once,
        verified_only_withholds_structural_results; schema/field assertions
        extended in emitted_report_matches_the_published_schema. Red before /
        green after: pending (cannot run cargo while the frozen B4 benchmark is
        still measuring tool timings).
Gate: PENDING-BENCH (cargo fmt/clippy/test and G9 doc check deferred).
Measurement: no runtime measurement yet; source-only change. Expected JSON shape
        now includes validity_reason/tail_trimmed_bytes/aligned/nested_in/
        sha256_output/tool_info.rustc.
Residual risk / next: after B4, run the full gate and the A.2 S-CONTROL check;
        confirm the D0 golden output files are byte-identical (report/console
        changes only) and that --verbose output has one [+] line per file.
```

```text
Task: H-02 — PNG CRC errors must not be complete/decoded/verified [repo H-17]
Change: src/scan.rs, docs/REPORT.md, CHANGELOG.md
New tests: png_three_bad_crc_decode_is_not_silent (red: silent low-score drop).
        The three-bad-IDAT fixture is built in-process from the deterministic
        1x1 PNG; it pins the warning mechanism, not the §9 Q3 emission policy.
Gate: PENDING-BENCH (cargo fmt/clippy/test deferred while B4 measures timings).
Measurement: none yet; source-only change. BELOW_MIN_SCORE is intentionally
        absent from Warning::incomplete(), so exit codes and --min-score
        semantics stay unchanged.
Residual risk / next: after B4 run cargo test (including the new red test) and
        re-check the A.2 S-PNGCRC rows; if Q3 later exempts suspect files from
        --min-score, update this test together with that decision.
```

```text
Task: H-04 — --repair labels unreadable files repaired [repo H-21]
Change: src/cli.rs (--help), README.md, docs/REPORT.md, docs/DECISIONS.md
        (D-68), CHANGELOG.md
New tests: mid_stream_png_and_jpeg_repair_stays_partial (S-REPAIR-style 60 %
        PNG/JPEG rows; repaired=false, validity=partial, bytes unchanged).
Gate: PENDING-BENCH (cargo test/gate deferred while B4 measures timings).
Decision: §9 Q11 answered by the user on 2026-11-25 — document all three
        formats (PDF, PNG, JPEG) as supported footer repairs, not PDF-only.
        Footer-only PNG/JPEG repairs already revalidate (existing green test).
Measurement: none yet; docs and tests only. No score, threshold, output byte
        or benchmark value changed.
Residual risk / next: after B4 run cargo test and re-check the A.2 S-REPAIR
        rows (PDF repaired, PNG/JPEG partial) as regression guards.
```

```text
Task: H-17 — B-06 precision/recall decision and hostile budget check
Change: src/cli.rs (--help), README.md (generated flag table and B-06 prose),
        docs/DECISIONS.md (D-53 qualification, D-71), docs/harness-2d26829.md
        (A.2 S-B06 closure note), CHANGELOG.md, tests/fragment_recovery.rs
New tests: h17_fragment_limits_bind_on_a_hostile_layout (64 distinct
        truncated heads and valid footers on FAT32; cap=1 ⇒
        FRAGMENT_CANDIDATE_LIMIT, 1 ns time limit ⇒ FRAGMENT_TIME_LIMIT and
        nondeterministic_stop, raised limits ⇒ no FRAGMENT_* warning).
        scripts/h17_gap_matrix.py regenerates the S-B06 fixture into
        bench/results/h17_gap_matrix.json with exact recall, Wilson 95%
        intervals, spliced-stitch count and wall time per gap class.
Decision: precision over recall. Supported gaps are filler (zeros, <=8
        distinct bytes, or repeated period <=32) and an embedded file header
        at the gap start; random/high-entropy gaps are not joined. No stitch
        is verified without deep validation. Q4 remains answered: both
        FRAGMENT_* warnings are incomplete and exit 3.
Gate: GREEN (fmt, clippy -D warnings, 147 tests, rustdoc -D warnings,
        34 repro scenarios/0 failures/5 SKIPs/0 XPASS, G9 and status). G7
        golden output byte-identical; G8 PERF GREEN with rand64m 1.051x.
Measurement: h17_gap_matrix.json regenerated from the final release binary:
        zeros 3/3 exact, random 0/3, embedded-header 2/3, zero splices,
        no FRAGMENT_* warnings. The A.2 row stays as the historical 2d26829
        observation; the generated matrix is the current evidence.
Residual risk / next: none for this item; do not treat this row as a recall
        target change or re-enable B-06 by default.
```

```text
Task: H-23 — Documentation honesty residual
Change: bench/render_docs.py (new generated README test-count block derived
        from `cargo test --all-features --locked -- --list`), README.md,
        docs/PROGRESS.md, docs/REVIEW_RESPONSE.md, docs/VALIDATION.md,
        docs/harness-2d26829.md (A.2 S-QUALITY closure note), CHANGELOG.md
New tests: none; G9 now checks both the 49-option flag table and the generated
        test count/breakdown, so a stale number fails the gate. The missing
        `/tmp/opencode/gate_repro_temp.log`, `gate_release_030.log` and
        `release_x23_repro.log` are explicitly marked **not archived** in
        docs/VALIDATION.md rather than presented as available evidence.
Gate: GREEN (`bench/render_docs.py --check` reports 49 scan options and 147
        tests; `scripts/check_status.py` and `RUSTDOCFLAGS="-D warnings"
        cargo doc --no-deps --locked` are green; full Rust/repro/golden/perf
        gate is green after H-22).
Measurement: G9 reported 49 scan options and 147 registered tests when the
        generated block was rewritten. Historical 134-test rows are labelled
        historical or replaced by a pointer to the generated block.
Residual risk / next: none for this item; do not re-add hand-typed test counts
        to README or status rows.
```

```text
Task: H-22 — A-10 argument-count residual (last item)
Change: src/fs/mod.rs (RegionPlanSpec), src/cli.rs (abort-report spec and
        region call sites), src/scan.rs (CandidateScanCtx, report/repair/
        finalize/stitch/B-06/output stage structs plus two A-10 helper
        extractions), src/signatures/pdf.rs (complete_analysis),
        docs/DECISIONS.md (D-58 closure), docs/harness-2d26829.md,
        docs/PROGRESS.md, CHANGELOG.md
New tests: none; no test file was edited for H-22.
Gate: GREEN (cargo fmt --all -- --check, cargo clippy --all-targets
        --all-features --locked -- -D warnings, cargo clippy --lib --
        -W clippy::too_many_lines: 0 findings, 147 tests, rustdoc -D warnings,
        34 repro scenarios/0 failures/5 SKIPs/0 XPASS, G9, status).
Measurement: `grep -R '#[allow(clippy::too_many_arguments)]' src/` finds no
        matches. `scripts/fn_len.py` is informational: 3 raw-line findings
        (jpeg content_continuity_check, pdf_validate validate, jpeg analyze),
        down from 5 at committed HEAD; clippy's code-line metric is the gate
        of record. G7 golden output is byte-identical to
        target/h22-golden-before.log. G8 `rand64m` median 0.032 s = 1.051x
        committed baseline (the earlier 1.330x xfail no longer reproduces).
Residual risk / next: none; this closes the harness round. Frozen benchmark
        artifacts, dist/ and the frozen binary were not touched.
```

```text
Task: H-25 — Truncated-file end (harness-2d26829; distinct from repo H-25)
Change: src/scan.rs, src/signatures/{jpeg,png,pdf,mod}.rs,
        docs/report.schema.json, docs/DECISIONS.md (D-70),
        README.md (G9 generated flag table)
New tests: tests/regress_tail_padding.rs (9 fixtures = 3 per format,
        10 cut fractions, {zeros, 0xFF, seeded random, ASCII} ×
        {4 KiB, 1 MiB}, plus 48 MiB JPEG FF padding, neighbour recovery,
        oversized warning/exit 3, complete-file control), and
        tests/properties.rs::truncated_carve_end_is_bounded_for_random_cut_and_padding
        (512 proptest cases) + png_prefix_analysis_respects_the_decode_budget.
Change details: incomplete candidates end at the last verified byte. JPEG
        truncates at the first invalid continuation after SOF: between entropy
        scans a real DHT/DQT/DNL/DRI/SOS marker is accepted only with a
        structurally valid payload, while a random `FF xx` ends the file; a
        trailing FF run is never entropy data. PNG stops at the last IDAT byte
        whose inflated scanline has a valid filter byte; the inflater is fed in
        64-byte pieces so zlib lookahead cannot be mistaken for verified data.
        PDF stops after the last complete top-level object (one line
        terminator) or the bounded Flate/DCTDecode prefix of an open stream,
        never at the buffer end. A generic O(tail) trim removes trailing zeros
        and FF runs ≥512 B. `tail_trimmed_bytes` records the removed bytes.
        TRUNCATED_TOO_LARGE now warns with code/type/offset/size and counts
        toward exit 3; the stat is retained.
Gate: cargo fmt --all -- --check, cargo check --all-targets --locked,
        cargo clippy --all-targets --all-features --locked -- -D warnings,
        cargo test --all-features --locked and cargo build --release --locked
        are green (all tests, including the new 512-case property and 5 tail
        tests). Post-commit `review_repro.py --assert --xfail` is 34 scenarios,
        0 failures, 5 SKIPs, 0 XPASS. `scripts/golden.py` is GOLDEN GREEN,
        `scripts/perf_gate.py` is PERF GREEN (the earlier rand64m regression
        no longer reproduces; final H-22 rebuild measured 1.051x), and
        `bench/render_docs.py --check` plus `scripts/check_status.py` are green.
Measurement: no benchmark artifact or frozen binary changed. Appendix A.2
        S-TAIL on the frozen corpus with fresh output dirs: JPEG zeros/random/
        FF = 212,468 / 212,892 / 212,468 B (cut 212,468); PNG = 839,272 /
        839,609 / 839,272 B (cut 839,272); PDF = 374,172 / 374,596 / 374,172 B
        (cut 374,172); 48 MiB JPEG rows and S-TAIL-NEIGH with 0/4,096-byte gaps
        all within bounds and both files recovered. Focused matrix: 5 tests
        pass; property suite: 7 tests pass with 512 cases.
A.2 regression guard: `review_repro.py` X14 initially showed
        `sha256_original=None` because the conservative PDF end cut off the
        zero fill before the generic trimmer could reproduce the exact S-REPAIR
        prefix. Long zero/FF fill tails are now left to the generic O(tail)
        trimmer; random/text padding still uses the conservative structural
        end. `review_repro.py --assert --xfail` is back to 34 scenarios,
        0 failures, 5 SKIPs, 0 XPASS.
Residual risk / next: ASCII/random padding is bounded by the structural end,
        not by a content hash; a cut inside a PDF stream with an unknown filter
        keeps only the last complete object. The frozen A.2 table now passes;
        continue with H-17/Q4, H-23 and H-22 re-checks and the benchmark report
        finalisation.
```

```text
Task: H-09 reopen — JPEG deep validation (external /home/kali/harness.md; repo H-18)
Change: scripts/jpeg_splice_property.py (--assert-max-rate),
        tests/jpeg_unsupported_validation.rs,
        tests/fixtures/jpeg_progressive_160x120.jpg,
        docs/baseline/jpeg_splice_h09_reopen.txt,
        docs/harness-2d26829.md (H-09 closure notes), docs/PROGRESS.md,
        docs/REVIEW_RESPONSE.md, docs/DECISIONS.md, CHANGELOG.md,
        README.md (generated test count)
New tests: progressive_jpeg_is_unsupported_not_decoded — an SOF2 fixture is
        `validation=unverified`, `validity=structural`, with note
        "JPEG strict scan unsupported for this variant; content not checked".
Gate: green (cargo fmt --all -- --check, cargo clippy --all-targets
        --all-features --locked -- -D warnings, cargo test --all-features
        --locked, scripts/review_repro.py --lazare target/release/lazare
        --assert --xfail scripts/repro_xfail.txt, scripts/golden.py,
        scripts/perf_gate.py, G9 and status).
Measurement: 4,000-pair deterministic eval on the dev release build accepted
        3/4,000 splices: rate 0.0008, Wilson 95% [0.0003, 0.0022]. The external
        harness criterion is the point estimate <= 0.1%, so the assertion
        command exits 0. The three residuals remain gradient_noise
        low-contrast/flat boundary splices (cases 940, 1131, 2006).
Residual risk / next: repo H-18/R2-03/D-67 uses the stricter Wilson upper
        bound <= 0.1%; upper 0.0022 still fails it, so repo H-18 remains
        PARTIAL. No default validation, threshold, score, benchmark figure or
        frozen artifact changed.
```

### Gate at time of writing — **GATE GREEN (2026-11-20, historical)**

```text
cargo fmt --all -- --check                          OK
cargo clippy --all-targets --all-features -- -D warnings   OK
cargo test --all-features --locked                  80 test pass
    (34 unit + 13 cli_contract + 5 evidence_formats + 8 fs_detect
     + 5 properties + 6 scan_integration + 2 fragment_recovery
     + 3 memory_budget + 4 png_decode_budget)
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps       OK
actionlint .github/workflows/*.yml                   OK (actionlint 1.7.12)
cargo deny check                                     OK (advisories/bans/licenses/sources ok)
cargo audit                                          OK (91 crates, 1555 advisories, 0 vulnerabilities)
cargo +1.85 check --locked                           OK
cargo build --release --locked                       OK (lazare 0.0.2)
scripts/review_repro.py --assert --xfail ...         10/10 PASS, 0 failure, 0 XPASS
bench/run_benchmark.py --smoke                       TP=3/FP=0 (unallocated), TP=3/FP=1 (raw)
```

All of this was run by `scripts/gate.sh` in a single command; final result:
**GATE GREEN**. The gate was re-run after the final A-10 refactor
(`ScanInput<'a>` in the pipeline), after A-07 step 2 (changing the default to
all volumes + gaps), after installing `cargo-audit`/`cargo-deny` and making the
documentation English-only, after the B-04 evidence sources, after the B-06
fragment-recovery stage, and again after R-01/R-02. It remained green with 80
tests, 10/10 repro and both supply-chain checks passing; the benchmark smoke
metrics stayed identical to the frozen 0.0.2 behavior.

`cargo deny check` also emitted four informational
`license-not-encountered` warnings for allow-list entries that no current
dependency uses (`Apache-2.0 WITH LLVM-exception`, `BSD-2-Clause`,
`BSD-3-Clause`, `ISC`); there were no advisories, bans, license denials or
untrusted sources. `deny.toml` sets `unmaintained = "none"` for cargo-deny
0.21, which no longer accepts the old `"warn"` value; unmaintained advisories
are informational and are not allowed to fail the gate.

Additional validation completed after that gate run:

```text
actionlint 1.7.12 .github/workflows/ci.yml            OK
scripts/coverage.sh 60                                OK (4456/6391 lines = 69.72%)
scripts/fuzz.sh 60                                   7 targets x 60 s, 18,520,025 runs, no crashes/artifacts
```

Gate after H-29 (2026-11-22, historical; current count is generated in README): **GATE GREEN**, 134 tests
(43 unit + 13 cli_contract + 7 evidence_formats + 5 fragment_recovery +
8 fs_detect + 2 jpeg_frame_budget + 4 memory_budget + 3 panic_containment +
2 png_crc_validity + 4 png_decode_budget + 2 png_validator_budget +
8 pdf_structure_validation + 5 properties + 4 regress_e01_safety +
4 regress_vmdk_safety + 3 repair_validation + 6 scan_integration +
1 validity_model + 4 work_budgets + 3 volume_parse_errors + 3 region_coverage),
34 repro scenarios with 0 failures/2 SKIPs/0 XPASS, G7 and benchmark smoke green.
`scripts/perf_gate.py --lazare target/release/lazare` reported **PERF GREEN**:
s9_4m median 0.145 s (limit 3.0 s), rand64m median 0.035 s. The H-30 full-gate
rerun is recorded in the H-30 task below.

### Pre-execution protocol correction (protocol-v1.1)

`protocol-v1` was committed/tagged/pushed before any lockbox artifact was
created (`21c8eb2ab7a78c08d6bc8c73876bf22d5dbfc2d4`). The first lockbox
generation attempt then showed that 19 of the fixed seeds 1001–1020 failed the
existing D1 builder's own 4096-byte NTFS non-residency guard for
`pdf_08_small_text.pdf`; seed 1011 was the only pass. No lockbox result was
viewed before fixing this. With user approval, that one builder padding value
was changed from `padding=6` to `padding=10` (minimum value that passes all 20
seeds), committed as a new annotated tag `protocol-v1.1`, and pushed before the
lockbox dataset was regenerated. Carving, scoring, runner commands, configs,
published figures and `docs/BENCHMARK_PROTOCOL.md` were **not** changed.

Execution evidence for the later items is collected in `docs/VALIDATION.md`.
GitHub Actions subsequently ran successfully on the CI-fix commit
(`3b6eb01`, run `44548142275`: all jobs success; push-event fuzz matrix
skipped). The historical 0.0.2 Windows binary was not executed; the 0.0.3
release binary was executed under Wine (see the release section below), not on
a Windows runner.

### Dist 0.0.3 release rebuild (2026-11-22)

Both release binaries were built from a detached worktree at the local
annotated tag `v0.0.3`, commit `ace2795e9622e563f5cc4ce4f445297d29acf5f2`,
with rustc/cargo 1.100.0, the `x86_64-unknown-linux-musl` and
`x86_64-pc-windows-gnu` rustup targets, and `/usr/bin/x86_64-w64-mingw32-gcc`.
The musl binary was stripped after copying; the Windows binary was stripped by
the toolchain.

| File | SHA-256 | Execution |
|---|---|---|
| `dist/lazare-linux-x86_64` | `953dab643ce6628157b416b3588b1da59b84d760df627f82b14529a2cc3f975e` | `--version`, `info`, small `scan`; report version 0.0.3, commit `ace2795e9622` |
| `dist/lazare-windows-x86_64.exe` | `cbcc5343b63881c6c7decc6b218b99742d0d383c3b6415920ad4dd464758f1fa` | same commands under Wine 10.0 on Linux; report version 0.0.3, commit `ace2795e9622` |

`sha256sum -c dist/SHA256SUMS` is OK. Wine execution is **not** a Windows-runner
execution; no Windows runner was available locally, and the CI packaged-Windows
job failed with unavailable logs. `scripts/perf_gate.py` returned absolute
**PERF GREEN** for the musl binary (`s9_4m` median 2.842 s, reported 7.251x
relative baseline regression) and for the Windows binary through a Wine wrapper
(`s9_4m` 0.699 s, `rand64m` 4.752 s, both relative regression notices). The
full repro suite on the musl binary had two failures: X23 (default 2.80 s vs
1 thread 1.26 s) and R5 (5.50 s against the <= 1.0 s target). These are the
previously recorded musl/release-binary H-15/R5 behaviour; the glibc source
gate remains green and no allocator or timing tuning was applied.

### Dist 0.0.2 (rebuilt after A-07 step 2, 2026-11-19)

| File | SHA-256 |
|---|---|
| `dist/lazare-linux-x86_64` (static-pie musl, stripped) | `88977851a9516acc65667ddb202cb5616e634c91457e838041ba7332030e8da5` |
| `dist/lazare-windows-x86_64.exe` (PE32+, stripped) | `1f6adbb2787fd9d26c13707ebae961ff44d94d27607d687961338d5552d3fd01` |

`sha256sum -c dist/SHA256SUMS` OK; a dist smoke test on S1 with the new default
carves 60 files (`part1/`=30, `part2/`=30) and exits 0; with `--partition largest
--no-gaps` it carves 30 files, with `VOLUME_NOT_SCANNED`/`GAP_NOT_SCANNED`,
exit 3. The Windows `.exe` was newly built + format-checked, **not run on
Windows**.

## Tasks

| ID | Status | Gate | Notes / evidence |
|----|------------|------|----------------------|
| A-01 | DONE | green | R1, R2, R3 PASS. Heuristic: `%PDF-` is a boundary only when it follows `%%EOF`; early EOF reads more when the tail is only whitespace or looks like a new revision. Unit tests: early EOF, incremental, adjacent PDFs, embedded PDF, fake EOF in a stream. |
| A-02 | DONE | green | R3 PASS; nested suppression before writing; `keep_nested` keeps embedded images. |
| A-03 | PARTIAL | green | `#![forbid(unsafe_code)]`; deny `indexing_slicing`/`unwrap_used`/`expect_used` for `fs` + `signatures` (test modules have allow with justification); `catch_unwind` around `fs::detect`; release unwind + `overflow-checks=true`; R7 PASS. 7 fuzz targets run 60 s each on nightly (18,520,025 executions, no crash/timeout/OOM, no artifacts). Residual: fuzzing is not exhaustive and the H-30 GitHub fuzz jobs failed remotely. |
| A-04 | PARTIAL | green | `--validate structure` (default) `\| decode`; `validation` + `validated_bytes`; R4c PASS (stitched JPEG → `partial`). On `all-deleted_fat32.img`: structure 0.11–0.20 s; decode 0.49–1.10 s; 30/30 files `decoded`. R-02 bounds PNG validation at IHDR (`--max-decode-bytes`, 256 MiB default) and streams IDAT/filter checks without full IDAT, decoded-image or row-offset buffers; four `png_decode_budget` tests. JPEG/PDF decoder internals remain best-effort. |
| A-05 | DONE | green | R6 PASS: zero-tail trim + `--max-truncated-size 16M`; JPEG/PNG prefix salvage (R4a/R4b) with `status=truncated` + `validated_bytes`. |
| A-06 | PARTIAL | green | R5 0.48–0.79 s for 25,811 fake headers/64 MiB (target ≤1 s). Parallel carving via rayon, deterministic results (1 vs 4 thread test). R-01 fixed: `--max-memory` is a hard budget enforced before buffer allocation/growth and before retaining carved or stitched results; `--max-candidates`/`--time-budget` bound dense or long runs. Best-effort decode-temp reservation is applied, but third-party decoder internals are not fully accounted. |
| A-07 | DONE (steps 1 + 2) | green | `detect_all()` → `VolumeSet{volumes,partitions,unsupported,errors,gaps}`; report schema 2 adds `volumes[]`, `regions[]`, `warnings[]` object; `*_NOT_SCANNED` ⇒ exit 3. **Step 2 approved (D-23):** default `--partition all` + gaps, S1 carves 60 files (30+30, `part1/`/`part2/`) exit 0; `--partition largest --no-gaps` restores 30 files + WARNING + exit 3. `--include-gaps` is still accepted. **Baselines:** red `docs/baseline/A-07_v0.0.1.txt`; step 1 green `docs/baseline/A-07_green_v0.0.2.txt`; step 2 green `docs/baseline/A-07_green_v0.0.2_step2.txt`. Fixture `target/a07/s1.img`. |
| A-08 | PARTIAL | green | `trait ImageSource {len, read_at}` + unchanged `RawFile` default; `seek(End)` fallback when metadata len = 0. B-04 adds split raw, E01, VHD, VMDK and stdin sources under `src/image/`. `--on-read-error` and report `unreadable_regions[]` are present (H-22); raw/split reads are retried per 512-byte sector, and abort leaves a partial report. No `BlockDevice`/`--sector-size` yet and real device/Windows not tested. |
| A-09 | PARTIAL | green | Fixed the NTFS sector off-by-one (`field+1`, D-21, unit test `volume_sector_count_includes_the_backup_boot_sector`); FS errors → `FS_DETECTION_FAILED`. No `$ATTRIBUTE_LIST`/multi-extent `$MFT`/`$MFTMirr`/backup boot/FAT #2 yet. |
| A-10 | DONE | green | Lib crate + thin `main.rs`; pipeline `plan_extents → build_tasks → scan_task → carve_batch → postfilter → write_outputs`; format registry; `ScanInput<'a>` groups the input parameters for `run_scan`. H-34 split the remaining long functions into behavior-preserving helpers (commit 2dfd06d). The `30beaa3` regression was closed by H-22: `scripts/fn_len.py` reports 0 non-test functions over 120 raw lines, `src/` has no `#[allow(clippy::too_many_arguments)]`, and `scripts/gate.sh` now enforces both clippy limits. Golden D0 is byte-identical and G8 stayed within 10 %; 195 passed + 5 mkntfs opt-in SKIPs; no test was edited. |
| A-11 | PARTIAL | green | test count and breakdown generated from `cargo test --all-features --locked -- --list` into README by `bench/render_docs.py --check` (G9; the stale 134-test breakdown was removed in H-23); `scripts/review_repro.py --assert/--xfail --lazare` 34 scenarios, 0 failures, 2 SKIPs, 0 XPASS; red baseline `docs/baseline/repro_v0.0.1.txt`. Post-R-01/R-02 `cargo-llvm-cov 0.9.1` measured 4456/6391 lines = **69.72%**; CI/local floor set to 60%, not the earlier aspirational 80%. No new coverage run after H-14/H-16/H-17/H-18/H-19/H-21/H-22/H-25/H-26/H-27/H-29. |
| A-12 | PARTIAL | green | MSRV 1.85 (`rust-version`, README corrected from "Rust 1.74"); `cargo +1.85 check` in the gate; `.github/workflows/ci.yml` adds actionlint + coverage and uses a pinned direct actionlint install; `rustfmt.toml`/`clippy.toml`/`deny.toml`; 0.0.3 release rebuild + regenerated `SHA256SUMS`. Local `cargo deny check`, `cargo audit` and `actionlint 1.7.12` pass. Earlier GitHub run `44548142275` on `3b6eb01` succeeded but predates B-04/B-06/R-01/R-02; `45095456201` failed, then CI fixes landed and run `45121233267` at `7b570bd` completed success (27/27 jobs, archived in `bench/results/ci_run_45121233267*.json`; job logs 403 via public API). Current-HEAD CI run `45332545060` (`7513301`, 2026-11-24) completed **success** (27/27 jobs), archived in `bench/results/ci_run_45332545060*.json`; job logs 403 via public API. CI run `45749230527` (`afc4203`, 2026-11-26) completed **success** (27/27 jobs) after the G9 forced-colour fix and is archived in `bench/results/ci_run_45749230527*.json`; job logs 403 via public API. The 0.0.3 packaged Windows binary was executed under Wine 10.0, not on a Windows runner. SBOM generation is wired in; no signatures; removing binaries from `dist/` is STOP-AND-ASK (kept). |
| A-13 | PARTIAL | green | Exit 0/1/2/3/4 documented + CLI contract tests; coded warnings; `RAW_SCANS_ALLOCATED` informational (D-20); H-28 writes a partial report with `INTERRUPTED` and exit 4. No `thiserror` types, leveled logger or `ProgressSink`/ETA yet. |
| A-14 | PARTIAL | green | Report schema v2: `schema_version`, `argv`, `options`, `tool_info`, `input` (before–after SHA-256), ISO-8601, `case_id`, `examiner`, `warnings[]` object, `volumes[]`, `regions[]`, `lba`, real `cluster`, `partition_index`, `extent_id`, `allocated`, `source`, `fragments`. `docs/report.schema.json` + key-matching test; atomic write; `--manifest` generates `SHA256SUMS`; `--report-schema 1`. `unreadable_regions[]` is emitted with A-08/H-22 read-error handling; schema 1 still strips additive fields. |
| A-15 | PARTIAL | green | Hard budget checks for `--max-memory` before allocation/retention plus caps on `--max-size`/`--max-truncated-size`; atomic write; `--force`. No rejection of output inside the source image yet, no `--overwrite`/free-space check/`--max-output`/symlink ban. |
| B-01 | OPEN | - | Does not read `0xE5` dir entries/MFT not-in-use, no `--mode metadata\|hybrid`. |
| B-02 | PARTIAL | green | MBR + GPT primary/backup; `--partition largest\|all\|N`; `info --json` lists `volumes[]`. No EBR chain yet; still assumes 512-byte sectors for the partition table. |
| B-03 | PARTIAL | green | Default since D-133 (D-128): FAT12/FAT16 and exFAT volumes with their deleted entries and names, the backup boot sector when sector 0 is wiped, and NTFS `$ATTRIBUTE_LIST` extension records (24 of 24 raw-carving matrix rows on each of three images and 28 of 32 filesystem-aware rows identical to the shipped binary; the four NTFS `--metadata` rows differ by the false `unsupported_mft_feature` notes only). Verified against our own writers plus `mkfs.fat`/`mdel` volumes, `fsck.exfat` and `dump.exfat`, not against volumes written by other implementations; no orphan-MFT or orphan-FAT-directory scan. |
| B-04 | PARTIAL | green | `src/image/` supplies read-only split raw, classic E01 (compressed/uncompressed), fixed/dynamic VHD, flat/sparse VMDK and stdin sources; `open_image()`/`--input-format` select them. Five `evidence_formats` fixture tests verify byte-for-byte reads and stdin report identity (D-29). The raw default, frozen benchmark, figures, lockbox results and dist binaries are unchanged. Recognized EWF2/Ex01, L01/Lx01, LVF, differencing VHD, ESX/COWD and compressed streamOptimized VMDK variants are rejected explicitly; encrypted E01 has no decryption and is not guaranteed to be detected before parsing. |
| B-05 | PARTIAL | green | `--align none\|auto\|cluster\|sector`; default `none` keeps the old behavior; test `alignment_restricts_candidate_starts_without_changing_results_on_aligned_data`; golden TP unchanged. No per-file `aligned` flag recorded, no measurement of candidate reduction (D5). |
| B-06 | PARTIAL | green | Opt-in `--fragment-recovery` adds bounded two-fragment gap carving at cluster boundaries. Work units are authoritative, ordinary images are not deep-probed, joins are ranked by filler/header evidence, and only `verified` stitches are emitted with `source="bgc"`, `fragments[]`, `checks`, `confidence` and `alternatives`. D1 profile: recall 4/6 = 66.7% [30.0%, 90.3%], splice 0/4, junk FP 0/24; X15 recalls 3/3 real files with no bait stitch. Default raw/benchmark path untouched | n-fragment assembly exists only for PNG and only with `--max-fragments` (D-131); PDF n-fragment reassembly remains unimplemented (JPEG/PNG n-fragment joins exist in the experimental `--recover images` stage, and NTFS runlists are read by `--recover metadata`); the small D1 sample has wide CIs, is development evidence only, and published figures exclude B-06. D-152 (2026-12-16) extends the stage to every supported type; an MP4 stitch is `structural`, never `verified`. |
| B-07 | PARTIAL | green | JPEG/PNG prefix salvage; `status=truncated` + `validated_bytes`; H-21 now rebuilds PDF xref/trailer, appends real JPEG/PNG footers, and labels `repaired` only after revalidation. No `--salvage` flag; generic marker/chunk truncation is a disclosed `[SHOULD]` skip (D-47). |
| B-08 | PARTIAL | green | `--manifest`, `--hash-image`, `--case-id`/`--examiner`, full exit codes; `lazare verify` re-hashes carved files against `SHA256SUMS` and the report (D-414, exit 5 D-415); `lazare completions` and `lazare man` (D-416). No carve-phase progress/`--resume`/`--dry-run`/`check`/`extract`/`--json-lines`. |
| B-09 | OPEN | - | Per-file `notes[]` present; no fixture + test per variant (APNG, xref stream, `/Encrypt`…); no format support table. |
| B-10 | PARTIAL | green | `--signatures FILE` carves user-defined TOML header/footer signatures as type `custom`, never `verified` (D-410..D-413); tests in `tests/custom_signatures.rs`. Byte patterns only: no user-defined validator, length field or structure walk. |
| B-11 | OPEN | - | No `posix_fadvise`/`--io-threads`. |
| C-01 | PARTIAL (scoped) | n/a | `docs/BENCHMARK_PROTOCOL.md` frozen at tag `protocol-v1` (SHA-256 `44bcc5c066e95326ab418635731ff5c09edaf683c669da2586c2c34cf9ed30f2`); pre-execution builder correction tagged `protocol-v1.1`; 20-seed lockbox generated and run once into `bench/results/lockbox-v1` with dataset/result `SHA256SUMS` verified. Execution evidence: `docs/VALIDATION.md §6`. Scope: D1-style profile only, D2–D7 remain OPEN. |
| C-02 | OPEN | - | `bench/lockbox.py` supports `--seeds/--profile` for the 20-seed D1 lockbox; the dev corpus remains synthetic D1 with 30 files. No D2–D7 profiles. |
| C-03 | PARTIAL | - | Ground truth from a Pillow manifest, independent of Lazare; runner checks SHA-256 before each run; metrics do not use Lazare's validator (ADR-007). `qpdf`/`pdftoppm` missing → PDF "openable" check SKIPPED. |
| C-04 | PARTIAL | - | Exact + usable file-level, one-to-one metric, FP classification kept/unknown. **F-17 verified by re-running:** Foremost 40/44 JPEG-in-PDF + 4 truncated PDFs; Scalpel 40/54 + 4 + 10 child spans (8 EXIF thumbnails + 2 `FFD8FFD9` fragments) — matches "40 of 44 / 40 of 54". No block-level `byte_recall`/`splice_rate`; classification not automated in the runner. |
| C-05 | PARTIAL | - | Wilson 95% CI in the REPORT abstract (100/100 → [96.3%; 100%], 30/30 → [88.6%; 100%]) with n/conditions; runner warns `metric_variance`. No McNemar/bootstrap; no CI in every table. |
| C-06 | PARTIAL | - | Competitor configurations stored in `bench/`; search-space confound documented (README, REPORT §6.4 item 9). No same-search-space baseline; no ablation. |
| C-07 | PARTIAL | - | Runner records host/versions/argv/seed, relative to repo root; `--smoke`. No `render_docs.py` yet (figures are still hand-written, with `results.json` as source); no `bench/config.toml`/`--full`. |
| C-08 | PARTIAL | - | CFReDS RM#2 was run (0.0.1) and its real results recorded in `docs/CFREDS.md §5` + binary hashes; DFRWS 2006/2007 not run; 0.0.2 not re-run on CFReDS (documented). |
| C-09 | PARTIAL | - | Median time/throughput table present; full 4-image/3-rep 0.0.2 re-run completed in `bench/results/full-0.0.2` with all checksums verified. No 1–16 GiB scale images, no cold cache + IQR ≥10 repetitions. |
| D-01 | PARTIAL | n/a | Removed absolute paths like `/home/…` (REPORT/CFREDS/README → `$LAZARE`/`$HOME`); fixed "Pillow/ReportLab"; "100%" in the abstract tied to n/CI/conditions; 16 tables numbered `Table 1…16`; SHA-256 of tools (foremost/scalpel/photorec) + explicit note that benchmark binary hashes were not recorded; §6.2 explains the evidenced FP 40/44 and 40/54; README "Rust 1.74" → 1.85; "fairness" conclusion limited; F-16 confound in §6.4; Windows `.exe` noted as untested. |
| D-02 | DONE | n/a | REPORT §1.4 Related Work (5 branches + comparison table); references [11]–[16] had their DOI/publisher pages opened before insertion. |
| D-03 | PARTIAL | n/a | `CHANGELOG.md` (0.0.3), `SECURITY.md`, `CONTRIBUTING.md`, `docs/ARCHITECTURE.md`, `docs/DECISIONS.md` (D-01…D-59), `docs/DEPENDENCIES.md`, `docs/REVIEW_RESPONSE.md` (38 IDs), `docs/REPORT.md`, `docs/VALIDATION.md` (execution evidence only). H-34 quality work is implemented in commit 2dfd06d; the evidence manifest and documentation drift are closed. |

## Earlier summary rows (not guide IDs)

| ID | Status | Gate | Notes / evidence |
|----|--------|------|------------------|
| D-24 | DONE | n/a | All docs, comments and reports are English-only; the technical report is now `docs/REPORT.md`; every reference and table caption updated; no CLI/JSON/CSV/benchmark values changed. |
| P5-1 | DONE (scoped) | green | Post-B-04 gate GREEN 2026-11-19 (70 tests); post-B-06 gate GREEN (73 tests, coverage 4111/6001 = 68.51%); post-R-01/R-02 gate GREEN 2026-11-20 (80 tests, coverage 4456/6391 = 69.72%); CHANGELOG 0.0.2 + Unreleased B-04/B-06/R-01/R-02 entries; dist rebuilt for 0.0.2; fuzz runtime complete (18,520,025 executions); post-B-04 coverage 67.50% with 60% floor; GitHub CI green on pre-B-04/B-06 CI-fix commit `3b6eb01`; lockbox run once; full 4-image/3-rep benchmark re-run. Evidence: `docs/VALIDATION.md`. Scope items remain open as listed below. |
| P5-2 | DONE | n/a | `docs/REVIEW_RESPONSE.md` covers 38 IDs (A-01…D-03) with FIXED/PARTIAL/OPEN and cross-references F-01…F-21. |

## Published regression results (unchanged)

- Carving 0.0.2 on 4 benchmark images: **100/100 files matching SHA-256** with
  the published ground truth (`bench/results/final/reports/*/lazare-unallocated-rep*.json`),
  re-verified after the NTFS fix (D-21) and after the final dist rebuild
  (30+30+20+20 = 100/100). For A-07 step 2, the runner and the regression check
  command explicitly pass `--partition largest --no-gaps` to keep the 0.0.1
  search space (exit 3 due to `GAP_NOT_SCANNED` by design).
- Published benchmark figures remain those of 0.0.1 (D-16): unallocated
  `100/0/0`, raw `100/20/0`; Foremost usable `94/62/6`; Scalpel usable
  `92/74/8`; PhotoRec `94/20/6`.
- Competitor FP classification re-verified by running the commands (C-04):
  Foremost 44, Scalpel 54 `unknown_fp` — see `docs/REPORT.md §6.2`.

### Harness findings (H-xx)

| ID | Pri | Repro (date, build) | Status | Commit | Test(s) | Before → After / evidence |
|----|----|---------------------|--------|--------|---------|---------------------------|
| H-01 | HIGH | 2026-11-23 user file | CLOSED | 65da15b | docs/guide.md | The 924-line guide was supplied by the user and committed verbatim; `sha256sum docs/guide.md` = `2a7307e1a4503d0830a5cdbc5d469ea347255414357b10e62405ad3f3afb1cc5`. |
| H-02 | HIGH | 2026-11-21 source | CLOSED | 4650ddb | scripts/gate.sh; scripts/check-msrv.sh | The clean-checkout gate was made SKIP-safe; G7 golden and MSRV checks were added. Local gates now run G0-G9 without root; the H-30 CI run is a separate, failed remote observation. |
| H-03 | HIGH | 2026-11-21 source | CLOSED | 330f068 | scripts/review_repro.py; tests/regress_e01_safety.rs | X01-X24 controls plus Rust regression and property tests were completed; red baseline `docs/baseline/repro_v0.0.1.txt` is retained. |
| H-04 | MED | 2026-11-21 source / 0.0.3 release | PARTIAL | 7626551; ace2795 | dist/README.md; dist/SHA256SUMS; scripts/sbom.py | Repository URL, build recipe, version metadata and stale-dist notice were fixed; both binaries were rebuilt at local tag `v0.0.3`, executed, and checksummed. The Windows executable was run under Wine 10.0, not on a Windows runner, so release identity is PARTIAL rather than fully closed. |
| H-05 | CRIT | 2026-11-21 source / 2026-11-21 release build | CLOSED | ac45711 | tests/png_validator_budget.rs; scripts/review_repro.py X02 | R-02 already bounded inflation; the missing shared flag was reproduced red. X02a: 0.009 s / 8.8 MiB RSS, `partial`; X02b rejected at IHDR. |
| H-06 | CRIT | 2026-11-21 source / 2026-11-21 release build | CLOSED | 9861510 | tests/jpeg_frame_budget.rs; scripts/review_repro.py X03 | Red test proved the decoder ran without a budget check. After: 20,000² and 65,535² SOF claims → `unverified`, 0.010 s / 8.9 MiB and 0.009 s / 9.0 MiB RSS. |
| H-07 | HIGH | 2026-11-21 source | CLOSED | 7b6bdc6 | scripts/review_repro.py X04 | 23-26s → <1s after single-pass EOF indexing; A-01/R1-R8 and G7 unchanged. |
| H-08 | CRIT | 2026-11-21 source / 2026-11-21 release build | CLOSED | 8ef6ad7 | tests/memory_budget.rs; scripts/review_repro.py X01 | Red test: 300 x ~60 KiB JPEGs (18 MiB output) with `--max-memory 16M` failed before the fix. After: all 300 written with bounded RSS; `SOURCE_CHANGED` verified by a changing-source test; G8 s9_4m 0.476s before vs 0.164s after. |
| H-09 | HIGH | 2026-11-21 source / 2026-11-21 release build | CLOSED | 1c471af | tests/work_budgets.rs; scripts/review_repro.py X05 | Red X05 (missing flags) before the fix; after: all four limits trip with coded warning, report and exit 3; time case sets `nondeterministic_stop`. D-39 defaults measured on D0/S9/S10. |
| H-10 | HIGH | 2026-11-21 source / 2026-11-21 release build | CLOSED | 15916e1 | tests/panic_containment.rs; scripts/review_repro.py X06 | Red test proved an escaping rayon panic before the fix. After: candidate/join panics become `internal_errors[]`, `CANDIDATE_PANIC`, counted in stats, exit 3; other candidates still carved. |
| H-11 | CRIT | 2026-11-21 source / 2026-11-23 R2-11 | CLOSED | 21ed16c, pending | tests/regress_e01_safety.rs; scripts/review_repro.py X07; clippy deny in src/image/{mod,e01,split,vhd,vmdk}.rs | Original E01 allocation bounded; R2-11 denies indexing/unwrap/expect in image parsers and replaces production hostile-field access with checked errors. |
| H-12 | CRIT | 2026-11-23 packaged 0.0.3 + source | CLOSED | pending | tests/regress_vmdk_safety.rs; tests/regress_task_plan.rs; scripts/repro_x08b.py; scripts/repro_x26.py; scripts/review_repro.py X08 | Grain tables stay bounded (X08/X08a) and declared-size scan plans are now lazy. X08b: 512 TiB ZERO → exit 3, 5.01 s, 28.0 MiB RSS with a report; X26 VHD/E01/100k-split → typed errors at ~10 MiB RSS. |
| H-13 | HIGH | 2026-11-21 source | CLOSED | 27cec7f | tests/regress_vmdk_safety.rs; scripts/review_repro.py X09 | VMDK descriptors are confined to the containing image; relative and absolute escapes are rejected with typed errors. |
| H-14 | HIGH | 2026-11-22 source / nightly fuzz runtime | CLOSED | d4cbd32 | fuzz/fuzz_targets/fuzz_e01.rs; fuzz/fuzz_targets/fuzz_vhd.rs; fuzz/fuzz_targets/fuzz_vmdk.rs; fuzz/fuzz_targets/fuzz_split_names.rs; fuzz/fuzz_targets/fuzz_open_image.rs; fuzz/fuzz_targets/fuzz_fragment_join.rs; scripts/fuzz.sh | Static gap: only 7 targets, none for the new parsers. Added 6 named targets, 22 committed seeds and structured property tests; each target ran 60 s clean (235,272 executions total, no crash/artifact). R2-08 (2026-11-23): real ewfacquire/qemu-img seeds SKIPPED (`ewfacquire`/`ewfexport`/`qemu-img` missing); 13 fuzz targets x60s with real-container seeds not re-run in this session (cargo-fuzz present, time/opportunistic). |
| H-15 | MED | 2026-11-22 source / 0.0.2 and 0.0.3 `dist/`; 2026-11-23 R2-02 | CLOSED (R2-02 scratch reuse; shipped 0.0.4 glibc dist passes X23/R5) | 14185ab, 25b50d0 | scripts/review_repro.py X23,R5; src/scan.rs | R2-02 reuses per-worker scratch buffers in count/scan/carve (ADR-H15/D-66), preserving budget drop-before-reserve. 0.0.3 musl dist baseline: X23 2.80s vs 1.26s (2.22x), R5 5.50s. 0.0.4 musl build measured but not shipped (X23 2.452s vs 1t 1.048s, 2.34x; R5 5.020s). Shipped 0.0.4 Linux glibc (`lazare-linux-x86_64`, min GLIBC 2.34): X23 default 0.158s vs 1t 0.565s (0.28x), R5 0.310s. |
| H-16 | CRIT | 2026-11-22 source | CLOSED | f4a9c6b | tests/validity_model.rs; tests/cli_contract.rs; scripts/review_repro.py X10–X14/X24 | Red test proved `validity` was absent and default `complete/structure/100` rows had no "content not checked" text. Added authoritative `validity` + `checks[]`; scores and emission unchanged. |
| H-17 | HIGH | 2026-11-22 source | CLOSED | e3cd0af | tests/png_crc_validity.rs; src/signatures/png.rs; scripts/review_repro.py X10 | Bad PNG CRC is now `validation=partial`/`validity=suspect` in structure and decode modes, with a `chunk_crc` check naming type/offset; decode `validated_bytes` stops at the last good chunk. |
| H-18 | HIGH | 2026-11-22 source; 2026-11-23 R2-03 | PARTIAL (R2-03 check added; eval upper bound above 0.1%; accepted for 0.0.4, option A 2026-11-23) | 5021a0d, pending | src/signatures/jpeg.rs; src/signatures/mod.rs; scripts/review_repro.py X12 | R2-03 adds conservative baseline content-continuity check (D-67, supersedes D-45 disclosure). D-67-style clean control 1000: 0 suspects (re-confirmed 2026-11-23). Dev splices 0/499 verified. Eval 2/3997 verified, Wilson 95% upper 0.182% (D-67). Re-measurement 2026-11-24 on current binary: 3/4000 verified, Wilson 95% upper 0.22%; residuals all gradient_noise low-contrast/flat boundary splices (cases 940,1131,2006) with no separating pixel-domain edge/variance signal. Aggressive prototype not promoted to default; no measured config met clean-control and <=0.1% upper bound. User accepted PARTIAL for 0.0.4 release. External H-09 reopen re-measured 3/4000 on 2026-11-26: point estimate 0.0008 meets the external harness <=0.1% rule, but the Wilson upper bound 0.0022 still fails repo R2-03/D-67, so this row remains PARTIAL. |
| H-19 | HIGH | 2026-11-22 source | CLOSED | fd77675 | tests/pdf_structure_validation.rs; tests/fragment_recovery.rs; tests/scan_integration.rs; scripts/review_repro.py X11 | Stage 1 removed the false Decoded label; stage 2 adds bounded classic/xref-stream/ObjStm/trailer/catalog/length checking. Clean PDFs are `decoded`/`verified`; mismatches are `partial`/`suspect`. R2-08 (2026-11-23): six `qpdf --check` X11 controls SKIPPED (`qpdf` not installed). |
| H-20 | MED | 2026-11-21 source | CLOSED | ed8f4d0 | scripts/review_repro.py X13 | Trim trailing CR/LF/whitespace/NUL before %%EOF check; EOL variants now identical. |
| H-21 | HIGH | 2026-11-22 source | CLOSED | e8677ed | tests/repair_validation.rs; scripts/review_repro.py X14 | Red tests proved the static footer produced an invalid PDF labelled `repaired` with no `sha256_original`. Every repair is now revalidated before `repaired`; `sha256_original` is emitted whenever output bytes change. |
| H-22 | CRIT | 2026-11-22 in-memory fixture | CLOSED | 195463c | tests/regress_e01_safety.rs; tests/image/mod.rs; scripts/review_repro.py X16 | Short final chunks accepted; damaged chunks and read errors follow `--on-read-error`; `unreadable_regions[]`, `UNREADABLE_REGION` and overlap downgrade are reported. `abort` exits 1 with a schema-2 partial report. R2-08 (2026-11-23): X16(a) real `ewfacquire` image SKIPPED (`ewfacquire`/`ewfexport` missing; libewf2 package present but no acquire tool). |
| H-23 | MED | 2026-11-21 source | CLOSED | 27cec7f | tests/regress_vmdk_safety.rs; scripts/review_repro.py X08 | Missing grain table returned "index out of range"; now reads zeros like qemu-img. R2-08 (2026-11-23): X17 real qemu-made VMDK image SKIPPED (`qemu-img` missing). |
| H-24 | MED | 2026-11-21 source | CLOSED | be18be8 | scripts/review_repro.py X18 | Auto-detect now validates VHD footer checksum and requires strong VMDK descriptor markers before classifying. |
| H-25 | LOW | 2026-11-22 source | CLOSED | 0466c04 | tests/evidence_formats.rs; scripts/review_repro.py X22 | Red tests failed with `left: Null, right: "e01"/"vmdk"/"stdin"`. Schema 2 now adds `input.logical_size`, `physical_size`, both `_after` fields, `format` and `files[]`; stdin reports `unchanged: null`. |
| H-26 | MED | 2026-11-22 source | CLOSED | 56f327e | tests/volume_parse_errors.rs; scripts/review_repro.py X19 | Red tests: multi-volume scan exited 0 with no warning, the single-volume message was generic, and `info` hid the cause. Parse errors now emit `VOLUME_PARSE_FAILED`, exit 3, and flag the fallback region. R2-08 (2026-11-23): X19 re-run with real `mkfs.vfat`/`mkntfs` via `scripts/review_repro.py`: PASS. |
| H-27 | MED | 2026-11-22 source/bench FAT32 | CLOSED | 87420ab | tests/region_coverage.rs; scripts/review_repro.py X20 | X20 reported overlapping regions and a 7.4 MiB scanned-length mismatch. Regions now come from the scanner extent plan, cover the image exactly, and preserve `Σ scanned == bytes_scanned`. R2-08 (2026-11-23): X20 re-run with real bench FAT32 image via `scripts/review_repro.py`: PASS; R7/R8 also PASS with real bench images. |
| H-28 | MED | 2026-11-22 source/release binary | CLOSED | b371406 | scripts/review_repro.py X21 | X21 killed the unmodified release binary with `exit -2 after SIGINT (expected 4)`. A cooperative handler now writes an `interrupted`/`INTERRUPTED` schema-2 report and exits 4. |
| H-29 | HIGH | 2026-11-22 source/release binary | CLOSED | e0e6289 | tests/fragment_recovery.rs; tests/cli_contract.rs; tests/validity_model.rs; scripts/review_repro.py X15; scripts/fragment_profile.py | Red evidence: schema/CSV missing `alternatives`, S12 `file A not recovered exactly`, X15 accepted one incorrect PDF splice. Work units are authoritative; only `verified` stitches are emitted. D1 profile: recall 4/6, splice 0/4, junk FP 0/24; X15 recalls 3/3 real files with no bait stitch. |
| H-30 | HIGH | 2026-11-22 source/CI config | CLOSED (CI green observed on archived runs) | 7e52218 | scripts/gate.sh; scripts/render_docs.py; scripts/perf_gate.py; scripts/sbom.py; .github/workflows/ci.yml | Red efficacy test: reintroducing H-05, H-07, H-08 and H-17 each turned the gate red. Gate runs G0-G9 at 70% coverage with 13 fuzz targets. Runs `45035152791` and `45095456201` failed; fixes N-35..N-40 landed and observed run `45121233267` at `7b570bd` completed success (27/27). Run JSON/jobs archived in `bench/results/ci_run_45121233267*.json`; job logs 403 via public API. Current-HEAD CI run `45332545060` (`7513301`, 2026-11-24) completed **success** (27/27 jobs), archived in `bench/results/ci_run_45332545060*.json`. |
| H-31 | MED | 2026-11-22 source/docs | CLOSED | 53330de | scripts/check_status.py; scripts/gate.sh; .github/workflows/ci.yml | Static red: the checker failed with `STATUS FAIL: section heading not found` before the reconciliation; a deliberately wrong A-10 label fails after the fix. Status tables now agree across both documents. |
| H-32 | MED | 2026-11-22 docs | CLOSED | f0c5125 | bench/results/EVIDENCE.md; bench/results/EVIDENCE.sha256; bench/results/evidence-bundle-0.0.2.tar.gz; bench/lockbox.log; docs/VALIDATION.md | Static red showed ignored evidence paths, no manifest and no reconstructed lockbox log. The manifest covers 47 bundled artefacts; historical figures without retained raw logs are labelled author-reported; no lockbox regeneration. |
| H-33 | MED | 2026-11-22 docs | CLOSED | 346176c | README.md; docs/DECISIONS.md; docs/REPORT.md; docs/baseline/h33_static_red.txt; bench/render_docs.py | Static grep red found the speed and Pillow overstatements and a missing `fuzz/` tree entry. Speed sentence removed; Pillow wording corrected; `fuzz/` added; already-fixed items recorded as NOT-REPRODUCED. Frozen results and `/home/kali` paths were not edited. |
| H-34 | LOW | 2026-11-22 source | CLOSED | 2dfd06d | clippy.toml; src/lib.rs; src/scan.rs; src/cli.rs; docs/baseline/h34_static_red.txt; docs/baseline/h34_static_green.txt | Static red found 15 non-test functions over 120 lines plus one 121-line test; combined missing_docs/pedantic/too_many_lines inventory had 698 warnings. All non-test functions are now ≤120 lines, public docs are complete, and pedantic stage 1 is clean. One test-only allow is justified in place. No behavior or output change. |

### Phase 0 support tasks

| ID | Status | Gate | Test(s) | Notes / evidence |
|----|--------|------|---------|------------------|
| P0.7 | DONE | - | scripts/perf_gate.py | Perf baseline recorded (s9_4m median ~0.39s, rand64m ~0.03s); thresholds.toml committed; x04 marked xfail in thresholds. |

### Per-task reports

Task: H-21 — `--repair` labelled unreadable PDFs `repaired`
Reviews: v5:F-15 (RT: `pdf_03_text_2pages.pdf` cut at 70% → `repaired/partial/60`, 4,354 B, pypdf "startxref not found"), guide S15/B-07, v1/v2/v3.
Repro: `tests/repair_validation.rs` was added first against the unmodified
  scanner. All three tests failed on the missing CSV `sha256_original` column
  (`/tmp/opencode/h21_red.log`); the invalid-catalog case also exposed the
  unconditional `repaired` label. X14 reproduced the same real-corpus failure.
Change: `src/signatures/repair.rs` builds a bounded classic xref/trailer from
  `N G obj` headers and `/Root` or `/Type /Catalog`; JPEG gets EOI and PNG
  gets the real IEND chunk. `validate_repair` runs the same deep validator as
  an intact file, with PDF structural checks even in default mode. The scanner
  writes the dynamic suffix only after revalidation, keeps the original score
  and `carved_size`, adds a `repair` check, and emits optional
  `sha256_original` in JSON and CSV. Failed repair keeps `truncated`/`partial`,
  unchanged bytes, and the exact note `repair attempted, not validated`.
Tests: three integration tests cover valid PDF repair, invalid-PDF failed
  repair, and JPEG/PNG footer repair, including hash/CSV/JSON equivalence.
  X14 now asserts the repaired PDF opens in pypdf 6.9.2 non-strict, passes the
  xref/root/repair checks, has a different output hash from the source bytes,
  and carries `sha256_original`. It was removed from `scripts/repro_xfail.txt`.
Gate: green (fmt/clippy/tests/doc/actionlint/deny/audit/MSRV/release/repro/golden/smoke),
  120 tests, 34 repro scenarios, 0 failures/2 SKIPs/0 XPASS, G7 green;
  G8 PERF GREEN (s9_4m median 0.155 s, rand64m median 0.034 s).
Residual risk / next: `--salvage` is not implemented because it is `[SHOULD]`
  and would add a new partial-file policy beyond the accepted X14 contract;
  D-47 records the explicit skip. PDF page content is still not rendered, and
  PDF repair is limited to classic xref reconstruction from surviving object
  headers.

Task: H-19 — PDF `decoded` is a lexical check
Reviews: v1:R-04, v2:R-04, v3:R-04, v4:F-04, v5:F-07.
Repro: stage 1 reproduced the lexical label with the qpdf oracle; stage 2 red
  tests first reported `unverified` for a valid minimal PDF, bad xref offset,
  bad `/Root` and xref-stream fixture. The first implementation attempt also
  failed on the compressed catalog, stream-length and `/Prev` cycle cases.
Change: `src/signatures/pdf_validate.rs` now bounds classic xref parsing, xref
  streams (`/Type /XRef`, `/W`, `/Index`, bounded inflate), `/Size`, direct
  `/Length` vs `endstream`, `/Root` → `/Type /Catalog` (including `/ObjStm`),
  `/Prev` depth/cycle handling, `/XRefStm` and `/Encrypt`. Mismatches are
  `partial`/`suspect`; unsupported or budget-limited checks are
  `unverified`/`structural`. `validated_bytes` remains zero because PDF checks
  are structural. S12/B-06 and scan-integration expectations were updated to
  the new honest `Decoded` result while preserving the E-1 `Unverified`
  compatibility path.
Tests: eight `tests/pdf_structure_validation.rs` integration tests, plus the
  updated B-06 and scan-integration tests. All ten corpus PDFs were verified
  with score 100 and none was suspect. `qpdf` and `pdftoppm` are not installed,
  so their control matrix is SKIPPED; `pypdf` 6.9.2 only opened generated
  fixtures and was not used as a verdict oracle.
Gate: green (fmt/clippy/tests/doc/actionlint/deny/audit/MSRV/release/repro/golden/smoke),
  117 tests, 34 repro scenarios, 0 failures/2 SKIPs/0 XPASS, G7 green;
  G8 PERF GREEN (s9_4m median 0.185 s, rand64m median 0.032 s).
Residual risk / next: PDF page content is not rendered or semantically
  verified; encrypted content is flagged but not decoded. H-21 added repair
  revalidation; the external qpdf/pdftoppm oracle remains SKIPPED.

Task: H-18 — JPEG strict-scan validity and splice rate
Reviews: v1:R-05, v2:R-05, v3:R-05, v4:F-05, v5:F-08
Repro: `scripts/jpeg_splice_property.py` on the unmodified build measured
  218/1,000 top-label splices (0.2180, Wilson 95% [0.1935, 0.2446]).
  The partial fix already made unsupported strict-scan variants return
  `Unverified`; the remaining accepted cases are baseline tail swaps with
  identical headers.
Change: no further parser change was made. The RSTn-sequence (when DRI is
  present), MCU-count-against-SOF and exact-EOI-consumption checks were already
  in `check_baseline_mcus`; two unit tests now pin the MCU/EOI behaviour.
  The property script records accepted case bytes and the final 4,000-pair run.
  D-45 records why no false-positive-prone splice detector was added.
Tests: `src/signatures/jpeg.rs::h18_strict_scan_rejects_extra_entropy_before_eoi`
  and `h18_strict_scan_rejects_truncated_entropy`; X12 for progressive labels.
Gate: green (fmt/clippy/tests/doc/actionlint/deny/audit/MSRV/release/repro/golden/smoke),
  109 tests, 34 repro scenarios, 0 failures/2 SKIPs/0 XPASS, G7 green.
Residual risk / next: 5/4,000 byte-aligned tail swaps still receive `verified`
  (0.0013, Wilson 95% [0.0005, 0.0029]); the upper CI remains above 0.1%.
  H-19 stage 2 and later validity items continue.

Task: H-17 — PNG bad CRC still `complete` / `decoded`
Reviews: v1:R-03, v2:R-03, v3:R-02, v4:F-03, v5:F-06
Repro: `tests/png_crc_validity.rs` corrupted the first IDAT CRC of the embedded
  1x1 PNG. Before the fix, structure mode reported `complete/structure/85`
  with `validity=structural` and no `chunk_crc` check; the red assertion failed
  with `left: String("structure")`, `right: "partial"`. Decode mode reported
  `partial` but `validated_bytes=0` and no check detail. The clean control
  passed before and after.
Change: the structural PNG parser now records a `chunk_crc` check for every
  mismatch and marks `Analysis::integrity_failed()`; the scanner maps that to
  legacy `validation=partial` while keeping `status` and the score. Decode
  validation separately recomputes every CRC and returns a checked prefix that
  stops at the first bad chunk; `validated_bytes` now reports that prefix.
  Added a detailed validator result API without changing the historical tuple
  API. The existing `reports_bad_crc_but_keeps_file` unit test was extended,
  not weakened. README limitation 4 now describes the suspect label.
Tests: `tests/png_crc_validity.rs` covers both modes and the clean control;
  X10 now checks both modes, the check name and the decode prefix.
Gate: green (fmt/clippy/tests/doc/actionlint/deny/audit/MSRV/release/repro/golden/smoke),
  107 tests, 34 repro scenarios, 0 failures/2 SKIPs/0 XPASS, G7 green.
Residual risk / next: only PNG CRC semantics changed. JPEG strict scan (H-18),
  PDF xref validation (H-19) and repair revalidation (H-21) remain open.

Task: H-16 — Validity model absent; default output reads "complete / 100"
Reviews: v1:R-08, v2:R-08, v3:R-08, v4:F-08, v5:F-08 + F-17 (RT×3)
Repro: new `tests/validity_model.rs` built a default-mode spliced JPEG from
  the embedded baseline fixture. Before the fix it failed at
  `assert_eq!(file["validity"], "structural")` with `left: Null`; the same
  row was `complete/structure/100` and the console contained no content-check
  caveat. X24 already covered interleaved fragments but only checked the old
  `validation` field.
Change: added `Validity` and `ValidationCheck` in `src/signatures/mod.rs` with
  the ADR-H1 legacy mapping. `CarvedFile` now exposes required `validity` and
  structured `checks[]`; the B-06 integer count is kept in Rust and serialized
  as additive `fragment_checks` so existing Rust callers still compile.
  Summary counts, per-file console lines, the CSV's final column and
  `SHA256SUMS` comments now show the validity label; structural output is
  printed as "content not checked" and never as complete/verified.
  `validated_bytes` is carried from the validator result and is zero unless
  contiguous content bytes were actually checked. An output overlapping an
  unreadable region is downgraded to `suspect` and gains the
  `overlaps_unreadable_region: false` check. `--complete-only` help now says
  "footer found, not verified". Schema 2 requires `validity`/`checks` and
  documents `fragment_checks`; schema 1 strips all three.
Tests: `tests/validity_model.rs` verifies the default spliced-JPEG label,
  check object, score/emission preservation, CSV, manifest and console.
  `tests/cli_contract.rs` asserts the new schema keys, check-object shape and
  schema-1 stripping. X10–X13/X24 now assert validity, not just legacy
  `validation`; X14 additionally checks the repaired label but remains xfail
  for the missing `sha256_original` (H-21).
Gate: green (fmt/clippy/tests/doc/actionlint/deny/audit/MSRV/release/repro/golden/smoke).
Residual risk / next: this commit establishes the model and honest labels;
  H-17–H-21 still refine CRC, JPEG strict-scan, PDF xref, EOL and repair
  semantics. No scores, emission decisions, default raw path or published
  benchmark figures changed.

Task: H-15 — Parallel carve slower than one thread
Reviews: v2:N-03 (ONE); conflict C5 from v1/v4/v5
Repro: X23 flood image, 4 MiB with a JPEG header every 512 B. Three direct
  runs per arm on 2026-11-22, `--threads 1` versus default.
Measurements: current glibc source build (`target/release/lazare`): medians
  0.489 s (1 thread) and 0.156 s (default), ratio 0.32x; individual runs
  0.480/0.489/0.501 s and 0.150/0.156/0.164 s. Stale 0.0.2 musl dist binary
  (`dist/lazare-linux-x86_64`): medians 0.694 s and 2.436 s, ratio 3.51x;
  individual runs 0.694/0.727/0.669 s and 2.436/2.432/2.471 s. The dist
  binary predates H-08's streaming-write/buffer-reuse work.
Change: none. This is condition (a) of the harness procedure: only the
  packaged musl release is slow, so the finding is closed with measurements.
  An allocator change needs STOP-AND-ASK and was not made; no tuning was done.
Gate: green (fmt/clippy/tests/doc/actionlint/deny/audit/MSRV/release/repro/golden/smoke).
Residual risk / next: the historical 0.0.2 dist binary was not a valid 0.0.3
  performance artifact. The 0.0.3 musl release was re-timed after rebuild:
  X23 default 2.80 s vs 1 thread 1.26 s and R5 5.50 s vs <= 1.0 s. No
  allocator tuning was made; see the release section above.

Task: R2-02 / H-15 — worker scratch reuse (ADR-H15)
Reviews: round-2 R2-02 (harness §R.3); addresses H-15 musl parallel slowdown.
Repro: harness baseline recorded 0.0.3 musl X23 default 2.80s vs 1t 1.26s
  (2.22x) and R5 5.50s; dev source already fast, so fix targets allocation churn.
Change: `src/scan.rs` count/scan/carve workers reuse per-worker scratch buffers
  via `rayon::par_iter().map_init(Vec::new, ...)`. `count_task`/`scan_task`
  resize and read into scratch; `carve_one` reuses scratch for the initial buffer
  and `grow_carve_buffer` drops buffer and releases budget permit before
  reserving/growing, preserving ADR-H15 deadlock avoidance. Retained carve scratch
  capacity is capped at 1 MiB after each candidate.
New tests: existing scan/work_budget/regress_task_plan tests cover behavior;
  no output/ordering/status/score changes.
Gate: green (full `scripts/gate.sh` on 2026-11-23: fmt/clippy/tests/docs/actionlint/deny/audit/MSRV/release/G8/G5/coverage/fuzz-smoke/review-repro/X08b/X26/G7/G9/check_status; `GATE GREEN`).
Measurement: dev release build on this host (not shipped musl): X23 default
  0.168s vs 1-thread 0.591s (0.28x), R5 0.280s, rc 0. Shipped 0.0.4 Linux glibc
  binary passes X23/R5/G8 (X23 0.158s vs 1t 0.565s, 0.28x; R5 0.310s; perf gate
  GREEN). Musl build measured but not shipped (X23 2.34x; R5 5.020s).
Residual risk / next: optional musl allocator follow-up if a static musl binary
  is required; current shipped Linux binary is glibc-linked (min GLIBC 2.34).

Task: R2-03 / H-18 — JPEG content-continuity check (ADR-H18)
Reviews: round-2 R2-03 (harness §R.3); supersedes D-45 disclosure-only closure.
Repro: D-45 recorded 5/4000 accepted byte-aligned tail swaps (0.13%,
  Wilson 95% [0.05,0.29]) as self-consistent baseline bitstreams.
Change: added conservative pixel-domain content-continuity check in
  `src/signatures/jpeg.rs` and wired it in `src/signatures/mod.rs` for baseline
  sequential JPEGs that decode and pass strict scan. Failed check returns
  `validation=partial`, `validity=suspect`, `status` unchanged, score unchanged,
  and `content_continuity ok=false`. Unsupported/progressive/arithmetic variants
  report not applicable.
New tests: existing JPEG/corpus tests pass; clean corpus 0 suspects.
Gate: green (full `scripts/gate.sh` on 2026-11-23: fmt/clippy/tests/docs/actionlint/deny/audit/MSRV/release/G8/G5/coverage/fuzz-smoke/review-repro/X08b/X26/G7/G9/check_status; `GATE GREEN`).
Measurement: clean-file control 1000 generated baseline JPEGs: 0 false suspects.
  Dev splice set (disjoint, 500, 499 carved files): 0 verified. Eval splice set
  (disjoint, 4000 generated, 3997 carved files): 2 verified, 3987 suspect,
  8 partial; Wilson 95% upper bound 0.182% (above 0.1% target). R2-03
  upper-bound acceptance criterion not met; residual is documented in D-67.
Residual risk / next: conservative threshold avoids clean false positives but
  misses some low-contrast/flat self-consistent splices; accepted PARTIAL for
  0.0.4 release with measured evidence (option A, 2026-11-23). Aggressive
  content-continuity heuristic authorized as measured follow-up prototype.

Task: R2-08 — Scenarios needing absent tools
Reviews: round-2 R2-08 (harness §R.3).
Repro: N/A (tool availability/evidence task).
Change: Ran available scenarios and recorded SKIPPED reasons for missing tools.
Measurement (2026-11-23, debug build `target/debug/lazare`): X19 PASS with real
  `mkfs.vfat`/`mkntfs` (`scripts/review_repro.py case_x19`); X20 PASS with real
  bench FAT32 image (`case_x20`); R7 PASS with real bench NTFS image
  (`case_r7`); R8 PASS with real bench FAT32/NTFS images (`case_r8`).
SKIPPED: X16(a)/X17 real `ewfacquire`/`ewfexport`/`qemu-img` images (tools not
  installed; `libewf2` package present but no acquire/export CLI); six `qpdf
  --check` X11 controls (`qpdf` not installed); 13 fuzz targets x60s with
  real-container seeds not re-run (cargo-fuzz present, opportunistic/not
  executed in session); coverage ratchet re-measurement not run
  (cargo-llvm-cov present, opportunistic).
Residual risk / next: real-tool E01/VMDK/qpdf controls remain unexecuted until
  tools/images are available; record as SKIPPED, not pass.

Task: H-14 — No fuzz targets for the new parsers
Reviews: v1:R-19, v2:N-06, v4:F-14, v5:F-10 (SRC×4)
Repro: REPRODUCED statically before the change: `fuzz/fuzz_targets`
  contained only the seven original targets; there was no target for E01,
  VHD, VMDK, split-raw name parsing, `open_image` dispatch or B-06 fragment
  joins despite the new attacker-controlled parsers in `src/image/`.
Change: added `fuzz_e01`, `fuzz_vhd`, `fuzz_vmdk`, `fuzz_split_names`,
  `fuzz_open_image` and `fuzz_fragment_join`. A hidden `fuzz_support` module
  shares bounded builders with `tests/evidence_formats.rs`, an example
  generator writes deterministic seeds, and raw passthrough keeps seed magic
  intact. Seeds include fixture-derived containers and hostile X07–X09
  samples. Real-tool containers were SKIPPED because `ewfacquire`,
  `ewfexport` and `qemu-img` are not installed. The 13 targets are listed in
  the CI fuzz matrix; the job itself remains scheduled/manual as before
  (H-30 covers push/PR wiring).
New tests: five structured-mutation property tests in
  `src/image/fuzz_support.rs` cover E01, VHD (including a hole), VMDK,
  split-raw names and `open_image` dispatch. The fuzz entry point for
  fragment joins calls `try_fragment_join` directly so libFuzzer sees panics
  that the production H-10 containment wrapper would otherwise convert.
Fuzz runtime (2026-11-22, cargo-fuzz 0.13.2, nightly
  `1.102.0-nightly`): `scripts/fuzz.sh 60 fuzz_e01 fuzz_vhd fuzz_vmdk
  fuzz_split_names fuzz_open_image fuzz_fragment_join`; six targets × 60 s,
  235,272 executions, no crash, timeout, OOM or artifact. Per-target:
  `fuzz_e01` 968, `fuzz_vhd` 79,089, `fuzz_vmdk` 48,460,
  `fuzz_split_names` 87,028, `fuzz_open_image` 6,249 and
  `fuzz_fragment_join` 13,478. No crash fixture was required because no
  failure was found. Logs are in `bench/results/fuzz/` and the counts are
  recorded in `docs/VALIDATION.md §4`.
Gate: green (fmt/clippy/tests/doc/actionlint/deny/audit/MSRV/release/repro/golden/smoke).
  G8 recheck on the release binary: s9_4m median 0.140 s, rand64m median
  0.032 s, both PASS.
Residual risk / next: fuzzing is sampling, not proof of parser safety. No
  real-tool E01/VMDK container seeds, post-change GitHub Actions run,
  Windows/musl packaged execution or new coverage measurement is claimed.
  The historical 7×60 s run was not repeated after this change.

Task: H-10 — No per-candidate or container panic containment
Reviews: v1:R-07, v2:R-07, v3:R-07, v4:F-07, v5:F-05
Repro: REPRODUCED red with a hidden test seam: the first
  `tests/panic_containment.rs` run unwound out of the rayon worker and failed
  the test; X06 previously skipped because no seam existed.
Change: candidate analyse/validate and B-06 join attempts use
  `catch_unwind(AssertUnwindSafe(…))` and produce `internal_errors[]` records
  (offset, type, message), increment `stats.internal_errors`, emit the
  incomplete `CANDIDATE_PANIC` warning and exit 3. Other candidates continue.
  `open_image_with_options` converts container-parser panics into typed
  errors. Explicit dev/release profiles keep `panic = "unwind"` (D-40).
New tests: `tests/panic_containment.rs` covers candidate containment, typed
  open errors and the profile invariant; X06 is active and verifies the CLI
  report and exit code.
Gate: green (fmt/clippy/tests/doc/MSRV/repro/golden/smoke). G8 after the
  containment wrappers: s9_4m median 0.150 s, rand64m 0.031 s.
Residual risk / next: no natural panic fixture and no fuzz runtime were used;
  containment is defence in depth only. The panic hook still prints a panic
  message to stderr before containment.

Task: H-09 — Required work budgets
Reviews: v5:F-04, v2 RT, v1/v3 R-01
Repro: REPRODUCED red before the fix: X05 reported missing flags
  `--max-work-per-candidate` and `--max-output`; `--max-candidates` and
  `--time-budget` aborted rather than producing a partial report.
Change: added a two-pass deterministic candidate budget (count per fixed
  chunk task, then allocate the exact global prefix), a per-candidate
  analyzer/validator work counter, a cumulative output cap and a latched
  wall-clock stop. Limit events emit CANDIDATE_LIMIT, WORK_LIMIT, OUTPUT_LIMIT
  or TIME_LIMIT, write a partial report and exit 3. Only TIME_LIMIT sets
  `nondeterministic_stop: true`. Report schema 2 records the new limits and
  stop flag; schema 1 strips them (D-39).
New tests: `tests/work_budgets.rs` covers all four limits, including the
  nondeterministic flag and warning incompleteness. X05 was removed from the
  expected-failure list.
Gate: green (fmt/clippy/tests/doc/MSRV/repro/golden/smoke).
Measurement: D0 used 27–41 candidates and wrote 6.3–14.3 MiB; S9-4M flood16
  used 262,144 candidates; S10 flood512/64 MiB used 129,804 candidates. Lowest
  non-triggering work limit was 8,323,072 bytes on D0 and 65,536 on the floods.
  Chosen defaults (1M candidates, 256 MiB work, 4 GiB output) did not trigger.
  G8 after the second lexical pass: s9_4m median 0.162 s, rand64m 0.031 s.
Residual risk / next: CFReDS RM#2 was not available; no claim is made for it.
  Wall-clock results are explicitly flagged as nondeterministic.

Task: H-08 — `--max-memory` must bound working memory, not output
Reviews: v1:R-01, v2:R-01, v3:R-01, v4:F-01, v5:F-01
Repro: REPRODUCED with an in-memory fixture (300 x 60 KiB JPEGs, 18 MiB of
  output against a 16 MiB cap). The original red test failed with the old
  non-blocking retention budget; the Python X01 fixture is smaller than the
  reviewer's and did not trip the old post-hoc exit by itself.
Change: carved results are now source-range descriptors plus SHA-256 and
  analysis metadata. Workers use a blocking permit budget, release and drop a
  buffer before growing it, and the write stage re-reads each range into a
  fixed scratch buffer, hashes while writing a temporary file, verifies the
  digest, then atomically renames (D-38). Mismatches emit SOURCE_CHANGED;
  oversized per-candidate requirements emit CANDIDATE_SKIPPED_BUDGET. Both are
  coded warnings with exit 3 and a report.
New tests: `tests/memory_budget.rs::{dense_successful_carves_complete_within_a_working_memory_budget,
  changed_source_is_detected_before_a_file_is_written}` (first test red).
Gate: green (fmt/clippy/tests/doc/MSRV/repro/golden/smoke).
Measurement: the 18 MiB fixture completes with all 300 files and no
  incomplete warnings. G8 s9_4m median 0.476 s before H-08 vs 0.164 s after;
  rand64m 0.033 s in both runs. The double-read path did not regress on this
  workload.
Residual risk / next: exit-3 reporting is covered by the CLI warning mapping;
  H-09 will add work/output budgets on the same warning/report path.

Task: H-06 — JPEG SOF dimensions must not drive unbounded allocation
Reviews: v2:N-02 (ONE); local source-build reproduction was weak
Repro: the OOM was not re-observed locally, but the red test proved that an
  oversized SOF reached the decoder even with a 1 KiB validator budget.
Change: `jpeg::frame_claim` reads SOF dimensions/components without decoding;
  `validate_jpeg` checks the claimed sample count against
  `--max-validator-memory` and, for Huffman frames only, against an optimistic
  entropy capacity of 512 samples per input byte (D-37).
New tests: `tests/jpeg_frame_budget.rs::{claimed_frame_above_the_validator_budget_is_not_decoded,
  implausible_entropy_claim_is_not_decoded_with_a_large_budget}` (first red).
Gate: green (fmt/clippy/tests/doc/MSRV/repro/golden/smoke).
Measurement: patched baseline JPEG at 20,000x20,000 → `unverified`, 0.010 s,
  8.9 MiB RSS; 65,535x65,535 → `unverified`, 0.009 s, 9.0 MiB RSS.
Residual risk / next: arithmetic-coded JPEGs are exempt from the entropy
  plausibility check but still obey the memory budget; structure mode is
  intentionally unchanged.

Task: H-05 — PNG decode inflation must be bounded
Reviews: v1:R-02, v2:R-02, v3:R-03, v4:F-02, v5:F-02
Repro: NOT-REPRODUCED for the OOM itself on 0.0.3-dev (R-02 already streams
  IDAT and checks IHDR first); the missing common budget flag was reproduced
  red by `tests/png_validator_budget.rs` before the fix.
Change: added `--max-validator-memory` (visible alias `--max-decode-bytes`),
  shared by PNG and later JPEG validators; report schema 2 records both the
  authoritative and legacy field names; README/CHANGELOG updated.
New tests: `tests/png_validator_budget.rs::{max_validator_memory_is_a_cli_flag,
  png_bomb_is_not_verified_with_a_small_validator_budget}` (red → green).
Gate: green (fmt/clippy/tests/doc/MSRV/repro/golden/smoke).
Measurement: X02a 1 MiB inflate claim → `partial`, 0.009 s, 8.8 MiB RSS.
  X02b 32000x32000 (1,024,032,000 raw bytes) → rejected before inflation at
  both the 256 MiB default and an explicit 1 KiB budget.
Residual risk / next: H-06 must consume the same budget for JPEG frame claims.

Task: H-11 — E01 allocations from untrusted header fields; stdin spool
Reviews: v5:F-21, v1:R-19, v2:N-06 (CONFLICT C3)
Repro: REPRODUCED — a 64 GiB-declaring E01 aborted in v5; local in-memory
  fixture now fails in 0.005 s with a typed error (`info` 12 MiB RSS, `scan`
  13 MiB RSS).
Change: `src/image/e01.rs` caps declared chunks at 64 MiB and validates
  sector size; `src/image/mod.rs` bounds stdin spooling via `--max-stdin-bytes`
  and `--spool-dir`; `src/cli.rs` exposes the new flags.
New tests: `tests/regress_e01_safety.rs::hostile_chunk_size_is_rejected`
  (red before / green after).
Gate: green (SKIPPED: real E01 tool scenarios without `ewfacquire`).
Measurement: SIGABRT → typed error, 0.005 s, ≤ 13 MiB RSS.
Residual risk / next: real libewf fixtures remain unavailable; stdin limit is
  exercised through unit-level code, not a full-pipe integration test.

Task: H-11b (R2-11) — deny indexing/unwrap/expect in image parsers
Reviews: round-2 R2-11 (harness §R.3); extends H-11.
Repro: NOT REPRODUCED as a crash; static audit found production indexing and
  error-unwrap patterns in `src/image/{mod,e01,split,vhd,vmdk}.rs`.
Change: add `#![deny(clippy::indexing_slicing, clippy::unwrap_used,
  clippy::expect_used)]` to the five image parser modules; replace production
  indexing with checked access and typed errors; keep `fuzz_support` and test
  modules under narrow justified `#[allow(...)]`.
New tests: none (lint/compile-time enforcement); existing image and regress
  tests cover behavior.
Gate: green (full `scripts/gate.sh` on 2026-11-23: fmt/clippy/tests/docs/actionlint/deny/audit/MSRV/release/G8/G5/coverage/fuzz-smoke/review-repro/X08b/X26/G7/G9/check_status; `GATE GREEN`).
Measurement: `cargo clippy --all-targets --all-features --locked -- -D warnings`
  passes; `cargo test --all-features --locked` passes.
Residual risk / next: none for R2-11.

Task: H-22 — E01 partial/damaged chunk handling
Reviews: v5:F-20 (ONE, real libewf)
Repro: REPRODUCED (in-memory) — short final chunks and damaged-chunk policy
  were demonstrated with generated EWF sections. Real `ewfacquire` fixtures
  are SKIPPED because the tool is not installed.
Change: `src/image/e01.rs` reads the logical final-chunk length, accepts both
  checksum variants and routes inflate/checksum failures to
  `--on-read-error`; `src/image/mod.rs` records unreadable ranges and wraps raw
  and split sources in a per-sector error policy. On `abort`, E01 and raw
  readers record the failed range before returning an error, and the CLI writes
  a schema-2 partial report containing `READ_ABORTED` before propagating exit 1.
New tests: `tests/regress_e01_safety.rs::partial_final_chunk_is_tolerated`
  (red before / green after), `damaged_chunk_is_reported_and_outputs_are_not_verified`,
  and `abort_writes_partial_report_and_exits_one` (red first: no report was
  written). Two `src/image/mod.rs` unit tests use a failing mock `ImageSource`.
Gate: green, 123 tests, 34 repro scenarios, 0 failures/2 SKIPs/0 XPASS, G7 green;
  G8 PERF GREEN (s9_4m median 0.151 s, rand64m median 0.034 s). X16 now checks
  zero-fill, abort and skip against the same damaged E01 fixture.
Measurement: hard failure → short tail readable as zeros; damaged chunks no
  longer abort under the default policy; abort exits 1 with a partial report.
Residual risk / next: real libewf and multi-segment `.E02` fixtures remain
  SKIPPED because `ewfacquire` is unavailable; Windows, real block devices and
  raw-device error injection are not tested. VHD/VMDK readers keep their own
  container-specific error semantics and are not wrapped by `PolicySource`.

Task: H-25 — Container identity in reports
Reviews: v5:F-26 (RT/SRC)
Repro: REPRODUCED — X22 showed stdin `unchanged=true` with null
  `modified_unix`, no `logical_size`, and a logical `size` paired with a
  physical `size_after` for containers.
Change: `SourceIdentity` now records per-file size and mtime; `ScanContext`
  carries the resolved format and physical size; schema-2 `input` adds
  `logical_size`, `logical_size_after`, `physical_size`, `physical_size_after`,
  `format` and `files[]`. Legacy `size`, `size_after`, mtime fields and schema 1
  are unchanged. Stdin `unchanged` is now null because there is no stable
  backing path.
New tests: `tests/evidence_formats.rs` compressed-E01 and VMDK identity tests,
  plus the updated stdin test (red first: `left: Null` for `format` and the new
  fields). `tests/cli_contract.rs::emitted_report_matches_the_published_schema`
  checks the new `input` and `input_file` definitions.
Gate: green, 125 tests, 34 repro scenarios, 0 failures/2 SKIPs/0 XPASS, G7 green;
  G8 PERF GREEN (s9_4m median 0.146 s, rand64m median 0.033 s). X22 now builds
  a compressed E01 and a monolithicSparse VMDK and was removed from xfail.
Measurement: compressed E01 and sparse VMDK report logical capacity from the
  container header and physical bytes from their backing files; `unchanged`
  stays true when those files are stable. Stdin reports equal logical/physical
  spool sizes, no backing files, and `unchanged: null`.
Residual risk / next: `input.files[]` lists backing files, not byte-level
  resolved grain/extent maps; no libewf-made multi-segment `.E01`/`.E02`
  fixture was available. The logical size is fixed at open time for containers
  and is not re-read from a changed descriptor during the run.

Task: H-26 — Surface unparsable volumes
Reviews: v5:F-13 (RT)
Repro: REPRODUCED — X19 built a 98 MiB FAT32+NTFS disk with a corrupted
  NTFS `$MFT`. The scan exited 0 with no warning; `info`/`volumes[]` showed
  only one volume. Red tests also showed the single-volume fallback saying
  "no FAT32/NTFS filesystem found" although an NTFS boot sector was present.
Change: `VolumeSet.errors` is now a structured `VolumeParseError` with
  partition index, byte offset and underlying reason. `probe()` wraps NTFS and
  FAT32 parser failures with the recognised boot sector and byte offset.
  `scan` emits `VOLUME_PARSE_FAILED` warnings (coded as incomplete ⇒ exit 3)
  even when another volume parses, and adds `may_contain_allocated: true` to
  the fallback `unsupported` region. `info` still exits 1 but now reports the
  specific cause.
New tests: `tests/volume_parse_errors.rs` has three red-first cases covering
  the multi-volume warning/region contract, the specific
  `FS_DETECTION_FAILED` message, and `info` exit 1 with the cause. Before the
  fix the multi-volume case exited 0 (`left: Some(0)`, `right: Some(3)`), the
  fallback message was generic, and `info` hid the reason. X19 now asserts the
  same contract and was removed from xfail.
Gate: green, 128 tests, 34 repro scenarios, 0 failures/2 SKIPs/0 XPASS, G7 green;
  G8 PERF GREEN (s9_4m median 0.138 s, rand64m median 0.033 s). S8/S8b still
  do not abort: a degraded scan finishes with exit 3 and `info` fails with
  exit 1 and an explicit reason.
Measurement: the real X19 fixture uses `mkfs.vfat`/`mkntfs` and the corrupted
  NTFS partition at byte 34,603,008. The deterministic Rust fixture uses a
  synthetic NTFS boot sector at byte 1,048,576 for the single-volume path.
Residual risk / next: recovery of allocated metadata inside an unparsable
  volume remains unavailable; the run only declares that the raw fallback
  mixes allocated and deleted bytes. No backup-boot-sector, `$MFTMirr` or
  `$ATTRIBUTE_LIST` fallback was added.

Task: H-27 — Faithful `regions[]` coverage
Reviews: v5:F-16 (RT + SRC)
Repro: REPRODUCED — the baseline X20 on `bench/images/all-deleted_fat32.img`
  returned `regions overlap or are unsorted`. The v5 report summed scanned
  rows to 102,760,448 B against 95,367,168 B actually scanned; `info --json`
  reported a 64 MiB free region when only 59.4 MiB was free.
Change: `scan::plan_extents` is public and supplies the exact scanner extents
  to `VolumeSet::regions_with_plan`. Regions now contain the merged free
  extents, the allocated complement, gaps and unsupported partitions as
  disjoint, sorted, whole-image-covering rows. Every scanned row carries the
  scanner `extent_id`; additive `summarized` identifies rows merged by
  `--max-regions` (default 4096, 0 = unlimited). A `mixed` kind is used only
  when summarisation joins different row kinds. Summarisation never changes
  coverage or the sum of scanned lengths; when scanned/unscanned states
  alternate more often than the requested cap, exact accounting wins over
  the soft cap.
New tests: `tests/region_coverage.rs` has three red-first CLI cases. Before
  the fix they failed with `region 0 starts at 1048576, expected 0`, a
  whole-volume `info` free row, and clap rejecting `--max-regions`. X20 was
  strengthened to assert full coverage, all additive fields, real free
  extents, exact report/stats byte sums and a raw-mode cap control; it was
  removed from xfail.
Gate: green, 131 tests, 34 repro scenarios, 0 failures/2 SKIPs/0 XPASS, G7 green;
  G8 PERF GREEN (s9_4m median 0.167 s, rand64m median 0.032 s). Carving output,
  scores, emission, output names, CSV and schema 1 are unchanged.
Measurement: on the FAT32 benchmark image the new report has 16 disjoint
  regions covering all 67,108,864 bytes; auto mode sums 66,087,936 scanned
  bytes, allocated mode 3,118,080, raw mode 67,108,864, and
  `--partition largest --no-gaps` 63,990,784 — each equal to `bytes_scanned`.
Residual risk / next: the merged `mixed` kind is additive schema-2 metadata;
  consumers that reject an unknown enum value must stay on schema 1 or avoid
  `--max-regions` values that force summarisation. No output or scan behavior
  changed.

Task: H-28 — Cooperative SIGINT/Ctrl-C stop
Reviews: v5:F-14 (RT), v2:A-13 (SRC), docs `ARCHITECTURE.md`
Repro: REPRODUCED — X21 signalled the unmodified `target/release/lazare`
  directly and failed with `exit -2 after SIGINT (expected 4)`; no report was
  written. The test note about non-interactive shell background jobs was
  followed by spawning the child directly.
Change: `ctrlc` 3.5.3 installs one process-wide handler. The first signal
  latches shared state that joins the existing wall-clock stop checks at
  candidate counting, carving, fragment recovery and output writing; the
  second signal exits 130. `run_scan` emits schema-2 `interrupted: true` and
  an `INTERRUPTED` warning, and `cli::scan` returns 4. `partial_report`
  carries the flag when a signal precedes a read-error abort. Schema 1 drops
  the new field.
Evidence: after the fix X21 passed with exit 4, schema 2, `interrupted: true`,
  an `INTERRUPTED` warning and no `.tmp` files. A direct control with two
  signals 0.02 s apart exited 130 and wrote no report. The full gate reported
  131 tests, 34 scenarios, 0 failures/2 SKIPs/0 XPASS, GOLDEN GREEN and
  **GATE GREEN** (`/tmp/opencode/gate_h28.log`); `scripts/perf_gate.py`
  reported **PERF GREEN**, s9_4m median 0.156 s and rand64m median 0.039 s
  (`/tmp/opencode/perf_h28.log`). X21 was removed from xfail.
Residual risk / next: the handler is process-wide, so library callers that do
  not install it pass `interrupt: None`. No packaged Windows binary was
  available to execute; Windows Ctrl-C support is a source/dependency claim
  only. No lockbox, full benchmark or `dist/` rebuild was run.

Task: H-29 — B-06 burned the budget and accepted a false splice
Reviews: v1:R-20, v2:N-07, v4:F-16, v5:F-24 (SRC/RT); harness §H-29.
Repro: REPRODUCED on the 0.0.3-dev source and release binary. Red evidence
  retained in `/tmp/opencode`: schema validation lacked `alternatives`, the CSV
  header lacked the trailing column, S12 failed with `file A not recovered
  exactly`/`file B not recovered exactly`, and strengthened X15 failed with
  `realistic: 1 stitched output(s) are not the source files`. The false PDF
  stitch joined tail `4085248`; the planted tail was at `3773952`.
Change: `--max-frag-candidates` now counts head probes and join attempts, while
  `--frag-time-limit` is a flagged wall-clock safety net. Contiguous, gap-free
  carves are not deep-probed except when truncated, containing filler, or PDFs
  with multiple footers; footer indexing is deferred until a head needs it.
  Per-head filler/header flags score the skipped gap, joins are ranked by
  unexplained gap then evidence strength, and only `validity == verified`
  stitches are emitted under the H-10/H-05/H-06 boundaries. Accepted stitches
  record an additive `alternatives` count in JSON and CSV.
Measurement: `scripts/fragment_profile.py --lazare target/release/lazare
  --corpus bench/corpus --work target/fragment-profile --out
  bench/results/d1_fragment_profile.json` produced recall 4/6 = 0.667, Wilson
  95% [0.299993, 0.903229]; splice rate 0/4 = 0.0, Wilson 95% [0.0, 0.489891];
  junk-FP 0/24 = 0.0, Wilson 95% [0.0, 0.137976]. The release binary SHA-256 is
  recorded in the JSON file. No tuning followed this measurement.
Evidence: strengthened X15 passed: bait 0 stitches; ordinary image had no
  `FRAGMENT_*` warning, 20 identical carved outputs and runtime within 10% of
  the plain scan; realistic layout recalled all 3 exact source files (JPEG,
  PNG, PDF); `--threads 1` matched the default report and output hashes.
  Final gate: 134 tests, 34 scenarios, 0 failures/2 SKIPs/0 XPASS, GOLDEN GREEN
  and **GATE GREEN** (`/tmp/opencode/gate_h29.log`); `scripts/perf_gate.py`
  reported **PERF GREEN**, s9_4m median 0.145 s and rand64m median 0.035 s
  (`/tmp/opencode/perf_h29.log`). X15 was removed from xfail.
Residual risk / next: the D1-style profile is small and its confidence
  intervals are wide; D2–D7 and the frozen lockbox were not touched. Only two
  fragments and no metadata/runlist-assisted reassembly are supported. No new
  coverage measurement, full benchmark, `dist/` rebuild or tag was run.

Task: H-30 — Gates G7–G9 absent and CI did not enforce the guide
Reviews: v1:R-09, v2:R-09, v3:R-09, v4:F-09, v5:F-11 (SRC×5).
Repro: static evidence before the change — `scripts/gate.sh` had G0-G6 plus G7
  golden but no G8/G9, no coverage or fuzz invocation, and `.github/workflows/ci.yml`
  ran fuzz only on `schedule`/`workflow_dispatch`; the packaged Windows exe was
  built but never executed and no SBOM was produced.
Change: `scripts/gate.sh` now runs fmt, clippy, tests, rustdoc, actionlint,
  deny/audit, MSRV, release build, G9 (`bench/render_docs.py --check`), G8
  (`scripts/perf_gate.py` with committed baseline ratios), coverage (floor 70),
  fuzz smoke (13 targets, 60 s each by default), G7 golden, X01-X24 repro and
  benchmark smoke. CI adds a full-gate job, an explicit repro job, push/PR fuzz
  smoke, packaged Windows and musl execution jobs, coverage at 70% and an SPDX
  SBOM artifact. `scripts/perf_gate.py` gained `--strict`; relative regressions
  are reported by default because shared runners are noisy. X15 compares the
  median of nine paired B-06/plain runtime ratios after one discarded warm-up
  pair, instead of independently sorted medians or three pairs. Both earlier
  forms were sensitive to scheduler noise on clean builds: a three-pair run
  during the final gate produced a false X15 failure (ratio 1.176) despite
  identical outputs and no fragment warning.
Gate-efficacy test: performed in detached worktree `/tmp/opencode/h30-efficacy`
  with `LAZARE_FUZZ_SECONDS=1 LAZARE_COVERAGE_MIN=0` to keep the test short.
  Every reintroduction was applied to a clean worktree and the gate was run:
  H-05 (`let max_decoded = u64::MAX`) failed `tests/png_decode_budget.rs` with
  `expected a validator-budget note, got: ["PNG zlib stream did not terminate"]`
  (`/tmp/opencode/gate_efficacy_h05.log`); H-07 (per-`%%EOF` full-prefix rescans
  and a 4 KiB look-ahead) failed X04 with `took 25.38s for 4096 EOF markers`
  (`gate_efficacy_h07.log`); H-08 (retaining carved outputs against
  `--max-memory`) failed `dense_successful_carves_complete_within_a_working_memory_budget`
  with `retaining carved output would exceed --max-memory 16.0 MiB`
  (`gate_efficacy_h08.log`); H-17 (CRC check reported ok and no Partial return)
  failed `signatures::png::tests::reports_bad_crc_but_keeps_file` at
  `assertion failed: a.integrity_failed()` (`gate_efficacy_h17.log`). All four
  gates exited nonzero; the worktree was removed afterwards.
Local evidence: `LAZARE_FUZZ_SECONDS=1 scripts/gate.sh` reported G9 GREEN for
  48 scan options, G7 GOLDEN GREEN, PERF GREEN (s9_4m 0.158 s / 0.403x baseline;
  rand64m 0.030 s / 1.001x), coverage complete at 70%, 13 fuzz targets × 1 s,
  34 scenarios with 0 failures/2 SKIPs/0 XPASS and GATE GREEN
  (`/tmp/opencode/gate_h30_smoke.log`). A full `scripts/gate.sh` run with the
  default 60 s fuzz budget reported G9 GREEN, G7 GOLDEN GREEN, PERF GREEN
  (s9_4m 0.154 s / 0.392x baseline, rand64m 0.030 s / 1.001x), coverage
  complete at 70%, 18,942,273 fuzz executions, 34 scenarios with 0
  failures/2 SKIPs/0 XPASS and **GATE GREEN** (`/tmp/opencode/gate_h30_final.log`).
  The pushed HEAD's GitHub run ID is recorded in `docs/VALIDATION.md`.
Residual risk / next: GitHub run `45035152791` on `39f4506` completed **failure**
  (8 jobs success, 18 failure), including the release gate, repro assertions,
  all 13 fuzz targets, Windows tests and both packaged-binary smokes. The
  final-head run `45095456201` on `6411fea` also completed **failure** (9 jobs
  success, 18 failure), with the same 18 failing job categories. The log
  endpoint returned `403 Must have admin rights to Repository.`, so no remote
  failure cause is claimed. The 0.0.3 packaged binaries were rebuilt from local
  tag `v0.0.3`; the Windows binary was executed under Wine only. No green CI at
  final HEAD, lockbox regeneration or full-benchmark rerun is claimed; the
  `v0.0.3` tag was pushed to origin (confirmed 2026-11-23). `v0.0.4` release
  commit `3ea4728` is tagged locally; tag push is pending after green CI
  evidence is recorded (R2-10).

Task: H-31 — Status labels overstated or inconsistent
Reviews: v1:R-15, v2:N-04 and v5:F-12.
Repro: static evidence before the change — A-03 was DONE in `PROGRESS.md` but
  MITIGATED in `REVIEW_RESPONSE.md`; C-09 was PARTIAL vs OPEN; A-03, A-04,
  A-06, A-13, A-14, A-10, D-01 and D-03 were overstated; `PROGRESS.md` had a
  second, incomplete H-xx table and `REVIEW_RESPONSE.md` had no H-xx table.
Change: `scripts/check_status.py` parses the guide table in both documents,
  both H-xx tables, and the explicit links from DONE/FIXED guide items to
  CLOSED H-xx findings with a commit and an existing test/control path. It is
  wired into `scripts/gate.sh` and a CI job. The statuses were relabelled, the
  duplicate table was removed, and one H-01…H-34 row now exists in each
  document.
Red evidence: before documentation changes the checker exited 1 with
  `STATUS FAIL: section heading not found`
  (`/tmp/opencode/status_red_before_docs.txt`). After the fix, temporary copies
  with A-10 marked `DONE`/`FIXED` exited 1 with `A-10: linked H-34 is OPEN, not
  CLOSED` and `A-10: linked H-34 has no commit hash ('-')`
  (`/tmp/opencode/status_red_wrong_label.txt`); the real documents were
  untouched by the control. The final command printed
  `STATUS GREEN: 38 guide IDs and 34 harness IDs agree between documents;
  DONE/FIXED links verified`.
Gate: the final H-31 tree ran `scripts/gate.sh` with the default 60 s fuzz
  budget: G9 GREEN for 48 options, STATUS GREEN, G7 GOLDEN GREEN, 70% coverage,
  13 fuzz targets × 60 s with 16,964,405 executions, 34 scenarios with 0
  failures/2 SKIPs/0 XPASS and **GATE GREEN**
  (`/tmp/opencode/gate_h31_final.log`). G8 reported s9_4m 0.147 s / 0.376x
  baseline and rand64m 0.035 s / advisory 1.161x; no threshold was changed.
Residual risk / next: H-01 remains BLOCKED until the user supplies
  `docs/guide.md`; H-04, H-33 and H-34 remain open in their own findings.
  This is a documentation/process fix: no CLI, JSON/CSV, score, warning code,
  default or frozen result changed.

Task: H-32 — Evidence cited in the documents is not in the tree
Reviews: v1:R-14, v2:N-08, v3:R-09 and v4:F-15.
Repro: static red evidence before the change — `git check-ignore -v` showed
  `bench/results/fuzz/`, `bench/results/coverage/`, `bench/results/lockbox-v1/`,
  `bench/results/full-0.0.2/`, `bench/lockbox/` and `bench/results/*.log` were
  excluded; `bench/results/EVIDENCE.md` and `bench/lockbox.log` did not exist;
  `docs/VALIDATION.md` did not cite a manifest
  (`/tmp/opencode/h32_static_red.txt`).
Change: `bench/results/EVIDENCE.md` lists 47 artefact digests and the bundle
  checksums; `bench/results/EVIDENCE.sha256` is a `sha256sum`-compatible
  manifest; `bench/results/evidence-bundle-0.0.2.tar.gz` prepares those
  artefacts for the user to publish. `bench/lockbox.log` is explicitly
  reconstructed from `docs/VALIDATION.md`, not independently observed.
  `docs/VALIDATION.md` now cites the manifest and labels historical fuzz,
  audit and coverage figures without retained raw logs as **author-reported**.
Red evidence: extracting the bundle into an empty directory and running
  `sha256sum -c bench/results/EVIDENCE.sha256` verified all 47 entries
  (`/tmp/opencode/h32_bundle_verify.txt`). No lockbox dataset or result was
  regenerated; the 1.8 GiB dataset itself is not bundled, only its checksum
  files and one-shot execution results.
Gate: the H-32 candidate tree ran `scripts/gate.sh` with the default 60 s fuzz
  budget: G9 GREEN, STATUS GREEN, G7 GOLDEN GREEN, 70% coverage, 13 fuzz targets
  with 17,940,194 executions, 34 scenarios with 0 failures/2 SKIPs/0 XPASS and
  **GATE GREEN** (`/tmp/opencode/gate_h32_final.log`). G8 reported s9_4m
  0.152 s / 0.387x baseline and rand64m 0.027 s / 0.887x baseline; no threshold
  was changed.
Residual risk / next: the bundle is prepared but not published; only the user
  can attach it to a release or data repository. Remote GitHub job logs remain
  unavailable, so no failure cause is claimed. No CLI, JSON/CSV, score,
  warning code, default or frozen benchmark value changed.

Task: H-33 — Documentation drift
Reviews: v1:R-14, v2:N-10 and v5:F-17.
Repro: a pre-fix `grep` run was committed verbatim as
  `docs/baseline/h33_static_red.txt`. Its key lines were
  `README.md:416: - Lazare is significantly faster in the unallocated
  configuration ...`, `README.md:460: - 318/318 files 'complete', successfully
  opened and verified with Pillow ...`, and `--- fuzz tree entry absent ---
  ABSENT`. It also recorded `git grep -n "/home/kali" ... | wc -l` as 4879 lines
  in generated ground truth, frozen results and working documents.
Change: the speed sentence was deleted and replaced with a reference to the
  generated timing table; the CFReDS line now says the files were structurally
  parsed, not verified (see `validity`), with published counts and hashes
  unchanged; `fuzz/` was added to the README tree; `docs/REPORT.md` keeps the
  published figure and gains an honesty note that "verified" was a historical
  structural check, not pixel decoding; D-57 records the `/home/kali` caveat
  without editing frozen artefacts.
NOT-REPRODUCED: the pre-fix grep output records
  `README.md:132 --max-truncated-size`, `README.md:133 --max-memory`,
  `README.md:468 "A PNG chunk-CRC mismatch is now an integrity failure"`,
  `README.md:502 fragment_recovery.rs`, and F-17 evidence at
  `src/report.rs:57 "validation"` plus
  `docs/report.schema.json:324 "validity"`. These review items were already
  corrected before H-33; no further code change was made for them.
Red evidence: `docs/baseline/h33_static_red.txt` is the unchanged pre-fix
  output. Green evidence: `python3 bench/render_docs.py --check` reports
  `G9 GREEN: 48 scan options match README` and `python3 scripts/check_status.py`
  reports `STATUS GREEN` after the status rows were updated; `actionlint` exited
  0 with no findings.
Gate: the final H-33 tree ran `scripts/gate.sh` with the default 60 s fuzz
  budget: G9 GREEN, STATUS GREEN, G7 GOLDEN GREEN, 70% coverage, 13 fuzz targets
  with 17,365,967 executions, 34 scenarios with 0 failures/2 SKIPs/0 XPASS and
  **GATE GREEN** (`/tmp/opencode/gate_h33_final.log`). G8 reported s9_4m
  0.164 s / 0.419x baseline and rand64m 0.046 s / advisory 1.531x; no threshold
  was changed.
Residual risk / next: the historical `/home/kali` paths remain as provenance by
  decision D-57; regenerating them would change frozen hashes, so no edit was
  made. No CLI, JSON/CSV, score, warning code, default, warning meaning,
  emission, output name or frozen benchmark value changed.

### Task: H-12b — lazy scan task planning (round 2)

Reviews: round-2 verification of H-12 (`harness.md` §R.3 R2-01).
Repro: REPRODUCED on the packaged `dist/lazare-linux-x86_64` and on the
  source-built library. `python3 /tmp/opencode/x08b_red.py dist/lazare-linux-x86_64`
  (512 TiB `ZERO` extent, `RLIMIT_AS=1 GiB`, `--time-budget 5`) exited `-6`
  after 0.47 s with `memory allocation of 1342177280 bytes failed` and no report
  (`/tmp/opencode/x08b_red.txt`). The red Rust test
  `tests/regress_task_plan.rs::declared_size_plan_is_lazy_and_honours_the_time_budget`
  aborted with the same allocation message when run under a 1 GiB address-space
  limit (`/tmp/opencode/r2_01_red_rust.txt`). Cause confirmed at
  `prepare_scan_plan`/`build_tasks`: one `Task` per 4 MiB chunk is pushed into a
  `Vec` before any budget or interrupt can be checked (~10 MiB per TiB).
Change: `src/scan.rs` now plans from `TaskPlan`/`TaskIter` over resolved extents,
  counts/quota-scans 64 tasks per batch, computes totals arithmetically, checks
  the stop state during planning, and reuses the iterator for fragment footer
  scanning. Added `scripts/repro_x08b.py`, `scripts/repro_x26.py` and wired both
  into `scripts/gate.sh`; added D-64 and an Unreleased CHANGELOG entry.
New tests: `tests/regress_task_plan.rs::declared_size_plan_is_lazy_and_honours_the_time_budget`
  aborted before the fix and passes after; X08b and X26 are red/green as
  recorded above and in `docs/DECISIONS.md` D-64.
Gate: green (full `scripts/gate.sh` on 2026-11-23: fmt/clippy/tests/docs/actionlint/deny/audit/MSRV/release/G8/G5/coverage/fuzz-smoke/review-repro/X08b/X26/G7/G9/check_status; `GATE GREEN`).
Measurement: before 512 TiB → SIGABRT at 641.6 MiB RSS in 0.47 s with no report;
  after → exit 3, 5.01 s, 28.0 MiB peak RSS with a valid report under
  `RLIMIT_AS=1 GiB`. X26 → typed errors at ~10 MiB RSS for VHD, E01 and the
  100,000-segment split set.
Residual risk / next: none for H-12b. Wired X08b/X26 into the gate so a return
  to eager planning fails automatically; `dist/` remains 0.0.3 until R2-10.

### Task: H-01 — 924-line acceptance guide committed

Reviews: v1:R-12, v2:R-12, v3:R-13, v4:F-10, v5:F-18.
Repro: `docs/guide.md` was absent; the red check is preserved in
  `/tmp/opencode/h01_red.txt`. The supplied file had the expected size and
  digest before any repository change.
Change: copied `/home/kali/guide.md` verbatim to `docs/guide.md`; added D-63,
  closed the H-01 rows in both status documents, and removed the two now-stale
  "guide missing" blocker bullets from this file.
New tests: `test -f docs/guide.md` failed before and passes after; `wc -l` and
  `sha256sum` are the acceptance checks, and `cmp` proves byte equality.
Gate: green (see the full `scripts/gate.sh` output recorded by this commit).
Measurement: before absent → after 924 lines, SHA-256
  `2a7307e1a4503d0830a5cdbc5d469ea347255414357b10e62405ad3f3afb1cc5`.
Residual risk / next: none for H-01. The guide is a document only; no CLI,
  JSON/CSV, score, warning code, default, frozen result or binary changed.

### Task: H-34 — A-10 quality limits

Reviews: v2:N-05 (heuristic counts near `a6203c4`), with v1/v3/v5 calling A-10
mostly or confirmed. The review asked for a tool check before acting.

Repro: `clippy.toml` had no `too-many-lines-threshold`. With an explicit
  `-W clippy::too_many_lines` and threshold 120, clippy reported 15 non-test
  functions over the limit (largest `cli::scan` 360 lines, `scan::run_scan` 307,
  `scan::recover_fragments` 329) plus one 121-line test. Enabling
  `missing_docs`, `pedantic` and `too_many_lines` together reported 698 warnings.
  The verbatim inventories are `docs/baseline/h34_static_red.txt` and
  `docs/baseline/h34_static_red_all.txt`.

Change: long functions were split into behavior-preserving helpers. `cli::scan`,
  `scan::run_scan`, `carve_one`, `postfilter`, `write_outputs`, `recover_fragments`,
  `fs::{fat32,ntfs}::parse`, `signatures::{jpeg,png,pdf}::analyze` and
  `pdf_validate` now delegate to named phases. `FragmentScanState` captures
  `Instant::now()` at `recover_fragments` entry, so classification reads remain
  inside the `--frag-time-limit` safety net exactly as before. The public API
  gained `#![warn(missing_docs)]` and complete documentation; pedantic stage 1
  enables eight low-risk readability lints. Numeric-cast and API-ergonomics
  stages are deferred in D-58 rather than hidden behind blanket allows. Every
  retained `too_many_arguments` allow has a justification comment; the sole
  `too_many_lines` allow is test-only and justified in the test file.

Preservation checks: the `WORK_LIMIT` message was byte-compared with
  `HEAD:src/scan.rs`; the full set of string literals in `src/scan.rs` is an
  exact multiset match with `HEAD`; G7 golden output, warning codes and
  insertion order, budget/work-unit semantics, panic-probe sites, source-read
  order, SIGINT handling and report fields were unchanged in the full gate.

Green evidence: `docs/baseline/h34_static_green.txt` records zero warnings for
  the explicit 120-line check, `missing_docs`, staged pedantic clippy and
  `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked`, plus the passing
  `cargo test --all-features --locked` summary.

Gate: the final H-34 tree ran `scripts/gate.sh` with the default 60 s fuzz
  budget: G9 GREEN, STATUS GREEN, G7 GOLDEN GREEN, 70% coverage, 13 fuzz targets
  with no crashes, 34 repro scenarios with 0 failures and 0 XPASS, and
  **GATE GREEN**. G8 thresholds were not changed.

Residual risk / next: pedantic stage 2 (numeric casts) and stage 3 (API
  ergonomics) remain deliberately unapplied and are recorded as deferred in
  D-58. No non-test function exceeds 120 lines. No CLI, JSON/CSV, score,
  warning code, default, warning meaning, emission, output name or frozen
  benchmark value changed.

### Conflict measurements (C1-C13)

- **C1 (JPEG splice rate).** `scripts/jpeg_splice_property.py` on the
  unmodified `606863d` build: 218/1,000 splices received `validation=decoded`,
  rate 0.2180, Wilson 95% [0.1935, 0.2446] (`docs/baseline/jpeg_splice_v0.0.2.txt`).
  After the partial H-18 fix the same protocol gave 1/1,000, rate 0.0010,
  Wilson 95% [0.0002, 0.0056]. The final 4,000-pair run gave 5/4,000, rate
  0.0013, Wilson 95% [0.0005, 0.0029]. D-45 closes the finding by disclosing
  the residual accepted cases rather than adding an unreliable detector; the
  reviewer's 21.8% conflict is resolved, but the 0.1% boundary is not met at
  the upper CI.
- **C2 (PDF `%%EOF` cost).** Current source build, `--threads 1`, canonical
  revision-like fixture at 61,550,637 B: E=1 0.005 s, E=4,096 0.331 s,
  `%%EOX` control 0.139 s (median of 3). Reviewer figures were 18.05-19.2 s;
  v4's milder fixture was always fast. H-07 is closed; outputs unchanged.
- **C5 (parallel carve).** 4 MiB JPEG-header flood, median of 3: glibc source
  build 1 thread 0.542 s vs default 0.364 s; packaged 0.0.2 musl binary
  1 thread 0.764 s vs default 2.491 s (3.26x slower). This confirms the v2
  `dist/`-only hypothesis; allocator changes are out of scope without
  STOP-AND-ASK. H-15 remains measured/musl-only, not tuned.
- **C13 (function length / README drift).** The reviewer's heuristic counts
  (for example `cli::scan` ≈270) and the tool check at threshold 120 agreed that
  long functions existed; the observed pre-fix tool inventory was larger
  (`cli::scan` 360, 15 non-test functions over the limit). `README.md` had the
  speed and Pillow "verified" claims and lacked the two flag rows; all four
  items are recorded in `docs/baseline/h33_static_red.txt`, with already-fixed
  items marked NOT-REPRODUCED. H-33 and H-34 are closed; no frozen figure changed.
- **Repro baseline.** `docs/baseline/harness_repro_v0.0.2.txt` preserves the
  reviewer-reported v0.0.2 values and the locally executed 0.0.3-dev red
  run: 34 scenarios, 0 failures, 3 SKIP, 0 XPASS; xfail file
  `X05,X14,X19,X22,X15,X20,X21`.

## Blockers / open questions (current)

- Current-HEAD CI run `47734888640` at `224ce77` (2026-12-07) completed
  **success** (30/30 jobs), including `test (windows-latest)` with Tests and the
  release gate (`DIST OK version=0.0.4`). The previous run `47730265442` at
  `44d00fe` failed only on the Windows clippy `PathBuf` warning and the stale
  dist, both fixed in `7a7d575`/`224ce77`. Historical: run `45929051498` at
  `7d5c47a` (2026-11-27) completed **success** (27/27 jobs), archived in
  `bench/results/ci_run_45929051498*.json`; checksums in
  `bench/results/EVIDENCE.sha256`. The first push (`45927399604`
  at `1280fa2`) failed 5/27 jobs because hosted runners had no Pillow: the
  eight image-oracle tests in `tests/regress_repair_images.rs` failed exactly as
  reproduced locally with a `python3` shim lacking `PIL`. CI now installs
  `Pillow==12.2.0`, and the tests discover `python3`, `python` or `py -3`.
  Job logs remain unavailable via public API (403); status/conclusions and
  annotations only. Prior green reference: `45332545060` at `7513301` (27/27).
- R2-03/H-18: content-continuity check added, but eval splice upper bound
  0.182% is above the 0.1% target (D-67). **Accepted PARTIAL for 0.0.4 release
  by user (2026-11-23, option A)** with measured evidence recorded honestly;
  aggressive continuity heuristic authorized as measured follow-up prototype
  (not a default change without FP/upper-bound evidence).
- R2-08: X19/X20/R7/R8 re-run with available real tools/images PASS
  (2026-11-23). 13 fuzz targets x60s each re-run with cargo-fuzz 0.13.2 /
  nightly 1.102.0-nightly (fat32_boot, fuzz_e01, fuzz_fragment_join,
  fuzz_open_image, fuzz_split_names, fuzz_vhd, fuzz_vmdk, jpeg, ntfs_boot,
  ntfs_mft, partition_table, pdf, png): no crashes observed; fuzz corpus
  changes not committed. Coverage ratchet re-measured 2026-11-23: 75.25%
  (8659/11507), floor 60% PASS (`scripts/coverage.sh`, cargo-llvm-cov).
  Remaining R2-08 items SKIPPED with reasons: X16(a)/X17
  (ewfacquire/ewfexport/qemu-img missing), qpdf X11 controls (qpdf missing),
  wine64-real runner missing.
- 0.0.4 dist binaries rebuilt from `7a7d575` and `DIST OK` (the earlier
  `3ea4728` build was superseded); shipped Linux is glibc-linked (min GLIBC
  2.34) because musl failed X23/R5. Green CI `47734888640` (`224ce77`, 30/30)
  recorded; `v0.0.4` tag pushed to origin. The committed Windows binary was
  executed by the packaged-binary smoke job on `windows-latest` in that run.
- Coverage re-measured 2026-11-23 (cargo-llvm-cov, `scripts/coverage.sh`): 75.25% (8659/11507 lines), floor 60% PASS. No 80% claim.
- Scientific benchmarks C-02, C-09 incomplete; C-06/C-07 partial; D2–D7 remain
  OPEN/PARTIAL. README conclusions apply only to D1.

## Harness baseline (2026-11-21)

- Harness: `harness.md` copied to repo root (745 lines, `HARNESS-EOF` verified).
- `docs/guide.md`: supplied by the user in round 2 and committed verbatim
  (924 lines, sha256 `2a7307e1a4503d0830a5cdbc5d469ea347255414357b10e62405ad3f3afb1cc5`);
  H-01 is closed. This bullet is historical context for the 2026-11-21 baseline.
- Baseline: `606863d` (clean tree) = `a6203c4` + R-01/R-02 commit.
- P0.1 environment (2026-11-21): cargo/rustc 1.100.0; rustup auto-installed
  toolchain from `rust-toolchain.toml`; tools present: mkfs.vfat, mkntfs, mcopy,
  mdel, ntfs-3g, foremost, scalpel, photorec, cargo-fuzz, cargo-deny,
  cargo-audit, cargo-llvm-cov, python3/Pillow/pypdf/numpy; missing:
  ewfacquire, ewfverify, qemu-img, qpdf, pdftoppm.
- P0.2/P0.9 started: harness placed in root; gate header updated;
  `scripts/check-msrv.sh`, `scripts/check_commit_ids.sh` added;
  `review_repro.py` now treats SKIP as non-failure unless `--require-all`;
  `rust-toolchain.toml` added; `build.rs` emits `LAZARE_GIT_COMMIT`; Cargo
  version set to `0.0.3-dev`; repository URL fixed; `dist/README.md` was
  marked stale then, and the 0.0.3 release rebuild above supersedes it.

## Open xfail tests / scenarios

- R2-03 eval upper-bound target not met (0.182% > 0.1%); tracked as PARTIAL
  H-18/D-67 rather than xfail (option A, 2026-11-23). Aggressive prototype not
  promoted to default without FP/upper-bound evidence. D-67-style clean control
  1000 re-confirmed 0 suspects; harder hard-edge/text synthetic control 44/1010
  suspects on current conservative check (not D-67 class).

## New findings outside this harness (N-xx + evidence + proposed priority)

| ID | Pri | Evidence | Status | Proposed fix |
|---|---|---|---|---|
| N-35 | HIGH | Run `45102520898`: all 13 fuzz jobs failed at `Fuzz smoke`. Local `cargo fuzz run jpeg` on the pinned `1.100.0` toolchain exited 1 with `error: the option 'Z' is only accepted on the nightly compiler`; `cargo +nightly fuzz run jpeg -- -max_total_time=2 -rss_limit_mb=4096` exited 0. | CLOSED (CI green) | `cargo +nightly fuzz run` in CI (D-60); all 13 fuzz jobs are green in observed run `45121233267`. |
| N-36 | HIGH | musl smoke failed at the release build on CI. Public `actions/runner-images` Ubuntu 24.04 package list contains `gcc`/`binutils` but not `musl-tools`; the local musl build succeeded only because `musl-gcc` is installed here. | CLOSED (CI green) | Install `musl-tools` in the CI job (D-60); Linux musl packaged smoke is green in `45121233267`. |
| N-37 | HIGH | `.gitignore:6` ignores `bench/images/*.img`. A clean checkout has no `mixed_fat32.img`; `lazare info` on that path exits 1. Both packaged smokes and the repro job referenced those ignored files. | CLOSED (CI green) | Generate the no-root FAT32 smoke fixture via `scripts/make_smoke_image.py` (D-60); both packaged smokes and the repro job are green in `45121233267`. |
| N-38 | MED | `release gate (G0-G9)` and `review repro assertions` failed remotely through `45118790273`. Failure-only annotations exposed `FAIL X05 ... time: exit 0, expected 3`; the 256 MiB fixture in `cd5e986` was not used remotely because `rust-cache` restored a stale 64 MiB fixture under `target/repro-ci`. | CLOSED (CI green) | Narrow annotations (`39bc802`, `4db7edd`), grow/stream the X05 fixture (`cd5e986`), and move the repro workdir to `$RUNNER_TEMP` (`7b570bd`, D-62). Both jobs are green in `45121233267`. |
| N-39 | MED | `test (windows-latest)` failed remotely at `Tests`. Converting the four NUL-free PDF fixtures to CRLF locally reproduced exactly four `pdf_structure_validation` failures; `*.pdf -text` restored all eight. | CLOSED (CI green) | Add `.gitattributes` with `*.pdf -text` (`3299bcb`, D-61); Windows `Tests` is green in `45121233267`. |
| N-40 | MED | Run `45110520472` exposed `error[E0463]: can't find crate for 'core'` in the musl build because `rust-toolchain.toml` pins `1.100.0`, so the stable action target was not the active toolchain. | CLOSED (CI green) | Run `rustup target add x86_64-unknown-linux-musl` for the pinned toolchain (`827ea90`, D-61); musl smoke is green in `45121233267`. |

## Decisions → docs/DECISIONS.md

- D-33 supersedes D-01 for active remediation.

## Decisions

See `docs/DECISIONS.md` (D-01…D-78).

## Phase H5 end-of-phase report (2026-11-27)

External harness §10 requires the following for the Part T phase.

### 1. Items done in the phase

| Item | commit | red test names | gates | measurement before → after |
|---|---|---|---|---|
| H-27 free-space stream | `fa848e4` | `tests/free_stream.rs` live-island exact, physical-fragment property, dead-island no false `verified`, default-flag-absent; fuzz target `free_stream` | targeted 3/3 green; local full gate green; CI `45936082042` 28/28 | default and `--fragment-recovery` 0/40 live-island exact → 80/80 exact (40 JPEG + 40 PNG), Wilson 95% [0.954, 1.000]; 80 dead-island trials with 0 false `verified` |
| H-28/H-29 FAT/NTFS metadata | `a757ef1` (portability `b4eaf66`, evidence `bbabbf2`) | `tests/metadata.rs` 22 tests: deleted FAT SHA/size, LFN checksum binding, bad-checksum name drop, reallocated cluster, resident and negative-delta NTFS records, fixup mismatch, bounds and unchanged default output | full `scripts/gate.sh` GATE GREEN; CI `45945194205` 30/30 | B-01 unimplemented → 100/100 exact FAT32 trials (JPEG 33/33, PNG 23/23, PDF 44/44), Wilson 95% [0.963, 1.000], and 10/10 exact `mkntfs` NTFS trials, Wilson 95% [0.722, 1.000] |
| H-30 PNG CRC bifragment join | `c058ba4` (evidence `6a7e8aa`, dist `8cf6e4a`, CI archive `b5d1da5`) | `tests/fragment_recovery.rs` 11 tests: random and other-PNG interiors, ≥3 colour types, intact/missing-tail/header-gap/live controls, ambiguity; `fuzz_fragment_join` | full gate GATE GREEN, G9 190 tests; CI `45955915197` 30/30; docs-only `45962680798` 30/30 | Lazare 0/30 and 0/30 on the prototype layouts → 100/100 random-gap and 100/100 other-PNG-interior exact, Wilson 95% [0.963, 1.000] both, 0 false `verified`, 0 control failures |
| H-31 PDF xref / H-32 JPEG seam | no production commit (D-76 recorded in `c058ba4`) | none promoted; prototypes remain in `bench/results/h31_pdf_xref_prototype.txt` and `bench/results/h32_jpeg_join_experiment.txt` | gate unchanged; no production source touched | design/experiment only: 100/100 random vs 39/100 other-PDF with 61 false accepts; 12/100 random vs 0/100 other-JPEG with 19/22 false accepts; no production recall claim |
| H-33 exFAT/FAT12/16 + ZIP/OOXML | no production commit (D-78, docs only) | none; **[NOT PROTOTYPED]** | no gate change; golden D0 and `dist/` untouched | no before/after number claimed; B-03/B-10 remain unimplemented |

### 2. Gate output

The complete local gate for the H-28/H-29 tree is archived in
`bench/results/gate_h28_h29_final.log` and ends with:

```text
34 scenario(s), 0 failure(s), 2 SKIP(s), 0 XPASS
PASS golden unallocated all-deleted_fat32        TP=30/30 FP=0 FN=0
PASS golden unallocated all-deleted_ntfs         TP=30/30 FP=0 FN=0
PASS golden unallocated mixed_fat32              TP=20/20 FP=0 FN=0
PASS golden unallocated mixed_ntfs               TP=20/20 FP=0 FN=0
PASS golden raw         all-deleted_fat32        TP=30/30 kept=0/0 unknown_fp=0 FN=0
PASS golden raw         all-deleted_ntfs         TP=30/30 kept=0/0 unknown_fp=0 FN=0
PASS golden raw         mixed_fat32              TP=20/20 kept=10/10 unknown_fp=0 FN=0
PASS golden raw         mixed_ntfs               TP=20/20 kept=10/10 unknown_fp=0 FN=0
SKIPPED check_dist (stale dist allowed outside CI; R2-10 rebuild required)
GATE GREEN
```

For H-30, targeted `fragment_recovery` 11/11 and the full gate were green as
recorded in the H-30 task block; CI run `45955915197` at the dist commit and the
final docs-only run `45962680798` both completed success (30/30). The interrupted
local `gate_h30_phase_h5_final.log` was removed and is not evidence.

`PENDING-CI`: none.

### 3. `scripts/repro_xfail.txt`

The file contains only its two comment lines:

```text
# Known-failing review scenarios (one ID per line).
# Phase 0: X scenarios below reproduced on 0.0.3-dev baseline; remove when fixed.
```

No scenario ID is listed, so no scenario of a finished phase is xfailed.

### 4. Open questions and deviations

Open §9 questions: Q5 and Q8 remain STOP-AND-ASK and were not reached in H5.
Q9 was closed by the user's 2026-11-28 timing-deviation answer; Q13 was closed
by the user's 2026-11-28 "yes" answer (D-79). Q1–Q4, Q6, Q7 and Q10 were answered
by the repository; Q11 and Q12 were answered by the user on 2026-11-25 and
2026-11-27. Deviations logged in `docs/DECISIONS.md`:
D-74 (H-27 is a one-volume complement), D-75 (metadata is evidence, never a
`verified` shortcut), D-76 (H-31/H-32 not promoted), D-77 (bounded H-30 exception
to D-71) and D-78 (H-33 design-only). No benchmark metric definition or threshold
was changed.

### 5. Residual risk

- H-27 supports only forward, ascending-LBA fragments; backward joins, dead
  islands and the cost of the extra free-space pass outside opt-in use were not
  measured.
- H-28/H-29 assume contiguous FAT chains and do not support NTFS
  `$ATTRIBUTE_LIST`, extension, compressed or encrypted records; B-01 remains
  PARTIAL for FAT32/NTFS only.
- H-30 covers two forward cluster-aligned fragments with the head cut inside a
  PNG chunk; chunk-boundary breaks, backward fragments, metadata joins and other
  formats were not measured.
- H-31/H-32 were not promoted: their prototype numbers come from synthetic
  trials and no real-volume recall or false-accept rate was measured here.
- H-33 has no exFAT/FAT12/16 fixture, ZIP/OOXML corpus, independent `zipfile`
  check or ZIP-bomb control; no coverage or safety number is claimed.

## Part O — Phase H7 throughput work

### Part O H-46 — benchmark infrastructure, baseline and ratio gate (2026-12-08)

```text
Task: H-46 — add a throughput benchmark that is red on 7a712a7 and green
        after H-47, with counters and output identity as hard gates.
Change: bench/perf/bench_o.py, bench/perf/e01raw.py, bench/perf/mk_trunc.py,
        bench/perf/strace_reads.py, bench/perf/thresholds_o.toml,
        bench/perf/baseline-7a712a7-deletedimage.json, scripts/perf_gate_o.py,
        tests/read_amplification.rs (H-46 red test, ignored until H-47),
        docs/PERFORMANCE.md, scripts/gate.sh (one step), docs/DECISIONS.md
        (D-97), docs/PROGRESS.md
New tests: read_amplification.rs — truncated_candidates_do_not_read_more_than_
        the_allowance (counts every ImageSource byte; 24.89x on the parent) and
        output_tree_digest_is_order_independent_and_covers_names; perf_gate_o
        --self-check (same binary: identical digest and read bytes, wall ratio
        within 0.5..2.0; tree digest covers names and renames).
Evidence: parent 7a712a7 binary sha256 a3ad016c…; E01 sha256 8b6f9937…,
        raw twin 9a416974… (verified by e01raw.py before use); synthetic
        fixture sha256 0f9e0de5… on this machine (Pillow 12.3.0; run C's
        encoder pinned a9871294… / d6f4379f…, recorded in PERFORMANCE.md).
        Counters reproduce harness A.6.4 exactly: raw 21.179x (1205 pread64),
        E01 21.134x vs logical / 82.105x vs container (168745 calls), synthetic
        48.187x (463 calls). Digests: 254 files 6b40d716… on raw and E01;
        40 files 8c9d5607… on the local synthetic fixture.
Gate: scripts/perf_gate_o.py on the parent -> exit 1 with all seven hard
        failures (three read ratios, three VmHWM, E01-T2 VmHWM); the image
        scenarios SKIP without LAZARE_BENCH_E01. The gate step is green after
        H-47. Frozen perf_gate.py / thresholds.toml / baseline-0.0.2.json are
        byte-identical (not read or edited).
Measurement: parent raw 2.699 s, E01 18.135 s, E01 t2 13.045 s, synthetic
        1.462 s; VmHWM 88.4 / 93.0 / 173.7 / 86.7 MiB. Seconds are
        session-local; the committed baseline stores them as observations only.
Residual risk / next: H-47 fixes the growth and removes the ignored attribute;
        H-48/H-49/H-51 update the thresholds only through a decision record.
```

### Part O H-47 — grow the carve window only on an undecided verdict (2026-12-08)

```text
Task: H-47 — the carve window grew to the hard limit whenever a truncated
        candidate returned Need::More, even when the parser had already seen
        the bytes that decide the verdict (44.8x read amplification in H-46).
        H-47 makes every decided verdict final at the current window and
        leaves Need::More only where an extension of the buffer could still
        change the analysis. No output byte changes.
Change: src/signatures/mod.rs — the Need::More doc comment states the
        contract; no variant is added or renamed (Q19 / D-97).
        src/signatures/jpeg.rs — new interscan_needs_more(); scan_entropy
        returns a final verdict when the interscan marker is already decided;
        next_jpeg_marker is final when a present byte is not 0xFF; FF 00 after
        SOF/SOS, a nested SOI after SOS, a declared length below 2 after SOF
        and an invalid SOF after SOS are final.
        src/signatures/png.rs — a non-alphabetic chunk type after IDAT is
        final once all four type bytes are in the buffer.
        src/signatures/pdf.rs — an empty document (search_end <= 8) is final
        when a document boundary is already in the buffer; More remains only
        when no boundary is present and the window is not at its limit.
        tests/read_amplification.rs — the H-46 ignored test is active.
        tests/regress_h47.rs — new soundness, pitfall and oracle tests.
        README.md — generated block regenerated (261 -> 269 tests).
        Cargo.lock — serde/serde_core/serde_derive 1.0.229 -> 1.0.230 and
        serde_json 1.0.154 -> 1.0.157 fix the RUSTSEC advisories that turned
        cargo-deny red for the gate; no crate is added, Cargo.toml is
        unchanged and the API of the locked dependencies is unchanged.
        docs/PROGRESS.md — this entry.

Need::More producers after H-47 (extension can still change the verdict):
  jpeg analyze len<4                      SOI may arrive            every-prefix
  jpeg trailing FF run / marker absent    marker or fill may arrive every-prefix
  jpeg segment length/payload crosses end header may complete       straddle test
  jpeg entropy scan reaches the window end entropy/marker may follow every-prefix
  png  analyze len<8                      signature may arrive      every-prefix
  png  chunk header/payload/CRC cut       bytes may complete        every-prefix
  pdf  len<8 / version cut by the window  header may complete       every-prefix
  pdf  no boundary and search_end<=8      document body may arrive  every-prefix
  pdf  no %%EOF with no boundary          %%EOF may arrive          every-prefix
  pdf  Smart tail at window end, all-whitespace tail, revision prefix
                                          a revision may follow      pdf unit tests
Final at H-47 (previously returned More and read to the hard limit):
  jpeg present non-0xFF byte after SOF; FF 00 after SOF/SOS; nested SOI
       after SOS; declared segment length <2 after SOF; invalid SOF after
       SOS; interscan marker whose header/payload is already in the buffer
  png  non-alphabetic chunk type after IDAT with all four type bytes present
  pdf  empty document when a boundary is already inside the buffer

New tests: tests/regress_h47.rs (6 tests; the 10,000-mutation differential is
        #[ignore]d for the default suite):
        - every_final_prefix_verdict_is_stable_across_all_three_formats:
          every prefix of three corpus representatives per format plus cuts,
          FF runs, junk tails and splices (heads <= 2048 bytes);
        - sampled_final_prefix_verdicts_are_stable: proptest, 2,000 cases of
          corpus mutations with sampled cut points;
        - jpeg_marker_straddling_the_buffer_end_still_requests_more: a DHT
          header split after its first length byte requests More, the complete
          invalid length is final, and a reserved marker is final;
        - png_chunk_type_and_length_are_decided_only_when_present: a complete
          type with a short payload requests More, a present non-alphabetic
          type after IDAT is final;
        - corpus_analysis_at_limit_matches_the_pre_h47_oracle:
          sha256 2372da9fc490d803e155294d2cda84abea68f49e417a6fb03b950f46d59f4564;
        - corpus_and_10000_mutations_match_the_pre_h47_oracle:
          sha256 7bdbecbd84ca2451985a19efef6dcaf3812f3f7ec5e8313c9a2c086c26fa2098,
          11.0 s in release with --ignored.
        tests/read_amplification.rs —
        truncated_candidates_do_not_read_more_than_the_allowance is no longer
        ignored; it reads 24.89x the image on the parent and passes the
        <=1.25x image + K x 256 KiB allowance after H-47.
Evidence: the oracle is the 7a712a7 worktree at /tmp/opencode/parto/parent;
        both pinned digests were produced there by the same analysis_text()
        used by the test, so the differential compares parent and candidate on
        identical inputs. The prefix test proves the contract directly: for
        every checked prefix, a final verdict is unchanged by every byte that
        follows it.
        Part O gate (scripts/perf_gate_o.py, parent binary
        /tmp/opencode/parto/bin/lazare-7a712a7, candidate sha256 8b9e9e4b…):
        O-SYNTH 1.05x / 8.5 MiB, O-RAW-T1 1.19x / 12.9 MiB, O-E01-T1 4.42x
        container (was 82.105x) / 11.3 MiB, E01-T2 output identity; parent
        counters 48.187x / 21.179x / 82.105x from H-46. Advisory wall speed-up
        3.79x raw (2.562 -> 0.675 s) and 11.33x E01 (17.240 -> 1.521 s).
        Scan-only wall with --sync none is 0.21 s; the remaining ~0.45 s is
        the durable write stage on ext4, which H-51 addresses.
        Image differential: parent and candidate are byte-identical on 14
        configurations — raw/E01 at 1 and 2 threads (254 files, 6b40d716…),
        --max-size 64K (272, b6c8e91b…), --max-size 1M (268, a806ae55…),
        --types jpeg/png/pdf (101/162/8, 2a9fa255…/852449ba…/89193e51…),
        --validate decode and --sync none (254, 6b40d716…), --repair (254,
        51c359b5…) and the E01 max-size/sync variants. Reports are equal after
        excluding argv, duration, timestamps, throughput, tool_info and
        output_dir (and per-file mtime_unix), so the analysis text, notes,
        checks, statistics and warnings are identical.
Gate: scripts/gate.sh GATE GREEN, exit 0 (session log /tmp/opencode/parto/
        gate-h47d.log): fmt, clippy (all targets/features, H-22 size and A10
        numeric-cast advisories), 269 tests, docs, actionlint, cargo-deny
        (advisories/bans/licenses/sources ok), cargo-audit, MSRV 1.85,
        release build, G9 (55 options/269 tests), status labels, G8 perf,
        Part O gate (O-SYNTH 1.05x/8.6 MiB; the two image rows SKIP in the
        gate step because LAZARE_BENCH_E01 is not exported there - the
        measured image rows above come from the separate run with the
        fixture), coverage floor 70% lines, fuzz smoke 16 targets x 60 s,
        review repro 34 scenarios, 0 failures, 0 XPASS, 2 skipped (X08 RSS
        harness not available; X17 qemu-img missing), X08b/X26, golden,
        benchmark smoke, dist.
Residual risk / next: H-48 adds the exact-need lower bound through the
        private analyzer channel (D-97) and tightens the raw/synthetic limit
        to 1.10x; H-49 makes E01 reads exact and tightens the container ratio
        to <=1.25x; H-51 removes the remaining durable-write cost. The PDF
        Smart-mode tail (window end / all-whitespace / revision prefix) keeps
        its intentional read-ahead: a further revision can change the chosen
        footer, so More is sound there.
```

### Part O H-49 — exact E01 chunk reads, one inflater per worker, budgeted cache (2026-12-09)

```text
Task: H-49 — every compressed chunk load asked the segment for 32 KiB
        whatever the stored length (7,985 x 32 KiB = 250 MiB from a 67.3 MiB
        container, 4.42x after H-47), built a new ZlibDecoder per chunk, and
        kept only eight decoded chunks outside --max-memory accounting.
        H-49 reads exactly the stored extent, reuses one inflater and read
        window per worker, and sizes the decoded-chunk cache from the budget
        (Q21 / D-97); no output byte changes.
Change: src/image/e01.rs — ChunkRef::stored_len is the distance to the next
        distinct chunk offset, or for the last chunk to the next section
        descriptor / segment end; compressed chunks inflate inside that bound
        through thread-local flate2::Decompress + Vec input, reset per chunk;
        stored chunks read payload + Adler-32 once inside stored_len; Cache
        gets resizable byte/chunk limits; AtomicU64 container_read_bytes
        exposes the counter. src/io.rs — defaulted
        ImageSource::set_cache_bytes/cache_bytes hooks. src/image/mod.rs and
        src/image/free_stream.rs forward the hooks through wrappers.
        src/scan.rs — container_cache_bytes = min(2 x threads x 4 MiB,
        --max-memory / 4) with a 256 KiB floor; the applied cache charge is
        subtracted from --max-memory before the worker budget is created.
New tests: tests/e01_exact_reads.rs — a seeded differential sample over
        compressed and stored images, a short final chunk and one-chunk
        images equals the raw twin; compressed scan reads <= the container
        size; a 64 MiB one-thread scan resizes the cache to 8 MiB and a second
        pass over the 256 KiB fixture reads no container bytes; a stored chunk
        is one payload+checksum read (16 x (4 KiB + 4) bytes).
Evidence: cargo test --test e01_exact_reads 4/4; image::e01 unit tests 3/3;
        regress_e01_safety 6/6; evidence_formats 13/13; cargo fmt and both
        clippy passes clean. Part O with the H-47 parent 7a712a7
        (/home/kali/gate-logs/parto-h49-final.log, candidate SHA-256
        c70d9001722e931405af50a84a3c1963bf6f54f43e24791a2831daf2bc696e2d,
        parent a3ad016c5c64fb3a6ce313f981c29ae7b074963388600f502d4d694c55fed4ef):
Measurement: O-SYNTH 1.05x / 8.8 MiB / 0.140 s; O-RAW-T1 1.19x / 13.0 MiB /
        0.729 s; O-E01-T1 1.33x container / 25.9 MiB / 1.604 s (limit 1.35x,
        32 MiB). Advisory wall versus 7a712a7 in that interleaved session:
        3.73x raw (2.723 -> 0.730 s) and 11.18x E01 (17.927 -> 1.604 s); an
        earlier preliminary session measured 4.92x / 11.88x against the same
        parent, so the wall figures are session-local as rule 11 requires.
        A direct one-thread strace reads
        89,516,138 container bytes in 8,880 preads from 67,343,534 bytes
        (1.3293x); discovery reads each of the 7,995 distinct offsets once
        (67,343,491 bytes) and 499 chunks are re-read by carve-window growth
        (386 three times, 113 twice; 22,172,647 extra bytes). Q20 A/B with
        bench_o.py --reps 5 in one warm session: miniz_oxide 1.118 s /
        1.029 s CPU, flate2+zlib-rs 1.031 s / 0.952 s CPU (1.08x), and
        zlib-rs produced digest c4c32469... (10,541,160 bytes) instead of the
        required 6b40d716... (10,543,163 bytes), reproduced twice — rejected,
        so Cargo.toml/Cargo.lock keep the default back-end (D-98).
Gate: scripts/gate.sh GATE GREEN, exit 0 (/home/kali/gate-logs/h49.log):
        fmt, both clippy passes (H-22 size and the A10 numeric-cast
        advisories), 273 tests (266 passed, 7 ignored with the documented
        ntfs-3g SKIPs), docs, actionlint, cargo-deny, cargo-audit, MSRV 1.85,
        release build, G9 (55 options / 273 tests), status labels, G8 perf,
        Part O self-check (O-SYNTH 1.05x / 8.4 MiB; the two image rows SKIP
        in the gate step because LAZARE_BENCH_E01 is not exported there - the
        measured rows above come from the separate run with the fixture),
        coverage floor 70% lines, the 16-target 60 s fuzz smoke, review repro
        34 scenarios 0 failures / 0 XPASS / 2 SKIP (X08 RSS harness, X17
        qemu-img), X08b/X26, golden G7 8/8 TP rows, benchmark smoke. dist
        reports DIST STALE and is SKIPPED outside CI (source moved since
        7a7d575; R2-10).
Residual risk / next: H-48 removes the 22,172,647 growth re-reads with a
        delta read (only scratch[buf_len..next]) and exact-need windows through
        the private analyzer channel if the measurement justifies them, then
        tightens the container limit to
        <= 1.2x; H-51 removes the remaining durable-write cost. The cache now
        spends 8 MiB at one thread (27.0 MiB VmHWM, under the 32 MiB limit);
        a four-thread scan charges 32 MiB and is bounded by the same budget
        accounting. The CI release-gate failure at de77e3a was the Part O
        self-check comparing a cold first run with a warm second one (0.30x
        wall); 5fceca4 warms the fixture and uses the median of three runs
        without changing a threshold.
```

### Part O H-51 — durable-write cadence on ext4 and thread scaling (2026-12-10)

```text
Task: H-51 — after H-47/H-49, a raw one-thread scan spent ~0.07 s of a
        0.29 s run in the durable write stage (255 data fsyncs + one
        directory fsync for 254 outputs, 10,543,163 bytes), which is 1.34x
        the --sync none wall against the 1.25x proposal (run C measured
        0.248 vs 0.144 s = 1.72x before H-47 removed the growth cost).
        H-51 measures the write-stage arms without weakening D-90 and
        records the thread scaling of the finish line.
Change: src/scan.rs — SYNC_BATCH 256 -> 64. The sync policy is unchanged:
        every staged file is still fsynced before its rename, the touched
        directories are still flushed after each batch, `each` stays serial
        and `batch` stays the default. A 64-file batch starts the data
        flushes earlier, so later staged files are written while the file
        system is finishing the previous batch's journal work; the
        directory-flush amortisation remains (one per batch).
Measurement: ext4 on /dev/sda1 (VMware, 4 vCPUs), DeletedImage raw twin
        (261,628,416 bytes), bench/perf/bench_o.py --reps 5, five
        interleaved default/none rounds per thread count. One thread:
        default 0.247 s, none 0.220 s = 1.123x (256-file binary in the same
        session: 0.282 / 0.225 s = 1.253x). Four threads: 0.145 / 0.127 s =
        1.142x. Every run wrote 254 files with digest 6b40d716… and
        10,543,163 bytes. The batch-size sweep (two rounds, same fixture)
        gave ratios 1.00x at 32/48, 1.09x at 64/96, 1.18x at 128 and 1.27x
        at 256; 64 is the smallest harness arm that keeps a meaningful
        batch while meeting the proposal with margin.
        E01: default 1.046 s vs none 1.039 s = 1.007x (the write stage is
        inside the noise, as run C predicted).
        Scaling, raw default: 1/2/4/8 threads 0.258/0.173/0.152/0.160 s;
        efficiency T1/(N*TN) 0.746/0.424/0.202. Scan-only (--max-output 1)
        0.184/0.132/0.093 s = 0.495 at four threads. E01 default:
        1.025/0.655/0.431/0.463 s, efficiency 0.595 at four threads;
        scan-only E01 0.961/0.590/0.387 s = 0.621 at four threads.
Rejected: (a) concurrent data flushes were measured at 1/2/4/8/16 workers
        (1.32-1.36x, no gain because ext4 serialises the journal commits)
        and they make the frozen strace ordering test flaky: the rename is
        logged on the writer thread while the fsync runs on a flush thread,
        so the tracer can emit the rename line first (reproduced 1 in 5
        runs). Reverted. (b) File::sync_data (fdatasync) is blocked by the
        same frozen test: it traces only fsync( and asserts
        flushes > outputs, so the arm cannot be committed without editing a
        test, which Part O forbids. It was not adopted.
Gate: GATE GREEN (scripts/gate.sh G0-G9, 2026-12-10; /home/kali/gate-logs/h51.log:
        exit 0). The in-gate Part O run carried the synthetic row only
        (O-SYNTH 1.05x / 8.7 MiB / 0.128 s) because the image scenarios are
        image-optional; the focused raw/E01 rows and thresholds are in
        PERFORMANCE.md §9 and D-99. check_dist reports the expected stale
        dist at this commit; CI rebuilds it from a clean source commit.
Residual risk / next: the 4-thread efficiency is below the proposed 0.6 on
        the raw path. This is a 4-vCPU VM, not the >= 8-core machine of the
        harness: the E01 (CPU-bound) scan reaches 0.621 scan-only / 0.595
        end-to-end at four threads, while raw is pread/syscall-bound after
        H-47 (1.19x image reads, mostly cache hits) and the serial write
        stage (~0.06 s) caps the end-to-end number. Overlapping discovery and
        carve across the SCAN_TASK_BATCH barrier was considered and not done
        (quota determinism risk, P2). xfs, NTFS-3g and tmpfs were not
        measured: xfs is not installed, NTFS-3g needs root and a loop mount,
        and tmpfs is explicitly non-representative for a durability cost.
```

### Part O H-48 — delta window growth and a 16 KiB PNG first window (2026-12-10)

```text
Task: H-48 — after H-47/H-51 a raw one-thread scan read 1.191x the image
        (311,627,443 bytes for 261,628,416): 39.5 MiB of carve-phase reads
        for 319 candidates on top of the discovery pass, because every growth
        step dropped the buffer and re-read the whole prefix. The 1,500-PNG
        fixture read 0.74x of the image in the carve phase. H-48 keeps the
        prefix and reads only the new suffix, and starts PNG at 16 KiB.
Change: src/scan.rs — MemoryBudget::try_reserve is a non-blocking delta
        reservation; BudgetGuard::absorb extends a guard after it succeeds.
        grow_carve_buffer keeps the buffer and permit when the delta fits and
        reads only [buf_len, next); on contention it drops the buffer, releases
        the permit and falls back to the old blocking reserve, so a waiter
        never holds a permit (ADR-H15). initial_carve_len starts PNG at
        16 KiB and keeps JPEG/PDF at 64 KiB. tests/read_amplification_small.rs
        counts a 64 MiB / 1,500-PNG fixture and requires the carve phase at or
        below 0.5x the image; a unit test pins try_reserve/absorb accounting.
        No Need/API change (D-97); no exact-need jump and no discovery-chunk
        reuse (D-100).
Measurement: 1,500-PNG fixture (64 MiB, 1,500 x 15,049-byte PNG, slot
        44,739 B): carve reads 24,592,368 bytes = 0.366x of 67,108,864
        (proposed <= 0.5x; was 0.74x), total 114,274,732 = discovery
        67,108,864 + written 22,573,500 + carve; 0.28 s for the test.
        Raw DeletedImage, strace: 311,627,443 -> 292,802,227 bytes
        (1.191x -> 1.119x); with --max-output 1 (no write stage)
        301,084,280 -> 282,259,064, i.e. carve 39.5 -> 20.7 MiB (-47.6%)
        while the write stage still re-reads 10,543,163 bytes. Pread calls
        rose 815 -> 833 because delta growth issues more, smaller reads; the
        gated metric is bytes. E01: 89,516,138 bytes / 8,880 preads ->
        89,233,584 / 8,855 (1.329x -> 1.325x); with --max-output 1
        79,295,445 / 8,469. Delta growth saved only 0.28 MiB on E01 because
        the prefix chunks were cache hits; the residual is 484 carve
        initial-window loads plus 386 write-stage loads, not growth.
        Wall, interleaved with the H-51 binary: raw 5 reps 0.247 -> 0.235 s
        = 1.051x (proposed >= 1.05x); E01 3 reps 1.042 -> 1.052 s = 0.99x
        (advisory). The focused Part O run measured raw 0.701 vs 0.709 s and
        E01 1.515 vs 1.512 s; wall is advisory. VmHWM 14.2 MiB raw /
        26.4 MiB E01 (limit 32). Every run wrote 254 files, digest
        6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64,
        10,543,163 bytes.
Thresholds: bench/perf/thresholds_o.toml — O-SYNTH 1.25x -> 1.10x (measured
        1.04x) and O-RAW-T1 1.25x -> 1.15x (measured 1.119x). O-E01-T1 stays
        1.35x: 1.20x is not reachable without cross-phase reuse or writing
        from the carve buffer, both outside H-48; the measured 1.325x is
        recorded in D-100 and the limit still binds the H-49 result.
Deferred: (a) the exact-need jump would need a private analyzer channel
        (D-97) and the over-read beyond the carved end is 8.37 MiB, mostly
        power-of-two JPEG/PDF windows; it alone cannot close the remaining
        5.0 MiB gap to 1.10x. (b) Reusing the discovery chunk is the 4 MiB
        per-worker scratch; retaining prefixes or interleaving carve with
        discovery couples the phases and the --max-candidates quota (H-38)
        and would raise the 32 MiB VmHWM. Skipped per the harness. (c) Smaller
        PNG/JPEG first windows (4 KiB / 32 KiB) simulate about 3 MiB more but
        over-fit the benchmark and add growth rounds on the corpus, so the
        measured 16 KiB / 64 KiB split is kept.
Gate: GATE GREEN (scripts/gate.sh G0-G9, 2026-12-10; /home/kali/gate-logs/h48.log:
        exit 0). The in-gate Part O run carried the synthetic row only
        (O-SYNTH 1.04x / 8.5 MiB / 0.132 s) because the image scenarios are
        image-optional; the focused raw/E01 rows and thresholds are in
        PERFORMANCE.md §10 and D-100. check_dist reports the expected stale
        dist at this commit; CI rebuilds it from a clean source commit.
Residual risk / next: E01 container reads stay at 1.325x, 0.025 below the
        1.35x limit, and the 484 initial-window loads remain; the write-stage
        re-read (10.54 MiB raw, 386 E01 loads) belongs to the H-38 two-phase
        write design. The 1.051x raw wall is session-local and advisory (the
        focused gate run saw 0.98x). The 1,500-PNG test subtracts discovery
        and written bytes, so it measures the analysis windows, not total
        I/O.
```

### Part O H-50 — zero-page header walk (2026-12-10)

```text
Task: H-50 — discovery runs one memmem pass per enabled type over every 4 MiB
        task; 49.6% of the DeletedImage pages are all-zero. The harness asks
        for a profile first, then only the parts it justifies, with the
        candidate list, order and --max-candidates quota unchanged.
Change: src/scan.rs — HeaderWalker records the maximal runs of non-zero 4 KiB
        pages once per task; count_scan_task and scan_task share that walker
        across the enabled types, and each type still searches in type-major
        order with memmem. The page test compares against a static zero page
        (memcmp); a needle containing zero falls back to a whole-buffer search
        so the helper stays exact if a future header has zero bytes. Three
        unit tests in h50_tests compare the walk with a whole-slice memmem on
        page-edge and straddling needles, check the stop callback, and check
        the zero-containing fallback. No aho-corasick/memchr3 arm: the
        profile shows I/O dominates (png-only discovery 0.120 s for 261.6
        MiB), and a single multi-type pass would interleave the type-major
        order that the quota selection depends on.
Measurement: raw DeletedImage, bench/perf/bench_o.py, interleaved with the
        H-48 parent, medians. Full scan 0.244 -> 0.237 s = 1.030x; no write
        (--max-output 1) 0.185 -> 0.174 s = 1.063x; discovery with one
        candidate (--max-candidates 1 --max-output 1) 0.152 -> 0.131 s =
        1.160x; E01 full 1.099 -> 1.051 s = 1.046x. VmHWM unchanged at
        14.3 / 12.5 / 8.2 / 27.1 MiB. Every full run wrote 254 files with
        digest 6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64.
        Differential on raw threads 1/2, E01 threads 1/2, S9 4 MiB, S10
        64 MiB and all 30 corpus files as images: candidate, carved and file
        counts identical (raw/E01 319/254/254; S9 8,192; S10 16,384). S9
        flood 0.159 -> 0.164 s (1.033x slower) and S10 0.300 -> 0.313 s
        (1.046x slower), both inside the 10% guard.
Outcome: the proposed full-scan ratio of >= 1.10x raw is not met (1.030x
        default, 1.063x no-write). The profile and the A/B show the remaining
        default wall is dominated by the H-48 carve windows and the H-51 write
        stage, not by header matching; H-48/H-51 landed before H-50 in this
        tree. The walk is kept because it moves the discovery phase 1.160x
        with an identical candidate list and no flood regression; the missed
        full-scan bar is recorded rather than hidden. No threshold was edited.
Gate: GATE GREEN (scripts/gate.sh G0-G9, 2026-12-10; /home/kali/gate-logs/h50b.log:
      exit 0, G8 within 10%, Part O gate PASS).
Residual risk / next: the discovery phase still reads every page, so page
        skipping saves matching time only; a sparse/hole-aware read is not
        part of H-50. The S9/S10 floods are about 3-5% slower because they
        contain no zero pages and pay the page scan; that is inside the 10%
        guard and is the measured cost of the walk.
```

### Part O H-52 — decode-mode JPEG validation cost (2026-12-10)

```text
Task: H-52 — --validate decode cost 4.84x the default wall on the raw
        DeletedImage twin; JPEG dominated at 6.23x. The harness allows
        optimising the top entry (Huffman decode loop), requires an identical
        digest, and forbids changing any label, score or note; the splice
        guard must stay at or below 0.001.
Change: src/signatures/jpeg.rs — canonical Huffman arrays (counts, first_code,
        first_symbol, symbols) replace the per-bit HashMap; a 10-bit prefix
        table handles the common codes and the canonical loop resumes at
        length 11 on a miss; the entropy reader keeps a committed bit window
        (at most 23 bits) and a 4-slot ring of input offsets so each byte is
        loaded once. take_marker resumes at the byte after the padding and
        reports the first non-marker byte; strict_scan_with_trailer converts
        that position to a file offset.
        src/signatures/mod.rs — read_info first, then the strict scan; skip
        the pixel decode only for the post-scan "extra entropy data after the
        last MCU" rejection when the next marker is the analysed EOI
        (jpeg-decoder 0.3.2 read_marker skips extraneous bytes to the next
        marker, libjpeg compatibility). For strict Err/None (pixels unused)
        confirm decoder success at 1/8 scale via Decoder::scale(1, 1),
        capturing info() before scaling and falling back to a fresh full
        decode if scaling fails. Strict Ok keeps the full decode for
        content_continuity.
Measurement: raw twin 261,628,416 B, bench/perf/bench_o.py, one thread,
        medians of 21 reps over three interleaved rounds: default
        0.227-0.231 s, decode 0.432-0.435 s, ratio 1.879-1.908x (median
        1.903x; CPU ratio 2.05-2.10x; VmHWM 14.3-14.4 MiB unchanged).
        JPEG-only 0.163-0.174 -> 0.369-0.384 s; PNG/PDF 1.0-1.4x. The
        254-file --validate decode JSON has zero diffs in validation,
        validity, notes, checks and validated_bytes against the H-48 build,
        keeps digest 6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64
        (254 files, 10,543,163 B) and identical counters. Splice guard
        3/4,000 = 0.0008 (limit 0.001); PNG decode-bomb guards pass.
Outcome: the proposed decode/default wall <= 2x is met at 1.90x, down from
        4.84x, with the same notes and output. The trailer position is now
        absolute (it was entropy-relative during the first iteration; the
        fix changes only which files take the skip path, and the differential
        is still zero). The 9-bit snapshot/restore peek was measured and
        rejected as slower. No frozen threshold, baseline, metric or
        scripts/repro_xfail.txt edit; no dependency change.
Gate: GATE GREEN (scripts/gate.sh G0-G9, 2026-12-10; /home/kali/gate-logs/h52.log:
      exit 0, Part O gate PASS).
Residual risk / next: strict Ok files still need a full pixel decode for the
        continuity check; a decoder that accepts one more malformed file
        would be a false-label regression, so the splice and mutation guards
        stay authoritative.
```

### Part R H-34 — finished chunk reads after a budget stop (2026-12-10)

```text
Task: H-34 remaining work (N-1) — the 8 GiB sparse probe with
        --time-budget 1 still reported bytes_scanned = 0 and throughput 0
        after a second of discovery. Only whole candidate-quota branches
        credited scan_progress.done, and the batch cut by the stop was
        dropped. A lower bound is acceptable; a zero is not.
Change: src/scan.rs — BatchScan records whether read_exact_at finished.
        find_candidates credits task.scan_len for every finished read in the
        quota == 0 branch, in the post-parallel-pass stop break, and in the
        per-task stop break (current plus later joined reads). scan_task
        keeps its examined credit, so no task is counted twice; the
        parallel pass is joined before any credit, so no in-flight chunk is
        counted. bytes_scanned stays min(done, planned) and the report
        schema is unchanged. A completed scan pass now reaches done == total,
        so a later-stage expiry keeps full coverage (D-84).
New test: tests/time_budget_cli.rs — plain 8 GiB sparse run with
        --threads 1 --time-budget 1: exit 3, TIME_LIMIT,
        nondeterministic_stop true, interrupted false,
        0 < bytes_scanned < image_size, throughput inside the interval
        implied by the truncated duration_ms for bytes_scanned / duration.
        The existing SlowSource and
        completed-scan controls in tests/work_budgets.rs are unchanged.
Evidence: plain 8 GiB sparse image on the workspace ext4 filesystem, three
        runs: exit 3, TIME_LIMIT, nondeterministic_stop true,
        interrupted false, bytes_scanned 595,591,168 / 704,643,072 /
        796,917,760 B of 8,589,934,592; duration 1012 / 1009 / 1069 ms;
        throughput 560.7 / 665.4 / 710.4 MiB/s against bytes/duration
        561.3 / 666.0 / 710.9. The same scan finishes in 0.93 s on tmpfs
        (H-50 zero-page walk), where the run correctly completes with exit 0
        and full coverage; the stop evidence therefore comes from ext4.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-10; /home/kali/gate-logs/h34.log:
      exit 0).
Residual risk / next: coverage is a lower bound at chunk granularity; a
        task whose read finished but whose walk was cut is credited in full,
        which the acceptance allows. No report key, label, score or note
        changed; completed runs and the golden digest stay byte-identical.
```

### Part Q H-53 — a tight --max-memory no longer deadlocks repair (2026-12-11)

```text
Task: H-53 — two 7.3 MB truncated JPEGs with --threads 2 --repair hung
        forever at --max-memory 16M / 20M / 28M (6/6 runs); the first SIGINT
        and --time-budget 3 were ignored because a worker waited on an
        untimed condvar while still holding its carve-buffer permit.
Change: src/scan.rs — MemoryBudget::reserve_impl takes an optional Stop and
        parks with wait_timeout(50 ms), returning a typed BudgetWaitError;
        reserve_interruptible exposes it. MemoryBudget::exchange(held, want,
        what, stop) returns the old permit, wakes waiters, then waits for the
        new one holding nothing; BudgetGuard gains reserve_interruptible,
        assume, held and disarm. attempt_repair exchanges the carve permit
        for the rebuilt-file permit; the initial carve reserve, carve
        growth, B-06 head initial/growth and B-06 stitch use interruptible
        waits; a request above the budget is CANDIDATE_SKIPPED_BUDGET and an
        interrupted wait is CarveOutcome::TimeLimit. The optional B-06
        gap-flag cache insert uses try_reserve. Helper extractions
        (RecordedRepair, plan_repair, reserve_carve_buffer, CarveGrowth,
        HeadValidationCtx) keep the A-10 line/argument limits.
New test: tests/memory_budget.rs repair_with_tight_budget_does_not_deadlock —
        two 7 MB truncated PDFs, threads 2, repair on, 16 MiB budget, scan
        in a spawned thread with recv_timeout(20 s): times out on unfixed
        HEAD and passes in 2.81 s after the fix with both files repaired.
        Unit tests exchange_breaks_the_hold_and_wait_cycle (two holders of
        40/100 each ask for 90) and
        interruptible_reserve_returns_within_one_poll_after_stop.
Evidence: mk_big_trunc.py big_trunc2.img 2 2000 0.9 (17,850,731 B, two
        7,295,339 B truncated JPEGs). Before: HEAD hangs at 16M/20M/28M and
        completes at 24M/32M. After: 5 runs at each of 16M/20M/24M/28M/32M
        exit 0 with files = 2 and repaired = 2, no warnings (25/25).
        --time-budget 3 at 16M exits 3 in 3.4 s with a TIME_LIMIT report
        (nondeterministic_stop true); one SIGINT at 16M exits 4 with an
        INTERRUPTED report. bench_o.py on the raw DeletedImage twin still
        writes 254 files with digest
        6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64,
        10,543,163 B. cargo test --all-features --locked: 283 registered,
        275 passed, 8 ignored, 0 failed; fmt and clippy clean.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h53.log:
      exit 0).
Residual risk / next: the 50 ms poll is the interrupt latency bound; the
        untimed reserve remains for phases with a single holder (discovery
        hit lists, footer lists, the write buffer). A rebuilt length above
        --max-memory now skips the candidate with the existing
        CANDIDATE_SKIPPED_BUDGET warning (exit 3) instead of hanging; every
        request that fits still completes, so repaired does not depend on
        scheduling. No report key, label, score, note or exit code changed
        for completed runs; digest and counters unchanged.
```

### Part Q H-54 — one junk byte before EOI no longer becomes verified (2026-12-11)

```text
Task: H-54 — after H-52 a JPEG whose entropy data ends on a byte boundary
        (44 of 300 generated files) was labelled suspect/partial/80 by the
        H-48 build but verified/decoded/100 by the H-52 build when exactly
        one junk byte preceded FF D9.
Change: src/signatures/jpeg.rs — BitReader records unit_start beside
        unit_end; take_marker restarts at the start of a wholly unread unit
        (window_bits % 8 == 0) and at the end of a partially consumed one.
        The committed-window reader and every label/score/note stay as they
        were; the H-52 skip path is unaffected because it scans forward from
        the reported junk position.
New test: three unit tests in src/signatures/jpeg.rs — deterministic
        [0x12,0x41,FF,D9] fast-reader case, 2,000 seeded streams against a
        byte-wise reference reader, and the committed jpeg_02 corpus JPEG
        with one 00 or 41 byte before EOI. All three fail on the pre-fix
        build. scripts/jpeg_trailer_diff.py is committed as the A/B
        validation-field differential.
Evidence: scripts/jpeg_trailer_diff.py, seed 7, frozen A = 7a712a7 versus
        H-53 B: 88/600 one-junk-byte variants differed before the fix
        (44 junk1_00 + 44 junk1_41; clean, two-byte and cut: 0). After:
        0/1,500 variants for seed 7 and 0/1,500 for seed 11 (300 files x
        clean/junk1_00/junk1_41/junk2/cut60). Splice property 4,000 pairs:
        3 accepted = 0.0008 (limit 0.001). Decode/default wall on the raw
        DeletedImage twin, five interleaved rounds: tmpfs default 0.252 s /
        decode 0.444 s = 1.762x (limit 1.8x); ext4 0.754 / 0.926 s =
        1.228x. Both modes keep digest
        6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64
        (254 files, 10,543,163 B). cargo test --all-features --locked:
        286 registered, 278 passed, 8 ignored, 0 failed; fmt and clippy
        clean.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h54.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: the junk-byte class now has a committed differential
        plus a corpus-based unit test; other validation fields remain covered
        by the H-52 identity differential. No report key, label, score, note,
        exit code or frozen threshold changed; no dependency change.
```

### Part Q H-55 — hostile E01 metadata is bounded and opens linearly (2026-12-11)

```text
Task: H-55 — assign_stored_lengths scanned the sorted section boundaries
        linearly for every chunk, so a 4.7 MB hostile table with 400k chunks
        and 40k sections opened in 17.4 s; parse_sections also had no cap on
        sections/table entries and charged none of the chunk table to
        --max-memory (1M chunks 80 MiB, 4M chunks 309 MiB VmHWM).
Change: src/image/e01.rs — the boundary search uses partition_point on the
        sorted boundaries; ContainerLimits (max_sections, max_bytes, stop)
        threads through OpenOptions and E01Image::open_with_limits. The
        chunk-table estimate (40 B ChunkRef + 8 B starts) is checked before
        the entries are read and try_reserve_exact, per segment and across
        segments, with a 2^26-chunk hard cap. The stop closure is polled for
        every descriptor and every 4,096 table entries. src/cli.rs gains
        --max-container-sections on scan and info and --max-memory on info;
        scan passes SIGINT plus the --time-budget deadline (opening now
        counts against the budget and the remainder is handed to the scan).
New test: tests/e01_hostile.rs — the 20k/2k versus 80k/8k open ratio, the
        1M-chunk 16 MiB budget error and 10-section cap, and a latched stop
        aborting an open; src/image/e01.rs unit test compares partition_point
        with the old linear find on 500 seeded boundary sets.
Evidence: red ratio 0.689 s -> 11.13 s = 16.16x on the pre-fix build (limit
        6x); after the fix 17.8 ms -> 75.1 ms = 4.22x. mk_hostile_e01.py
        400000 40000 (4.6 MB) opens in 0.118 s. The 4M-chunk/40k-section
        file (19.0 MB) fails at --max-memory 16M with "E01 chunk table needs
        183 MiB (> --max-memory 16.0 MiB)" in 6 ms / 0.2 MiB VmHWM and
        opens at 1G with 309 MiB VmHWM. scripts/fuzz.sh 60 fuzz_e01 green.
        Raw twin and DeletedImage.e01 both keep digest
        6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64
        (254 files, 10,543,163 B). cargo test --all-features --locked:
        290 registered, 282 passed, 8 ignored, 0 failed; fmt and clippy
        clean; G9 reports 56 scan options.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h55.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: checksums and acquisition hashes remain unverified
        (separate integrity work, H-59). Table checks are made before any
        large allocation, so a hostile declaration cannot reserve memory
        first. No format, label, score, note, carved byte, frozen threshold
        or dependency changed.
```

### Part Q H-58 — temporary output names are private and never follow planted symlinks (2026-12-11)

```text
Task: H-58 — carved outputs, the SHA256SUMS manifest and the JSON report
        derived a per-run temp name `<final>.tmp<pid>-<n>` from the pid and a
        counter and opened it with File::create (O_CREAT|O_TRUNC), which
        follows a symlink planted after the emptiness check. The frozen A POC
        overwrote a victim file and published the output as a symlink to it.
Change: src/util.rs gains create_private_temp: `<ext>.tmp<pid>-<16 hex>` with
        an OS-seeded RandomState suffix, opened O_CREAT|O_EXCL (create_new,
        mode 0644) and retried up to 8 times on AlreadyExists. src/scan.rs
        uses it in stage_output and write_file_atomic (manifest), src/report.rs
        in write_json_atomic; the final rename is unchanged. Q23: an output
        directory with group/world write bits emits OUTPUT_DIR_INSECURE
        (non-incomplete) and the run continues; nothing is refused.
New test: tests/write_durability.rs — a symlink planted at the old guessed
        temp name leaves the victim unchanged and the published file regular;
        a 0o777 output directory warns but still writes. scripts/symlink_poc.py
        reproduces the plant.
Evidence: both tests red before the fix and green after; 8/8 write-durability
        tests. POC frozen A: victim starts \x89PNG, final symlink, script exit
        1; fixed B: victim PRECIOUS, final regular, exit 0. Raw twin and
        DeletedImage.e01 keep digest 6b40d716... (254 files, 10,543,163 B,
        rc 3). cargo test --all-features --locked: 292 registered; fmt and
        clippy clean; G9 reports 56 scan options.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h58.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: the fix removes the plant/follow race; it does not make
        a group/world-writable directory a trusted evidence store. The
        warning is advisory by Q23, and an existing output symlink is still
        replaced by rename rather than refused. No output, manifest or report
        byte changed; no dependency change.
```

### Part Q H-57 — a write failure keeps the partial report, manifest and published files (2026-12-11)

```text
Task: H-57 — an output write failure returned before the report was built.
        On a 6 MiB tmpfs the frozen A build published 122 carved files and
        exited 1 with no JSON report and no SHA256SUMS; a flush failure also
        drained pending records without listing the files already renamed.
Change: src/scan.rs — flush_output_batch records every successful rename
        before returning the first publish/directory error and removes only
        the temporary files of the failed remainder. write_outputs returns
        WriteOutcome { files, warnings, error }; a stage error flushes the
        finished batch and is kept for the report. publish_scan_outputs
        appends OUTPUT_WRITE_FAILED (incomplete -> exit 3) and writes the
        manifest best-effort; the metadata-pass manifest does the same in
        src/cli.rs. The report is still written by finish_scan_report; exit 1
        remains only when the report itself cannot be written.
New test: tests/write_durability.rs — a deterministic Write error after 512
        bytes of the fourth output lists exactly the first three files and
        cleans temps; a rename onto a pre-created directory keeps the first
        published file, writes SHA256SUMS for it and exits 3. The seam is
        LAZARE_TEST_WRITE_FAIL_FILE/AFTER and is inert unless both are set.
Evidence: both tests failed before the fix (exit 1, no report) and pass
        after it. Fixed release on a 6 MiB tmpfs with --manifest: rc 3,
        122 published files, report lists exactly those 122, manifest
        present, 0 *.tmp* files, OUTPUT_WRITE_FAILED "No space left on
        device". Frozen A: rc 1, 122 files, no report, no manifest. Raw twin
        and DeletedImage.e01 keep digest 6b40d716... (254 files, 10,543,163 B,
        rc 3). cargo test --all-features --locked: 294 registered; fmt and
        clippy clean.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h57.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: a failed carved output is not retried and is not in
        the report or manifest; only files that exist are indexed. If the
        report itself cannot be written the run still exits 1 (Q24). The
        manifest stays opt-in and the test seam changes no default path.
```

### Part Q H-60 — the second SIGINT keeps the report and removes temporaries (2026-12-11)

```text
Task: H-60 — the second SIGINT called exit(130) from the ctrlc handler, which
        skipped destructors, left temporary outputs and wrote no report (the
        frozen A probe: 171 *.tmp files, no report). The interrupt state was
        a process-global OnceLock shared by successive scans, and
        count_scan_task credited an aborted header walker as read.
Change: src/scan.rs — Interrupt gains force. A later signal latches force and
        returns; only the main thread acts on it. finish_scan_report writes
        the report and then returns 130 (Q24); --free-stream/--metadata are
        skipped after a forced stop. The ctrlc handler targets the newest scan
        through a weak registry, so installing another scan retargets it and a
        finished scan is unreachable. count_scan_task returns read: !stopped,
        so bytes_scanned counts only completely header-searched chunks.
New test: src/scan.rs unit tests — a walker tripped mid-read is not credited;
        one handler dispatch stops only the latest scan and two dispatches
        latch force without exiting. tests/write_durability.rs — 24 JPEGs on
        strace with fsync delay injection, two SIGINTs to the process group:
        exit 130, report lists exactly the published files, INTERRUPTED
        warning, interrupted true, no temp files. scripts/sigint_probe2.py
        reproduces the A/B.
Evidence: the walker test was red before the fix. Frozen A on the raw twin:
        rc 130, 171 temp leftovers, no report. Fixed build: rc 130, 0 temps,
        report present and 64/64 files match disk. Single SIGINT stays exit 4
        (existing test). Raw twin and DeletedImage.e01 keep digest 6b40d716...
        (254 files, 10,543,163 B, rc 3). cargo test --all-features --locked:
        297 registered; fmt and clippy clean.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h60.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: the second signal does not abort an in-flight batch
        flush, so the durable fsyncs of that batch still finish before 130;
        a report that cannot be written still exits 1. The handler never does
        file-system work. No output, manifest or report byte changed.
```

### Part Q follow-up — the H-47 prefix guard now waits for a cut object header (2026-12-11)

```text
Task: an H-47 sampled-prefix proptest replay (found by the H-56 gate) showed a
      PDF whose prefix ended at a complete %%EOF followed by the first two
      bytes of a new object ("8 "). The analyzer declared the earlier revision
      complete; the full window selected a later revision, violating the H-47
      final-verdict contract.
Change: src/signatures/pdf.rs — looks_like_partial_revision() keeps a Smart
      verdict undecided while the 64-byte tail is a proper prefix of %%EOF,
      %PDF-, xref, startxref, trailer or of an object header (N, N G, N G o,
      N G obj). at_limit and the --pdf-eof modes are unchanged.
New test: tests/regress_h47.proptest-regressions replays the seed (committed);
      the pdf unit test covers the partial markers and the cut-object case.
Evidence: the replayed seed passes; eight more 2,000-case runs pass; raw and
      E01 DeletedImage keep digest 6b40d716... (254 files, 10,543,163 B).
```

### Part Q H-56 — the durable default is measured on a disk, and one `syncfs` per batch meets Q22 (2026-12-11)

```text
Task: H-56 — the durable default cost 2.8× --sync none on ext4, while the
        repository reported 1.12× because bench_o.py defaulted its work
        directory to /tmp (tmpfs here) and therefore did not pay for fsync.
        Q22 asks for the order temp -> syncfs -> rename -> directory fsync to
        be measured before the policy changes, adopted only if it is
        <= 1.3× --sync none on ext4.
Change: bench/perf/bench_o.py — records workdir_fs from /proc/mounts; a
        durable scenario on tmpfs/ramfs/overlay is refused with exit 2 and a
        message (an explicit --sync none is still timed and labelled); the
        image-hash and digest protocol is unchanged. src/scan.rs — on Linux,
        SyncMode::Batch issues one rustix::fs::syncfs on the output directory
        per batch before the renames, then flushes each touched directory
        once. Each and non-Linux batch keep per-file sync_all; the manifest
        keeps its own fsync before its rename. Cargo.toml/Cargo.lock declare
        the direct rustix 1 ("fs") dependency already present in the lock.
        tests/write_durability.rs — the strace test traces syncfs( and pins
        data rename after syncfs, manifest rename after fsync, directory
        flush after the renames; each/none still assert no syncfs.
Evidence: red protocol test — the old bench_o.py on tmpfs with a durable
        scenario exited 0, reported no workdir_fs and timed 0.238 s. After
        the change: tmpfs durable exits 2 with workdir_fs=tmpfs, tmpfs
        --sync none exits 0 with workdir_fs=tmpfs, ext4 durable exits 0 with
        workdir_fs=ext4. Write-stage replay (254 outputs, batch 64): none
        0.043 s, each 0.529 s, per-file-fsync batch 0.524 s, one-syncfs
        0.088 s. Full raw scan, ext4, one thread, 9 reps x 3 rounds: none
        0.216/0.216/0.217 s, batch 0.282/0.278/0.280 s = 1.306/1.287/1.290,
        overall ≈ 1.29× (each 0.694 s = 3.2×). Every run wrote 254 files,
        10,543,163 B, digest 6b40d716...; the double-SIGINT test now delays
        syncfs and still exits 130 with a report and no temps. cargo fmt,
        clippy (all targets), the write_durability tests and the full suite
        pass.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h56b.log: exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: syncfs flushes unrelated dirty data on the same file
        system, including the previous run's deletions; this whole-file-system
        behaviour is documented and accepted. XFS, btrfs, NFS, Windows and
        macOS were not measured; non-Linux keeps per-file flushes. No output
        byte, report field, warning or exit code changed.
```

### Part Q H-59 — the read counter survives thread splits, the identity oracle covers options and CI runs an E01 (2026-12-11)

```text
Task: H-59 — strace_reads.py matched only complete pread64 records and
        under-counted at --threads > 1 (0.495x on DeletedImage.raw at 2
        threads where the new scanner reads 1.119x); the A/B oracle compared
        defaults and files only; CI skipped every real-image E01 scenario.
        peak_rss_mib returned KiB.
Change: bench/perf/strace_reads2.py replaces strace_reads.py — parses the
        <unfinished ...> and <... pread64 resumed> forms and self-tests a
        known total at 1/2/4 threads; perf_gate_o.py runs the self-test
        unconditionally and counts with the new scanner. bench/perf/
        ab_bench.py --matrix runs 24 option rows (threads 2, --sync none)
        against the frozen parent, comparing exit code, files, tree digest,
        leftovers and the timing/path-stripped report; differences need an
        entry in identity-exceptions.toml. bench/perf/mk_e01.py generates a
        deterministic 64 MiB stored-chunk E01 and raw twin from committed
        corpus heads; O-SYNTH-E01 always runs, pins both hashes and the tree
        digest, checks E01/raw identity and bounds container reads. bench_o.py
        renames peak_rss_mib to peak_rss_kib.
Evidence: self-test 409,600/819,200/1,638,400 B at 1/2/4 threads, all
        attributed. On the 64 MiB fixture the old counter reports 0.762x
        (raw t2) and 0.101x (raw t4) against the new 1.109x at 1/2/4; on the
        E01 container 0.461x/0.316x against 1.083x/1.056x. On
        DeletedImage.raw t2 the old counter reports 0.495x against 1.119x.
        Matrix: 24 rows, 22 identical, 2 recorded exceptions
        (--max-work-per-candidate 1M: A 229 files/41 WORK_LIMIT, B 267/2;
        --max-memory 16M: A 217 files/exit 3, B 254/exit 0), 0 unrecorded,
        about 40 s. Generated E01 sha256 96070a1d..., raw 9965032f...,
        40 files, 1,974,295 B, digest d9836d9d...; raw 1.109x at 1/2/4
        threads, E01 1.095x/1.083x/1.056x; e01raw.py extracts the same raw
        twin. DeletedImage defaults keep digest 6b40d716....
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h59.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: the matrix compares the current tree with the frozen
        7a712a7 parent, so H-47-era output differences under non-default
        limits are recorded rather than treated as regressions; the real E01
        image stays an optional job, while the generated stored-chunk fixture
        exercises the E01 path and not compressed chunks. No default output,
        warning or exit code changed.
```

### Part Q H-61 — the throughput proposals are measured rejections (2026-12-11)

```text
Task: H-61 — the fused first-byte discovery and parallel-staging proposals
        estimated a raw 4-thread gain (0.117 -> ~0.09 s), but each needed the
        Part O A/B protocol and a >= 1.25x result before adoption.
Change: none adopted. Two implementations were built, tested and reverted:
        a single memchr3 discovery pass over the union of the three header
        first bytes, and staged 64-file write windows on the scan pool with
        an ordered publish (write + SHA-256 per worker; --sync each kept one
        file). The E01 inflate-ahead proposal was not attempted after the
        write-stage measurement.
Evidence: fused discovery 0.78x (A 0.139 / B 0.181 s), then 0.84x with
        precomputed headers and a second-byte filter (A 0.153 / B 0.178 s);
        microbenchmark 44.3 ms for three memmem passes against 119.2 ms for
        memchr3 over 260 MB (471 headers), because the first-byte union
        triples candidate density. Parallel staging passed all 11
        write_durability and 5 memory_budget tests and kept 254 files /
        10,543,163 B / digest 6b40d716... at 30.4 MiB VmHWM, but measured
        0.91x (A 0.137 / B 0.148 s, 10 reps, 4 threads, --sync none). Phase
        split (8 reps): full 0.1246 -> 0.1445 s, scan-only 0.0867 -> 0.0876 s,
        discovery-only 0.0564 -> 0.0602 s, so the serial write stage grew
        from 0.038 to 0.057 s. The pre-change 1 -> 4 thread scaling is
        already 0.2501 -> 0.1433 s full (0.573x), 0.1823 -> 0.0849 s
        scan-only and 0.1494 -> 0.0621 s discovery-only; discovery is ~60% of
        the 1-thread wall and the write stage must overlap carving to matter.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h61.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: H-61 remains a proposal, not a regression: no code,
        threshold or baseline changed. A future attempt should overlap the
        re-read/verify/write of each output with the carve stage (the bytes
        are produced there) and must beat the same 1.25x bar on raw and E01.
```

### Part Q H-62 — the inflate back-end is named and its corrupt-stream cut is pinned (2026-12-11)

```text
Task: H-62 — four truncated PNG sizes depend on the inflate back-end; Q20's
        zlib-rs digest c4c32469... differed from the required 6b40d716...
        without an explanation.
Change: no output change. tool_info now carries inflate_backend, built from
        Cargo.lock as "miniz_oxide 0.9.1 (flate2 1.1.11)"; the schema, the
        contract test and docs/REPORT.md describe it. A unit test pins one
        corrupt zlib stream to the current decoder's cut so a future back-end
        change cannot be silent. The structural PNG-end fix was rejected for
        this run because it would change four default files and the digest.
Evidence: zlib-rs differs in exactly four PNGs (offsets 26,272,069 /
        26,352,874 / 135,526,115 / 136,621,582; miniz/zlib sizes 2,656/665,
        4,509/4,504, 16,499/16,478, 414/428). The pinned 2195-byte fixture
        has a bit flipped at byte 452: reference zlib rejects it there,
        miniz_oxide 0.9.1 consumes 2,189 bytes and stops at the last complete
        row. The contract test also checks the exact Cargo.lock versions.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h62.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: the four sizes still move if flate2's backend changes;
        the report now says which decoder ran, and the pin forces a deliberate
        update. A structural cut can only land with a new default-digest
        decision (D-114).
```

### Part Q H-63 — interrupt module moved, enum help and budget scope documented (2026-12-11)

```text
Task: H-63 — scan.rs is 8.3 k lines, several ValueEnum variants print
        generated placeholder help, --max-memory's exclusions are undocumented
        and the toolchain pin is not stated next to the build instructions.
Change: pure move of the SIGINT state to src/scan/interrupt.rs with
        scan::Interrupt / scan::install_interrupt_handler re-exports; real
        #[value(help)] text for FileType, ScanMode and PdfEofMode; README,
        docs/REPORT.md and the --max-memory help now name the E01 chunk table
        (40 B/chunk), per-thread inflate buffers (<= 1 MiB each) and allocator
        overhead as outside the budget; README states the 1.100.0 pin and that
        reports record the actual compiler. No behaviour or digest change.
Evidence: scan.rs shrinks by the moved block; test count stays 299; the built
        binary prints real variant help and no "variant of" placeholders; no
        test, threshold, baseline, warning code or exit code changed. The
        remaining H-63 smells (budget/write/repair split, dist history, fuzz
        corpus, lock churn) are recorded as open follow-ups.
Gate: GATE GREEN (scripts/gate.sh, 2026-12-11; /home/kali/gate-logs/h63.log:
      exit 0; dist stale outside CI as expected until the Part Q final rebuild).
Residual risk / next: the move is mechanical, but the other module splits are
        larger and should land one at a time with the same digest/test-count
        oracle. No memory is newly charged; charging the E01 table and
        inflate buffers would change --max-memory accounting and needs its own
        measured decision.
```

### Part Q review follow-up — leftovers of H-47/H-53/H-55/H-58 (2026-12-12)

```text
Task: verify the Part Q commits (5abe38c..b4b7bd5) and fix what the review
        found: L1 (H-53), L3 (H-58), L4 (H-55), L6 (H-47). Findings not fixed
        here: L2/L5/L7/L8 (see below).
Change: src/scan.rs — exchange documents that TooLarge consumes nothing;
        attempt_repair keeps the carve guard armed on TooLarge and still
        returns the D-104 CANDIDATE_SKIPPED_BUDGET outcome (D-116);
        insecure_output_dir_warning tests mode & 0o002 (D-117).
        src/image/e01.rs — the 2^26 chunk cap applies only without a byte
        budget (D-118); the scan --max-memory help and README name the E01
        chunk-table check. src/signatures/pdf.rs — the partial-revision guard
        reads the window end, requires search_end == data.len() and bounds the
        token length (D-119).
New test: tests/repair_budget.rs repair_that_cannot_fit_the_budget_is_skipped_without_leaking_its_permit
        (times out on b4b7bd5); scan.rs unit tests exchange_too_large_* /
        exchange_interrupted_*; d117_tests; tests/write_durability.rs
        group_writable_output_directory_does_not_warn (the old test is renamed
        world_writable_...); e01.rs d118_* ; pdf.rs three window-end tests.
Evidence: H-53 matrix (16/20/24/28/32M, 2 threads) 10/10 exit 0 with 2 repaired
        files on b4b7bd5; 7a712a7 hangs at 32M. closed-object PDF at 16 MiB-116
        B: b4b7bd5 hangs (--time-budget and SIGINT ignored), the fix exits 3
        with one CANDIDATE_SKIPPED_BUDGET and carves a PDF placed after it. ab_bench --matrix vs 7a712a7: 22 identical + 2 exceptions
        under umask 002 (22 DIFF on b4b7bd5, warnings only). PDF window: 2.002x
        -> 1.003x. 70M-chunk E01: rejected at 8G on b4b7bd5, opens past the
        cap now. Default digest 6b40d716... (254 files) unchanged on raw and
        E01.
Gate: see the run log of this session; dist/ is stale (built from 9895a08).
Residual risk / next: L2 (repair working set ~600 MiB per repairing worker is
        outside --max-memory; identical on 7a712a7/4bcc09c); L5 (no escape
        hatch after H-60: a stuck scan can only be killed with SIGKILL; a third
        SIGINT exit would partly reverse D-109 and needs its own decision);
        L7 (the flush_output_batch too_many_arguments allow has no
        justification); L8 (an interrupt or expired --time-budget while an E01
        opens exits 1 without a report).
```

### Part Q review follow-up 2 — D-120: decline the repair, keep the file (2026-12-12)

```text
Task: the question D-116 left open (skip the candidate or decline the repair
        when the rebuilt file cannot fit --max-memory). The maintainer asked
        for the best-practice option.
Change: src/scan.rs — the BudgetWaitError::TooLarge arm of attempt_repair
        records the reason and falls through (the guard stays armed); no
        SkippedBudget outcome for an oversized repair. README item 10, REPORT
        item 11 and CHANGELOG describe the net effect.
New test: tests/repair_budget.rs repair_that_cannot_fit_the_budget_keeps_the_file_and_does_not_hang
        (replaces the skip variant; times out with the disarm() restored).
Evidence: near-budget PDFs (16,777,100 / 16,777,200 B, --max-memory 16M
        --repair, 1 and 2 threads): exit 0, one unrepaired file with the
        note, b4b7bd5 hangs, 7a41707 exits 3; composite image: 2 files.
Gate: see the commit that follows the last item of this follow-up.
Residual risk / next: the signal is per file only; a report-level warning for
        a declined repair would need new plumbing (see D-120).
```

### Part Q review follow-up 3 — D-121: create output directories 0755 (2026-12-12)

```text
Task: the D-117 trade-off (a narrowed rule leaves a gap for shared-group
        directories). The maintainer asked for the best-practice option.
Change: src/util.rs create_output_dir_all (DirBuilder, mode 0o755 on Unix);
        src/scan.rs prepare_output_dir and ensure_output_parent use it, and
        insecure_output_dir_warning tests mode & 0o022 again with D-107's
        message. REPORT, CHANGELOG describe the net effect.
New test: scan.rs d121_tests (replaces d117_tests); tests/write_durability.rs
        group_writable_output_directory_warns (replaces ..._does_not_warn) and
        created_output_directory::* (umask 002 and 077 through sh -c); the
        umask 002 test and the unit test fail with create_dir_all put back.
Evidence: see D-121; ab_bench --matrix vs 7a712a7 under umask 002 is recorded
        in the commit message.
Residual risk / next: a directory the user pre-creates under umask 002 (0775)
        still warns on every run (true, chmod 755 silences it).
```

### Part Q review follow-up 4 — D-122: a third SIGINT exits (2026-12-12)

```text
Task: L5 left open by the review (no way to end a run stuck in a blocking read
        after H-60). The maintainer asked for the best-practice option.
Change: src/scan/interrupt.rs — Interrupt::request returns a saturating
        count, dispatch_interrupt returns it, on_sigint (the ctrlc closure)
        prints the second/third notice and exits 130 on the third signal.
        README exit-code table (new 130 row, the false "exits immediately"
        removed), REPORT and CHANGELOG describe it.
New test: scan::interrupt::tests (4); tests/sigint_escape.rs (stdin pipe that
        never delivers, 2 SIGINTs leave it alive, the 3rd exits 130; fails
        with the exit removed); interrupt_handler_targets_only_the_latest_scan
        also pins that a third dispatch returns instead of exiting.
Gate: see the commit message.
Residual risk / next: no temporary registry, so the escape leaves *.tmp* files
        (documented); the exit code of two signals still depends on when
        forced() is read (next entry).
```

### Part Q review follow-up 5 — D-123: the exit status reads the latch late (2026-12-12)

```text
Task: the H-60 exit-code race left open by the review (4 vs 130 for the same
        two SIGINTs depending on when they landed).
Change: src/cli.rs — finish_scan_report takes &Interrupt, scan_exit_code reads
        forced() after write_reports; the early sample only gates the optional
        passes. REPORT and CHANGELOG describe the precedence.
New test: cli::exit_code_tests (2); tests/write_durability.rs
        double_sigint::second_sigint_while_the_report_is_written_exits_130
        (strace holds the report rename; fails with Some(0) on the old logic).
Evidence: hand probe on 0f6865a: exit 0, 0, 0; after the change 130, 130, 130.
Gate: see the commit message.
Residual risk / next: none known; a signal after the exit decision is too late.
```

### Part Q review follow-up 6 — D-124: no too_many_arguments allow (2026-12-12)

```text
Task: L7 (an unjustified allow on flush_output_batch) turned out to be five
        allows against the H-22 policy of zero; H-44 added four, H-56 one.
Change: src/scan.rs DetailInputs and WriteCtx; src/signatures/pdf_validate.rs
        XrefView; scripts/gate.sh fails on the attribute. No behaviour change.
New test: none (a pure refactor); the gate step is the regression guard.
Evidence: clippy and the H-22 lint clean, guard silent on the repo and
        positive on a synthetic allow, full suite, default digest 6b40d716...
        on the raw twin and DeletedImage.e01.
Gate: see the commit message.
Residual risk / next: none; a new allow now fails the gate.
```

### Part Q review follow-up 7 — D-123 test: pick the traced lazare by its executable (2026-12-12)

```text
Task: the D-123 strace test took the first child of strace as lazare. strace
        forks short-lived helpers while it starts and the tracee is a copy of
        strace until its exec, so the first child is lazare only most of the
        time (a probe of 8 starts saw a first child that was already gone
        once), and the later `kill -s INT` then fails.
Change: tests/write_durability.rs child_pid() returns the child whose
        /proc/<pid>/exe is the lazare binary. No product code changes.
Evidence: 15 consecutive runs of the test pass; the whole write_durability
        suite passes (15 tests).
Gate: see the commit message.
Residual risk / next: none; the L8 tests (next entry) use the same helper.
```

### Part Q review follow-up 8 — D-125: a stop while the image opens (2026-12-12)

```text
Task: L8, a SIGINT or an expired --time-budget while an E01 opens exited 1 with
        "error: opening the EWF image was interrupted".
Change: image::OpenStopped (typed error, three sites in e01.rs); cli::scan maps
        it with open_stopped_outcome (130, 4, else 3), prints one line and
        writes no report. README, REPORT, CHANGELOG, DECISIONS say so.
New test: tests/e01_hostile.rs h55_stopped_open_is_a_typed_error and
        cli_stop_while_opening (strace holds the image openat: SIGINT -> 4,
        --time-budget 1 -> 3, no report); cli::exit_code_tests (1). Red probe:
        with the downcast arm disabled both CLI tests fail with exit 1.
Evidence: 15 consecutive runs of each CLI test pass; the release binary built
        before the change gave exit 1 under the same strace hold.
Gate: see the commit message.
Residual risk / next: only the E01 reader polls the stop while opening; VHD,
        VMDK, split raw and a stdin spool do not (documented, D-125).
```

### Part Q review follow-up 9 — D-125 tests: Linux only (2026-12-12)

```text
Task: cli_stop_while_opening was cfg(unix) but its helpers (child_pid,
        sigint_handler_installed) are used only by a Linux-gated test, so a
        macOS build (the CI test matrix has macos-latest) would carry dead
        code, and the repository has broken a non-Linux build this way before
        (9895a08).
Change: the module is cfg(target_os = "linux") like double_sigint; strace and
        /proc exist only there. No product code changes.
Evidence: fmt, clippy --all-targets -D warnings and the e01_hostile tests pass
        on Linux; the test count (326) is unchanged. The macOS and Windows
        builds were not compiled here (no such targets installed).
Gate: see the commit message.
Residual risk / next: none known.
```

### UI redesign — D-126: one terminal presentation layer (2026-12-12)

```text
Task: redesign the terminal output like sqlmap/nmap/ffuf (banner, run
        configuration, timestamped log lines, one in-place status line, a [+]
        line per file, results table, footer), presentation only: same flags
        and defaults, same carved files, reports and exit statuses.
Change: new src/ui/ (facade, one renderer thread, pure formatters); every
        println!/eprintln! in cli, scan, fs and signatures goes through it, and
        scripts/gate.sh fails on a direct print or io::stdout()/stderr() outside
        it. Progress is two display-only atomics read by the renderer. New
        flags: --no-banner, --json, --log-file, -vv, --color, --no-color,
        --debug. --help is grouped (Input, Detection, Output, Display, Misc)
        and ends with examples. docs/UI.md, D-126, README "Terminal output",
        CHANGELOG, DEPENDENCIES (anstream and anstyle direct, terminal_size
        new), fuzz/Cargo.lock (+13 lines).
New tests: 77 (326 -> 403 registered): tests/ui_output.rs 22 (pseudo-terminal
        runs at 60 and 80 columns, status-line replay, NO_COLOR, TERM=dumb,
        -q, closed stdout, SIGINT) and 55 unit tests (ui:: 50,
        cli::display_flag_tests 5). scan_help_is_grouped_and_ends_with_examples
        was written first and failed until the help rewrite. No existing test
        was edited.
Evidence: scripts/gate.sh green (401 passed, 0 failed, 2 ignored). A/B against
        a release build of 4a3b6c3: ab_bench --matrix 24/24 identical; FAT32,
        NTFS and E01, 19 option sets, identical exit, tree digest, file count,
        leftovers and stripped report; --time-budget exits 3 and SIGINT 4 on
        both. Timing, same machine: 0.436 s vs 0.426 s (E01, 9 runs), 0.031 s
        vs 0.031 s (64 MiB random, 15 runs). clippy -D warnings on the host,
        windows-gnu and apple-darwin; cargo check musl; cargo +1.85 check
        --locked; A10 cast count 225, unchanged. The gate itself found a
        rustdoc link error (an outer and an inner doc comment on pub mod ui)
        and the stale fuzz lock; both fixed.
Gate: scripts/gate.sh GREEN on the working tree. SKIPPED: actionlint,
        cargo-deny, cargo-audit, coverage, fuzz smoke (not installed),
        check_dist (stale dist, as before). Not run: Windows or macOS
        execution, the msvc triple, cargo fuzz.
Residual risk / next: the Windows console path (VT enable, console API
        fallback) is compiled and linted, not run; a live terminal resize was
        not exercised; --json lines are written after the scan, not live.
```

### H-47 follow-up — D-127: a footer after bytes that are no revision (2026-12-12)

```text
Task: tests/regress_h47.rs::sampled_final_prefix_verdicts_are_stable (a
        proptest with a fresh seed per run) failed in two CI runs (Linux on
        a1b8725, macOS on 576e53c) and passed on rerun. Replayed from its
        seed it fails every time: a PDF with 227 stray bytes between its first
        revision and an update got a final verdict at revision 1 from a short
        window and revision 2 from the whole input.
Change: src/signatures/pdf.rs and src/scan.rs. In smart mode only the footers
        that follow one another count: a revision marker (xref, startxref,
        trailer, obj) or another %%EOF within 64 bytes after the previous
        footer, leading whitespace skipped (attached_footer_count). The guard
        and the choice use the same test, and the guard asks about the last
        footer of the chain; a window that shows fewer than 64 bytes after the
        footer is not final; the "no object headers" rejection moved after the
        guard. A value change for one input shape (a later footer after 64 or
        more bytes that are no revision is no longer reached; the note counts
        the chain). first and last are unchanged. B-06 (--fragment-recovery):
        a PDF carve that ends at a footer another %%EOF follows (within 64 KiB,
        the extent and the next %PDF-) is handed to B-06 as a carve with two
        footers was (footer_follows_carve); without it
        s12_interleaved_fragments_are_recovered_exactly failed in the gate.
        README, CHANGELOG and D-127 say so.
New tests: 16 (403 -> 419 registered): 7 unit tests in signatures::pdf, 3 unit
        tests for footer_follows_carve, the deterministic
        d127_every_prefix_of_the_known_violating_pdf_inputs_is_stable in
        regress_h47, 3 scanner tests in tests/pdf_window_independence.rs and 2
        B-06 tests in tests/pdf_interleaved_footers.rs; the CI seed is saved as
        a cc line. Red probe: with the 576e53c logic swapped back in, 6 of the
        7 pdf unit tests, the seed test, the cc line, 2 of the 3 scanner tests
        and 1 of the 2 B-06 tests fail (the others pin behaviour that must not
        change); with the analyzer change alone the other B-06 test fails. No
        existing test was edited.
Evidence: see D-127. 3,000,000 generated PDFs: 159 violations on 576e53c, 0 on
        the fix; 300,000 other PDFs with every prefix (1,133,458,764): 0;
        pre-H-47 oracle hashes unchanged; 27 of 1,000,000 full verdicts changed
        (all revision 2 or 3 to 1); ab_bench --matrix 120/120 identical against
        the 11092be dist; DeletedImage digest 6b40d716 unchanged; timing
        within noise.
Gate: see the commit message.
Residual risk / next: the value change is deliberate and limited to PDFs with a
        later footer after 64 or more unrelated bytes. A real PDF whose update
        starts after more than 64 bytes that are neither whitespace nor a
        revision marker is now carved up to its first footer, as docs/guide.md
        A-01 prescribes. The generator-based search found no other hole in the
        property for PDF, JPEG or PNG; it samples prefixes at footers and
        every 191 bytes (exhaustive for 300,000 PDFs), it is not a proof. B-06
        cannot tell two interleaved PDFs apart when only their second
        fragments differ (both tails validate); that was so before D-127 and
        is unchanged. With --fragment-recovery the new look reads up to 64 KiB
        past each PDF carve (+3.5% bytes on a 326-PDF volume, +0.15% to +0.26%
        on the benchmark images), and on that volume (35 incremental PDFs, 977
        of 1,024 B-06 work units before) the run now reaches
        FRAGMENT_CANDIDATE_LIMIT (exit 3) because two adjacent intact copies
        are no longer replaced by a false verified join; D-127 has the numbers.
```

### Opt-in extras D-128 to D-132 — five lessons from commercial recovery tools (2026-12-12)

```text
Task: try five lessons from commercial recovery tools in Lazare, each as a thin,
      tested, opt-in slice: (1) read file-system structure (--extended-fs), (2) an
      HTML report to choose what to keep, (3) save and resume a scan session,
      (4) multi-fragment assembly, (5) a read-error-tolerant disk imager. A
      sixth lesson (user-defined types) was not requested and is not done.
Commit: 9a22e76 (local branch exp/commercial-lessons, from main 4c518ed). dist/
        was not rebuilt in that commit; the dist rebuild after D-134 covers it.
Change: new src/fs/{exfat,backup}.rs, src/session.rs, src/html/{mod,exif,thumb}.rs,
        src/scan/png_chain.rs, src/imaging.rs, src/cli/image_cmd.rs; edited
        src/fs/{fat32,mod,ntfs}.rs, src/image/mod.rs (per-sector read retries in
        PolicySource; open_image_with_read_retries), src/cli.rs, src/scan.rs,
        src/io.rs, src/lib.rs, src/ui/hint.rs; docs/report.schema.json (additive:
        volume kind fat12/fat16/exfat, options.max_fragments); docs/DECISIONS.md
        D-128..D-132, docs/REPORT.md section 3.17, docs/ARCHITECTURE.md, docs/UI.md,
        README.md, CHANGELOG.md. B-03 moves OPEN -> PARTIAL in this file and in
        docs/REVIEW_RESPONSE.md; the B-06 remainder now says n-fragment assembly
        exists for PNG only, behind --max-fragments.
New tests: tests/{exfat,fat_legacy,html_report,session,png_chain,imaging}.rs
        (13+1 ignored, 11, 8, 9, 8, 16), seven added tests, a proptest and an
        ntfs-3g test in tests/metadata.rs, unit tests in src/{html,session,imaging}
        and src/image/mod.rs. Two of them (regions_tile_*) are the D-78 tiling
        check for FAT12/16 and exFAT. No existing test was changed; the only edit
        to shared test code is the max_fragments initialiser in tests/common/mod.rs.
Measurement: default runs are unchanged: ab_bench.py --matrix 24 of 24 rows on
        each of mixed_fat32, mixed_ntfs and the raw twin of DeletedImage.e01, and
        fs_identity.py 32 of 32 filesystem-aware rows, identical to the shipped
        dist binary (re-run with the final release build, after the last code
        edit); the same
        bytes read (72,986,421 B / 229 preads on mixed_fat32; 72,093,394 B / 226
        on mixed_ntfs) and the same timings (raw twin 0.172 -> 0.166 s, E01 0.639
        -> 0.642 s, mixed_fat32 0.047 -> 0.047 s, 15 interleaved runs).
        (1) mkfs.fat FAT12 1.4 MiB and FAT16 16 MiB (two cluster sizes): default
        info exits 1, --extended-fs detects them and 4 of 4 deleted files per
        volume are carved byte-exact with their names; regions[] tiling checked on
        five oracle volumes in four modes (20 of 20; the two exFAT volumes held
        no deleted file, so for exFAT that proves tiling only). (2) all-deleted_ntfs.img: 18
        embedded previews, 697,271 bytes, no script, CSP present, 30 files.
        (3) 1 GiB image: 0.65 -> 0.06 s with --resume, identical files[]; E01
        0.56 -> 0.26 s. (4) PNG in 3 pieces 0 -> 10 of 16, in 4 pieces 0 -> 9 of
        16 (16 of 16 each with 8 KiB IDAT chunks), 0 splices; JPEG not implemented
        (baseline 0 of 54). (5) DeletedImage.e01 (250 MiB) -> raw in 1.3 s (194
        MiB/s), SHA-256 equal to the independent decoder bench/perf/e01raw.py;
        --sparse 158,224 KiB on disk against 255,504 KiB; SIGINT x1 / x2 / x3:
        exit 4 / 130 / 130, temporary file removed except after the third.
Gate: LAZARE_REQUIRE_MKNTFS=1 scripts/gate.sh -> GATE GREEN: fmt; clippy -D
        warnings on all targets; size and argument limits; A10 225 (unchanged);
        524 passed, 0 failed, 3 ignored (527 registered, 49 binaries); rustdoc -D
        warnings; MSRV 1.85; G9 67 options / 527 tests; status green; PERF GREEN;
        Part O PASS; review repro 34 scenarios, 0 failures, 2 skipped (X08, X17 as
        before); golden D0 8/8; benchmark smoke. Skipped, tools not installed:
        actionlint, cargo-deny, cargo-audit, coverage, fuzz smoke. DIST OK is
        reported only because nothing is committed: check_dist diffs the
        committed src/ against the commit the binaries came from (a02bbb1), so
        after a commit it prints DIST STALE (exit 1 under CI=true) until dist/ is
        rebuilt. Windows: clippy -D warnings for x86_64-pc-windows-gnu and
        x86_64-apple-darwin, and the lib, imaging, session, html_report,
        png_chain, exfat, fat_legacy, cli_contract and ui_output tests under Wine
        (run before the two tiling tests were added); nothing was run on macOS.
Decision: D-128 --extended-fs; D-129 --html-report; D-130 --save-session and
        --resume; D-131 --max-fragments (PNG chained chunk-CRC); D-132 lazare image.
Residual risk / next: every new reader is verified against our own builders plus
        the oracle tools named in D-128 (mkfs.fat/mdel, fsck.exfat, dump.exfat, one
        real ntfs-3g volume), not against volumes written by other implementations;
        the orphan-MFT and orphan-FAT-directory scans, the known-size two-fragment
        carve, JPEG multi-fragment assembly and a multi-pass imager are designed
        only or not done; lazare image stops on an I/O error in a stored E01 chunk
        (the reader is shared with scan; D-132); the new parsers have proptests
        but were not fuzzed (cargo-fuzz and nightly are not installed). D-128 also
        records two existing defects of the default NTFS metadata pass
        (lowest_vcn offset, parent sequence comparison) that this work left alone.
```

None of the five changes a default run; every one is behind a flag or a new
command. Nothing was committed, pushed or rebuilt into `dist/`.

### D-133 — filesystem support is the default; the other extras stay explicit (2026-12-13)

```text
Task: merge the D-128..D-132 features "per best practice, not only opt-in": make
      the ones that are more correct by default the default, keep the ones that
      write a file, take an input or cost something nobody asked for explicit,
      and say why for each. Delegated decision; one commit of its own so it can
      be reverted alone.
Commit: 2b124dd, the second of the two commits on exp/commercial-lessons (after
        9a22e76). dist/ was not rebuilt in that commit; the dist rebuild after
        D-134 covers it.
Change: D-128 is the default: src/fs/mod.rs loses DetectOptions, the *_with
        functions, EXTENDED_MARKER and `supported()`; probe order NTFS, FAT32,
        exFAT, FAT12/16, then the backup boot sectors when the primary one
        identifies nothing. src/fs/ntfs.rs: lowest_vcn (read at 0x28) is gone,
        start_vcn (0x10) is the only rule; the parent is compared with its own
        current sequence number; extension records are skipped as files;
        $ATTRIBUTE_LIST is always resolved. src/fs/fat32.rs: a FAT12/16 volume
        needs a media descriptor (>= 0xF0) in its first FAT entry. src/cli.rs:
        --extended-fs removed from info and scan, help text and errors name
        FAT12/16/32, exFAT and NTFS. README, CHANGELOG, REPORT 3.17,
        ARCHITECTURE, REVIEW_RESPONSE, DECISIONS (D-133, amendment lines under
        D-128 and D-131), the B-03 row here. Kept explicit: --html-report,
        --save-session/--resume, --max-fragments (default 2), lazare image.
Tests: with the defaults flipped and nothing else edited the suite gave 517
        passed, 7 failed of 524; all seven were tests of this branch asserting
        the opt-in (exfat 2, fat_legacy 3, metadata 2) and none that existed
        before the branch. They were rewritten (D-133 lists each, with the
        --no-fs negative cases kept); three tests were added in
        tests/fat_legacy.rs; export_fixture_for_fsck_exfat also writes
        deleted.img. Removing the media-descriptor check fails two of the new
        tests.
Measurement (release build vs the shipped dist binary): raw-carving matrix 24
        of 24 identical on each of mixed_fat32, mixed_ntfs and the raw twin of
        DeletedImage.e01; filesystem-aware rows 28 of 32 identical, the four
        NTFS --metadata rows differ by the false unsupported_mft_feature /
        parent_sequence_mismatch notes and the METADATA_UNSUPPORTED warning only
        (30 of 30 and 20 of 20 files; same files, hashes, validity, exit 0).
        Default scan: same tree on the raw twin, the E01 and mixed_fat32; the
        report of an image with no filesystem differs in the wording of
        FS_DETECTION_FAILED only; +3,072 bytes read (six 512-byte reads, +0.004%);
        medians 0.163 -> 0.169 s, 0.637 -> 0.637 s, 0.052 -> 0.048 s (15 runs).
        --metadata on NTFS 0.243 -> 0.239 s and 0.403 -> 0.403 s (9 runs).
        FAT media (mkfs.fat FAT12, FAT16, FAT16 behind an MBR; exFAT fixture bare
        and behind an MBR): default scan was raw, FS_DETECTION_FAILED, exit 3,
        five files (four deleted, one live); now unallocated, exit 0, the four
        deleted files with names; --mode raw still five; --no-fs identical;
        info exit 1 -> 0 on all five images. False-positive soak: 0 accepted of
        1,035,281 natural sectors (apart from real boot sectors) and of 1,000,000
        random signed sectors; 986,284 of 1,000,000 in-range BPBs over a zeroed
        area accepted before the media-descriptor check, 0 of 300,000 after (6.6%
        with a noisy FAT area). D1 profile with --validate decode: --max-fragments
        2 and 4 identical (recall 5 of 6, 0 of 5 spliced, 0 of 24 false
        positives, 8.2 s and 8.1 s). fsck.exfat clean on live.img and deleted.img.
Gate: LAZARE_REQUIRE_MKNTFS=1 scripts/gate.sh -> GATE GREEN: fmt;
        clippy -D warnings on all targets; size and argument limits; A10 225
        (unchanged); 527 passed, 0 failed, 3 ignored (530 registered, 49
        binaries); rustdoc -D warnings; MSRV 1.85; G9 66 options / 530 tests;
        status green; PERF GREEN (s9_4m 0.371x, rand64m 0.890x of the committed
        baselines); Part O PASS (read ratios 1.04x, 1.11x, 1.08x, the same as the
        previous green gate); review repro 34 scenarios, 0 failures, 2 skipped
        (X08, X17 as before; R7 and X19 pass); golden D0 8/8; benchmark smoke.
        Skipped, tools not installed: actionlint, cargo-deny, cargo-audit,
        coverage, fuzz smoke. DIST OK is reported only because nothing is
        committed. Also run after the last code edit: clippy -D warnings for
        x86_64-pc-windows-gnu and x86_64-apple-darwin, and cargo check of the
        fuzz crate (both clean); the Wine runs of the earlier work were not
        repeated for D-133 and nothing was run on macOS.
Decision: D-133.
Residual risk / next: the FAT12/16 and exFAT readers are verified against our
        own writers and mkfs.fat/fsck.exfat, not against volumes written by
        cameras or other implementations; a real volume whose first FAT entry is
        below 0xF0 is scanned raw as before; --max-fragments needs an
        independently fragmented corpus and a timing on a PNG-rich image before
        it can be the default; the E01 stored-chunk I/O-error behaviour of
        `image` and `scan` still needs its own decision; nothing was run on
        macOS.
```

None of the four remaining extras changes a default run. Nothing was pushed and
`dist/` was not rebuilt: `check_dist` compares the committed `src/` with the
commit the binaries came from (a02bbb1) and will say DIST STALE (exit 1 under
`CI=true`) until `dist/` is rebuilt from the new tree.

### UI redo — D-134: the designed terminal look, an ASCII fallback (2026-12-13)

```text
Task: redo the terminal UI after ui-artifacts.zip (carving-window banner, green
        headings, gray frames, a column header over the findings) and make sure
        it does not break on Windows, macOS or any other environment.
        Presentation only: same flags, carved files, reports and exit statuses.
Commit: the D-134 commit on branch ui-d134-terminal-ui (an entry cannot name the
        commit that holds it: `git log --grep=D-134`); the dist rebuild is the
        commit after it.
Change: src/ui/term.rs CharsetPolicy (pure, read once in ui::init) chooses
        between two banners; src/ui/banner.rs keeps the D-126 ASCII banner and
        adds window_lines (58-column frame, needs 59 columns, glyph whitelist);
        src/ui/lines.rs restyles everything to the 16 basic ANSI colours (gray =
        bright black, no dim outside [DEBUG]) and adds the terminal layout
        (BlockLayout/BlockEnd, finding_header, table_block_with) beside the
        unchanged plain builders; src/ui/render.rs picks the layout by tty and
        hides Version/Started only while a banner is on screen; src/ui/mod.rs
        gains Row/Tone (footer is generic over Into<Row>); src/scan.rs gives the
        summary rows their tones. README, CHANGELOG, docs/UI.md (layout, colours,
        character-set rules, Windows and macOS notes, both banners, two real
        samples), D-134 with an "Amended by" note under D-126. No flag, no
        dependency, no unsafe, no engine change.
New tests: 43 (530 -> 573 registered): ui::term 10
        (CharsetPolicy per platform rule), ui::banner 10, ui::lines 15,
        tests/ui_output.rs 8 (two on every OS: a pipe never gets a non-ASCII
        byte, the plain layout is kept; six on a pseudo-terminal under explicit
        locales). No existing test was edited (the diff of every test
        module is additions only).
Evidence: vs the D-126 binary (dist, a02bbb1), piped, 4 MiB of
        mixed_fat32 with --mode raw --no-fs: default, -q, -v, --log-file,
        --json, --color always and --color always --no-banner give identical
        stderr, stdout, log file and exit status after masking clock, date,
        elapsed, rate and output path (forced-colour runs after removing SGR;
        SGR set {0 1 2 33 36 92 94 96 97} -> {0 1 32 33 90 97}); the --log-file
        written during a UTF-8 terminal run (tmux, 100 columns) is identical
        and pure ASCII. tmux runs at 20
        to 250 columns under C.UTF-8, C, NO_COLOR and TERM=dumb: layout, glyphs
        and colour runs compared with the package's screenshots. The
        x86_64-pc-windows-gnu exe under Wine 10 in tmux: ASCII banner without
        WT_SESSION, window banner with it, every glyph intact, fallback at 58
        columns; Wine's own console breaks rows well short of the width, ASCII
        ones too (the D-126 exe from dist does the same at 58, 60 and 100
        columns), so this says nothing about a real Windows console. clippy -D warnings on the windows-gnu and
        apple-darwin targets (found two helpers that were dead code off Linux).
        cargo +1.85 check --locked on lib and bins.
Gate: scripts/gate.sh GREEN on the working tree (LAZARE_REQUIRE_MKNTFS=1): fmt;
        clippy -D warnings on all targets; size and argument limits; A10 225
        (unchanged); 570 passed, 0 failed, 3 ignored (573 registered, 49
        binaries); rustdoc -D warnings; MSRV 1.85; G9 66 options / 573 tests;
        status green; PERF GREEN (s9_4m 0.363x of the committed baseline);
        Part O pass; review repro 34 scenarios, 0 failures, 2 skipped; golden;
        benchmark smoke. SKIPPED, tools not installed: actionlint, cargo-deny,
        cargo-audit, coverage, fuzz smoke. check_dist: DIST STALE at the source
        commit, allowed outside CI; dist/ is rebuilt in the commit after it.
Decision: D-134.
Residual risk / next: no run on real Windows or macOS (CI's two jobs would be
        the first; the pseudo-terminal tests are Linux-only); a classic Windows
        10 console gets the ASCII banner with no opt-in; ambiguous-width East
        Asian terminals under a non-CJK locale are not detected; a live resize
        and the status line on a legacy console wrap were not exercised. The Linux
        and Windows binaries in dist/ are rebuilt from the D-134 commit in the
        commit after it (dist/README.md).
```

### Review fixes — D-135, Windows raw devices — D-136 (2026-12-14)

```text
Task: fix the seven bugs of the review of ui-d134-terminal-ui, and the Windows
        error "cannot stat image '\\.\PhysicalDrive2': Incorrect function".
Branch: fix-d134-review-and-windows-image, from ui-d134-terminal-ui (73b72c8),
        one commit per bug, one for D-136, one for the docs.
Change: D-135 items 1-7 (fat32, cli, html/thumb, session, fs/backup + fs/mod,
        image/mod); D-136: crates/winio (DeviceIoControl, the only unsafe),
        io.rs RawFile device path + read_aligned + ImageSource::sector_size,
        util::file_identity for devices.
Gate: see the commit messages; fmt, clippy -D warnings (Linux, and
        x86_64-pc-windows-gnu on all targets), full cargo test, rustdoc.
Decision: D-135, D-136.
Residual risk / next: no run against a real Windows disk or volume (only
        cross-compiled, plus unit tests against a simulated strict device);
        dist/ not rebuilt.
```

### Opt-in DOCX, XLSX and SQLite — D-137 (2026-12-14)

```text
Task: extend lazare to Word DOCX, Excel XLSX and SQLite files (owner's request).
Branch: feat-ooxml-sqlite, from fix-d134-review-and-windows-image (fd02d41).
Change: src/signatures/zip.rs (ZIP walk, OOXML classification, CRC decode
        check, central-directory repair), src/signatures/sqlite.rs (header,
        page count, page-accounting decode walk); FileType gains Docx, Xlsx,
        Sqlite plus FileType::defaults() and supports_fragment_join(); scan.rs
        plausibility, window and B-06 exclusions, metadata pass tries every
        selected type that shares a header; repair.rs arms; HTML groups;
        report schema type enum; fuzz target office_sqlite; README, CLI help,
        ARCHITECTURE, CHANGELOG.
New tests: 27 (lib: zip 12, sqlite 7; tests/office_sqlite.rs 8: byte-identical
        and verified carving of five real-writer fixtures, structure-only
        claims, DOCX/XLSX separation, no interior-entry carves, truncated DOCX
        repaired, truncated SQLite whole-page partial, default types unchanged,
        H-47 prefix-verdict stability). Existing tests: only exhaustive
        matches gained an arm and the H-47 corpus loops name the default types.
Evidence: 87 MB raw image with ten real files (LibreOffice, python-docx,
        openpyxl, SQLite rollback/WAL/auto-vacuum/incremental vacuum, 512 B and
        64 KiB pages): all ten byte-identical and verified in 0.23 s; an
        embedded stored PNG is nested-suppressed; a 90 % python-docx is
        repaired (16 of 17 entries). The prefix test found and fixed one H-47
        violation (a 100-byte SQLite prefix was rejected instead of asking for
        page 1). Stress: 600 mutated copies in four images, no crash; DOCX/XLSX
        verified or repaired 58/58 pass zipfile.testzip; SQLite verified 63/87
        pass PRAGMA integrity_check (the rest differ only in row values, index
        entries or key order).
Gate: fmt; clippy -D warnings (Linux and x86_64-pc-windows-gnu, all targets);
        size and argument limits; gate.sh GREEN; cargo test --all-features 605 passed,
        0 failed, 10 ignored; rustdoc -D warnings; MSRV 1.85; G9 66 options /
        615 tests; status green.
Decision: D-137.
Residual risk / next: no Office files written by Microsoft Office in the
        fixtures; no real deleted-file image; a truncated LibreOffice or
        openpyxl package (content types written last) scores 20 and cannot be
        repaired; the new types are not part of the benchmark or golden sets.
```

### Banner for info and image, E01 output — D-138 (2026-12-14)

```text
Task: owner: `lazare.exe image` shows no banner, `lazare info` neither; add E01
        as an output of `lazare image`; then push a new branch.
Branch: feat-ooxml-sqlite (continues D-137).
Change: cli.rs/image_cmd.rs: banner and --no-banner for info and image;
        --output-format auto|raw|e01, --compression, five case fields;
        src/ewf_write.rs (new): one-segment EWF-E01 writer; imaging.rs:
        image_to_file_as with raw/E01 sinks and sector padding; map fields
        output_format, image_size, md5; dependency md-5 0.10.
New tests: 12 (lib: ewf_write 4; tests/imaging_e01.rs 6;
        tests/ui_output.rs 2 terminal tests for the info and image banner).
Evidence: every written E01 is walked section by section from the libyal
        specification and read back by lazare; a scan of the E01 finds the
        raw scan's files; an independent Python walk agreed; a 513 MiB mixed
        source wrote a 205 MiB E01 in 3 s and read back byte for byte.
Gate: GATE GREEN (617 passed, 10 ignored; clippy Linux and Windows clean).
Decision: D-138.
Residual risk / next: not yet opened in EnCase, FTK Imager or libewf; one
        segment only; lazare's reader decoded segment suffixes as base 36, so
        a real set of ten or more segments (.E10) did not open (fixed in
        D-139).
```

### E01 sets of ten or more segments — D-139 (2026-12-14)

```text
Task: owner: fix the D-138 limit that an E01 set of ten or more segments
        (.E10) does not open.
Branch: feat-ooxml-sqlite (continues D-138).
Change: src/image/e01.rs: segment discovery follows the EWF naming
        (.E01-.E99, .EAA-.EZZ, .FAA-.ZZZ) instead of base 36.
New tests: 6 (lib: 2 naming tests; tests/e01_segments.rs 4).
Evidence: 12- and 103-segment sets open from the first, a middle and the last
        segment and read back byte for byte; three of the four integration
        tests fail on the previous reader.
Gate: GATE GREEN (623 passed, 10 ignored; clippy Linux and Windows clean).
Decision: D-139.
Residual risk / next: the E01 writer still writes one segment.
```

### E01 set integrity and bounded open files — D-140 (2026-12-14)

```text
Task: owner: fix the findings of the independent D-139 review following best
        practice.
Branch: fix-d140-e01-segment-review (from feat-ooxml-sqlite 7a3f1b9).
Change: src/image/e01.rs: segment handle pool (64), set checks (header vs
        name, gaps, next/done, set identifier) with named errors, one-segment
        fallback for other names; src/ewf_write.rs: refuse an output beside
        an existing .E02; fuzz_support::build_e01_segment (libewf layout).
New tests: 11 (tests/e01_segments.rs 10, ewf_write 1).
Evidence: a 1100-segment set imaged back to raw byte for byte under
        `ulimit -n 1024` (the D-139 build failed with "Too many open files").
Gate: GATE GREEN (634 passed, 10 ignored; clippy Linux and Windows clean;
        MSRV 1.85 OK).
Decision: D-140.
Residual risk / next: not opened with libewf/EnCase/FTK; dist binaries not
        rebuilt on this branch.
```

### Multi-format banner and default scan of every signature — D-141 (2026-12-14)

```text
Task: owner: the banner must say multi-format, not JPEG · PNG · PDF, and a
        scan without --types must check every supported signature.
Branch: fix-d140-e01-segment-review (from 00cda00, D-140 dist rebuild).
Change: src/signatures/mod.rs: defaults() = all six, header_named() for
        deleted-entry guessing; src/scan.rs: ScanOptions::default() uses
        all(); src/cli.rs: --types default and help text cover all six;
        src/ui/banner.rs: format row says multi-format; README, CHANGELOG,
        docs/UI.md, docs/ARCHITECTURE.md and DECISIONS (D-141).
New tests: 4 (lib: defaults=all and header_named exclusions; cli: default
        set; office_sqlite: default all vs explicit narrowing; the H-47
        oracle keeps its three classic corpus types explicitly).
Evidence: default scan of target/DeletedImage.raw gives the pinned
        6b40d716... digest, 254 files, 10,543,163 B, identical to the
        explicit six-type and pre-D-141 three-type runs; mixed_fat32 gives
        0747b3fa... and 20 files in all three cases, so the Part O
        thresholds did not move.
Gate: GATE GREEN (648 passed, 10 ignored; clippy Linux and Windows clean;
        MSRV 1.85 OK; LAZARE_FUZZ_SECONDS=1 smoke).
Decision: D-141.
Residual risk / next: dist binaries rebuilt from this HEAD in the follow-up
        dist commit; nothing frozen under Part O was edited.
```

### PPTX, MP4, ZIP and RAR carving — D-142 (2026-12-15)

```text
Task: owner: add recovery for the pptx, mp4, zip and rar signatures.
Branch: feat/pptx-mp4-zip-rar (from main 6afaaee).
Change: src/signatures/zip.rs: OOXML and archive profiles, PPTX kind, plain
        ZIP type that refuses Office packages; src/signatures/mp4.rs and
        rar.rs: new analyzers and validators; src/signatures/mod.rs: four
        FileType variants, header_offset() and matches_head(); scan, repair,
        HTML, FAT32/NTFS metadata and CLI follow; report schema, README,
        USAGE, UI, FAQ, LIMITATIONS, HOW_IT_WORKS, ARCHITECTURE, CHANGELOG
        and DECISIONS (D-142); fuzz target archives_media.
New tests: lib unit tests in zip.rs, mp4.rs and rar.rs; tests/archives_media.rs
        (9) over eight committed fixtures built by tests/fixtures/make_d142.py.
Evidence: fixtures and public RAR/MP4/ZIP samples carved byte for byte from
        random filler; mutation stress against Python zipfile and ffmpeg (see
        D-142).
Gate: see the branch CI run (fmt, clippy, tests, doc, MSRV, fuzz smoke, dist).
Decision: D-142.
Residual risk / next: MP4 frames and packed RAR data are not checked; the
        DeletedImage.raw default digest was not re-measured here; dist
        binaries rebuilt in a follow-up commit when the dist check asks.
```

### Review of d07c7f6 — D-143 (2026-12-15)

```text
Task: owner: verify the 13 findings of the d07c7f6 review and fix those that exist.
Branch: fix/review-d07c7f6 (from main d07c7f6).
Verified: LZ-01..LZ-12 confirmed on main (LZ-01/02 reproduced: `info
        --max-memory 1M` aborted on a 1.2 GB allocation under ulimit -v;
        LZ-06 symlink and LZ-10 overflow reproduced from the CLI; others by
        reading). LZ-06's RAR formula example does not trigger as written
        (the notes cell starts with "RAR"); the escape gap was closed anyway.
        LZ-13 is true but is a refactor; left for a separate change.
Change: src/image/{mod,vhd,vmdk}.rs, src/io.rs (metadata budgets), src/scan.rs
        (gap flags, metadata writes, default, hooks), src/report.rs (CSV,
        JSON publish), src/util.rs (publish_file, parse_size), Cargo.toml
        (test-hooks feature), scripts/{review_repro.py,gate.sh}, CI workflow,
        deny.toml, docs/report.schema.json, CONTRIBUTING, CHANGELOG, DECISIONS.
New tests: regress_container_limits (5), metadata d143 symlink, cli_contract
        d143 reports, lib d143 tests (read_vec_at, table cache, gap flags,
        CSV escape, parse_size, default), review_repro X06b. Each red on
        main except d143_vhd_reads_only_the_needed_entries (behaviour guard).
Decision: D-143.
Residual risk / next: LZ-13 (split src/scan.rs) as a pure refactor; the
        Windows .exe in dist/ was not rebuilt (no MinGW here).
```

### Review of ca288a5 — D-144 (2026-12-15)

```text
Task: owner: verify the remaining findings of the updated review (ca288a5) and
        fix them; owner chose to install MinGW and rebuild the .exe.
Branch: fix/review-ca288a5 (from main ca288a5).
Verified: LZ-14..LZ-17 confirmed on ca288a5 (LZ-14: two LAZARE_TEST_ strings
        in dist/lazare-windows-x86_64.exe, check_dist skipped it without
        wine; LZ-15..LZ-17 by reading). LZ-13 still true, still deferred.
Change: src/report.rs, src/html/mod.rs, src/cli.rs, src/util.rs (report sync),
        src/scan.rs (gap-flag windows, build-commit marker, FailingWriter
        gate), scripts/check_dist.sh, CI and release workflows,
        tests/test_hooks_notice.rs, dist/ (both binaries rebuilt).
New tests: write_durability reports_follow_the_sync_policy, lib
        d144_csv_formula_check_looks_past_leading_whitespace,
        d144_nearby_heads_share_a_cached_window,
        d144_build_commit_comes_from_the_marker; check_dist fails on the
        ca288a5 dist (hooks in the .exe).
Decision: D-144.
Residual risk / next: LZ-13 (split src/scan.rs) as a pure refactor.
```

### Split of src/scan.rs — D-145 (2026-12-16)

```text
Task: owner: LZ-13, split src/scan.rs into smaller modules with no behaviour change.
Branch: refactor/split-scan-lz13 (from main 31230f5).
Change: src/scan.rs (orchestration only, 9,864 -> about 840 lines) and new
        src/scan/{options,budget,model,plan,candidates,carve,repair,filter,
        output,metadata,summary}.rs, src/scan/fragments/{mod,gap,joins,head}.rs,
        src/scan/tests/{h39,h38,h42,h50,d121,d127}.rs; docs/ARCHITECTURE.md;
        comment in scripts/check_dist.sh; dist/ rebuilt.
New tests: none (pure move; the test list is the evidence).
Evidence: `cargo test --all-features -- --list` identical before and after
        (691 tests); 681 passed, 0 failed, 10 ignored on both; rustdoc index of
        lazare::scan identical; release binaries of 31230f5 and of this branch
        give identical carved files, CSV and JSON reports (timings and commit
        aside) on seven scans of the smoke FAT32 image and a mixed raw image.
Decision: D-145.
Residual risk / next: none expected; a later change may move unit tests next to
        the stage they test.
```


### RPM release asset and removal of dist/ — D-146 (2026-12-16)

```text
Task: owner request: add an RPM to the release, drop the committed dist/
        binaries, fix the scripts and docs that depend on them.
Branch: release/rpm-drop-dist-d146 (from main f3050e8).
Change: release.yml (cargo-generate-rpm build, dnf install/run/remove in
        fedora:latest and rockylinux 9, one .deb and one .rpm required,
        .rpm in SHA256SUMS); Cargo.toml [package.metadata.generate-rpm];
        ci.yml (committed-dist steps removed); scripts/gate.sh,
        scripts/check_status.py; scripts/check_dist.sh and dist/ deleted;
        .gitignore /dist/; README, docs/INSTALL.md, docs/CFREDS.md,
        CONTRIBUTING.md, CHANGELOG; build-commit marker comments.
New tests: none in cargo; the release workflow's RPM install-and-run step.
Evidence: release workflow dry run 49701193673 (workflow_dispatch,
        publish=false) on 7ce0f8c: all six builds and prepare succeeded,
        publish skipped; the musl job built lazare-0.1.0-1.x86_64.rpm (no
        requirements besides rpmlib features, zstd payload), installed it with
        dnf in fedora:latest and rockylinux/rockylinux:9, ran --version and a
        raw scan and removed it. The first dry run (49700165167) failed only
        at the removal check, which read bash's command cache; fixed in
        7ce0f8c. CI run 49701196899 on 7ce0f8c: 33/33 success. CI run
        49700162140 on 2dc8ddc failed only at X15 (B-06/plain timing ratio
        1.200 > 1.10 on 21 ms vs 28 ms medians), with no code change; it
        passed on the next run.
Decision: D-146.
Residual risk / next: the publish job only runs on a real tag; the RPM is
        unsigned.
```


### Production hygiene — D-147 (2026-12-16)

```text
Task: owner request: fix the review findings on main acbd68c to production
        standard (items 1-13 and 15-23 of the review; item 14, history
        rewrite, needs its own decision).
Branch: chore/production-hygiene-d147 (from main acbd68c).
Change: ci.yml rewritten; new fuzz.yml, dependabot.yml and composite actions
        setup-rust and test-deps; release.yml (CI-green check, Rosetta smoke,
        SBOM asset, timeouts); scripts/gate.sh --ci; review_repro.py timing
        advisory; Cargo.toml include, description, workspace lints, fuzzing
        feature; lazare-winio publishable; 27 unreferenced files removed;
        ticket-named tests and mod.rs files renamed; SECURITY.md, CHANGELOG,
        CONTRIBUTING, deny.toml, docs/README.md, docs/CFREDS.md updated.
New tests: none; seeds for five fuzz targets.
Evidence: cargo test --all-features: 681 passed, 0 failed, 10 ignored (691
        listed, as before). clippy --all-targets --all-features -D warnings
        clean with and without features; actionlint 1.7.12 clean;
        render_docs --check green; the crate package (76 files) builds on its
        own; gate.sh --ci GREEN locally. On 9b573e0: CI run 49712470272 all
        jobs success; fuzz run 49712470193 18/18 targets success (60 s each);
        release dry run 49712511780 (workflow_dispatch, publish=false): prepare
        and all six builds succeeded, publish skipped, and the x86_64 macOS
        binary ran under Rosetta 2 (--version and a raw scan).
Decision: D-147.
Residual risk / next: history rewrite (item 14) and the truncating cast
        lints are open; private vulnerability reporting must be enabled in
        the repository settings.
```


### History rewrite without dist/ — D-148 (2026-12-16)

```text
Task: owner decision: do review item 14 (drop dist/ from history) and merge
        D-147 into main.
Change: main fast-forwarded to the D-147 branch; history rewritten with
        git filter-repo --path dist/ --invert-paths on all branches.
Backup: git bundle of all branches, saved outside the repository.
Decision: D-148.
```


### Repository cleanup and docs refresh — D-150 (2026-12-16)

```text
Task: owner request: sweep the repository for leftovers, update outdated
        docs, clean up branches.
Change: 19 one-off scripts removed; fuzz.sh, gate.sh, coverage.sh,
        check-msrv.sh, review_repro.py and the bench image manifests fixed;
        README, INSTALL, CHANGELOG, DEPENDENCIES, ARCHITECTURE, HOW_IT_WORKS,
        PERFORMANCE, USAGE, REPORTS, UI, QUICKSTART, LIMITATIONS, CFREDS and
        the evidence notes updated; report schema gains warnings[].count and
        stats.cleanup_failed; --repair help lists DOCX/XLSX/PPTX/ZIP.
Tests: emitted_report_matches_the_published_schema checks stats with its
        optional key; no new tests (691 listed).
Evidence: cargo test --all-features: 681 passed, 0 failed, 10 ignored;
        clippy --workspace --all-targets --all-features -D warnings clean;
        cargo doc clean; render_docs --check GREEN (66 options, 691 tests);
        release_notes.py --check 0.1.0 and check_status.py GREEN.
Backup: a bundle of every branch, saved outside the repository before any
        deletion.
Decision: D-150.
```


### Deleted files above the size limit — D-151 (2026-12-16)

```text
Task: owner report: a deleted 501,597,639-byte MP4 in four NTFS fragments came
        out of `scan --types mp4 --max-size 600M --max-truncated-size 600M
        --max-memory 8G` as a 314 MiB `partial` file, and `--metadata`, which
        follows the NTFS run list, recovered nothing without saying why.
Change: one per-entry bound, `MetadataLimits::max_entry_bytes` (the smallest
        of --max-size, --max-memory minus the container cache and
        --max-output), replaces five limits that disagreed, among them a
        hard-coded 64 MiB per NTFS attribute and a cumulative total; an entry
        above it is clipped to a `partial` row (`truncated_by_limits`) for
        NTFS, FAT32 and exFAT, with a named METADATA_TRUNCATED_BY_LIMITS or
        METADATA_MEMORY_LIMIT warning (exit 3); a metadata row that extends a
        carved prefix and the carved row are cross-referenced
        (`extends_seq_N`, `extended_by_seq_M`); the informational
        PARTIAL_AT_EXTENT_END hint points a partial carve at `--metadata`;
        TRUNCATED_TOO_LARGE names the deleted file; the MP4 analyzer no longer
        says "no mdat box" for a buffer cut inside mdat. Library API:
        MetadataLimits loses five fields and gains max_entry_bytes.
Tests: nine integration tests in tests/metadata.rs (seven fail on the build
        before D-151, run on a copy of HEAD; two are controls that pass on
        both), four unit tests in src/scan/tests/metadata_limits.rs and two in
        src/signatures/mp4.rs.
Evidence: on the owner's NTFS image the same command plus --metadata
        recovers 501,597,639 bytes, byte-identical to `icat` of MFT record
        49; the last 3,524,039 bytes are zero because the
        file's initialised size ends before them, so the row is `partial`
        (`uninitialized_tail`). With default limits the run names the file and
        exits 3 instead of reporting an anonymous parse failure.
Decision: D-151.
```


### B-06 fragment recovery for every supported type — D-152 (2026-12-16)

```text
Task: owner request: FileType::supports_fragment_join covers JPEG, PNG and PDF
        only; make it cover the remaining types, to production standard.
Change: src/scan/fragments/kinds.rs (new) holds a JoinProfile per type: how the
        end of a split file is found, which carve is a valid head, what a
        stitch has to show, and whether a rival stitch is looked for. ZIP,
        DOCX, XLSX, PPTX: end-of-central-directory record, `verified` by entry
        CRC-32. RAR: end-of-archive block, `verified` by entry CRC-32.
        SQLite: declared length, page walk plus b-tree or freelist-trunk pages
        on both sides of the junction. MP4: moov or declared length, written
        `structural` only when NAL units of a video sample behind the
        junction check out. A rival stitch makes the first `suspect`, with
        join_alternatives (`sqlite_join_ambiguous`, `mp4_join_ambiguous`);
        join.method gains sqlite_page_walk and mp4_nal_walk in
        docs/report.schema.json. The footer scan runs for head kinds only,
        the gap rule knows SQLite and MP4 headers, and --verified-only is
        applied again after B-06. New helpers in the zip, rar, sqlite and mp4
        analyzers.
Tests: 20 integration tests in tests/fragment_kinds.rs (one ignored full
        sweep of 1,253 scans), 13 in src/scan/tests/fragment_kinds.rs, 6 in
        src/scan/fragments/ambiguity_tests.rs and 17 in the analyzers; new
        fixture tests/fixtures/d152_btree.sqlite (make_d152.py). The
        --verified-only leak and the SQLite junction rule were found by
        failing tests and a sweep, then fixed.
Evidence: cargo test --all-features: 751 passed, 0 failed, 11 ignored (was 681
        passed, 10 ignored); the ignored sweep, every cut of every fixture
        with the tail whole and with its first cluster missing, 1,253 scans:
        no wrong stitch and no stitch with a cluster missing. Exact stitches:
        ZIP 7/7, DOCX 12/12 and 75/75, XLSX 27/27, PPTX 55/55, RAR 8/8 and
        7/7, SQLite of b-tree pages 145/149, MP4 28/33 and 17/24, the two
        overflow-heavy D-137 databases 10/131 and 3/93; bzip2 ZIP and packed
        RAR 0 (not checkable, by design). On the owner's NTFS image a scan of every type
        with --fragment-recovery returns the same 48 rows as without it and
        as the build before D-152. Both builds stop at the wall-clock
        --frag-time-limit (FRAGMENT_TIME_LIMIT, about 11 s), so this shows
        that no wrong stitch was added on that image, not that B-06 finished
        or that the new types are cheap; the owner's MP4 is not stitched
        (four fragments, gaps are other files' data).
        scripts/gate.sh (toolchain 1.100.1): GATE GREEN. fmt, clippy -D
        warnings, the H-22 size and argument lints, tests, doc -D warnings,
        cargo deny, MSRV 1.88 check, release build, G9 (66 options, 762
        tests), H-31 status labels, the perf gates, coverage (at least 70 %
        of lines), the review repro (35 scenarios, 0 failures, 0 XPASS; X15
        and X24 pass), X08b/X26 and the benchmark smoke all pass. The H-22
        lint failed on the first run: try_fragment_join had 128 lines, 120
        are allowed, so its budget reservation became reserve_stitch.
        SKIPPED: actionlint (not installed), fuzz smoke (cargo-fuzz not
        installed), bench image generation, golden, R7 and R8 (the bench disk
        images need root), X08 (no RSS harness), X17 (qemu-img missing),
        O-RAW-T1 and O-E01-T1 (no image). The 19 fuzz targets compile against
        the new MetadataLimits and B-06 code (`cargo +nightly-2026-12-14 check
        --manifest-path fuzz/Cargo.toml --bins --locked`) but were not run:
        cargo-fuzz is not installed. The G8 gate prints REGRESSION for
        rand64m (1.45x the committed baseline; advisory without --strict); the
        build before D-152 measures the same 0.043 s on this machine, so it
        is not caused by D-152. The advisory numeric-cast count went from 269
        to 272 (not gated).
Decision: D-152.
```

### Review fixes for D-151 and D-152 (2026-12-17)

```text
Task: owner request after an independent review of c4f7b31: fix all seven
        findings.
Change: (1) a deleted entry clipped by the per-entry cap is kept whatever
        --max-truncated-size says (src/scan/metadata.rs); with the defaults it
        was dropped after a 64 MiB read. (2) fuzz_fragment_footers runs the
        footer search, every footer reader and the declared lengths under the
        fuzz_fragment_join target. (3) SQLite plain validation keeps one page
        map again; the junction check alone keeps two. (4) An ambiguous join
        reports the evidence of the stitch whose bytes it writes. (5)
        CHANGELOG states the join.method schema change. (6) One EOCD scan for
        the ZIP family; declared lengths read once per head. (7) A clipped
        entry stopped by --max-output is not counted as clipped; RAR footers
        are taken in image order.
Decision: D-151 and D-152 amendments.
```

### NTFS history for `--metadata` — D-153 (2026-12-17, branch `exp/ntfs-journal-vss-metadata`)

```text
Task: owner request: try three directions for fragmented deleted files on
        separate branches and analyse the results; this branch is direction
        1, deeper NTFS metadata ($LogFile, $UsnJrnl, VSS).
Change: --metadata-history logfile,usn,vss|all (needs --metadata);
        src/fs/ntfs/{logfile,usn,vss,history}.rs; METADATA_HISTORY warnings;
        options.metadata_history; ntfs_history fuzz target;
        scripts/ntfs_history_fixture.py and ntfs_history_eval.py;
        tests/metadata_history.rs with d153_ntfs_history.img.gz.
Result: on the synthetic images every deleted file whose bytes survive (on
        the volume or in the shadow copy) and that the log or a snapshot
        covers came back whole; none of them with --metadata alone; no wrong
        row. No Windows-written image was tested.
SKIPPED: fuzz run (cargo-fuzz not installed), MSRV build (1.88 toolchain
        missing), actionlint and cargo-deny (not installed), mkntfs tests.
Decision: D-153.
```

### Deleted ZIP-family files in `--metadata` — D-154 (2026-12-17, branch `exp/ntfs-journal-vss-metadata`)

```text
Task: owner chose to fix the D-153 finding first: --metadata dropped
        deleted ZIP, DOCX, XLSX and PPTX files.
Change: FileType::head_is_known(); NTFS, FAT32 and exFAT deleted-entry
        filters use it; fixture script gains z0, z1 and ztiny scenarios;
        tests in metadata.rs, exfat.rs and metadata_history.rs with
        d154_ntfs_zip_family.img.gz.
Result: z0 4 -> 16 of 16 deleted files; z1 with history 4 -> 16 of 16; every
        file with its content's type and exact SHA-256; no wrong row.
SKIPPED: as D-153 (fuzz run, MSRV build, actionlint, cargo-deny, mkntfs).
Decision: D-154.
```

### Index-guided reassembly, experimental — D-156 (2026-12-17, branch `exp/index-guided-reassembly`)

```text
Task: owner request: implement direction 2 of the fragment-recovery study
        (follow a file's own index through free space) on its own branch and
        measure it.
Change: new opt-in stage `--index-reassembly` (src/scan/reassemble.rs and
        src/scan/reassemble/) after B-06: MP4 sample tables proven by an
        H.264/H.265 NAL walk, ZIP/DOCX/XLSX/PPTX central directory with a
        deflate splice across breaks, SQLite b-tree child pointers with page
        kind and index key ranges. Anything ambiguous is written as suspect;
        the default scan is unchanged. New fuzz target index_reassembly;
        miniz_oxide becomes a direct dependency (already in the tree).
Tests: cargo test --locked (all pass, 13 new D-156 unit tests), cargo clippy
        --all-targets --all-features --locked -D warnings, cargo fmt --check.
        The fuzz target compiles but was not run (no cargo-fuzz or nightly).
Evidence: 186 synthetic FAT32/exFAT/NTFS images: 94/132 fragmented targets
        recovered byte-exact (B-06 alone 0/132; 11 of them labelled suspect,
        10 SQLite whose junctions the walk cannot prove), no wrong join
        labelled verified or structural, 6 wrong MP4 joins labelled suspect,
        controls clean. Median scan 0.17 s (B-06 0.066 s); the longest takes 2.5 s.
        Results: lazare/fragment-experiments/index-guided/ in the project
        files.
Decision: D-156.
```

### Command line grouped by stage — D-157 (2026-12-18, branch `cli/d157-structured-options`)

```text
Task: owner request: make the command line explicit, consistent, strict and
        the same across commands; the options were many, unrelated and hard
        to follow.
Change: scan options in sections (Input, Volumes, Find, Keep, Recovery,
        Output, Reports, Limits, Display); six opt-in switches become
        --recover methods; tuning options named after their method; durations
        with units; dependency checks are usage errors before the image is
        opened; input options shared by info/scan/image; old names still
        accepted with a DEPRECATED_OPTION warning (src/cli/legacy.rs).
        Report options and schema unchanged.
Tests: cargo test --locked (all pass, new d157_* tests), cargo clippy
        --all-targets --all-features --locked -D warnings, cargo fmt --check,
        scripts/gate.sh.
Decision: D-157.
```

### Options from a TOML file — D-158 (2026-12-18, branch `cli/d157-structured-options`)

```text
Task: owner request: besides options typed one by one, accept options from
        one file, `--config config.toml`.
Change: global `--config FILE` (src/cli/config.rs): keys are long option
        names, one table per command, optional section tables; entries become
        options inserted after the command word, typed options win; strict
        checks with file, key and line in every error; help section Recover
        renamed Recovery; docs/examples/lazare.toml. toml_edit 0.25 (parse,
        already in the tree) becomes a direct dependency.
Tests: cargo test --locked (all pass, 5 new d158_* tests), cargo clippy
        --all-targets --all-features --locked -D warnings, cargo fmt --check,
        scripts/gate.sh.
Decision: D-158.
```

### No internal ids in output — D-159 (2026-12-18, branch `fix/no-internal-codes-in-output`)

```text
Task: owner request: ids such as B-06, H-01, D-01 may appear only in source
        comments, never in logs or the tool's output.
Change: warnings, verbose lines, report notes and memory-reservation purposes
        name the method (fragment recovery, image reassembly, index-guided
        reassembly) instead of B-06, D-155 and D-156; ids removed from the
        user documents and the report schema descriptions; WORK_LIMIT message
        lost its run of spaces. Warning codes and schema unchanged.
Tests: cargo test --locked (all pass, new tests/no_internal_codes.rs),
        cargo clippy --all-targets --all-features --locked -D warnings,
        cargo fmt --check, scripts/gate.sh.
Decision: D-159.

### Free-space stream pass follows limits and write path — D-160 (2026-12-18, branch `fix/free-stream-output-safety`)

```text
Task: production-readiness review: the --recover free-stream pass left its
        files out of SHA256SUMS, ignored the remaining --max-output, wrote
        scratch files to the system temp directory, copied files instead of
        publishing them, and reported volume stages as SKIPPED.
Change: src/cli.rs: remaining output budget passed to the nested pass and
        enforced at merge; scratch directory inside -o; util::publish_file
        and a directory sync; manifest rewritten after the merge; manifest
        and volume stages off in the nested pass.
Tests: cargo test --all-features --locked (all pass, 4 new d160_* tests that
        fail on the previous code), cargo clippy --workspace --all-targets
        --all-features --locked -D warnings, cargo fmt --check.
Decision: D-160.
```

### Refuse outputs on the device being recovered — D-161 (2026-12-18, branch `fix/production-readiness`)

```text
Task: production-readiness review item: outputs could be written onto the
        device being recovered.
Change: src/device_guard.rs (new), cli::run calls it before ui::init;
        --allow-same-device on scan and image; lazare-winio gains
        device_number and volume_extents; USAGE and LIMITATIONS updated.
Tests: device_guard unit tests (4 new), loop-device check by hand,
        cargo check --target x86_64-pc-windows-msvc.
Decision: D-161.
```

### Name the joined-file source and clean the technical report — D-162 (2026-12-18, branch `fix/production-readiness`)

```text
Task: production-readiness review item: internal names left in the report
        value `source: bgc` and in docs/REPORT.md.
Change: scan::file_source constants; joined replaces bgc; schema enum;
        REPORT.md rewritten without record numbers; REPORTS.md, USAGE.md and
        scripts/review_repro.py updated.
Tests: affected integration tests and no_internal_codes pass.
Decision: D-162.
```

### Contain panics in HTML preview decoding — D-163 (2026-12-18, branch `fix/production-readiness`)

```text
Task: production-readiness review item: a panic in a preview decoder
        aborted the HTML report.
Change: src/html.rs contained() around thumbnail and EXIF steps; test hook.
Tests: panic_containment (1 new).
Decision: D-163.
```

### Show stage summaries as notes, not warnings — D-164 (2026-12-18, branch `fix/production-readiness`)

```text
Task: production-readiness review item: stage summaries were shown as
        warnings.
Change: Warning.severity, scan::INFO_CODES, note[CODE] on the terminal,
        note style in HTML, schema and REPORTS/USAGE text.
Tests: metadata (1 new).
Decision: D-164.
```

### Fuzz the remaining untrusted parsers — D-165 (2026-12-18, branch `fix/production-readiness`)

```text
Added fuzz targets exfat_dir, thumbnail, session_file, config_file with seeds,
in fuzz/Cargo.toml, .github/workflows/fuzz.yml and scripts/fuzz.sh.
session::load_from_reader and config::load_text split out; cli::config_fuzz
behind the fuzzing feature. Crate-wide deny of indexing_slicing, unwrap_used,
expect_used in src/lib.rs. fuzz/Cargo.lock refreshed (cargo check --locked
--bins passes). Each new target run 60 s locally.
```

### State what the E01 interop checks cover — D-166 (2026-12-18, branch `fix/production-readiness`)

```text
docs/LIMITATIONS.md Container fixtures / E01 output updated.
Checked: ewfacquire (-S 1.5GiB and -S 8MiB, 7 segments) -> lazare SHA-256
38aea2b8... == source; lazare image -> ewfverify SUCCESS, MD5 match.
VHD/VMDK still generated fixtures only (qemu-img not installed).
```

### Count free-stream bytes once — D-167 (2026-12-18, branch `fix/production-readiness`)

```text
src/cli.rs add_free_stream_stats no longer adds stream bytes_scanned.
Test tests/free_stream.rs d167_free_stream_does_not_count_image_bytes_twice
(same bytes_scanned with and without --recover free-stream, <= image_size).
```

### A whole-image scan of an image with no filesystem is complete — D-168 (2026-12-18, branch `fix/production-readiness`)

```text
src/fs.rs: NoFilesystem error, FOREIGN_SIGNATURES + foreign_filesystem();
src/cli.rs detect_all_selection maps NoFilesystem to NO_FILESYSTEM_FOUND;
INFO_CODES gains it. Tests: fs d168 unit test; cli_contract
auto_mode_without_a_filesystem_scans_raw_and_exits_zero and
auto_mode_on_an_unsupported_filesystem_exits_three; evidence_formats stdin and
ui_output quiet test updated. Docs: USAGE exit codes, REPORTS, LIMITATIONS,
report.schema.json.
```

### One display contract for every command, and 0 limits warned — D-169 (2026-12-18, branch `fix/production-readiness`)

```text
src/cli/args.rs RunDisplay, InfoArgs.allow_same_device + display;
src/cli/image_cmd.rs display + written_files/source; src/cli.rs ui_config for
info/image, refuse_log_file_over_inputs, device guard for info/image log,
zero_meaning_default warning. Example config gains [info.display] and
[image.display]. Tests: ui_output d169_info_and_image_write_a_log_file,
d169_log_file_over_the_source_or_output_is_refused,
d169_zero_meaning_default_is_deprecated.
```

### Name a directory given as the image — D-170 (2026-12-18, branch `fix/production-readiness`)

```text
src/image.rs open_guarded checks is_dir before opening. Test
tests/ui_output.rs d170_a_directory_input_is_named_in_the_error (info, scan).
```

### Fail the gate on unmaintained dependencies — D-171 (2026-12-18, branch `fix/production-readiness`)

```text
deny.toml unmaintained = "all"; docs/DEPENDENCIES.md policy text and a
jpeg-decoder note. RustSec db scan of Cargo.lock: 0 unmaintained hits.
```

### Review of 2026-12-19: fixes — D-172 to D-228 (2026-12-19, branch `fix/review-2026-12-19`)

```text
Source: the review.md verification (85 items: 70 confirmed, 15 partly right).
High: D-172 (fs.rs volume clamp, util.rs subtract/complement), D-173
(pdf_validate object body). Medium: D-174 fat32 table check, D-175 free-run
cap (fs.rs push_free_capped, exfat extents), D-176 PNG join evidence, D-177
sqlite linear layout, D-178 --verified-only, D-179 JPEG frame read, D-180
VMDK grain table errors, D-181 bare names, D-182 E01 Adler-32, D-183 JPEG
flat edge, D-184 Adam7. Bugs: D-185..D-194. Security: D-195
create_dir_beneath, D-196 0600/0700, D-197 repeated partition start and FAT
cap, D-198 SAME_DEVICE_UNCHECKED, D-199 CONFIG_SAFETY_OVERRIDE, D-200 VMDK
4096 extents. Robustness: D-201 TmpGuard, D-202 third Ctrl-C, D-203 UI
shutdown, D-204 stop/deadline in footer scan, PNG probes, --hash-image.
Low: D-205..D-225. Docs: D-226, D-227 and the doc-drift commit. Test: D-228
refreshed the ignored PDF digest (only mutations 7827 and 9397 differ, as
D-127 intends).
Tests: d172_* (fs_detect, util), d173_* (pdf_validate,
pdf_structure_validation), d174_*, d175_free_run_list_is_capped, d176_*,
d177_*, d178_*, d179_frame_past_64_kib_is_found, d180_*, d181_*, d182_*
(regress_e01_safety), d183_*, d184_*, d185_small_budget_does_not_deadlock,
d186_*, d188_exit_three_set, d189_*, d190_*, d191_*, d193_*, d195_*,
d197_repeated_partition_start_is_probed_once, d198_*, d199_*, d200_*,
d201_*, write_durability report_directories_are_created_owner_only (D-205),
d206_*, d209_*, d210_*, d211_*, d212_*, d213_*, d214_*, d219_*, d220_*,
d221_*, d222_*, d223_*, d224_*, d225_*.
No dedicated test: the FAT cap (D-197), D-202, D-203, D-207, D-208, D-215,
D-216, D-218.
Not changed: feature gaps (items 60-69: ext4/APFS, custom signatures, more
formats, resumable imaging, E01 hash verification, original paths,
verify/completions/man, more benchmark sets), the NTFS history 2-3x peak
(documented), items 14, 45, 46 and 54, Low 13's decoder estimate read, Low
24 on file systems without hard links, VSS below() folding.
```

### Review of 2026-12-19 (second): fixes — D-229 to D-268 (2026-12-19, branch `fix/review-2026-12-19b`)

```text
Source: the second review.md of 64807f4 (new findings, the independent
re-verification, the second independent pass, remaining issues and the
fix-first list). Every item in scope was confirmed or partly confirmed.
PDF: D-229 lexer for keywords and keys, D-230 PNG predictors, D-231
one-element filter arrays. RAR4: D-232 comment and auxiliary header CRCs.
Config: D-233 safety switch set to false. Docs and tooling: D-234 doc drift,
D-235 test-hooks gating, D-236 perf gates fail closed. D-237 free-stream
scratch 0700, D-238 fuzz targets with limits. E01: D-239 mixed checksums,
D-240 volume/disk/error2 Adler-32, D-241 one decode per chunk. Images: D-242
detection follows --on-read-error, D-243 no distinct-table cap, D-244
ZERO-only VMDK, D-245 duplicate split segment. D-246 stacked device guard.
File systems: D-247 FAT32 walk budget, D-248 $LogFile mapping, D-249 and
D-250 VSS bounds and overlay bitmap, D-251 resident piece keys, D-252
attribute-list charge. CLI: D-253 --log-file held until the image's files
are known, D-254 post-pass time budget, D-255 impossible post-pass refused.
Reassembly: D-256 SQLite schema record, D-257 schema metadata_history, D-258
PNG join inside the searched region, D-259 SQLite cache bytes, D-260 ZIP
directories charged, D-261 image time-out nondeterministic, D-262 JPEG
repair memory, D-263 skipped recovery exits 3, D-264 TooLarge documented as
fatal, D-265 SIGINT notice thread, D-266 TmpGuard from creation, D-267
failed joins reported. D-268 refreshed the ignored PDF digest (only mutations
6262 and 9042 differ: their trailer /Root is inside a string).
Tests: d229_* (pdf_structure_validation), d230_d231_*, d232_*
(archives_media), d233_* (config), d239_*, d240_* (regress_e01_safety),
d244_*, d245_*, d253_* (evidence_formats), d246_* (device_guard), d255_*
(free_stream), d256_*, d259_* (sqlite), d260_* (reassemble), the
metadata_history schema check (D-257) and the cli_contract fragment exit
code (D-263).
No dedicated test: D-234 to D-238, D-241 to D-243, D-247 to D-252, D-254,
D-258, D-261, D-262, D-264 to D-267.
Not changed: memory held outside --max-memory (decoder snapshots, FAT
tables, discovery scratch, repair replacements, VMDK caches, imaging
buffers), stop handling in session save and load and in
MemoryBudget::reserve, bounded UI sends, the work meter, the decoder_bytes
clamp and head re-read, the ZIP splice window, PNG IDAT laxity, the VMDK
open race, other device spellings in the guard, install.sh, scaling and
architecture items, METADATA_UNSUPPORTED (decided earlier) and
METADATA_VERIFIED_ONLY (kept informational, D-263), and the feature gaps.
```

### Review of 2026-12-20: fixes — D-269 to D-305 (2026-12-20, branch `fix/review-2026-12-20`)

```text
Source: the review.md of 9587fd6 (new findings, the third pass, the
fourth-pass addendum and the fix-first list). One third-pass item (the
gate.sh trap) was retracted by the reviewer and needs no change.
PDF: D-269 bounded and charged startxref targets (3000 EOFs over 256 KiB of
whitespace: 5.7 s to 0.03 s), D-270 xref window scans charged, D-271
predictor row bounded by --max-validator-memory. MP4: D-272 box cap and
unknown boxes, D-273 tracks past the limit. PNG: D-274 palette, D-275 chunk
length, D-276 CRC checks bounded, D-277 one IDAT run and one IHDR. JPEG:
D-278 one frame unless hierarchical. D-279 session candidates filtered
while loading. D-280 E01 reported-chunk set bounded. Reassembly: D-281 ZIP
entries shared and deadline, D-282 fallible MP4 and splice reads, D-285
SQLite record sums checked. File systems: D-283 NTFS runlist coverage
before allocation, D-284 contiguous runs, D-286 $LogFile by record, D-287
GPT CRCs and backup, D-288 VMDK NOACCESS refused, D-289 128 probed
partitions. Stops: D-290 metadata pass deadline and Ctrl-C, D-291 footer
scan windows. CLI and output: D-292 non-UTF-8 argv, D-293 next segment
name refused, D-294 info escapes, D-295 info parse failures, D-296 paths
through missing directories, D-297 NDJSON on abort, D-298 --no-fs usage
error, D-299 held log released once. D-300 tooling fails closed, D-301
schema counter count. D-302 work meter for JPEG, PNG, SQLite and the index
judge. D-303 image head read within its extent. D-304 tests for D-254,
D-258 and D-261. D-305 E01 all-or-nothing checksums kept as an accepted
risk.
Tests: d269_* (pdf), d270_*, d271_* (pdf_validate), d272_*, d273_* (mp4),
d274_* to d277_* (png, prob_images png), d278_* (jpeg), d279_* (session),
d280_* (e01), d283_* (ntfs), d285_* (reassemble sqlite), d287_*, d289_*
(fs), d288_* (vmdk), d290_* (fat32), d291_* (fragments), d292_*, d293_*,
d254_* (cli), d293_*, d296_*, d298_* (cli_contract), d294_*, d295_*
(volume_parse_errors), d297_* (regress_e01_safety), d299_* (render),
d302_* (signatures, reassemble), d179_* (D-303), d258_* (fragment_recovery),
d261_* (prob_images).
No dedicated test: D-281, D-282, D-284, D-286, D-300 (checked by hand: a
missing binary or thresholds file exits 2), D-301, D-305.
Not changed: memory held outside --max-memory (decoder snapshots, FAT
tables, discovery scratch, repair replacements, VMDK caches, imaging
buffers, the ZIP splice buffer), stop handling in session save and load and
in MemoryBudget::reserve, bounded UI sends, the fragment head re-read,
allocation failures that are a silent miss in head.rs, joins.rs and gap.rs,
the VMDK open race and extent cap, other device spellings in the guard,
install.sh, scaling and architecture items, and the feature gaps.
```

### Memory held outside --max-memory: D-306 to D-313 (2026-12-20, branch `fix/memory-pool`)

```text
Source: the R2 and R5 items of the 2026-12-20 review and the memory items of
its fourth-pass addendum that #15 left open.
D-306 probabilistic image reassembly charges its decoder rollback state and
caps its snapshots. D-307 the source's index, caches and read buffers, the
volume maps and the scan plan are charged before the working pool, which
must keep at least 4 MiB. D-308 filesystem detection reads (including FAT
tables and NTFS runs) are bounded by a quarter of --max-memory and the
retained volume maps by another quarter. D-309 the candidate list (a quarter
of the pool), the discovery hit lists and chunk reads (the batch is sized to
the pool) and the carve results (half of the pool) are charged; long-lived
charges lower the largest single request. D-310 crop repairs are rebuilt at
write time instead of held. D-311 NTFS $UsnJrnl and history readers stay
inside their memory. D-312 index-guided reassembly reserves its sweep
window, MP4 index, SQLite page cache and ZIP splice buffer before a walk.
D-313 image checks its index, cache and one --chunk-size buffer against
--max-memory.
Tests: d306_* (prob_images), d307_* (memory_budget, e01_exact_reads,
regress_vmdk_safety), d308_* (fs_detect), d309_* (memory_budget, scan
budget tests), d313_* (memory_budget); boundary budgets updated in
repair_budget, memory_budget and metadata.
Still outside --max-memory, as docs/LIMITATIONS.md says: decode checks
(--max-validator-memory), the report, thread stacks and allocator overhead.
```

```text
D-314 the PNG oracle heads of fragment recovery are charged (one buffer for
the classification, one per kept head in the join search), capped at a
quarter of the largest request; a pool that cannot hold one is a
recorded skip.
D-315 a --resume session file is at most a quarter of the pool and its kept
candidates at most another quarter; discovery lists are bounded while
parsed. Tests: d309_discovery_batch_fits_the_pool, d314_* and d315_*
(session).
```

### Stops, VMDK open race, device spellings, install.sh — D-340 to D-346 (2026-12-20, branch `fix/stop-vmdk-install`)

```text
Source: the items left over from the review of 2026-12-20 (R3, R4, R7, R8,
R9). D-340 every budget wait honours Stop. D-341 session save and load stop.
D-342 display events dropped and counted instead of blocking. D-343 VMDK
extent checked after it is opened. D-344 Windows device spellings in the
same-device guard. D-345 install.sh verifies the attestation when gh is
signed in, LAZARE_SHA256 pin. D-346 fragment head allocation failure is
fatal. The metadata pass already stopped (D-290).
Tests: d340_* (scan budget), d341_* (session), d342_* (ui), d343_* (vmdk),
d344_* (device_guard), scripts/test_install.sh (D-345).
No dedicated test: D-346 (an allocation failure cannot be forced in a test).
Not changed: the Option allocation paths in joins.rs and gap.rs (left to the
--max-memory work, D-306 to D-339), the VMDK extent cap.
```

### ext2, ext3 and ext4 — D-370 to D-383 (2026-12-20, branch `feat/ext4`)

```text
Request: the feature list of 2026-12-20 (ext4/APFS); APFS dropped by James,
XFS to follow in its own branch.
Reader: D-370 kinds and free space from block bitmaps, D-371 geometry checks
and the group cap, D-372 detection at byte 1024 and CRC32C/CRC16 checks,
D-373 bitmaps streamed per group with BLOCK_UNINIT computed, D-374 jbd2
replay in memory, D-375 encrypted and inline data, D-376 backup superblock
and stale backup descriptors, D-377 extent trees and indirect maps, D-378
journal transaction scan, D-379 names from directory slack.
Recovery: D-380 deleted inodes from journal copies, D-381 deleted inodes
that kept their map.
Tests: tests/ext4.rs on nine fixtures made by scripts/make_ext4_fixtures.sh
(mke2fs 1.47, Linux 6.18 kernel deletions, dumpe2fs free-space oracle):
d373_* free space equals dumpe2fs, d374_* dirty volume, d376_* backup
superblock, d380_* and d381_* deleted files byte-exact with names, d382_*
truncated, mutated and hostile superblocks, d383_* the CLI. Unit tests in
src/fs/ext4/*. Fuzz targets ext4_volume and ext4_metadata (D-382), 90 s each
locally without a finding.
Not done: APFS (dropped), XFS (next branch), external journal devices,
encrypted files.
```

### XFS — D-384 to D-396 (2026-12-21, branch `feat/xfs`)

```text
Request: James, 2026-12-20, XFS in its own branch after ext4.
Reader: D-384 detection at byte 0 before ext, D-385 superblock checks (V4
and V5, CRC32C), D-386 one bounded B+tree walker, D-387 free space from the
free-space trees and free lists (a failing group is dropped), D-388 log
checked, never replayed.
Recovery: D-389 freed inodes with extent records, D-390 freed inodes with a
block map tree, D-391 names from directory free regions, D-392 freed slots
from the inode trees, D-393 size from the last block then trimmed by the
validator, D-394 known head and free-map check.
Tests: tests/xfs.rs on five fixtures made by scripts/make_xfs_fixtures.sh
(mkfs.xfs 6.6, Linux 6.18 kernel deletions, xfs_db freesp oracle):
d387_* free space equals xfs_db and a damaged group is dropped, d385_* V4
and hostile superblocks, d388_* dirty log, d389_* and d390_* deleted files
byte-exact with names, d395_* truncated and mutated volumes, d396_* the
CLI. Unit tests in src/fs/xfs/*. Fuzz targets xfs_volume and xfs_metadata
(D-395), 90 s each locally without a finding.
Not done: log replay, realtime devices, names in short-form directories.
```

### Review of 2026-12-21: fixes — D-470 to D-485, D-490 to D-509, D-520 to D-539, D-560 to D-577 (2026-12-21, branch `fix/review-2026-12-21`)

```text
Source: the review.md of 8686bd8 (re-review pass, previous-pass findings,
this-pass findings, fix-first list). Its "Fixed in this pass" section
described the reviewer's own uncommitted changes; each was checked on main
and, where main lacked it, fixed here. Two ext4 claims were wrong (rec_len,
backup descriptor location) and need no change.
ext4: D-470 descriptor table bounded by the image and groups past its end
reported, D-471 descriptor pointers and bitmaps checked as the kernel does
and a bad descriptor checksum drives no inode read, D-472 inode scan by
group, D-473 candidate loop charged and bounded, D-474 names on ext2 without
file types, D-475 bitmap cache charged, D-476 partial journal replay
reported, D-477 old tree nodes read from disk, D-478 64 KiB, ext2-nofiletype
and external-journal fixtures.
XFS: D-479 name walk at the cap, D-480 inode scan ends at its budget and
counts the rest, D-481 groups past the image counted once and free clusters
from clamped runs, D-482 metadir and zoned refused, D-483 names keyed by the
whole inode number, D-484 kernel log-head search, D-485 realtime volumes
unsupported.
NTFS/FAT/exFAT: D-490 bad runlist contained per record, D-491 $LogFile
budget, D-492 allocation-map sanity, D-493 FAT32 root cluster range, D-494
non-resident header length, D-495 FAT long names across clusters, D-496
deadline polls inside the walks.
Scan and signatures: D-497 default work limit 8 x --max-size (at least 256
MiB), D-498 custom anchors, --align, stops and linear footer search, D-499
custom, B-06 and reassembly records charged, D-500 description shown, D-501
lowered reason, D-502 gap-flag charge held with the cache, D-503 head grows
by its tail, D-504 PNG tail buffer charged with the deadline, D-505 PNG CRC
head probes bounded, D-506 no hold-and-wait in index reassembly, D-507
refused fragment allocations fatal, D-508 registry slot checked at build
time, D-509 signature fuzz target reaches the custom pass.
Images, imaging and CLI: D-520 to D-522 verify streamed and bounded, sha256sum
escapes, raw-byte names, opened beneath DIR, D-523 log owner-only on every
path and links refused, D-524 man pages 0644, D-525 session and config only
from regular files, D-526 to D-529 resume state bounded, saturating time,
source kept out of auxiliary paths and next segments, dev/inode, one-pass
comparison, D-530 to D-532 E01 resume after a group close, bounded
compression batches, error2 within 32 bits, D-533 exclusive-rename publish,
D-534 VMDK descriptor whole or refused, D-535 split segment choice, D-536
finding line width, D-537 HTML examiner and EXIF bound, D-538 region log
bound, D-539 imaging output documented.
Tooling and docs: D-560 gate skips named and allow-listed in CI, D-561
golden, D-562 Part O, D-563 X26, D-564 status words, D-565 shell
diagnostics, D-566 Windows exit codes, D-567 perf thresholds, D-568 xfail
list and X08, D-569 A/B harnesses, D-570 ntfs_history_eval and SBOM, D-571
render_docs, D-572 fuzz.sh targets, D-573 docs claims, D-574 user and
developer documents, D-575 nightly ignored tests, D-576 test fixtures and
assertions, D-577 regressions for D-284, D-300 and D-301.
Tests: d470_* to d485_* (ext4, xfs, unit tests in src/fs), d490_* to d509_*
(ntfs, fat32, exfat, metadata, custom_signatures, fragments, reassemble,
fuzz entry), d520_* to d539_* (verify_and_docs, ui_output, session,
imaging_resume, imaging_e01, regress_vmdk_safety, html_report, cli_contract),
d574_*, d576_*, d577_* and scripts/test_tooling.py.
No dedicated test: D-475, D-502, D-504, D-531; D-281, D-282 and D-286 stay
an accepted risk (cost-only changes, or an allocation failure a test cannot
force).
Not changed: lazy split segments, parallel carved writes, an indexed
volume_at, a streamed JSON report, the rest of the architecture items,
METADATA_UNSUPPORTED and METADATA_VERIFIED_ONLY at exit 0, the blocking UI
send for output data, a rootless bench-image builder, csum-v2 journal,
meta_bg and bigalloc fixtures, XFS log record CRCs, and the feature gaps.
```

### Review of 2026-12-22: fixes — D-578 to D-586, D-600 to D-608, D-620 to D-632, D-640 to D-657, D-670 to D-683 (2026-12-22, branch `fix/review-2026-12-22`)

```text
Source: the review.md of 0d0485e (remaining issues of the previous review,
two new findings, the second independent pass, the fix-first list). Each
finding was checked on 0d0485e; the table is kept outside the repository.
ext4/XFS: D-578 revoke records within a replay memory budget, D-579
directory walk and liveness checks stop at the work budget, D-580 inode
table read block by block, D-581 XFS inobt walk ends at cap and budget and
the unscanned count comes from free-inode counts, D-582 metadata ranges
crossing a group, D-583 meta_bg-with-backup, 1 KiB bigalloc, csum-v2
journal and external-journal fixtures, D-584 stronger ext4/XFS assertions,
D-585 bitmap-cache charge test (D-475), D-586 xfs_nrext64 fixture with
attribute forks. rec_len 0/0xFFFF is unchanged (matches the kernel).
NTFS/FAT/exFAT: D-600 an unusable allocation map keeps the volume with
allocation unknown (VOLUME_ALLOCATION_UNKNOWN, exit 3), D-601 stop polls
inside long metadata reads, D-602 $LogFile seen-set at a new LSN only,
D-603 orphaned FAT long-name sets, D-604 FAT32 root past the readable
image, D-605 NTFS piece budget and hashed duplicate keys, D-606 no VSS
$Bitmap read, D-607 byte-wise reused-cluster counts, D-608 ntfs_mft fuzz
geometry.
Scan core: D-620 footer search per window, D-621 PNG CRC probes counted,
D-622 join enumeration at the fragment deadline, D-623 PNG cut inside CRC
bytes, D-624 oracle stitches deduplicated by bytes, D-625/D-626 record
charge after unreadable regions and for custom names and list capacity,
D-627 to D-629 index walk, MP4 tail plan and SQLite placer stop at the
deadline, D-630 streaming write-failure diagnostics, D-631 live-island test
can fail, D-632 regressions for D-502 and D-504.
Imaging, E01 and CLI: D-640 E01 inflate input capped per chunk, D-641
checked resume arithmetic, D-642 EOPNOTSUPP fallback, D-643 resume state
within --max-memory, D-644 held log never a segment, D-645 verify string
cap while reading, D-646 HTML reads within --max-memory, D-647 bounded
session test, D-648 FIFO image or log refused without blocking, D-649 log
write failure reported and exit 1, D-650 report path cannot replace a
carved file, D-651 --no-fs conflicts with --offset/--partition, D-652
--threads at most 1024, D-653 --mode auto help, D-654 signatures through
open_regular_file, D-655 bidi controls shown escaped, D-656 test for D-531,
D-657 verify_lists and resume_state fuzz targets.
Tooling and docs: D-670 release gate builds the bench images and requires
them, D-671 to D-673 Part O self-check and threshold validation, D-674 X15
median, D-675 child waits with a deadline, D-676 X08 reaches the grain
tables, D-677 corpus tools recorded, D-678 document list from git, D-679
computed defaults in the option table, D-680 mkntfs tests in push jobs,
D-681 schema-description test with case options, D-682 docs match the code,
D-683 scale and architecture limits recorded.
Tests: d578_* to d586_* (ext4, xfs, unit), d600_* to d608_* (metadata,
metadata_history, fat32, exfat, ntfs, fuzz entry), d620_* to d632_*
(library, fragment_recovery, write_durability), d640_* to d657_* (e01,
imaging_resume, cli_contract, session, ui_output, verify_and_docs,
html_report, custom_signatures, fuzz entries), d576_*, d678_* and
scripts/test_tooling.py test_d670_* to test_d682_*.
No dedicated test: D-628's checked length addition (needs a 2^64-byte
mdat), D-654's swap race (cannot be staged), D-683 (documentation only).
Not changed: lazy split segments, parallel carved writes, an indexed
volume_at, a streamed JSON report, the rest of the architecture items,
METADATA_UNSUPPORTED and METADATA_VERIFIED_ONLY at exit 0, XFS v4 deleted
files and sparse-inode fixtures (this kernel refuses V4; sparse chunks
could not be forced), XFS log record CRCs, and the feature gaps.
```

### Review of 2026-12-23: fixes — D-684 to D-688, D-700 to D-704, D-720 to D-725, D-740 to D-747, D-760 to D-768, D-780 to D-790 (2026-12-23, branch `fix/review-2026-12-23`)

```text
Source: the review.md of 5923014 (first pass of fifteen findings, second
pass N1-N2, third pass N3-N30, the remaining documented items). Each finding
was checked on 5923014; the table is kept outside the repository.
ext4/XFS: D-684 overlapping or backward extent runs dropped (map incomplete)
and the overwrite check polls the stop, D-685 no zero-filled tail on an
incomplete block map, D-686 a journal replay ended by its own map or an
unreadable log block is partial, D-687 XFS groups with an unreadable inode
tree or AGI count their free inodes as unscanned, D-688 staged tests for a
freed V4 inode and a sparse inode chunk.
FAT/exFAT/NTFS/regions: D-700 every FAT copy compared, copies that disagree
leave allocation unknown, FAT12/16 falls back to copy 2, D-701 too-short
exFAT bitmap keeps the volume, D-702 exFAT bitmap and directories within
--max-memory as a whole, D-703 resident bytes and mapped shadow-copy pieces
charged to the piece budget, D-704 overlapping rows resolved allocated >
free > gap/unsupported.
Reassembly/fragments: D-720 SQLite pages with overlapping cells refused and
index records capped, D-721 sweeps tell cap, deadline, stop and unreadable
apart and planning honours the stop, D-722 a cut ZIP index marks the stage
timed out, D-723 a deadline while listing joins is FRAGMENT_TIME_LIMIT,
D-724 image reassembly shares the fragment deadline, D-725 PNG probe
allowance documented.
Scan core: D-740 kept records leave the write buffer free and a failed
write-buffer reservation is OUTPUT_WRITE_FAILED with the report written,
D-741 crop repairs rebuilt with their recorded limits, D-742 metadata
analysis and decode check metered, D-743 repaired row over an unreadable
region is suspect, D-744 saturating summary sums, D-745 metadata time stop
is nondeterministic, D-746 CANDIDATE_LIMIT counts files, D-747 HTML preview
total within --max-memory.
Validators: D-760 free PDF xref entries are tombstones, D-761 hybrid PDF
uses its classic trailer, D-762 an indirect reference is not a direct
integer, D-763 a cut PDF keeps its stream-bounded end, D-764 overflowing RAR
5 vint refused, D-765 damaged RAR 2.x walk is not an implied end, D-766
in-page SQLite junction needs the next page, D-767 bounded PNG bad-CRC
notes, D-768 PDF score doc.
Imaging, E01, CLI and tooling: D-780 --json escapes control and reordering
characters the JSON way, D-781 resume checks the unreadable ranges it
records, D-782 benchmark prerequisites listed, D-783 helper scripts use
argparse, D-784 document check tells a checkout from a git failure, D-785
X18 second run auto-detects, D-786 E01 volume section read from its payload,
D-787 --map parent checked before the copy, D-788 E01 hash conflict flag,
D-789 three documented defaults, D-790 the 10,000-mutation PNG/PDF/JPEG
differential re-pinned after D-275 (three PNG cases, nightly run).
Tests: d684_* to d688_*, d700_* to d704_*, d720_* to d724_*, d740_* to
d747_*, d760_* to d767_*, d780_* to d789_*, d678_* extended and
scripts/test_tooling.py test_d783_*, test_d785_*.
Not changed: XFS log record CRCs (D-484), GroupDesc::usable ignoring stale
(D-582), per-entry cluster counts inside one entry (D-607), the scale
limits, ScanOptions::default and the metadata notes at exit 0 (D-683), the
VMDK extent cap, rebuilding a cut ZIP index per head, real-kernel XFS V4
fixtures (no mkfs.xfs here), and the feature gaps.
```

### Banner, README images and documentation for 0.1.0 — D-791 (2026-12-23, branch `docs/refresh-banner-assets`)

```text
Task: owner: review and update the terminal banner, the README images and the
docs against main d868ea6.
Done: src/ui/banner.rs: the window banner's filesystem row reads
FAT/exFAT · NTFS · ext · XFS. src/cli/args.rs: top-level help says disk
images (raw, E01, VHD, VMDK) and devices and names --signatures; --types help
says [default: every type]. scripts/readme_assets.py: ext2/3/4 and XFS chips,
recording at 100 columns; lazare-banner.svg, lazare-scan.svg and
social-preview.png regenerated from the release binary. README: verify,
custom signatures, imaging resume and the E01 hash check in Highlights,
Quick start and Common tasks. QUICKSTART: lazare verify as step 5. USAGE:
ext backup superblock, --no-fs rules per method, --partition on a
superfloppy, sqlite3 alias, image options (--output-format, --chunk-size,
--json), config tables of every command, stdout users, exit 1 cases.
INSTALL: shell completions and man pages. FAQ, LIMITATIONS, HOW_IT_WORKS,
ARCHITECTURE, SECURITY, docs/README, UI and Cargo.toml descriptions brought
up to date.
Not changed: the finding line's type column (SQLite stays wider, D-536);
an ext backup superblock still raises no FS_BOOT_BACKUP_USED warning (now
documented); historical records (REPORT, VALIDATION, BENCHMARK, CFREDS).
```

### Production fixes, phase 1 — D-792 to D-799 (2026-12-24, branch `fix/production-phase-1`)

```text
Task: owner: fix phase 1 of the plan drawn up from the lz1 benchmark (files
lost or mislabelled on real case images).
Done: D-792 the ZIP data-descriptor search charges the bytes it searched,
D-793 E01 tables that hold their own chunks (ewfacquire -f ewf, -f smart),
D-794 VHDX, QCOW, VDI, damaged VHD and containers on stdin are refused,
D-795 only a file that a larger one stores is dropped as nested; the others
are written and counted by the note NESTED_KEPT, D-796 nested_in filled,
D-797 a stop warning counts the carved files that were not written, D-798 a
PDF with a part that was not checked is not verified, D-799 the default size
floor holds for truncated files only.
Tests: work_budgets d792_*, imaging_e01 and e01_segments d793_*,
evidence_formats d794_*, nested_files, the unit test
a_stop_before_writing_says_how_many_carved_files_were_not_written,
pdf_structure_validation and fragment_recovery d798_*, cli_contract, metadata
and custom_signatures d799_*.
Not changed: every entry inside an intact archive is still walked to the
archive's end before it is rejected; partial copies of a cut archive; files
are still written only after all carving is done.
```

### Production fixes, phase 2 — D-800 to D-805 (2026-12-24/25, branch `fix/production-phase-1`)

```text
Task: owner: fix phase 2 of the same plan (output, memory and time on large
images), one commit per fix, no push.
Done: D-800 a repaired ZIP covers only the entries it holds, so the intact
entries behind a damaged one are written; D-801 the entries of a ZIP archive
are followed once, so a cut one is written once and an intact one is not
walked again from every entry; D-802 complete files are written before
truncated ones; D-803 the E01 chunk tables are kept as stored, 4 bytes per
chunk instead of 40; D-804 small files are flushed once per 1,024 instead of
once per 64; D-805 complete files are written while the carve goes on, so a
stopped or failed scan keeps and lists them.
Tests: cut_zips, zip_runs::tests::d801_*, work_budgets and metadata d802_*,
e01_hostile, e01_exact_reads and e01::tests d803_*, write_durability d804_*,
publish_tests, write_durability, regress_e01_safety, free_stream, metadata,
fragment_recovery and fragment_kinds d805_*.
```

### Production fixes, phase 3 — D-806 to D-813 (2026-12-25, branch `fix/production-phase-1`)

```text
Task: owner: fix phase 3 of the same plan (errors and reports that mislead),
one commit per fix, no push.
Done: D-806 a pass from the config file that cannot run on an image is left
out with a warning instead of ending the run; D-807 verify accepts the report
of a scan that found nothing; D-808 a warning when an ext volume is read
through its backup superblock; D-809 deleted entries whose content is gone are
counted by reason in the METADATA note and no longer set exit code 3; D-810
fragment recovery reads only the clusters a head can be joined to, so it ends
within the default limits on the three large images; D-811 it goes from head to
head in image order, each with the footers behind it, instead of one capped
footer list for the whole image; D-812 the default time limit is 5 minutes, so
the work units end the stage; D-813 a PDF that lists deleted objects at offset
0 is structural, not suspect.
Tests: free_stream d806_*, d188_exit_three_set; verify_and_docs d807_*; ext4
d808_*; metadata d809_*; fragments d810_* (flags, enumeration, whole stage),
d811_* (footer window; work limit and split end marker in fragment_recovery);
pdf_validate and pdf_structure_validation d813_*.
```

### Production fixes after the second benchmark — D-814 to D-817 (2026-12-26, branch `fix/production-phase-1`)

```text
Task: owner: fix the memory defect and the `--validate decode` defect that the
benchmark of ac417b7 found, one commit per fix, no push.
Done: D-814 the JSON report is written row by row instead of through one tree
of the whole report; D-815 the decode check finds the end of a PDF object in
one walk, so an intact PDF of many objects no longer reaches the work limit;
D-816 (found on the way) white space in front of a PDF object counts as work,
so a made-up file cannot stall the check; D-817 the records of the carved files
are held once, so a scan that fills the limit stays near `--max-memory`.
Tests: report_rows d814_*; pdf_validate and work_budgets d815_*; pdf_validate
d816_*; publish_tests d817_*.
```

### CI of the branch — D-798, H-55 (2026-12-26, branch `fix/production-phase-1`)

```text
Task: owner: merge the branch into `main` and push it, with CI green.
Done: the first push failed in two tests; no program code changed for them.
The baseline of the 10,000 mutated PDFs (an ignored test, outside the gate)
had not followed D-798: 47 of them have white space where `startxref` points,
and nothing else differs. The timing test of H-55 took the faster of two opens
and failed once on macOS: the open takes half as long since D-803, so the tests
beside it weigh twice as much. It takes the fastest of five or more now.
Tests: regress_pdf_linear pdf_corpus_and_10000_mutations_*; e01_hostile
h55_hostile_open_is_not_quadratic.
```

### Memory and speed of the static builds — D-818 to D-821 (2026-12-27, branch `fix/musl-memory-speed`)

```text
Task: owner: fix the findings of a benchmark on images of real disks (memory
and speed of the static Linux builds), one commit per fix.
Done: D-818 in the static builds a carve buffer past 16 MiB takes its room
once, so the allocator, which copies, does not hold it twice; D-819 the test
for an empty page calls no library, so the static builds are as fast as the
glibc one; D-820 mimalloc gives blocks over 16 MiB back at once, set in
.cargo/config.toml and checked in the finished binary; D-821 the release jobs
restore no Cargo cache. The changelog holds everything in the 0.1.0 section.
Measured first with a glibc build that uses mimalloc and a byte-wise memcmp,
because the musl target is not installed on the development host, then with the
static binary of a dry run of the release workflow (docs/PERFORMANCE.md,
section 14). CI, fuzz and the ignored tests were green on the four code commits.
Tests: carve::room_tests d818_*; util d819_*; test_tooling d818_*, d820_*,
d821_*; scripts/long_file_memory.py in CI and in the release workflow.
```

### mimalloc 3.7.3 in the static builds — D-823 (2026-12-27, branch `dependabot/cargo/mimalloc-3.7.3`)

```text
Task: owner: measure the memory of the static builds again, then merge the
dependency updates.
Done: libc, rustix, toml_edit and taiki-e/install-action moved without a change
in memory. mimalloc 3.7.3 needs no more memory than 0.1.52 either, but reserved
5.2 instead of 3.2 GiB of address space on the image of D-818. D-823 turns off
the cause in .cargo/config.toml, beside the setting of D-820; CI and the release
workflow check both in the finished binary.
Measured with static binaries of dry runs of the release workflow.
Tests: test_tooling d820_d823_*; scripts/long_file_memory.py in CI and in the
release workflow.
```

### Two CI checks that failed at random — D-824 (2026-12-27, branch `fix/flaky-ci-checks`)

```text
Task: owner: fix the two CI checks that fail now and then.
Done: tests/work_budgets.rs gives the slow scan one second instead of 50 ms, and
its source 25 ms for each read instead of 2 ms. scripts/perf_gate_o.py prints
the wall ratio of the self-check in CI instead of failing on it, as D-147 says.
Evidence: both failures were made to happen again on a developer machine (busy
processor core; busy disk). Old budget test 17 of 30 runs failed, new one 0 of
30. The gate with a slowed second half: exit 1 before; now exit 0 with
LAZARE_TIMING_ADVISORY=1 and exit 1 without it; exit 1 with it if the output
differs.
Tests: work_budgets time_budget_reports_only_finished_scan_bytes; test_tooling
d824_*.
```

### Extent lists of freed XFS inodes — D-835 (2026-12-29, branch `fix/xfs-full-data-fork`)

```text
Task: owner: fix the XFS files in 12 pieces that --recover orphans left out.
Done: the list of a freed inode ends at the first record that does not go on
with it, and on version 5 it is complete then. The defect was wider than the 12
pieces: any inode that had belonged to another file could show it, and
--recover metadata put a wrong note on such files.
Measured on ten XFS volumes and eight of other file systems, old and new binary
side by side, row by row (docs/DECISIONS.md, D-835).
Tests: xfs d835_*.
```

### Findings of 2026-12-31, HTML report and `--version` — D-836..D-844 (2027-01-01, branch `fix/findings-2026-12-31`)

```text
Task: owner: check and fix the findings of the essay experiments (build
1bc5949) on a new branch, and give the HTML report a professional look with
logo and banner.
Done: PDF joins read their tail, inflate a Flate stream across the junction,
end at the last revision, report a second solution as suspect, never replace a
whole PDF, and probe a PDF that failed its full check under --validate decode
(D-839..D-842). FAT32 entries with a cleared upper cluster half are searched
for, and a name of another type makes a row suspect (D-838). Resident NTFS
files in old records are read (D-836). The cut-ZIP note no longer says
complete (D-837). The HTML page opens with a banner, counts, a label bar,
evidence, files by type, volumes and warnings (D-843). --version names the
commit (D-844). Documentation: the gap limit of fragment joins, the PDF join
proof, FTK Imager and Windows-written volumes tested, a raw-device run in a
virtual machine, 33 fuzz targets.
Evidence: each finding's scenario was rebuilt as a test that fails on the old
code (pdf_joins: no join, wrong revision, whole file replaced; metadata:
resident file and FAT32 high word) and passes now.
Tests: pdf_validate d839_*; pdf_joins d839_*, d840_*, d841_*; ambiguity_tests
d840_*; metadata d836_*, d838_*; zip d837_*; html_report d843_*; cli_contract
d844_*.
```
