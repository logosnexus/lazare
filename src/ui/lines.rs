//! Pure builders for every styled line the UI prints.
//!
//! Each function appends to a `String`. Styles are emitted as ANSI sequences
//! unconditionally; the output stream (`anstream`) strips them when colour is
//! off, so there is exactly one code path for coloured and plain output and
//! the log file is guaranteed to contain no escape sequences.
//!
//! Colours are the sixteen basic ANSI ones (D-134): green for headings, the
//! status line and good news, yellow for warnings, and bright black ("gray")
//! for everything that frames or timestamps. They are the colours the console
//! API can show too, so a legacy Windows console is not left with the dimmed
//! text it cannot draw.

use super::banner::{self, Role};
use super::table::{self, LineKind, TypeRow};
use super::term::{self, sanitize, truncate_middle};
use super::{Finding, Level, Row, Tone};
use crate::util::human_size;
use anstyle::{AnsiColor, Style};
use std::fmt::Write as _;

/// Width of the rules above and below a block in plain output (a pipe, the
/// log file).
const RULE_WIDTH: usize = 60;

/// Widest rule on a terminal: the same width as the results table.
const TERMINAL_RULE_WIDTH: usize = 78;

fn fg(color: AnsiColor) -> Style {
    Style::new().fg_color(Some(color.into()))
}

/// Frames, timestamps and secondary text.
fn gray() -> Style {
    fg(AnsiColor::BrightBlack)
}

/// Headings, the status line and good news.
fn green() -> Style {
    fg(AnsiColor::Green)
}

fn bold() -> Style {
    Style::new().bold()
}

/// Style of the `[x]` tag of a log level.
fn tag_style(level: Level) -> Style {
    match level {
        Level::Info | Level::Negative => gray(),
        Level::Success => green(),
        Level::Warn => fg(AnsiColor::Yellow),
        Level::Error => fg(AnsiColor::BrightRed).bold(),
        Level::Debug => fg(AnsiColor::Magenta).dimmed(),
    }
}

/// Style of a validity class in a finding line.
fn validity_style(validity: &str) -> Style {
    match validity {
        "verified" => green(),
        "suspect" => fg(AnsiColor::Red),
        "partial" => fg(AnsiColor::Yellow),
        "repaired" => fg(AnsiColor::Cyan),
        _ => Style::new(),
    }
}

fn banner_style(role: Role) -> Style {
    match role {
        // The ASCII banner shares the palette of the window one: the noise is
        // gray and the carved window green. Cyan and dim (the D-126 colours)
        // are not used: the console API drops dim.
        Role::Noise => gray(),
        Role::Window => green(),
        Role::Title => fg(AnsiColor::BrightWhite).bold(),
        Role::Tagline | Role::Frame => gray(),
        Role::Notice => fg(AnsiColor::Yellow),
        Role::Marker | Role::Wordmark => green(),
        Role::Plain => Style::new(),
    }
}

/// Append `text` wrapped in `style`.
fn styled(out: &mut String, style: Style, text: &str) {
    let _ = write!(out, "{}{text}{}", style.render(), style.render_reset());
}

impl Level {
    /// The bracketed tag printed in front of a log line.
    pub(crate) fn tag(self) -> &'static str {
        match self {
            Level::Info => "[*]",
            Level::Success => "[+]",
            Level::Negative => "[-]",
            Level::Warn => "[!]",
            Level::Error => "[ERROR]",
            Level::Debug => "[DEBUG]",
        }
    }
}

/// `[HH:MM:SS] [*] message`, one line per line of `text`.
pub(super) fn log_line(level: Level, unix: u64, text: &str, out: &mut String) {
    let stamp = format!("[{}]", term::clock(unix));
    let mut any = false;
    for line in text.lines() {
        any = true;
        styled(out, gray(), &stamp);
        out.push(' ');
        styled(out, tag_style(level), level.tag());
        out.push(' ');
        out.push_str(&sanitize(line));
        out.push('\n');
    }
    if !any {
        styled(out, gray(), &stamp);
        out.push(' ');
        styled(out, tag_style(level), level.tag());
        out.push('\n');
    }
}

/// Columns taken by a finding line before its file name.
const FINDING_FIXED: usize = 4 + 4 + 2 + 24 + 2 + 9 + 2 + 10 + 2;

/// The shortest name worth showing next to the decimal offset; on a narrower
/// terminal the decimal offset (which the hex offset repeats) is dropped.
const FINDING_MIN_NAME: usize = 18;

/// Whether a line limited to `max_width` columns drops the decimal offset.
fn finding_compact(max_width: Option<usize>) -> bool {
    max_width.is_some_and(|w| w.saturating_sub(1) < FINDING_FIXED + FINDING_MIN_NAME)
}

/// Width of the offset column of a finding line.
fn finding_offset_width(compact: bool) -> usize {
    if compact {
        10
    } else {
        24
    }
}

/// `[+] JPEG  0x0000a000 (40960)  12.3 KiB  structural  00001_jpg_....jpg`.
///
/// Findings carry no timestamp: the line starts with `[+] ` in column 0 and
/// there is exactly one per published file. With `max_width` the file name is
/// shortened in the middle so the line does not wrap (the decimal offset is
/// dropped first on a narrow terminal); without it (a pipe or a log file) the
/// line is complete.
pub(super) fn finding_line(f: &Finding, max_width: Option<usize>, out: &mut String) {
    let kind = sanitize(&f.kind);
    let size = human_size(f.size);
    let validity = sanitize(&f.validity);
    let path = sanitize(&f.path);
    // D-536 (N-U6): the columns the fields really take, since a type name
    // longer than 4 (`SQLite`) or a large offset widens its column past the
    // nominal budget; a line whose full form would not fit drops the decimal
    // offset like a narrow terminal does.
    let cols = |text: &str, min: usize| text.chars().count().max(min);
    let full = format!("0x{:08x} ({})", f.offset, f.offset);
    let fixed_with = |offset: &str, offset_width: usize| {
        4 + cols(&kind, 4)
            + 2
            + cols(offset, offset_width)
            + 2
            + cols(&size, 9)
            + 2
            + cols(&validity, 10)
            + 2
    };
    let compact = finding_compact(max_width)
        || max_width.is_some_and(|w| {
            w.saturating_sub(1) < fixed_with(&full, finding_offset_width(false)) + FINDING_MIN_NAME
        });
    let offset = if compact {
        format!("0x{:08x}", f.offset)
    } else {
        full
    };
    let offset_width = finding_offset_width(compact);
    let name = match max_width {
        Some(width) => {
            let fixed = fixed_with(&offset, offset_width);
            let room = width.saturating_sub(1).saturating_sub(fixed).max(12);
            truncate_middle(&path, room)
        }
        None => path.into_owned(),
    };
    styled(out, tag_style(Level::Success), "[+]");
    out.push(' ');
    styled(out, bold(), &format!("{kind:<4}"));
    out.push_str("  ");
    styled(out, gray(), &format!("{offset:<offset_width$}"));
    out.push_str("  ");
    out.push_str(&format!("{size:>9}"));
    out.push_str("  ");
    styled(out, validity_style(&validity), &format!("{validity:<10}"));
    out.push_str("  ");
    out.push_str(&name);
    out.push('\n');
}

/// The column headings above the first finding of a run on a terminal, in the
/// columns of [`finding_line`] (`max_width` decides the compact form the same
/// way). The `[+] ` tag column stays blank, so a header never matches
/// `grep '^\[+\] '`.
pub(super) fn finding_header(max_width: Option<usize>, out: &mut String) {
    let offset_width = finding_offset_width(finding_compact(max_width));
    let text = format!(
        "    {:<4}  {:<offset_width$}  {:>9}  {:<10}  {}",
        "TYPE", "OFFSET", "SIZE", "VALIDITY", "FILE"
    );
    styled(out, gray(), &text);
    out.push('\n');
}

/// `-- Title ------`: a heading rule `width` columns wide, in green.
fn rule(title: &str, width: usize, out: &mut String) {
    let head = format!("-- {title} ");
    let fill = width.saturating_sub(head.chars().count());
    styled(out, green(), &format!("{head}{}", "-".repeat(fill)));
    out.push('\n');
}

/// How a key/value block ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlockEnd {
    /// A closing gray rule as wide as the opening one.
    Rule,
    /// A blank line.
    Blank,
}

/// How a key/value block is laid out.
#[derive(Clone, Copy, Debug)]
pub(super) struct BlockLayout {
    /// Shorten values in the middle to fit this many columns (terminals only).
    pub(super) value_max: Option<usize>,
    /// Width of the heading rule and of the closing rule.
    pub(super) rule_width: usize,
    /// What closes the block.
    pub(super) end: BlockEnd,
}

/// Width of the heading and closing rules on a terminal that has `limit`
/// usable columns: as wide as the results table, never wider than the terminal.
pub(super) fn terminal_rule_width(limit: usize) -> usize {
    limit.min(TERMINAL_RULE_WIDTH)
}

impl BlockLayout {
    /// The layout of a terminal that has `limit` usable columns.
    pub(super) fn terminal(limit: usize, end: BlockEnd) -> Self {
        Self {
            value_max: Some(limit),
            rule_width: terminal_rule_width(limit),
            end,
        }
    }
}

/// An aligned key/value block between two rules. `value_max` shortens values
/// in the middle (terminals only). This is the plain layout of a pipe and of
/// the log file; [`block_rows`] draws the terminal one.
pub(super) fn block(
    title: &str,
    rows: &[(String, String)],
    value_max: Option<usize>,
    out: &mut String,
) {
    let rows: Vec<Row> = rows
        .iter()
        .map(|(key, value)| Row::new(key.as_str(), value.as_str()))
        .collect();
    let layout = BlockLayout {
        value_max,
        rule_width: RULE_WIDTH,
        end: BlockEnd::Rule,
    };
    block_rows(title, &rows, layout, out);
}

/// A key/value block: a green heading rule, the rows (bold key, gray colon,
/// the value coloured by its [`Tone`]) and the closing line of the layout.
pub(super) fn block_rows(title: &str, rows: &[Row], layout: BlockLayout, out: &mut String) {
    let key_width = rows
        .iter()
        .map(|row| row.key.chars().count())
        .max()
        .unwrap_or(0);
    rule(title, layout.rule_width, out);
    for row in rows {
        let value = sanitize(&row.value);
        let value = match layout.value_max {
            Some(max) => {
                let room = max.saturating_sub(key_width + 5).max(10);
                truncate_middle(&value, room)
            }
            None => value.into_owned(),
        };
        out.push_str("  ");
        styled(out, bold(), &format!("{:<key_width$}", sanitize(&row.key)));
        out.push(' ');
        styled(out, gray(), ":");
        out.push(' ');
        styled(out, tone_style(row.tone), &value);
        out.push('\n');
    }
    match layout.end {
        BlockEnd::Rule => {
            styled(out, gray(), &"-".repeat(layout.rule_width));
            out.push('\n');
        }
        BlockEnd::Blank => out.push('\n'),
    }
}

/// Style of a block value.
fn tone_style(tone: Tone) -> Style {
    match tone {
        Tone::Plain => Style::new(),
        Tone::Good => green(),
        Tone::Warn => fg(AnsiColor::Yellow),
    }
}

/// The results table with its legend (plain layout: a 60-column rule).
pub(super) fn table_block(rows: &[TypeRow], width: usize, out: &mut String) {
    table_block_with(rows, width, RULE_WIDTH, out);
}

/// The results table with its legend under a heading rule `rule_width` wide.
pub(super) fn table_block_with(
    rows: &[TypeRow],
    width: usize,
    rule_width: usize,
    out: &mut String,
) {
    rule("Results", rule_width, out);
    for line in table::render_table(rows, width) {
        let style = match line.kind {
            LineKind::Border => gray(),
            LineKind::Header | LineKind::Total => bold(),
            LineKind::Row => Style::new(),
        };
        styled(out, style, &line.text);
        out.push('\n');
    }
    for line in table::legend_for(width) {
        out.push_str("  ");
        styled(out, gray(), &line);
        out.push('\n');
    }
}

/// The ASCII banner: logo, version, tagline and disclaimer followed by a
/// blank line.
pub(super) fn banner_block(version: &str, width: usize, out: &mut String) {
    for line in banner::banner_lines(version, width) {
        for span in line {
            styled(out, banner_style(span.role), &span.text);
        }
        out.push('\n');
    }
    out.push('\n');
}

/// The window banner for a terminal `width` columns wide, or `false` (and
/// nothing written) when its frame does not fit.
pub(super) fn window_banner_block(version: &str, width: usize, out: &mut String) -> bool {
    let Some(lines) = banner::window_lines(version, width) else {
        return false;
    };
    for line in lines {
        for span in line {
            styled(out, banner_style(span.role), &span.text);
        }
        out.push('\n');
    }
    true
}

/// `hint: ...` aligned under the message of the line above it.
pub(super) fn hint_line(text: &str, out: &mut String) {
    // "[HH:MM:SS] " is 11 columns.
    out.push_str("           ");
    styled(out, fg(AnsiColor::BrightCyan).bold(), "hint:");
    out.push(' ');
    out.push_str(&sanitize(text));
    out.push('\n');
}

/// `[*] ending @ 10:18:44 UTC /2026-12-12/`.
pub(super) fn ending_line(unix: u64, out: &mut String) {
    styled(out, tag_style(Level::Info), "[*]");
    let _ = writeln!(
        out,
        " ending @ {} UTC /{}/",
        term::clock(unix),
        term::date(unix)
    );
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn plain(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

    fn finding() -> Finding {
        Finding {
            kind: "JPEG".into(),
            offset: 0xa000,
            size: 12_595,
            validity: "structural".into(),
            path: "00001_jpg_000000000000a000.jpg".into(),
        }
    }

    #[test]
    fn a_log_line_is_stamped_tagged_and_sanitised() {
        let mut out = String::new();
        log_line(Level::Warn, 1_797_070_503, "bad \u{1b}[31mthing", &mut out);
        assert_eq!(
            plain(&out),
            "[10:15:03] [!] bad \\x1b[31mthing\n",
            "escape bytes in a message never reach the terminal"
        );
        assert!(out.contains("\u{1b}["), "styled output carries colour");
    }

    #[test]
    fn multi_line_messages_repeat_the_prefix() {
        let mut out = String::new();
        log_line(Level::Info, 0, "first\nsecond", &mut out);
        assert_eq!(plain(&out), "[00:00:00] [*] first\n[00:00:00] [*] second\n");
        let mut empty = String::new();
        log_line(Level::Error, 0, "", &mut empty);
        assert_eq!(plain(&empty), "[00:00:00] [ERROR]\n");
    }

    #[test]
    fn every_level_has_its_documented_tag() {
        let tags: Vec<&str> = [
            Level::Info,
            Level::Success,
            Level::Negative,
            Level::Warn,
            Level::Error,
            Level::Debug,
        ]
        .iter()
        .map(|l| l.tag())
        .collect();
        assert_eq!(tags, ["[*]", "[+]", "[-]", "[!]", "[ERROR]", "[DEBUG]"]);
    }

    #[test]
    fn a_finding_line_starts_with_the_tag_and_has_no_timestamp() {
        let mut out = String::new();
        finding_line(&finding(), None, &mut out);
        let text = plain(&out);
        assert!(text.starts_with("[+] JPEG  0x0000a000 (40960)"), "{text}");
        assert!(text.contains("12.3 KiB"), "{text}");
        assert!(text.contains("structural"), "{text}");
        assert!(
            text.trim_end().ends_with("00001_jpg_000000000000a000.jpg"),
            "{text}"
        );
        assert_eq!(text.matches('\n').count(), 1);
    }

    #[test]
    fn a_finding_line_shortens_only_the_name_and_only_with_a_width() {
        let mut long = finding();
        long.path = format!("part1/{}.jpg", "x".repeat(80));
        let mut wide = String::new();
        finding_line(&long, None, &mut wide);
        assert!(
            plain(&wide).contains(&"x".repeat(80)),
            "a pipe gets the whole name"
        );
        for width in [60usize, 80, 120] {
            let mut cut = String::new();
            finding_line(&long, Some(width), &mut cut);
            let text = plain(&cut);
            let line = text.trim_end_matches('\n');
            assert!(line.chars().count() < width, "{width}: {line}");
            assert!(line.contains("..."), "{line}");
            assert!(line.starts_with("[+] JPEG"), "{line}");
        }
    }

    #[test]
    fn d536_a_long_type_or_offset_still_fits_the_width() {
        let mut wide = finding();
        wide.kind = "SQLite".into();
        wide.offset = u64::MAX;
        wide.path = format!("part1/{}.sqlite", "x".repeat(80));
        for width in [80usize, 100, 120] {
            let mut out = String::new();
            finding_line(&wide, Some(width), &mut out);
            let text = plain(&out);
            let line = text.trim_end_matches('\n');
            assert!(line.chars().count() < width, "{width}: {line}");
        }
    }

    #[test]
    fn a_narrow_finding_line_drops_the_decimal_offset_and_keeps_the_hex_one() {
        let mut out = String::new();
        finding_line(&finding(), Some(60), &mut out);
        let text = plain(&out);
        assert!(text.starts_with("[+] JPEG  0x0000a000  "), "{text}");
        assert!(!text.contains("(40960)"), "{text}");
        let mut roomy = String::new();
        finding_line(&finding(), Some(100), &mut roomy);
        assert!(
            plain(&roomy).contains("0x0000a000 (40960)"),
            "{}",
            plain(&roomy)
        );
        // The log file and pipes always get the complete line.
        let mut full = String::new();
        finding_line(&finding(), None, &mut full);
        assert!(plain(&full).contains("(40960)"));
    }

    #[test]
    fn a_block_aligns_its_keys() {
        let rows = vec![
            ("Input".to_string(), "disk.img".to_string()),
            ("Output dir".to_string(), "/cases/out".to_string()),
        ];
        let mut out = String::new();
        block("Run configuration", &rows, None, &mut out);
        let text = plain(&out);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("-- Run configuration -"), "{text}");
        assert_eq!(lines[1], "  Input      : disk.img");
        assert_eq!(lines[2], "  Output dir : /cases/out");
        assert!(lines[3].chars().all(|c| c == '-'));
        assert!(lines.iter().all(|l| l.chars().count() <= RULE_WIDTH));
    }

    #[test]
    fn long_values_are_shortened_on_a_terminal_only() {
        let long = format!("/evidence/{}/disk.img", "case".repeat(30));
        let rows = vec![("Input".to_string(), long.clone())];
        let mut tty = String::new();
        block("Run configuration", &rows, Some(79), &mut tty);
        assert!(plain(&tty).lines().nth(1).unwrap().chars().count() <= 79);
        assert!(plain(&tty).contains("..."));
        let mut piped = String::new();
        block("Run configuration", &rows, None, &mut piped);
        assert!(plain(&piped).contains(&long));
    }

    #[test]
    fn the_table_block_is_framed_and_ends_with_the_legend() {
        let rows = vec![TypeRow {
            kind: "PNG".into(),
            files: 2,
            structural: 2,
            bytes: 2048,
            ..TypeRow::default()
        }];
        let mut out = String::new();
        table_block(&rows, 80, &mut out);
        let text = plain(&out);
        assert!(text.starts_with("-- Results -"), "{text}");
        assert!(text.contains("| PNG"), "{text}");
        assert!(text.contains("content not checked"), "{text}");
        assert!(!text.contains("COMPLETE"));
        assert!(text.lines().all(|l| l.chars().count() < 80), "{text}");
    }

    #[test]
    fn a_hint_sits_under_the_message() {
        let mut out = String::new();
        hint_line("try --force", &mut out);
        assert_eq!(plain(&out), "           hint: try --force\n");
    }

    #[test]
    fn the_ending_line_names_the_time_and_date_in_utc() {
        let mut out = String::new();
        ending_line(1_797_070_503, &mut out);
        assert_eq!(plain(&out), "[*] ending @ 10:15:03 UTC /2026-12-12/\n");
    }

    #[test]
    fn the_banner_block_ends_with_a_blank_line() {
        let mut out = String::new();
        banner_block("0.1.0", 80, &mut out);
        let text = plain(&out);
        assert!(text.ends_with("\n\n"), "{text:?}");
        assert!(text.contains("Lazare v0.1.0"));
    }

    /// Every parameter of every `ESC [ ... m` sequence in `text`.
    fn sgr_params(text: &str) -> Vec<u32> {
        let mut params = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find("\u{1b}[") {
            let after = &rest[start + 2..];
            let end = after.find('m').expect("an unterminated sequence");
            for part in after[..end].split(';') {
                params.push(part.parse().expect("a numeric parameter"));
            }
            rest = &after[end + 1..];
        }
        params
    }

    /// The opening sequence of the first styled run that contains `needle`.
    fn style_of(text: &str, needle: &str) -> String {
        let at = text.find(needle).expect("the text is in the output");
        let open = text[..at].rfind("\u{1b}[").expect("it is styled");
        let end = open + text[open..].find('m').unwrap() + 1;
        text[open..end].to_string()
    }

    fn type_rows() -> Vec<TypeRow> {
        vec![
            TypeRow {
                kind: "JPEG".into(),
                files: 3,
                verified: 1,
                structural: 2,
                bytes: 4096,
                ..TypeRow::default()
            },
            TypeRow {
                kind: "PDF".into(),
                files: 1,
                partial: 1,
                bytes: 512,
                ..TypeRow::default()
            },
        ]
    }

    /// Everything the UI can print, styled, on a terminal.
    fn everything() -> String {
        let mut out = String::new();
        for level in [
            Level::Info,
            Level::Success,
            Level::Negative,
            Level::Warn,
            Level::Error,
            Level::Debug,
        ] {
            log_line(level, 3_600, "message", &mut out);
        }
        for validity in ["verified", "structural", "suspect", "partial", "repaired"] {
            let mut f = finding();
            f.validity = validity.into();
            finding_line(&f, Some(100), &mut out);
        }
        finding_header(Some(100), &mut out);
        let rows = [
            Row::new("Status", "finished").toned(Tone::Good),
            Row::new("Output", "somewhere").toned(Tone::Warn),
            Row::new("Input", "disk.img"),
        ];
        block_rows(
            "Summary",
            &rows,
            BlockLayout::terminal(79, BlockEnd::Rule),
            &mut out,
        );
        block_rows(
            "Run configuration",
            &rows,
            BlockLayout::terminal(79, BlockEnd::Blank),
            &mut out,
        );
        table_block_with(&type_rows(), 100, 78, &mut out);
        banner_block("1.2.3", 100, &mut out);
        assert!(window_banner_block("1.2.3", 100, &mut out));
        hint_line("try something", &mut out);
        ending_line(0, &mut out);
        out
    }

    #[test]
    fn only_the_sixteen_basic_colours_are_ever_used() {
        // The Windows console API cannot draw 256-colour or true-colour
        // sequences, so a legacy console (and anything that translates
        // sequences) must never be sent one: foreground 30-37 and 90-97,
        // bold (1), dim (2, the debug tag only) and the resets (0).
        let all = everything();
        let params = sgr_params(&all);
        assert!(!params.is_empty());
        for param in params {
            assert!(
                matches!(param, 0 | 1 | 2 | 30..=37 | 90..=97),
                "SGR parameter {param} is outside the basic palette"
            );
        }
    }

    #[test]
    fn dim_text_is_used_only_for_the_debug_tag() {
        // The console API drops `dim`; gray (bright black) carries the quiet
        // text instead.
        let mut quiet = String::new();
        for level in [
            Level::Info,
            Level::Success,
            Level::Negative,
            Level::Warn,
            Level::Error,
        ] {
            log_line(level, 0, "m", &mut quiet);
        }
        finding_line(&finding(), Some(100), &mut quiet);
        block_rows(
            "T",
            &[Row::new("k", "v")],
            BlockLayout::terminal(79, BlockEnd::Rule),
            &mut quiet,
        );
        table_block_with(&type_rows(), 100, 78, &mut quiet);
        window_banner_block("1.0.0", 100, &mut quiet);
        banner_block("1.0.0", 100, &mut quiet);
        hint_line("try --force", &mut quiet);
        ending_line(0, &mut quiet);
        assert!(!sgr_params(&quiet).contains(&2), "{quiet:?}");
    }

    #[test]
    fn log_tags_use_the_designed_colours() {
        let mut out = String::new();
        for level in [Level::Info, Level::Negative, Level::Success, Level::Warn] {
            log_line(level, 0, "m", &mut out);
        }
        assert_eq!(
            style_of(&out, "[00:00:00]"),
            "\u{1b}[90m",
            "timestamps are gray"
        );
        assert_eq!(style_of(&out, "[*]"), "\u{1b}[90m");
        assert_eq!(style_of(&out, "[-]"), "\u{1b}[90m");
        assert_eq!(style_of(&out, "[+]"), "\u{1b}[32m");
        assert_eq!(style_of(&out, "[!]"), "\u{1b}[33m");
        let mut error = String::new();
        log_line(Level::Error, 0, "m", &mut error);
        assert_eq!(
            style_of(&error, "[ERROR]"),
            "\u{1b}[91m",
            "errors are bright red"
        );
        assert!(error.contains("\u{1b}[1m"), "errors stay bold: {error:?}");
    }

    #[test]
    fn a_finding_is_coloured_by_column() {
        let mut out = String::new();
        finding_line(&finding(), Some(100), &mut out);
        assert_eq!(style_of(&out, "[+]"), "\u{1b}[32m", "the tag is green");
        assert_eq!(style_of(&out, "JPEG"), "\u{1b}[1m", "the kind is bold");
        assert_eq!(
            style_of(&out, "0x0000a000"),
            "\u{1b}[90m",
            "the offset is gray"
        );
        assert!(!out.contains("\u{1b}[36m"), "the offset is no longer cyan");
        assert!(
            !out.contains("12.3 KiB\u{1b}"),
            "the size has the default colour"
        );
        for (validity, code) in [("verified", "32"), ("partial", "33"), ("suspect", "31")] {
            let mut f = finding();
            f.validity = validity.into();
            let mut line = String::new();
            finding_line(&f, None, &mut line);
            assert_eq!(
                style_of(&line, validity),
                format!("\u{1b}[{code}m"),
                "{validity}"
            );
        }
        let mut structural = String::new();
        finding_line(&finding(), None, &mut structural);
        assert!(
            structural.contains("  structural  "),
            "structural has the default colour: {structural:?}"
        );
    }

    #[test]
    fn the_finding_header_sits_over_the_finding_columns() {
        for width in [None, Some(100), Some(79), Some(60)] {
            let mut header = String::new();
            finding_header(width, &mut header);
            let mut line = String::new();
            finding_line(&finding(), width, &mut line);
            let (header, line) = (plain(&header), plain(&line));
            let at = |text: &str, needle: &str| text.find(needle).unwrap_or(usize::MAX);
            assert_eq!(header.matches('\n').count(), 1);
            assert!(
                !header.starts_with("[+]"),
                "a header is not a finding: {header:?}"
            );
            assert_eq!(at(&header, "TYPE"), at(&line, "JPEG"), "{width:?}");
            assert_eq!(at(&header, "OFFSET"), at(&line, "0x0000a000"), "{width:?}");
            assert_eq!(
                at(&header, "SIZE") + 4,
                at(&line, "KiB") + 3,
                "{width:?} size ends align"
            );
            assert_eq!(
                at(&header, "VALIDITY"),
                at(&line, "structural"),
                "{width:?}"
            );
            assert_eq!(
                at(&header, "FILE"),
                at(&line, "structural") + 12,
                "{width:?}: the name follows the 10-column validity and two spaces"
            );
        }
        let mut header = String::new();
        finding_header(Some(100), &mut header);
        assert_eq!(
            plain(&header),
            "    TYPE  OFFSET                         SIZE  VALIDITY    FILE\n"
        );
        assert_eq!(
            style_of(&header, "TYPE"),
            "\u{1b}[90m",
            "the header is gray"
        );
    }

    #[test]
    fn a_terminal_block_has_a_green_rule_and_a_gray_closing_rule() {
        let rows = [
            Row::new("Status", "finished").toned(Tone::Good),
            Row::new("Elapsed", "1 s"),
        ];
        let mut out = String::new();
        block_rows(
            "Summary",
            &rows,
            BlockLayout::terminal(100, BlockEnd::Rule),
            &mut out,
        );
        let text = plain(&out);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].starts_with("-- Summary -"), "{text}");
        assert_eq!(lines[0].chars().count(), 78, "as wide as the results table");
        assert_eq!(lines[1], "  Status  : finished");
        assert_eq!(lines[2], "  Elapsed : 1 s");
        assert_eq!(lines[3], "-".repeat(78));
        assert_eq!(
            style_of(&out, "-- Summary"),
            "\u{1b}[32m",
            "the heading rule is green"
        );
        assert_eq!(
            style_of(&out, &"-".repeat(78)),
            "\u{1b}[90m",
            "the closing rule is gray"
        );
        assert_eq!(style_of(&out, "Status"), "\u{1b}[1m", "keys are bold");
        assert_eq!(style_of(&out, ":"), "\u{1b}[90m", "colons are gray");
        assert_eq!(
            style_of(&out, "finished"),
            "\u{1b}[32m",
            "a good value is green"
        );
        assert_eq!(
            style_of(&out, "1 s"),
            "\u{1b}[0m",
            "a plain value has no colour of its own"
        );
    }

    #[test]
    fn a_configuration_block_ends_in_a_blank_line_instead_of_a_rule() {
        let rows = [Row::new("Input", "disk.img")];
        let mut out = String::new();
        block_rows(
            "Run configuration",
            &rows,
            BlockLayout::terminal(100, BlockEnd::Blank),
            &mut out,
        );
        assert_eq!(
            plain(&out),
            format!(
                "-- Run configuration {}\n  Input : disk.img\n\n",
                "-".repeat(78 - 21)
            )
        );
    }

    #[test]
    fn the_rules_never_exceed_the_terminal() {
        for limit in [40usize, 59, 78, 79, 200] {
            let mut out = String::new();
            let rows = [Row::new("A", "b")];
            block_rows(
                "Summary",
                &rows,
                BlockLayout::terminal(limit, BlockEnd::Rule),
                &mut out,
            );
            for line in plain(&out).lines() {
                assert!(line.chars().count() <= limit.min(78), "{limit}: {line:?}");
            }
        }
        assert_eq!(terminal_rule_width(59), 59);
        assert_eq!(terminal_rule_width(500), 78);
    }

    #[test]
    fn a_value_tone_colours_only_the_value() {
        let rows = [Row::new("Status", "incomplete").toned(Tone::Warn)];
        let mut out = String::new();
        block_rows(
            "Summary",
            &rows,
            BlockLayout::terminal(100, BlockEnd::Rule),
            &mut out,
        );
        assert_eq!(style_of(&out, "incomplete"), "\u{1b}[33m");
        assert_eq!(style_of(&out, "Status"), "\u{1b}[1m");
    }

    #[test]
    fn the_plain_block_is_unchanged_for_pipes_and_the_log() {
        let rows = vec![("Version".to_string(), "1.2.3".to_string())];
        let mut out = String::new();
        block("Run configuration", &rows, None, &mut out);
        assert_eq!(
            plain(&out),
            format!(
                "-- Run configuration {}\n  Version : 1.2.3\n{}\n",
                "-".repeat(RULE_WIDTH - 21),
                "-".repeat(RULE_WIDTH)
            )
        );
    }

    #[test]
    fn the_results_table_rule_is_green_and_its_frame_gray() {
        let mut out = String::new();
        table_block_with(&type_rows(), 100, 78, &mut out);
        let text = plain(&out);
        let first = text.lines().next().unwrap();
        assert!(first.starts_with("-- Results -"), "{first}");
        assert_eq!(first.chars().count(), 78);
        assert_eq!(style_of(&out, "-- Results"), "\u{1b}[32m");
        assert_eq!(style_of(&out, "+------+"), "\u{1b}[90m", "borders are gray");
        assert_eq!(style_of(&out, "TYPE"), "\u{1b}[1m", "the header is bold");
        assert_eq!(style_of(&out, "ALL"), "\u{1b}[1m", "the total is bold");
        assert_eq!(
            style_of(&out, "VERIFIED ="),
            "\u{1b}[90m",
            "the legend is gray"
        );
        let mut plain_layout = String::new();
        table_block(&type_rows(), 100, &mut plain_layout);
        assert_eq!(
            plain(&plain_layout).lines().next().unwrap().chars().count(),
            RULE_WIDTH,
            "a pipe keeps the 60-column rule"
        );
    }

    #[test]
    fn the_window_banner_block_keeps_its_glyphs_through_every_stripper() {
        let mut styled_text = String::new();
        assert!(window_banner_block("1.2.3", 100, &mut styled_text));
        let expected: String = banner::window_lines("1.2.3", 100)
            .unwrap()
            .iter()
            .map(|line| {
                format!(
                    "{}\n",
                    line.iter().map(|s| s.text.as_str()).collect::<String>()
                )
            })
            .collect();
        assert!(expected.contains('\u{2588}') && expected.contains('\u{250c}'));
        assert_eq!(plain(&styled_text), expected, "strip_str");
        // The stream the `NO_COLOR` and log paths use, fed in awkward pieces
        // that split every multi-byte character.
        for chunk in [1usize, 2, 3, 5, 7, 64, 4096] {
            let mut stream = anstream::StripStream::new(Vec::new());
            for piece in styled_text.as_bytes().chunks(chunk) {
                std::io::Write::write_all(&mut stream, piece).unwrap();
            }
            std::io::Write::flush(&mut stream).unwrap();
            assert_eq!(
                String::from_utf8(stream.into_inner()).unwrap(),
                expected,
                "StripStream with {chunk}-byte writes"
            );
        }
    }

    #[test]
    fn a_banner_that_does_not_fit_writes_nothing() {
        let mut out = String::new();
        assert!(!window_banner_block("1.2.3", 40, &mut out));
        assert!(out.is_empty());
    }

    #[test]
    fn the_ascii_banner_uses_the_same_gray_and_green_as_the_window_one() {
        let mut out = String::new();
        banner_block("1.2.3", 100, &mut out);
        assert_eq!(style_of(&out, ".:::..'"), "\u{1b}[90m", "the noise is gray");
        assert_eq!(
            style_of(&out, "|    L   A   Z"),
            "\u{1b}[32m",
            "the carved window is green"
        );
        assert_eq!(
            style_of(&out, "forensic file carving"),
            "\u{1b}[90m",
            "the tagline is gray"
        );
        assert_eq!(
            style_of(&out, "For authorized"),
            "\u{1b}[33m",
            "the notice is yellow"
        );
        assert!(
            !out.contains("\u{1b}[36m") && !out.contains("\u{1b}[96m"),
            "no cyan: {out:?}"
        );
        assert!(!sgr_params(&out).contains(&2), "no dim: {out:?}");
    }

    #[test]
    fn the_ascii_banner_stays_pure_ascii() {
        for width in [20usize, 60, 80, 200] {
            let mut out = String::new();
            banner_block("1.2.3", width, &mut out);
            assert!(plain(&out).is_ascii(), "width {width}");
        }
    }
}
