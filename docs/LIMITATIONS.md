# Limitations

Lazare is precise about what it does not do. This page lists the known limits
of the current release so that you can decide when to use another tool or
check a result by other means. Each item links to the evidence or decision
behind it where one exists.

## Filesystems and containers

- **Filesystems.** Only FAT12, FAT16, FAT32, exFAT, NTFS, ext2, ext3, ext4
  and XFS allocation metadata is read. APFS, HFS+, Btrfs and other filesystems
  are not parsed: such a volume (or one Lazare cannot parse) is scanned raw with the
  warning `FS_DETECTION_FAILED`, which includes live files. An unpartitioned
  volume is recognised as foreign only by its signature (ext2/3/4, XFS,
  Btrfs, HFS+, APFS, ReFS, ISO 9660, LUKS or BitLocker); anything else with no
  partition table is treated as raw data and gets the note
  `NO_FILESYSTEM_FOUND`.
- **ext2/3/4.** A volume with an external journal device, or whose journal
  needs replay but cannot be read, is read as last written, and the report
  says so. Encrypted files are skipped, and so are directories with inline
  data or encryption when names are gathered. The Linux kernel clears a
  deleted file's block map and size, so `--recover metadata` finds such a
  file only while the journal still holds an older copy of its inode; on ext2,
  which has no journal, kernel deletions leave nothing to read and the file
  can only be carved. A deletion made with `debugfs` keeps the map and is
  read from the inode table. Through a backup superblock, a group whose only
  descriptor is the stale backup and says the group was never used counts as
  in use, and its inode table is searched for deleted files only as far as
  that backup says it was used. A bigalloc volume whose primary superblock is lost is not read
  through a backup, since only the group sizes of volumes without clusters
  are looked for. A journal whose replay stops early (a deadline, the
  transaction limit, the read budget, or the memory it may keep for block
  copies and revoke records, 64 MiB or less under `--max-memory`, or a log
  block that the journal file's own block map does not reach or that cannot
  be read) is reported as only partly replayed,
  and block copies whose tag checksum fails are left out. When the block map
  of a deleted file stops early (a damaged, unreadable or over-limit part),
  the file ends where its map does instead of being padded with zeros to
  its declared size. The readers were
  checked against volumes made by `mke2fs` 1.47 and
  written by the Linux 6.18 kernel, with `dumpe2fs` as the free-space oracle.
- **XFS.** The log is never replayed: a volume that was not cleanly unmounted
  is read as last written to disk, with a warning, so recent allocations and
  deletions may be missing. The log's head is found as the kernel finds it,
  but the checksums of its newest records are not checked, so a last write
  torn by a crash reads as not cleanly unmounted. A volume with the metadata
  directory tree or a zoned realtime device is not read as XFS (raw carving
  still covers it). A realtime device is not read, and on a volume with a
  realtime section files recovered from freed inodes are marked unsupported,
  since their maps may name realtime blocks. An allocation
  group whose header or free-space tree fails its checks is left out of the
  free map (its space is not scanned and the report says so). The kernel
  clears a freed inode's size, so a file recovered by `--recover metadata`
  is rounded up to whole blocks until a validator finds its end. Names come
  from directory blocks; a freed name in a directory small enough to live
  inside its inode is not kept, and neither is a name in a directory that
  has since been reused. The kernel gives a group of 64 inodes back once all
  of them are free; `--recover metadata` then no longer finds the deleted
  files in it, and `--recover orphans` finds those whose inodes had reached the
  disk before. A removed entry that kept only the low 32 bits of
  its inode number gives no name when two recovered files share them, and
  on a volume whose inode numbers need more than 32 bits a name matched that
  way carries a note. A file whose block map tree was overwritten comes
  back only as far as its map survives. The readers were checked against
  volumes made by `mkfs.xfs` 6.6 (V4 and V5) and written by the Linux 6.18
  kernel, with `xfs_db freesp` as the free-space oracle.
- **Tested writers.** The FAT12/16 and exFAT readers were verified against
  `mkfs.fat`, `fsck.exfat`, `dump.exfat` and Lazare's own fixture writers, and
  NTFS against ntfs-3g volumes. NTFS, FAT32 and exFAT volumes written by
  Windows were tested as well; volumes of other writers have not been.
- **Containers.** VHDX, QCOW and QCOW2, VDI, EWF2/Ex01, Lx01, LVF/L01,
  encrypted E01, differencing VHD, a VHD without an intact footer, ESX/COWD and
  compressed streamOptimized VMDK are refused with an error, and so is any
  container on standard input. Other container formats (Parallels, QED, AFF,
  DMG) are not recognised and are read as raw data. There
  is no decryption, and no claim is made that every encrypted variant is
  detected before parsing. The dynamic VHD reader ignores the per-sector
  presence bitmap unless `--vhd-sector-bitmap honour` is given. A VMDK
  descriptor may list at most 4096 extents (8 TiB of the 2 GiB extents of a
  split image) and be at most 1 MiB long; a larger one is refused.
- **Container fixtures.** The E01 reader was checked against `ewfacquire`
  output in each of the 13 layouts it writes, and against sets of up to 11
  segments; all read back with the same SHA-256 as the source. The VHD and VMDK readers were verified with generated
  images only, not with `qemu-img` or hypervisor output.
- **E01 output.** `lazare image` writes one segment file with MD5 and SHA-1
  (`hash` and `digest` sections), without EWF2 or passwords. libewf's
  `ewfverify` accepts these files and matches both hashes, including after a
  `--resume`. FTK Imager 8.3.0.27 opens and verifies them, with the same MD5
  and SHA-1. They have not been opened in EnCase.
- **E01 input hashes.** `lazare image` (and `--hash-only`) checks the MD5 and
  SHA-1 an E01 stores in its `hash` and `digest` sections against the data it
  reads. The XML `xhash` section of EnCase 7 and later is not read, so an image
  that stores its hashes only there is reported as storing none; `lazare scan`
  does not check stored hashes.
- **Imaging resume.** `--resume` continues only a copy that Lazare itself
  interrupted, to the same output name, from its last checkpoint (every
  `--checkpoint-every` bytes, 1 GiB by default, at least every two minutes,
  and at a stop). The default check compares 16 samples of the copied part
  with the source; a change elsewhere in a source that also kept its size and
  modification time is only found with `--resume-check full`. On Unix each
  source file must also still be the same file (device and inode), so a copy
  put in its place is refused even with the same size and time. A device has
  no modification time, so only the samples and its identity guard it. The case fields of an E01
  cannot be changed on a resume. Stdin cannot be resumed.
- **E01 checksums.** A segment either stores every section checksum or none;
  one that mixes stored and empty checksums is refused.
  libewf, EnCase 6 and Lazare's own writer store all of them; an image from a
  writer that leaves some empty would not open. The original EWF layout and
  the SMART layout (`ewfacquire -f ewf` and `-f smart`) have no checksum for
  the chunk list, so chunk offsets that were swapped there are not noticed
  when the image opens; `lazare image --hash-only` compares the data with the
  stored MD5.
- **Imaging failing disks.** `lazare image` is a single pass with sector
  retries, not a data-recovery imager. Use a dedicated tool such as GNU
  ddrescue for a failing drive.

## Carving

- **Fragmentation.** By default a fragmented file is truncated, rejected or
  structurally wrong. `--recover fragments` handles two fragments, in one
  free extent, separated by filler or another file's header (and up to eight
  PNG pieces with `--fragment-max-pieces`); it is not a runlist or metadata-based
  reassembler, does not join random gaps, tries at most 32 joins per head, and
  is excluded from the published benchmark. JPEG and PNG files in more pieces
  are reassembled only by the experimental `--recover images`, and a JPEG
  result is always `suspect`. Several pieces of other types separated by other
  files' data, such as the four fragments of a large video on a busy volume,
  are out of reach by carving. `--recover metadata` reads them from the file
  system. On NTFS the run list of a deleted file names every piece, and on
  exFAT the cluster chain of a deleted file stays until another file takes its
  entries. FAT clears the chain and keeps the first cluster and the size. The
  rest of such a file is looked for behind its first cluster: as one run, then
  around the clusters in use, then also around the clusters that other deleted
  files name. Of these layouts only one that the file format confirms from the
  first byte to the last is used; without one the file counts as one run. A
  file split around clusters that nothing names, as in free space that was
  used and freed before, is not put together this way.
- **Payload decoding.** Structural validation does not render content. JPEG
  is checked for marker structure; PDF `--validate decode` checks the object
  graph, xref and page tree but does not render pages, nor read the hint
  tables of a linearized PDF, which is therefore never `verified`; SQLite
  decode checks
  the page graph, record sizes and rowid order but not row values (run
  `PRAGMA integrity_check`). A byte-aligned baseline JPEG tail swap between
  files with identical headers can still pass every implemented check; the
  measured rate is in `docs/baseline/jpeg_splice_v0.0.2.txt`.
- **Complex PDFs.** Encrypted PDFs, severely damaged PDFs or a fake `%%EOF`
  inside a stream can lead to a wrong boundary. Try `--pdf-eof first` or
  `--pdf-eof last`, or `--keep-nested`.
- **Office and database formats.** ZIP64 and multi-disk ZIP archives,
  encrypted OOXML packages, `.xlsb` as a type of its own (it is carved as
  ZIP), SQLite headers older than 3.7.0, SQLite repair and `-wal` files are
  not supported.
- **Fragment recovery by type.** It applies to every type, with a
  different proof. A ZIP, DOCX, XLSX, PPTX or RAR stitch is `verified` by the
  CRC-32 of every entry, so an archive with a bzip2 entry or compressed RAR
  data is not stitched. A SQLite stitch is `verified` by the page walk and by
  b-tree (or freelist trunk) pages on both sides of the junction; the walk does not read overflow
  payloads, freelist leaves, pointer-map pages or unused page space, so a
  database made of overflow pages is rarely stitched and bytes in those places
  are not proven. An MP4 stitch is `structural`, never `verified`, because
  nothing decodes the video: it is written only when the NAL units of video
  samples behind the junction check out, and `--verified-only` withholds it. An
  MP4 with its index first is taken to end with the last box its head reads. A
  second stitch that also passes makes the first `suspect`. An interior entry
  of a stitched archive that the carver also found stays as its own row.
- **Index-guided reassembly (`--recover index`, experimental).**
  It needs a detected volume (any filesystem Lazare reads) and looks only in
  its free space. A ZIP entry stored without compression that crosses two or more
  breaks cannot be placed (only its CRC-32 at the end could prove it); a
  deflated one can, because the inflater says where its data stops making
  sense. ZIP64 archives, a SQLite database whose page is larger than a
  cluster and a fragmented MP4 (`mvex`) are left alone. MP4 placements are
  never `verified` and a break inside a long NAL unit can be explained by
  several cuts, so MP4 results with deleted data between the pieces are often
  `suspect`, and some of those are wrong. A SQLite database whose free space
  holds another database of the same schema is often not placed, and nor is
  one with an index whose columns are descending or use a collation other
  than BINARY (index pages are placed by comparing their keys). A placed
  database whose junction lies in a cluster holding only freelist leaves or
  last pages of overflow chains is `suspect` even when its bytes are exact:
  nothing in those pages shows they belong there. The index records that
  order a database's index pages are kept up to 16 MiB (and a sixteenth of
  `--max-memory`); past that some index pages are placed with one bound
  only and the database is `suspect`. The stage
  has a wall-clock budget of 30 s per head and of `--fragment-time-limit` in all,
  counted from its own start; Ctrl-C and `--time-budget` end it within one step of
  a head. On a volume of 512 MB, 80 heads took two minutes; the time grows with the
  number of heads and with the free space, so on a large volume the limit leaves
  the later heads out. The ZIP central
  directories are searched once per volume, within the first ZIP head's
  budget: when that search runs out of time, the later heads use what it
  found and the run is marked `nondeterministic_stop: true`.
- **Archives.** Lazare does not decompress RAR data or ZIP methods
  other than stored and deflate. Only stored RAR files and stored/deflated
  ZIP entries are checked by CRC; others leave the archive `structural`.
  A ZIP archive longer than `--max-size` comes in pieces of at most that size,
  or not at all when they exceed `--max-truncated-size`; the first piece's
  note, or the warning, gives the length to raise `--max-size` to.
  RAR archives with encrypted headers, RAR 1.4 (`RE~^`) archives and
  self-extracting stubs are not carved (the archive inside an SFX is). Each
  volume of a multi-volume RAR set is carved on its own; split files are not
  checked. A RAR 2.x archive has no end-of-archive block, so it ends where its
  blocks stop; it is complete only when nothing follows or the next bytes are
  not a block, so a damaged header after it (or one cut short) leaves it
  incomplete, and in rare cases other data that looks like a block header
  makes a whole archive read as damaged. A plain ZIP that is a DOCX, XLSX or PPTX package is carved
  only as that type, so `--types zip` alone skips Office files.
- **MP4.** Frames are not decoded and MP4 has no checksum, so an MP4
  is never `verified`; fragmented MP4 (`moof`) gets no sample check. A file
  whose last box has size 0 ("to end of file") is carved to the read limit
  and reported truncated. A file with more than 65,536 top-level boxes or 256
  tracks is not called complete: the boxes past the limit are not walked and
  the tracks past it are not checked. MKV, AVI and other video
  containers are not carved, and neither are HEIF/AVIF images, which share
  the MP4 box structure.
- **Nested files.** JPEG and PNG pictures stored inside a complete carved
  PDF, ZIP, PPTX, RAR or MP4 (cover art, thumbnails) are not carved again on
  their own unless `--keep-nested` is given. That holds for a damaged PDF as
  well: its embedded pictures may be readable although the PDF is not. A
  picture that a PDF holds outside a stream object (an inline image) is
  written on its own. A file that overwrote the middle of a larger ZIP,
  Office, RAR or MP4 file is taken for a stored one when the structure around
  it is intact.
- **Repair.** Interlaced PNG, progressive or non-interleaved JPEG and
  restart-interval JPEG cannot be repaired and stay `partial`, and so do cut
  SQLite, MP4 and RAR files.
- **Custom signatures.** A `--signatures` carve is one contiguous run from
  the header to the first footer after it, or a prefix cut at `max-size`.
  Nothing inside it is parsed, so it is `structural` at best and `partial`
  without its footer, never `verified`, and fragment recovery does not apply
  to it. A definition file holds at most 64 definitions in 1 MiB; headers and
  footers are 2 to 64 bytes and `header-offset` is at most 4096.
- **Old versions in free space.** Unallocated space can hold several old
  copies of the same file. The benchmark images are freshly created, so this
  is not fully represented there.

## Metadata

- **Directory entries.** Without `--recover metadata`, Lazare does not use file names,
  sizes or paths from the directory or MFT: output files are named by sequence
  number, type and offset. With `--recover metadata`, deleted entries are read and
  reported, but never used as output paths. The layout of a FAT file, and of
  an exFAT file whose chain is gone, is an assumption and marked as one
  (`contiguous_assumed` or a `cluster_layout` check). Deleting a FAT file
  overwrites the first letter of its short name; it is shown as `_` unless a
  long name is there. The Linux driver `ntfs3` removes the name from the
  `$MFT` record of a file it deletes, so such a file comes back without one.
- **Old records in free space (`--recover orphans`).** A quick format leaves the
  old directories, `$MFT` records and XFS inodes in what is free space now. They
  can be read only where they still lead to the right clusters: the old file
  system must have begun at the same byte, and for FAT, exFAT and XFS the volume
  of today must be of the same type and laid out in the same way. `$MFT` records
  are read on a volume of any type, because each one tells its own cluster size,
  and on FAT and exFAT also in front of the first cluster.
  On FAT and exFAT the format clears the first cluster of the root directory, so
  the entries of files that lay directly in it are lost; such files can still be
  carved. A record counts only if all its clusters are free and hold one whole
  file that ends where the record says, or, for a small NTFS file, if the file
  inside the record is whole; the `METADATA` note gives the number of
  files left out for that reason. Not read are NTFS files whose runs fill more
  than one record (`$ATTRIBUTE_LIST`), XFS version 4 inodes, which do not carry
  their own number, and ext2/3/4: `mke2fs` clears the journal, and the old inode
  tables, which it may leave for the kernel to clear after the first mount, are
  not searched. An `$MFT` record in free space may be older than the last
  format, so the name and the times it gives describe the file as it was then.
- **Large volumes.** One stage of the search for deleted files reads at most
  4 GiB of metadata: the `$MFT` or the inode tables, the journal, the
  directories, the block maps. What the search holds follows `--max-memory`:
  with the default of 1 GiB, 131,072 deleted files of one volume and an NTFS
  cluster map of 256 MiB (volumes up to 8 TiB with 4 KiB clusters). What a
  limit leaves out is named in `METADATA_MFT_LIMIT`, and the run exits 3; a
  longer cluster map leaves the state of every cluster unknown
  (`allocation_state_unknown`).
- **Large deleted files.** `--recover metadata` reads one deleted file whole into
  memory, up to the smallest of `--max-size`, the memory left under
  `--max-memory` and `--max-output`; there is no streaming analyzer. A larger
  file keeps its first bytes as a `partial` row, a warning names it and the run
  exits 3. Raising `--max-size` raises the peak memory by the same amount. An
  NTFS file whose initialised size is below its size is returned with zeroes
  after that point, as the file system reads it, and is marked
  `uninitialized_tail`: those bytes were never written to the disk.
- **NTFS history (`--recover ntfs-history`).** The `$LogFile`, `$UsnJrnl` and
  Volume Shadow Copy readers follow Lazare's reading of public descriptions
  (ntfs-3g, libyal) and were tested on images that Lazare's own script builds,
  not on volumes that Windows wrote. `$LogFile` holds only the last few
  megabytes of changes, so an old deletion is usually gone from it. Only a
  record's unnamed `$DATA` is rebuilt; a file whose runs lived in extension
  records is reported without them (`attribute_list_unresolved`). A rebuilt
  record is checked against today's `$Bitmap`; a shadow-copy record is read
  with its snapshot's data and is not. Only the newest bytes of `$UsnJrnl`,
  up to the work budget, are read.
- **Metadata notes that keep exit code 0.** With `--verified-only`,
  `--recover metadata` writes no rows, because deleted metadata cannot make a
  file `verified` (`METADATA_VERIFIED_ONLY`); a deleted entry that uses a
  feature Lazare does not read is kept as a `partial` row with
  `validity_reason: unsupported` (`METADATA_UNSUPPORTED`). Both are listed in
  `warnings[]`, but neither makes the run incomplete.
- **The extent-end hint is a heuristic.** `PARTIAL_AT_EXTENT_END` fires only
  when the analyzer read the carve to the end of its free extent. A carve that
  stopped earlier for another reason, such as a PNG whose decode ended before
  `IEND`, is not flagged.

## Resources

- **Memory.** `--max-memory` covers what a scan holds: the container index,
  cache and per-reader buffers, the volume maps and the scan plan are taken
  off it first, and the rest is the working pool for discovery, carving,
  reassembly, repairs, writing and the metadata pass, which also holds the
  candidate list and the carve results. A value too small for what the image
  needs stops the scan with a message that names each part. Outside it are
  the pixels and tables of one decode check per thread (bounded by
  `--max-validator-memory`), the list of written files for the reports (a
  little over 1 KiB per file), thread stacks and allocator overhead. The
  static Linux builds keep freed blocks of up to 16 MiB for a second or longer.
  They also reserve address space up to `--max-size` in each thread that reads a
  file over 16 MiB. Where address space is limited (`ulimit -v`, strict
  overcommit), such a scan can end with an allocation error; take the glibc
  build there ([installation](INSTALL.md#1-choose-a-package)).
  Detection reads at most a quarter of `--max-memory` at a time
  (an exFAT allocation bitmap or directory counts as one read, however many
  runs of clusters it spans) and keeps at most a quarter for free-run maps and FAT tables, so a very
  large or very fragmented volume can need a larger value; it is then
  reported as not parsed. A `--resume` session file may take at most a
  quarter of the pool, and the candidates it keeps another quarter. Files
  added by fragment recovery, index-guided reassembly and custom signatures
  are charged with the other kept records after each of those stages.
- **Scale.** A split image keeps every segment file open for the whole run,
  so a set with more segments than the process may hold open fails to open.
  Carved files are written one at a time through one 64 KiB write buffer.
  The JSON report is written row by row from the list of files that the scan
  holds. The list of unreadable ranges keeps at most 1,048,577 entries
  whatever `--max-memory` is; further ranges are folded into the last one.
- **Limits and determinism.** `--max-candidates`, `--max-work-per-candidate`,
  `--max-output` and `--fragment-max-candidates` are deterministic work limits.
  `--time-budget` and `--fragment-time-limit` are wall-clock safety nets, so
  the report marks such a stop as `nondeterministic_stop: true`
  (`--fragment-time-limit` is one limit for `--recover fragments` and
  `--recover images` together, and one for `--recover index`). With the defaults
  the candidates run out first:
  1,024 took 30 s on a 26 GB image, and the time limit is 5 minutes. They were
  enough for 48 and for 153 files that looked split, in free space of small
  pieces, but only for the first 32 of 615 where the whole image was one area,
  because each file has 32 joins to try there. A stop keeps the complete files
  that were carved before it, but one that comes during the header search
  leaves none. That search is the first part of a scan (131 s of 251 s for a
  raw scan of a 26 GB image); `--save-session` keeps its result. The PNG
  chunk-CRC probes of PNG heads that look complete read up to 8 MiB each and
  have their own allowance of `--fragment-max-candidates` probes, apart from
  the join attempts, so that clean PNGs cannot use up the joins of broken ones;
  they are not counted against `--max-work-per-candidate`. All of them exit
  with code 3 and a coded warning. During `--recover metadata` the deadline and
  Ctrl-C are checked between records, directory clusters, log pages and 4 MiB
  slices of a long metadata read, not inside one step: the runs of one `$MFT`
  record, and the indexing of a USN journal already read into memory, finish
  before the stop is seen. `--max-work-per-candidate` counts the bytes each
  analyzer and validator reads, for a carve and for a deleted file that
  `--recover metadata` examines alike; the pixels a JPEG or PNG check decodes
  are bounded by `--max-validator-memory` instead.
- **Panic containment.** A panic in one candidate's analysis is contained and
  reported (`CANDIDATE_PANIC`, exit 3). This is defence in depth, not a
  substitute for parser tests and fuzzing.

## Platforms

- **Windows.** The Windows binary is built and tested in CI, and raw devices
  were tested against a simulated device. `lazare image` of a partition of a
  running Windows system in a virtual machine gave the MD5 and SHA-1 that FTK
  Imager gives; device paths and console behaviour on physical hardware have
  not been validated.
- **Same-device check.** The refusal to write outputs onto the source device
  follows partitions and stacked volumes on Linux and volume extents on
  Windows. On macOS and other Unix systems it recognises only an output on the
  very device named as the source, not on a partition of a whole-disk source.
  On Windows a volume mounted in a folder rather than at a drive letter is not
  recognised. When the layout cannot be worked out the run is not refused.
- **macOS.** There is no macOS binary, and Lazare is not built or tested on
  macOS. The source holds the code for it, so a build from source may work.
- **Signing.** The Windows binary is not code-signed, so SmartScreen may warn.
- **Performance** depends on storage, cache and CPU count. Published times come
  from small images on a 4-CPU machine with a warm cache.

## Responsibility

Lazare does not establish that a recovery is complete or that a file is
authentic. Work on a verified copy, keep the report and manifest with your
notes, and describe results with the `validity` field rather than `status`.
See [SECURITY.md](../SECURITY.md) for the scope of security reports.
