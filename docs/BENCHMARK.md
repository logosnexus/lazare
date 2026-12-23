# Benchmark

This page summarises how Lazare compares with established open-source carvers
on a controlled corpus, how it behaved on a public forensic dataset, and how
to reproduce every number. The frozen protocol is in
[Benchmark protocol](BENCHMARK_PROTOCOL.md) and the per-image results are in
[`bench/results/final/BENCHMARK.md`](../bench/results/final/BENCHMARK.md).

> [!NOTE]
> The corpus is small and synthetic: files are contiguous and free space is
> clean. The figures show the effect of filesystem awareness and validation
> under these conditions; they are not a guarantee for real-world disks.

- [Setup](#setup)
- [Metrics](#metrics)
- [Results](#results)
- [Timing](#timing)
- [What the results mean](#what-the-results-mean)
- [Fragment recovery](#fragment-recovery)
- [NIST CFReDS trial](#nist-cfreds-trial)
- [Reproducing the benchmark](#reproducing-the-benchmark)

## Setup

| Item | Value |
|---|---|
| Corpus | 30 synthetic files: 10 JPEG (baseline, progressive, EXIF thumbnail, grayscale, CMYK), 10 PNG (RGBA, grayscale, palette, interlaced, 1-bit), 10 PDF (multi-page, incremental update, scanned) |
| Images | Four 64 MiB images with an MBR and a partition at 1 MiB: `all-deleted_fat32` and `all-deleted_ntfs` (30 of 30 files deleted), `mixed_fat32` and `mixed_ntfs` (20 deleted, 10 kept) |
| Tools | Lazare, Foremost 1.5.7, Scalpel 1.60, PhotoRec 7.2 |
| Lazare settings | `--min-score 50`, no `--repair`; `unallocated` and `raw` runs. The other tools scan the whole image. |
| Repetitions | 3 per configuration; times are medians on a 4-CPU machine with a warm cache |
| Version | Measured with the November 2026 build 0.0.1; the results are frozen (a recorded decision in `DECISIONS.md`) |

The carving behaviour of the later 0.0.2 build was verified byte for byte against the published
ground truth on all four images (100 of 100 files matching SHA-256); later
changes are tracked in the [changelog](../CHANGELOG.md) and the
[validation evidence](VALIDATION.md).

## Metrics

- **Exact:** the recovered file's SHA-256 equals the original's.
- **Usable:** the bytes after the true footer (final JPEG EOI, PNG IEND, final
  PDF `%%EOF`) are dropped before comparing, which is fair to tools that append
  padding.
- **TP, FP, FN:** matched one to one; each original counts as at most one true
  positive. Duplicates, recovered files that were never deleted and any other
  extra output are false positives; an unmatched original is a false negative.

## Results

Pooled over the four images (100 deleted files).

**Exact match:**

| Tool | Space | TP | FP | FN | Precision | Recall | F1 |
|---|---|---:|---:|---:|---:|---:|---:|
| **Lazare** | unallocated | **100** | **0** | **0** | **100.00%** | **100.00%** | **100.00%** |
| Lazare | raw | 100 | 20 | 0 | 83.33% | 100.00% | 90.91% |
| PhotoRec | raw | 94 | 20 | 6 | 82.46% | 94.00% | 87.85% |
| Foremost | raw | 78 | 78 | 22 | 50.00% | 78.00% | 60.94% |
| Scalpel | raw | 78 | 88 | 22 | 46.99% | 78.00% | 58.65% |

**Usable match:**

| Tool | Space | Output | TP | FP | FN | Precision | Recall | F1 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| **Lazare** | unallocated | 100 | **100** | **0** | **0** | **100.00%** | **100.00%** | **100.00%** |
| Lazare | raw | 120 | 100 | 20 | 0 | 83.33% | 100.00% | 90.91% |
| PhotoRec | raw | 114 | 94 | 20 | 6 | 82.46% | 94.00% | 87.85% |
| Foremost | raw | 156 | 94 | 62 | 6 | 60.26% | 94.00% | 73.44% |
| Scalpel | raw | 166 | 92 | 74 | 8 | 55.42% | 92.00% | 69.17% |

## Timing

256 MiB of images; the median of three runs per image, summed over the four
images.

| Tool | Total time (s) | Throughput (MiB/s) |
|---|---:|---:|
| Lazare unallocated | 0.443 | 577.3 |
| Lazare raw | 0.535 | 478.8 |
| Foremost | 1.500 | 170.7 |
| PhotoRec | 1.539 | 166.4 |
| Scalpel | 1.896 | 135.0 |

These times describe this small corpus only and are not a general speed claim.
Throughput on large images is measured separately under the
[performance protocol](PERFORMANCE.md).

## What the results mean

- Lazare in `unallocated` mode recovered **100 of 100** deleted files exactly,
  with no false positives, including on the two mixed images. That is 30
  unique files in four contexts; the 95% Wilson interval is [96.3%, 100%] for
  100 of 100 and [88.6%, 100%] for 30 of 30, valid only under these corpus
  conditions.
- Lazare in `raw` mode also recalled every file but produced exactly 20 false
  positives: the 20 files that were never deleted in the mixed images. That
  difference is the measured benefit of reading the filesystem.
- Foremost and Scalpel have high usable recall but many false positives, and
  they drop sharply on exact recall. For PDFs the gap comes from padding after
  `%%EOF`; most of their remaining false positives are JPEGs embedded in the
  corpus PDFs and thumbnail sub-spans (see [technical report](REPORT.md), §6.2).
- PhotoRec produced no extraneous output on this corpus but missed 6 usable
  files, and it also recovers the 20 kept files in the mixed images.

## Fragment recovery

`--recover fragments` is opt-in and excluded from the figures above. Its
development profile (`bench/results/d1_fragment_profile.json`) measured:

| Metric | Result | 95% Wilson interval |
|---|---|---|
| Exact recall | 4 of 6 (66.7%) | [30.0%, 90.3%] |
| Wrong stitches | 0 of 4 (0%) | [0%, 49.0%] |
| Junk false positives | 0 of 24 (0%) | [0%, 13.8%] |

A larger control with supported filler gaps recovered 3 of 3 files, and
`--threads 1` produced identical output. With `--fragment-max-pieces`, chained PNG
assembly went from 0 to 10 of 16 exact files for three pieces and from 0 to 9
of 16 for four pieces on the synthetic corpus (16 of 16 when IDAT chunks are
8 KiB), with no wrong stitch. The gap matrix in
`bench/results/h17_gap_matrix.json` breaks results down by zero-filled,
random and embedded-header gaps.

## NIST CFReDS trial

Lazare was run on image **RM#2** of the NIST CFReDS *Data Leakage Case*, a
3.73 GiB dd image holding one quick-formatted 1 GiB FAT32 partition
(2026-11-17, build 0.0.1):

- The archive and image matched the SHA-1 and MD5 values published by NIST.
- The `unallocated` scan of 1 020 MiB took 1.6 s and wrote 318 files (113 JPEG,
  205 PNG), rejecting 73 candidates and 38 nested objects. A `raw` scan of the
  whole image produced the same 318 files in 3.4 s.
- All 318 files were `complete`. At least 178 of them are media that lived
  inside DOCX and PPTX documents (`word/media/`, `ppt/media/`) rather than
  standalone deleted images. There is no ground truth, so this is a structural
  check, not a precision or recall measurement.

The download, verification and scan steps are in the [CFReDS guide](CFREDS.md)
and `scripts/fetch_cfreds.sh` automates them.

## Reproducing the benchmark

```bash
# 1. Build Lazare
cargo build --release --locked

# 2. Create the corpus (no root required)
python3 bench/make_corpus.py

# 3. Create the FAT32 and NTFS images (root required for the NTFS loop
#    mount; `--fs fat32` alone runs without root)
sudo python3 bench/make_images.py --lazare target/release/lazare --force

# 4. Run 5 configurations x 4 images x 3 repetitions into a new directory.
#    bench/results/final is frozen; do not overwrite it.
python3 bench/run_benchmark.py --reps 3 --out bench/results/new-run
```

Required tools: `foremost`, `scalpel`, `photorec` (from `testdisk`), `parted`,
`mkfs.vfat`, `mtools`, `mkntfs` and `ntfs-3g`, and optionally `7z` for CFReDS.
`bench/make_corpus.py` also needs Python's `numpy` and `Pillow`, `exiftool`
(the EXIF-thumbnail sample) and ImageMagick's `convert` (the interlaced-PNG
sample); without the two tools it stops, unless `--allow-missing-tools` is
given: those two samples are then written without their property and say so
in their manifest descriptions.
The images are not byte-for-byte reproducible (volume serial numbers and
timestamps differ per build); the benchmark and the release gate compare the
recovered files with the corpus hashes, which are. The release gate in CI
builds the images and runs every image scenario. A no-root smoke variant,
`python3 bench/run_benchmark.py --smoke`, runs in the release gate.
