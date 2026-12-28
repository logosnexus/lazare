# Part O performance engineering protocol (H-46)

This page defines how Lazare measures the Part O throughput work. It is an
engineering protocol for regressions, not the research benchmark protocol of
`docs/BENCHMARK_PROTOCOL.md` (that page describes the thesis comparison and is
not modified by Part O). Absolute seconds never gate anything here; counters,
ratios and output identity do.

## 1. Identity first

Every performance result is preceded by an output-identity check. Lazare is a
forensic tool: a faster scan that writes different bytes is a correctness bug,
not a result.

- `DeletedImage.e01` (the supplied benchmark image) and its raw twin
  `DeletedImage.raw` produce 254 files with the order-independent tree digest
  `6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64` in
  `--mode raw --no-fs` for 1 and 2 threads.
- The synthetic truncated-candidate fixture (`bench/perf/mk_trunc.py 64 20`)
  produces 40 files; its digest is pinned with the fixture in
  `bench/perf/thresholds_o.toml`.
- The digest is SHA-256 over `name NUL sha256(content) LF` for every output
  file, sorted by name. It covers names **and** bytes, independent of directory
  order. `scripts/perf_gate_o.py --self-check` exercises this function.
- A digest mismatch makes the run exit 1 ("not a performance result").
- Other configurations are compared A/B by `bench/perf/ab_bench.py --matrix`
  (threads 2, `--sync none`); a difference is accepted only with an entry in
  `bench/perf/identity-exceptions.toml` backed by a decision (D-112).

## 2. Counters before clocks

The hard gates are deterministic:

| Counter | How it is observed |
|---|---|
| image bytes read ÷ logical size | `bench/perf/strace_reads2.py` (`pread64` on the image descriptor), or the library-level counting source in `tests/read_amplification.rs` |
| E01 container bytes read ÷ container size | the same, on the E01 descriptor |
| E01 container reads | `pread64` call count |
| peak `VmHWM` | polled from `/proc/<pid>/status` by `bench/perf/bench_o.py`, never `ru_maxrss` |
| output identity | the tree digest above |

Wall time is a **ratio inside one interleaved session** against the parent
binary built from `7a712a7`; it
is advisory in CI and hard only with
`--strict` on a machine the operator names as quiet. The same binary differs
by ≈ 20 % between sessions on one machine, so seconds are never compared across
sessions and never committed as thresholds.

The self-check times the same binary twice. A ratio outside 0.5 to 2.0 fails a
local run; CI only prints it (`LAZARE_TIMING_ADVISORY=1`, D-147, D-824), because
it shows how busy the disk is.

## 3. Scenarios

Run by `scripts/perf_gate_o.py`:

| Scenario | Image | Args | Hard gates |
|---|---|---|---|
| `O-SYNTH` | generated `mk_trunc.py 64 20` | `--mode raw --no-fs --threads 1` | read ratio ≤ 1.10× + K × 256 KiB, `VmHWM` ≤ 32 MiB, digest |
| `O-SYNTH-E01` | generated `mk_e01.py 64 40`, E01 and raw twin | same, 2 threads | container ratio ≤ 1.20× and not above the raw twin's reads, raw ratio ≤ 1.15×, `VmHWM` ≤ 64 MiB, digest |
| `O-RAW-T1` | `DeletedImage.raw` | same, 1 thread | read ratio ≤ 1.15×, `VmHWM` ≤ 32 MiB, digest |
| `O-E01-T1` | `DeletedImage.e01` | same, 1 thread | container ratio ≤ 1.35× (1.2× deferred, D-100), `VmHWM` ≤ 32 MiB, digest |
| `O-E01-T2` | `DeletedImage.e01` | same, 2 threads | identity and `VmHWM` ≤ 96 MiB |

The limits are the current values in `bench/perf/thresholds_o.toml`; the
history of each (H-47, H-48, H-49, D-100) is in its comments.

`O-SYNTH` and `O-SYNTH-E01` need no evidence image and run on every gate. The
image scenarios print `SKIP: image not available` when neither
`LAZARE_BENCH_E01` nor `--image` is set; `--require` turns that skip into a
failure. The 67 MB image and its 250 MB raw twin stay outside the repository.

## 4. Evidence image

| Item | Value |
|---|---|
| `DeletedImage.e01` SHA-256 | `8b6f9937118e52edf4f49b422d4c1f7cb795d5fb259a69f1cdf400e1d56c0aa5` |
| Format | EWF v1, one segment, 7,985 chunks × 32,768 B, logical 261,628,416 B |
| Raw twin SHA-256 | `9a416974637b00dc0163b868a83b4651eb07f0f083e4584a325cb9c5ae84199b` |
| Raw twin MD5 | `d33df908cf6a678a93c970930c978ad1` (equals the container's `x_hash`) |
| Derivation | `python3 bench/perf/e01raw.py DeletedImage.e01 DeletedImage.raw --expect-e01-sha256 … --expect-raw-sha256 …` |

`bench/perf/e01raw.py` verifies the container hash before writing and the raw
hash before returning success. `bench/perf/bench_o.py` verifies the image hash
before every benchmark when `--expect-sha256` is given.

## 5. Machine and sessions

Baseline recorded on 2026-12-08:

| Component | Value |
|---|---|
| CPU / cores | AMD Ryzen 7 PRO 6850U, 4 vCPU |
| RAM | 5.9 GiB |
| OS / file system | Linux 6.19.14+kali-amd64, ext4 on `/dev/sda1`; benchmark outputs under `target/perf-o*` (never tmpfs) |
| rustc | 1.100.0 |
| Python / Pillow | 3.13.12 / 12.3.0 (the fixture encoder version matters; see below) |
| Parent binary | `7a712a7`, release `--locked`, SHA-256 `a3ad016c5c64fb3a6ce313f981c29ae7b074963388600f502d4d694c55fed4ef` |

The baseline counters and ratios are in
`bench/perf/baseline-7a712a7-deletedimage.json`. They reproduce harness A.6.4
for `7a712a7`: raw 21.179×, E01 21.134× (168,745 `pread64` calls) and synthetic
48.187×.

### Synthetic fixture encoder pin

`mk_trunc.py` uses Pillow to encode the truncated JPEG/PNG heads. Harness run C
pinned fixture SHA-256 `a98712942c7043326c93ec51917c2bf3e0dd34b0eb884b22be8440c14d7a2deb`
and output digest `d6f4379f…` with its Pillow build; this machine with Pillow
12.3.0 and Python 3.13 regenerates SHA-256
`0f9e0de56b2ad9d0ccdb71ca2479888fd7e90bc7401506eae20e1c67050d9aff` and output
digest `8c9d5607…`. Only this local pair is pinned in `thresholds_o.toml`;
the harness run C hash is kept here as history, because nothing compares a
fixture with it (the gate refuses a threshold key it does not read). When
the generated fixture hash differs from the pinned local one, the gate keeps
enforcing the read ratio and requires A/B identity but prints a `WARN` instead
of comparing to a foreign digest. Rebuild the fixture only on a hash match; a
different encoder is not a performance result.

## 6. Interleaving and the baseline file

`scripts/perf_gate_o.py --baseline-binary B --lazare C` runs B and C
alternately (rule 2). Counters are read from C only; wall speed-up is
`median(B) / median(C)`. Without `--baseline-binary`, CI gates the counters and
identity against `thresholds_o.toml`; the committed baseline file is the
reference, never a seconds threshold. `scripts/perf_gate.py`,
`bench/perf/thresholds.toml` and `bench/perf/baseline-0.0.2.json` are frozen
(D-96) and are not read or edited by Part O. D-567 removed the entries of
`thresholds.toml` that `perf_gate.py` never evaluated and made it refuse such
entries; the limits it does check are unchanged.

## 7. Reproducing a measurement

```bash
# optional: put the evidence image outside the repository
export LAZARE_BENCH_E01=/path/to/DeletedImage.e01

cargo build --release --locked
python3 scripts/perf_gate_o.py --lazare target/release/lazare --self-check

# A/B against the parent (build 7a712a7, separately):
python3 scripts/perf_gate_o.py \
  --baseline-binary /path/to/7a712a7/lazare \
  --lazare target/release/lazare --image "$LAZARE_BENCH_E01"
```

Do not run a benchmark during a build or another benchmark. Do not compare
seconds across sessions. Do not tune on the evidence image; the synthetic
fixture and the corpus exist for that.

## 8. H-49 E01 reader rewrite (2026-12-09)

`src/image/e01.rs` now derives each chunk's stored extent from the next
distinct chunk offset (the last chunk uses the next section descriptor or the
segment end), inflates through one reused `flate2::Decompress` plus a bounded
read window per worker, reads a stored chunk as one `chunk_size + 4` payload
and Adler-32 read inside that extent, and resizes the decoded-chunk cache to
`min(2 × threads × 4 MiB, --max-memory / 4)` with a 256 KiB floor. The applied
cache size is charged to `--max-memory` before the scan's working-memory pool
is created (Q21 / D-97).

| scenario | read ratio | limit | VmHWM MiB | limit | wall s |
|---|---|---|---|---|---|
| O-SYNTH | 1.05× | 1.41× | 8.8 | 32.0 | 0.140 |
| O-RAW-T1 | 1.19× | 1.25× | 13.0 | 32.0 | 0.729 |
| O-E01-T1 | 1.33× | 1.35× | 25.9 | 32.0 | 1.604 |

The E01 row is 8,880 `pread64` calls and 89,516,138 container bytes from the
67,343,534-byte file (strace counter, one thread). Discovery reads every
container byte exactly once (67,343,491 distinct bytes); 499 chunks are read
again by carve-window growth (386 three times, 113 twice), adding 22,172,647
bytes. Before H-49 the same scenario read 4.42× after H-47 and 82.105× in the
H-46 baseline. Parent `7a712a7` advisory wall in the same interleaved session:
2.723 s raw and 17.927 s E01; the candidate took 0.730 s and 1.604 s
(3.73× / 11.18×). An earlier preliminary session measured 4.92× / 11.88×
against the same parent. Wall is not a threshold here (rule 11).

The remaining growth re-reads are H-48's target: `carve_one_with_scratch`
re-reads the whole prefix after each doubling. H-48's delta read, and the
exact-need window if the measurement justifies it, remove them and tighten
the container limit to ≤ 1.2×.

### Q20 inflate back-end A/B (rejected)

Both binaries were built from the H-49 tree and run with
`bench/perf/bench_o.py --reps 5 -- --mode raw --no-fs --threads 1` on
`DeletedImage.e01` (same session, warm cache):

| back-end | wall median | CPU median | output digest | output |
|---|---|---|---|---|
| `miniz_oxide` (default) | 1.118 s | 1.029 s | `6b40d716…` | 254 files, 10,543,163 B |
| `flate2` 1.1.11 + `zlib-rs` 0.6.8 | 1.031 s | 0.952 s | `c4c32469…` | 254 files, 10,541,160 B |

`zlib-rs` is 1.08× faster by wall and 1.08× by CPU, below the 1.3× bar of
D-97, and it changes the carved output digest (reproduced twice). It is
rejected: `Cargo.toml` and `Cargo.lock` keep `flate2`'s default
`miniz_oxide` back-end.

## 9. H-51 write cadence and thread scaling (2026-12-10)

The write stage publishes 64 staged files per batch instead of 256. At the
time of H-51 each file was still fsynced before its rename and the touched
directory was flushed once per batch (D-90); `each` stays serial and `batch`
stays the default. H-56 later replaced the Linux per-file data fsync with one
`syncfs` per batch (below), and D-804 raised the Linux batch to 1,024 small
files, because one `syncfs` costs nearly the same for them as for 64.

Measured on ext4 (`/dev/sda1`, VMware, 4 vCPUs) with the raw twin of
`DeletedImage` (261,628,416 bytes), `bench/perf/bench_o.py --reps 5`,
interleaved default/`--sync none` rounds:

| threads | default | `--sync none` | ratio | files / digest |
|---|---|---|---|---|
| 1 | 0.247 s | 0.220 s | **1.123×** | 254 / `6b40d716…` |
| 4 | 0.145 s | 0.127 s | **1.142×** | 254 / `6b40d716…` |

The same session measured the previous 256-file binary at 0.282 s against
0.225 s (1.253×); an earlier session measured 1.343× (0.290 / 0.216 s). The
batch sweep gave 1.00× at 32/48, 1.09× at 64/96, 1.18× at 128 and 1.27× at
256. E01 is 1.007× (1.046 / 1.039 s), inside the noise as run C predicted.

Thread scaling, default mode, medians of five repetitions:

| image | 1 | 2 | 4 | 8 | efficiency at 4 (T1 / (4 × T4)) |
|---|---|---|---|---|---|
| raw, full scan | 0.258 s | 0.173 s | 0.152 s | 0.160 s | 0.424 |
| raw, `--max-output 1` | 0.184 s | 0.132 s | 0.093 s | — | 0.495 |
| E01, full scan | 1.025 s | 0.655 s | 0.431 s | 0.463 s | 0.595 |
| E01, `--max-output 1` | 0.961 s | 0.590 s | 0.387 s | — | 0.621 |

This host has 4 vCPUs, not the ≥ 8-core machine of the H-51 protocol, so the
8-thread row is oversubscribed. The E01 path is CPU-bound and reaches 0.621
scan-only at four threads, near the proposed 0.6; the raw path is
pread/syscall-bound after H-47 and the serial write stage (~0.06 s) caps the
end-to-end number at 0.424. xfs, NTFS-3g and tmpfs were not measured: xfs is
not installed, NTFS-3g needs root and a loop mount, and tmpfs is explicitly
non-representative for a durability cost.

Two arms were measured and rejected (D-99): concurrent data flushes at
1/2/4/8/16 workers did not move the ratio (1.32–1.36×; ext4 serialises the
journal commits) and made the frozen strace order test flaky, and
`File::sync_data` is blocked by that test's `fsync(`-only trace under the
Part O no-test-edit rule. No durability, warning, exit-code or output byte
changes.

### H-56: disk work directories and one `syncfs` per batch (Q22, 2026-12-11)

The 1.12× figure above was a tmpfs measurement: `bench_o.py` defaulted its
work directory to `/tmp`, which does not pay for fsync. The script now
records `workdir_fs` from `/proc/mounts` and refuses a durable scenario on
`tmpfs`, `ramfs` or `overlay` with exit 2; an explicit `--sync none` is still
timed and labelled. On ext4 the per-file-fsync default measured 0.694 s
against 0.216 s for `--sync none` = 3.2×, matching the harness's 2.8×
finding.

The write stage was replayed with the 254 real outputs, 64-file batches, on
ext4 (`--sync none` is the bare write stage):

| stage order | median | ratio to none |
|---|---|---|
| write only (`none`) | 0.043 s | 1.00× |
| write + fsync per file (`each`) | 0.529 s | 12.2× |
| write all, fsync each, rename (`batch`, old) | 0.524 s | 12.1× |
| write all, one `syncfs`, rename, dir fsync | 0.088 s | 2.04× |

The full raw scan (one thread, `--reps 9`, three separated rounds) then
measured:

| round | `batch` (`syncfs`) | `--sync none` | ratio |
|---|---|---|---|
| 1 | 0.282 s | 0.216 s | 1.306× |
| 2 | 0.278 s | 0.216 s | 1.287× |
| 3 | 0.280 s | 0.217 s | 1.290× |

The overall ratio is ≈ 1.29×, inside Q22's 1.3× bar; `--sync each` measured
0.694 s (3.2×). Every run wrote 254 files, 10,543,163 B and digest
`6b40d716…`. The order temp-write → `syncfs` → rename → directory fsync is
pinned by `tests/write_durability.rs`; the manifest keeps its own fsync
before its rename. `syncfs` flushes the whole file system, so unrelated
dirty data and the previous run's deletions are included in the cost; that
whole-filesystem behaviour is accepted for an acquisition tool. Non-Linux
builds keep per-file flushes, and XFS, btrfs and NFS were not measured.

### H-59: split-safe read counter, option matrix and a CI E01 (2026-12-11)

`bench/perf/strace_reads.py` matched only complete one-line `pread64` records.
`strace -f` writes a blocking call as `<unfinished ...>` plus
`<... pread64 resumed>`, so at `--threads > 1` it under-counted. The
replacement `bench/perf/strace_reads2.py` parses both forms and self-tests a
known total at 1, 2 and 4 threads: 409,600 / 819,200 / 1,638,400 bytes for
100 reads of 4,096 bytes. The self-test runs unconditionally in
`scripts/perf_gate_o.py`.

On the 64 MiB stored-chunk fixture, the old counter reports 0.762× (raw,
2 threads) and 0.101× (4 threads) where the new counter reads 1.109× at all
thread counts; on the E01 container the old counter reports 0.461×/0.316×
against 1.083×/1.056×. On `DeletedImage.raw` at 2 threads the old counter
reports 0.495× against 1.119×. The E01 fixture is generated by
`bench/perf/mk_e01.py` from committed corpus heads and the fixed xorshift
filler, so CI always runs an E01 scenario without the untracked real image.
Its container sha256 is `96070a1d…` (67,126,645 B), the raw twin is
`9965032f…`, and both produce 40 files / 1,974,295 B / digest `d9836d9d…`.
The gate bounds container reads by 1.20× and by the raw twin's read bytes.

`bench/perf/ab_bench.py --matrix` runs 24 option rows (threads 2, `--sync
none`) against the frozen parent and compares exit code, file count, tree
digest, leftovers and the timing/path-stripped report. Twenty-two rows are
identical; two are recorded exceptions. `--max-work-per-candidate 1M` now
measures analyzer + validator bytes per candidate, not carve-window growth
re-reads, so B carves 267 files with 2 `WORK_LIMIT` warnings where A carved
229 with 41. `--max-memory 16M` fits all 254 files in 16 MiB where A skipped
a PNG needing 32.0 MiB (217 files, exit 3). Both are improvements under
non-default limits; the default digest `6b40d716…` is unchanged. The helper
`peak_rss_mib` was renamed `peak_rss_kib` (its return value was always KiB);
the report field and its MiB conversion are unchanged.


### H-61: fused discovery and parallel staging rejected (2026-12-11)

Two H-61 candidates were built from the H-59 tree and timed on the raw
`DeletedImage` twin (261,628,416 bytes, ext4) with `bench/perf/ab_bench.py`,
4 threads and `--sync none`; the order alternated over 10 repetitions and
every run kept 254 files / 10,543,163 B / digest `6b40d716…` at 30.4 MiB
VmHWM.

| candidate | pre median | candidate median | A/B ratio | result |
|---|---:|---:|---:|---|
| fused first-byte discovery (`memchr3`) | 0.139 s | 0.181 s | 0.78× | rejected |
| + precomputed headers and second-byte filter | 0.153 s | 0.178 s | 0.84× | rejected |
| parallel 64-file staging, ordered publish | 0.137 s | 0.148 s | 0.91× | rejected |

A standalone microbenchmark over the same image found the 471 headers in
44.3 ms with three `memmem` passes and 119.2 ms with one `memchr3` over the
union of first bytes: the union triples the candidate density, so the fused
scan is 2.7× slower in its hot loop. For parallel staging the phase split
(8 reps) was:

| scenario | pre | staged | delta |
|---|---:|---:|---:|
| full | 0.1246 s | 0.1445 s | +0.0199 s |
| `--max-output 1` (scan + carve) | 0.0867 s | 0.0876 s | +0.0009 s |
| `--max-candidates 1` (discovery only) | 0.0564 s | 0.0602 s | +0.0038 s |

The serial write stage therefore grew from 0.038 s to 0.057 s: parallel
creates and pool wakeups cost more than the whole 10.5 MB stage, while the
publish renames remain serial in every design. On the pre-change binary the
raw twin scales 1 → 4 threads from 0.2501 → 0.1433 s full (0.573×),
0.1823 → 0.0849 s with `--max-output 1` and 0.1494 → 0.0621 s discovery-only,
so the proposed 4-thread ratio is already met. Discovery is about 60 % of the
1-thread wall; clearing 1.25× would require hiding the write stage under
carving, not parallelising it after carving (D-113). No threshold or baseline
was edited.

## 10. H-48 delta windows and the 16 KiB PNG first window (2026-12-10)

Carve growth now keeps the prefix and reads only the added suffix. The
first window is 16 KiB for PNG and 64 KiB for JPEG/PDF (`initial_carve_len`,
now in `src/scan/carve.rs`). `MemoryBudget::try_reserve` probes the delta without
waiting and `BudgetGuard::absorb` charges it; a missed probe falls back to
the old drop-and-reread path so no waiter holds a permit (ADR-H15).

The 1,500-PNG fixture (64 MiB image, 15,049-byte PNGs at 44,739-byte slots)
measured by `tests/read_amplification_small.rs`:

| metric | before H-48 | after H-48 | limit |
|---|---:|---:|---:|
| carve-phase reads | 0.74x image | **0.366x** (24,592,368 B) | 0.5x |
| total reads | — | 114,274,732 B | — |

Raw `DeletedImage` twin (261,628,416 bytes), strace bytes on the image fd,
one thread:

| run | before (H-51) | after (H-48) | ratio |
|---|---:|---:|---:|
| full scan | 311,627,443 B | 292,802,227 B | **1.191x → 1.119x** |
| `--max-output 1` | 301,084,280 B | 282,259,064 B | carve 39.5 → 20.7 MiB |
| preads | 815 | 833 | more, smaller reads |

The write stage still re-reads 10,543,163 bytes; that belongs to the H-38
two-phase write design. E01 container bytes:

| run | before (H-51) | after (H-48) | ratio |
|---|---:|---:|---:|
| full scan | 89,516,138 B / 8,880 | 89,233,584 B / 8,855 | **1.329x → 1.325x** |
| `--max-output 1` | — | 79,295,445 B / 8,469 | — |

Delta growth saved only 0.28 MiB on E01 because prefix chunks were cache
hits. The residual is 484 carve initial-window loads plus 386 write-stage
loads; the 1.20x target is deferred (D-100) and the limit stays 1.35x.

Wall time, interleaved with the H-51 binary, `bench/perf/bench_o.py`:
raw 5 reps 0.247 → 0.235 s = **1.051x**; E01 3 reps 1.042 → 1.052 s =
0.99x. Wall is advisory under D-96 rule 11. VmHWM is 14.2 MiB raw and
26.4 MiB E01 (limit 32). Every run wrote 254 files with digest
`6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
(10,543,163 bytes).

`bench/perf/thresholds_o.toml` tightens O-SYNTH 1.25x → 1.10x and
O-RAW-T1 1.25x → 1.15x, both with the H-47 candidate allowance. The focused
run measured 1.04x / 1.12x / 1.33x against 1.10 / 1.15 / 1.35, `PERF GATE:
PASS`. Exact-need jumps, discovery-chunk reuse and smaller first windows are
deferred with measured reasons in D-100.

## 11. H-50 zero-page discovery walk (2026-12-10)

Discovery previously ran one `memmem` pass per enabled type over every 4 MiB
task, including the 49.6% all-zero pages of `DeletedImage`. `HeaderWalker`
now finds the maximal runs of non-zero 4 KiB pages once per task and shares
them across the types; each type still searches in type-major order, so the
candidate list and quota are unchanged. The page test is a `memcmp` against a
static zero page (until D-819, see section 14).

Raw `DeletedImage` twin, `bench/perf/bench_o.py`, interleaved with the H-48
parent, one thread:

| run | H-48 | H-50 | ratio |
|---|---:|---:|---:|
| full scan | 0.244 s | 0.237 s | **1.030x** |
| `--max-output 1` | 0.185 s | 0.174 s | **1.063x** |
| discovery, `--max-candidates 1` | 0.152 s | 0.131 s | **1.160x** |
| E01 full scan | 1.099 s | 1.051 s | **1.046x** |

VmHWM is 14.3 / 12.5 / 8.2 / 27.1 MiB, unchanged. S9 4 MiB is 0.159 →
0.164 s (1.033x slower) and S10 64 MiB 0.300 → 0.313 s (1.046x slower),
inside the 10% flood guard because those fixtures contain no zero pages and
pay the page scan.

The differential covers raw and E01 at threads 1/2, S9, S10 and all 30 corpus
files as images: candidate, carved and file counts are identical, and every
full run keeps the 254-file digest
`6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`. The
proposed ≥ 1.10x full-scan ratio is not met: after H-48 and H-51 the default
wall is dominated by the carve windows and the durable write stage, not the
header passes. The walk is kept for the 1.160x discovery gain and the missed
bar is recorded in D-101; no threshold was edited.

## 12. H-52 decode-mode validation cost (2026-12-10)

Full `--validate decode` on the raw `DeletedImage` twin was 4.84x the default
wall, with JPEG at 6.23x. The profile showed the strict baseline scan
(632 ms) and the pixel decode (308 ms) as the two costs. The fix keeps the
strict Huffman tables as canonical arrays with a 10-bit prefix table and a
committed bit window, runs the strict scan before the decode, skips the pixel
decode only for the post-scan extra-entropy rejection when the trailer is the
analysed EOI, and verifies decoder success at 1/8 scale for strict `Err` or
`None` files, where pixels are unused. Strict `Ok` files still decode fully.

Raw twin, `bench/perf/bench_o.py`, one thread, medians of 21 reps over three
interleaved rounds:

| run | default | decode | ratio |
|---|---:|---:|---:|
| all types | 0.227-0.231 s | 0.432-0.435 s | **1.879-1.908x** (median 1.903x) |
| JPEG only | 0.163-0.174 s | 0.369-0.384 s | 2.12-2.30x |
| PNG only | 0.153-0.164 s | 0.185-0.209 s | 1.13-1.37x |
| PDF only | 0.131-0.132 s | 0.132-0.232 s | 1.0-1.77x |

The measured decode budget stays under the proposed 2x wall. VmHWM is
14.3-14.4 MiB, unchanged. The 254-file `--validate decode` tree keeps digest
`6b40d71666f165cc20e02d37d4d84671470243c985890cf1d245be6ec6316c64`
(254 files, 10,543,163 B) with zero validation-field diffs against the H-48
build and identical counters. The splice guard reports 3/4,000 = 0.0008
(limit 0.001), and both PNG decode-bomb guards still pass.

## 13. H-34 budget coverage after a time-limit stop (2026-12-10)

After D-84 a stopped scan no longer claimed the whole image, but the 8 GiB
sparse probe reported `bytes_scanned = 0` because discovery credited only
tasks that reached a candidate-quota branch and dropped the batch cut by the
stop. Every chunk whose read finished now credits its `scan_len`, including
zero-candidate tasks and the joined reads of the interrupted batch; in-flight
chunks are still never counted. Completed scan passes reach
`done == total`, so a later-stage expiry keeps the full coverage D-84
requires.

Plain 8 GiB sparse image on ext4, `--mode raw --no-fs --threads 1
--time-budget 1`:

| run | exit | bytes_scanned | duration | throughput | bytes / duration |
|---|---:|---:|---:|---:|---:|
| 1 | 3 | 595,591,168 (568 MiB) | 1012 ms | 560.7 MiB/s | 561.3 MiB/s |
| 2 | 3 | 704,643,072 (672 MiB) | 1009 ms | 665.4 MiB/s | 666.0 MiB/s |
| 3 | 3 | 796,917,760 (760 MiB) | 1069 ms | 710.4 MiB/s | 710.9 MiB/s |

All three carry `TIME_LIMIT`, `nondeterministic_stop = true` and
`interrupted = false`; `bytes_scanned` is strictly between zero and
8,589,934,592. The same file on a tmpfs workdir scans in 0.93 s under H-50's
zero-page walk, so that run completes (exit 0, full coverage); the stop
evidence is taken on ext4. Completed runs keep
`bytes_scanned == image_size` and the golden digest.

## 14. D-818 to D-820: memory and speed of the static Linux builds (2026-12-27)

The static builds use mimalloc and the C library musl. Without the changes of
D-818 to D-820, the static binary needs more memory and more CPU time than the
glibc one, for three reasons: the allocator copies a growing carve buffer
(D-818), it keeps freed blocks for a while (D-820), and musl compares memory
byte by byte (D-819).

"Before" is the static binary without these changes, "after" the one with them,
and "glibc" the glibc binary without them. All three were built by the release
workflow. Every run of an image wrote the same files.

Peak memory in MiB, median (range), 4 threads:

| image | options | runs | before | after | glibc |
|---|---|---:|---:|---:|---:|
| one ZIP of 568 MiB | raw, `--max-size 600M` | 7, 3, 13 | 1,146 (1,144-1,404) | 662 (662-662) | 622 (622-627) |
| ten ZIPs of 25 to 300 MiB | raw, `--max-size 512M` | 5, 4, 7 | 1,653 (1,545-1,664) | 919 (874-996) | 926 (918-946) |
| 86 GB disk (VMDK) | `--max-size 512M`, metadata, fragments | 18, 4, 18 | 1,213 (1,111-1,369) | 872 (864-876) | 853 (843-859) |
| 24,225 small files | raw | 3 | 132 (127-134) | 124 (120-127) | 75 (75-78) |

CPU time in seconds, median, 4 threads:

| image | options | runs | before | after | glibc |
|---|---|---:|---:|---:|---:|
| 1 GiB, half of it empty | raw | 5 | 0.93 | 0.57 | 0.55 |
| 4 GB exFAT card (E01) | raw | 4 | 7.34 | 5.55 | 5.07 |
| 86 GB disk (VMDK) | `--max-size 512M`, metadata, fragments | 4 | 63.8 | 28.9 | 28.2 |
| 512 GB disk (E01) | default, cold cache | 2, 1, 2 | 856 | 651 | 575 |

The first three rows are interleaved runs of one session. The runs of the 512
GB disk were hours apart, and the speed of the host changes: "before" took 267
and 276 s of wall time, "after" 206 s, glibc 214 and 225 s. On the two E01
images the static build still needs 9 and 13 % more CPU time than the glibc one;
the reason was not looked into.

The changes leave the memory and the CPU time of the glibc build as they were.
`scripts/long_file_memory.py` keeps watch over the memory in CI and in the
release workflow.

These are figures of mimalloc 0.1.52. With 3.7.3 and the settings of D-820 and
D-823, the scan of the 86 GB disk peaked at 858 to 869 MiB in 14 runs; 0.1.52,
measured again on the same day, at 854 to 888 MiB in 15.
