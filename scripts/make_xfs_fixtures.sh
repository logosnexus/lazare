#!/usr/bin/env bash
# Build the XFS test volumes in tests/fixtures/xfs/ (D-384).
#
# The volumes are made by mkfs.xfs and written, and their files deleted, by
# the Linux kernel through a loop mount, so the on-disk state is what a real
# system leaves behind: a deleted inode has its mode and size cleared, but its
# extent records stay in the inode.  Needs root, mount, xfsprogs >= 6.0 and
# Python 3.  Each volume is stored gzipped beside two oracle files:
#   NAME.free     free extents from xfs_db freesp -d, one "agno agbno len"
#   NAME.deleted  "sha256 size name" of every file deleted while mounted
# `make_xfs_fixtures.sh reformatted` builds only the volume that no kernel has
# to mount, and needs neither root nor a loop device.
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
out="$here/tests/fixtures/xfs"
work=$(mktemp -d)
mnt="$work/mnt"
mkdir -p "$out" "$mnt" "$work/payload"
trap 'umount "$mnt" 2>/dev/null || true; rm -rf "$work"' EXIT
python3 "$here/scripts/ext4_fixture_payloads.py" "$work/payload" >/dev/null
uuid=6c617a61-7265-4e00-8000-000000000384
# mkfs.xfs refuses volumes under 300 MiB unless it runs under the XFS test
# suite; these variables say it does, so the fixtures stay a few MiB.
export TEST_DIR=1 TEST_DEV=1 QA_CHECK_FS=1

# Write frag.png a few blocks at a time, growing a spacer file after each step
# and syncing both, so the file has many extents.
write_fragmented() { # block size
    python3 - "$work/payload/frag.png" "$mnt/frag.png" "$mnt/spacer" "$1" <<'PY'
import os, sys
src, dst, spacer, step = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
data = open(src, "rb").read()
with open(dst, "wb") as f, open(spacer, "ab") as s:
    for i in range(0, len(data), step):
        f.write(data[i:i + step]); f.flush(); os.fsync(f.fileno())
        s.write(bytes(step)); s.flush(); os.fsync(s.fileno())
PY
}

oracles() {
    local name=$1 image=$2
    xfs_db -r -c "freesp -d" "$image" | awk '$1 ~ /^[0-9]+$/ && NF == 3 { print $1, $2, $3 }' >"$out/$name.free"
    gzip -n -9 -c "$image" >"$out/$name.img.gz"
}

deleted_line() { # payload name, name on the volume
    printf '%s %s %s\n' "$(sha256sum "$work/payload/$1" | cut -d' ' -f1)" \
        "$(stat -c %s "$work/payload/$1")" "$2"
}

populate_and_delete() { # name, image, block size, fragment (no, or blocks per piece), attrs
    local name=$1 image=$2 block=$3 fragment=$4 attrs=${5:-no}
    mkdir "$mnt/sub"
    cp "$work/payload/keep.png" "$mnt/keep.png"
    # Enough names that the root directory leaves the inode for a block.
    for i in $(seq 1 40); do : >"$mnt/placeholder-with-a-long-name-$i"; done
    sync
    if [[ $fragment != no ]]; then
        write_fragmented $((block * fragment))
    else
        cp "$work/payload/frag.png" "$mnt/frag.png"
    fi
    cp "$work/payload/small.png" "$mnt/small.png"
    cp "$work/payload/photo.png" "$mnt/sub/photo.png"
    cp "$work/payload/archive.zip" "$mnt/archive.zip"
    if [[ $attrs == attrs ]]; then
        # An attribute fork beside each data fork: a short value kept in the
        # inode, and on two files a value too long for it, kept in blocks.
        python3 - "$mnt" <<'PY'
import os, sys
mnt = sys.argv[1]
for name in ("frag.png", "small.png", "sub/photo.png", "archive.zip"):
    os.setxattr(f"{mnt}/{name}", "user.tag", b"lazare")
for name in ("small.png", "archive.zip"):
    os.setxattr(f"{mnt}/{name}", "user.long", bytes(range(256)) * 12)
PY
    fi
    sync
    xfs_io -r -c "bmap" "$mnt/frag.png" | wc -l >&2
    # Remount, so the inodes reach their place on disk before the delete, as
    # they do on a system where the files lived for more than a moment; an
    # inode created and deleted before its cluster was written keeps nothing.
    umount "$mnt"
    mount -o loop "$image" "$mnt"
    rm "$mnt/frag.png" "$mnt/small.png" "$mnt/sub/photo.png" "$mnt/archive.zip"
    sync
    {
        deleted_line frag.png frag.png
        deleted_line small.png small.png
        deleted_line photo.png photo.png
        deleted_line archive.zip archive.zip
    } >"$out/$name.deleted"
}

kernel_volume() { # name, size, block size, fragment, attrs, mkfs.xfs args...
    local name=$1 size=$2 block=$3 fragment=$4 attrs=$5
    shift 5
    local image="$work/$name.img"
    truncate -s "$size" "$image"
    mkfs.xfs -q -f -L "${name:0:12}" -m uuid="$uuid" -b size="$block" "$@" "$image"
    mount -o loop "$image" "$mnt"
    populate_and_delete "$name" "$image" "$block" "$fragment" "$attrs"
    umount "$mnt"
    oracles "$name" "$image"
}

# D-828: a volume with files that mkfs.xfs formats a second time. mkfs.xfs
# copies the files in as well, from a prototype. The second run clears the
# first 128 KiB, so placeholders fill the inodes there; every file behind them
# keeps its inode. NAME.deleted lists these files.
reformatted_volume() {
    local name=xfs_reformat image="$work/xfs_reformat.img"
    local -a layout=(-b size=4096 -d agcount=2)
    local -a file=(---644 0 0)
    {
        printf 'proto\n0 0\nd--755 0 0\n'
        for i in $(seq 1 160); do echo "placeholder-$i ${file[*]} /dev/null"; done
        # Names kept in a block, and names kept in the inode of the directory.
        echo "many d--755 0 0"
        for i in $(seq 1 20); do echo "placeholder-with-a-long-name-$i ${file[*]} /dev/null"; done
        for name_of in small.png photo.png archive.zip; do
            echo "$name_of ${file[*]} $work/payload/$name_of"
        done
        printf '$\nfew d--755 0 0\nfrag.png %s %s\n$\n$\n' "${file[*]}" "$work/payload/frag.png"
    } >"$work/proto"
    truncate -s 32M "$image"
    mkfs.xfs -q -f -L old -m uuid=6c617a61-7265-4e00-8000-000000000828 "${layout[@]}" \
        -p "$work/proto" "$image"
    mkfs.xfs -q -f -L "$name" -m uuid="$uuid" "${layout[@]}" "$image"
    for name_of in small.png photo.png archive.zip frag.png; do
        deleted_line "$name_of" "$name_of"
    done >"$out/$name.deleted"
    oracles "$name" "$image"
}

reformatted_volume
if [[ ${1:-} == reformatted ]]; then
    exit
fi

kernel_volume xfs_v5 32M 4096 no no -d agcount=2
kernel_volume xfs_v5_1k 32M 1024 1 no -d agcount=2
kernel_volume xfs_frag 24M 4096 2 no -d agcount=1
# 64-bit extent counters, and an attribute fork on every deleted file.
kernel_volume xfs_nrext64 24M 4096 no attrs -d agcount=1 -i nrext64=1

# A V4 volume (no checksums, 256-byte inodes).  The kernel no longer mounts
# V4, so this one holds only what mkfs.xfs writes.
image="$work/xfs_v4.img"
truncate -s 24M "$image"
mkfs.xfs -q -f -L xfs_v4 -m crc=0,uuid="$uuid" -i size=256 "$image" 2>/dev/null
: >"$out/xfs_v4.deleted"
oracles xfs_v4 "$image"

# A volume copied while still mounted: its log is not clean.
image="$work/xfs_dirty.img"
truncate -s 24M "$image"
mkfs.xfs -q -f -L xfs_dirty -m uuid="$uuid" "$image"
mount -o loop "$image" "$mnt"
cp "$work/payload/keep.png" "$mnt/keep.png"
cp "$work/payload/photo.png" "$mnt/photo.png"
sync
cp "$image" "$work/xfs_dirty.copy"
umount "$mnt"
: >"$out/xfs_dirty.deleted"
gzip -n -9 -c "$work/xfs_dirty.copy" >"$out/xfs_dirty.img.gz"
xfs_db -r -c "freesp -d" "$image" | awk '$1 ~ /^[0-9]+$/ && NF == 3 { print $1, $2, $3 }' >"$out/xfs_dirty.free"
echo "fixtures written to $out"
