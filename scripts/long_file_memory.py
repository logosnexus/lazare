#!/usr/bin/env python3
"""Carve one long file and check the peak memory of the scan (D-818).

usage: long_file_memory.py LAZARE

The image holds a 160 MiB ZIP archive, and the scan may read 192 MiB behind a
header. A build that keeps its carve buffer in one place needs little more than
those 192 MiB. One whose allocator copies the buffer while it grows holds 128
and 192 MiB together, plus the smaller blocks that it has not given back yet.
CI runs this on the static Linux build, the only one with such an allocator.
"""

from __future__ import annotations

import hashlib
import os
import random
import struct
import subprocess
import sys
import tempfile
import zlib
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from child_wait import exit_code, wait4_deadline  # noqa: E402

MIB = 1 << 20
FILE_MIB = 160
MAX_SIZE_MIB = 192
LIMIT_MIB = 288
TIMEOUT_SECONDS = 300


def write_archive(out, mib: int):
    """Append a ZIP archive with one stored member; the archive's SHA-256."""
    block = random.Random(818).randbytes(MIB)
    crc = 0
    for _ in range(mib):
        crc = zlib.crc32(block, crc)
    name, size = b"long.bin", mib * MIB
    fields = struct.pack("<HHHHHIIIHH", 20, 0, 0, 0, 0x5A21, crc, size, size, len(name), 0)
    local = b"PK\3\4" + fields + name
    central = b"PK\1\2" + struct.pack("<H", 20) + fields + struct.pack("<HHHII", 0, 0, 0, 0, 0) + name
    end = b"PK\5\6" + struct.pack("<HHHHIIH", 0, 0, 1, 1, len(central), len(local) + size, 0)
    digest = hashlib.sha256()
    for part in (local, *([block] * mib), central, end):
        out.write(part)
        digest.update(part)
    return digest.hexdigest()


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    lazare = os.path.abspath(sys.argv[1])
    with tempfile.TemporaryDirectory(prefix="lazare-long-file-") as tmp:
        image, output = Path(tmp) / "long.raw", Path(tmp) / "out"
        with open(image, "wb") as out:
            out.seek(MIB)
            want = write_archive(out, FILE_MIB)
            out.truncate((MAX_SIZE_MIB + 16) * MIB)
        child = subprocess.Popen(
            [lazare, "scan", str(image), "-o", str(output), "--mode", "raw", "--no-fs", "--quiet"]
            + ["--types", "zip", "--max-size", f"{MAX_SIZE_MIB}M", "--threads", "2"]
        )
        status, usage, timed_out = wait4_deadline(child.pid, TIMEOUT_SECONDS)
        child.returncode = exit_code(status)
        found = [hashlib.sha256(p.read_bytes()).hexdigest() for p in output.rglob("*.zip")]
    peak = usage.ru_maxrss / (MIB if sys.platform == "darwin" else 1024)
    print(f"peak memory {peak:.0f} MiB, limit {LIMIT_MIB} MiB, exit code {child.returncode}")
    if timed_out or child.returncode != 0:
        print("FAIL: the scan did not finish", file=sys.stderr)
    elif found != [want]:
        print(f"FAIL: expected the archive {want}, got {found}", file=sys.stderr)
    elif peak > LIMIT_MIB:
        print("FAIL: the scan needed too much memory", file=sys.stderr)
    else:
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
