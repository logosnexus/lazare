//! Terminal facts: colour policy, width, sanitising and truncation.
//!
//! The decisions are pure functions of their arguments; the process
//! environment is read by thin wrappers so the policy can be unit-tested
//! without touching global state.

use clap::ValueEnum;
use std::borrow::Cow;
use std::fmt::Write as _;

/// The `--color` argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ColorMode {
    /// Colour when stderr is a terminal and the environment allows it.
    Auto,
    /// Colour even when the output is piped or redirected.
    Always,
    /// Plain text only.
    Never,
}

/// Everything the colour decision depends on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ColorPolicy {
    pub(crate) mode: ColorMode,
    /// `--no-color`: wins over every other input.
    pub(crate) no_color_flag: bool,
    /// `NO_COLOR` is set to a non-empty value.
    pub(crate) no_color_env: bool,
    /// `CLICOLOR=0`.
    pub(crate) clicolor_off: bool,
    /// `TERM=dumb`.
    pub(crate) term_dumb: bool,
    /// The human stream (stderr) is a terminal.
    pub(crate) is_tty: bool,
}

impl ColorPolicy {
    /// Read the environment variables that influence colour.
    pub(crate) fn from_env(mode: ColorMode, no_color_flag: bool, is_tty: bool) -> Self {
        let no_color_env = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let clicolor_off = std::env::var_os("CLICOLOR").is_some_and(|v| v == "0");
        let term_dumb = std::env::var_os("TERM").is_some_and(|v| v == "dumb");
        Self {
            mode,
            no_color_flag,
            no_color_env,
            clicolor_off,
            term_dumb,
            is_tty,
        }
    }

    /// Whether styled output is wanted.
    ///
    /// Precedence: `--no-color`, then an explicit `--color always|never`
    /// (which therefore overrides `NO_COLOR`, as no-color.org allows for
    /// command-line flags), then the automatic rule: a terminal, no
    /// `NO_COLOR`, no `CLICOLOR=0`, no `TERM=dumb`.
    pub(crate) fn enabled(&self) -> bool {
        if self.no_color_flag {
            return false;
        }
        match self.mode {
            ColorMode::Never => false,
            ColorMode::Always => true,
            ColorMode::Auto => {
                self.is_tty && !self.no_color_env && !self.clicolor_off && !self.term_dumb
            }
        }
    }
}

/// Which characters the banner may use (D-134).
///
/// Only the banner is ever non-ASCII; the log lines, tables, rules and the
/// status line are ASCII on every terminal, so `--no-banner` is the one
/// switch a user needs if the automatic choice is wrong for their console.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Charset {
    /// Only ASCII.
    Ascii,
    /// Block and box-drawing characters.
    Unicode,
}

/// `TERM_PROGRAM` values of terminal emulators that draw UTF-8 text, block
/// elements and box-drawing characters without a locale having to say so.
const UTF8_TERMINAL_PROGRAMS: [&str; 7] = [
    "Apple_Terminal",
    "iTerm.app",
    "vscode",
    "WezTerm",
    "ghostty",
    "Hyper",
    "WarpTerminal",
];

/// Language codes whose terminals commonly draw the East Asian *ambiguous
/// width* characters (box drawing, block elements) two columns wide, which
/// would break every frame; they get the ASCII banner.
const AMBIGUOUS_WIDE_LANGUAGES: [&str; 3] = ["ja", "ko", "zh"];

/// Everything the character-set decision depends on.
///
/// Like [`ColorPolicy`] it is a plain value: [`CharsetPolicy::from_env`] reads
/// the process environment, and the decision itself is a pure function of the
/// fields, so every platform's rules are unit-tested on any host.
#[derive(Clone, Debug, Default)]
pub(crate) struct CharsetPolicy {
    /// The program runs on Windows (`cfg!(windows)`).
    pub(crate) windows: bool,
    /// The human stream (stderr) is a terminal.
    pub(crate) is_tty: bool,
    /// `TERM`.
    pub(crate) term: Option<String>,
    /// `LC_ALL`.
    pub(crate) lc_all: Option<String>,
    /// `LC_CTYPE`.
    pub(crate) lc_ctype: Option<String>,
    /// `LANG`.
    pub(crate) lang: Option<String>,
    /// `TERM_PROGRAM`.
    pub(crate) term_program: Option<String>,
    /// `WT_SESSION` is set: Windows Terminal (also seen from WSL).
    pub(crate) windows_terminal: bool,
    /// `ConEmuPID` is set: `ConEmu` or Cmder.
    pub(crate) conemu: bool,
    /// `MSYSTEM` is set: MSYS2 or Git Bash (mintty).
    pub(crate) msys: bool,
}

/// A variable's value, `None` when it is unset, empty or not Unicode.
fn env_text(name: &str) -> Option<String> {
    clean_env(std::env::var_os(name))
}

/// The value of [`env_text`] for an already read variable.
fn clean_env(value: Option<std::ffi::OsString>) -> Option<String> {
    value
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
}

/// The locale says UTF-8 (`en_US.UTF-8`, `C.utf8`, or macOS's bare `UTF-8`).
fn locale_is_utf8(locale: &str) -> bool {
    let lower = locale.to_ascii_lowercase();
    lower.contains("utf-8") || lower.contains("utf8")
}

/// The locale's language is one of [`AMBIGUOUS_WIDE_LANGUAGES`].
fn locale_is_ambiguous_wide(locale: &str) -> bool {
    let language = locale
        .split(['_', '.', '@'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    AMBIGUOUS_WIDE_LANGUAGES.contains(&language.as_str())
}

impl CharsetPolicy {
    /// Read the environment variables that influence the choice.
    pub(crate) fn from_env(is_tty: bool) -> Self {
        Self {
            windows: cfg!(windows),
            is_tty,
            term: env_text("TERM"),
            lc_all: env_text("LC_ALL"),
            lc_ctype: env_text("LC_CTYPE"),
            lang: env_text("LANG"),
            term_program: env_text("TERM_PROGRAM"),
            windows_terminal: env_text("WT_SESSION").is_some(),
            conemu: env_text("ConEmuPID").is_some(),
            msys: env_text("MSYSTEM").is_some(),
        }
    }

    /// The first locale variable that is set, in POSIX order of precedence.
    fn locale(&self) -> Option<&str> {
        [&self.lc_all, &self.lc_ctype, &self.lang]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .next()
    }

    /// Evidence, apart from the locale, that the terminal draws UTF-8 well.
    fn known_utf8_terminal(&self) -> bool {
        self.windows_terminal
            || self.conemu
            || self
                .term_program
                .as_deref()
                .is_some_and(|program| UTF8_TERMINAL_PROGRAMS.contains(&program))
            || (self.msys
                && self
                    .term
                    .as_deref()
                    .is_some_and(|term| term.contains("xterm")))
    }

    /// The character set the banner may use.
    ///
    /// Unicode needs a real terminal (a pipe may be read by a tool that
    /// decodes it with a legacy code page), no `TERM=dumb` and a locale that
    /// is neither non-UTF-8 nor one whose terminals draw box characters two
    /// columns wide. On top of that: Unix wants a UTF-8 locale (or a terminal
    /// program known to be UTF-8 when no locale is set); Windows has no
    /// locale variable, and telling a Unicode console font from a legacy one
    /// would need an unsafe Win32 call, so it wants positive evidence of a
    /// modern terminal (Windows Terminal, VS Code, `ConEmu`, mintty, ...) and a
    /// plain `cmd.exe` or PowerShell console keeps ASCII.
    pub(crate) fn charset(&self) -> Charset {
        if !self.is_tty || self.term.as_deref() == Some("dumb") {
            return Charset::Ascii;
        }
        let utf8_locale = match self.locale() {
            Some(locale) if !locale_is_utf8(locale) || locale_is_ambiguous_wide(locale) => {
                return Charset::Ascii;
            }
            Some(_) => true,
            None => false,
        };
        let wanted = if self.windows {
            self.known_utf8_terminal()
        } else {
            utf8_locale || self.known_utf8_terminal()
        };
        if wanted {
            Charset::Unicode
        } else {
            Charset::Ascii
        }
    }
}

/// Width assumed when nothing can be measured.
pub(crate) const DEFAULT_WIDTH: usize = 80;

/// Columns of the terminal behind stderr: the console API, then `COLUMNS`,
/// then 80. Read before every redraw so a resize is followed.
pub(crate) fn terminal_width() -> usize {
    let measured = terminal_size::terminal_size_of(std::io::stderr())
        .map(|(width, _)| usize::from(width.0))
        .filter(|width| *width > 0);
    measured
        .or_else(|| {
            std::env::var("COLUMNS")
                .ok()
                .and_then(|value| value.trim().parse::<usize>().ok())
                .filter(|width| *width > 0)
        })
        .unwrap_or(DEFAULT_WIDTH)
}

/// D-655: the invisible characters that change how the text around them
/// is ordered or broken: the bidirectional marks, embeddings, overrides and
/// isolates (U+061C, U+200E, U+200F, U+202A-U+202E, U+2066-U+2069) and the
/// line and paragraph separators (U+2028, U+2029). A name holding U+202E
/// can show `gpj.exe` as `exe.jpg`. The terminal, the log and the HTML page
/// all neutralise them.
pub(crate) fn is_reordering(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Replace control characters (ESC, C1, NUL, ...) so text that came from an
/// image, a file name or an argument can never drive the terminal. A tab
/// becomes one space; every other control character becomes `\xNN`, and a
/// character that reorders text (D-655, [`is_reordering`]) `\u{NNNN}`.
pub(crate) fn sanitize(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| c.is_control() || is_reordering(c)) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '\t' => out.push(' '),
            c if c.is_control() => {
                let _ = write!(out, "\\x{:02x}", u32::from(c));
            }
            c if is_reordering(c) => {
                let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// D-780: [`sanitize`] for a JSON document `serde_json` wrote. Every
/// control or reordering character left in it can only sit inside a string
/// (`serde_json` already escapes C0 controls, and its own layout is ASCII
/// spaces and line breaks), so each becomes the JSON escape `\uNNNN`: the
/// document stays valid JSON, decodes to the same text, and a terminal that
/// shows it is not driven or reordered. Line breaks of the layout are kept.
pub(crate) fn json_safe(json: &str) -> Cow<'_, str> {
    let unsafe_char = |c: char| c != '\n' && (c.is_control() || is_reordering(c));
    if !json.chars().any(unsafe_char) {
        return Cow::Borrowed(json);
    }
    let mut out = String::with_capacity(json.len() + 8);
    for c in json.chars() {
        if unsafe_char(c) {
            // Every such character is in the Basic Multilingual Plane.
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Conservative display width: ASCII is one column, everything else is
/// counted as two so wide (CJK) text can never overflow a truncated line.
pub(crate) fn display_width(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

/// Cut `text` to at most `max` columns, keeping the head and ending with
/// `...`. Text that already fits is returned unchanged.
pub(crate) fn truncate_end(text: &str, max: usize) -> String {
    if display_width(text) <= max {
        return text.to_string();
    }
    if max <= 3 {
        return text.chars().take(max).collect();
    }
    let budget = max - 3;
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = if c.is_ascii() { 1 } else { 2 };
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push_str("...");
    out
}

/// Greedy word wrap to `limit` columns. A word longer than a line is cut with
/// `...`; an empty text gives no lines.
pub(crate) fn wrap_words(text: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(4);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let word = truncate_end(word, limit);
        if !line.is_empty() && line.len() + 1 + word.len() > limit {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Cut `text` to at most `max` columns by replacing the middle with `...`,
/// keeping the start and the end (a path keeps its root and its file name).
pub(crate) fn truncate_middle(text: &str, max: usize) -> String {
    if display_width(text) <= max {
        return text.to_string();
    }
    if max <= 5 {
        return truncate_end(text, max);
    }
    let budget = max - 3;
    let head_budget = budget / 3;
    let tail_budget = budget - head_budget;
    let mut head = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = if c.is_ascii() { 1 } else { 2 };
        if used + w > head_budget {
            break;
        }
        head.push(c);
        used += w;
    }
    let mut tail: Vec<char> = Vec::new();
    let mut used = 0;
    for c in text.chars().rev() {
        let w = if c.is_ascii() { 1 } else { 2 };
        if used + w > tail_budget {
            break;
        }
        tail.push(c);
        used += w;
    }
    tail.reverse();
    let mut out = head;
    out.push_str("...");
    out.extend(tail);
    out
}

/// `HH:MM:SS` of a Unix time (UTC).
pub(crate) fn clock(unix: u64) -> String {
    let secs = unix % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// `YYYY-MM-DD HH:MM:SS UTC` of a Unix time.
pub(crate) fn date_time(unix: u64) -> String {
    let iso = crate::util::iso8601_utc(unix);
    // `2026-12-12T10:15:03Z` -> `2026-12-12 10:15:03 UTC`
    format!("{} UTC", iso.trim_end_matches('Z').replace('T', " "))
}

/// `YYYY-MM-DD` of a Unix time (UTC).
pub(crate) fn date(unix: u64) -> String {
    crate::util::iso8601_utc(unix)
        .split('T')
        .next()
        .unwrap_or_default()
        .to_string()
}

/// `HH:MM:SS` of a duration in seconds (hours may exceed 24).
pub(crate) fn hms(secs: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn policy(mode: ColorMode) -> ColorPolicy {
        ColorPolicy {
            mode,
            no_color_flag: false,
            no_color_env: false,
            clicolor_off: false,
            term_dumb: false,
            is_tty: true,
        }
    }

    #[test]
    fn auto_colours_a_terminal_only() {
        assert!(policy(ColorMode::Auto).enabled());
        let piped = ColorPolicy {
            is_tty: false,
            ..policy(ColorMode::Auto)
        };
        assert!(!piped.enabled(), "a pipe gets no colour");
    }

    #[test]
    fn the_environment_turns_automatic_colour_off() {
        for tweak in [
            |p: &mut ColorPolicy| p.no_color_env = true,
            |p: &mut ColorPolicy| p.clicolor_off = true,
            |p: &mut ColorPolicy| p.term_dumb = true,
        ] {
            let mut p = policy(ColorMode::Auto);
            tweak(&mut p);
            assert!(!p.enabled());
        }
    }

    #[test]
    fn an_explicit_flag_overrides_the_environment_but_no_color_wins() {
        let mut always = policy(ColorMode::Always);
        always.no_color_env = true;
        always.is_tty = false;
        assert!(
            always.enabled(),
            "--color always overrides NO_COLOR and a pipe"
        );

        let mut never = policy(ColorMode::Never);
        never.is_tty = true;
        assert!(!never.enabled());

        let mut flag = policy(ColorMode::Always);
        flag.no_color_flag = true;
        assert!(!flag.enabled(), "--no-color wins over --color always");
    }

    #[test]
    fn sanitize_neutralises_escape_sequences() {
        assert_eq!(sanitize("plain text"), "plain text");
        assert_eq!(sanitize("a\u{1b}[31mred"), "a\\x1b[31mred");
        assert_eq!(sanitize("tab\there"), "tab here");
        assert_eq!(sanitize("c1\u{9b}x"), "c1\\x9bx");
        assert_eq!(sanitize("bell\u{7}"), "bell\\x07");
        assert!(matches!(sanitize("fine"), Cow::Borrowed(_)));
    }

    /// D-655: bidirectional and separator characters cannot reorder a name
    /// on the terminal or in the log; other text is kept.
    #[test]
    fn d655_sanitize_neutralises_reordering_characters() {
        assert_eq!(sanitize("a\u{202E}gpj.exe"), "a\\u{202e}gpj.exe");
        for c in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{2066}', '\u{2069}', '\u{2028}',
        ] {
            let text = format!("x{c}y");
            assert!(!sanitize(&text).contains(c), "{c:?}");
        }
        assert_eq!(sanitize("caf\u{e9} \u{4e2d}"), "caf\u{e9} \u{4e2d}");
    }

    /// D-780: a JSON document keeps its layout and stays valid JSON that
    /// decodes to the same text, while no control or reordering character
    /// reaches the terminal raw.
    #[test]
    fn d780_json_output_is_neutralised_and_stays_valid_json() {
        let hostile = "disk\u{202e}gpj\u{7f}\u{85}\u{9b}[31m\u{2028}\u{1b}x\ty\u{2066}";
        let value = serde_json::json!({ "image": hostile, "n": [1, 2] });
        for text in [
            serde_json::to_string_pretty(&value).unwrap(),
            value.to_string(),
        ] {
            let safe = json_safe(&text);
            assert!(
                !safe
                    .chars()
                    .any(|c| c != '\n' && (c.is_control() || is_reordering(c))),
                "{safe:?}"
            );
            let back: serde_json::Value = serde_json::from_str(&safe).unwrap();
            assert_eq!(back, value);
            assert_eq!(safe.lines().count(), text.lines().count());
        }
        assert!(matches!(
            json_safe("{\"a\": \"caf\u{e9}\"}"),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn truncation_never_exceeds_the_limit() {
        let path = "/very/long/path/to/some/evidence/disk-image-0001.dd";
        for max in [1usize, 3, 5, 8, 20, 30, 51, 80] {
            for cut in [truncate_end(path, max), truncate_middle(path, max)] {
                assert!(display_width(&cut) <= max, "{cut:?} for {max}");
            }
        }
        assert_eq!(truncate_end("short", 10), "short");
        assert_eq!(truncate_middle("short", 10), "short");
        let middle = truncate_middle(path, 24);
        assert!(middle.starts_with("/very"), "{middle}");
        assert!(middle.ends_with("0001.dd"), "{middle}");
        assert!(middle.contains("..."), "{middle}");
    }

    #[test]
    fn wrapping_breaks_at_spaces_and_never_exceeds_the_limit() {
        let lines = wrap_words("structure intact, content not checked", 20);
        assert_eq!(lines, vec!["structure intact,", "content not checked"]);
        for limit in 4..40 {
            for line in wrap_words("one two three four five six seven eight nine ten", limit) {
                assert!(line.len() <= limit, "{limit}: {line:?}");
            }
        }
        assert_eq!(wrap_words("", 10), Vec::<String>::new());
        let long = wrap_words("abcdefghijklmnopqrstuvwxyz", 10);
        assert_eq!(
            long,
            vec!["abcdefg..."],
            "an over-long word is cut, not split"
        );
    }

    #[test]
    fn wide_text_is_counted_conservatively() {
        let wide = "\u{4f60}\u{597d}\u{4e16}\u{754c}\u{4f60}\u{597d}";
        assert_eq!(display_width(wide), 12);
        for max in 4..14 {
            assert!(display_width(&truncate_end(wide, max)) <= max);
            assert!(display_width(&truncate_middle(wide, max)) <= max);
        }
    }

    #[test]
    fn clock_and_date_helpers_format_utc() {
        // 2026-12-12 10:15:03 UTC
        let t = 1_797_070_503;
        assert_eq!(clock(t), "10:15:03");
        assert_eq!(date(t), "2026-12-12");
        assert_eq!(date_time(t), "2026-12-12 10:15:03 UTC");
        assert_eq!(hms(3_725), "01:02:05");
        assert_eq!(hms(100 * 3600), "100:00:00");
    }

    /// A terminal on `windows` or Unix with nothing else set.
    fn charset_policy(windows: bool) -> CharsetPolicy {
        CharsetPolicy {
            windows,
            is_tty: true,
            ..CharsetPolicy::default()
        }
    }

    /// A change to a policy.
    type Tweak = fn(&mut CharsetPolicy);

    fn with(mut base: CharsetPolicy, tweak: impl FnOnce(&mut CharsetPolicy)) -> CharsetPolicy {
        tweak(&mut base);
        base
    }

    fn text(value: &str) -> Option<String> {
        Some(value.to_string())
    }

    #[test]
    fn linux_and_macos_terminals_with_a_utf8_locale_get_the_window_banner() {
        for (name, locale_var) in [
            ("LANG=en_US.UTF-8", (None, None, text("en_US.UTF-8"))),
            ("LANG=C.UTF-8", (None, None, text("C.UTF-8"))),
            ("LANG=C.utf8", (None, None, text("C.utf8"))),
            ("LC_ALL=de_DE.UTF-8", (text("de_DE.UTF-8"), None, None)),
            ("LANG=vi_VN.UTF-8", (None, None, text("vi_VN.UTF-8"))),
            // macOS terminals export a bare `UTF-8` through LC_CTYPE.
            ("LC_CTYPE=UTF-8", (None, text("UTF-8"), None)),
        ] {
            let policy = with(charset_policy(false), |p| {
                (p.lc_all, p.lc_ctype, p.lang) = locale_var;
                p.term = text("xterm-256color");
            });
            assert_eq!(policy.charset(), Charset::Unicode, "{name}");
        }
    }

    #[test]
    fn a_c_or_legacy_locale_gets_ascii() {
        for locale in [
            "C",
            "POSIX",
            "en_US",
            "en_US.ISO-8859-1",
            "de_DE.ISO8859-15",
        ] {
            let policy = with(charset_policy(false), |p| p.lang = text(locale));
            assert_eq!(policy.charset(), Charset::Ascii, "LANG={locale}");
        }
        // ssh into a box with LANG=C from a UTF-8 terminal program.
        let ssh = with(charset_policy(false), |p| {
            p.lang = text("C");
            p.term_program = text("iTerm.app");
        });
        assert_eq!(ssh.charset(), Charset::Ascii, "an explicit C locale wins");
    }

    #[test]
    fn the_first_locale_variable_that_is_set_decides() {
        let c_over_utf8 = with(charset_policy(false), |p| {
            p.lc_all = text("C");
            p.lang = text("en_US.UTF-8");
        });
        assert_eq!(c_over_utf8.charset(), Charset::Ascii, "LC_ALL beats LANG");
        let utf8_over_c = with(charset_policy(false), |p| {
            p.lc_all = text("en_US.UTF-8");
            p.lang = text("C");
        });
        assert_eq!(utf8_over_c.charset(), Charset::Unicode, "LC_ALL beats LANG");
        let ctype_over_lang = with(charset_policy(false), |p| {
            p.lc_ctype = text("en_US.UTF-8");
            p.lang = text("C");
        });
        assert_eq!(
            ctype_over_lang.charset(),
            Charset::Unicode,
            "LC_CTYPE beats LANG"
        );
    }

    #[test]
    fn no_locale_at_all_needs_a_known_utf8_terminal_on_unix() {
        assert_eq!(charset_policy(false).charset(), Charset::Ascii);
        for program in [
            "Apple_Terminal",
            "iTerm.app",
            "vscode",
            "WezTerm",
            "ghostty",
        ] {
            let policy = with(charset_policy(false), |p| p.term_program = text(program));
            assert_eq!(policy.charset(), Charset::Unicode, "TERM_PROGRAM={program}");
        }
        let unknown = with(charset_policy(false), |p| {
            p.term_program = text("xterm-ish")
        });
        assert_eq!(unknown.charset(), Charset::Ascii);
    }

    #[test]
    fn east_asian_locales_get_ascii_because_box_characters_may_be_double_width() {
        for locale in [
            "ja_JP.UTF-8",
            "ko_KR.UTF-8",
            "zh_CN.UTF-8",
            "zh_TW.utf8",
            "ja",
        ] {
            let policy = with(charset_policy(false), |p| p.lang = text(locale));
            assert_eq!(policy.charset(), Charset::Ascii, "LANG={locale}");
        }
        // A locale that merely contains those letters is not one of them.
        let policy = with(charset_policy(false), |p| p.lang = text("jam_JM.UTF-8"));
        assert_eq!(policy.charset(), Charset::Unicode);
    }

    #[test]
    fn a_pipe_and_a_dumb_terminal_never_get_unicode() {
        let utf8 = |p: &mut CharsetPolicy| {
            p.lang = text("en_US.UTF-8");
            p.term_program = text("iTerm.app");
            p.windows_terminal = true;
        };
        for windows in [false, true] {
            let piped = with(charset_policy(windows), |p| {
                utf8(p);
                p.is_tty = false;
            });
            assert_eq!(piped.charset(), Charset::Ascii, "pipe, windows={windows}");
            let dumb = with(charset_policy(windows), |p| {
                utf8(p);
                p.term = text("dumb");
            });
            assert_eq!(dumb.charset(), Charset::Ascii, "dumb, windows={windows}");
        }
    }

    #[test]
    fn a_plain_windows_console_gets_ascii() {
        // cmd.exe and PowerShell outside Windows Terminal set none of these.
        assert_eq!(charset_policy(true).charset(), Charset::Ascii);
        // A leftover UTF-8 LANG alone is not evidence about the console font.
        let lang = with(charset_policy(true), |p| p.lang = text("en_US.UTF-8"));
        assert_eq!(lang.charset(), Charset::Ascii);
    }

    #[test]
    fn modern_windows_terminals_get_the_window_banner() {
        let cases: [(&str, Tweak); 4] = [
            ("Windows Terminal", |p| p.windows_terminal = true),
            ("ConEmu / Cmder", |p| p.conemu = true),
            ("VS Code", |p| p.term_program = Some("vscode".to_string())),
            ("Git Bash (mintty)", |p| {
                p.msys = true;
                p.term = Some("xterm-256color".to_string());
            }),
        ];
        for (name, tweak) in cases {
            let policy = with(charset_policy(true), tweak);
            assert_eq!(policy.charset(), Charset::Unicode, "{name}");
        }
        let msys_without_xterm = with(charset_policy(true), |p| p.msys = true);
        assert_eq!(
            msys_without_xterm.charset(),
            Charset::Ascii,
            "MSYSTEM alone"
        );
    }

    #[test]
    fn windows_with_a_legacy_or_east_asian_locale_stays_ascii() {
        for locale in ["C", "ja_JP.UTF-8", "zh_CN.UTF-8"] {
            let policy = with(charset_policy(true), |p| {
                p.windows_terminal = true;
                p.lang = text(locale);
            });
            assert_eq!(policy.charset(), Charset::Ascii, "LANG={locale}");
        }
    }

    #[test]
    fn empty_variables_count_as_unset() {
        // This is what keeps `LANG=` (empty) from hiding a real LC_CTYPE.
        assert_eq!(clean_env(None), None);
        assert_eq!(clean_env(Some(std::ffi::OsString::new())), None);
        assert_eq!(clean_env(Some("C".into())), text("C"));
    }
}
