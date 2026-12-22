#!/usr/bin/env python3
"""Build MBR-partitioned FAT32/NTFS images containing the benchmark corpus,
copy the files, delete the selected subset, and write a ground-truth manifest.

D-670: the FAT32 images are written with mtools (no mount, no root); the NTFS
images are written through a loop device and an ntfs-3g (FUSE) mount, which
needs root. The partition is attached by offset, so no udev partition node is
needed. The images are not byte-reproducible (filesystem serials and
timestamps differ per build); the golden and review checks compare carved
files against the tracked corpus hashes, which are. Only the generated image
is modified.
"""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone

ROOT = os.path.dirname(os.path.abspath(__file__))
DEFAULT_CORPUS = os.path.join(ROOT, "corpus")
DEFAULT_IMAGES = os.path.join(ROOT, "images")

# D-670: the tools each filesystem needs; root only for the NTFS loop mount.
TOOLS = {
    "fat32": ["parted", "mkfs.vfat", "mmd", "mcopy", "mdel", "mdir"],
    "ntfs": ["parted", "losetup", "mkntfs", "ntfs-3g", "mount", "umount", "sync"],
}


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def run(cmd, **kw):
    print("+", " ".join(str(c) for c in cmd))
    kw.setdefault("check", True)
    return subprocess.run(cmd, **kw)


def check_tools(filesystems):
    needed = sorted({t for fs in filesystems for t in TOOLS[fs]})
    missing = [t for t in needed if not shutil.which(t)]
    if missing:
        sys.exit(f"missing tools: {', '.join(missing)}")
    if "ntfs" in filesystems and os.geteuid() != 0:
        sys.exit("the NTFS images need root for a loop mount; run with sudo")


def partition_extent(path):
    """(start, length) in bytes of the first MBR partition of `path`."""
    with open(path, "rb") as f:
        mbr = f.read(512)
    if len(mbr) != 512 or mbr[510:512] != b"\x55\xaa":
        sys.exit(f"{path}: parted wrote no MBR")
    entry = mbr[446:462]
    start = int.from_bytes(entry[8:12], "little")
    sectors = int.from_bytes(entry[12:16], "little")
    if entry[4] == 0 or sectors == 0:
        sys.exit(f"{path}: parted wrote no partition")
    return start * 512, sectors * 512


class FatVolume:
    """A FAT32 partition written in place with mtools (no mount)."""

    def __init__(self, image, start, length):
        self.target = f"{image}@@{start}"
        self.env = dict(os.environ, MTOOLS_SKIP_CHECK="1")
        self.dirs = set()
        run(["mkfs.vfat", "-F32", "-n", "LAZAREFAT", "-h", str(start // 512),
             f"--offset={start // 512}", image, str(length // 1024)],
            stdout=subprocess.DEVNULL)

    def _mtools(self, *args):
        run(list(args), env=self.env, stdout=subprocess.DEVNULL)

    def copy(self, src, rel):
        parent = os.path.dirname(rel)
        if parent and parent not in self.dirs:
            self._mtools("mmd", "-i", self.target, "::/" + parent)
            self.dirs.add(parent)
        self._mtools("mcopy", "-m", "-i", self.target, src, "::/" + rel)

    def delete(self, rel):
        self._mtools("mdel", "-i", self.target, "::/" + rel)

    def listing(self):
        out = run(["mdir", "-/", "-b", "-i", self.target, "::/"], env=self.env,
                  capture_output=True, text=True)
        return [line.strip() for line in out.stdout.splitlines() if line.strip()]

    def close(self):
        pass

    def abort(self):
        pass


class NtfsVolume:
    """An NTFS partition on a loop device, written through ntfs-3g."""

    def __init__(self, image, start, length, images_dir):
        self.loop_dev = None
        self.mounted = False
        self.mount_dir = tempfile.mkdtemp(prefix="lazare_mnt_", dir=images_dir)
        loop = run(
            ["losetup", "-f", "--show", "--offset", str(start), "--sizelimit", str(length), image],
            capture_output=True, text=True,
        )
        self.loop_dev = loop.stdout.strip()
        if not self.loop_dev:
            self.abort()
            sys.exit("losetup did not return a device")
        try:
            run(["mkntfs", "-F", "-q", "-L", "LAZARENTFS", "-p", str(start // 512),
                 "-H", "255", "-S", "63", self.loop_dev],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            run(["mount", "-t", "ntfs-3g", self.loop_dev, self.mount_dir])
            self.mounted = True
        except BaseException:
            self.abort()
            raise

    def copy(self, src, rel):
        dst = os.path.join(self.mount_dir, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copy2(src, dst)

    def delete(self, rel):
        run(["sync"])
        os.remove(os.path.join(self.mount_dir, rel))

    def listing(self):
        run(["sync"])
        names = []
        for root, _dirs, files in os.walk(self.mount_dir):
            names.extend(os.path.relpath(os.path.join(root, n), self.mount_dir) for n in files)
        return sorted(names)

    def close(self):
        run(["sync"])
        run(["umount", self.mount_dir])
        self.mounted = False
        run(["losetup", "-d", self.loop_dev])
        self.loop_dev = None
        shutil.rmtree(self.mount_dir, ignore_errors=True)

    def abort(self):
        # Best-effort cleanup, including on failure.
        if self.mounted:
            subprocess.run(["umount", self.mount_dir], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            self.mounted = False
        if self.loop_dev:
            subprocess.run(["losetup", "-d", self.loop_dev], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            self.loop_dev = None
        shutil.rmtree(self.mount_dir, ignore_errors=True)


def make_image(path, size_mb, fs, images_dir=None):
    """Partition a fresh image and return a writer for its filesystem."""
    if os.path.exists(path):
        os.remove(path)
    with open(path, "wb") as f:
        f.truncate(size_mb * 1024 * 1024)
    end_mb = size_mb - 1
    run(["parted", "-s", path, "mklabel", "msdos"])
    fstype = "fat32" if fs == "fat32" else "ntfs"
    run(["parted", "-s", path, "mkpart", "primary", fstype, "1MiB", f"{end_mb}MiB"])
    start, length = partition_extent(path)
    if fs == "fat32":
        return FatVolume(path, start, length)
    return NtfsVolume(path, start, length, images_dir or os.path.dirname(path))


def destination(corpus_dir, rel):
    # Keep the on-disk layout realistic and deterministic.
    if rel.startswith("pdf/"):
        return os.path.join("docs", os.path.basename(rel))
    if rel.startswith("jpeg/"):
        return os.path.join("photos", os.path.basename(rel))
    return os.path.join("photos", os.path.basename(rel))


def build_one(scenario, fs, corpus_dir, manifest, images_dir, size_mb, lazare, force):
    stem = f"{scenario}_{fs}"
    image = os.path.join(images_dir, stem + ".img")
    meta_path = os.path.join(images_dir, stem + ".json")
    # D-560: the manifests are tracked and the images are not, so a manifest
    # alone is not a built image; skip only when both are present.
    if os.path.exists(meta_path) and os.path.exists(image) and not force:
        print(f"skip existing {image} (use --force to rebuild)")
        return meta_path
    if os.path.exists(image):
        os.remove(image)
    print(f"\n=== {stem} ===")
    volume = None
    try:
        volume = make_image(image, size_mb, fs, images_dir)
        files = manifest["files"]
        deleted = []
        kept = []
        for i, entry in enumerate(files):
            rel = entry["path"]
            is_deleted = scenario == "all-deleted" or (scenario == "mixed" and i % 3 != 0)
            (deleted if is_deleted else kept).append(entry)
            volume.copy(os.path.join(corpus_dir, rel), destination(corpus_dir, rel))
        for entry in deleted:
            volume.delete(destination(corpus_dir, entry["path"]))
        # Show the resulting directory tree for the log.
        for name in volume.listing():
            print("  on-image:", name)
        volume.close()
        volume = None

        meta = {
            "image": os.path.basename(image),
            # Relative to this manifest's directory, so the manifest is valid
            # in any checkout (run_benchmark.py and golden.py resolve it there).
            "image_path": os.path.relpath(image, images_dir),
            "image_size": os.path.getsize(image),
            "image_sha256": sha256(image),
            "scenario": scenario,
            "filesystem": fs,
            "partition_offset": 1024 * 1024,
            "deleted": deleted,
            "kept": kept,
            "deleted_count": len(deleted),
            "kept_count": len(kept),
            "deleted_bytes": sum(f["size"] for f in deleted),
            "kept_bytes": sum(f["size"] for f in kept),
            "corpus_manifest": os.path.relpath(
                os.path.join(corpus_dir, "manifest.json"), os.path.dirname(ROOT)
            ),
            "created_at": datetime.now(timezone.utc).isoformat(),
        }
        if lazare and os.path.exists(lazare):
            try:
                info = subprocess.run(
                    [lazare, "info", image, "--json"],
                    capture_output=True, text=True, check=True,
                )
                meta["fs_info"] = json.loads(info.stdout)["filesystem"]
            except Exception as exc:
                print(f"warning: lazare info failed: {exc}")
        with open(meta_path, "w") as f:
            json.dump(meta, f, indent=2)
        print(f"wrote {meta_path}: deleted={len(deleted)} kept={len(kept)}")
        return meta_path
    finally:
        if volume is not None:
            volume.abort()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--corpus", default=DEFAULT_CORPUS)
    ap.add_argument("--out", default=DEFAULT_IMAGES)
    ap.add_argument("--size-mb", type=int, default=64)
    ap.add_argument("--scenario", action="append", choices=["all-deleted", "mixed"])
    ap.add_argument("--fs", action="append", choices=["fat32", "ntfs"])
    ap.add_argument("--lazare", default="")
    ap.add_argument("--force", action="store_true")
    args = ap.parse_args()
    corpus_dir = os.path.abspath(args.corpus)
    images_dir = os.path.abspath(args.out)
    os.makedirs(images_dir, exist_ok=True)
    manifest_path = os.path.join(corpus_dir, "manifest.json")
    if not os.path.exists(manifest_path):
        sys.exit(f"missing {manifest_path}; run make_corpus.py first")
    with open(manifest_path) as f:
        manifest = json.load(f)
    scenarios = args.scenario or ["all-deleted", "mixed"]
    filesystems = args.fs or ["fat32", "ntfs"]
    check_tools(filesystems)
    lazare = args.lazare
    if not lazare:
        for cand in ("target/release/lazare", "target/debug/lazare"):
            p = os.path.join(os.path.dirname(ROOT), cand)
            if os.path.exists(p):
                lazare = p
                break
    for scenario in scenarios:
        for fs in filesystems:
            build_one(scenario, fs, corpus_dir, manifest, images_dir,
                      args.size_mb, lazare, args.force)
    print("\nimages:")
    for name in sorted(os.listdir(images_dir)):
        if name.endswith(".img"):
            p = os.path.join(images_dir, name)
            print(f"  {name:38} {os.path.getsize(p):>12} bytes")


if __name__ == "__main__":
    main()
