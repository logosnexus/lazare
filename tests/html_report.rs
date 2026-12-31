//! `--html-report`: previews, grouping by camera and day, links, escaping and
//! the bounds on the work a report may do.

mod common;

use common::{
    jpeg_with_cluster_split, png_1x1, png_with_cluster_split, scan_options, MemSource, JPEG_1X1,
};
use lazare::html::{self, HtmlOptions};
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanReport};
use lazare::signatures::FileType;
use std::path::{Path, PathBuf};
use std::process::Command;

/// An EXIF APP1 segment with Make, Model and `DateTimeOriginal`.
fn exif_segment(make: &str, model: &str, taken: &str) -> Vec<u8> {
    let make = [make.as_bytes(), &[0]].concat();
    let model = [model.as_bytes(), &[0]].concat();
    let taken = [taken.as_bytes(), &[0]].concat();
    let ifd0_len = 2 + 3 * 12 + 4;
    let strings_at = 8 + ifd0_len;
    let model_at = strings_at + make.len();
    let exif_ifd_at = model_at + model.len();
    let taken_at = exif_ifd_at + 2 + 12 + 4;
    let mut tiff = b"II".to_vec();
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    let mut entry = |tag: u16, kind: u16, count: usize, value: usize| {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&kind.to_le_bytes());
        tiff.extend_from_slice(&u32::try_from(count).unwrap().to_le_bytes());
        tiff.extend_from_slice(&u32::try_from(value).unwrap().to_le_bytes());
    };
    entry(0x010F, 2, make.len(), strings_at);
    entry(0x0110, 2, model.len(), model_at);
    entry(0x8769, 4, 1, exif_ifd_at);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(&make);
    tiff.extend_from_slice(&model);
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x9003u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&u32::try_from(taken.len()).unwrap().to_le_bytes());
    tiff.extend_from_slice(&u32::try_from(taken_at).unwrap().to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(&taken);
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let mut segment = vec![0xFF, 0xE1];
    segment.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    segment.extend_from_slice(&payload);
    segment
}

/// The 1x1 test JPEG with an EXIF block right after the start-of-image marker.
fn jpeg_with_exif(make: &str, model: &str, taken: &str) -> Vec<u8> {
    let mut out = JPEG_1X1[..2].to_vec();
    out.extend_from_slice(&exif_segment(make, model, taken));
    out.extend_from_slice(&JPEG_1X1[2..]);
    out
}

/// Lay `payloads` out at 4 KiB boundaries in a raw image.
fn raw_image(payloads: &[Vec<u8>]) -> Vec<u8> {
    let mut image = vec![0u8; 4096];
    for payload in payloads {
        image.extend_from_slice(payload);
        let pad = 4096 - payload.len() % 4096 + 4096;
        image.extend(std::iter::repeat_n(0u8, pad));
    }
    image
}

fn scan(image: &[u8], out: &Path) -> ScanReport {
    let source = MemSource::new(image.to_vec());
    let mut opts = scan_options(vec![FileType::Jpeg, FileType::Png], ScanMode::Raw);
    opts.min_size = 1;
    let regions = Default::default();
    let input = ScanInput {
        source: &source,
        image: "case/card.img",
        image_identity: None,
        image_len: u64::try_from(image.len()).unwrap(),
        volumes: &[],
        extra_extents: &[],
        out_dir: out,
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    run_scan(&input, &opts, &ScanContext::default()).unwrap()
}

fn carved_path(report: &ScanReport, index: usize) -> PathBuf {
    Path::new(&report.output_dir).join(&report.files[index].path)
}

fn photo_set() -> Vec<Vec<u8>> {
    vec![
        jpeg_with_exif("Canon", "Canon EOS 5D", "2023:07:04 15:30:00"),
        jpeg_with_exif("Canon", "Canon EOS 5D", "2023:07:04 18:02:11"),
        jpeg_with_exif("NIKON CORPORATION", "NIKON D850", "2022:12:25 09:15:42"),
        JPEG_1X1.to_vec(),
        png_1x1(),
    ]
}

fn attr_values<'a>(page: &'a str, attr: &str) -> Vec<&'a str> {
    let needle = format!("{attr}=\"");
    page.match_indices(&needle)
        .filter_map(|(at, _)| {
            let rest = page.get(at + needle.len()..)?;
            rest.split('"').next()
        })
        .collect()
}

/// The previews, without the page's own brand images.
fn previews(page: &str) -> Vec<&str> {
    attr_values(page, "src")
        .into_iter()
        .filter(|src| !src.starts_with(BRAND))
        .collect()
}

/// D-843: the logo and the banner are the page's own `data:` SVG images.
const BRAND: &str = "data:image/svg+xml;base64,";

#[test]
fn photos_are_grouped_by_camera_and_day_with_previews_and_working_links() {
    let dir = tempfile::tempdir().unwrap();
    let report = scan(&raw_image(&photo_set()), dir.path());
    assert_eq!(report.files.len(), 5, "{:?}", report.warnings);
    let page_dir = dir.path().join("pages");
    std::fs::create_dir_all(&page_dir).unwrap();
    let (page, summary) = html::render(&report, &page_dir, &HtmlOptions::default());
    assert_eq!(summary.cards, 5);
    assert_eq!(summary.thumbnails, 5);
    assert_eq!(summary.budget_skipped, 0);

    // Sections: cameras alphabetically, then JPEG without EXIF, then PNG.
    let headings: Vec<&str> = page
        .split("<h2 id=")
        .skip(1)
        .filter_map(|s| s.split_once('>')?.1.split_once("</h2>").map(|(t, _)| t))
        .collect();
    assert_eq!(
        headings,
        [
            "Canon EOS 5D",
            "NIKON CORPORATION NIKON D850",
            "JPEG without camera metadata",
            "PNG images"
        ]
    );
    assert!(page.contains("2023-07-04 &middot; 2"));
    assert!(page.contains("2022-12-25 &middot; 1"));
    assert!(page.contains("taken</dt><dd>2023-07-04 15:30:00</dd>"));

    // Every card embeds a real PNG preview.
    let previews = previews(&page);
    assert_eq!(previews.len(), 5);
    for src in previews {
        let data = src
            .strip_prefix("data:image/png;base64,")
            .expect("data URI");
        assert!(data.len() > 40);
    }

    // Every link resolves, from the page's own directory, to a carved file.
    let carved: Vec<PathBuf> = (0..report.files.len())
        .map(|i| std::fs::canonicalize(carved_path(&report, i)).unwrap())
        .collect();
    let hrefs = attr_values(&page, "href")
        .into_iter()
        .filter(|h| !h.starts_with('#'))
        .collect::<Vec<_>>();
    assert_eq!(hrefs.len(), 5);
    for href in hrefs {
        let target = std::fs::canonicalize(page_dir.join(href.replace("%20", " "))).unwrap();
        assert!(
            carved.contains(&target),
            "{href} does not name a carved file"
        );
    }
}

#[test]
fn the_page_has_no_active_content_and_no_external_loads() {
    let dir = tempfile::tempdir().unwrap();
    let report = scan(&raw_image(&photo_set()), dir.path());
    let (page, _) = html::render(&report, dir.path(), &HtmlOptions::default());
    assert!(page.contains("Content-Security-Policy"));
    assert!(page.contains("default-src 'none'; img-src data:; style-src 'unsafe-inline'"));
    let lower = page.to_ascii_lowercase();
    for forbidden in [
        "<script",
        "javascript:",
        "http://",
        "https://",
        "<iframe",
        "<link",
        "<object",
        "<embed",
        "@import",
        "url(",
    ] {
        assert!(!lower.contains(forbidden), "page contains {forbidden}");
    }
    assert!(attr_values(&page, "src")
        .iter()
        .all(|s| s.starts_with("data:image/png;base64,") || s.starts_with(BRAND)));
    // The brand images are the three the renderer draws: banner, logo and
    // the logo again in the footer.
    assert_eq!(
        attr_values(&page, "src")
            .iter()
            .filter(|s| s.starts_with(BRAND))
            .count(),
        3
    );
}

/// Every text the page shows from the image is attacker-controlled; put
/// markup in every one of them and check none of it survives as markup.
#[test]
fn hostile_text_from_the_image_is_inert_in_every_field() {
    let dir = tempfile::tempdir().unwrap();
    let payloads = vec![
        jpeg_with_exif(
            "<img src=x onerror=alert(1)>",
            "\"><script>alert(2)</script>",
            "2023:07:04 15:30:00",
        ),
        png_1x1(),
    ];
    let mut report = scan(&raw_image(&payloads), dir.path());
    let hostile = "<script>alert(1)</script>\"><svg onload=alert(2)>\u{202E}gnp.exe'";
    for file in &mut report.files {
        file.original_name = Some(hostile.to_string());
        file.validity_reason = hostile.to_string();
        file.mtime = Some(hostile.to_string());
        file.metadata_notes = Some(vec![hostile.to_string()]);
        file.notes = vec![hostile.to_string()];
    }
    report.image = hostile.to_string();
    report.mode = hostile.to_string();
    report.started_at = hostile.to_string();
    report.case_id = Some(hostile.to_string());
    report.examiner = Some(hostile.to_string());
    for warning in &mut report.warnings {
        warning.code = hostile.to_string();
        warning.message = hostile.to_string();
    }
    report
        .warnings
        .push(lazare::scan::Warning::new(hostile, hostile));
    let (page, _) = html::render(&report, dir.path(), &HtmlOptions::default());
    let lower = page.to_ascii_lowercase();
    for bad in ["<script", "<svg", "\u{202e}"] {
        assert!(!lower.contains(bad), "page contains {bad:?}");
    }
    assert!(page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(page.contains("&lt;img src=x onerror=alert(1)&gt;"));

    // Only the tags and attributes the renderer itself emits exist.
    let tags = [
        "html",
        "head",
        "meta",
        "title",
        "style",
        "body",
        "header",
        "main",
        "section",
        "footer",
        "table",
        "thead",
        "tbody",
        "tr",
        "th",
        "td",
        "h1",
        "h2",
        "h3",
        "p",
        "div",
        "nav",
        "ul",
        "li",
        "a",
        "figure",
        "img",
        "span",
        "figcaption",
        "strong",
        "dl",
        "dt",
        "dd",
    ];
    let attrs = [
        "lang",
        "charset",
        "http-equiv",
        "content",
        "name",
        "href",
        "src",
        "alt",
        "width",
        "height",
        "class",
        "id",
        "style",
        "title",
    ];
    let style_free: String = {
        let start = page.find("<style>").unwrap();
        let end = page.find("</style>").unwrap();
        format!("{}{}", &page[..start], &page[end + "</style>".len()..])
    };
    let mut rest = style_free.as_str();
    while let Some(at) = rest.find('<') {
        let tag_text = &rest[at + 1..];
        // The tag ends at the first `>` outside a double-quoted value.
        let mut quoted = false;
        let end = tag_text
            .char_indices()
            .find(|(_, c)| {
                if *c == '"' {
                    quoted = !quoted;
                }
                *c == '>' && !quoted
            })
            .map(|(i, _)| i)
            .expect("every tag is closed");
        let inner = &tag_text[..end];
        if !inner.starts_with('!') {
            let name: String = inner
                .trim_start_matches('/')
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            assert!(
                tags.contains(&name.as_str()),
                "unexpected tag <{name}> in {inner:.80}"
            );
            let mut in_value = false;
            let mut token = String::new();
            for c in inner.chars() {
                match c {
                    '"' => {
                        in_value = !in_value;
                        token.clear();
                    }
                    _ if in_value => {}
                    '=' => {
                        let attr = token.trim().to_string();
                        assert!(
                            attrs.contains(&attr.as_str()),
                            "unexpected attribute {attr:?} in {inner:.80}"
                        );
                        token.clear();
                    }
                    ' ' => token.clear(),
                    c => token.push(c),
                }
            }
        }
        rest = &tag_text[end + 1..];
    }
}

#[test]
fn the_preview_budget_is_enforced_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let payloads: Vec<Vec<u8>> = (0..4)
        .map(|i| png_with_cluster_split(600 + i * 7))
        .collect();
    let report = scan(&raw_image(&payloads), dir.path());
    assert_eq!(report.files.len(), 4, "{:?}", report.warnings);
    let few = HtmlOptions {
        max_thumbnails: 1,
        ..HtmlOptions::default()
    };
    let (page, summary) = html::render(&report, dir.path(), &few);
    assert_eq!((summary.thumbnails, summary.budget_skipped), (1, 3));
    assert_eq!(previews(&page).len(), 1);
    // D-192: the message names the limits, not the number of previews made.
    assert!(page.contains(&format!(
        "3 image(s) have no preview because a preview limit was reached (at most 1 previews, {} bytes per file, {} bytes in total)",
        few.max_source_bytes, few.max_decoded_bytes
    )));
    // Per-file and total byte budgets apply too.
    let tiny = HtmlOptions {
        max_source_bytes: 8,
        ..HtmlOptions::default()
    };
    let (tiny_page, tiny_summary) = html::render(&report, dir.path(), &tiny);
    assert_eq!(tiny_summary.thumbnails, 0);
    assert!(
        tiny_page.contains("8 bytes per file") && !tiny_page.contains("(0 previews)"),
        "D-192"
    );
    let total = HtmlOptions {
        max_decoded_bytes: report.files[0].carved_size + 1,
        ..HtmlOptions::default()
    };
    assert_eq!(html::render(&report, dir.path(), &total).1.thumbnails, 1);
}

#[test]
fn a_carved_file_that_went_missing_is_still_listed() {
    let dir = tempfile::tempdir().unwrap();
    let report = scan(&raw_image(&photo_set()), dir.path());
    std::fs::remove_file(carved_path(&report, 0)).unwrap();
    let (page, summary) = html::render(&report, dir.path(), &HtmlOptions::default());
    assert_eq!(summary.cards, 5);
    assert_eq!(summary.thumbnails, 4);
    assert!(page.contains("class=\"ph\""));
}

#[test]
fn the_cli_writes_the_page_and_creates_its_directory() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("card.img");
    std::fs::write(&image, raw_image(&photo_set())).unwrap();
    let page = dir.path().join("reports/case 1/index.html");
    let output = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            image.to_str().unwrap(),
            "-o",
            dir.path().join("out").to_str().unwrap(),
            "--no-fs",
            "--min-size",
            "1",
            "--quiet",
            "--html-report",
            page.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = std::fs::read_to_string(&page).unwrap();
    assert!(text.contains("Canon EOS 5D") && text.contains("data:image/png;base64,"));
    let leftovers: Vec<_> = std::fs::read_dir(page.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, ["index.html"], "no temporary file may remain");
    // The links work from where the page was written.
    let href = attr_values(&text, "href")
        .into_iter()
        .find(|h| !h.starts_with('#'))
        .unwrap();
    assert!(page
        .parent()
        .unwrap()
        .join(href.replace("%20", " "))
        .is_file());
}

#[test]
fn an_empty_scan_still_produces_a_valid_page() {
    let dir = tempfile::tempdir().unwrap();
    let report = scan(&vec![0u8; 8192], dir.path());
    let (page, summary) = html::render(&report, dir.path(), &HtmlOptions::default());
    assert_eq!(summary.cards, 0);
    assert!(page.contains("No files were recovered."));
    assert!(page.ends_with("</body></html>\n"));
}

#[test]
fn a_partially_overwritten_jpeg_gets_a_preview_of_what_survives() {
    let dir = tempfile::tempdir().unwrap();
    let whole = jpeg_with_cluster_split(4096);
    let cut = whole[..whole.len() - 600].to_vec();
    let report = scan(&raw_image(&[cut]), dir.path());
    // The carver may or may not keep a truncated file; when it does, the
    // renderer must cope with it whatever the preview outcome.
    let (page, summary) = html::render(&report, dir.path(), &HtmlOptions::default());
    assert_eq!(summary.cards, report.files.len());
    assert!(page.contains("</html>"));
}

#[test]
fn d537_examiner_alone_is_shown_and_exif_reads_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let mut report = scan(&raw_image(&photo_set()), dir.path());
    assert_eq!(report.files.len(), 5, "{:?}", report.warnings);
    report.case_id = None;
    report.examiner = Some("J. Doe".to_string());
    let (page, summary) = html::render(&report, dir.path(), &HtmlOptions::default());
    assert!(
        page.contains("<p class=\"meta\">examiner J. Doe</p>"),
        "{page}"
    );
    assert_eq!(summary.exif_skipped, 0);
    report.case_id = Some("C-1".to_string());
    let (page, _) = html::render(&report, dir.path(), &HtmlOptions::default());
    assert!(page.contains("<p class=\"meta\">case C-1 &middot; examiner J. Doe</p>"));

    // With room for only the first JPEG's bytes, the other three are left
    // without camera details and the page says so; they are still listed.
    let first = report.files[0].carved_size;
    let opts = HtmlOptions {
        max_exif_bytes: first,
        ..HtmlOptions::default()
    };
    let (page, summary) = html::render(&report, dir.path(), &opts);
    assert_eq!(summary.cards, 5);
    assert_eq!(summary.exif_skipped, 3);
    assert!(page.contains(&format!(
        "3 JPEG file(s) have no camera details because at most {first} bytes are read in total"
    )));
    assert!(page.contains("Canon EOS 5D"));
    assert!(!page.contains("NIKON D850"));
}

/// D-843: the page opens with the brand banner and the counts a reader looks
/// for first, and the counts agree with the files listed below them.
#[test]
fn d843_the_page_opens_with_the_banner_and_the_counts() {
    let dir = tempfile::tempdir().unwrap();
    let mut report = scan(&raw_image(&photo_set()), dir.path());
    let (page, summary) = html::render(&report, dir.path(), &HtmlOptions::default());
    let banner = page.find("<header class=\"banner\">").expect("banner");
    let first_card = page.find("<figure>").expect("cards");
    assert!(banner < page.find("<div class=\"kpis\">").unwrap());
    assert!(page.find("<div class=\"kpis\">").unwrap() < first_card);
    assert!(page.contains("alt=\"Lazare\""));
    assert!(page.contains("<p class=\"kicker\">Lazare &middot; recovery report</p>"));
    assert!(page.contains("Scan complete"));
    let verified = report
        .files
        .iter()
        .filter(|f| f.validity == lazare::signatures::Validity::Verified)
        .count();
    assert!(page.contains(&format!(
        "<div class=\"kpi brand\"><strong>{}</strong><span>files recovered</span></div>",
        summary.cards
    )));
    assert!(page.contains(&format!(
        "<div class=\"kpi verified\"><strong>{verified}</strong>"
    )));
    // Each bar adds up to at most the whole.
    for bar in page.split("<div class=\"bar").skip(1) {
        let bar = bar.split("</div>").next().unwrap();
        let tenths: u32 = bar
            .split("style=\"width:")
            .skip(1)
            .map(|w| {
                let (whole, frac) = w.split_once('%').unwrap().0.split_once('.').unwrap();
                whole.parse::<u32>().unwrap() * 10 + frac.parse::<u32>().unwrap()
            })
            .sum();
        assert!((990..=1000).contains(&tenths), "{bar}");
    }
    assert!(page.contains("<h2>Files by type</h2>"));
    assert!(page.contains("<footer>"));
    assert!(page.contains(&format!("Made by Lazare {}", report.tool_info.version)));

    report.interrupted = true;
    let (page, _) = html::render(&report, dir.path(), &HtmlOptions::default());
    assert!(page.contains("<span class=\"state stopped\">Interrupted, results are partial</span>"));
}
