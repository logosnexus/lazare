#!/usr/bin/env bash
# Build the ext2/ext3/ext4 test volumes in tests/fixtures/ext4/ (D-370).
#
# The volumes are made by mke2fs and written, and their files deleted, by the
# Linux kernel through a loop mount, so the on-disk state is what a real system
# leaves behind (the kernel clears a deleted file's extents; only the journal
# keeps them).  Needs root, losetup/mount, e2fsprogs >= 1.46 and Python 3.
# Each volume is stored gzipped beside two oracle files written here:
#   NAME.free     free blocks from dumpe2fs, one "first last" pair per line
#   NAME.deleted  "sha256 size name" of every file deleted while mounted
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
out="$here/tests/fixtures/ext4"
work=$(mktemp -d)
mnt="$work/mnt"
mkdir -p "$out" "$mnt" "$work/payload"
trap 'umount "$mnt" 2>/dev/null || true; rm -rf "$work"' EXIT
python3 "$here/scripts/ext4_fixture_payloads.py" "$work/payload" >/dev/null
export E2FSPROGS_FAKE_TIME=1797724800 # 2026-12-20T00:00:00Z
uuid=6c617a61-7265-4e00-8000-000000000370

# Write frag.png one 4 KiB step at a time, growing a spacer file after each
# step and syncing both, so its blocks alternate with the spacer's and the
# file has more than four extents (an extent tree of depth 1 on ext4).
write_fragmented() {
    python3 - "$work/payload/frag.png" "$mnt/frag.png" "$mnt/spacer" <<'PY'
import os, sys
src, dst, spacer = sys.argv[1:4]
data = open(src, "rb").read()
with open(dst, "wb") as f, open(spacer, "ab") as s:
    for i in range(0, len(data), 4096):
        f.write(data[i:i + 4096]); f.flush(); os.fsync(f.fileno())
        s.write(bytes(4096)); s.flush(); os.fsync(s.fileno())
PY
}

oracles() {
    local name=$1 image=$2
    dumpe2fs "$image" 2>/dev/null | python3 -c '
import re, sys
for line in sys.stdin:
    m = re.match(r"\s+Free blocks: (.*)", line)
    if not m or not m.group(1).strip():
        continue
    for part in m.group(1).split(","):
        a, _, b = part.strip().partition("-")
        first = int(a); last = int(b) if b else first
        print(first, last)
' >"$out/$name.free"
    gzip -n -9 -c "$image" >"$out/$name.img.gz"
}

deleted_line() { # payload name, name on the volume
    printf '%s %s %s\n' "$(sha256sum "$work/payload/$1" | cut -d' ' -f1)" \
        "$(stat -c %s "$work/payload/$1")" "$2"
}

# Write the payloads, delete them and record what was deleted.
# With "light", only small.png is written and deleted.
populate_and_delete() {
    local name=$1 fragment=$2
    mkdir "$mnt/sub"
    cp "$work/payload/keep.png" "$mnt/keep.png"
    sync
    if [[ $fragment == light ]]; then
        cp "$work/payload/small.png" "$mnt/sub/small.png"
        sync
        rm "$mnt/sub/small.png"
        sync
        deleted_line small.png small.png >"$out/$name.deleted"
        return
    fi
    if [[ $fragment == yes ]]; then
        write_fragmented
    else
        cp "$work/payload/frag.png" "$mnt/frag.png"
    fi
    cp "$work/payload/small.png" "$mnt/small.png"
    cp "$work/payload/photo.png" "$mnt/sub/photo.png"
    cp "$work/payload/archive.zip" "$mnt/archive.zip"
    sync
    filefrag "$mnt/frag.png" >&2
    rm "$mnt/frag.png" "$mnt/small.png" "$mnt/sub/photo.png" "$mnt/archive.zip"
    sync
    {
        deleted_line frag.png frag.png
        deleted_line small.png small.png
        deleted_line photo.png photo.png
        deleted_line archive.zip archive.zip
    } >"$out/$name.deleted"
}

kernel_volume() { # name, size, mke2fs args..., then "--" and yes, no or light
    local name=$1 size=$2
    shift 2
    local args=() fragment=no
    while [[ $1 != -- ]]; do args+=("$1"); shift; done
    fragment=$2
    local image="$work/$name.img"
    truncate -s "$size" "$image"
    mke2fs -q -F -U "$uuid" -E hash_seed="$uuid" -L "$name" "${args[@]}" "$image"
    mount -o loop "$image" "$mnt"
    populate_and_delete "$name" "$fragment"
    umount "$mnt"
    oracles "$name" "$image"
}

kernel_volume ext4_kernel 12M -t ext4 -b 4096 -- yes
kernel_volume ext4_1k_metabg 8M -t ext4 -b 1024 -O meta_bg,^resize_inode -- light
kernel_volume ext3_kernel 8M -t ext3 -b 1024 -- yes
kernel_volume ext2_kernel 4M -t ext2 -b 1024 -- yes
kernel_volume ext4_bigalloc 16M -t ext4 -b 4096 -O bigalloc -C 16384 -- light
kernel_volume ext4_uninit 32M -t ext4 -b 4096 -g 2048 -E lazy_itable_init=1 -- light

# Volumes whose files debugfs wrote and removed: unlike the kernel, debugfs
# leaves a removed file's block map in its inode (as older kernels did on
# ext2), which is the case recovery reads from the current inode tables.
debugfs_volume() { # name, size, mke2fs args...
    local name=$1 size=$2
    shift 2
    local image="$work/$name.img"
    truncate -s "$size" "$image"
    mke2fs -q -F -U "$uuid" -E hash_seed="$uuid" -L "$name" "$@" "$image"
    debugfs -w "$image" >/dev/null <<DEBUGFS
write $work/payload/keep.png keep.png
mkdir sub
write $work/payload/photo.png sub/photo.png
write $work/payload/small.png small.png
rm sub/photo.png
rm small.png
DEBUGFS
    {
        deleted_line photo.png photo.png
        deleted_line small.png small.png
    } >"$out/$name.deleted"
    oracles "$name" "$image"
}

debugfs_volume ext2_debugfs 2M -t ext2 -b 1024
debugfs_volume ext4_debugfs 4M -t ext4 -b 4096 -O ^has_journal
# Entries without a file type (classic ext2), and 64 KiB blocks, whose
# directory blocks end with a record length of 0xFFFF.
debugfs_volume ext2_nofiletype 2M -t ext2 -b 1024 -O ^filetype
debugfs_volume ext4_64k 16M -t ext4 -b 65536 -O ^has_journal
# meta_bg with several groups of 2048 1 KiB blocks, so the backup superblock
# of group 1 and the meta_bg descriptor placement are read together.
debugfs_volume ext4_1k_metabg4 8M -t ext4 -b 1024 -g 2048 -O meta_bg,^resize_inode
# bigalloc with 1 KiB blocks: 16 blocks to a cluster, and the first data
# block is block 1, so clusters do not start on a multiple of 16 blocks.
debugfs_volume ext4_1k_bigalloc 16M -t ext4 -b 1024 -O bigalloc -C 16384

# A journal with jbd2 checksum v2 (the kernel now writes v3), written by
# debugfs's journal writer: one committed transaction, not yet replayed,
# that copies a pattern into block 1500, a free block. The free oracle is
# the volume's own: the block stays free once replayed.
image="$work/ext4_jcsum2.img"
truncate -s 8M "$image"
mke2fs -q -F -U "$uuid" -E hash_seed="$uuid" -L ext4_jcsum2 -t ext4 -b 4096 "$image"
python3 -c 'import sys; sys.stdout.buffer.write(bytes(range(256)) * 16)' >"$work/pattern.bin"
debugfs -w "$image" >/dev/null <<DEBUGFS
jo -c -v 2
jw -b 1500 $work/pattern.bin
jc
DEBUGFS
# debugfs stamps the commit block with the real time; set it to the fixed
# clock and seal the block again, so the image repeats.
python3 - "$image" "$(debugfs -R "bmap <8> 0" "$image" 2>/dev/null)" \
    "$(debugfs -R "bmap <8> 3" "$image" 2>/dev/null)" <<'PY'
import struct, sys
def crc32c(crc, data):
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ 0x82F63B78 if crc & 1 else crc >> 1
    return crc
path, jsb_at, commit_at = sys.argv[1], int(sys.argv[2]) * 4096, int(sys.argv[3]) * 4096
img = bytearray(open(path, "rb").read())
assert struct.unpack(">II", img[commit_at:commit_at + 8]) == (0xC03B3998, 2)
seed = crc32c(0xFFFFFFFF, img[jsb_at + 0x30:jsb_at + 0x40])
img[commit_at + 48:commit_at + 60] = struct.pack(">QI", 1797724800, 0)
img[commit_at + 16:commit_at + 20] = bytes(4)
sum_ = crc32c(seed, img[commit_at:commit_at + 4096])
img[commit_at + 16:commit_at + 20] = struct.pack(">I", sum_)
open(path, "wb").write(img)
PY
oracles ext4_jcsum2 "$image"
: >"$out/ext4_jcsum2.deleted"

# A volume whose journal is on another device, as mke2fs makes it: the
# superblock names the journal by UUID and has no journal inode. The journal
# device (a loop device over a scratch file) is not kept, and the device
# number mke2fs recorded is cleared so the image repeats.
jdev="$work/journal_dev.img"
truncate -s 4M "$jdev"
mke2fs -q -F -O journal_dev -b 4096 -U 6c617a61-7265-4e00-8000-000000000371 "$jdev"
loop=$(losetup -f --show "$jdev")
image="$work/ext4_extjournal.img"
truncate -s 8M "$image"
mke2fs -q -F -U "$uuid" -E hash_seed="$uuid" -L ext4_extjournal -t ext4 -b 4096 \
    -J device="$loop" "$image"
losetup -d "$loop"
debugfs -w -R "ssv journal_dev 0" "$image" >/dev/null
oracles ext4_extjournal "$image"
: >"$out/ext4_extjournal.deleted"

# A volume copied while still mounted: its journal holds committed blocks the
# kernel has not written back yet, so the on-disk bitmaps are out of date.
# The free oracle is taken after e2fsck has replayed the journal on a copy.
image="$work/ext4_dirty.img"
truncate -s 8M "$image"
mke2fs -q -F -U "$uuid" -E hash_seed="$uuid" -L ext4_dirty -t ext4 -b 4096 "$image"
mount -o loop,commit=1 "$image" "$mnt"
cp "$work/payload/keep.png" "$mnt/keep.png"
sync
cp "$work/payload/small.png" "$mnt/small.png"
head -c 1000000 /dev/zero >"$mnt/zeros.bin"
sync
cp "$image" "$work/dirty-copy.img"
umount "$mnt"
cp "$work/dirty-copy.img" "$work/replayed.img"
e2fsck -fy "$work/replayed.img" >/dev/null 2>&1 || true
oracles ext4_dirty "$work/replayed.img"
gzip -n -9 -c "$work/dirty-copy.img" >"$out/ext4_dirty.img.gz"
: >"$out/ext4_dirty.deleted"
ls -l "$out"
