# Terminal output (`lazare scan`)

All terminal output comes from `src/ui/`; the engine never prints (a clippy
deny and a `scripts/gate.sh` step enforce it). Nothing here changes what is
carved, the report files or the exit status. The look follows an external
design brief (the decision is in `docs/DECISIONS.md`): a carving-window banner, green headings,
gray frames and a column header above the findings.

## Layout

```
banner                 window banner (or the ASCII one), disclaimer   (terminal only)
-- Run configuration   aligned key/value block
[HH:MM:SS] [*] ...     log lines (UTC clock)
| Scanning ...         ONE status line, redrawn in place     (terminal only)
    TYPE  OFFSET ...   column header, once, above the first finding   (terminal only)
[+] JPEG  0x... (n)    one finding per carved file
-- Results             table by type, then the legend
-- Summary             status, elapsed, scanned, recovered, output
[*] ending @ HH:MM:SS UTC /date/
```

A terminal gets the designed layout; a pipe and the `--log-file` keep the plain
one that scripts and `grep` were written against:

| Part | Terminal | Pipe, `--log-file` |
|---|---|---|
| Heading rules | green, 78 columns (the width of the table; less on a narrower terminal) | 60 columns, no colour |
| Run configuration | no `Version` or `Started` row when a banner is shown (the banner has the version, the last line the date); a blank line closes the block | `Version` first, `Started` last, a closing rule |
| Findings | a gray column header above the first one, never with `-q` | no header: every `[+] ` line is a finding |
| Results | a blank line before the table | none |
| Summary | `Status` green when finished and yellow when incomplete or interrupted, `Recovered` green when files were written, a gray closing rule | no colour |

With `--no-banner` a terminal keeps `Version` and `Started`, since nothing else
shows them.

* **Findings** start with `[+] ` in column 0, carry no timestamp and appear
  once per file in the report at every verbosity (also with `-q`), so
  `grep '^\[+\] '` works. Fields: type, offset in hex and decimal, size,
  validity class, file name. On a narrow terminal the decimal offset and the
  middle of the name are dropped; a pipe and the log file always get all of it.
  If the terminal or log falls behind, other display lines may be dropped
  (a warning says how many), and a finding dropped during the scan is
  printed in the closing list instead.
* **Validity classes** stay five columns (`VERIFIED`, `STRUCT`, `SUSPECT`,
  `PARTIAL`, `REPAIRED`), not "valid/corrupt": a structurally intact file whose
  content was not decoded is `STRUCT`, and the legend says "content not checked".
* **Status line:** one line, rewritten with a carriage return and padding at
  most ten times a second, cleared before any other output and never longer
  than the width minus one. It names the phase and shows percent, bytes (or
  items), rate, ETA and a live counter: `candidates N` while scanning (headers
  found so far; files are carved after the scan) and `n/total` while carving
  and writing. Real frames (each replaces the previous one):

  ```text
  / Scanning [>          ]   0.0%  0 B/250 MiB  0 B/s  ETA --:--:--  candidates 0
  - Scanning [==>             ]  16.0%  40.0 MiB/250 MiB  393 MiB/s  ETA 00:00:01
  / Writing  50.0%  145/290  1007/s  ETA 00:00:01
  ```

  As the terminal narrows the bar shrinks and goes first, then the byte counts,
  the live counter and the rate; the ETA stays. After the first Ctrl+C the
  phase reads `(stopping)`.

## Log levels

| Tag | Colour | Meaning | Shown at |
|---|---|---|---|
| `[*]` | gray | progress and facts | default, `-v`, `-vv` |
| `[+]` | green | a step finished well (and every finding) | all levels |
| `[-]` | gray | a candidate was rejected, with the reason | `-v`, `-vv` |
| `[!]` | yellow | evidence may be incomplete (`warning[CODE]: ...`) | all levels |
| `[ERROR]` | bright red, bold | the run failed; followed by a `hint:` line | all levels |
| `[DEBUG]` | dim magenta | offsets, signature matches, error chains | `-vv`, `--debug` |

The timestamp is gray and the message has the terminal's own colour. In a
finding the type is bold, the offset gray and the validity coloured (`verified`
green, `partial` yellow, `suspect` red, `repaired` cyan, `structural` plain).
Headings and the status line are green; table borders, the legend, the banner
frame and the column header are gray; keys are bold with a gray colon.

Only the sixteen basic ANSI colours are used (a unit test rejects every other
sequence). The Windows console API cannot draw 256 or true colours, and it
drops "dim", so quiet text is bright black rather than dimmed: the same gray on
a modern terminal and a legacy console.

An error is one line plus a hint; `--debug` adds the cause chain and
backtraces:

```
[10:43:17] [ERROR] cannot open image '/nonexistent/x.img': No such file or directory (os error 2)
           hint: check that the path exists and is spelled correctly
```

## Options

| Flag | Default | Effect |
|---|---|---|
| `-q`, `--quiet` | off | findings, warnings and errors only (warnings stay: exit status 3 and `scripts/review_repro.py` depend on them) |
| `-v`, `--verbose` | off | `-v` also lists rejected candidates; `-vv` adds offsets and signature matches |
| `--debug` | off | like `-vv`, plus error chains and backtraces (all commands) |
| `--color auto\|always\|never` | `auto` | `auto` colours only a terminal and honours `NO_COLOR`, `CLICOLOR=0` and `TERM=dumb`; `always` overrides `NO_COLOR` (all commands) |
| `--no-color` | off | same as `--color never`, and wins over `--color` (all commands) |
| `--no-banner` | off | omit the logo, tagline and disclaimer (also the way out if the automatic character-set choice is wrong for a console); also on `info` and `image` |
| `--json` | off | NDJSON on stdout: one object per finding, then a summary object |
| `--log-file PATH` | off | append a plain-text copy (a `# Lazare v... log started ...` header, then configuration, log lines, findings, table, summary; no colour, banner or status line); a new file is owner-only (0600), a symbolic link, FIFO or socket at the path is refused, an unwritable path is an error, and a log that can no longer be written during the run (a full disk) is said once on the terminal and ends the run with exit status 1 |

`scan --help` is grouped into **Input**, **Volumes**, **Find**, **Keep**,
**Recovery**, **Output**, **Reports**, **Limits**, **Display** and **Misc**
(`image --help` into **Input**, **Output**, **Resume**, **Reports**, **E01**,
**Limits**, **Display** and **Misc**), with a short usage line and examples; its text feeds the option
table in [`USAGE.md`](USAGE.md) (`bench/render_docs.py`).

**Streams.** Banner, log lines, status line, tables and footer go to
**stderr**; **stdout** carries only command output (`info`, `signatures`,
`--help`) and `--json`. A closed pipe on either stream stops writing to it
silently; the scan finishes and the exit status is unchanged. A non-terminal
never gets the status line, and gets the banner and colour only with
`--color always`. A `--log-file` inside the output directory counts as content
for the "output directory is not empty" check.

**`lazare info`** and **`lazare image`** show the same banner as `scan` on a
terminal (before 0.1.0 only `scan` had one) and take `--no-banner`. `info`
keeps its data on stdout; the banner is on stderr.

**`lazare image`** uses the same layers: an `Imaging` status line
(bytes, rate, ETA and the unreadable sectors so far, in a terminal only),
`[*]` log lines, a `Summary` block ending with `ending @ ...` and
`warning[IMAGE_UNREADABLE_RANGES]` when ranges could not be read. Its `--json`
prints the map document on stdout instead of NDJSON; `-q`, `-v` and
`--log-file` work as they do for `info`. Writing an E01 adds a `Format`, an `MD5` and a `SHA-1` row to the summary,
and `warning[IMAGE_E01_PADDED]` when the source is not whole sectors. A source
that is an E01 storing an MD5 or SHA-1 adds `MD5` and `SHA-1` rows computed
from the data read, and `Stored MD5` and `Stored SHA-1` rows that say whether
each stored hash matches. A run continued with `--resume` adds a `Resumed` row
(how many times, and the offset it last continued from). `--hash-only` prints
a summary of `Source`, `Size`, `SHA-256`, `MD5`, `SHA-1`, any stored-hash rows
and `Unreadable`; with `--json` it prints, instead of a map, a document with
`"format": "lazare-hash"` and `"version": 1` that holds the source, its format
and size, the three hashes, `source_stored_hashes`, `complete`,
`unreadable_bytes` and `unreadable_regions`.

**`--json`** lines are built from the final report (exactly its `files[]`,
free-stream and metadata results included) and printed after the scan. A run
that `--on-read-error abort` stops prints the lines of its partial report:

```
{"event":"finding","offset":4096,"path":"00001_png_0000000000001000.png","repaired":false,"score":100,"seq":1,"sha256":"9f60...b934","size":2678,"status":"complete","type":"PNG","validity":"structural"}
{"bytes_scanned":311296,"duration_ms":6,"event":"summary","files":7,"interrupted":false,"output_dir":"rec_json"}
```

## Terminal behaviour

* **Width** is read before every redraw (console API, then `COLUMNS`, then 80).
  Tables are boxed from about 79 columns, plain from about 72, and one block
  per type below that; nothing is cut off. A banner row is never as wide as the
  terminal: a legacy Windows console wraps at the last column.
* **Characters.** Everything is ASCII except the window banner, which uses block
  elements, box-drawing characters and the middle dot (U+00B7). It is chosen
  once, at start-up, by `CharsetPolicy` in `src/ui/term.rs` (a pure function
  with a table-driven unit test per platform rule):

  | Situation | Banner |
  |---|---|
  | stderr is not a terminal (also with `--color always`), or `TERM=dumb` | ASCII, or none |
  | a locale is set (`LC_ALL`, else `LC_CTYPE`, else `LANG`) and it is not UTF-8 (`C`, `POSIX`, ISO-8859-x), or it is Japanese, Korean or Chinese (those terminals often draw box characters two columns wide) | ASCII |
  | Linux, macOS, BSD: the locale says UTF-8, or no locale is set and the terminal is a known UTF-8 one (below) | window |
  | Windows: a known UTF-8 terminal (below); plain `cmd.exe` and PowerShell in a classic console are not | window, else ASCII |
  | a terminal narrower than 59 columns | ASCII (below 59 columns only the title row) |

  Known UTF-8 terminals: `TERM_PROGRAM` is `Apple_Terminal`, `iTerm.app`,
  `vscode`, `WezTerm`, `ghostty`, `Hyper` or `WarpTerminal`; `WT_SESSION` is set
  (Windows Terminal, also under WSL); `ConEmuPID` is set; or `MSYSTEM` is set
  with an xterm-like `TERM` (Git Bash, MSYS2). A Windows console has no locale
  variable, and telling a Unicode font from a raster one would need an unsafe
  Win32 call, so Windows asks for positive evidence. A pipe is ASCII even with
  `--color always` because whatever reads it may decode it with a legacy code
  page. The log lines, table, rules and status line are ASCII everywhere.
* **Text from the image** (file names, paths, arguments) is escaped: control
  characters print as `\xNN`, so an image cannot drive the terminal. In
  `--json` output the same characters, and those that reorder text, are
  written as JSON escapes (`\u202e`), so every line stays valid JSON and
  decodes to the original text.
* **Ctrl+C:** the first signal stops the scan cooperatively and still prints
  the partial summary (`Status: interrupted`, exit 4); the second and third
  notices are written directly from the signal thread, so the third (exit 130)
  never waits for the display.
* **Windows:** ASCII table borders and spinner; `anstream` enables
  virtual-terminal processing, or translates to the console API (16 colours, no
  bold or dim) on a console that has none, and the status line needs only `\r`.
  The window banner is written through the standard library's console path
  (UTF-16), so the code page does not matter; a classic console with a raster
  font gets the ASCII banner because it lacks the characters.
* **macOS:** Terminal.app sets `LANG` (and `TERM_PROGRAM=Apple_Terminal`), iTerm2
  and the other emulators set `TERM_PROGRAM`, so they get the window banner;
  `LC_ALL=C` (or `LANG=C` over ssh) gets the ASCII one.
* **What was exercised.** CI runs clippy with `-D warnings`, the unit tests and
  the non-terminal integration tests natively on Windows and macOS. The Windows
  binary was also run under Wine inside a terminal emulator: it chose the
  banner each rule says and wrote every glyph. Wine's console breaks and
  repaints rows on its own, short ASCII ones included, and the previous build
  does the same, so that run says nothing about wrapping on a real Windows
  console; that rests on the width rules above (no banner row reaches the last
  column), not on a run. Nothing was run on macOS. The pseudo-terminal tests
  are Linux-only (`script` from util-linux), and CI's Windows and macOS jobs
  have no terminal: they cover compilation, the policy and banner unit tests and
  the pipe tests, not banner selection or rendering in a real console.
* **Known limits.** East Asian *ambiguous-width* terminals draw box characters
  two columns wide; the locale rule above covers the common case, but a UTF-8
  terminal configured that way under a non-CJK locale would show a misaligned
  banner. A console of another kind that inherited `WT_SESSION` or
  `TERM_PROGRAM` (a `cmd` window opened from a VS Code terminal) would be taken
  for a UTF-8 terminal. A classic Windows 10 console gets the ASCII banner with
  no way to ask for the other one (Windows 11 opens `cmd` and PowerShell in
  Windows Terminal by default). `--no-banner` removes the banner in each case.
* **Time** is UTC (the standard library has no safe local-offset call).

## Banner

`src/ui/banner.rs` holds two, and only one is shown.

**Window banner** (from the external design brief): a frame cut like a
carving window, from the JPEG start marker `FF D8 FF` at offset `0x0000A000` to
the end marker `FF D9` at `0x0000D133`, around a six-row block-letter name. The
frame is 58 columns and the wordmark 48, so it needs a terminal of 59 columns or
more. Green is the wordmark and the two markers, gray the frame and the text
rows, yellow the disclaimer, which is wrapped to the width rather than cut:

```text
┌── FF D8 FF ────────────────────────────── 0x0000A000 ──┐

    ██╗      █████╗ ███████╗ █████╗ ██████╗ ███████╗
    ██║     ██╔══██╗╚══███╔╝██╔══██╗██╔══██╗██╔════╝
    ██║     ███████║  ███╔╝ ███████║██████╔╝█████╗
    ██║     ██╔══██║ ███╔╝  ██╔══██║██╔══██╗██╔══╝
    ███████╗██║  ██║███████╗██║  ██║██║  ██║███████╗
    ╚══════╝╚═╝  ╚═╝╚══════╝╚═╝  ╚═╝╚═╝  ╚═╝╚══════╝

└── 0x0000D133 ───────────────────────────────── FF D9 ──┘
    Lazare, veni foras                    multi-format
    v0.1.0                FAT/exFAT · NTFS · ext · XFS
```

The design's last row said `FAT32 · NTFS`; the filesystem detection also
reads FAT12/16, exFAT, ext2/3/4 and XFS, so the banner says so (`ext` names the
ext2/3/4 family, to fit the row beside a long version string). A
scan with no `--types` covers every supported signature, so the format row
says `multi-format` instead of listing three; the exact set appears under
`Signatures` in the run configuration and in `lazare signatures`. Every
non-ASCII character is on a whitelist that a test enforces (box drawing, block
elements, `·`), so no character of unknown width can slip into the frame.

**ASCII banner**: the logo is a window carved out of a field of
raw-data noise. Six rows of 58 columns, pure ASCII, one raw string literal per
row, coloured at render time only. It is what every terminal that is not known
to draw the window banner gets, and a terminal narrower than 59 columns gets
only its title row:

```
.:::..'......:..::.:..:.'..:::....:.:..':.::.....'::...::.
..:....:::.:'.:.:..:'::':....:.::.....::'.:::.:.'..''..:..
:.':.  .-----------------------------------.  '..:::..::.:
.:':.  |    L   A   Z   A   R   E   //>    |  :::..:.:..:.
:'.::  '-----------------------------------'  :::':.:::..:
':'..::.::::.:::::.:'.:...::.....::'..:::.:''':'.::::.:::.
```

The ASCII logo was chosen over two drafts: a `#` pixel wordmark over a
`=====/=====` blade rule (clear, but generic) and a noise strip cut by a
diagonal blade around an `FFD8` fragment (on theme, but no name and unreadable
without colour). A Unicode variant was first rejected because telling a UTF-8
console from a legacy one on Windows needs an unsafe Win32 call or one more
dependency; the window banner adds one by choosing from the environment instead (see
*Characters* above) and keeps the ASCII banner for everything the environment
cannot vouch for.

## Samples

Both are real runs of `lazare scan demo.img -o rec --mode raw --no-fs` on the
first 4 MiB of `bench/images/mixed_fat32.img`, which `bench/make_images.py`
generates (`dd if=bench/images/mixed_fat32.img of=demo.img bs=1M count=4`), with the
escape sequences removed. On a terminal the status line is drawn between the
log lines and erased again, so it is not part of a transcript.

On a UTF-8 terminal 100 columns wide:

```text

┌── FF D8 FF ────────────────────────────── 0x0000A000 ──┐

    ██╗      █████╗ ███████╗ █████╗ ██████╗ ███████╗
    ██║     ██╔══██╗╚══███╔╝██╔══██╗██╔══██╗██╔════╝
    ██║     ███████║  ███╔╝ ███████║██████╔╝█████╗
    ██║     ██╔══██║ ███╔╝  ██╔══██║██╔══██╗██╔══╝
    ███████╗██║  ██║███████╗██║  ██║██║  ██║███████╗
    ╚══════╝╚═╝  ╚═╝╚══════╝╚═╝  ╚═╝╚═╝  ╚═╝╚══════╝

└── 0x0000D133 ───────────────────────────────── FF D9 ──┘
    Lazare, veni foras                    multi-format
    v0.1.0                FAT/exFAT · NTFS · ext · XFS


For authorized forensic and educational use only. Always work on a copy.

-- Run configuration ---------------------------------------------------------
  Input      : demo.img
  Size       : 4.00 MiB (4194304 bytes)
  Format     : raw
  Filesystem : not detected (--no-fs)
  Signatures : JPEG, PNG, PDF, DOCX, XLSX, SQLite, PPTX, MP4, ZIP, RAR
  Mode       : raw
  Output     : rec
  Threads    : 4 (auto), chunk 4.00 MiB

[06:43:49] [*] scanning 4.00 MiB in 1 extent(s)
[06:43:49] [*] scan finished: 7 header candidate(s)
[06:43:49] [*] carving 7 candidate(s)
[06:43:49] [*] writing 7 file(s)

    TYPE  OFFSET                         SIZE  VALIDITY    FILE
[+] JPEG  0x001f8800 (2066432)        189 KiB  structural  00001_jpg_00000000001f8800.jpg
[+] JPEG  0x00227e00 (2260480)        580 KiB  structural  00002_jpg_0000000000227e00.jpg
[+] JPEG  0x002b8e00 (2854400)        229 KiB  structural  00003_jpg_00000000002b8e00.jpg
[+] JPEG  0x002f2400 (3089408)        128 KiB  structural  00004_jpg_00000000002f2400.jpg
[+] JPEG  0x00312400 (3220480)        144 KiB  structural  00005_jpg_0000000000312400.jpg
[+] JPEG  0x00336600 (3368448)        279 KiB  structural  00006_jpg_0000000000336600.jpg
[+] JPEG  0x0037c200 (3654144)        528 KiB  partial     00007_jpg_000000000037c200.jpg

-- Results -------------------------------------------------------------------
+------+-------+----------+--------+---------+---------+----------+----------+
| TYPE | FILES | VERIFIED | STRUCT | SUSPECT | PARTIAL | REPAIRED |     SIZE |
+------+-------+----------+--------+---------+---------+----------+----------+
| JPEG |     7 |        0 |      6 |       0 |       1 |        0 | 2.03 MiB |
+------+-------+----------+--------+---------+---------+----------+----------+
  VERIFIED = content checked | STRUCT = structure intact, content not checked
  SUSPECT  = integrity check failed | PARTIAL = salvaged prefix
  REPAIRED = repaired and revalidated
-- Summary -------------------------------------------------------------------
  Status     : finished
  Elapsed    : 172 ms
  Scanned    : 4.00 MiB in 1 extent(s) [raw] at 23.2 MiB/s
  Candidates : 7 examined | 7 carved | 0 rejected
  Recovered  : 7 file(s), 2.03 MiB
  Output     : rec
------------------------------------------------------------------------------
[*] ending @ 06:43:50 UTC /2026-12-13/
```

The same run in a pipe (`2>&1 | cat`). A pipe shows no banner unless
`--color always` asks for one, and then it is the ASCII banner. `--log-file`
receives the same lines after a `# Lazare v... log started ...` header:

```text
-- Run configuration ---------------------------------------
  Version    : 0.1.0
  Input      : demo.img
  Size       : 4.00 MiB (4194304 bytes)
  Format     : raw
  Filesystem : not detected (--no-fs)
  Signatures : JPEG, PNG, PDF, DOCX, XLSX, SQLite, PPTX, MP4, ZIP, RAR
  Mode       : raw
  Output     : rec2
  Threads    : 4 (auto), chunk 4.00 MiB
  Started    : 2026-12-13 06:43:55 UTC
------------------------------------------------------------
[06:43:55] [*] scanning 4.00 MiB in 1 extent(s)
[06:43:55] [*] scan finished: 7 header candidate(s)
[06:43:55] [*] carving 7 candidate(s)
[06:43:55] [*] writing 7 file(s)
[+] JPEG  0x001f8800 (2066432)        189 KiB  structural  00001_jpg_00000000001f8800.jpg
[+] JPEG  0x00227e00 (2260480)        580 KiB  structural  00002_jpg_0000000000227e00.jpg
[+] JPEG  0x002b8e00 (2854400)        229 KiB  structural  00003_jpg_00000000002b8e00.jpg
[+] JPEG  0x002f2400 (3089408)        128 KiB  structural  00004_jpg_00000000002f2400.jpg
[+] JPEG  0x00312400 (3220480)        144 KiB  structural  00005_jpg_0000000000312400.jpg
[+] JPEG  0x00336600 (3368448)        279 KiB  structural  00006_jpg_0000000000336600.jpg
[+] JPEG  0x0037c200 (3654144)        528 KiB  partial     00007_jpg_000000000037c200.jpg
-- Results -------------------------------------------------
+------+-------+----------+--------+---------+---------+----------+----------+
| TYPE | FILES | VERIFIED | STRUCT | SUSPECT | PARTIAL | REPAIRED |     SIZE |
+------+-------+----------+--------+---------+---------+----------+----------+
| JPEG |     7 |        0 |      6 |       0 |       1 |        0 | 2.03 MiB |
+------+-------+----------+--------+---------+---------+----------+----------+
  VERIFIED = content checked | STRUCT = structure intact, content not checked
  SUSPECT  = integrity check failed | PARTIAL = salvaged prefix
  REPAIRED = repaired and revalidated
-- Summary -------------------------------------------------
  Status     : finished
  Elapsed    : 206 ms
  Scanned    : 4.00 MiB in 1 extent(s) [raw] at 19.4 MiB/s
  Candidates : 7 examined | 7 carved | 0 rejected
  Recovered  : 7 file(s), 2.03 MiB
  Output     : rec2
------------------------------------------------------------
[*] ending @ 06:43:55 UTC /2026-12-13/
```
