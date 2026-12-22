#!/usr/bin/env python3
"""Interleaved A/B benchmark and identity oracle for two Lazare binaries (C.8).

usage: ab_bench.py --a BIN_A --b BIN_B --image IMG --outroot DIR [--reps N]
                   [--label L] [--jsonl FILE] -- <scan args>
       ab_bench.py --a BIN_A --b BIN_B --image IMG --outroot DIR --matrix
                   [--exceptions FILE]

In benchmark mode the two binaries run back to back, the order alternating
(ABBA...), so drift in machine state hits both equally.  Per run it records
wall, child CPU, peak VmHWM, exit code, a tree digest (relative name +
SHA-256) and the JSON report with timing/path keys stripped.

With --matrix it runs the H-59 option set (threads 2, --sync none) once per
binary and compares the digest, file count, exit code, leftover temporaries
and the stripped report.  A differing row must be named in
identity-exceptions.toml with a reason, otherwise the command exits 1.  Each
run must also finish (exit 0, or 3 with warnings) unless its exception lists
the code in `allowed_rc`; the exit codes are printed per row (D-569).
"""
import argparse
import hashlib
import json
import os
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

TIMING_KEYS = {
    "argv", "output_dir", "image", "path", "tool_info", "started_at_unix",
    "modified_unix", "modified_unix_after", "elapsed_secs", "elapsed_seconds",
    "elapsed", "duration_secs", "duration", "throughput_mib_s",
    "throughput_mbps", "mib_per_sec", "started_at", "finished_at", "timestamp",
    "scan_secs", "wall_secs", "phase_secs", "timings", "scan_throughput",
    "bytes_per_sec",
}

BASE = ["--mode", "raw", "--no-fs", "--threads", "2", "--sync", "none"]
MATRIX = [
    ("default", []),
    ("decode", ["--validate", "decode"]),
    ("repair", ["--repair"]),
    ("decode+repair", ["--validate", "decode", "--repair"]),
    ("fragment-recovery", ["--recover", "fragments"]),
    ("complete-only", ["--complete-only"]),
    ("verified-only", ["--verified-only"]),
    ("dedupe", ["--dedupe-hashes"]),
    ("types-jpeg", ["--types", "jpeg"]),
    ("types-png", ["--types", "png"]),
    ("types-pdf", ["--types", "pdf"]),
    ("types-jpg-png", ["--types", "jpg,png"]),
    ("types-jpg-pdf", ["--types", "jpg,pdf"]),
    ("types-png-pdf", ["--types", "png,pdf"]),
    ("min-score-0", ["--min-score", "0"]),
    ("max-size-64k", ["--max-size", "64k"]),
    ("max-size-200k", ["--max-size", "200k"]),
    ("max-size-1m", ["--max-size", "1m"]),
    ("max-truncated-size-1m", ["--max-truncated-size", "1m"]),
    ("pdf-eof-first", ["--pdf-eof", "first"]),
    ("keep-nested", ["--keep-nested"]),
    ("chunk-1m", ["--chunk-size", "1M"]),
    ("max-work-per-candidate-1m", ["--max-work-per-candidate", "1M"]),
    ("max-memory-16m", ["--max-memory", "16M"]),
]


def sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for blk in iter(lambda: fh.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def tree(root):
    ents = []
    for dp, _dn, fns in os.walk(root):
        for name in fns:
            path = os.path.join(dp, name)
            ents.append((os.path.relpath(path, root), sha(path)))
    ents.sort()
    h = hashlib.sha256()
    for rel, digest in ents:
        h.update(f"{rel}\0{digest}\n".encode())
    return h.hexdigest(), len(ents)


def strip(value):
    if isinstance(value, dict):
        return {
            key: strip(item)
            for key, item in value.items()
            if key not in TIMING_KEYS
            and not key.endswith("_secs")
            and not key.endswith("_seconds")
            and not key.endswith("_ms")
        }
    if isinstance(value, list):
        return [strip(item) for item in value]
    return value


def vmhwm(pid):
    try:
        with open(f"/proc/{pid}/status") as fh:
            for line in fh:
                if line.startswith("VmHWM"):
                    return int(line.split()[1])
    except OSError:
        pass
    return 0


def run(binary, image, args, outroot, tag):
    work = os.path.join(outroot, f"w-{tag}")
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    out, rep = os.path.join(work, "out"), os.path.join(work, "rep.json")
    cmd = [binary, "scan", image, "-o", out, "--quiet", "--json-report", rep] + args
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    t0 = time.monotonic()
    # D-569: stderr goes to a file, not a pipe nobody drains while polling;
    # a child that wrote more than the pipe buffer blocked forever.
    with tempfile.TemporaryFile() as err_file:
        proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=err_file)
        peak = 0
        while proc.poll() is None:
            peak = max(peak, vmhwm(proc.pid))
            time.sleep(0.005)
        wall = time.monotonic() - t0
        peak = max(peak, vmhwm(proc.pid))
        err_file.seek(0)
        err = err_file.read().decode(errors="replace")
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
    digest, files = tree(out) if os.path.isdir(out) else ("-", 0)
    report = {}
    if os.path.exists(rep):
        with open(rep) as fh:
            report = json.load(fh)
    leftovers = [
        name
        for _dp, _dirs, names in os.walk(work)
        for name in names
        if name.endswith((".tmp", ".part")) or name.startswith(".tmp")
    ]
    shutil.rmtree(work, ignore_errors=True)
    return {
        "wall": wall,
        "cpu": cpu,
        "rss_mib": peak / 1024.0,
        "rc": proc.returncode,
        "digest": digest,
        "files": files,
        "report": strip(report),
        "bytes_scanned": report.get("bytes_scanned"),
        "stderr_tail": err.strip().splitlines()[-1:],
        "leftovers": leftovers,
    }


def report_diff(left, right):
    keys = sorted(set(left) | set(right))
    return [key for key in keys if left.get(key) != right.get(key)]


# D-569: a scan that finished. 3 is "finished with warnings", which budget
# rows such as max-memory-16m reach; 1, 2, 4 or a signal never count.
COMPLETED_RC = (0, 3)


def rc_failures(runs, allowed):
    """Runs whose exit code is not a completed scan (or an allowed code)."""
    return [
        f"{key} exited {run['rc']}"
        for key, run in sorted(runs.items())
        if run["rc"] not in COMPLETED_RC and run["rc"] not in allowed
    ]


def compare(run_a, run_b):
    diffs = []
    if run_a["rc"] != run_b["rc"]:
        diffs.append(f"rc {run_a['rc']} != {run_b['rc']}")
    if run_a["files"] != run_b["files"]:
        diffs.append(f"files {run_a['files']} != {run_b['files']}")
    if run_a["digest"] != run_b["digest"]:
        diffs.append(f"digest {run_a['digest'][:12]} != {run_b['digest'][:12]}")
    if run_a["leftovers"] or run_b["leftovers"]:
        diffs.append(
            f"leftovers {len(run_a['leftovers'])} != {len(run_b['leftovers'])}"
        )
    changed = report_diff(run_a["report"], run_b["report"])
    if changed:
        diffs.append("report keys: " + ", ".join(changed))
    return diffs


def load_exceptions(path):
    try:
        import tomllib
    except ImportError:
        return {}
    if not os.path.exists(path):
        return {}
    with open(path, "rb") as fh:
        data = tomllib.load(fh)
    return {
        row["row"]: {"reason": row.get("reason", ""), "rc": set(row.get("allowed_rc", []))}
        for row in data.get("exception", [])
        if "row" in row
    }


def matrix(a, args):
    out = os.path.join(a.outroot, "matrix")
    os.makedirs(out, exist_ok=True)
    exceptions = load_exceptions(
        a.exceptions
        or os.path.join(os.path.dirname(os.path.abspath(__file__)), "identity-exceptions.toml")
    )
    rows = []
    failed = False
    for index, (name, extra) in enumerate(MATRIX):
        row_args = BASE + extra
        first, second = ("A", "B") if index % 2 == 0 else ("B", "A")
        bins = {"A": a.a, "B": a.b}
        runs = {}
        for key in (first, second):
            runs[key] = run(
                bins[key], a.image, row_args, os.path.join(out, f"{index:02d}-{name}"), f"{key}{index}"
            )
        diffs = compare(runs["A"], runs["B"])
        exception = exceptions.get(name, {"reason": "", "rc": set()})
        # D-569: identical failures are not identical output. A run that did
        # not finish fails the row unless its exception names that exit code.
        bad_rc = rc_failures(runs, exception["rc"])
        if bad_rc:
            status = "FAILED"
            note = "; ".join(bad_rc + diffs)
            failed = True
        elif diffs and name in exceptions:
            status = "exception"
            note = exception["reason"]
        elif diffs:
            status = "DIFF"
            note = "; ".join(diffs)
            failed = True
        else:
            status = "identical"
            note = ""
        row = {
            "row": name,
            "status": status,
            "a_files": runs["A"]["files"],
            "b_files": runs["B"]["files"],
            "a_digest": runs["A"]["digest"][:12],
            "b_digest": runs["B"]["digest"][:12],
            "a_rc": runs["A"]["rc"],
            "b_rc": runs["B"]["rc"],
            "diff": note,
        }
        rows.append(row)
        print(
            f"{name:28s} {status:9s} A {runs['A']['files']:4d}/{runs['A']['rc']} "
            f"B {runs['B']['files']:4d}/{runs['B']['rc']} {note}",
            file=sys.stderr,
        )
    if a.jsonl:
        with open(a.jsonl, "w") as fh:
            for row in rows:
                fh.write(json.dumps(row) + "\n")
    print(
        json.dumps(
            {
                "rows": len(rows),
                "identical": sum(row["status"] == "identical" for row in rows),
                "exceptions": sum(row["status"] == "exception" for row in rows),
                "diff": sum(row["status"] == "DIFF" for row in rows),
                "rc_failed": sum(row["status"] == "FAILED" for row in rows),
                "failed": failed,
                "results": rows,
            }
        )
    )
    return 1 if failed else 0


def benchmark(a, args):
    os.makedirs(a.outroot, exist_ok=True)
    runs = {"A": [], "B": []}
    bins = {"A": a.a, "B": a.b}
    for rep in range(a.reps):
        order = ["A", "B"] if rep % 2 == 0 else ["B", "A"]
        for key in order:
            result = run(bins[key], a.image, args, a.outroot, f"{key}{rep}")
            runs[key].append(result)
            if a.jsonl:
                with open(a.jsonl, "a") as fh:
                    fh.write(
                        json.dumps(
                            dict(
                                label=a.label,
                                bin=key,
                                rep=rep,
                                args=args,
                                **{
                                    field: result[field]
                                    for field in ("wall", "cpu", "rss_mib", "rc", "digest", "files")
                                },
                            )
                        )
                        + "\n"
                    )
    res = {}
    for key in "AB":
        rs = runs[key]
        reports = {json.dumps(r["report"], sort_keys=True) for r in rs}
        res[key] = dict(
            wall_med=round(statistics.median(r["wall"] for r in rs), 3),
            wall_min=round(min(r["wall"] for r in rs), 3),
            wall_max=round(max(r["wall"] for r in rs), 3),
            cpu_med=round(statistics.median(r["cpu"] for r in rs), 3),
            rss_max=round(max(r["rss_mib"] for r in rs), 1),
            rc=sorted({r["rc"] for r in rs}),
            files=sorted({r["files"] for r in rs}),
            digests=sorted({r["digest"][:12] for r in rs}),
            n_reports=len(reports),
            leftovers=sum(len(r["leftovers"]) for r in rs),
            bytes_scanned=sorted({r["bytes_scanned"] for r in rs}, key=str),
        )
    ratios = [ra["wall"] / rb["wall"] for ra, rb in zip(runs["A"], runs["B"])]
    out = dict(
        label=a.label,
        args=args,
        reps=a.reps,
        A=res["A"],
        B=res["B"],
        speedup_A_over_B_med=round(statistics.median(ratios), 2),
        speedup_min=round(min(ratios), 2),
        speedup_max=round(max(ratios), 2),
        same_report=(
            json.dumps(runs["A"][0]["report"], sort_keys=True)
            == json.dumps(runs["B"][0]["report"], sort_keys=True)
        ),
        same_digest=runs["A"][0]["digest"] == runs["B"][0]["digest"],
    )
    print(json.dumps(out))
    for key in "AB":
        with open(
            os.path.join(a.outroot, f"report-{a.label or 'x'}-{key}.json"), "w"
        ) as fh:
            json.dump(runs[key][0]["report"], fh, indent=1, sort_keys=True)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--a", required=True)
    ap.add_argument("--b", required=True)
    ap.add_argument("--image", required=True)
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--outroot", required=True)
    ap.add_argument("--label", default="")
    ap.add_argument("--jsonl", default=None)
    ap.add_argument("--matrix", action="store_true")
    ap.add_argument("--exceptions", default=None)
    ap.add_argument("rest", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    args = [x for x in a.rest if x != "--"]
    if a.matrix:
        return matrix(a, args)
    benchmark(a, args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
