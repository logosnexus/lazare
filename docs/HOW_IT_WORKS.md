# How Lazare works

File carving recovers files from raw bytes, without relying on the directory
structure that once pointed to them. A classic carver searches the whole disk
for a header such as `FF D8 FF` and cuts until the matching footer. That finds
deleted files, but it also re-extracts every live file, stops at the first
fake footer and accepts any random bytes that happen to look like a header.

Lazare keeps the speed of signature carving and adds three things:

1. **Filesystem awareness.** It reads the allocation metadata of FAT, exFAT,
   NTFS, ext2/3/4 and XFS volumes and searches only the free clusters, bounding each
   candidate by the free extent it starts in.
2. **Structural validation.** Each candidate is parsed by a format-specific
   validator and scored; most accidental matches are rejected.
3. **Evidence by default.** Every decision is recorded in the report, and an
   output is published only after its SHA-256 has been verified against the
   source.

This page walks through the pipeline. The [architecture](ARCHITECTURE.md)
page maps each stage to the source code, and the
[decision records](DECISIONS.md) explain why each default was chosen.

```text
┌──────────┐   ┌─────────────┐   ┌───────────────┐   ┌────────────────┐
│  image   │──►│ container   │──►│ partitions &  │──►│  free extents  │
│ / device │   │ reader      │   │ filesystems   │   │ (coverage map) │
└──────────┘   └─────────────┘   └───────────────┘   └───────┬────────┘
                                                             ▼
┌──────────────────┐   ┌──────────────────┐   ┌──────────────────────────┐
│ SHA-256-verified │◄──│ footer selection │◄──│ parallel signature search │
│ output + reports │   │ & optional repair│   │ + validation & scoring    │
└──────────────────┘   └──────────────────┘   └──────────────────────────┘
```

## 1. Reading the source

The container layer turns raw, split raw, E01, VHD, VMDK, stdin or a device
into one logical byte range. Each reader validates its own metadata before
serving data: an E01 set must be whole and from one acquisition, VMDK extents
must stay inside the descriptor's directory, and every allocation derived from
image metadata is checked against `--max-memory` and
`--max-container-sections`. Ordinary raw images use a direct file reader, so
the published benchmark behaviour is unchanged.

## 2. Partitions, filesystems and free space

Lazare first tries a superfloppy volume at offset 0, then an MBR, then a GPT
behind a protective MBR. For each supported volume it builds the list of free
extents:

| Filesystem | Allocation source |
|---|---|
| FAT12, FAT16, FAT32 | The FAT: clusters with entry `0` are free; bad clusters are skipped. The first copy that looks like a FAT is used and every other copy is compared with it; copies that disagree leave the volume's allocation unknown. With FAT32 mirroring turned off, only the active copy is read. |
| exFAT | The allocation bitmap. |
| NTFS | `$MFT` record 6 (`$Bitmap`), found through the `$MFT` runlist with update-sequence fixups, including runs stored in `$ATTRIBUTE_LIST` extension records. |
| ext2, ext3, ext4 | The block bitmap of each block group, after the committed blocks of an internal journal are applied; a group marked `BLOCK_UNINIT` gets the bitmap the kernel would compute. |
| XFS | The free-space-by-block B+tree of each allocation group, plus the blocks on its free list; a group whose structures fail a check counts as in use. |

When sector 0 of a volume is wiped, the backup boot sector is used (FAT32
sector 6, exFAT sector 12, NTFS the last sector). An ext2/3/4 volume whose
primary superblock is unusable is read through the backup in block group 1;
XFS secondary superblocks are not used. A FAT12/16 boot sector is
accepted only when the first FAT entry holds a media descriptor; otherwise the
volume is scanned raw.

Free clusters are merged into physical extents. Gaps between partitions and
partitions without a supported filesystem are raw-scanned by default. The
result is the `regions[]` coverage map: sorted, disjoint rows that cover the
whole image, each marked `scanned` or not, so the report always shows what was
read and what was skipped.

## 3. Parallel signature search

The planned extents are split into tasks of `--chunk-size` (4 MiB by default),
each reading a few extra boundary bytes so that a header straddling two tasks
is not missed. Each task searches for the header of every enabled signature
with `memchr::memmem`; results are merged, sorted by offset and deduplicated.
With `--align`, only headers on a cluster or sector boundary are kept.

Each candidate is bounded by the **end of the extent** that contains it, so
carving unallocated space never reads into allocated data. This is the main
difference from a raw-scanning carver.

## 4. Structural validation and scoring

| Format | What is checked | Score |
|---|---|---|
| JPEG | Markers and segments in order; SOF, dimensions, SOS, entropy data, EOI; byte stuffing, restart markers, multi-scan progressive; a fake EOI inside an EXIF thumbnail is ignored. | 100 if complete; 60 if SOF and SOS are present but the file is truncated; lower if structure is missing. |
| PNG | Every chunk; IHDR first, valid bit depth and colour type, PLTE for indexed images, IDAT, IEND; CRC-32 of every chunk. | 100 minus 15 per bad CRC (at most 45); 60 if IHDR and IDAT are present but truncated. |
| PDF | Version, object headers, `/Root`, `startxref`, xref and object targets; the revision is chosen without swallowing a following `%PDF-`. | 50, plus 10 when objects are present, 20 for a valid `startxref`, 10 for `/Root` and 10 for an xref in the chosen revision. |
| DOCX, XLSX, PPTX | ZIP local entries in order (data descriptors included), then the central directory and end record; encryption, ZIP64 and methods other than stored or deflate are rejected. Word, Excel and PowerPoint are told apart by the main part in `[Content_Types].xml`. | 100 if complete, minus 15 per directory mismatch; 50 if truncated but classified. |
| ZIP | The same walk, but encrypted entries and other compression methods are accepted and left unchecked. A package that DOCX, XLSX or PPTX would take is rejected, so it is written once; EPUB, ODF and JAR archives are named in the notes. | 100 if complete, minus 15 per directory mismatch; 50 if truncated. |
| SQLite 3 | The 100-byte header (page size, versions, payload fractions, a trustworthy page count); the length is page size × page count. | 100 if complete; 60 if truncated (whole pages only). |
| MP4 | An `ftyp` box with an MP4-family brand (MP4, M4V/M4A, 3GP, QuickTime; HEIF/AVIF images are rejected), then top-level boxes by their sizes; `moov` with a movie header, its tracks (handler, codec, size). | 100 if complete; 50 if `moov` is present but the file is cut or damaged; 40 for media data without `moov`. |
| RAR | The RAR 4 or RAR 5 marker, a main header, then every block with its header CRC (for a RAR 2.x comment, the part of the header the CRC covers); archives with encrypted headers are rejected. | 100 if the end-of-archive block is reached (or a RAR 2.x archive ends cleanly: nothing follows its last block, or the next bytes are not a block); 50 if cut or damaged. |

Candidates below `--min-score` (50 by default) are discarded, which removes
most accidental `FF D8 FF` or `%PDF-` sequences in free space.

`--validate decode` adds payload checks: PNG data is inflated through a fixed
buffer and every CRC recomputed; the PDF xref, trailer, catalog, page tree and
stream lengths are checked; every ZIP entry is inflated and its CRC-32 and
size compared (a plain ZIP with entries Lazare cannot decode stays
`structural`); every SQLite b-tree, overflow chain, freelist and pointer-map
page must be used exactly once, record sizes must match and rowids must be in
order; every MP4 sample must lie inside `mdat` and every H.264/H.265 sample
must be an exact run of NAL units (frames are not decoded, so an MP4 stays
`structural` at best); every stored RAR file's CRC-32 is recomputed
(compressed, encrypted or split files leave the archive `structural`). The result is recorded as `validity` (see
[status and validity](REPORTS.md#status-and-validity)).

## 5. Choosing the end of a file

| Format | Footer rule |
|---|---|
| JPEG | The real EOI after the entropy data, not the EOI of an embedded thumbnail. |
| PNG | An `IEND` chunk with length 0 and a correct CRC. |
| PDF | With `--pdf-eof smart` (default), the last valid revision among footers that follow one another; a `%%EOF` that comes after 64 or more bytes that are not part of a revision belongs to something else. `first` and `last` keep their literal meaning. |
| DOCX, XLSX, PPTX, ZIP | The end-of-central-directory record that matches the local entries. |
| SQLite | Page size × page count from the header. |
| MP4 | The end of the last top-level box; the next eight bytes are not a box. |
| RAR | The end-of-archive block; for RAR 2.x, which has none, the end of the last valid block. |

## 6. Repair of truncated files

With `--repair`, a truncated file is rebuilt only if the deep validator
accepts the result, in both `--validate structure` and `--validate decode`
mode:

- **PDF:** rebuild a classic xref table and trailer from the surviving
  objects, with a resolvable catalog, and append `%%EOF`. If the page tree
  declares pages, at least one must remain readable.
- **PNG** (non-interlaced): inflate the readable IDAT prefix, keep the complete
  scanlines, rewrite the IHDR height, re-deflate and append a real `IEND`.
- **JPEG** (baseline sequential, interleaved, no restart interval): decode the
  entropy data MCU by MCU, keep the complete MCU rows, patch the frame height
  and append EOI.
- **DOCX, XLSX, PPTX, ZIP:** rebuild the central directory from the entries
  that verify. SQLite, MP4 and RAR are not repaired.

No pixel is invented. Interlaced PNG, progressive or non-interleaved JPEG and
restart-interval JPEG stay `partial`. By default a validated repair is scored
on the repaired bytes, so a small truncated PNG that scores 40 before repair
can still pass `--min-score`; `--no-repair-rescore` keeps the older
carved-prefix score. A repair whose rebuilt file would exceed `--max-memory`
is not attempted. The published benchmark does not use `--repair`.

## 7. Nested files

A complete PDF often contains embedded JPEG or PNG images. Left alone, a carver writes these again as separate files. Lazare
removes a candidate that lies entirely inside a larger **complete** carved
file when its position shows that the larger file stores it:

| Larger file | A file inside it is stored in it when |
|---|---|
| PDF | It starts right after the `stream` keyword of an object. |
| JPEG | It starts before the first scan, where thumbnails and previews lie. |
| PNG | The CRC of every chunk is right. |
| SQLite | It does not start at the first byte of a page. |
| ZIP, Office, RAR, MP4 | Always: their entries and boxes follow one another without gaps. |

A fragmented file can look complete too, because a later file's footer ends
it. Files that only lie between its pieces fail these rules and are written on
their own; the `NESTED_KEPT` note counts them. `--keep-nested` keeps every
nested file.

Every entry of a ZIP archive starts with the same header as the archive, so
each one looks like the start of a file. Before carving, Lazare steps from
entry to entry once to see where they lead. An entry in front of an end record
belongs to the archive that record describes. Where the end is missing, the
archive is written once, from its first entry; a later entry is written only
when no file before it holds it, for example behind a damaged entry at which
`--repair` had to stop. `stats.suppressed_zip_parts` in the report counts the
others, also with `--keep-nested`.

## 8. Fragment recovery (opt-in)

By default a fragmented file is truncated or rejected, because a carver cannot
know where the next fragment is. `--recover fragments` adds a bounded stage
for the common two-fragment case inside a detected volume (FAT, exFAT, NTFS,
ext2/3/4 or XFS), whose cluster or block size gives the boundaries a tail can
start on:

- A truncated carve, a carve with filler inside it, a PDF with more than one
  footer, and with `--validate decode` a PDF whose full check failed, is
  probed for a later, cluster-aligned tail fragment.
- Supported gaps are **filler** (zeroes, at most eight distinct byte values, or
  a repeated pattern with a period of at most 32 bytes) and a gap that starts
  with **another file's header**. Random, high-entropy gaps are deliberately
  not joined. Of a gap that holds another file, only the cluster with its
  header counts as explained; such a gap of three clusters or more often
  ranks behind the 32 joins a file gets, so it is joined only when it is
  shorter.
- A stitch is written only with a proof that depends on the type. This
  favours precision over recall: a random gap can leave a file unrecovered, but
  no stitch is written as `verified` without it:
  - JPEG and PNG end at their footer and must decode: `verified`.
  - A PDF ends at its footer and its cross-reference walk must pass. The
    revision it selects must read something behind the junction, and a Flate
    stream that crosses the junction must inflate to its Adler-32 checksum,
    which a cluster of another file cannot match: `verified`. A stream of
    another filter across the junction, or a linearized PDF, is joined on the
    rest of that proof but labelled `structural`. Behind one junction the last
    `%%EOF` that passes ends the file, so a later update is kept; when a later
    one does not pass, the `later_revision` check says so and the result is
    `structural`. A PDF carved in one piece that passes the full check is never
    replaced: a stitch from its head is written beside it as `suspect`.
  - ZIP, DOCX, XLSX and PPTX end at the end-of-central-directory record, RAR at
    its end-of-archive block, and the CRC-32 of every entry must match:
    `verified`. Entries that cannot be checked (bzip2, compressed RAR data)
    leave the archive `structural`, so it is not stitched.
  - SQLite declares its length (`page_size * page_count`). The page walk must
    pass, and the pages on both sides of the junction must be b-tree pages or
    freelist trunks, because the walk never reads overflow payloads or
    freelist leaves: `verified`. When the junction falls inside a page, that
    page and the next one must be such pages. A database made mostly of
    overflow pages is rarely stitched.
  - MP4 ends at its `moov` box, or, with the index first, where the last box
    its head reads ends. Nothing decodes the video, so the stitch is
    `structural`, and only when the NAL units of the video samples behind the
    junction check out and every gap cluster is explained.
  - When a second stitch of a SQLite, MP4 or PDF head also passes, with other
    bytes, the first is written as `suspect` and the alternatives are listed.
- With `--validate decode`, a PNG split inside a chunk can also be joined when
  the chunk CRC-32 matches a candidate tail. `--fragment-max-pieces N` (2 to 8)
  chains up to eight PNG pieces this way. An ambiguous join is written once as
  `suspect` with its alternatives; stitches that give the same bytes are one
  join, not an ambiguity.

`--fragment-max-candidates` is a deterministic work budget, spent on one file
after the other in image order, and `--fragment-time-limit` a wall-clock safety
net; either writes a partial report and exits 3. Measured results are in the
[benchmark page](BENCHMARK.md#fragment-recovery).

`--recover free-stream` is a complementary pass that reads the free extents of each
volume as a single stream, to recover files fragmented in ascending order across
allocated clusters, without reading those clusters.

## 9. Deleted metadata (opt-in)

`--recover metadata` reads deleted directory entries and inodes: the deleted
entry sets of exFAT, the root directory and subdirectories of FAT12/16/32,
`$MFT` records on NTFS, deleted inodes of ext2/3/4 from the inode tables and
from older inode copies in the journal, and freed XFS inodes that kept their
extent records or block map tree. The recovered names, sizes and times annotate the carved files and can
add files that the carver did not find. They are reported, never used as
output paths, and never on their own make a file `verified`.

A deleted file is rebuilt in one buffer, which the format analyzers then check
like a carve. Its clusters come from the NTFS run list, the exFAT cluster chain,
the ext extent tree or block map, or the XFS extent list; on FAT they have to be
looked for (see below). The buffer is limited by `--max-size`, `--max-memory`
and `--max-output`; a larger file is kept as a prefix and named in a warning
rather than dropped. A row that extends the carve at the same offset does not
replace it: both rows stay, each pointing at the other in `metadata_notes`. So
do two rows of the same offset and size whose bytes differ; an entry annotates a
carved file only when the bytes are the same. When a normal scan ends a
`partial` file exactly at the end of its free extent, it suggests `--recover
metadata`, because that is how a fragmented file looks to a carver.

FAT clears the cluster chain of a deleted file, so its directory entry gives
the first cluster and the size and nothing about the rest. Lazare tries up to
three layouts from that cluster on: one run, the clusters that are free, and
the free clusters that no other deleted entry names. The analyzer of the file
type decides: a layout with gaps is used only when the bytes check out as one
whole file. An exFAT chain that is still complete is followed instead.

Windows clears the upper half of the first cluster number when it deletes a
file on FAT32, so on a volume of more than 65,536 clusters the number left can
name another file's cluster. Lazare then tries every cluster that ends in the
same lower half, and takes the first one whose bytes check out as one whole
file of the type the name's extension gives; the row carries the note
`fat32_cluster_high_word_lost`. When none does, the entry is counted among
those whose first cluster is not known. A name whose extension names another
type than the bytes is never `verified`: such a row is `suspect` with the note
`name_extension_differs`.

`--recover orphans` adds records that nothing leads to. It reads the free space
of the volume once, on FAT and exFAT also what lies in front of the first
cluster, and remembers where it sees an `$MFT` record, a directory cluster of FAT
or exFAT, or an XFS inode; then it reads each of them as if it belonged to the
volume. A quick format leaves such records behind. Since they describe another
time, one is used only when all its clusters are free now and the content is one
whole file that ends where the record says.

## 10. Writing outputs

Each carved file is streamed from the read-only source into a temporary file
in the output directory, hashed, compared against a second read of the
source, flushed according to `--sync`, and only then renamed to its final
name. `--max-output` caps the bytes one scan may write. A panic in one
candidate's analysis is contained, recorded in `internal_errors[]` and
reported with `CANDIDATE_PANIC`; the other candidates continue.

A scan first searches the whole image for headers and then carves the
candidates in the order of their offsets. Whether a file is kept depends only
on candidates that start before it or at the same offset, so it is settled as
soon as the carve has passed that offset, and a complete file is written then.
Two kinds of file wait until the carve is done: truncated ones, so that they
do not take the room of complete ones under `--max-output`, and those that a
`--recover` method may still replace by a joined file. A stop or an error
during the carve therefore keeps the complete files in front of that point,
and the report lists them.

## Further reading

- [Technical report](REPORT.md): design, experiments and limits in depth.
- [Validation evidence](VALIDATION.md): the commands and artefacts behind each
  claim.
- [Decision records](DECISIONS.md): every consequential default and trade-off.
