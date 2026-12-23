#!/usr/bin/env python3
"""Regenerate the images used by README.md and the documentation.

Outputs (all under ``docs/assets/``):

* ``lazare-banner.svg``   - the README banner.
* ``lazare-scan.svg``     - a real ``lazare scan`` terminal session, recorded
  from the release binary on a synthetic FAT32 demo image and rendered to SVG.
* ``social-preview.png``  - a 1280x640 card for the GitHub social preview
  (written only when ``cairosvg`` is installed).

Text is converted to vector outlines with fontTools, so the SVGs look the same
on every machine and need no web fonts.  The script needs Python 3.9+,
``fonttools`` (``python3 -m pip install fonttools``), the Inter and DejaVu Sans
Mono fonts, and a built ``lazare`` binary.  ``script(1)`` from util-linux is
used to give the scan a pseudo-terminal, so the recording shows the banner and
colours exactly as an examiner sees them.

Usage:
    cargo build --release --locked
    python3 scripts/readme_assets.py --lazare target/release/lazare
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import shlex
import sqlite3
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path
from xml.sax.saxutils import escape

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.ttLib import TTFont

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "docs" / "assets"

FONT_DIRS = [
    Path("/usr/share/fonts/opentype/inter"),
    Path("/usr/share/fonts/truetype/dejavu"),
    Path("/usr/local/share/fonts"),
    Path.home() / ".local/share/fonts",
    Path("/Library/Fonts"),
]


def find_font(name: str) -> Path:
    env = os.environ.get("LAZARE_FONT_DIR")
    dirs = ([Path(env)] if env else []) + FONT_DIRS
    for d in dirs:
        candidate = d / name
        if candidate.exists():
            return candidate
    raise SystemExit(f"font not found: {name} (set LAZARE_FONT_DIR)")


class Glyphs:
    """Emit text as <use> references to glyph outlines defined once."""

    def __init__(self) -> None:
        self.fonts: dict[str, TTFont] = {}
        self.defs: dict[str, str] = {}

    def font(self, name: str) -> TTFont:
        if name not in self.fonts:
            self.fonts[name] = TTFont(str(find_font(name)))
        return self.fonts[name]

    def _glyph_id(self, fname: str, ch: str) -> tuple[str | None, float]:
        font = self.font(fname)
        cmap = font.getBestCmap()
        gname = cmap.get(ord(ch))
        if gname is None:
            gname = cmap.get(ord("?"))
        advance = font["hmtx"][gname][0]
        key = f"g{hashlib.sha1((fname + gname).encode()).hexdigest()[:8]}"
        if key not in self.defs:
            pen = SVGPathPen(font.getGlyphSet())
            font.getGlyphSet()[gname].draw(pen)
            d = pen.getCommands()
            self.defs[key] = d
        return (key if self.defs[key] else None), advance

    def width(self, text: str, fname: str, size: float, spacing: float = 0) -> float:
        upm = self.font(fname)["head"].unitsPerEm
        total = 0.0
        for ch in text:
            _, adv = self._glyph_id(fname, ch)
            total += adv * size / upm + spacing
        return total - spacing if text else 0.0

    def text(self, text: str, x: float, y: float, fname: str, size: float,
             fill: str, spacing: float = 0, opacity: float | None = None) -> str:
        upm = self.font(fname)["head"].unitsPerEm
        s = size / upm
        parts = []
        cx = x
        for ch in text:
            key, adv = self._glyph_id(fname, ch)
            if key is not None and not ch.isspace():
                parts.append(
                    f'<use href="#{key}" transform="translate({cx:.2f} {y:.2f}) scale({s:.5f} {-s:.5f})"/>'
                )
            cx += adv * s + spacing
        op = f' opacity="{opacity}"' if opacity is not None else ""
        return f'<g fill="{fill}"{op}>' + "".join(parts) + "</g>"

    def defs_xml(self) -> str:
        return "<defs>" + "".join(
            f'<path id="{k}" d="{d}"/>' for k, d in self.defs.items() if d
        ) + "</defs>"


INTER_XB = "Inter-ExtraBold.otf"
INTER_SB = "Inter-SemiBold.otf"
INTER_MD = "Inter-Medium.otf"
INTER_MI = "Inter-MediumItalic.otf"
MONO = "DejaVuSansMono.ttf"
MONO_B = "DejaVuSansMono-Bold.ttf"

GREEN = "#3fb950"
GREEN_DIM = "#238636"
BLUE = "#58a6ff"
FG = "#e6edf3"
MUTED = "#8b949e"
BG0 = "#0b1117"
BG1 = "#111b26"


def hex_rows(seed: str, rows: int, cols: int) -> list[str]:
    out = []
    data = b""
    counter = 0
    while len(data) < rows * cols:
        data += hashlib.sha256(f"{seed}{counter}".encode()).digest()
        counter += 1
    for r in range(rows):
        chunk = data[r * cols:(r + 1) * cols]
        out.append(" ".join(f"{b:02X}" for b in chunk))
    return out


def banner_body(g: Glyphs, w: int, h: int, social: bool = False) -> str:
    """Draw the Lazare banner; ``social`` lays it out for a 1280x640 card."""
    parts = []
    parts.append(
        f'<linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">'
        f'<stop offset="0" stop-color="{BG0}"/><stop offset="1" stop-color="{BG1}"/>'
        f'</linearGradient>'
        f'<radialGradient id="glow" cx="0.22" cy="0.35" r="0.6">'
        f'<stop offset="0" stop-color="{GREEN}" stop-opacity="0.16"/>'
        f'<stop offset="1" stop-color="{GREEN}" stop-opacity="0"/></radialGradient>'
    )
    defs_extra = "".join(parts)
    body = [f'<rect width="{w}" height="{h}" rx="{0 if social else 18}" fill="url(#bg)"/>',
            f'<rect width="{w}" height="{h}" rx="{0 if social else 18}" fill="url(#glow)"/>']

    # Faint hex dump across the whole card: the raw bytes of a disk image.
    rows = hex_rows("lazare", 30, 44)
    line_h = 21
    for i, row in enumerate(rows):
        y = 26 + i * line_h
        if y > h + 10:
            break
        body.append(g.text(row, 24, y, MONO, 12.5, MUTED, opacity=0.06))

    top = 92 if not social else 182
    left, right = 88, w - 88
    bottom = top + 218
    # Carving window: the header and footer bytes bracket the recovered file,
    # as in lazare's own terminal banner.
    lab = 17
    hdr_txt, hdr_off = "FF D8 FF", "0x0000A000"
    ftr_txt, ftr_off = "FF D9", "0x0000D133"
    hw = g.width(hdr_txt, MONO_B, lab)
    ow = g.width(hdr_off, MONO, lab)
    fw = g.width(ftr_txt, MONO_B, lab)
    fow = g.width(ftr_off, MONO, lab)
    pad = 12
    stroke = f'stroke="{GREEN}" stroke-width="2.5" fill="none" stroke-linecap="round"'
    stroke_dim = f'stroke="{MUTED}" stroke-opacity="0.55" stroke-width="2" fill="none" stroke-linecap="round"'
    a = left + 34
    body.append(f'<path d="M{left} {top + 26} V{top} H{a - pad}" {stroke}/>')
    body.append(g.text(hdr_txt, a, top + 6, MONO_B, lab, GREEN))
    body.append(f'<path d="M{a + hw + pad} {top} H{right - 34 - ow - pad}" {stroke_dim}/>')
    body.append(g.text(hdr_off, right - 34 - ow, top + 6, MONO, lab, MUTED))
    body.append(f'<path d="M{right - 34 + pad} {top} H{right} V{top + 26}" {stroke}/>')
    body.append(f'<path d="M{left} {bottom - 26} V{bottom} H{a - pad}" {stroke}/>')
    body.append(g.text(ftr_off, a, bottom + 6, MONO, lab, MUTED))
    body.append(f'<path d="M{a + fow + pad} {bottom} H{right - 34 - fw - pad}" {stroke_dim}/>')
    body.append(g.text(ftr_txt, right - 34 - fw, bottom + 6, MONO_B, lab, GREEN))
    body.append(f'<path d="M{right - 34 + pad} {bottom} H{right} V{bottom - 26}" {stroke}/>')

    # Wordmark, tagline and one-line description.
    tx = left + 52
    body.append(g.text("Lazare", tx, top + 118, INTER_XB, 104, FG, spacing=-2.5))
    body.append(g.text("Lazare, veni foras", tx + 4, top + 160, INTER_MI, 27, GREEN))
    body.append(g.text("Filesystem-aware file carving for digital forensics",
                       tx + 4, top + 192, INTER_MD, 19, "#c9d1d9"))

    # Cluster map: allocated clusters are skipped, free clusters are scanned,
    # carved files light up inside the free space.
    cols, crow = 18, 7
    cell, gap = 15, 5
    gx = right - 48 - cols * (cell + gap) + gap
    gy = top + 45
    allocated = {(r, c) for r in range(crow) for c in range(cols)
                 if (r * 7 + c * 3) % 11 in (0, 1, 5) or (r in (0, 1) and c < 6)}
    carved = set()
    for r, c0, n in [(2, 7, 6), (3, 2, 4), (4, 10, 7), (5, 1, 3), (6, 6, 5)]:
        for c in range(c0, min(cols, c0 + n)):
            carved.add((r, c))
            allocated.discard((r, c))
    for r in range(crow):
        for c in range(cols):
            x = gx + c * (cell + gap)
            y = gy + r * (cell + gap)
            if (r, c) in carved:
                body.append(f'<rect x="{x}" y="{y}" width="{cell}" height="{cell}" rx="3" fill="{GREEN}"/>')
            elif (r, c) in allocated:
                body.append(f'<rect x="{x}" y="{y}" width="{cell}" height="{cell}" rx="3" fill="#30363d"/>')
            else:
                body.append(f'<rect x="{x}" y="{y}" width="{cell}" height="{cell}" rx="3" fill="none" stroke="{GREEN_DIM}" stroke-opacity="0.7" stroke-width="1.5"/>')

    # Format and filesystem chips.
    chips_y = bottom + 50
    cx = left
    def chip(label: str, colour: str, x: float) -> float:
        size = 15.5
        tw = g.width(label, INTER_SB, size)
        wpx = tw + 26
        body.append(f'<rect x="{x}" y="{chips_y - 22}" width="{wpx:.1f}" height="32" rx="16" '
                    f'fill="{colour}" fill-opacity="0.10" stroke="{colour}" stroke-opacity="0.55" stroke-width="1.3"/>')
        body.append(g.text(label, x + 13, chips_y - 0.5, INTER_SB, size, colour))
        return x + wpx + 10
    # Formats on the first row, filesystems and containers on the second.
    for label in ["JPEG", "PNG", "PDF", "DOCX", "XLSX", "PPTX", "SQLite", "MP4", "ZIP", "RAR"]:
        cx = chip(label, GREEN, cx)
    chips_y += 44
    cx = left
    for label in ["FAT12/16/32", "exFAT", "NTFS", "ext2/3/4", "XFS", "E01 · VHD · VMDK"]:
        cx = chip(label, BLUE, cx)
    if social:
        body.append(g.text("github.com/logosnexus/lazare", left, h - 52, INTER_MD, 22, MUTED))
    return defs_extra, "".join(body)


def write_banner(path: Path, w: int = 1280, h: int = 464, social: bool = False) -> str:
    g = Glyphs()
    extra, body = banner_body(g, w, h, social)
    title = "Lazare - filesystem-aware file carving for digital forensics"
    svg = (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" '
        f'role="img" aria-labelledby="t">'
        f'<title id="t">{escape(title)}</title>'
        + g.defs_xml().replace("</defs>", extra + "</defs>")
        + body + "</svg>\n"
    )
    path.write_text(svg)
    return svg


# --------------------------------------------------------------------------
# Demo image and terminal recording
# --------------------------------------------------------------------------

def make_docx() -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml",
                   '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                   '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
                   '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
                   '<Default Extension="xml" ContentType="application/xml"/>'
                   '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
                   '</Types>')
        z.writestr("_rels/.rels",
                   '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                   '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
                   '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
                   '</Relationships>')
        paras = "".join(f"<w:p><w:r><w:t>Quarterly notes, paragraph {i}.</w:t></w:r></w:p>" for i in range(1, 400))
        z.writestr("word/document.xml",
                   '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                   '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
                   f'<w:body>{paras}</w:body></w:document>')
    return buf.getvalue()


def make_xlsx() -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml",
                   '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                   '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
                   '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
                   '<Default Extension="xml" ContentType="application/xml"/>'
                   '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
                   '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
                   '</Types>')
        z.writestr("_rels/.rels",
                   '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                   '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
                   '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>'
                   '</Relationships>')
        z.writestr("xl/workbook.xml",
                   '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                   '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" '
                   'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
                   '<sheets><sheet name="Ledger" sheetId="1" r:id="rId1"/></sheets></workbook>')
        z.writestr("xl/_rels/workbook.xml.rels",
                   '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                   '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
                   '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>'
                   '</Relationships>')
        rows = "".join(f'<row r="{i}"><c r="A{i}"><v>{i * 37}</v></c><c r="B{i}"><v>{i * 11}</v></c></row>'
                       for i in range(1, 600))
        z.writestr("xl/worksheets/sheet1.xml",
                   '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                   '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
                   f'<sheetData>{rows}</sheetData></worksheet>')
    return buf.getvalue()


def make_sqlite(tmp: Path) -> bytes:
    db = tmp / "demo.sqlite"
    con = sqlite3.connect(db)
    con.execute("CREATE TABLE messages (id INTEGER PRIMARY KEY, sender TEXT, body TEXT)")
    con.executemany("INSERT INTO messages (sender, body) VALUES (?, ?)",
                    [(f"user{i % 7}", f"message number {i} " * 4) for i in range(400)])
    con.commit()
    con.close()
    return db.read_bytes()


def build_demo_image(out: Path, tmp: Path) -> Path:
    """Write a 16 MiB FAT32 volume whose free clusters hold deleted files.

    The layout follows bench/run_benchmark.py's no-root smoke image: boot
    sector, two FATs and file bytes placed directly in the data area.  Deleted
    files sit in clusters marked free; one kept file is marked allocated and
    must not be recovered from unallocated space.
    """
    corpus = ROOT / "bench" / "corpus"
    fixtures = ROOT / "tests" / "fixtures"
    deleted = [
        ("jpeg/jpeg_09_small_320x240.jpg", None),
        ("jpeg/jpeg_04_grayscale_512x512.jpg", None),
        ("png/png_05_1bit_400x300.png", None),
        ("png/png_10_palette_320x240.png", None),
        ("pdf/pdf_03_text_2pages.pdf", None),
        ("pdf/pdf_04_incremental.pdf", None),
        (None, make_docx()),
        (None, make_xlsx()),
        (None, make_sqlite(tmp)),
        # D-142 formats: the committed test fixtures (tests/fixtures/make_d142.py).
        (None, (fixtures / "d142_pptx.pptx").read_bytes()),
        (None, (fixtures / "d142_h264.mp4").read_bytes()),
        (None, (fixtures / "d142_deflate.zip").read_bytes()),
        (None, (fixtures / "d142_rar5.rar").read_bytes()),
    ]
    kept = (corpus / "png/png_07_small_200x150.png").read_bytes()

    bps, spc = 512, 8
    cluster_size = bps * spc
    reserved, num_fats, fat_sectors = 32, 2, 128
    total_sectors = 32768  # 16 MiB
    data_start = reserved + num_fats * fat_sectors
    image = bytearray(total_sectors * bps)
    boot = bytearray(512)
    boot[0:3] = b"\xEB\x58\x90"
    boot[3:11] = b"MSWIN4.1"
    boot[0x0B:0x0D] = bps.to_bytes(2, "little")
    boot[0x0D] = spc
    boot[0x0E:0x10] = reserved.to_bytes(2, "little")
    boot[0x10] = num_fats
    boot[0x15] = 0xF8
    boot[0x18:0x1A] = (63).to_bytes(2, "little")
    boot[0x1A:0x1C] = (255).to_bytes(2, "little")
    boot[0x20:0x24] = total_sectors.to_bytes(4, "little")
    boot[0x24:0x28] = fat_sectors.to_bytes(4, "little")
    boot[0x2C:0x30] = (2).to_bytes(4, "little")
    boot[0x30:0x32] = (1).to_bytes(2, "little")
    boot[0x32:0x34] = (6).to_bytes(2, "little")
    boot[0x40] = 0x80
    boot[0x42] = 0x29
    boot[0x43:0x47] = bytes.fromhex("c0ffee01")
    boot[0x47:0x52] = b"EVIDENCE   "
    boot[0x52:0x5A] = b"FAT32   "
    boot[510:512] = b"\x55\xAA"
    image[0:512] = boot
    fat = bytearray(fat_sectors * bps)
    fat[0:4] = (0x0FFFFFF8).to_bytes(4, "little")
    fat[4:8] = (0x0FFFFFFF).to_bytes(4, "little")
    fat[8:12] = (0x0FFFFFFF).to_bytes(4, "little")

    def place(cluster: int, data: bytes) -> int:
        off = (data_start + (cluster - 2) * spc) * bps
        image[off:off + len(data)] = data
        return max(1, -(-len(data) // cluster_size))

    cursor = 3
    for i, (rel, data) in enumerate(deleted):
        data = data if data is not None else (corpus / rel).read_bytes()
        cursor += place(cursor, data) + 2
        if i == 3:
            n = place(cursor, kept)
            for k in range(n):
                c = cursor + k
                nxt = 0x0FFFFFFF if k == n - 1 else c + 1
                fat[c * 4:c * 4 + 4] = nxt.to_bytes(4, "little")
            cursor += n + 2
    fo = reserved * bps
    image[fo:fo + len(fat)] = fat
    image[fo + len(fat):fo + 2 * len(fat)] = fat
    path = out / "evidence.img"
    path.write_bytes(image)
    return path


def record_scan(lazare: Path, workdir: Path, cols: int) -> str:
    cmd = f"{shlex.quote(str(lazare))} scan evidence.img -o recovered --manifest --json-report report.json"
    env = dict(os.environ, LANG="C.UTF-8", LC_ALL="C.UTF-8", TERM="xterm-256color",
               COLUMNS=str(cols), TZ="UTC")
    env.pop("NO_COLOR", None)
    inner = f"stty cols {cols} rows 80; {cmd}"
    res = subprocess.run(["script", "-qec", inner, "/dev/null"], cwd=workdir, env=env,
                         capture_output=True)
    if res.returncode != 0:
        sys.stderr.write(res.stdout.decode(errors="replace"))
        raise SystemExit(f"lazare scan failed with exit code {res.returncode}")
    return res.stdout.decode("utf-8", errors="replace")


ANSI = {"32": GREEN, "33": "#d29922", "90": "#7d8590", "31": "#f85149", "36": "#39c5cf"}


def emulate(raw: str) -> list[list[tuple[str, str, bool]]]:
    """Replay text with SGR colours, CR and LF into a grid of cells."""
    lines: list[list[tuple[str, str, bool]]] = [[]]
    col = 0
    colour, bold = FG, False
    i = 0
    while i < len(raw):
        ch = raw[i]
        if ch == "\x1b":
            m = re.match(r"\x1b\[([0-9;]*)m", raw[i:])
            if m:
                for code in (m.group(1) or "0").split(";"):
                    if code in ("", "0"):
                        colour, bold = FG, False
                    elif code == "1":
                        bold = True
                    elif code in ANSI:
                        colour = ANSI[code]
                i += m.end()
                continue
            i += 1
            continue
        if ch == "\r":
            col = 0
        elif ch == "\n":
            lines.append([])
            col = 0
        else:
            line = lines[-1]
            while len(line) < col:
                line.append((" ", FG, False))
            cell = (ch, colour, bold)
            if col < len(line):
                line[col] = cell
            else:
                line.append(cell)
            col += 1
        i += 1
    out = []
    for line in lines:
        while line and line[-1][0] == " ":
            line.pop()
        out.append(line)
    while out and not out[0]:
        out.pop(0)
    while out and not out[-1]:
        out.pop()
    # Collapse runs of blank lines left behind by cleared status lines.
    collapsed = []
    for line in out:
        if not line and collapsed and not collapsed[-1]:
            continue
        collapsed.append(line)
    return collapsed


def write_terminal(path: Path, lines, prompt: str, cols: int) -> None:
    g = Glyphs()
    size = 13.5
    cw = g.width("M", MONO, size)
    lh = 17
    padx, top = 22, 58
    width = int(padx * 2 + cw * cols)
    height = int(top + lh * (len(lines) + 2) + 18)
    body = [
        f'<rect width="{width}" height="{height}" rx="12" fill="#0d1117"/>',
        f'<rect x="0.5" y="0.5" width="{width - 1}" height="{height - 1}" rx="12" fill="none" stroke="#30363d"/>',
        f'<path d="M0 12a12 12 0 0 1 12-12h{width - 24}a12 12 0 0 1 12 12v22H0z" fill="#161b22"/>',
        f'<circle cx="22" cy="17" r="6" fill="#ff5f57"/><circle cx="42" cy="17" r="6" fill="#febc2e"/>'
        f'<circle cx="62" cy="17" r="6" fill="#28c840"/>',
    ]
    t = "lazare scan"
    body.append(g.text(t, width / 2 - g.width(t, INTER_SB, 13) / 2, 22, INTER_SB, 13, MUTED))
    y = top
    body.append(g.text("$ ", padx, y, MONO_B, size, GREEN))
    body.append(g.text(prompt, padx + 2 * cw, y, MONO, size, FG))
    y += lh * 2
    for line in lines:
        x = padx
        run, run_colour, run_bold, run_x = "", None, None, x
        for ch, colour, bold in line + [("\0", None, None)]:
            if (colour, bold) != (run_colour, run_bold) or ch == "\0":
                if run.strip():
                    body.append(g.text(run, run_x, y, MONO_B if run_bold else MONO, size, run_colour, spacing=0))
                run, run_colour, run_bold, run_x = "", colour, bold, x
            if ch != "\0":
                run += ch
                x += cw
        y += lh
    svg = (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}" role="img" aria-labelledby="t">'
        f'<title id="t">lazare scan recovering deleted files from a FAT32 image</title>'
        + g.defs_xml() + "".join(body) + "</svg>\n"
    )
    path.write_text(svg)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--lazare", type=Path, default=ROOT / "target/release/lazare")
    parser.add_argument("--cols", type=int, default=100)
    args = parser.parse_args()
    ASSETS.mkdir(parents=True, exist_ok=True)

    write_banner(ASSETS / "lazare-banner.svg")
    social = write_banner(ASSETS / ".social.svg", 1280, 640, social=True)
    try:
        import cairosvg  # type: ignore
        cairosvg.svg2png(bytestring=social.encode(), write_to=str(ASSETS / "social-preview.png"))
    except ImportError:
        print("cairosvg not installed: social-preview.png not regenerated", file=sys.stderr)
    (ASSETS / ".social.svg").unlink()

    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        build_demo_image(tmp, tmp)
        raw = record_scan(args.lazare.resolve(), tmp, args.cols)
        lines = emulate(raw)
        report = json.loads((tmp / "report.json").read_text())
    write_terminal(ASSETS / "lazare-scan.svg", lines,
                   "lazare scan evidence.img -o recovered --manifest --json-report report.json",
                   args.cols)
    files = report.get("files", [])
    print(f"wrote {ASSETS.relative_to(ROOT)}: banner, social preview, scan ({len(files)} files carved)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
