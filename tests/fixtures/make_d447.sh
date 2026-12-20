#!/bin/sh
# D-447: an E01 written by libewf's ewfacquire (20140814, Debian ewf-tools),
# for the stored-hash check against a third-party writer. 128 KiB of text,
# best compression, MD5 and SHA-1 stored.
set -eu
python3 -c "
import sys
out = b''
i = 0
while len(out) < 131072:
    out += b'lazare d447 fixture line %06d\n' % i
    i += 1
sys.stdout.buffer.write(out[:131072])" > src.raw
ewfacquire -q -t d447_ewfacquire -u -d sha1 -c best -f encase6 \
    -C 2026-D447 -E 1 -e Lazare -D fixture -N none src.raw
rm src.raw
