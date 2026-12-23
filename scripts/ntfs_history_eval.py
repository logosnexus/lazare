#!/usr/bin/env python3
"""Compare `--recover metadata` with `--recover ntfs-history` on images
from ntfs_history_fixture.py (D-153). Prints one JSON summary per scenario.

Usage: ntfs_history_eval.py LAZARE IMAGE_DIR WORK_DIR scenario...
"""
import argparse
import json
import os
import re
import time
import shutil
import subprocess
from pathlib import Path


def run(lazare, image, out, report, extra):
    shutil.rmtree(out, ignore_errors=True)
    cmd = [lazare, "scan", str(image), "-o", str(out), "--json-report", str(report), *extra]
    start = time.monotonic()
    p = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    _, status, usage = os.wait4(p.pid, 0)
    p.returncode = os.waitstatus_to_exitcode(status)
    wall = time.monotonic() - start
    report_json = json.loads(Path(report).read_text())
    return report_json, {"wall_s": round(wall, 2), "peak_rss_mib": round(usage.ru_maxrss / 1024, 1),
                         "metadata_ms": None}


def score(truth, rep):
    by_hash = {}
    for f in rep["files"]:
        by_hash.setdefault(f["sha256"], []).append(f)
    deleted = [t for t in truth["files"] if t["state"] == "deleted"]
    names = {t["name"]: t for t in truth["files"]}
    whole = [t["name"] for t in deleted if t["sha256"] in by_hash]
    meta = [f for f in rep["files"] if f["source"] == "metadata"]
    hist = [f for f in meta if set(f.get("metadata_notes") or []) & {
        "logfile_dealloc_image", "logfile_replayed_image", "logfile_attribute_only", "vss_snapshot_copy"}]
    wrong = []
    for f in meta:
        t = names.get(f.get("original_name"))
        if t is None:
            wrong.append({"name": f.get("original_name"), "why": "names no test file"})
        elif t["state"] == "live":
            wrong.append({"name": t["name"], "why": "live file reported as deleted"})
        elif f["sha256"] != t["sha256"] and f["validity"] in ("verified", "structural"):
            wrong.append({"name": t["name"], "why": f"{f['validity']} but wrong bytes"})
    verified_hist = [f.get("original_name") for f in hist if f["validity"] == "verified"]
    return {
        "deleted": len(deleted),
        "whole": len(whole),
        "whole_names": sorted(whole),
        "metadata_rows": len(meta),
        "history_rows": len(hist),
        "history_marked_verified": verified_hist,
        "wrong": wrong,
        "partial_or_suspect_history": sorted(
            f"{f.get('original_name')}:{f['validity']}" for f in hist if f["validity"] not in ("structural", "verified")),
        "warnings": [w["message"] for w in rep["warnings"] if w["code"].startswith("METADATA_HISTORY")],
    }


def parse_args(argv=None):
    """D-783: the command line, checked by argparse (`--help` prints usage)."""
    ap = argparse.ArgumentParser(
        description="Compare --recover metadata with --recover ntfs-history on the images "
        "ntfs_history_fixture.py writes; prints one JSON summary per scenario."
    )
    ap.add_argument("lazare", help="the lazare binary")
    ap.add_argument("image_dir", type=Path, help="directory holding SCENARIO.img and SCENARIO.json")
    ap.add_argument("work_dir", type=Path, help="directory for the scan outputs and reports")
    ap.add_argument("scenarios", nargs="+", metavar="scenario", help="scenario names to evaluate")
    return ap.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)
    lazare, images, work = args.lazare, args.image_dir, args.work_dir
    for name in args.scenarios:
        truth = json.loads((images / f"{name}.json").read_text())
        base, base_cost = run(lazare, images / f"{name}.img", work / f"{name}-base", work / f"{name}-base.json",
                               ["--recover", "metadata"])
        hist, hist_cost = run(lazare, images / f"{name}.img", work / f"{name}-hist", work / f"{name}-hist.json",
                              ["--recover", "ntfs-history"])
        b, h = score(truth, base), score(truth, hist)
        by_kind = {}
        for t in truth["files"]:
            if t["state"] != "deleted":
                continue
            key = f"log={t['log']},vss={t['in_vss']},overwritten={t['overwritten']},emptied={t.get('truncated_before_delete')}"
            row = by_kind.setdefault(key, {"files": 0, "base": 0, "history": 0})
            row["files"] += 1
            row["base"] += t["name"] in b["whole_names"]
            row["history"] += t["name"] in h["whole_names"]
        print(json.dumps({
            "scenario": name,
            "description": truth["description"],
            "base": {k: v for k, v in b.items() if k != "whole_names"} | base_cost,
            "history": {k: v for k, v in h.items() if k != "whole_names"} | hist_cost,
            "extra_whole": sorted(set(h["whole_names"]) - set(b["whole_names"])),
            "lost_by_history": sorted(set(b["whole_names"]) - set(h["whole_names"])),
            "by_case": by_kind,
        }, indent=1))


# D-570: only a run as a script evaluates; importing the module (a test, a
# notebook) must not read sys.argv.
if __name__ == "__main__":
    main()
