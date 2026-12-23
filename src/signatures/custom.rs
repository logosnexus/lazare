//! User-defined signatures read from `--signatures FILE` (D-410, B-10).
//!
//! A definition file is TOML with one `[[signature]]` table per format:
//!
//! ```toml
//! [[signature]]
//! name = "acme-db"            # lower-case letters, digits, '-' and '_'
//! extension = "adb"           # used for the output file name
//! description = "ACME database"
//! header = "41 43 4D 45 ?? 01"  # hex; `??` matches any byte
//! header-offset = 0           # where the header sits inside the file
//! footer = "45 4E 44 21"      # optional; the carve ends after it
//! require-footer = false      # true: drop a header with no footer
//! max-size = "16M"            # required: the most bytes one carve takes
//! ```
//!
//! Every key is checked: an unknown key, a wrong type, a value out of range
//! or a name that collides with a built-in type is an error that names the
//! file, the line and the signature. A definition only describes bytes to
//! look for; nothing in it is run or interpreted as a path.

use serde::Serialize;
use std::fmt::Write as _;
use std::io::Read;
use std::path::Path;
use toml_edit::{Item, Table, Value};

/// Largest definition file read.
pub const MAX_SIGNATURE_FILE_BYTES: u64 = 1 << 20;
/// Most definitions in one file.
pub const MAX_SIGNATURES: usize = 64;
/// Shortest and longest header pattern, in bytes.
pub const HEADER_LEN: std::ops::RangeInclusive<usize> = 2..=64;
/// Shortest and longest footer, in bytes.
pub const FOOTER_LEN: std::ops::RangeInclusive<usize> = 2..=64;
/// Largest `header-offset`.
pub const MAX_HEADER_OFFSET: u64 = 4096;
/// Largest `max-size` accepted in a definition (the scan's `--max-size` and
/// `--max-truncated-size` lower it further).
pub const MAX_SIGNATURE_SIZE: u64 = 1 << 40;
/// Longest `name`.
pub const MAX_NAME_LEN: usize = 32;
/// Longest `extension`.
pub const MAX_EXTENSION_LEN: usize = 16;
/// Longest `description`.
pub const MAX_DESCRIPTION_LEN: usize = 200;

/// Names that `--types` already uses; a custom signature may not take one,
/// so a report's `type` and `signature` fields can never be confused.
const RESERVED_NAMES: [&str; 14] = [
    "jpeg", "jpg", "png", "pdf", "docx", "xlsx", "sqlite", "sqlite3", "pptx", "mp4", "m4v", "zip",
    "rar", "custom",
];

const KEYS: [&str; 8] = [
    "name",
    "extension",
    "description",
    "header",
    "header-offset",
    "footer",
    "require-footer",
    "max-size",
];

/// One user-defined signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomSignature {
    /// Unique name, reported as `files[].signature`.
    pub name: String,
    /// Extension of the output files.
    pub extension: String,
    /// Optional free text shown by `lazare signatures`.
    pub description: Option<String>,
    /// Header pattern; `None` matches any byte.
    pub header: Vec<Option<u8>>,
    /// The fixed bytes the header starts with (at least two), searched for.
    pub anchor: Vec<u8>,
    /// Bytes of the file before the header.
    pub header_offset: u64,
    /// Footer that ends a carve, footer included.
    pub footer: Option<Vec<u8>>,
    /// Drop a header whose footer is not found within `max_size`.
    pub require_footer: bool,
    /// Largest carve, counted from the start of the file.
    pub max_size: u64,
}

impl CustomSignature {
    /// Whether `bytes` starts with the header pattern.
    pub fn header_matches(&self, bytes: &[u8]) -> bool {
        bytes.len() >= self.header.len()
            && self
                .header
                .iter()
                .zip(bytes)
                .all(|(want, got)| want.is_none_or(|b| b == *got))
    }

    /// The header pattern in the file's notation (`41 43 ?? 01`).
    pub fn header_hex(&self) -> String {
        let mut out = String::new();
        for (i, byte) in self.header.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            match byte {
                Some(b) => {
                    let _ = write!(out, "{b:02X}");
                }
                None => out.push_str("??"),
            }
        }
        out
    }

    /// The footer in hex, or `none`.
    pub fn footer_hex(&self) -> String {
        self.footer.as_ref().map_or_else(
            || "none".to_string(),
            |footer| {
                footer
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            },
        )
    }
}

/// The definitions of one file and what identifies the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomSignatures {
    /// The definitions, in file order.
    pub defs: Vec<CustomSignature>,
    /// The file as given on the command line.
    pub path: String,
    /// SHA-256 of the file, recorded in the report.
    pub sha256: String,
}

impl CustomSignatures {
    /// What the scan report records about the file (D-412).
    pub fn report(&self) -> CustomSignaturesReport {
        CustomSignaturesReport {
            file: self.path.clone(),
            sha256: self.sha256.clone(),
            definitions: self
                .defs
                .iter()
                .map(|d| CustomDefinitionReport {
                    name: d.name.clone(),
                    extension: d.extension.clone(),
                    description: d.description.clone(),
                    header: d.header_hex(),
                    header_offset: d.header_offset,
                    footer: d.footer.as_ref().map(|_| d.footer_hex()),
                    require_footer: d.require_footer,
                    max_size: d.max_size,
                })
                .collect(),
        }
    }
}

/// `options.custom_signatures` in the scan report.
#[derive(Debug, Clone, Serialize)]
pub struct CustomSignaturesReport {
    /// The signature file as given on the command line.
    pub file: String,
    /// SHA-256 of the file's bytes, so a report names the exact definitions.
    pub sha256: String,
    /// The definitions, in file order.
    pub definitions: Vec<CustomDefinitionReport>,
}

/// One definition in [`CustomSignaturesReport`].
#[derive(Debug, Clone, Serialize)]
pub struct CustomDefinitionReport {
    /// Definition name.
    pub name: String,
    /// Output file extension.
    pub extension: String,
    /// Free text from the file, when given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Header bytes in hex, `??` for a wildcard byte.
    pub header: String,
    /// Bytes from the file start to the header.
    pub header_offset: u64,
    /// Footer bytes in hex, when defined.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    /// Whether a carve without its footer is dropped.
    pub require_footer: bool,
    /// Largest carve of this signature in bytes.
    pub max_size: u64,
}

/// `lazare signatures --signatures FILE`: the definitions as the scan will
/// use them (D-413).
pub fn print_custom(sigs: &CustomSignatures) {
    crate::ui::out_line(format_args!(
        "\nCustom signatures from {} (sha256 {})\n",
        sigs.path, sigs.sha256
    ));
    crate::ui::out_line(format_args!(
        "{:<16} {:<6} {:<36} {:<24} {:<9} MAX SIZE",
        "NAME", "EXT", "HEADER", "FOOTER", "FOOTER IS"
    ));
    crate::ui::out_line(format_args!(
        "{:-<16} {:-<6} {:-<36} {:-<24} {:-<9} {:-<8}",
        "", "", "", "", "", ""
    ));
    for def in &sigs.defs {
        let mut header = def.header_hex();
        if def.header_offset > 0 {
            header = format!("@{} {header}", def.header_offset);
        }
        let (footer, rule) = match &def.footer {
            Some(_) if def.require_footer => (def.footer_hex(), "required"),
            Some(_) => (def.footer_hex(), "optional"),
            None => ("none".to_string(), "-"),
        };
        crate::ui::out_line(format_args!(
            "{:<16} .{:<5} {:<36} {:<24} {:<9} {}",
            def.name,
            def.extension,
            header,
            footer,
            rule,
            crate::util::human_size(def.max_size)
        ));
        // D-500: the description the file gives is shown under its row.
        if let Some(description) = &def.description {
            crate::ui::out_line(format_args!("{:<16} {description}", ""));
        }
    }
    crate::ui::out_line(format_args!(
        "\nCustom carves are never `verified`: only the header and footer bytes are matched."
    ));
}

/// Read and check a definition file.
pub fn load(path: &Path) -> Result<CustomSignatures, String> {
    let shown = path.display().to_string();
    // D-654: opened first and checked through the handle, like the session,
    // config, verify and resume-state loaders, so a FIFO or another file
    // swapped in between a check and the open is never read (or blocks).
    let file = crate::util::open_regular_file(path, true).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidInput {
            format!("signature file '{shown}' is not a regular file")
        } else {
            format!("cannot read signature file '{shown}': {e}")
        }
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_SIGNATURE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read signature file '{shown}': {e}"))?;
    if bytes.len() as u64 > MAX_SIGNATURE_FILE_BYTES {
        return Err(format!(
            "signature file '{shown}' is larger than {MAX_SIGNATURE_FILE_BYTES} bytes"
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("signature file '{shown}' is not valid UTF-8"))?;
    let defs = parse(&text, &shown)?;
    Ok(CustomSignatures {
        defs,
        path: shown,
        sha256: crate::util::sha256_hex(text.as_bytes()),
    })
}

/// Check the text of a definition file; `shown` names it in messages.
pub fn parse(text: &str, shown: &str) -> Result<Vec<CustomSignature>, String> {
    let document = toml_edit::Document::parse(text).map_err(|err| {
        let detail = err.to_string();
        let detail = detail.trim().replace('\n', " ");
        format!("signature file '{shown}' is not valid TOML: {detail}")
    })?;
    let root = document.as_table();
    let ctx = Ctx { text, shown };
    for (key, item) in root.iter() {
        if key != "signature" {
            return Err(ctx.at(
                root.key(key).and_then(toml_edit::Key::span),
                format!("unknown top-level key `{key}`; definitions go in [[signature]] tables"),
            ));
        }
        if !item.is_array_of_tables() {
            return Err(ctx.at(
                root.key(key).and_then(toml_edit::Key::span),
                "`signature` must be written as [[signature]] tables".to_string(),
            ));
        }
    }
    let Some(tables) = root.get("signature").and_then(Item::as_array_of_tables) else {
        return Err(format!(
            "signature file '{shown}' defines no signature; add a [[signature]] table"
        ));
    };
    if tables.len() > MAX_SIGNATURES {
        return Err(format!(
            "signature file '{shown}' defines {} signatures; at most {MAX_SIGNATURES} are allowed",
            tables.len()
        ));
    }
    let mut defs: Vec<CustomSignature> = Vec::with_capacity(tables.len());
    for (index, table) in tables.iter().enumerate() {
        let def = ctx.definition(index + 1, table)?;
        if defs.iter().any(|other| other.name == def.name) {
            return Err(ctx.at(
                table.span(),
                format!(
                    "signature {}: the name `{}` is used twice",
                    index + 1,
                    def.name
                ),
            ));
        }
        defs.push(def);
    }
    if defs.is_empty() {
        return Err(format!(
            "signature file '{shown}' defines no signature; add a [[signature]] table"
        ));
    }
    Ok(defs)
}

struct Ctx<'a> {
    text: &'a str,
    shown: &'a str,
}

impl Ctx<'_> {
    fn at(&self, span: Option<std::ops::Range<usize>>, message: String) -> String {
        let line = span
            .and_then(|span| self.text.get(..span.start))
            .map(|before| before.bytes().filter(|b| *b == b'\n').count() + 1);
        match line {
            Some(line) => format!("signature file '{}', line {line}: {message}", self.shown),
            None => format!("signature file '{}': {message}", self.shown),
        }
    }

    fn definition(&self, index: usize, table: &Table) -> Result<CustomSignature, String> {
        let def = Def {
            ctx: self,
            table,
            who: format!("signature {index}"),
        };
        def.check_keys()?;
        let (name, name_span) = def.required_text("name")?;
        check_name(&name).map_err(|why| self.at(name_span, format!("{}: {why}", def.who)))?;
        let def = Def {
            who: format!("signature {index} (`{name}`)"),
            ..def
        };
        let who = &def.who;
        let (extension, ext_span) = def.required_text("extension")?;
        check_extension(&extension).map_err(|why| self.at(ext_span, format!("{who}: {why}")))?;
        let description = match def.text("description")? {
            None => None,
            Some((text, span)) => {
                check_description(&text).map_err(|why| self.at(span, format!("{who}: {why}")))?;
                Some(text)
            }
        };
        let (header, anchor) = def.header()?;
        let footer = def.footer()?;
        let require_footer = match def.field("require-footer") {
            None => false,
            Some((value, span)) => value.as_bool().ok_or_else(|| {
                self.at(
                    span,
                    format!("{who}: `require-footer` must be true or false"),
                )
            })?,
        };
        if require_footer && footer.is_none() {
            return Err(self.at(
                table.span(),
                format!("{who}: `require-footer = true` needs a `footer`"),
            ));
        }
        let header_offset = def.header_offset()?;
        // D-498: a definition that requires its footer must leave room for
        // it after the header, or every one of its carves would be dropped.
        let footer_room = if require_footer {
            footer.as_ref().map_or(0, |footer| footer.len() as u64)
        } else {
            0
        };
        let max_size = def.max_size(header_offset + header.len() as u64, footer_room)?;
        Ok(CustomSignature {
            name,
            extension,
            description,
            header,
            anchor,
            header_offset,
            footer,
            require_footer,
            max_size,
        })
    }
}

type Span = Option<std::ops::Range<usize>>;

/// One `[[signature]]` table being read, with the label its errors start with.
struct Def<'a> {
    ctx: &'a Ctx<'a>,
    table: &'a Table,
    who: String,
}

impl Def<'_> {
    fn error(&self, span: Span, message: &str) -> String {
        self.ctx.at(span, format!("{}: {message}", self.who))
    }

    fn check_keys(&self) -> Result<(), String> {
        for (key, item) in self.table.iter() {
            let span = self.table.key(key).and_then(toml_edit::Key::span);
            if !KEYS.contains(&key) {
                let known = KEYS.join(", ");
                return Err(self.error(span, &format!("unknown key `{key}` (known keys: {known})")));
            }
            if item.as_value().is_none() {
                return Err(
                    self.error(span, &format!("`{key}` must be a plain value, not a table"))
                );
            }
        }
        Ok(())
    }

    fn field(&self, key: &str) -> Option<(&Value, Span)> {
        let value = self.table.get(key)?.as_value()?;
        let span = self
            .table
            .key(key)
            .and_then(toml_edit::Key::span)
            .or_else(|| value.span());
        Some((value, span))
    }

    fn text(&self, key: &str) -> Result<Option<(String, Span)>, String> {
        match self.field(key) {
            None => Ok(None),
            Some((value, span)) => match value.as_str() {
                Some(text) => Ok(Some((text.to_string(), span))),
                None => Err(self.error(span, &format!("`{key}` must be a string"))),
            },
        }
    }

    fn required_text(&self, key: &str) -> Result<(String, Span), String> {
        self.text(key)?
            .ok_or_else(|| self.error(self.table.span(), &format!("`{key}` is required")))
    }

    /// The header pattern and the fixed bytes it starts with.
    fn header(&self) -> Result<(Vec<Option<u8>>, Vec<u8>), String> {
        let (text, span) = self.required_text("header")?;
        let header = parse_pattern(&text, true)
            .map_err(|why| self.error(span.clone(), &format!("`header` {why}")))?;
        if !HEADER_LEN.contains(&header.len()) {
            let message = format!(
                "`header` has {} bytes; it must have {} to {}",
                header.len(),
                HEADER_LEN.start(),
                HEADER_LEN.end()
            );
            return Err(self.error(span, &message));
        }
        let anchor: Vec<u8> = header.iter().map_while(|b| *b).collect();
        if anchor.len() < 2 {
            let message = "`header` must start with at least two fixed bytes (not `??`)";
            return Err(self.error(span, message));
        }
        Ok((header, anchor))
    }

    fn footer(&self) -> Result<Option<Vec<u8>>, String> {
        let Some((text, span)) = self.text("footer")? else {
            return Ok(None);
        };
        let pattern = parse_pattern(&text, false)
            .map_err(|why| self.error(span.clone(), &format!("`footer` {why}")))?;
        if !FOOTER_LEN.contains(&pattern.len()) {
            let message = format!(
                "`footer` has {} bytes; it must have {} to {}",
                pattern.len(),
                FOOTER_LEN.start(),
                FOOTER_LEN.end()
            );
            return Err(self.error(span, &message));
        }
        Ok(Some(pattern.into_iter().flatten().collect()))
    }

    fn header_offset(&self) -> Result<u64, String> {
        let Some((value, span)) = self.field("header-offset") else {
            return Ok(0);
        };
        value
            .as_integer()
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v <= MAX_HEADER_OFFSET)
            .ok_or_else(|| {
                let message =
                    format!("`header-offset` must be an integer from 0 to {MAX_HEADER_OFFSET}");
                self.error(span, &message)
            })
    }

    /// `max-size`, which must hold at least `smallest` bytes, plus
    /// `footer` more when a required footer has to fit after the header.
    fn max_size(&self, smallest: u64, footer: u64) -> Result<u64, String> {
        let (value, span) = self
            .field("max-size")
            .ok_or_else(|| self.error(self.table.span(), "`max-size` is required"))?;
        let max_size =
            size_of(value).map_err(|why| self.error(span.clone(), &format!("`max-size` {why}")))?;
        let smallest_with_footer = smallest.saturating_add(footer);
        if max_size < smallest_with_footer || max_size > MAX_SIGNATURE_SIZE {
            let what = if footer > 0 {
                "header offset, header and the required footer"
            } else {
                "header offset plus header"
            };
            let message = format!(
                "`max-size` must be from {smallest_with_footer} ({what}) to \
                 {MAX_SIGNATURE_SIZE} bytes"
            );
            return Err(self.error(span, &message));
        }
        Ok(max_size)
    }
}

fn size_of(value: &Value) -> Result<u64, String> {
    if let Some(number) = value.as_integer() {
        return u64::try_from(number).map_err(|_| "must not be negative".to_string());
    }
    match value.as_str() {
        Some(text) => crate::util::parse_size(text),
        None => Err("must be a size such as \"16M\" or a number of bytes".to_string()),
    }
}

fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if name.is_empty() || name.len() > MAX_NAME_LEN || !first_ok || !rest_ok {
        return Err(format!(
            "`name` must be 1 to {MAX_NAME_LEN} lower-case letters, digits, '-' or '_', \
             starting with a letter or digit"
        ));
    }
    if RESERVED_NAMES.contains(&name) {
        return Err(format!(
            "`name` `{name}` is a built-in type name; choose another"
        ));
    }
    Ok(())
}

fn check_extension(extension: &str) -> Result<(), String> {
    if extension.is_empty()
        || extension.len() > MAX_EXTENSION_LEN
        || !extension.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Err(format!(
            "`extension` must be 1 to {MAX_EXTENSION_LEN} ASCII letters or digits, without a dot"
        ));
    }
    Ok(())
}

fn check_description(text: &str) -> Result<(), String> {
    if text.chars().count() > MAX_DESCRIPTION_LEN || text.chars().any(char::is_control) {
        return Err(format!(
            "`description` must be at most {MAX_DESCRIPTION_LEN} characters on one line"
        ));
    }
    Ok(())
}

/// Parse `41 43 ?? 01` or `4143??01`. `wildcards` allows `??`. D-498:
/// whitespace separates groups of whole pairs, so `4 1` (a pair split by a
/// space) is an error rather than the byte 0x41.
fn parse_pattern(text: &str, wildcards: bool) -> Result<Vec<Option<u8>>, String> {
    let groups: Vec<&[u8]> = text.split_ascii_whitespace().map(str::as_bytes).collect();
    if groups.is_empty() {
        return Err("is empty".to_string());
    }
    if let Some(group) = groups.iter().find(|g| !g.len().is_multiple_of(2)) {
        return Err(format!(
            "must be pairs of hex digits (`{}` has an odd number of digits; a space may not \
             split a pair)",
            String::from_utf8_lossy(group)
        ));
    }
    let digits: Vec<u8> = groups.concat();
    let mut out = Vec::with_capacity(digits.len() / 2);
    for [high, low] in digits.as_chunks::<2>().0 {
        if *high == b'?' && *low == b'?' {
            if !wildcards {
                return Err("cannot contain `??`".to_string());
            }
            out.push(None);
            continue;
        }
        let value = |c: u8| (c as char).to_digit(16);
        match (value(*high), value(*low)) {
            (Some(h), Some(l)) => out.push(u8::try_from(h * 16 + l).ok()),
            _ => {
                return Err(format!(
                    "contains `{}{}`, which is not a hex byte{}",
                    *high as char,
                    *low as char,
                    if wildcards { " or `??`" } else { "" }
                ))
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// D-654: the loader opens first and checks the handle: a directory or a
    /// FIFO is refused as not a regular file (a FIFO without blocking), and
    /// a missing file says it cannot be read. The race the change closes (a
    /// swap between a check and the open) cannot be staged deterministically.
    #[test]
    fn d654_the_signature_loader_checks_the_opened_handle() {
        let dir = tempfile::tempdir().unwrap();
        let error = load(dir.path()).err().unwrap();
        assert!(error.contains("not a regular file"), "{error}");
        let error = load(&dir.path().join("missing.toml")).err().unwrap();
        assert!(error.contains("cannot read signature file"), "{error}");
        #[cfg(unix)]
        {
            let fifo = dir.path().join("sigs.fifo");
            assert!(std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success());
            let error = load(&fifo).err().unwrap();
            assert!(error.contains("not a regular file"), "{error}");
        }
    }

    const GOOD: &str = r#"
[[signature]]
name = "acme-db"
extension = "adb"
header = "41 43 4D 45 ?? 01"
footer = "45 4E 44 21"
max-size = "16M"

[[signature]]
name = "blob2"
extension = "b2"
header = "B2B2"
header-offset = 4
max-size = 4096
"#;

    #[test]
    fn d410_parses_definitions() {
        let defs = parse(GOOD, "t.toml").unwrap();
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[0].anchor, b"ACME");
        assert_eq!(defs[0].header.len(), 6);
        assert_eq!(defs[0].footer.as_deref(), Some(&b"END!"[..]));
        assert_eq!(defs[0].max_size, 16 << 20);
        assert_eq!(defs[0].header_hex(), "41 43 4D 45 ?? 01");
        assert!(defs[0].header_matches(b"ACME\x07\x01rest"));
        assert!(!defs[0].header_matches(b"ACME\x07\x02rest"));
        assert!(!defs[0].header_matches(b"ACME"));
        assert_eq!(defs[1].header_offset, 4);
        assert_eq!(defs[1].footer, None);
    }

    fn err(text: &str) -> String {
        parse(text, "t.toml").unwrap_err()
    }

    fn one(body: &str) -> String {
        format!("[[signature]]\n{body}\n")
    }

    #[test]
    fn d410_rejects_bad_definitions_with_line_numbers() {
        let base = "name = \"x1\"\nextension = \"x\"\nheader = \"AABB\"\nmax-size = 100";
        assert!(parse(&one(base), "t.toml").is_ok());
        let unknown = err(&one(&format!("{base}\ncolour = 1")));
        assert!(
            unknown.contains("line 6") && unknown.contains("unknown key `colour`"),
            "{unknown}"
        );
        assert!(err(&one(
            "name = \"jpeg\"\nextension = \"x\"\nheader = \"AABB\"\nmax-size = 9"
        ))
        .contains("built-in type name"));
        assert!(err(&one(
            "name = \"Bad\"\nextension = \"x\"\nheader = \"AABB\"\nmax-size = 9"
        ))
        .contains("lower-case"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x.y\"\nheader = \"AABB\"\nmax-size = 9"
        ))
        .contains("without a dot"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"??BB\"\nmax-size = 9"
        ))
        .contains("two fixed bytes"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"AAB\"\nmax-size = 9"
        ))
        .contains("pairs of hex"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"AAZZ\"\nmax-size = 9"
        ))
        .contains("not a hex byte"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"AA\"\nmax-size = 9"
        ))
        .contains("2 to 64"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"AABB\"\nfooter = \"??00\"\nmax-size = 9"
        ))
        .contains("cannot contain"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"AABB\"\nmax-size = 1"
        ))
        .contains("`max-size` must be from 2"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"AABB\"\nmax-size = -1"
        ))
        .contains("negative"));
        assert!(
            err(&one("name = \"a\"\nextension = \"x\"\nheader = \"AABB\""))
                .contains("`max-size` is required")
        );
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"AABB\"\nmax-size = 9\nrequire-footer = true"
        ))
        .contains("needs a `footer`"));
        assert!(err(&one(
            "name = \"a\"\nextension = \"x\"\nheader = \"AABB\"\nmax-size = 9\nheader-offset = 5000"
        ))
        .contains("header-offset"));
        let twice = format!("{}{}", one(base), one(base));
        assert!(err(&twice).contains("used twice"));
        assert!(err("name = 1").contains("unknown top-level key"));
        assert!(err("").contains("defines no signature"));
        assert!(err("[signature]\nname = \"a\"").contains("[[signature]] tables"));
        assert!(err("[[signature\n").contains("not valid TOML"));
    }

    #[test]
    fn d410_limits_the_number_of_definitions() {
        let mut text = String::new();
        for i in 0..=MAX_SIGNATURES {
            text.push_str(&one(&format!(
                "name = \"s{i}\"\nextension = \"x\"\nheader = \"AABB\"\nmax-size = 9"
            )));
        }
        assert!(err(&text).contains("at most 64"));
    }
}
