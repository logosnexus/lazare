//! The start-up banner.
//!
//! There are two, and only one is ever shown (D-134):
//!
//! * the **window banner** (the design in `ui-artifacts`): a frame cut like a
//!   carving window (`FF D8 FF` ... `FF D9`) around a block-letter name. It
//!   uses block and box-drawing characters, so it is chosen only for a
//!   terminal that is known to draw them (see [`super::term::CharsetPolicy`])
//!   and wide enough for its 58-column frame;
//! * the **ASCII banner** (D-126): the logo is a window carved out of a field
//!   of raw-data noise. It is pure ASCII (identical in `cmd.exe`, PowerShell
//!   and any Linux terminal), at most 8 lines of 60 columns, and stored as raw
//!   string literals. It is what every other terminal gets.
//!
//! Neither contains colour: roles are attached at render time and the stream
//! strips them when colour is off.

use super::term::{display_width, truncate_end, wrap_words};
use std::ops::Range;

/// The logo, one raw string literal per row.
pub(crate) const LOGO: [&str; 6] = [
    r".:::..'......:..::.:..:.'..:::....:.:..':.::.....'::...::.",
    r"..:....:::.:'.:.:..:'::':....:.::.....::'.:::.:.'..''..:..",
    r":.':.  .-----------------------------------.  '..:::..::.:",
    r".:':.  |    L   A   Z   A   R   E   //>    |  :::..:.:..:.",
    r":'.::  '-----------------------------------'  :::':.:::..:",
    r"':'..::.::::.:::::.:'.:...::.....::'..:::.:''':'.::::.:::.",
];

/// Rows of [`LOGO`] that contain the carved window.
const WINDOW_ROWS: Range<usize> = 2..5;

/// Columns of those rows that belong to the window frame and its text.
const WINDOW_COLUMNS: Range<usize> = 7..44;

/// One-line description shown under the logo.
pub(crate) const TAGLINE: &str = "veni foras: forensic file carving with structural validation";

/// The one-line notice printed with the banner.
pub(crate) const DISCLAIMER: &str =
    "For authorized forensic and educational use only. Always work on a copy.";

/// What a piece of banner text is, so the renderer can colour it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// The raw-data texture around the window.
    Noise,
    /// The window frame and the name inside it.
    Window,
    /// Tool name and version.
    Title,
    /// The tagline.
    Tagline,
    /// The disclaimer.
    Notice,
    /// Unstyled spacing.
    Plain,
    /// The frame of the window banner and the offsets on it.
    Frame,
    /// The `FF D8 FF` / `FF D9` markers of the window banner.
    Marker,
    /// The block-letter name of the window banner.
    Wordmark,
}

/// A run of text with one role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) role: Role,
    pub(crate) text: String,
}

/// One banner line made of spans.
pub(crate) type BannerLine = Vec<Span>;

fn span(role: Role, text: impl Into<String>) -> Span {
    Span {
        role,
        text: text.into(),
    }
}

fn logo_line(row: usize, text: &str) -> BannerLine {
    if !WINDOW_ROWS.contains(&row) {
        return vec![span(Role::Noise, text)];
    }
    let chars: Vec<char> = text.chars().collect();
    let part = |range: Range<usize>| -> String {
        chars
            .iter()
            .skip(range.start)
            .take(range.end.saturating_sub(range.start))
            .collect()
    };
    vec![
        span(Role::Noise, part(0..WINDOW_COLUMNS.start)),
        span(Role::Window, part(WINDOW_COLUMNS)),
        span(Role::Noise, part(WINDOW_COLUMNS.end..chars.len())),
    ]
}

/// The banner for a terminal `width` columns wide: the logo, the version and
/// tagline, and the disclaimer. A terminal narrower than the logo gets the
/// title line alone.
pub(crate) fn banner_lines(version: &str, width: usize) -> Vec<BannerLine> {
    let logo_width = LOGO.iter().map(|l| display_width(l)).max().unwrap_or(0);
    let limit = width.saturating_sub(1).max(1);
    let mut lines: Vec<BannerLine> = Vec::new();
    if width > logo_width {
        for (row, text) in LOGO.iter().enumerate() {
            lines.push(logo_line(row, text));
        }
    }
    let title = format!("Lazare v{version}");
    let rest = format!("  -  {TAGLINE}");
    lines.push(vec![
        span(Role::Title, truncate_end(&title, limit)),
        span(
            Role::Tagline,
            truncate_end(&rest, limit.saturating_sub(display_width(&title))),
        ),
    ]);
    lines.push(vec![span(Role::Notice, truncate_end(DISCLAIMER, limit))]);
    lines
}

/// The wordmark of the window banner, one raw literal per row (block and
/// box-drawing characters).
pub(crate) const WORDMARK: [&str; 6] = [
    r"██╗      █████╗ ███████╗ █████╗ ██████╗ ███████╗",
    r"██║     ██╔══██╗╚══███╔╝██╔══██╗██╔══██╗██╔════╝",
    r"██║     ███████║  ███╔╝ ███████║██████╔╝█████╗",
    r"██║     ██╔══██║ ███╔╝  ██╔══██║██╔══██╗██╔══╝",
    r"███████╗██║  ██║███████╗██║  ██║██║  ██║███████╗",
    r"╚══════╝╚═╝  ╚═╝╚══════╝╚═╝  ╚═╝╚═╝  ╚═╝╚══════╝",
];

/// Every non-ASCII character the window banner prints. A test keeps the
/// banner inside this set, so no character of unknown width (a wide, emoji or
/// combining one) can ever slip into the frame.
#[cfg(test)]
pub(crate) const WINDOW_GLYPHS: &str = "█╗╔═║╝╚┌┐└┘─·";

/// Width of the frame lines; the wordmark and the text rows are narrower.
pub(crate) const WINDOW_FRAME_WIDTH: usize = 58;

/// The narrowest terminal that gets the window banner: the frame plus one
/// column, because a row as wide as the terminal wraps early on a legacy
/// Windows console.
pub(crate) const WINDOW_MIN_WIDTH: usize = WINDOW_FRAME_WIDTH + 1;

/// Indent of the wordmark and of the text rows under the frame.
const WINDOW_INDENT: &str = "    ";

/// Columns of the two text rows after the indent.
const WINDOW_TEXT_WIDTH: usize = 50;

/// The tagline under the frame.
const WINDOW_TAGLINE: &str = "Lazare, veni foras";

/// What the tool carves, shown flush right on the first text row. The exact
/// list is in the run configuration and in `lazare signatures` (D-141).
const WINDOW_FORMATS: &str = "multi-format";

/// The filesystems it reads, flush right on the second row. The design said
/// `FAT32 · NTFS`; since D-133 detection also covers FAT12/16 and `exFAT`,
/// and since D-370 and the XFS reader ext2/3/4 and XFS (D-791). `ext` names
/// the ext2/3/4 family: the row has room for 28 columns next to the longest
/// version a test allows.
const WINDOW_FILESYSTEMS: &str = "FAT/exFAT · NTFS · ext · XFS";

/// `┌── FF D8 FF ──── 0x0000A000 ──┐`: the top of the carving window.
fn window_top() -> BannerLine {
    vec![
        span(Role::Frame, "┌── "),
        span(Role::Marker, "FF D8 FF"),
        span(Role::Frame, format!(" {} 0x0000A000 ──┐", "─".repeat(30))),
    ]
}

/// `└── 0x0000D133 ──── FF D9 ──┘`: the bottom of the carving window.
fn window_bottom() -> BannerLine {
    vec![
        span(Role::Frame, format!("└── 0x0000D133 {} ", "─".repeat(33))),
        span(Role::Marker, "FF D9"),
        span(Role::Frame, " ──┘"),
    ]
}

/// The two text rows under the frame: tagline and formats, then version and
/// filesystems. The right columns are as wide as the longer of the two and the
/// rows as wide as [`WINDOW_INDENT`] plus [`WINDOW_TEXT_WIDTH`], so both
/// columns end together whatever the copy says.
fn window_text_rows(version: &str) -> Vec<BannerLine> {
    let rows = [
        (WINDOW_TAGLINE.to_string(), WINDOW_FORMATS),
        (format!("v{version}"), WINDOW_FILESYSTEMS),
    ];
    let right_width = rows
        .iter()
        .map(|(_, right)| right.chars().count())
        .max()
        .unwrap_or(0);
    let left_width = WINDOW_TEXT_WIDTH.saturating_sub(right_width);
    rows.iter()
        .map(|(left, right)| {
            vec![span(
                Role::Tagline,
                format!("{WINDOW_INDENT}{left:<left_width$}{right:>right_width$}"),
            )]
        })
        .collect()
}

/// The window banner for a terminal `width` columns wide, or `None` when the
/// frame does not fit. Like [`banner_lines`] it ends with the disclaimer, here
/// wrapped (never cut) to the width, and a blank line.
pub(crate) fn window_lines(version: &str, width: usize) -> Option<Vec<BannerLine>> {
    if width < WINDOW_MIN_WIDTH {
        return None;
    }
    let blank = BannerLine::new;
    let mut lines = vec![blank(), window_top(), blank()];
    for row in WORDMARK {
        lines.push(vec![
            span(Role::Plain, WINDOW_INDENT),
            span(Role::Wordmark, row),
        ]);
    }
    lines.push(blank());
    lines.push(window_bottom());
    lines.extend(window_text_rows(version));
    lines.push(blank());
    lines.push(blank());
    for part in wrap_words(DISCLAIMER, width.saturating_sub(1)) {
        lines.push(vec![span(Role::Notice, part)]);
    }
    lines.push(blank());
    Some(lines)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn flat(line: &BannerLine) -> String {
        line.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn the_logo_obeys_the_size_and_charset_limits() {
        assert!(LOGO.len() <= 8, "at most 8 lines");
        for row in LOGO {
            assert!(row.chars().count() <= 60, "{row:?} is wider than 60");
            assert!(row.is_ascii(), "{row:?} is not pure ASCII");
            assert!(
                row.chars().all(|c| !c.is_control()),
                "{row:?} has a control character (colour belongs to the renderer)"
            );
        }
    }

    #[test]
    fn the_window_columns_frame_the_name() {
        let row = LOGO.get(3).unwrap();
        let window: String = row
            .chars()
            .skip(WINDOW_COLUMNS.start)
            .take(WINDOW_COLUMNS.end - WINDOW_COLUMNS.start)
            .collect();
        assert!(
            window.starts_with('|') && window.ends_with('|'),
            "{window:?}"
        );
        assert!(window.contains("L   A   Z   A   R   E"), "{window:?}");
    }

    #[test]
    fn the_banner_has_logo_title_and_disclaimer() {
        let lines = banner_lines("1.2.3", 80);
        assert_eq!(lines.len(), LOGO.len() + 2);
        let text: Vec<String> = lines.iter().map(flat).collect();
        assert!(text.iter().any(|l| l.contains("Lazare v1.2.3")));
        assert!(text.iter().any(|l| l.contains("authorized forensic")));
        assert!(text.iter().all(|l| l.is_ascii() && l.chars().count() < 80));
        // splitting into roles never loses or reorders a character
        for (row, original) in LOGO.iter().enumerate() {
            assert_eq!(&text[row], original);
        }
    }

    #[test]
    fn a_narrow_terminal_gets_the_title_only() {
        for width in [20usize, 40, 58] {
            let lines = banner_lines("0.1.0", width);
            assert_eq!(lines.len(), 2, "width {width}");
            for line in &lines {
                assert!(flat(line).chars().count() < width, "{:?}", flat(line));
            }
        }
    }

    fn window(width: usize) -> Vec<String> {
        window_lines("9.8.7", width)
            .expect("the window banner fits")
            .iter()
            .map(flat)
            .collect()
    }

    fn is_box_or_block(c: char) -> bool {
        matches!(c, '\u{2500}'..='\u{259f}')
    }

    #[test]
    fn the_window_banner_needs_its_frame_to_fit() {
        assert!(window_lines("1.0.0", WINDOW_MIN_WIDTH - 1).is_none());
        assert!(window_lines("1.0.0", 0).is_none());
        assert!(window_lines("1.0.0", WINDOW_MIN_WIDTH).is_some());
        assert_eq!(WINDOW_MIN_WIDTH, WINDOW_FRAME_WIDTH + 1);
    }

    #[test]
    fn the_window_banner_only_uses_characters_of_known_width() {
        let rows = window(100);
        for row in &rows {
            for c in row.chars() {
                assert!(
                    c.is_ascii_graphic() || c == ' ' || WINDOW_GLYPHS.contains(c),
                    "{c:?} (U+{:04X}) in {row:?} is not on the whitelist",
                    u32::from(c)
                );
            }
        }
        // The whitelist is box drawing, block elements and the middle dot.
        for c in WINDOW_GLYPHS.chars() {
            assert!(is_box_or_block(c) || c == '\u{b7}', "{c:?}");
        }
    }

    #[test]
    fn the_frame_lines_are_58_columns_with_matching_corners() {
        let rows = window(80);
        let top = &rows[1];
        let bottom = &rows[10];
        assert_eq!(top.chars().count(), WINDOW_FRAME_WIDTH, "{top:?}");
        assert!(
            top.starts_with("\u{250c}\u{2500}\u{2500} FF D8 FF "),
            "{top:?}"
        );
        assert!(
            top.ends_with(" 0x0000A000 \u{2500}\u{2500}\u{2510}"),
            "{top:?}"
        );
        assert_eq!(bottom.chars().count(), WINDOW_FRAME_WIDTH, "{bottom:?}");
        assert!(
            bottom.starts_with("\u{2514}\u{2500}\u{2500} 0x0000D133 "),
            "{bottom:?}"
        );
        assert!(
            bottom.ends_with(" FF D9 \u{2500}\u{2500}\u{2518}"),
            "{bottom:?}"
        );
    }

    #[test]
    fn the_window_banner_has_the_designed_shape() {
        let rows = window(80);
        assert_eq!(rows.first().map(String::as_str), Some(""), "starts blank");
        assert_eq!(rows.last().map(String::as_str), Some(""), "ends blank");
        // blank, top, blank, 6 wordmark rows, blank, bottom, 2 text rows,
        // 2 blanks, the notice (one row at 80 columns), blank.
        assert_eq!(
            rows.len(),
            1 + 1 + 1 + 6 + 1 + 1 + 2 + 2 + 1 + 1,
            "{rows:#?}"
        );
        let wordmark = &rows[3..9];
        for (row, expected) in wordmark.iter().zip(WORDMARK) {
            assert_eq!(row, &format!("    {expected}"));
        }
        assert!(rows[9].is_empty());
        assert!(rows[rows.len() - 2].starts_with("For authorized forensic"));
    }

    #[test]
    fn the_text_rows_end_in_the_same_column_and_carry_the_version() {
        let rows = window(80);
        let (first, second) = (&rows[11], &rows[12]);
        assert!(first.starts_with("    Lazare, veni foras"), "{first:?}");
        assert!(first.ends_with("multi-format"), "{first:?}");
        assert!(second.starts_with("    v9.8.7"), "{second:?}");
        assert!(
            second.ends_with("FAT/exFAT \u{b7} NTFS \u{b7} ext \u{b7} XFS"),
            "{second:?}"
        );
        assert_eq!(
            first.chars().count(),
            second.chars().count(),
            "ragged right edge"
        );
        assert_eq!(first.chars().count(), 4 + WINDOW_TEXT_WIDTH);
    }

    #[test]
    fn a_long_version_cannot_push_the_text_rows_out_of_their_columns() {
        let rows: Vec<String> = window_lines("10.20.30-rc.1+build.5", 80)
            .unwrap()
            .iter()
            .map(flat)
            .collect();
        assert_eq!(
            rows[12].chars().count(),
            4 + WINDOW_TEXT_WIDTH,
            "{:?}",
            rows[12]
        );
    }

    #[test]
    fn no_window_banner_row_reaches_the_last_column() {
        for width in WINDOW_MIN_WIDTH..=200 {
            for row in window(width) {
                assert!(
                    row.chars().count() < width,
                    "a {}-column row at width {width}: {row:?}",
                    row.chars().count()
                );
            }
        }
    }

    #[test]
    fn the_notice_wraps_instead_of_being_cut() {
        for width in [WINDOW_MIN_WIDTH, 60, 64, 80, 120] {
            let rows = window(width);
            let notice: Vec<&str> = rows
                .iter()
                .map(String::as_str)
                .skip_while(|row| !row.starts_with("For "))
                .take_while(|row| !row.is_empty())
                .collect();
            assert_eq!(notice.join(" "), DISCLAIMER, "width {width}");
        }
        // 59 columns cannot hold the 72-character notice on one row.
        let rows = window(WINDOW_MIN_WIDTH);
        assert_eq!(rows.len(), 1 + 1 + 1 + 6 + 1 + 1 + 2 + 2 + 2 + 1);
    }

    #[test]
    fn the_window_banner_roles_colour_the_right_spans() {
        let lines = window_lines("1.0.0", 80).unwrap();
        let roles =
            |line: &BannerLine| -> Vec<Role> { line.iter().map(|span| span.role).collect() };
        assert_eq!(
            roles(&lines[1]),
            [Role::Frame, Role::Marker, Role::Frame],
            "top"
        );
        assert_eq!(roles(&lines[3]), [Role::Plain, Role::Wordmark], "wordmark");
        assert_eq!(
            roles(&lines[10]),
            [Role::Frame, Role::Marker, Role::Frame],
            "bottom"
        );
        assert_eq!(roles(&lines[11]), [Role::Tagline]);
        assert_eq!(roles(&lines[lines.len() - 2]), [Role::Notice]);
        assert_eq!(flat(&lines[1]).matches("FF D8 FF").count(), 1);
        assert_eq!(lines[1][1].text, "FF D8 FF");
        assert_eq!(lines[10][1].text, "FF D9");
    }

    #[test]
    fn the_wordmark_is_six_rows_of_block_and_box_characters() {
        assert_eq!(WORDMARK.len(), 6);
        for row in WORDMARK {
            assert!(row.chars().count() <= WINDOW_TEXT_WIDTH, "{row:?}");
            assert!(
                row.chars().all(|c| c == ' ' || is_box_or_block(c)),
                "{row:?} has a character that is neither box drawing nor a block"
            );
        }
        let widest = WORDMARK.iter().map(|r| r.chars().count()).max().unwrap();
        assert_eq!(widest, 48, "the wordmark is 48 columns wide");
    }
}
