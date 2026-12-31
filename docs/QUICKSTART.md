# Quick start: a safe first recovery

This tutorial recovers deleted files from a disk image and verifies the result.
It is written for Lazare 0.1.0 on Linux. On Windows, use the executable path in
place of `lazare` and a PowerShell equivalent for `jq`.

> **Work on a copy.** Lazare opens images read-only, but the safest workflow is
> still a verified copy. Never scan the only copy of an exhibit, and record the
> source hash before and after analysis.

## Before you begin

You need:

- Lazare installed (see [Installation](INSTALL.md)).
- A raw/DD image, split raw set, E01 set, VHD, VMDK or stdin source that you
  are authorized to examine.
- An empty output directory.
- Enough free space for the carved files. `--max-output` caps what one scan may
  write.

Confirm the version:

```bash
lazare --version
# lazare 0.1.0 (<commit>)
```

## Step 1: Record and verify the source

Create a working copy and hash both files:

```bash
cp /evidence/disk.img /work/disk-copy.img
sha256sum /evidence/disk.img /work/disk-copy.img
```

The two hashes must match. Keep the original read-only and scan
`/work/disk-copy.img`.

If the image is an E01 set, keep every segment together:

```text
case.E01  case.E02  case.E03 ...
```

Lazare opens the set from any segment and checks that the set is whole and from
one acquisition. Do not rename or remove a segment. Use any segment path
wherever the commands below use `/work/disk-copy.img`.

## Step 2: Inspect the image

```bash
lazare info /work/disk-copy.img
```

The output identifies the filesystem, partition offset, cluster geometry, free
clusters and free extents. For a partitioned image, `info` also lists every
volume and image region. Add `--json` if you want to capture the same data for
a report.

If `info` reports an unsupported filesystem, the scan can still run in `raw`
mode. Do not assume that an unsupported filesystem has no deleted files; it
means Lazare cannot use allocation metadata to restrict the scan.

## Step 3: Scan

The default mode is `auto`: Lazare scans unallocated space when a supported
filesystem is detected, otherwise it scans the whole image as `raw`.

```bash
lazare scan /work/disk-copy.img \
  -o /work/recovered \
  --manifest \
  --json-report /work/recovered-report.json \
  --csv-report /work/recovered-report.csv
```

Useful variations:

```bash
# Only JPEG, PNG and PDF
lazare scan /work/disk-copy.img -o /work/recovered-types --types jpeg,png,pdf

# Raw comparison scan of the whole image
lazare scan /work/disk-copy.img -o /work/recovered-raw --mode raw --no-fs

# Validate payload structure and decode where supported
lazare scan /work/disk-copy.img -o /work/recovered-decode --validate decode

# Rebuild truncated PDF, PNG, JPEG, DOCX, XLSX, PPTX or ZIP output only when a deep proof passes
lazare scan /work/disk-copy.img -o /work/recovered-repair --repair
```

A scan without `--types` checks every supported signature: JPEG, PNG, PDF,
DOCX, XLSX, PPTX, SQLite, MP4, ZIP and RAR. Use `--types` to narrow the set; it does not change the
file format definitions, only which signatures are searched.

## Step 4: Read the report

The JSON report is the primary record. The examples below use `jq`; any JSON
viewer works. Start with the summary and warnings:

```bash
jq '.stats, .warnings' /work/recovered-report.json
```

List the carved files and their validation state:

```bash
jq '.files[] | {path, type, status, validity, sha256}' \
  /work/recovered-report.json
```

Check the regions that were actually read:

```bash
jq '.regions[] | {kind, offset, len, scanned, may_contain_allocated}' \
  /work/recovered-report.json
```

Interpret the fields carefully:

- `status=complete` means the expected footer was found and the structure is
  complete.
- `validity=verified` means the authoritative deep checks passed. `complete`
  alone is not the same claim.
- `warnings[]` and a nonzero exit code identify regions or limits that were not
  fully processed. Read them before relying on the output.
- `validity=suspect` means an integrity check failed. The file is still written
  with its unchanged score; inspect `checks[]` for the failing check.

## Step 5: Verify the output

With `--manifest`, Lazare writes `SHA256SUMS` in the output directory.
`lazare verify` hashes every carved file again and compares it with the
manifest and the report, on every platform:

```bash
lazare verify /work/recovered --report /work/recovered-report.json
```

It exits 0 when every file matches, and 5 when a file is missing or its hash
differs; `--strict` also flags files that neither lists. On Linux and macOS
`sha256sum -c` gives the same answer for the manifest alone:

```bash
(cd /work/recovered && sha256sum -c SHA256SUMS)
```

Every checksum line should end in `OK`; the comment lines are ignored by
`sha256sum`. The manifest also carries a comment line with the validity label
for each file.

Record the source hashes, the exact command line, the Lazare version and the
`tool_info` block from the JSON report. These are the minimum facts needed to
reproduce or review the run later.

## What success looks like

A typical first run ends with:

- exit code `0` when every selected region was scanned;
- a JSON report and, if requested, a CSV report and `SHA256SUMS`;
- carved files whose `path`, `sha256` and `validity` are recorded in `files[]`;
- no unreadable source ranges in `unreadable_regions[]`.

A run may still be useful with exit code `3`: it finished, but a region or a
work limit was not fully processed. Inspect `warnings[]` and `regions[]`.

## If the run stops or reports a problem

| Result | What to do |
|---|---|
| Exit `3` | Read `warnings[]`. A `*_NOT_SCANNED`, budget or parse warning explains what was skipped. |
| Exit `4` | The first Ctrl-C requested a cooperative stop. A partial schema-2 report is normally written and already-renamed outputs remain; if the stop lands while the image is still opening, no report is written. |
| Exit `130` | A second Ctrl-C finished the current batch and wrote a partial report. A third Ctrl-C can leave `*.tmp*` files. |
| No files | Confirm `--types`, `--mode`, `--min-score` and filesystem detection. Try a `raw` comparison scan on a copy; do not lower `--min-score` without reviewing the false-positive risk. |
| Suspect output | Inspect `checks[]`, `validation` and `validity_reason`. A `suspect` file is not a verified recovery. |

## Next steps

- [User guide](USAGE.md) — every command, option and exit code.
- [Reports and evidence](REPORTS.md) — JSON fields, validity, manifests and
  partial runs.
- [FAQ](FAQ.md) — short answers to common questions.
- [Terminal output](UI.md) — banner, status line, colours and streams.
- [CFReDS guide](CFREDS.md) — a public dataset for a second validation run.
