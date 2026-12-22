#!/usr/bin/env python3
"""X08b: 512 TiB declared ZERO extent must not size the scan plan.

The child is started under RLIMIT_AS and its peak RSS is read from wait4.
The scenario passes only when the process never dies from a signal, stays
within the RSS cap, and (with a time budget) leaves a report on disk.
"""
from __future__ import annotations

import argparse
import json
import os
import resource
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from child_wait import exit_code, wait4_deadline

SECTOR_BYTES = 512
FLAT_SECTORS = 131_072  # 64 MiB sparse backing file
ZERO_SECTORS = 1 << 40  # 512 TiB logical ZERO extent


def build_descriptor(work: Path, sectors: int) -> Path:
    base = work / "base.img"
    with base.open("wb") as handle:
        handle.truncate(FLAT_SECTORS * SECTOR_BYTES)
    desc = work / "x08b.vmdk"
    desc.write_text(
        "# Disk DescriptorFile\nversion=1\nCID=fffffffe\nparentCID=ffffffff\n"
        'createType="monolithicFlat"\n\n# Extent description\n'
        f'RW {FLAT_SECTORS} FLAT "base.img" 0\nRW {sectors} ZERO\n\n'
        "# The Disk Data Base\n#DDB\n"
    )
    return desc


def child_timeout(args: argparse.Namespace) -> float:
    """Seconds after which the child is killed (D-675): well past the limit
    the scenario checks, so a slow runner still fails on `--max-seconds`
    with its measurement, while a hang cannot block the gate."""
    if getattr(args, "kill_after", None):
        return float(args.kill_after)
    return max(60.0, 4.0 * float(args.max_seconds))


def run(lazare: Path, desc: Path, out: Path, report: Path, args: argparse.Namespace) -> tuple[int, float, float, int]:
    log_path = out.parent / "child.log"
    log_fd = os.open(log_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
    cmd = [
        str(lazare), "scan", str(desc), "-o", str(out),
        "--mode", "raw", "--no-fs", "--quiet",
        "--json-report", str(report),
        "--max-candidates", "1000",
        "--time-budget", str(args.time_budget),
    ]
    started = time.monotonic()

    def limit_child() -> None:
        limit = args.rlimit_mib * 1024 * 1024
        resource.setrlimit(resource.RLIMIT_AS, (limit, limit))
        os.dup2(log_fd, 1)
        os.dup2(log_fd, 2)

    pid = os.fork()
    if pid == 0:
        try:
            limit_child()
            os.execv(str(lazare), cmd)
        except BaseException:
            os._exit(127)
    # D-675: a hung scan is killed at the deadline and fails, instead of
    # hanging the gate.
    status, usage, timed_out = wait4_deadline(pid, child_timeout(args))
    os.close(log_fd)
    elapsed = time.monotonic() - started
    code = exit_code(status)
    if timed_out:
        print(f"killed after {elapsed:.1f} s: the scan did not finish", file=sys.stderr)
    if code not in (0, 1, 3):
        sys.stderr.write(log_path.read_text(errors="replace")[-800:])
    return code, elapsed, usage.ru_maxrss / 1024.0, int(log_path.stat().st_size)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lazare", type=Path, required=True)
    parser.add_argument("--sectors", type=int, default=ZERO_SECTORS)
    parser.add_argument("--time-budget", type=int, default=5)
    parser.add_argument("--rlimit-mib", type=int, default=1024)
    parser.add_argument("--max-rss-mib", type=int, default=128)
    parser.add_argument("--max-seconds", type=float, default=7.0)
    parser.add_argument("--kill-after", type=float, default=None,
                        help="kill a scan still running after this many seconds (default: max(60, 4 x --max-seconds))")
    args = parser.parse_args()
    lazare = args.lazare.resolve()
    if not lazare.is_file():
        parser.error(f"binary not found: {lazare}")

    with tempfile.TemporaryDirectory(prefix="lazare-x08b-") as td:
        work = Path(td)
        desc = build_descriptor(work, args.sectors)
        out = work / "out"
        report = work / "report.json"
        code, elapsed, rss_mib, log_bytes = run(lazare, desc, out, report, args)
        valid_report = report.is_file()
        if valid_report:
            try:
                json.loads(report.read_text())
            except (OSError, ValueError):
                valid_report = False
        ok = (
            code in (0, 1, 3)
            and rss_mib <= args.max_rss_mib
            and elapsed <= args.max_seconds
            and valid_report
        )
        print(
            f"X08B {'PASS' if ok else 'FAIL'} exit={code} elapsed={elapsed:.2f}s "
            f"peak_rss_mib={rss_mib:.1f} report={valid_report} "
            f"sectors={args.sectors} rlimit_mib={args.rlimit_mib} child_log_bytes={log_bytes}"
        )
        return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
