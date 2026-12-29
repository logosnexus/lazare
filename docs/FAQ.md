# Frequently asked questions

### Is it safe to run Lazare on evidence?

Lazare never opens the source for writing. Carved files go below the directory
you name with `-o`; a report, log, session or map file goes to the path you
give for it, so keep those off the evidence too. Lazare refuses any output that
is the source or on the source device. You should still work on a verified copy: hash the image
before and after the scan and keep the hashes with the report. See
[a defensible workflow](REPORTS.md#a-defensible-workflow).

### What can Lazare recover?

JPEG, PNG, PDF, Word (DOCX), Excel (XLSX), PowerPoint (PPTX), SQLite 3, MP4
(also MOV, M4V, M4A and 3GP), ZIP and RAR files. Run `lazare signatures` for
the exact signatures and validators. Other formats, such as MKV/AVI video,
audio other than M4A, 7z or gzip archives, have no built-in signature. You can
add a header/footer definition for them with `--signatures FILE` (check the
file with `lazare signatures --signatures FILE`; see the
[example](examples/signatures.toml)). Nothing parses such a carve, so it is
never `verified`.

### Why is a recovered MP4 never `verified`?

Lazare checks that every sample listed in the MP4's index lies inside its
media data and, for H.264 and H.265, that each sample is an exact run of NAL
units. It does not decode video frames, and MP4 has no checksum, so a file
with damaged picture data can pass every check. Such files stay `structural`;
a failed check makes them `suspect`. Play the file to be sure.

### Which RAR and ZIP files does Lazare verify?

Only files whose contents it can check: ZIP entries that are stored or
deflated, and RAR files that are stored (no compression). Lazare does not
decompress RAR or other ZIP methods, so archives with compressed RAR files,
bzip2/LZMA ZIP entries or encrypted entries stay `structural`. Archives whose
headers are encrypted (RAR "encrypt file names") cannot be carved at all.

### Which disk images and filesystems does it read?

Raw/dd and split raw images, EnCase E01 segment sets, VHD, VMDK, stdin and
physical devices. It reads the allocation metadata of FAT12, FAT16, FAT32,
exFAT, NTFS, ext2, ext3, ext4 and XFS inside MBR or GPT partitions; other
filesystems, such as APFS, Btrfs and HFS+, are scanned raw. The [user guide](USAGE.md#input-images-and-devices) has the details.

### How is Lazare different from PhotoRec, Foremost or Scalpel?

All four carve files by signature. Lazare adds two things: on FAT, exFAT,
NTFS, ext2/3/4 and XFS it scans only unallocated space, so live files are not recovered again,
and it validates each candidate's structure before writing it. It also writes
a JSON report with a coverage map and per-file validity. PhotoRec supports far
more file types and filesystems; Lazare focuses on fewer formats with stronger
evidence. See the [benchmark](BENCHMARK.md) for measured results.

### Why did a scan find no files on my USB stick or SD card?

In the default `auto` mode Lazare reads only free clusters. If the files you
are looking for are still allocated (not deleted), use `--mode allocated` or
`--mode raw --no-fs`. If the card was reformatted, the old files are usually in
free space and `auto` finds them; `--recover orphans` adds their names and the
files that were stored in several pieces. Also check that `--types` and
`--min-size` are not excluding what you want.

### What does exit code 3 mean?

The scan finished but did not cover everything: a region was skipped, or a
time, memory, candidate or output limit was reached. The files and the report
are written; `warnings[]` in the JSON report says what was left out. See
[exit codes](USAGE.md#exit-codes).

### A file is `complete`. Is it intact?

`complete` means the end of the file was found and its structure is intact.
Only `validity=verified` means the content passed deep checks. Run with
`--validate decode` for content-level checks and `--verified-only` to keep only
verified files. See [status and validity](REPORTS.md#status-and-validity).

### Can Lazare recover the original file names?

With `--recover metadata`, Lazare reads deleted FAT and exFAT directory entries and NTFS records,
and deleted ext2/3/4 and XFS inodes with the names left in their directories, and
reports their names, sizes and times in the JSON report. On ext3 and ext4 the
kernel clears a deleted file's block map, so the file comes back only while the
journal still holds an older copy of its inode. XFS keeps the map of a freed
inode but clears its size, so the file comes back rounded up to whole blocks
and the carver's validator trims it to the end of the file. Output files are
always named by sequence, type and offset, so a recovered name never decides
where a file is written.

### My file is `partial` and ends where the free space ends. Why?

A carve reads one run of free clusters. If the file system stored the file in
several pieces, the carve stops at the end of the first one and the report says
`PARTIAL_AT_EXTENT_END`. Run again with `--recover metadata`: for NTFS the file's run
list names every piece, and raise `--max-size` to the file's size so that it
is not clipped (a clipped file is still kept as a partial row). Fragment recovery cannot do this when
the pieces are far apart, because it only joins pieces separated by filler.

### Can it recover fragmented files?

Partly. `--recover fragments` joins a file split into two pieces when the gap
between them is filler or another file's header, and only keeps the result if
the validator proves it: JPEG, PNG, PDF, ZIP, DOCX, XLSX, PPTX, RAR and SQLite
as `verified`, MP4 as `structural` (nothing decodes the video). Random gaps are
not joined. PNG files in up to eight pieces are also chained by
`--recover fragments` with `--validate decode` and `--fragment-max-pieces N`,
each piece proven by its chunk CRCs. The experimental `--recover images`
adds JPEG files in more pieces and PNG files with other data between any
number of pieces; a JPEG result is always `suspect`. See
[fragment recovery](HOW_IT_WORKS.md#8-fragment-recovery-opt-in).

### Does it work on a live or failing disk?

Lazare can read a device directly, but analysis should be done on an image.
`lazare image` copies a device to a raw or E01 file with a map of unreadable
ranges. An interrupted copy continues with `--resume`, and `--hash-only`
checks the MD5 and SHA-1 an E01 stores. For a physically failing disk use a
dedicated imager such as GNU ddrescue first.

### How fast is it?

On the published benchmark Lazare scanned 256 MiB of images in 0.44 s in
unallocated mode. Real throughput depends on storage, cache and CPU count;
`--threads`, `--chunk-size` and the measured scenarios are described in the
[performance protocol](PERFORMANCE.md).

### Is Lazare free for commercial use?

Yes. Lazare is released under the [MIT License](../LICENSE).

### How do I report a bug or a security issue?

Open a GitHub issue with the Lazare version, platform, command and, if
possible, a small fixture or the steps to build one. For security issues,
follow [SECURITY.md](../SECURITY.md) and do not open a public issue.
