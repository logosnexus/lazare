#!/usr/bin/env python3
"""Write the deterministic payload files the ext4 fixtures are built from (D-370).

Usage: ext4_fixture_payloads.py OUT_DIR

Every file is a valid PNG or ZIP whose bytes depend only on its name, so the
fixtures can be rebuilt and their expected SHA-256 sums stay the same.
"""
import argparse
import hashlib
import io
import random
import struct
import sys
import zipfile
import zlib
from pathlib import Path


def png(seed: str, width: int, height: int) -> bytes:
    """A truecolour PNG of pseudo-random rows (so it does not compress away)."""
    rng = random.Random(seed)
    rows = b"".join(
        b"\x00" + bytes(rng.getrandbits(8) for _ in range(width * 3)) for _ in range(height)
    )

    def chunk(kind: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(kind + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(rows, 6))
        + chunk(b"IEND", b"")
    )


def zip_archive(seed: str, members: int, size: int) -> bytes:
    rng = random.Random(seed)
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_STORED) as zf:
        for index in range(members):
            info = zipfile.ZipInfo(f"member{index:02}.bin", date_time=(2026, 12, 20, 0, 0, 0))
            zf.writestr(info, bytes(rng.getrandbits(8) for _ in range(size)))
    return buf.getvalue()


PAYLOADS = {
    "keep.png": lambda: png("keep", 24, 20),
    "small.png": lambda: png("small", 32, 24),
    "photo.png": lambda: png("photo", 90, 70),
    "archive.zip": lambda: zip_archive("archive", 3, 9000),
    "frag.png": lambda: png("frag", 140, 140),
}


def main(argv=None) -> int:
    # D-783: argparse, so `--help` prints usage instead of creating a
    # directory named `--help`, and a missing OUT_DIR is an error.
    ap = argparse.ArgumentParser(
        description="Write the deterministic payload files the ext4 and XFS fixtures are built from."
    )
    ap.add_argument("out_dir", type=Path, help="directory to write the payloads into")
    out = ap.parse_args(argv).out_dir
    out.mkdir(parents=True, exist_ok=True)
    for name, make in PAYLOADS.items():
        data = make()
        (out / name).write_bytes(data)
        print(f"{hashlib.sha256(data).hexdigest()}  {name}  {len(data)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
