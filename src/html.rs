#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! A self-contained HTML report for choosing which recovered files to keep.
//!
//! The page has no script, loads nothing from the network (its content
//! security policy says so) and embeds every preview as a `data:` URI, so it
//! can be mailed or archived next to the case.  Every string that came from an
//! image (original names, EXIF text, notes) is HTML-escaped; the previews are
//! decoded from the carved files themselves, within the bounds in
//! [`HtmlOptions`].  Photos are grouped by camera and capture day when their
//! EXIF says so, which is usually how someone looks for "the holiday pictures".

pub mod exif;
pub mod thumb;

use crate::scan::{CarvedFile, ScanReport};
use crate::signatures::{FileType, Validity};
use crate::util::{create_private_temp, human_size};
use anyhow::{Context, Result};
use exif::ExifInfo;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use thumb::{base64, Thumb};

/// Bounds on the work a report may do.
#[derive(Debug, Clone, Copy)]
pub struct HtmlOptions {
    /// Most previews decoded and embedded.
    pub max_thumbnails: usize,
    /// Longest side of a preview, in pixels.
    pub thumb_side: u32,
    /// Largest carved file read for a preview.
    pub max_source_bytes: u64,
    /// Most carved bytes read in total for previews.
    pub max_decoded_bytes: u64,
    /// D-135: most memory one preview decode may use.
    pub max_decode_memory: u64,
    /// D-537 (R1): most bytes read in total to find camera (EXIF) lines.
    pub max_exif_bytes: u64,
    /// D-144 (LZ-15): the `--sync` durability policy for the page.
    pub sync: crate::scan::SyncMode,
}

impl Default for HtmlOptions {
    fn default() -> Self {
        Self {
            max_thumbnails: 400,
            thumb_side: 128,
            max_source_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 256 * 1024 * 1024,
            max_decode_memory: thumb::DEFAULT_PREVIEW_MEMORY,
            max_exif_bytes: 256 * 1024 * 1024,
            sync: crate::scan::SyncMode::default(),
        }
    }
}

/// What the page ended up containing.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HtmlSummary {
    /// Files listed.
    pub cards: usize,
    /// Files that got a preview.
    pub thumbnails: usize,
    /// Image files left without a preview because a bound was reached.
    pub budget_skipped: usize,
    /// JPEG files whose camera details were not read because the EXIF read
    /// bound was reached.
    pub exif_skipped: usize,
    /// Sections of the page.
    pub groups: usize,
}

/// Bytes of a JPEG that are read to find its EXIF block.
const EXIF_PREFIX: u64 = 128 * 1024;

/// Escape text for an HTML text node or a double-quoted attribute.
///
/// Control characters and the bidirectional overrides that can make a file
/// name read differently from what it is are replaced rather than passed on.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' | '\t' => out.push(' '),
            // D-655: the same reordering characters as the terminal.
            c if c.is_control() || crate::ui::term::is_reordering(c) => {
                out.push('\u{FFFD}');
            }
            c => out.push(c),
        }
    }
    out
}

/// Percent-encode one path component for use in a `href`.
fn url_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// The path of `target` seen from the directory `from`, as a relative URL.
fn relative_url(from: &Path, target: &Path) -> Option<String> {
    let from = std::fs::canonicalize(from).ok()?;
    let target = std::fs::canonicalize(target).ok()?;
    let from: Vec<Component<'_>> = from.components().collect();
    let target: Vec<Component<'_>> = target.components().collect();
    let common = from.iter().zip(&target).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in from.iter().skip(common) {
        parts.push("..".to_string());
    }
    for part in target.iter().skip(common) {
        parts.push(url_component(&part.as_os_str().to_string_lossy()));
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Where a carved file is: rows record a name relative to the output
/// directory (an absolute path would also work, as `join` keeps it).
fn locate(file: &CarvedFile, report: &ScanReport) -> Option<PathBuf> {
    let path = Path::new(&report.output_dir).join(&file.path);
    path.is_file().then_some(path)
}

fn read_prefix(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .ok()?
        .take(limit)
        .read_to_end(&mut data)
        .ok()?;
    Some(data)
}

fn validity_class(validity: Validity) -> &'static str {
    match validity {
        Validity::Verified => "verified",
        Validity::Structural => "structural",
        Validity::Suspect => "suspect",
        Validity::Partial => "partial",
        Validity::Repaired => "repaired",
    }
}

/// One listed file together with what was read from it.
struct Card<'a> {
    file: &'a CarvedFile,
    path: Option<PathBuf>,
    exif: Option<ExifInfo>,
    thumb: Option<Thumb>,
}

/// Ordering key of a section: cameras first, then the other image kinds.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    class: u8,
    title: String,
    day: String,
}

fn group_key(card: &Card<'_>) -> GroupKey {
    if let Some(camera) = card.exif.as_ref().and_then(ExifInfo::camera) {
        let day = card
            .exif
            .as_ref()
            .and_then(ExifInfo::day)
            .map_or_else(|| "date unknown".to_string(), str::to_string);
        return GroupKey {
            class: 0,
            title: camera,
            day,
        };
    }
    let (class, title) = match card.file.file_type {
        FileType::Jpeg => (1, "JPEG without camera metadata"),
        FileType::Png => (2, "PNG images"),
        FileType::Pdf => (3, "PDF documents"),
        FileType::Docx => (4, "Word documents"),
        FileType::Xlsx => (5, "Excel workbooks"),
        FileType::Sqlite => (6, "SQLite databases"),
        FileType::Pptx => (7, "PowerPoint presentations"),
        FileType::Mp4 => (8, "MP4 videos"),
        FileType::Zip => (9, "ZIP archives"),
        FileType::Rar => (10, "RAR archives"),
        FileType::Custom => (11, "Custom signatures"),
    };
    GroupKey {
        class,
        title: title.to_string(),
        day: String::new(),
    }
}

/// What `gather` left out because a bound was reached.
struct Skipped {
    previews: usize,
    exif: usize,
}

fn gather<'a>(report: &'a ScanReport, opts: &HtmlOptions) -> (Vec<Card<'a>>, Skipped) {
    // D-537 (R1): the EXIF reads share one total bound, as previews do, so a
    // run with many JPEGs does not read 128 KiB of each to build the page.
    let (mut exif_used, mut exif_skipped) = (0u64, 0usize);
    let mut cards: Vec<Card<'a>> = report
        .files
        .iter()
        .map(|file| {
            let path = locate(file, report);
            let mut exif = None;
            if file.file_type == FileType::Jpeg {
                if let Some(p) = path.as_deref() {
                    let want = file.carved_size.clamp(1, EXIF_PREFIX);
                    if exif_used.saturating_add(want) > opts.max_exif_bytes {
                        exif_skipped += 1;
                    } else {
                        exif_used = exif_used.saturating_add(want);
                        exif = read_prefix(p, want)
                            .and_then(|bytes| contained(|| exif::parse_jpeg(&bytes)));
                    }
                }
            }
            Card {
                file,
                path,
                exif,
                thumb: None,
            }
        })
        .collect();
    // Previews follow the order the page shows, so the budget is spent on the
    // top of the page first.
    let mut order: Vec<usize> = (0..cards.len()).collect();
    order.sort_by_cached_key(|index| {
        cards
            .get(*index)
            .map(|card| (group_key(card), card.file.seq))
    });
    let (mut made, mut skipped, mut bytes_used) = (0usize, 0usize, 0u64);
    for index in order {
        let Some(card) = cards.get_mut(index) else {
            continue;
        };
        if !matches!(card.file.file_type, FileType::Jpeg | FileType::Png) {
            continue;
        }
        let Some(path) = card.path.clone() else {
            continue;
        };
        let size = card.file.carved_size.max(1);
        if made >= opts.max_thumbnails
            || size > opts.max_source_bytes
            || bytes_used.saturating_add(size) > opts.max_decoded_bytes
        {
            skipped += 1;
            continue;
        }
        bytes_used = bytes_used.saturating_add(size);
        card.thumb = read_prefix(&path, opts.max_source_bytes).and_then(|bytes| {
            contained(|| {
                test_panic_probe();
                thumb::thumbnail(
                    card.file.file_type,
                    &bytes,
                    opts.thumb_side,
                    opts.max_decode_memory,
                )
            })
        });
        made += usize::from(card.thumb.is_some());
    }
    (
        cards,
        Skipped {
            previews: skipped,
            exif: exif_skipped,
        },
    )
}

/// D-163: run one preview step on carved (hostile) bytes so that a panic in
/// a decoder costs that file its preview or camera line, not the report. The
/// release profile unwinds on panic, which is what makes this work.
fn contained<T>(step: impl FnOnce() -> Option<T>) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(step))
        .ok()
        .flatten()
}

#[cfg(feature = "test-hooks")]
static TEST_PANIC_IN_THUMBNAIL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test-only seam: make every preview decode panic. Present only with the
/// non-default `test-hooks` feature.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn set_test_panic_in_thumbnail(enabled: bool) {
    TEST_PANIC_IN_THUMBNAIL.store(enabled, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(feature = "test-hooks")]
fn test_panic_probe() {
    assert!(
        !TEST_PANIC_IN_THUMBNAIL.load(std::sync::atomic::Ordering::SeqCst),
        "test-only panic injected in a preview decode"
    );
}

#[cfg(not(feature = "test-hooks"))]
#[inline(always)]
fn test_panic_probe() {}

/// D-843: the brand marks of the page, drawn for it and kept small. They are
/// embedded as `data:` images, so the page still loads nothing.
const LOGO_SVG: &str = include_str!("html/assets/logo.svg");
const BANNER_SVG: &str = include_str!("html/assets/banner.svg");

const STYLE: &str = "\
:root{color-scheme:light dark;--bg:#f6f8fa;--fg:#1f2328;--mut:#59636e;--line:#d1d9e0;--card:#fff;--soft:#eef1f4;\
--ok:#1a7f37;--info:#0969da;--fix:#8250df;--warn:#9a6700;--bad:#bc4c00;--brand:#3fb950}\
@media(prefers-color-scheme:dark){:root{--bg:#0d1117;--fg:#e6edf3;--mut:#9198a1;--line:#30363d;--card:#151b23;--soft:#1c232c;\
--ok:#3fb950;--info:#58a6ff;--fix:#a371f7;--warn:#d29922;--bad:#f0883e}}\
*{box-sizing:border-box}\
body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.5 -apple-system,BlinkMacSystemFont,\"Segoe UI\",system-ui,sans-serif}\
code,.mono{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:12.5px}\
header.banner{position:relative;overflow:hidden;background:#0d1117;color:#e6edf3;border-bottom:3px solid var(--brand)}\
header.banner img.art{position:absolute;inset:0;width:100%;height:100%;object-fit:cover;object-position:right center}\
header.banner div.head{position:relative;display:flex;gap:20px;align-items:center;max-width:1180px;margin:0 auto;padding:34px 40px 30px}\
header.banner img.logo{flex:none;width:64px;height:64px}\
header.banner p.kicker{margin:0;color:#3fb950;font:700 12px/1.4 ui-monospace,Menlo,Consolas,monospace;letter-spacing:.14em;text-transform:uppercase}\
header.banner h1{margin:2px 0 4px;font-size:28px;line-height:1.2;word-break:break-all}\
header.banner p.tag{margin:0;color:#9198a1}\
header.banner span.state{display:inline-block;margin-top:10px;padding:2px 10px;border-radius:12px;font-size:12px;font-weight:600;border:1px solid #3fb950;color:#3fb950}\
header.banner span.state.stopped{border-color:#d29922;color:#d29922}\
main{max-width:1180px;margin:0 auto;padding:24px 40px 8px}\
section.panel{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:18px 20px;margin:0 0 18px}\
section.panel>h2,main>h2{font-size:16px;margin:0 0 12px}\
.meta,.note{color:var(--mut)}\
div.kpis{display:flex;flex-wrap:wrap;gap:12px;margin:0 0 18px}\
div.kpi{flex:1 1 140px;background:var(--card);border:1px solid var(--line);border-top:3px solid var(--line);border-radius:10px;padding:12px 14px}\
div.kpi strong{display:block;font-size:26px;line-height:1.2}\
div.kpi span{color:var(--mut);font-size:12px}\
div.kpi.verified{border-top-color:var(--ok)}div.kpi.structural{border-top-color:var(--info)}\
div.kpi.review{border-top-color:var(--warn)}div.kpi.repaired{border-top-color:var(--fix)}div.kpi.brand{border-top-color:var(--brand)}\
div.bar{display:flex;height:14px;border-radius:7px;overflow:hidden;background:var(--soft)}\
div.bar.small{height:8px;min-width:90px}\
div.bar span{display:block;height:100%}\
div.bar span.verified,ul.legend span.verified{background:var(--ok)}div.bar span.structural,ul.legend span.structural{background:var(--info)}\
div.bar span.repaired,ul.legend span.repaired{background:var(--fix)}div.bar span.suspect,ul.legend span.suspect{background:var(--warn)}\
div.bar span.partial,ul.legend span.partial{background:var(--bad)}\
ul.legend{display:flex;flex-wrap:wrap;gap:6px 18px;list-style:none;padding:0;margin:10px 0 0;font-size:12px;color:var(--mut)}\
ul.legend span{display:inline-block;width:10px;height:10px;border-radius:2px;margin-right:6px;vertical-align:-1px}\
div.cols{display:flex;flex-wrap:wrap;gap:18px;margin:0 0 18px}\
div.cols section.panel{flex:1 1 340px;margin:0;min-width:0}\
div.scroll{overflow-x:auto}\
table{width:100%;border-collapse:collapse;font-size:13px}\
th,td{padding:6px 8px;border-bottom:1px solid var(--line);text-align:left;vertical-align:middle}\
th{color:var(--mut);font-weight:600;font-size:12px}\
td.num,th.num{text-align:right;font-variant-numeric:tabular-nums}\
tr:last-child td{border-bottom:0}\
table.facts th{width:34%;font-weight:500}\
table.facts td{word-break:break-all}\
.warn,div.note{border-left:3px solid var(--warn);background:var(--soft);border-radius:0 6px 6px 0;padding:6px 12px;margin:6px 0}\
div.note{border-left-color:var(--line)}\
.warn strong,div.note strong{font-family:ui-monospace,Menlo,Consolas,monospace;font-size:12px;margin-right:6px}\
nav ul{display:flex;flex-wrap:wrap;gap:8px;list-style:none;padding:0;margin:0}\
nav li{border:1px solid var(--line);border-radius:14px;padding:2px 10px;background:var(--soft);font-size:13px}\
nav a{color:inherit;text-decoration:none;font-weight:600}\
h2[id]{font-size:17px;margin:26px 0 6px;padding-bottom:6px;border-bottom:1px solid var(--line)}\
h3{font-size:13px;margin:14px 0 8px;color:var(--mut);font-weight:600}\
.grid{display:flex;flex-wrap:wrap;gap:14px}\
figure{flex:0 0 calc(25% - 11px);min-width:0;margin:0;background:var(--card);border:1px solid var(--line);border-radius:10px;overflow:hidden}\
figure a.pic{display:flex;align-items:center;justify-content:center;height:150px;background:var(--soft);border-bottom:1px solid var(--line)}\
figure img{max-width:100%;max-height:150px}.ph{font:700 13px/1 ui-monospace,Menlo,Consolas,monospace;letter-spacing:.08em;color:var(--mut)}\
figcaption{padding:10px 12px;overflow-wrap:anywhere}figcaption strong{display:block;margin-bottom:4px}\
dl{margin:8px 0 0;display:grid;grid-template-columns:auto 1fr;gap:2px 10px;font-size:12px}\
dt{color:var(--mut)}dd{margin:0;word-break:break-all}\
.badge{display:inline-block;padding:0 8px;border-radius:10px;font-size:11.5px;font-weight:600;border:1px solid var(--line);margin-right:4px}\
.badge.verified{border-color:var(--ok);color:var(--ok)}.badge.structural{border-color:var(--info);color:var(--info)}\
.badge.repaired{border-color:var(--fix);color:var(--fix)}.badge.suspect{border-color:var(--warn);color:var(--warn)}\
.badge.partial{border-color:var(--bad);color:var(--bad)}\
footer{max-width:1180px;margin:0 auto;padding:18px 40px 32px;color:var(--mut);font-size:12px;display:flex;gap:12px;align-items:center}\
footer img{width:22px;height:22px}\
@media(max-width:1000px){figure{flex-basis:calc(33.3% - 9.4px)}}@media(max-width:760px){figure{flex-basis:calc(50% - 7px)}}\
@media(max-width:640px){header.banner div.head,main,footer{padding-left:16px;padding-right:16px}header.banner h1{font-size:22px}}\
@media(max-width:440px){figure{flex-basis:100%}}\
@media print{body{background:#fff}section.panel,div.kpi,figure{break-inside:avoid}nav{display:none}}";

/// The order and names of the labels in the charts and tables.
const VALIDITIES: [Validity; 5] = [
    Validity::Verified,
    Validity::Structural,
    Validity::Repaired,
    Validity::Suspect,
    Validity::Partial,
];

fn data_svg(svg: &str) -> String {
    format!("data:image/svg+xml;base64,{}", base64(svg.as_bytes()))
}

fn image_name(report: &ScanReport) -> String {
    Path::new(&report.image).file_name().map_or_else(
        || report.image.clone(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn write_head(out: &mut String, report: &ScanReport) {
    let _ = write!(
        out,
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<meta name=\"generator\" content=\"Lazare {}\">\
<title>Lazare report: {}</title><style>{STYLE}</style></head><body>\n",
        escape(&report.tool_info.version),
        escape(&image_name(report))
    );
}

/// The words for how the run ended, and whether that was early.
fn run_state(report: &ScanReport) -> (&'static str, bool) {
    if report.interrupted {
        ("Interrupted, results are partial", true)
    } else if report.nondeterministic_stop {
        ("Stopped by the time limit", true)
    } else if report.warnings.iter().any(crate::scan::Warning::incomplete) {
        ("Finished, some evidence was not scanned", true)
    } else {
        ("Scan complete", false)
    }
}

fn write_banner(out: &mut String, report: &ScanReport) {
    let (state, early) = run_state(report);
    let _ = writeln!(
        out,
        "<header class=\"banner\"><img class=\"art\" alt=\"\" src=\"{}\"><div class=\"head\">\
<img class=\"logo\" alt=\"Lazare\" width=\"64\" height=\"64\" src=\"{}\"><div>\
<p class=\"kicker\">Lazare &middot; recovery report</p><h1>{}</h1>\
<p class=\"tag\">File carving with validation &middot; {} &middot; {}</p>\
<span class=\"state{}\">{state}</span></div></div></header>",
        data_svg(BANNER_SVG),
        data_svg(LOGO_SVG),
        escape(&image_name(report)),
        human_size(report.image_size),
        escape(&report.started_at),
        if early { " stopped" } else { "" },
    );
}

fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0 => format!("{ms} ms"),
        1..=59 => format!("{}.{} s", secs, (ms % 1000) / 100),
        60..=3599 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, (secs % 3600) / 60),
    }
}

fn percent(part: usize, whole: usize) -> String {
    if whole == 0 {
        return "0%".to_string();
    }
    let tenths = part.saturating_mul(1000) / whole;
    if tenths.is_multiple_of(10) {
        format!("{}%", tenths / 10)
    } else {
        format!("{}.{}%", tenths / 10, tenths % 10)
    }
}

/// Counts of each label, in the order of [`VALIDITIES`].
fn tally<'a>(files: impl Iterator<Item = &'a CarvedFile>) -> [usize; 5] {
    let mut counts = [0usize; 5];
    for file in files {
        if let Some(slot) = VALIDITIES
            .iter()
            .position(|v| *v == file.validity)
            .and_then(|i| counts.get_mut(i))
        {
            *slot += 1;
        }
    }
    counts
}

/// A bar split by label, widths in per mille so the markup stays exact.
fn write_bar(out: &mut String, counts: &[usize; 5], class: &str) {
    let total: usize = counts.iter().sum();
    let _ = write!(out, "<div class=\"{class}\">");
    for (validity, count) in VALIDITIES.iter().zip(counts) {
        let Some(width) = count.saturating_mul(1000).checked_div(total) else {
            break;
        };
        if *count == 0 {
            continue;
        }
        let name = validity_class(*validity);
        let _ = write!(
            out,
            "<span class=\"{name}\" style=\"width:{}.{}%\" title=\"{name}: {count}\"></span>",
            width / 10,
            width % 10
        );
    }
    out.push_str("</div>");
}

fn write_overview(out: &mut String, report: &ScanReport, summary: &HtmlSummary) {
    let counts = tally(report.files.iter());
    let total = summary.cards;
    let [verified, structural, repaired, suspect, partial] = counts;
    let recovered: u64 = report.files.iter().map(|f| f.size).sum();
    out.push_str("<div class=\"kpis\">");
    let mut kpi = |class: &str, value: String, label: String| {
        let _ = write!(
            out,
            "<div class=\"kpi {class}\"><strong>{}</strong><span>{}</span></div>",
            escape(&value),
            escape(&label)
        );
    };
    kpi("brand", total.to_string(), "files recovered".to_string());
    kpi(
        "verified",
        verified.to_string(),
        format!("verified ({})", percent(verified, total)),
    );
    kpi(
        "structural",
        structural.to_string(),
        format!("structural ({})", percent(structural, total)),
    );
    kpi("repaired", repaired.to_string(), "repaired".to_string());
    kpi(
        "review",
        (suspect + partial).to_string(),
        "to review (suspect or partial)".to_string(),
    );
    kpi(
        "",
        human_size(recovered),
        format!(
            "written of {} scanned in {}",
            human_size(report.bytes_scanned),
            duration(report.duration_ms)
        ),
    );
    out.push_str("</div>\n<section class=\"panel\"><h2>How sure each result is</h2>");
    write_bar(out, &counts, "bar");
    out.push_str("<ul class=\"legend\">");
    for (validity, count) in VALIDITIES.iter().zip(&counts) {
        let name = validity_class(*validity);
        let _ = write!(out, "<li><span class=\"{name}\"></span>{name} {count}</li>");
    }
    out.push_str(
        "</ul><p class=\"note\">Verified files passed the full check of their format; \
structural files have a sound layout but content that could not be checked; \
suspect and partial files need a look before they are used.</p></section>\n",
    );
}

fn write_facts(out: &mut String, report: &ScanReport) {
    out.push_str("<div class=\"cols\"><section class=\"panel\"><h2>Evidence</h2><table class=\"facts\"><tbody>");
    let mut fact = |key: &str, value: String| {
        let _ = write!(out, "<tr><th>{key}</th><td>{}</td></tr>", escape(&value));
    };
    fact("image", report.image.clone());
    if !report.input.format.is_empty() {
        fact("format", report.input.format.clone());
    }
    fact(
        "size",
        format!(
            "{} ({} bytes)",
            human_size(report.image_size),
            report.image_size
        ),
    );
    fact(
        "filesystem",
        report
            .filesystem
            .as_ref()
            .map_or_else(|| "none detected".to_string(), |f| f.kind.to_string()),
    );
    fact("mode", report.mode.clone());
    if let Some(case) = &report.case_id {
        fact("case", case.clone());
    }
    if let Some(examiner) = &report.examiner {
        fact("examiner", examiner.clone());
    }
    fact("started", report.started_at.clone());
    fact(
        "scanned",
        format!(
            "{} in {} ({:.1} MiB/s)",
            human_size(report.bytes_scanned),
            duration(report.duration_ms),
            report.throughput_mib_s
        ),
    );
    if !report.unreadable_regions.is_empty() {
        fact(
            "unreadable",
            format!("{} range(s) of the source", report.unreadable_regions.len()),
        );
    }
    let commit = &report.tool_info.commit;
    fact(
        "tool",
        if commit.is_empty() || commit == "unknown" {
            format!("Lazare {}", report.tool_info.version)
        } else {
            format!("Lazare {} ({commit})", report.tool_info.version)
        },
    );
    out.push_str("</tbody></table></section>\n");

    // By type.
    let mut types: BTreeMap<&'static str, Vec<&CarvedFile>> = BTreeMap::new();
    for file in &report.files {
        types.entry(file.file_type.label()).or_default().push(file);
    }
    out.push_str("<section class=\"panel\"><h2>Files by type</h2>");
    if types.is_empty() {
        out.push_str("<p class=\"note\">None.</p>");
    } else {
        out.push_str(
            "<div class=\"scroll\"><table><thead><tr><th>type</th><th class=\"num\">files</th>\
<th class=\"num\">verified</th><th class=\"num\">size</th><th>labels</th></tr></thead><tbody>",
        );
        for (label, files) in &types {
            let counts = tally(files.iter().copied());
            let size: u64 = files.iter().map(|f| f.size).sum();
            let _ = write!(
                out,
                "<tr><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>",
                escape(label),
                files.len(),
                counts[0],
                human_size(size)
            );
            write_bar(out, &counts, "bar small");
            out.push_str("</td></tr>");
        }
        out.push_str("</tbody></table></div>");
    }
    // How the files were found.
    let mut sources: BTreeMap<&str, usize> = BTreeMap::new();
    for file in &report.files {
        *sources.entry(file.source.as_str()).or_default() += 1;
    }
    if !sources.is_empty() {
        out.push_str("<h3>How they were found</h3><table><tbody>");
        for (source, count) in &sources {
            let _ = write!(
                out,
                "<tr><td>{}</td><td class=\"num\">{count}</td></tr>",
                escape(source)
            );
        }
        out.push_str("</tbody></table>");
    }
    out.push_str("</section></div>\n");
}

fn write_volumes(out: &mut String, report: &ScanReport) {
    if report.volumes.is_empty() {
        return;
    }
    out.push_str(
        "<section class=\"panel\"><h2>Volumes</h2><div class=\"scroll\"><table><thead><tr>\
<th>#</th><th>file system</th><th class=\"num\">offset</th><th class=\"num\">length</th>\
<th class=\"num\">cluster</th><th class=\"num\">free</th><th>scanned</th></tr></thead><tbody>",
    );
    for volume in &report.volumes {
        let _ = write!(
            out,
            "<tr><td>{}</td><td>{}</td><td class=\"num mono\">{:#x}</td><td class=\"num\">{}</td>\
<td class=\"num\">{}</td><td class=\"num\">{}</td><td>{}</td></tr>",
            volume.index,
            escape(&volume.fs),
            volume.offset,
            human_size(volume.length),
            human_size(volume.cluster_size),
            human_size(volume.free_bytes),
            if volume.scanned { "yes" } else { "no" }
        );
    }
    out.push_str("</tbody></table></div></section>\n");
}

fn write_summary(out: &mut String, report: &ScanReport, summary: &HtmlSummary, opts: &HtmlOptions) {
    let filesystem = report
        .filesystem
        .as_ref()
        .map_or_else(|| "none detected".to_string(), |f| f.kind.to_string());
    let _ = writeln!(
        out,
        "<p class=\"meta\">{} &middot; {} &middot; mode {} &middot; filesystem {} &middot; started {} &middot; {} file(s)</p>",
        escape(&report.image),
        human_size(report.image_size),
        escape(&report.mode),
        escape(&filesystem),
        escape(&report.started_at),
        summary.cards
    );
    // D-537 (N-U7): an examiner given without a case number is shown too.
    let case_line: Vec<String> = [
        report
            .case_id
            .as_deref()
            .map(|c| format!("case {}", escape(c))),
        report
            .examiner
            .as_deref()
            .map(|e| format!("examiner {}", escape(e))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !case_line.is_empty() {
        let _ = writeln!(
            out,
            "<p class=\"meta\">{}</p>",
            case_line.join(" &middot; ")
        );
    }
    write_overview(out, report, summary);
    write_facts(out, report);
    write_volumes(out, report);
    let limits = summary.budget_skipped > 0 || summary.exif_skipped > 0;
    if report.warnings.is_empty() && !limits {
        return;
    }
    out.push_str("<section class=\"panel\"><h2>Warnings and notes</h2>");
    for warning in &report.warnings {
        let _ = writeln!(
            out,
            "<div class=\"{}\"><strong>{}</strong> {}</div>",
            if warning.is_info() { "note" } else { "warn" },
            escape(&warning.code),
            escape(&warning.message)
        );
    }
    if summary.budget_skipped > 0 {
        let _ = writeln!(
            out,
            // D-192 (B10): name the limits, not the number of previews made.
            "<div class=\"warn\">{} image(s) have no preview because a preview limit was reached (at most {} previews, {} bytes per file, {} bytes in total); the files are still listed and linked.</div>",
            summary.budget_skipped,
            opts.max_thumbnails,
            opts.max_source_bytes,
            opts.max_decoded_bytes
        );
    }
    if summary.exif_skipped > 0 {
        let _ = writeln!(
            out,
            "<div class=\"note\">{} JPEG file(s) have no camera details because at most {} bytes are read in total to find them; the files are still listed and linked.</div>",
            summary.exif_skipped, opts.max_exif_bytes
        );
    }
    out.push_str("</section>\n");
}

fn write_card(out: &mut String, card: &Card<'_>, page_dir: &Path) {
    let file = card.file;
    let name = file
        .original_name
        .clone()
        .or_else(|| {
            Path::new(&file.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let href = card.path.as_deref().and_then(|p| relative_url(page_dir, p));
    out.push_str("<figure>");
    let picture = match &card.thumb {
        Some(thumb) => format!(
            "<img alt=\"{}\" width=\"{}\" height=\"{}\" src=\"data:image/png;base64,{}\">",
            escape(&name),
            thumb.width,
            thumb.height,
            base64(&thumb.png)
        ),
        None => format!(
            "<span class=\"ph\">{}</span>",
            escape(file.file_type.label())
        ),
    };
    match &href {
        Some(href) => {
            let _ = write!(out, "<a class=\"pic\" href=\"{href}\">{picture}</a>");
        }
        None => {
            let _ = write!(out, "<a class=\"pic\">{picture}</a>");
        }
    }
    let class = validity_class(file.validity);
    let _ = write!(
        out,
        "<figcaption><strong>{}</strong><span class=\"badge {class}\">{class}</span> <span class=\"note\">{}</span><dl>",
        escape(&name),
        escape(&file.validity_reason)
    );
    let mut row = |key: &str, value: String| {
        let _ = write!(out, "<dt>{key}</dt><dd>{}</dd>", escape(&value));
    };
    row("type", file.file_type.label().to_string());
    if let Some(name) = &file.signature {
        row("signature", name.clone());
    }
    row("size", human_size(file.size));
    if let (Some(w), Some(h)) = (file.width, file.height) {
        row("pixels", format!("{w}\u{00D7}{h}"));
    }
    if let Some(taken) = card.exif.as_ref().and_then(|e| e.taken.clone()) {
        row("taken", taken);
    }
    if let Some(mtime) = &file.mtime {
        row("modified", mtime.clone());
    }
    row("found", file.source.clone());
    row("offset", format!("{:#x}", file.offset));
    row("sha-256", file.sha256.chars().take(16).collect());
    if let Some(notes) = file.metadata_notes.as_ref().filter(|n| !n.is_empty()) {
        row("metadata", notes.join(", "));
    }
    out.push_str("</dl></figcaption></figure>\n");
}

fn write_footer(out: &mut String, report: &ScanReport) {
    let _ = writeln!(
        out,
        "<footer><img alt=\"\" width=\"22\" height=\"22\" src=\"{}\"><span>Made by Lazare {} on {}. \
This page is self-contained: it runs no script and loads nothing; the links open the carved files beside it.</span></footer>",
        data_svg(LOGO_SVG),
        escape(&report.tool_info.version),
        escape(&report.started_at)
    );
}

/// Render the report page.  `page_dir` is the directory the page will live
/// in; links to carved files are relative to it.
pub fn render(report: &ScanReport, page_dir: &Path, opts: &HtmlOptions) -> (String, HtmlSummary) {
    let (cards, skipped) = gather(report, opts);
    let mut sections: BTreeMap<GroupKey, Vec<&Card<'_>>> = BTreeMap::new();
    for card in &cards {
        sections.entry(group_key(card)).or_default().push(card);
    }
    for list in sections.values_mut() {
        list.sort_by_key(|card| card.file.seq);
    }
    let summary = HtmlSummary {
        cards: cards.len(),
        thumbnails: cards.iter().filter(|c| c.thumb.is_some()).count(),
        budget_skipped: skipped.previews,
        exif_skipped: skipped.exif,
        groups: sections
            .keys()
            .map(|k| (k.class, k.title.as_str()))
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
    };
    let mut out = String::new();
    write_head(&mut out, report);
    write_banner(&mut out, report);
    out.push_str("<main>\n");
    write_summary(&mut out, report, &summary, opts);
    // Contents.
    let mut titles: Vec<(u8, &str, usize)> = Vec::new();
    for (key, list) in &sections {
        match titles.last_mut() {
            Some(last) if last.0 == key.class && last.1 == key.title => last.2 += list.len(),
            _ => titles.push((key.class, key.title.as_str(), list.len())),
        }
    }
    if !cards.is_empty() {
        out.push_str("<section class=\"panel\"><h2>Recovered files</h2><nav><ul>");
    }
    for (position, (_, title, count)) in titles.iter().enumerate() {
        let _ = write!(
            out,
            "<li><a href=\"#g{position}\">{}</a> ({count})</li>",
            escape(title)
        );
    }
    if !cards.is_empty() {
        out.push_str("</ul></nav></section>\n");
    }
    let mut position = None::<usize>;
    let mut current: Option<(u8, &str)> = None;
    for (key, list) in &sections {
        if current != Some((key.class, key.title.as_str())) {
            let next = position.map_or(0, |p| p + 1);
            position = Some(next);
            current = Some((key.class, key.title.as_str()));
            let _ = writeln!(out, "<h2 id=\"g{next}\">{}</h2>", escape(&key.title));
        }
        if !key.day.is_empty() {
            let _ = writeln!(out, "<h3>{} &middot; {}</h3>", escape(&key.day), list.len());
        }
        out.push_str("<div class=\"grid\">");
        for card in list {
            write_card(&mut out, card, page_dir);
        }
        out.push_str("</div>\n");
    }
    if cards.is_empty() {
        out.push_str("<p class=\"note\">No files were recovered.</p>\n");
    }
    out.push_str("</main>\n");
    write_footer(&mut out, report);
    out.push_str("</body></html>\n");
    (out, summary)
}

/// Render the report and write it to `path` atomically.
pub fn write_html_report(
    report: &ScanReport,
    path: &Path,
    opts: &HtmlOptions,
) -> Result<HtmlSummary> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // D-205: owner-only, like every other directory a run creates.
    crate::util::create_output_dir_all(parent)
        .with_context(|| format!("cannot create '{}'", parent.display()))?;
    let (page, summary) = render(report, parent, opts);
    let (tmp, mut file) = create_private_temp(path)?;
    let written = file
        .write_all(page.as_bytes())
        .and_then(|()| {
            if opts.sync == crate::scan::SyncMode::None {
                Ok(())
            } else {
                file.sync_all()
            }
        })
        .with_context(|| format!("cannot write '{}'", tmp.display()));
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    crate::report::publish_report(&tmp, path, opts.sync)?;
    Ok(summary)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn markup_and_quotes_are_neutralised() {
        let hostile = "<script>alert(1)</script>\"><img src=x onerror='boom()'>&amp;";
        let safe = escape(hostile);
        assert!(
            !safe.contains('<')
                && !safe.contains('>')
                && !safe.contains('"')
                && !safe.contains('\'')
        );
        assert!(safe.contains("&lt;script&gt;"));
        assert!(safe.contains("&amp;amp;"));
    }

    #[test]
    fn bidi_overrides_and_controls_do_not_survive() {
        let spoof = "invoice\u{202E}gnp.exe\u{0007}\u{0000}\n";
        let safe = escape(spoof);
        assert!(
            !safe.contains('\u{202E}') && !safe.contains('\u{0007}') && !safe.contains('\u{0000}')
        );
        assert!(!safe.contains('\n'));
        // D-655: the marks the terminal neutralises are replaced here too.
        let marks = escape("a\u{200E}b\u{200F}c\u{061C}d");
        assert_eq!(marks, "a\u{FFFD}b\u{FFFD}c\u{FFFD}d");
    }

    #[test]
    fn url_components_are_percent_encoded() {
        assert_eq!(
            url_component("a b#c?d%e\u{e9}.png"),
            "a%20b%23c%3Fd%25e%C3%A9.png"
        );
    }

    #[test]
    fn relative_links_climb_and_descend() {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("reports");
        let out = dir.path().join("out dir");
        std::fs::create_dir_all(&page).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let file = out.join("00001_jpg_0000000000001000.jpg");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(
            relative_url(&page, &file).as_deref(),
            Some("../out%20dir/00001_jpg_0000000000001000.jpg")
        );
        assert_eq!(
            relative_url(dir.path(), &file).as_deref(),
            Some("out%20dir/00001_jpg_0000000000001000.jpg")
        );
    }
}
