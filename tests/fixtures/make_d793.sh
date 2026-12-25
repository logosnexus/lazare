#!/bin/sh
# D-793: the two EWF layouts that keep the chunks inside the table section,
# written by libewf's ewfacquire (20140816, Debian ewf-tools). 128 KiB of
# text, best compression, MD5 stored; `ewfverify` reports SUCCESS for both.
set -eu
python3 -c "
import sys
out = b''
i = 0
while len(out) < 131072:
    out += b'lazare d793 fixture line %06d\n' % i
    i += 1
sys.stdout.buffer.write(out[:131072])" > src.raw
for layout in ewf smart; do
    ewfacquire -q -t "d793_ewfacquire_$layout" -u -c best -f "$layout" \
        -C 2026-D793 -E 1 -e Lazare -D fixture -N none src.raw
done
rm src.raw
