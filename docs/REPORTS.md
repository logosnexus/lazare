# Reports and evidence integrity

Lazare is built so that an examiner can show what was recovered, from where,
and how much confidence each file deserves. This page explains the files a
scan writes, the fields that carry that evidence, and how to read a run that
did not finish.

- [What a scan writes](#what-a-scan-writes)
- [Output file names](#output-file-names)
- [Status and validity](#status-and-validity)
- [The JSON report](#the-json-report)
- [The CSV report](#the-csv-report)
- [The output manifest](#the-output-manifest)
- [The HTML review page](#the-html-review-page)
- [Repaired files](#repaired-files)
- [Incomplete and interrupted runs](#incomplete-and-interrupted-runs)
- [A defensible workflow](#a-defensible-workflow)

## What a scan writes

| Output | Option | Purpose |
|---|---|---|
| Carved files | `-o OUT` (required) | The recovered bytes, one file per carve. |
| `OUT/SHA256SUMS` | `--manifest` | Hash and validity of every carved file. |
| JSON report | `--json-report FILE` | The primary record: options, coverage, warnings and per-file validation. |
| CSV report | `--csv-report FILE` | One row per file for spreadsheets and case tools. |
| HTML page | `--html-report FILE` | A self-contained, printable summary of the run and visual review of the carved files. |
| NDJSON lines | `--json` | One JSON object per file and a summary on stdout, built from the final (or, on an abort, the partial) report and printed after the scan. |
| Log file | `--log-file PATH` | A plain-text copy of the terminal output. |

Every carved output is streamed from the read-only source, hashed, compared
with a second read of the source, and only then renamed into place. Output
directories are created with mode `0700` and carved files with mode `0600`
(owner-only), and the source is never opened for writing.

## Output file names

```text
00001_jpg_0000000000025000.jpg
└─┬─┘ └┬┘ └──────┬───────┘ └┬┘
  │    │         │          └─ extension
  │    │         └──────────── absolute byte offset in the image (hex)
  │    └────────────────────── file type
  └─────────────────────────── sequence number
```

A carve of a custom signature (`--signatures`) uses the definition's name in
place of the type and its extension, for example
`00042_tar-ustar_0000000000a00000.tar`.

Sequence numbers follow the order on the image; files that only a `--recover`
method or `--signatures` finds come after the others. The numbers can have
gaps: a file left out because of `--max-output` or a stop keeps its number.
Names recovered with `--recover metadata` are reported in the JSON report but
are never used as output paths.

## Status and validity

Two fields describe every file, and they answer different questions.

`status` says how the carve ended:

| `status` | Meaning |
|---|---|
| `complete` | The expected footer or end of structure was found. |
| `truncated` | The data ended before the file did (the extent ended or a limit was reached). |
| `repaired` | A truncated file was rebuilt with `--repair` and the rebuild passed deep validation. |

`validity` is the authoritative statement of how far the content was checked:

| `validity` | Meaning |
|---|---|
| `verified` | Deep checks passed (`--validate decode`, or a fragment join proven by the deep validator). |
| `structural` | The structure is intact; the payload, or a part of the file, was not checked. An MP4 fragment join is always `structural`. |
| `suspect` | An integrity check failed, for example a PNG chunk CRC, or two different fragment joins of one SQLite, MP4 or PNG head both passed (`join_alternatives[]` lists them). The file is still written; `checks[]` names the failing check and its offset. |
| `partial` | Only a prefix could be salvaged. |
| `repaired` | The file was rebuilt with `--repair` and the rebuild passed deep validation. |

A `complete` file is not the same claim as a `verified` file. Use
`--validate decode` when you need content-level evidence, and
`--verified-only` to write only verified files. For PDFs, `verified` means the
object graph, xref and page tree decode (`validity_reason:
decoded_object_graph`); page content is not rendered. A linearized PDF ("fast
web view") is `structural` at most, because its hint tables are not checked,
and so are a PDF whose `startxref` or `/Prev` offset points at white space
before the cross-reference section, and one that lists objects at offset 0, as
some writers do with deleted ones: `validity_reason` then names the open check,
as in `not_checked:linearization`. For SQLite, the page graph and record sizes
are checked but not row values, so run `PRAGMA integrity_check` on a recovered
database before relying on it.

## The JSON report

The JSON report (schema 2, the default) is described by the published
[JSON Schema](report.schema.json). Its main fields are:

| Field | Contents |
|---|---|
| `schema_version`, `tool`, `tool_info` | Schema version, tool name, version, commit, compiler and inflate back-end. |
| `argv`, `options` | The exact command line and every effective option. |
| `case_id`, `examiner`, `started_at` | Case details and start time. |
| `image`, `image_size`, `input` | The source, its logical and physical size before and after the scan, the resolved container format and the backing files. `input.unchanged` is true when the source did not change during the scan. |
| `filesystem`, `volumes[]` | Every detected volume or partition, with geometry and whether it was scanned. |
| `regions[]` | A sorted, disjoint coverage map of the whole image: `free`, `allocated`, `gap`, `unsupported` or `mixed`, each with `scanned` and `may_contain_allocated`. Scanned rows add up to `bytes_scanned`. |
| `stats` | Candidates found, files carved, rejection reasons, extents and bytes scanned. |
| `warnings[]` | Coded `{code, message}` entries for anything not fully processed. An entry with `severity: info` is a note, not a problem: `FREE_STREAM`, `INDEX_REASSEMBLY`, `METADATA` and `METADATA_HISTORY` sum up what an opt-in method did, `NO_FILESYSTEM_FOUND` says the image held no filesystem and was scanned whole, and `NESTED_KEPT` counts files found inside a larger one. |
| `unreadable_regions[]` | `{offset, len, reason}` for every source range that could not be read. The list holds at most 1,048,577 entries; past that, further ranges are folded into the last entry, whose reason becomes `many_unreadable_ranges`, which spans them all (and may take in readable bytes between them) and whose detail counts them. |
| `internal_errors[]` | A contained panic in one candidate's analysis, with its offset and type. |
| `interrupted`, `nondeterministic_stop` | Whether Ctrl-C or a wall-clock limit ended the run. |
| `files[]` | One entry per carved file: `seq`, `type`, `offset`, `size`, `sha256`, `status`, `validity`, `score`, `width`, `height`, `checks[]`, `notes`, `path`, the volume, cluster and LBA, and repair or join provenance where present. `nested_in` is the `seq` of the innermost complete file around a file that was kept inside a larger one. A fragment join has `source: joined`, its `fragments[]` and, when a method proved its geometry, a `join` block whose `method` is one of `png_chunk_crc`, `sqlite_page_walk`, `mp4_nal_walk`, `pdf_xref_walk` (fragment recovery), `jpeg_boundary_match`, `png_boundary_match` (image reassembly) or `index_mp4_sample_table`, `index_zip_central_directory`, `index_sqlite_btree` (index-guided reassembly). A custom-signature carve has `type: custom` and the definition's name in `signature`; `options.custom_signatures` records the definition file, its SHA-256 and every definition. |

`--report-schema 1` writes the older schema-1 shape and omits every schema-2
field. Published fields are never renamed or retyped; new information is only
added.

A few `jq` queries that are useful in practice:

```bash
# Summary and anything that was not fully processed
jq '.stats, .warnings' report.json

# Files with their validation state
jq -r '.files[] | [.seq, .type, .offset, .validity, .path] | @tsv' report.json

# What was and was not read
jq '.regions[] | {kind, offset, len, scanned, may_contain_allocated}' report.json

# Files that failed an integrity check
jq '.files[] | select(.validity == "suspect") | {path, checks}' report.json
```

## The CSV report

`--csv-report` writes one row per carved file with the columns `seq`, `type`,
`offset`, `size`, `carved_size`, `sha256`, `status`, `score`, `width`,
`height`, `repaired`, `path`, `notes`, `validation`, `validated_bytes`, `lba`,
`cluster`, `partition_index`, `extent_id`, `allocated`, `source`, `fragments`,
`validity`, `sha256_original`, `alternatives` and `signature` (the custom
signature's name, empty for built-in types). Columns are only ever added
at the end.

## The output manifest

With `--manifest`, `OUT/SHA256SUMS` lists each carved file with its SHA-256
in the standard `sha256sum` format, plus a comment line carrying its validity.
Verify the outputs from inside the output directory:

```bash
(cd recovered && sha256sum -c SHA256SUMS)
```

On macOS use `shasum -a 256 -c SHA256SUMS`. `lazare verify recovered` does
the same check on every platform, refuses paths that leave the directory, and
with `--report report.json` also compares the report's hashes; see
[`lazare verify`](USAGE.md#lazare-verify-check-carved-files).

## The HTML review page

`--html-report FILE` writes one self-contained page after the other reports:
no script, no network access, previews embedded, and all text taken from the
image escaped. It opens with the Lazare banner and logo, the name of the image
and how the run ended, then a row of counts (files recovered, verified,
structural, repaired, to review, bytes written), a bar of the labels, the
evidence (image, size, file system, mode, case, examiner, tool version and
commit), the files by type and by how they were found, the volumes, and the
warnings. The previews follow. It follows the light or dark setting of the
browser and prints without the contents list. The logo and the banner are
drawn for the page and embedded as `data:` images, like the previews.
Photos are grouped by EXIF camera and capture day. JPEG and PNG
files get previews; CMYK JPEGs, interlaced PNGs and every other type (PDF,
Office, ZIP, SQLite, MP4, RAR) get a placeholder.
The page is a viewer for triage, not a selection tool, and it is not a
substitute for the JSON report. Building it reads at most 64 MiB of one file
for its preview, 256 MiB of carved files for previews in all and 256 MiB for
camera details in all, each no more than `--max-memory`; a file past a bound
gets a placeholder or no camera line, and the page says how many.

## Repaired files

`--repair` rebuilds a truncated file only when a deep validator accepts the
result:

- **PDF:** a new xref table and trailer from the surviving objects, with a
  resolvable catalog and at least one readable page.
- **PNG** (non-interlaced): the complete scanlines are re-encoded and the
  height is corrected.
- **JPEG** (baseline, interleaved, no restart interval): the complete MCU rows
  are kept and the frame height is corrected.
- **DOCX, XLSX, PPTX and ZIP:** the central directory is rebuilt from the
  verified entries. SQLite, MP4 and RAR are not repaired.

No pixel is invented: an image crop contains only rows recovered from the
carved bytes. A repaired file records `sha256_original` (the bytes read from
the image), `sha256_output` and `repair_validated`, and image crops add
`recovered_rows`, `total_rows` and `recovered_fraction`. A crop never counts
as a byte-exact recovery. If no repair validates, the carved bytes are written
unchanged with `status=truncated`, `validity=partial` and the note
`repair attempted, not validated`.

## Incomplete and interrupted runs

A run that exits with **code 3** finished but is incomplete: a region was not
scanned or a limit was reached. The carved files and the report remain, and
`warnings[]` names each region or limit. Read `warnings[]`, `regions[]` and
`stats` before relying on such a run.

Common warning codes:

| Code | Meaning |
|---|---|
| `VOLUME_NOT_SCANNED`, `GAP_NOT_SCANNED` | A volume or gap was excluded by `--partition` or `--no-gaps`. |
| `VOLUME_UNSUPPORTED` | A partition holds no filesystem Lazare parses and `--no-gaps` kept it out of the scan; drop `--no-gaps` to scan it raw. Without `--no-gaps` such a partition is scanned raw (its `regions[]` row is `unsupported`) and gets no warning. |
| `FS_DETECTION_FAILED` | Filesystem detection failed (a damaged or unparsable volume); the region was scanned raw, live files included. |
| `NO_FILESYSTEM_FOUND` (note) | The image has no filesystem signature and no partition table; it was scanned whole as raw data. Not a reason for exit code 3. |
| `NESTED_KEPT` (note) | Files lie inside a larger complete file at positions where that format stores no files, so they were kept as files of their own. The message counts them by the type of the larger file, which is often damaged or fragmented. Not a reason for exit code 3. |
| `VOLUME_PARSE_FAILED` | A recognised partition could not be parsed; it was scanned raw. |
| `VOLUME_ALLOCATION_UNKNOWN` | A volume's allocation map could not be used, so no space in it is known to be free. `auto` scanned the whole volume (live files included), `unallocated` none of it, `allocated` all of it. |
| `FS_BOOT_BACKUP_USED`, `FS_SUPERBLOCK_BACKUP_USED` | The primary boot sector (FAT32, exFAT, NTFS) or superblock (ext2/3/4) of a volume was unusable, so the volume was read through the backup copy that the message names. It does not change the exit code. |
| `IMAGE_MODIFIED` | The source changed while it was being scanned. |
| `FRAGMENT_CANDIDATE_LIMIT`, `FRAGMENT_TIME_LIMIT` | Fragment recovery stopped at `--fragment-max-candidates` or `--fragment-time-limit`. It tries the files in image order, so those behind the last one it tried were not joined. |
| `IMAGE_REASSEMBLY_LIMIT` | `--recover images` stopped some JPEG or PNG heads at a stop, its time limit or a per-head limit before they were finished. |
| `FRAGMENT_RECOVERY_SKIPPED`, `INDEX_REASSEMBLY_SKIPPED` | `--recover fragments`, `images` or `index` was asked for, but no volume with cluster boundaries was found (for example with `--no-fs`), so that method did not run. |
| `METADATA_SKIPPED`, `FREE_STREAM_SKIPPED` | The `--config` file asked for `--recover metadata`, `ntfs-history`, `orphans` or `free-stream`, but the image has no volume for it, so that pass did not run. Typed on the command line, the same method is refused (exit 1). |
| `FRAGMENT_JOIN_FAILED`, `IMAGE_REASSEMBLY_FAILED` | Some fragment joins or image reassembly attempts failed with an error, such as a read error, and were skipped. Informational: they do not change the exit code. |
| `FORMAT_DETECTION_UNREADABLE` | With `--on-read-error skip` or `zero-fill`, part of the first bytes of the image could not be read while its format was detected; those bytes were read as zeros. Pass `--input-format` if the detected format is wrong. |
| `FRAGMENT_FOOTER_SCAN_FAILED` | Fragment recovery could not look for the ends of files everywhere: some free space could not be read, or `--max-memory` had no room for the list. A file that ends there was not joined. The message gives the first reason. |
| `TRUNCATED_TOO_LARGE` | A truncated file was longer than `--max-truncated-size` and was not written. For a ZIP archive that is complete but longer than `--max-size`, the message gives its length: raise `--max-size` to that to write it whole. With `--recover metadata` the message names the deleted file. A deleted file that `--max-size`, `--max-memory` or `--max-output` shortened never gets it: it is kept as a partial row. |
| `METADATA_TRUNCATED_BY_LIMITS`, `METADATA_MEMORY_LIMIT` | `--recover metadata` kept only the first bytes of a deleted file because `--max-size` (or `--max-output`) or `--max-memory` was lower than its declared size. One warning per file, up to 32 per code, naming the file and the flag to raise; the row is `partial` with `validity_reason: truncated_by_limits`. |
| `METADATA` (note) | What `--recover metadata` examined and added, and how many deleted entries have no usable file left, by reason: other files use their clusters now, unsupported features, unreadable content, damaged content. Such entries are normal on a used disk and are not a reason for exit code 3. |
| `METADATA_PARSE_FAILED` | The deleted entries of a volume could not be read, or the analysis of one entry failed. The message names the volume or the entry and the reason. |
| `METADATA_MFT_LIMIT`, `METADATA_MFT_SKIPPED`, `METADATA_ORPHAN_LIMIT` | The search for deleted files did not see everything: a limit ended it, or records and directories were damaged or unreadable. The message says what was left out: `$MFT` records, inodes, directories, a part of the journal, or free space. More `--max-memory` raises the number of deleted files that fit. |
| `PARTIAL_AT_EXTENT_END` | A `partial` carve ran to the end of its free extent, which is how a file split into fragments ends. Run again with `--recover metadata` to follow the file system's run list. Informational: it does not change the exit code. |
| `CUSTOM_SIGNATURES_SKIPPED` | `--verified-only` was given with `--signatures`; custom carves are never `verified`, so none was searched for (exit 3). |
| `CANDIDATE_PANIC` | One candidate's analysis panicked and was contained; the others continued. |
| `SESSION_RESUMED`, `SESSION_NOT_SAVED` | A saved discovery session was used, or could not be saved. |
| `INTERRUPTED` | Ctrl-C stopped the run (exit 4 or 130). The message says how many carved files were not written, and how many of those are complete. |
| `TIME_LIMIT` | `--time-budget` ran out (exit 3). The message gives the same numbers. |
| `READ_ABORTED` | A read error stopped the run with `--on-read-error abort` (exit 1). |
| `SCAN_FAILED` | An error ended the scan, or a `--recover` pass after it, when files had been written (exit 1). The report lists exactly those files; the message gives their number and the error. |
| `OUTPUT_WRITE_FAILED` | A file or the manifest could not be written, for example because the disk is full (exit 3). The step that failed writes no more files; the report lists those that are in place. |

The first Ctrl-C asks the scan to stop cooperatively: the report is written
with `interrupted: true` (exit 4) and lists the files written until then.
Complete files are written while the carve goes on, truncated ones and those
that a `--recover` method may still replace at the end; the warning says how
many carved files were not written. A stop during the header search, the first
part of a scan, leaves no files. The
[exit code table](USAGE.md#exit-codes) lists every case.

## A defensible workflow

1. Hash the source image before analysis and keep the value with your notes.
2. Run `lazare info` and keep its output (or `--json`).
3. Scan with `--manifest --json-report` and, if useful, `--case-number` and
   `--examiner`.
4. Check the exit code and `warnings[]`; treat exit 3 as incomplete.
5. Use `validity`, not `status`, when you describe how a file was checked.
6. Verify `SHA256SUMS` (`lazare verify OUT --report report.json`), hash the source again and confirm that both hashes
   match.
7. Record the exact command line and the `tool_info` block from the report.

Lazare helps you recover and document files. It does not establish that a
recovery is complete, or that a file is authentic; those conclusions remain
the examiner's.
