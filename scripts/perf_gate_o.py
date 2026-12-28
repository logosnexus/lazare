#!/usr/bin/env python3
"""Part O throughput / read-amplification gate (H-46).

Runs deterministic counters and ratios, never absolute seconds as a CI gate:

  O-SYNTH      bench/perf/mk_trunc.py 64 20, --mode raw --no-fs --threads 1
  O-SYNTH-E01  bench/perf/mk_e01.py 64 40, E01 + raw twin, threads 2
  O-RAW-T1     DeletedImage.raw, one thread
  O-E01-T1     DeletedImage.e01, one thread (container read ratio)
  O-E01-T2     DeletedImage.e01, two threads (identity / VmHWM only)

The image files are not in the repository.  The image scenarios print
`SKIP: image not available` (exit 0) unless --require is given.  The synthetic
fixtures always run, so the gate is useful on every PR.  The read-counter
self-test runs unconditionally before any scenario (H-59).

Hard gates: output-tree digest, file count, image/container read ratio and
VmHWM.  Wall time is advisory unless --strict and an interleaved baseline is
provided with --baseline-binary.  A digest mismatch is always exit 1: it is a
correctness bug, not a performance result.
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import statistics
import subprocess
import sys

# D-562: the thresholds file is the gate; without tomllib (Python < 3.11) the
# script stops with a message instead of a traceback, like perf_gate.py.
try:
    import tomllib
except ImportError:
    tomllib = None

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BENCH = os.path.join(ROOT, "bench", "perf")
THRESHOLDS = os.path.join(BENCH, "thresholds_o.toml")
E01_SHA = "8b6f9937118e52edf4f49b422d4c1f7cb795d5fb259a69f1cdf400e1d56c0aa5"
RAW_SHA = "9a416974637b00dc0163b868a83b4651eb07f0f083e4584a325cb9c5ae84199b"


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for block in iter(lambda: fh.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def run_json(cmd):
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode not in (0, 1):
        raise SystemExit(
            f"FAIL: command exited {proc.returncode}: {' '.join(cmd)}\n{proc.stderr}"
        )
    text = proc.stdout.strip().splitlines()
    if not text:
        raise SystemExit(
            f"FAIL: no JSON output from {' '.join(cmd)}\n{proc.stderr}"
        )
    return json.loads(text[-1]), proc


def bench(binary, image, args, workdir, expect_sha, reps=1, label=""):
    os.makedirs(workdir, exist_ok=True)
    cmd = [
        sys.executable,
        "-I",
        os.path.join(BENCH, "bench_o.py"),
        "--lazare",
        os.path.abspath(binary),
        "--image",
        os.path.abspath(image),
        "--reps",
        str(reps),
        "--label",
        label,
        "--workdir",
        workdir,
        "--expect-sha256",
        expect_sha,
        "--",
    ] + args
    result, proc = run_json(cmd)
    if result.get("rc") != 0:
        raise SystemExit(
            f"FAIL: {label}: lazare exited {result.get('rc')}: "
            f"{result.get('stderr_tail')}"
        )
    if proc.returncode != 0:
        raise SystemExit(f"FAIL: bench_o failed: {proc.stderr}")
    return result


def count(binary, image, logical_bytes, args, expect_sha):
    cmd = [
        sys.executable,
        "-I",
        os.path.join(BENCH, "strace_reads2.py"),
        "--expect-sha256",
        expect_sha,
        os.path.abspath(binary),
        os.path.abspath(image),
        str(logical_bytes),
        "--",
    ] + args
    result, _ = run_json(cmd)
    return result


def self_test_counter(require):
    """The read counter must attribute a known total at 1, 2 and 4 threads.

    D-562: a counter that cannot run (no strace, not Linux) is a SKIP only
    without --require-counter; with it, the gate fails.
    """
    cmd = [
        sys.executable,
        "-I",
        os.path.join(BENCH, "strace_reads2.py"),
        "--self-test",
        "--reads",
        "100",
        "--size",
        "4096",
    ]
    result, _ = run_json(cmd)
    if result.get("status") == "SKIP":
        if require:
            print(f"FAIL: read counter unavailable ({result.get('reason')}) and --require-counter given")
            return False
        print(f"SKIP: read counter ({result.get('reason')}); read ratios are not checked")
        return True
    if result.get("status") != "OK":
        print(f"FAIL: read counter self-test: {json.dumps(result)}")
        return False
    totals = ", ".join(str(row.get("bytes")) for row in result.get("results", []))
    print(f"SELF-CHECK: read counter attributes known totals at 1/2/4 threads ({totals} B)")
    return True


def check_digest(name, result, expected_files, expected_digest, failures, notes):
    files = result.get("files")
    digest = result.get("digest")
    if expected_files is not None and files != expected_files:
        failures.append(f"{name}: {files} output files, expected {expected_files}")
    if expected_digest is not None and digest != expected_digest:
        failures.append(f"{name}: digest {digest} != expected {expected_digest}")
    elif expected_digest is None:
        notes.append(f"{name}: digest {digest} ({files} files), no pinned digest")
    if result.get("distinct_digests", 1) != 1:
        failures.append(f"{name}: output digest varies between repetitions")


def fmt(value, digits=2):
    return "n/a" if value is None else f"{value:.{digits}f}"


def check_vmhwm(name, result, limit, failures, notes):
    """Peak memory must be measured and within `limit` MiB (D-562).

    VmHWM is read from /proc; where there is no /proc it is a note.
    """
    peak = result.get("rss_peak_mib")
    # D-673: 0.0 MiB is a measurement (and within any limit), not "missing".
    if peak is None:
        if os.path.isdir("/proc/self"):
            failures.append(f"{name}: peak VmHWM was not measured")
        else:
            notes.append(f"{name}: VmHWM not measured (no /proc)")
    elif peak > limit:
        failures.append(f"{name}: VmHWM {peak} MiB > {limit} MiB")


def self_check_reads(first, second, require, failures):
    """Compare the self-check's two counted runs; return same_read_bytes.

    D-671: a count that the counter should have taken but did not is a
    failure, not "not measured": under --require-counter always, and whenever
    either run reports the counter as OK.
    """
    same = same_read_bytes(first, second)
    counter_ran = first.get("status") == "OK" or second.get("status") == "OK"
    if same is None and (require or counter_ran):
        failures.append(
            "self-check: read bytes were not measured for both runs "
            f"({first.get('read_bytes')} vs {second.get('read_bytes')})"
        )
    elif same is False:
        failures.append(
            "self-check: same binary reports different read bytes "
            f"({first.get('read_bytes')} vs {second.get('read_bytes')})"
        )
    return same


def self_check_wall(first, second, failures):
    """Compare the self-check's two wall times; return their ratio.

    D-824: both sides are the same binary, and a scan ends by waiting for the
    disk, so the ratio shows how busy the machine is. As with the other wall
    ratios (D-147), it is printed and passes with LAZARE_TIMING_ADVISORY=1,
    which CI sets. Digest and read bytes always gate.
    """
    before, after = first.get("wall_median_s"), second.get("wall_median_s")
    if not before or not after:
        return None
    ratio = after / before
    if not 0.5 <= ratio <= 2.0:
        message = f"self-check: wall ratio {ratio:.2f} outside 0.5..2.0"
        if os.environ.get("LAZARE_TIMING_ADVISORY") == "1":
            print(f"ADVISORY timing: {message}", flush=True)
        else:
            failures.append(message)
    return ratio


def counter_unavailable(name, result, require, failures, notes):
    """A read counter that did not run: a failure under --require-counter."""
    message = f"{name}: read counter SKIP ({result.get('reason')})"
    if require:
        failures.append(message + " and --require-counter given")
    else:
        notes.append(message + "; read ratio not checked")


def same_read_bytes(first, second):
    """True or False for two measured counts, None when either is missing."""
    a, b = first.get("read_bytes"), second.get("read_bytes")
    if a is None or b is None:
        return None
    return a == b


# D-562: every key of thresholds_o.toml that the gate reads (`meta` and `name`
# are labels). Any other key is refused, so a limit cannot sit in the file
# unchecked; the two DeletedImage pins must equal the hashes the gate uses.
THRESHOLD_KEYS = {
    "meta": {"part", "baseline_commit", "schema"},
    "synthetic": {
        "name", "size_mib", "candidates", "fixture_sha256", "expected_files",
        "expected_digest", "max_read_ratio", "read_allowance_per_candidate",
        "max_vmhwm_mib",
    },
    "synthetic_e01": {
        "name", "size_mib", "candidates", "container_sha256", "raw_sha256",
        "container_bytes", "expected_files", "expected_digest",
        "max_raw_read_ratio", "max_container_read_ratio", "max_vmhwm_mib_t2",
    },
    "raw": {
        "name", "image_sha256", "logical_bytes", "expected_files",
        "expected_digest", "max_read_ratio", "max_vmhwm_mib_t1",
    },
    "e01": {
        "name", "image_sha256", "container_bytes", "logical_bytes",
        "expected_files", "expected_digest", "max_container_read_ratio",
        "max_vmhwm_mib_t1", "max_vmhwm_mib_t2",
    },
    "wall": {"raw_speedup_min", "e01_speedup_min"},
}


# D-672: the keys whose value is a whole number, and the labels; every other
# key ending in sha256 or digest is a hex digest and the rest are limits.
INTEGER_KEYS = {
    "schema", "size_mib", "candidates", "expected_files", "logical_bytes",
    "container_bytes", "read_allowance_per_candidate",
}
LABEL_KEYS = {"name", "part", "baseline_commit"}


def _value_error(table, key, value):
    """Why `value` cannot be read as `[table] key`, or None."""
    where = f"[{table}] {key}"
    if key in LABEL_KEYS:
        if not isinstance(value, str) or not value:
            return f"{where} must be a non-empty string"
    elif key.endswith(("sha256", "digest")):
        if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{64}", value):
            return f"{where} must be a 64-digit lower-case hex digest"
    elif isinstance(value, bool) or not isinstance(value, (int, float)):
        return f"{where} must be a number"
    elif key in INTEGER_KEYS and not isinstance(value, int):
        return f"{where} must be a whole number"
    elif value <= 0:
        return f"{where} must be positive"
    return None


def threshold_errors(th):
    """Unknown, missing or mistyped tables and keys, and wrong pins.

    D-672: every table and key that the gate reads is required, so deleting a
    limit is an error (exit 2) instead of a silently skipped check or a
    KeyError later in the run.
    """
    errors = []
    for table, values in th.items():
        known = THRESHOLD_KEYS.get(table)
        if known is None or not isinstance(values, dict):
            errors.append(f"unknown table [{table}]")
            continue
        for key in sorted(set(values) - known):
            errors.append(f"[{table}] {key} is not read by the gate")
    for table, known in THRESHOLD_KEYS.items():
        values = th.get(table)
        if not isinstance(values, dict):
            if values is None:
                errors.append(f"table [{table}] is missing")
            continue
        for key in sorted(known):
            if key not in values:
                errors.append(f"[{table}] {key} is missing")
                continue
            error = _value_error(table, key, values[key])
            if error:
                errors.append(error)
    for table, pinned in (("raw", RAW_SHA), ("e01", E01_SHA)):
        values = th.get(table)
        value = values.get("image_sha256") if isinstance(values, dict) else None
        if value is not None and value != pinned:
            errors.append(f"[{table}] image_sha256 {value} != the gate's {pinned}")
    return errors


def load_thresholds():
    with open(THRESHOLDS, "rb") as fh:
        return tomllib.load(fh)


def image_paths(args, workdir, failures, notes):
    e01 = args.image or os.environ.get("LAZARE_BENCH_E01")
    if not e01:
        return None, None
    if not os.path.isfile(e01):
        failures.append(f"image path does not exist: {e01}")
        return None, None
    digest = sha256_file(e01)
    if digest != E01_SHA:
        notes.append(f"image {e01} has sha256 {digest}, not the pinned E01; SKIP")
        return None, None
    raw = args.raw_image or os.path.join(workdir, "DeletedImage.raw")
    if not os.path.isfile(raw) or sha256_file(raw) != RAW_SHA:
        os.makedirs(os.path.dirname(raw), exist_ok=True)
        print(f"deriving the raw twin with e01raw.py -> {raw}", flush=True)
        cmd = [
            sys.executable,
            "-I",
            os.path.join(BENCH, "e01raw.py"),
            e01,
            raw,
            "--expect-e01-sha256",
            E01_SHA,
            "--expect-raw-sha256",
            RAW_SHA,
        ]
        proc = subprocess.run(cmd, capture_output=True, text=True)
        if proc.returncode != 0:
            failures.append(f"e01raw.py failed: {proc.stderr.strip()[-400:]}")
            return None, None
    return e01, raw


def self_test_digest():
    """Exercise the exact tree-digest function used by bench_o.py."""
    import importlib.util
    import tempfile

    path = os.path.join(BENCH, "bench_o.py")
    spec = importlib.util.spec_from_file_location("lazare_bench_o", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    with tempfile.TemporaryDirectory(prefix="digest-self-") as root:
        names = ("00001.jpeg", "00002.png")
        for name in names:
            with open(os.path.join(root, name), "wb") as fh:
                fh.write(b"same bytes")
        first = module.tree_digest(root)[0]
        with open(os.path.join(root, "00003.pdf"), "wb") as fh:
            fh.write(b"same bytes")
        if module.tree_digest(root)[0] == first:
            raise SystemExit("FAIL: tree digest ignores a new file name")
        os.unlink(os.path.join(root, "00003.pdf"))
        os.rename(os.path.join(root, "00001.jpeg"), os.path.join(root, "renamed.jpeg"))
        if module.tree_digest(root)[0] == first:
            raise SystemExit("FAIL: tree digest ignores a rename")
        renamed = module.tree_digest(root)[0]
        if module.tree_digest(root)[0] != renamed:
            raise SystemExit("FAIL: tree digest is not stable")
    print("SELF-CHECK: tree digest is order-independent and covers names")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--lazare", required=True, help="candidate binary")
    ap.add_argument(
        "--baseline-binary",
        default=None,
        help="parent binary for interleaved wall ratios (counters still gate)",
    )
    ap.add_argument("--image", default=None, help="DeletedImage.e01 (or $LAZARE_BENCH_E01)")
    ap.add_argument("--raw-image", default=None, help="pre-derived DeletedImage.raw")
    ap.add_argument("--require", action="store_true", help="a missing image is a failure")
    ap.add_argument(
        "--require-counter",
        action="store_true",
        help="a read counter that cannot run (no strace) is a failure",
    )
    ap.add_argument("--strict", action="store_true", help="gate wall ratios too")
    ap.add_argument("--workdir", default=os.path.join(ROOT, "target", "perf-o"))
    ap.add_argument("--self-check", action="store_true", help="compare O-SYNTH to itself and exit")
    a = ap.parse_args()

    if tomllib is None:
        print("FAIL: reading the thresholds file needs Python 3.11 or newer (tomllib)")
        return 2
    th = load_thresholds()
    errors = threshold_errors(th)
    if errors:
        for error in errors:
            print(f"FAIL: {THRESHOLDS}: {error}")
        return 2
    if not os.path.isfile(a.lazare):
        print(f"FAIL: candidate binary not found: {a.lazare}")
        return 1
    workdir = os.path.abspath(a.workdir)
    shutil.rmtree(workdir, ignore_errors=True)
    os.makedirs(workdir, exist_ok=True)
    failures = []
    notes = []
    rows = []

    if not self_test_counter(a.require_counter):
        failures.append("read counter self-test failed")

    # ---- O-SYNTH: no image required -------------------------------------
    synth_dir = os.path.join(workdir, "synth")
    os.makedirs(synth_dir, exist_ok=True)
    fixture = os.path.join(synth_dir, "trunc.img")
    st = th["synthetic"]
    gen = subprocess.run(
        [
            sys.executable,
            "-I",
            os.path.join(BENCH, "mk_trunc.py"),
            fixture,
            str(st["size_mib"]),
            str(st["candidates"] // 2),
        ],
        capture_output=True,
        text=True,
    )
    if gen.returncode != 0:
        print(f"FAIL: mk_trunc.py failed: {gen.stderr.strip()}")
        return 1
    fixture_sha = sha256_file(fixture)
    expected_digest = st["expected_digest"]
    if fixture_sha != st["fixture_sha256"]:
        notes.append(
            "O-SYNTH: fixture sha256 %s differs from pinned %s "
            "(Pillow/libjpeg encoder); digest identity is checked A/B only"
            % (fixture_sha, st["fixture_sha256"])
        )
        expected_digest = None
    args = ["--mode", "raw", "--no-fs", "--threads", "1"]
    # CI runners can be cold: the very first scan of the freshly written fixture
    # may be several times slower than the next one, which says nothing about
    # the binary under test.  Warm the fixture and time the median of three
    # runs so the same-binary wall check measures the harness, not page-cache
    # state (the CI release gate saw 0.30x here before this change).
    bench(a.lazare, fixture, args, os.path.join(synth_dir, "warm"), fixture_sha, 1, "O-SYNTH warm-up")
    synth = bench(a.lazare, fixture, args, os.path.join(synth_dir, "cand"), fixture_sha, 3, "O-SYNTH")
    check_digest("O-SYNTH", synth, st["expected_files"], expected_digest, failures, notes)
    synth2 = bench(
        a.lazare, fixture, args, os.path.join(synth_dir, "self"), fixture_sha, 3, "O-SYNTH self"
    )
    if synth2.get("digest") != synth.get("digest"):
        failures.append("O-SYNTH: digest differs between two runs of the same binary")
    cnt = count(a.lazare, fixture, st["size_mib"] * 1024 * 1024, args, fixture_sha)
    allowed = st["max_read_ratio"] + (
        st["read_allowance_per_candidate"] * st["candidates"] / float(st["size_mib"] * 1024 * 1024)
    )
    ratio = None
    if cnt.get("status") != "OK":
        counter_unavailable("O-SYNTH", cnt, a.require_counter, failures, notes)
    else:
        if cnt.get("rc") != 0:
            failures.append(f"O-SYNTH: counted run exited {cnt.get('rc')}: {cnt.get('stderr_tail')}")
        ratio = cnt.get("read_ratio")
        if ratio is None:
            failures.append("O-SYNTH: the read counter reported no read ratio")
        elif ratio > allowed:
            failures.append(
                f"O-SYNTH: read ratio {ratio:.2f}x > {allowed:.2f}x "
                f"(image + K x 256 KiB)"
            )
    rows.append(("O-SYNTH", ratio, allowed, synth.get("rss_peak_mib"), st["max_vmhwm_mib"], synth.get("wall_median_s")))
    # D-562: the memory limit does not depend on the read counter.
    check_vmhwm("O-SYNTH", synth, st["max_vmhwm_mib"], failures, notes)
    if a.self_check:
        self_test_digest()
        wall_ratio = self_check_wall(synth, synth2, failures)
        cnt2 = count(a.lazare, fixture, st["size_mib"] * 1024 * 1024, args, fixture_sha)
        # D-562: two missing counts are not "identical"; only measured,
        # equal byte counts are.
        same_reads = self_check_reads(cnt, cnt2, a.require_counter, failures)
        print(
            "SELF-CHECK: same binary digest identical=%s read bytes identical=%s wall ratio=%s"
            % (
                synth.get("digest") == synth2.get("digest"),
                "not measured" if same_reads is None else same_reads,
                fmt(wall_ratio),
            )
        )

    # ---- O-SYNTH-E01: generated E01 + raw twin, no image required --------
    se = th["synthetic_e01"]
    se_dir = os.path.join(workdir, "synth-e01")
    os.makedirs(se_dir, exist_ok=True)
    container = os.path.join(se_dir, "synth64.E01")
    raw_twin = os.path.join(se_dir, "synth64.raw")
    gen = subprocess.run(
        [
            sys.executable,
            "-I",
            os.path.join(BENCH, "mk_e01.py"),
            container,
            str(se["size_mib"]),
            str(se["candidates"]),
            raw_twin,
        ],
        capture_output=True,
        text=True,
    )
    if gen.returncode != 0:
        failures.append(f"O-SYNTH-E01: mk_e01.py failed: {gen.stderr.strip()[-400:]}")
    else:
        container_sha = sha256_file(container)
        raw_sha = sha256_file(raw_twin)
        if container_sha != se["container_sha256"]:
            failures.append(
                f"O-SYNTH-E01: fixture sha256 {container_sha} != "
                f"pinned {se['container_sha256']}"
            )
        if raw_sha != se["raw_sha256"]:
            failures.append(
                f"O-SYNTH-E01: raw twin sha256 {raw_sha} != "
                f"pinned {se['raw_sha256']}"
            )
        args = ["--mode", "raw", "--no-fs", "--threads", "2", "--sync", "none"]
        se_e01 = bench(
            a.lazare,
            container,
            args,
            os.path.join(se_dir, "e01"),
            se["container_sha256"],
            1,
            "O-SYNTH-E01",
        )
        check_digest(
            "O-SYNTH-E01",
            se_e01,
            se["expected_files"],
            se["expected_digest"],
            failures,
            notes,
        )
        se_raw = bench(
            a.lazare,
            raw_twin,
            args,
            os.path.join(se_dir, "raw"),
            se["raw_sha256"],
            1,
            "O-SYNTH-E01 raw",
        )
        check_digest(
            "O-SYNTH-E01 raw",
            se_raw,
            se["expected_files"],
            se["expected_digest"],
            failures,
            notes,
        )
        check_vmhwm("O-SYNTH-E01", se_e01, se["max_vmhwm_mib_t2"], failures, notes)
        c_e01 = count(
            a.lazare,
            container,
            se["size_mib"] * 1024 * 1024,
            args,
            se["container_sha256"],
        )
        c_raw = count(
            a.lazare,
            raw_twin,
            se["size_mib"] * 1024 * 1024,
            args,
            se["raw_sha256"],
        )
        if c_e01.get("status") != "OK":
            counter_unavailable("O-SYNTH-E01", c_e01, a.require_counter, failures, notes)
        else:
            if c_e01.get("rc") != 0:
                failures.append(
                    f"O-SYNTH-E01: counted run exited {c_e01.get('rc')}: "
                    f"{c_e01.get('stderr_tail')}"
                )
            container_ratio = c_e01.get("read_bytes", 0) / float(
                se["container_bytes"]
            )
            if container_ratio > se["max_container_read_ratio"]:
                failures.append(
                    f"O-SYNTH-E01: container read ratio {container_ratio:.2f}x > "
                    f"{se['max_container_read_ratio']:.2f}x"
                )
            if c_raw.get("status") == "OK":
                raw_ratio = c_raw.get("read_ratio")
                if raw_ratio is not None and raw_ratio > se["max_raw_read_ratio"]:
                    failures.append(
                        f"O-SYNTH-E01 raw: read ratio {raw_ratio:.2f}x > "
                        f"{se['max_raw_read_ratio']:.2f}x"
                    )
                if c_e01.get("read_bytes", 0) > c_raw.get("read_bytes", 0):
                    failures.append(
                        "O-SYNTH-E01: container reads "
                        f"{c_e01.get('read_bytes')} B > raw twin reads "
                        f"{c_raw.get('read_bytes')} B"
                    )
                rows.append(
                    (
                        "O-SYNTH-E01 raw",
                        raw_ratio,
                        se["max_raw_read_ratio"],
                        se_raw.get("rss_peak_mib"),
                        se["max_vmhwm_mib_t2"],
                        se_raw.get("wall_median_s"),
                    )
                )
            rows.append(
                (
                    "O-SYNTH-E01",
                    container_ratio,
                    se["max_container_read_ratio"],
                    se_e01.get("rss_peak_mib"),
                    se["max_vmhwm_mib_t2"],
                    se_e01.get("wall_median_s"),
                )
            )

    # ---- image scenarios -------------------------------------------------
    e01, raw = image_paths(a, workdir, failures, notes)
    if e01 is None:
        for key in ("raw", "e01"):
            print(f"SKIP: {th[key]['name']}: image not available (set LAZARE_BENCH_E01 or --image)")
        if a.require:
            failures.append("--require was given but the benchmark image is not available")
    else:
        candidates = [(a.lazare, "candidate")]
        if a.baseline_binary:
            candidates.insert(0, (a.baseline_binary, "baseline"))
        rounds = 2 if a.baseline_binary else 1
        walls = {name: [] for _, name in candidates}
        last = {}
        for _round in range(rounds):
            for binary, name in candidates:
                result = bench(
                    binary,
                    raw,
                    ["--mode", "raw", "--no-fs", "--threads", "1"],
                    os.path.join(workdir, "raw", name),
                    RAW_SHA,
                    1,
                    f"O-RAW-T1 {name}",
                )
                walls[name].append(result["wall_median_s"])
                last[name] = result
        cand = last["candidate"]
        check_digest(
            "O-RAW-T1",
            cand,
            th["raw"]["expected_files"],
            th["raw"]["expected_digest"],
            failures,
            notes,
        )
        c = count(
            a.lazare, raw, th["raw"]["logical_bytes"], ["--mode", "raw", "--no-fs", "--threads", "1"], RAW_SHA
        )
        if c.get("status") == "OK":
            if c.get("rc") != 0:
                failures.append(
                    f"O-RAW-T1: counted run exited {c.get('rc')}: {c.get('stderr_tail')}"
                )
            ratio = c.get("read_ratio")
            if ratio > th["raw"]["max_read_ratio"]:
                failures.append(
                    f"O-RAW-T1: read ratio {ratio:.2f}x > {th['raw']['max_read_ratio']:.2f}x"
                )
            rows.append(("O-RAW-T1", ratio, th["raw"]["max_read_ratio"], cand.get("rss_peak_mib"), th["raw"]["max_vmhwm_mib_t1"], cand.get("wall_median_s")))
        if cand.get("rss_peak_mib", 0) > th["raw"]["max_vmhwm_mib_t1"]:
            failures.append(
                f"O-RAW-T1: VmHWM {cand.get('rss_peak_mib')} MiB > {th['raw']['max_vmhwm_mib_t1']} MiB"
            )

        # E01 one thread: counters + identity.
        walls_e01 = {name: [] for _, name in candidates}
        last_e01 = {}
        e01_rounds = 1 if not a.strict else 2
        for _round in range(e01_rounds):
            for binary, name in candidates:
                result = bench(
                    binary,
                    e01,
                    ["--mode", "raw", "--no-fs", "--threads", "1"],
                    os.path.join(workdir, "e01", name),
                    E01_SHA,
                    1,
                    f"O-E01-T1 {name}",
                )
                walls_e01[name].append(result["wall_median_s"])
                last_e01[name] = result
        cand = last_e01["candidate"]
        check_digest(
            "O-E01-T1",
            cand,
            th["e01"]["expected_files"],
            th["e01"]["expected_digest"],
            failures,
            notes,
        )
        c = count(
            a.lazare, e01, th["e01"]["logical_bytes"], ["--mode", "raw", "--no-fs", "--threads", "1"], E01_SHA
        )
        if c.get("status") == "OK":
            if c.get("rc") != 0:
                failures.append(
                    f"O-E01-T1: counted run exited {c.get('rc')}: {c.get('stderr_tail')}"
                )
            container_ratio = c.get("read_bytes", 0) / float(th["e01"]["container_bytes"])
            if container_ratio > th["e01"]["max_container_read_ratio"]:
                failures.append(
                    f"O-E01-T1: container read ratio {container_ratio:.2f}x > "
                    f"{th['e01']['max_container_read_ratio']:.2f}x"
                )
            rows.append(("O-E01-T1", container_ratio, th["e01"]["max_container_read_ratio"], cand.get("rss_peak_mib"), th["e01"]["max_vmhwm_mib_t1"], cand.get("wall_median_s")))
        if cand.get("rss_peak_mib", 0) > th["e01"]["max_vmhwm_mib_t1"]:
            failures.append(
                f"O-E01-T1: VmHWM {cand.get('rss_peak_mib')} MiB > {th['e01']['max_vmhwm_mib_t1']} MiB"
            )

        # E01 two threads: identity and memory only.
        cand2 = bench(
            a.lazare,
            e01,
            ["--mode", "raw", "--no-fs", "--threads", "2"],
            os.path.join(workdir, "e01t2"),
            E01_SHA,
            1,
            "O-E01-T2 candidate",
        )
        check_digest(
            "O-E01-T2",
            cand2,
            th["e01"]["expected_files"],
            th["e01"]["expected_digest"],
            failures,
            notes,
        )
        if cand2.get("rss_peak_mib", 0) > th["e01"]["max_vmhwm_mib_t2"]:
            failures.append(
                f"O-E01-T2: VmHWM {cand2.get('rss_peak_mib')} MiB > {th['e01']['max_vmhwm_mib_t2']} MiB"
            )

        # Advisory / strict wall ratios against the interleaved baseline.
        if a.baseline_binary:
            for label, wall_map, key in (
                ("O-RAW-T1", walls, "raw_speedup_min"),
                ("O-E01-T1", walls_e01, "e01_speedup_min"),
            ):
                base = statistics.median(wall_map["baseline"])
                cand_wall = statistics.median(wall_map["candidate"])
                speedup = base / cand_wall if cand_wall else None
                mode = "GATE" if a.strict else "advisory"
                print(
                    f"{label}: wall speed-up {fmt(speedup)}x vs parent "
                    f"(baseline {fmt(base, 3)}s, candidate {fmt(cand_wall, 3)}s; {mode})"
                )
                if a.strict and speedup is not None and speedup < th["wall"][key]:
                    failures.append(
                        f"{label}: speed-up {speedup:.2f}x < {th['wall'][key]:.2f}x (strict)"
                    )

    # ---- report ----------------------------------------------------------
    print("\nscenario        read ratio   limit    VmHWM MiB   limit    wall s")
    for name, ratio, limit, rss, rss_limit, wall in rows:
        print(
            f"{name:<15} {fmt(ratio, 2):>9}x {fmt(limit, 2):>7}x "
            f"{fmt(rss, 1):>9} {fmt(rss_limit, 1):>8} {fmt(wall, 3):>9}"
        )
    for note in notes:
        print(f"NOTE: {note}")
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}")
        print("PERF GATE: FAIL")
        return 1
    print("PERF GATE: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
