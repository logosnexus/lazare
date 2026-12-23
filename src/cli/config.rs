#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! `--config FILE`: options read from a TOML file (D-158).
//!
//! The file holds the same options as the command line, under the same
//! names, so `lazare scan --help` documents both:
//!
//! ```toml
//! color = "never"            # global options come first
//!
//! [scan]                     # one table per command
//! mode = "unallocated"
//! recover = ["metadata", "fragments"]
//!
//! [scan.limits]              # optional: a table per help section
//! time-budget = "30m"
//! ```
//!
//! Each entry becomes the option it names and is inserted after the command
//! word, so clap parses and checks it exactly as if it had been typed. An
//! option typed on the command line replaces the file's value (a list too,
//! as a whole). Every table, the ones of other commands included, is checked
//! for unknown names and wrong shapes before anything runs; values are
//! checked by clap for the command that runs.

use clap::error::ErrorKind;
use clap::{Arg, ArgAction, Command};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use toml_edit::{Item, TableLike, Value};

/// Largest config file read; a real one is a few hundred bytes.
pub(super) const MAX_CONFIG_BYTES: u64 = 1 << 20;

/// A config problem, reported like clap's own usage errors (exit 2).
#[derive(Debug)]
pub(super) struct ConfigError(pub(super) ErrorKind, pub(super) String);

/// What one walk over the typed command line found.
#[derive(Debug, Default)]
pub(super) struct Typed {
    /// Ids of the options given on the command line, globals included.
    pub(super) given: BTreeSet<String>,
    /// Index of the command word (`scan`, `info`, ...) in the arguments.
    pub(super) command_at: Option<usize>,
    /// Value of `--config`, if given.
    pub(super) config: Option<OsString>,
}

/// Where an option read from the file came from, for messages.
#[derive(Debug, Clone)]
pub(super) struct Origin {
    /// The key as written, with its table (`scan.limits.time-budget`).
    pub(super) key: String,
    /// One-based line of the key, when the parser kept it.
    pub(super) line: Option<usize>,
}

/// The options of a config file that apply to this run.
#[derive(Debug, Default)]
pub(super) struct Loaded {
    /// The options to insert after the command word.
    pub(super) args: Vec<OsString>,
    /// Arg id of each inserted option, and where it came from.
    pub(super) origins: BTreeMap<String, Origin>,
}

/// Find the options typed on the command line, the command word and
/// `--config`. `root` must be built (globals propagated).
pub(super) fn walk(args: &[OsString], root: &Command) -> Typed {
    let mut typed = Typed::default();
    let mut sub: Option<&Command> = None;
    let mut i = 1;
    while let Some(arg) = args.get(i) {
        let text = arg.to_string_lossy();
        i += 1;
        if text == "--" {
            break;
        }
        let lookup = |pick: &dyn Fn(&Arg) -> bool| {
            sub.and_then(|s| s.get_arguments().find(|a| pick(a)))
                .or_else(|| root.get_arguments().find(|a| pick(a)))
                .cloned()
        };
        if let Some(rest) = text.strip_prefix("--") {
            let (name, inline) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(OsString::from(value))),
                None => (rest, None),
            };
            let Some(found) = lookup(&|a: &Arg| matches_long(a, name)) else {
                continue;
            };
            let mut value = inline;
            if value.is_none() && found.get_action().takes_values() {
                value = args.get(i).cloned();
                i += 1;
            }
            if found.get_id() == "config" {
                typed.config = value;
            }
            typed.given.insert(found.get_id().to_string());
        } else if text.len() > 1 && text.starts_with('-') {
            let chars: Vec<char> = text.chars().skip(1).collect();
            for (at, c) in chars.iter().enumerate() {
                let Some(found) = lookup(&|a: &Arg| {
                    a.get_short() == Some(*c)
                        || a.get_all_short_aliases().is_some_and(|s| s.contains(c))
                }) else {
                    continue;
                };
                typed.given.insert(found.get_id().to_string());
                if found.get_action().takes_values() {
                    if at + 1 == chars.len() {
                        i += 1;
                    }
                    break;
                }
            }
        } else if sub.is_none() {
            if let Some(found) = root.find_subcommand(text.as_ref()) {
                sub = Some(found);
                typed.command_at = Some(i - 1);
            }
        }
    }
    typed
}

fn matches_long(arg: &Arg, name: &str) -> bool {
    arg.get_long() == Some(name) || arg.get_all_aliases().is_some_and(|a| a.contains(&name))
}

/// Read and check `path`, and turn the entries for `command` (the command
/// that runs) into options. Entries for an option in `given` are left out:
/// the command line wins.
pub(super) fn load(
    path: &OsString,
    root: &Command,
    command: &str,
    given: &BTreeSet<String>,
) -> Result<Loaded, ConfigError> {
    let shown = path.to_string_lossy().into_owned();
    let text = read(path, &shown)?;
    load_text(&text, &shown, root, command, given)
}

/// [`load`] for config text already read; `shown` names the file in
/// messages. The `config_file` fuzz target enters here.
pub(super) fn load_text(
    text: &str,
    shown: &str,
    root: &Command,
    command: &str,
    given: &BTreeSet<String>,
) -> Result<Loaded, ConfigError> {
    let shown = shown.to_string();
    let text = text.to_string();
    let document = toml_edit::Document::parse(text.as_str()).map_err(|err| {
        let detail = err.to_string();
        ConfigError(
            ErrorKind::InvalidValue,
            format!(
                "config file '{shown}' is not valid TOML: {}",
                detail.trim_end()
            ),
        )
    })?;
    let file = File {
        shown: &shown,
        text: &text,
    };
    let mut loaded = Loaded::default();
    let mut global = Collector::default();
    for (key, item) in document.as_table().iter() {
        if let Some(table) = item.as_table_like() {
            let Some(sub) = root.find_subcommand(key) else {
                return Err(file.error(
                    document.as_table().key(key),
                    format!(
                        "[{key}] is not a command; tables are {}",
                        list(root.get_subcommands().map(Command::get_name))
                    ),
                ));
            };
            let mut entries = Collector::default();
            file.table(sub, key, table, None, &mut entries)?;
            if key == command {
                entries.keep(given, &mut loaded);
            }
        } else {
            let found = root
                .get_arguments()
                .find(|a| a.is_global_set() && a.get_long() == Some(key));
            let Some(arg) = found.filter(|a| usable(a)) else {
                let detail = if root
                    .get_subcommands()
                    .any(|s| s.get_arguments().any(|a| a.get_long() == Some(key)))
                {
                    "it belongs in a command's table, for example [scan]".to_string()
                } else {
                    format!(
                        "global options are {}",
                        list(
                            root.get_arguments()
                                .filter(|a| a.is_global_set() && usable(a))
                                .filter_map(Arg::get_long)
                        )
                    )
                };
                return Err(file.error(
                    document.as_table().key(key),
                    format!("unknown global option `{key}`; {detail}"),
                ));
            };
            let origin = file.origin(key, document.as_table().key(key));
            let tokens = file.tokens(arg, &origin, item)?;
            global.add(&shown, arg, origin, tokens)?;
        }
    }
    global.keep(given, &mut loaded);
    Ok(loaded)
}

/// Options that switch a safety check off (D-199, S5).
const SAFETY_SWITCHES: [&str; 3] = ["force", "allow_same_device", "allow_external_extents"];

/// D-199 (S5): a config file may turn on an option that switches a safety
/// check off, but not silently: each one it set is named with its key and
/// line, so a file from someone else cannot quietly let a run write onto the
/// source disk, into a non-empty directory or outside the VMDK's folder.
/// D-233: only a switch that ends up on is named; `force = false` keeps the
/// check and needs no warning. `enabled` tells whether a switch is on.
pub(super) fn safety_overrides(
    origins: &BTreeMap<String, Origin>,
    path: &OsString,
    enabled: impl Fn(&str) -> bool,
) -> Vec<String> {
    let path = std::path::Path::new(path);
    SAFETY_SWITCHES
        .iter()
        .filter(|id| enabled(id))
        .filter_map(|id| origins.get(*id).map(|origin| (id, origin)))
        .map(|(id, origin)| {
            let at = origin
                .line
                .map_or_else(String::new, |line| format!(", line {line}"));
            format!(
                "--{} is set by the config file '{}' (key `{}`{at}); it turns off a safety check",
                id.replace('_', "-"),
                path.display(),
                origin.key
            )
        })
        .collect()
}

/// An option the file may set: not `--help`, `--version` or `--config`.
fn usable(arg: &Arg) -> bool {
    !arg.is_positional()
        && arg.get_long().is_some()
        && arg.get_id() != "config"
        && !matches!(arg.get_action(), ArgAction::Help | ArgAction::Version)
}

fn list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<String> = names.map(|n| format!("`{n}`")).collect();
    names.join(", ")
}

fn read(path: &OsString, shown: &str) -> Result<String, ConfigError> {
    // D-525: only a regular file (a FIFO would block the open forever).
    let file = crate::util::open_regular_file(Path::new(path), true).map_err(|err| {
        ConfigError(
            ErrorKind::Io,
            format!("cannot read config file '{shown}': {err}"),
        )
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            ConfigError(
                ErrorKind::Io,
                format!("cannot read config file '{shown}': {err}"),
            )
        })?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError(
            ErrorKind::InvalidValue,
            format!(
                "config file '{shown}' is larger than {} KiB",
                MAX_CONFIG_BYTES / 1024
            ),
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        ConfigError(
            ErrorKind::InvalidUtf8,
            format!("config file '{shown}' is not UTF-8"),
        )
    })
}

/// The entries of one table, by arg id.
#[derive(Default)]
struct Collector {
    entries: Vec<(String, Origin, Vec<OsString>)>,
}

impl Collector {
    fn add(
        &mut self,
        shown: &str,
        arg: &Arg,
        origin: Origin,
        tokens: Vec<OsString>,
    ) -> Result<(), ConfigError> {
        let id = arg.get_id().to_string();
        if let Some((_, first, _)) = self.entries.iter().find(|(seen, _, _)| *seen == id) {
            return Err(ConfigError(
                ErrorKind::ArgumentConflict,
                format!(
                    "config file '{shown}': `{}`{} and `{}`{} set the same option --{}",
                    first.key,
                    at_line(first.line),
                    origin.key,
                    at_line(origin.line),
                    arg.get_long().unwrap_or_default()
                ),
            ));
        }
        self.entries.push((id, origin, tokens));
        Ok(())
    }

    fn keep(self, given: &BTreeSet<String>, loaded: &mut Loaded) {
        for (id, origin, tokens) in self.entries {
            if given.contains(&id) {
                continue;
            }
            loaded.args.extend(tokens);
            loaded.origins.insert(id, origin);
        }
    }
}

fn at_line(line: Option<usize>) -> String {
    line.map_or_else(String::new, |n| format!(" (line {n})"))
}

/// The file, for messages.
struct File<'a> {
    shown: &'a str,
    text: &'a str,
}

impl File<'_> {
    fn line(&self, key: Option<&toml_edit::Key>) -> Option<usize> {
        let start = key?.span()?.start;
        let before = self.text.get(..start)?;
        Some(before.bytes().filter(|b| *b == b'\n').count() + 1)
    }

    fn origin(&self, key: &str, at: Option<&toml_edit::Key>) -> Origin {
        Origin {
            key: key.to_string(),
            line: self.line(at),
        }
    }

    fn error(&self, at: Option<&toml_edit::Key>, message: String) -> ConfigError {
        let line = self
            .line(at)
            .map_or_else(String::new, |n| format!(", line {n}"));
        ConfigError(
            ErrorKind::UnknownArgument,
            format!("config file '{}'{line}: {message}", self.shown),
        )
    }

    fn value_error(&self, origin: &Origin, message: String) -> ConfigError {
        let line = origin
            .line
            .map_or_else(String::new, |n| format!(", line {n}"));
        ConfigError(
            ErrorKind::InvalidValue,
            format!(
                "config file '{}'{line}: `{}` {message}",
                self.shown, origin.key
            ),
        )
    }

    /// Check one command table (or one of its section tables).
    fn table(
        &self,
        command: &Command,
        path: &str,
        table: &dyn TableLike,
        section: Option<&str>,
        out: &mut Collector,
    ) -> Result<(), ConfigError> {
        let headings: Vec<String> = sections(command);
        for (key, item) in table.iter() {
            let at = table.key(key);
            let full = format!("{path}.{key}");
            if let Some(inner) = item.as_table_like() {
                if section.is_none() && headings.iter().any(|h| h == key) {
                    self.table(command, &full, inner, Some(key), out)?;
                    continue;
                }
                return Err(self.error(
                    at,
                    format!(
                        "[{full}] is not a section of `lazare {}`; sections are {}",
                        command.get_name(),
                        list(headings.iter().map(String::as_str))
                    ),
                ));
            }
            let found = command
                .get_arguments()
                .find(|a| usable(a) && matches_long(a, key));
            let Some(arg) = found else {
                return Err(self.error(at, self.unknown(command, path, key)));
            };
            if arg.is_global_set() {
                return Err(self.error(
                    at,
                    format!("`{key}` is a global option; put it before the first table"),
                ));
            }
            let heading = arg.get_help_heading().map(str::to_lowercase);
            if let (Some(section), Some(heading)) = (section, heading.as_deref()) {
                if section != heading {
                    return Err(self.error(
                        at,
                        format!(
                            "`{key}` is in the [{}.{heading}] section, not [{path}]",
                            command.get_name()
                        ),
                    ));
                }
            }
            let origin = self.origin(&full, at);
            let tokens = self.tokens(arg, &origin, item)?;
            out.add(self.shown, arg, origin, tokens)?;
        }
        Ok(())
    }

    fn unknown(&self, command: &Command, path: &str, key: &str) -> String {
        let mut message = format!("unknown option `{key}` in [{path}]");
        if let Some(notice) = super::legacy::notice_for(command.get_name(), key) {
            message.push_str("; ");
            message.push_str(&notice);
        } else if command.get_arguments().any(|a| a.get_long() == Some(key)) {
            message.push_str("; it cannot be set from a config file");
        } else {
            message.push_str(&format!(
                "; `lazare {} --help` lists the options",
                command.get_name()
            ));
        }
        message
    }

    /// The command-line words for `key = value`.
    fn tokens(
        &self,
        arg: &Arg,
        origin: &Origin,
        item: &Item,
    ) -> Result<Vec<OsString>, ConfigError> {
        let long = arg.get_long().unwrap_or_default();
        let flag = || OsString::from(format!("--{long}"));
        let Some(value) = item.as_value() else {
            return Err(self.value_error(origin, "must be a value, not a table".to_string()));
        };
        match arg.get_action() {
            ArgAction::SetTrue => match value.as_bool() {
                Some(true) => Ok(vec![flag()]),
                Some(false) => Ok(Vec::new()),
                None => {
                    Err(self.value_error(origin, "is a switch: write true or false".to_string()))
                }
            },
            ArgAction::Count => {
                let times = match value {
                    Value::Boolean(b) => u8::from(*b.value()),
                    Value::Integer(n) => u8::try_from(*n.value()).map_err(|_| {
                        self.value_error(origin, "must be a small count (0 to 255)".to_string())
                    })?,
                    _ => {
                        return Err(self
                            .value_error(origin, "is a count: write a number or true".to_string()))
                    }
                };
                Ok((0..times).map(|_| flag()).collect())
            }
            _ => {
                let one = |v: &Value| -> Result<OsString, ConfigError> {
                    let text = match v {
                        Value::String(s) => s.value().clone(),
                        Value::Integer(n) => n.value().to_string(),
                        Value::Float(f) => f.value().to_string(),
                        Value::Boolean(_) => {
                            return Err(self.value_error(
                                origin,
                                format!("takes a value, as --{long} does, not true or false"),
                            ))
                        }
                        _ => {
                            return Err(self.value_error(
                                origin,
                                "must be a string, a number or a list of them".to_string(),
                            ))
                        }
                    };
                    Ok(OsString::from(format!("--{long}={text}")))
                };
                if let Some(array) = value.as_array() {
                    if !multiple(arg) {
                        return Err(self.value_error(
                            origin,
                            format!("takes one value; --{long} cannot be repeated"),
                        ));
                    }
                    array.iter().map(one).collect()
                } else {
                    Ok(vec![one(value)?])
                }
            }
        }
    }
}

/// The help sections of `command`, lower-cased, as table names.
fn sections(command: &Command) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for arg in command.get_arguments() {
        if !usable(arg) || arg.is_global_set() {
            continue;
        }
        if let Some(heading) = arg.get_help_heading() {
            let name = heading.to_lowercase();
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// Whether the option takes a list (repeated or comma-separated).
fn multiple(arg: &Arg) -> bool {
    matches!(arg.get_action(), ArgAction::Append)
        || arg.get_value_delimiter().is_some()
        || arg.get_num_args().is_some_and(|n| n.max_values() > 1)
}

/// The id of the option a clap error is about (`--mode <SPACE>` → `mode`).
pub(super) fn error_arg(err: &clap::Error, command: &Command) -> Option<String> {
    use clap::error::{ContextKind, ContextValue};
    let ContextValue::String(text) = err.get(ContextKind::InvalidArg)? else {
        return None;
    };
    let name = text.strip_prefix("--")?;
    let name = name.split([' ', '=']).next()?;
    command
        .get_arguments()
        .find(|a| matches_long(a, name))
        .map(|a| a.get_id().to_string())
}

/// Where the options named in a check's message came from, when the file
/// set them: `` (`scan.fragment-max-gap` in config file 'case.toml', line 4)``.
pub(super) fn note_for(
    message: &str,
    command: &Command,
    path: &OsString,
    origins: &BTreeMap<String, Origin>,
) -> Option<String> {
    let named: Vec<String> = origins
        .iter()
        .filter_map(|(id, origin)| {
            let long = command
                .get_arguments()
                .find(|a| a.get_id() == id.as_str())?
                .get_long()?;
            let mentioned = message.match_indices(&format!("--{long}")).any(|(at, m)| {
                !message
                    .get(at + m.len()..)
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-')
            });
            mentioned.then(|| format!("`{}`{}", origin.key, at_line(origin.line)))
        })
        .collect();
    (!named.is_empty()).then(|| {
        format!(
            " ({} in config file '{}')",
            named.join(", "),
            path.to_string_lossy()
        )
    })
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::super::args::{Cli, Command as Cmd, RecoverMethod};
    use super::super::parse_from;
    use crate::scan::ScanMode;
    use crate::signatures::FileType;
    use std::ffi::OsString;
    use std::io::Write;

    fn file(text: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(text.as_bytes()).unwrap();
        f
    }

    fn parse(list: &[&str]) -> Result<Cli, clap::Error> {
        let raw: Vec<OsString> = std::iter::once("lazare")
            .chain(list.iter().copied())
            .map(OsString::from)
            .collect();
        parse_from(&raw, clap::ColorChoice::Never).map(|(cli, _)| cli)
    }

    fn scan(config: &str, extra: &[&str]) -> Result<super::super::args::ScanArgs, String> {
        let f = file(config);
        let path = f.path().to_str().unwrap().to_string();
        let mut list = vec!["--config", path.as_str(), "scan", "disk.img", "-o", "out"];
        list.extend_from_slice(extra);
        match parse(&list) {
            Ok(Cli {
                command: Cmd::Scan(scan),
                ..
            }) => Ok(scan),
            Ok(_) => Err("not a scan".to_string()),
            Err(err) => {
                assert_eq!(err.exit_code(), 2, "{err}");
                Err(err.to_string())
            }
        }
    }

    fn rejected(config: &str, needle: &str) {
        match scan(config, &[]) {
            Ok(_) => panic!("accepted:\n{config}"),
            Err(text) => assert!(text.contains(needle), "{needle:?} not in {text}"),
        }
    }

    #[test]
    fn d158_file_values_are_options_and_typed_ones_win() {
        let config = "no-banner = true\n[scan]\nmode = \"raw\"\ntypes = [\"jpeg\", \"png\"]\n\
            recover = [\"fragments\"]\nfragment-max-gap = 32\nverbose = 2\n";
        let args = scan(config, &[]).unwrap();
        assert_eq!(args.mode, ScanMode::Raw);
        assert_eq!(args.types, vec![FileType::Jpeg, FileType::Png]);
        assert_eq!(args.recover, vec![RecoverMethod::Fragments]);
        assert!(args.fragment_recovery);
        assert_eq!(args.max_gap, 32);
        assert_eq!(args.verbose, 2);
        assert!(args.config_file.is_some());

        let args = scan(config, &["--types", "pdf", "--mode=unallocated", "-v"]).unwrap();
        assert_eq!(
            args.types,
            vec![FileType::Pdf],
            "a typed list replaces the file's"
        );
        assert_eq!(args.mode, ScanMode::Unallocated);
        assert_eq!(args.verbose, 1);
        assert_eq!(
            args.max_gap, 32,
            "untouched options still come from the file"
        );
    }

    #[test]
    fn d158_section_tables_follow_the_help() {
        let args = scan(
            "[scan.volumes]\nmode = \"allocated\"\n[scan.recovery]\nrecover = [\"index\"]\n\
             [scan.limits]\ntime-budget = \"90s\"\n",
            &[],
        )
        .unwrap();
        assert_eq!(args.mode, ScanMode::Allocated);
        assert!(args.index_reassembly);
        assert_eq!(args.time_budget, 90);
        rejected(
            "[scan.find]\nmode = \"raw\"\n",
            "is in the [scan.volumes] section",
        );
        rejected(
            "[scan.nowhere]\nmode = \"raw\"\n",
            "is not a section of `lazare scan`",
        );
        rejected(
            "[scan]\nmode = \"raw\"\n[scan.volumes]\nmode = \"raw\"\n",
            "set the same option --mode",
        );
    }

    #[test]
    fn d158_mistakes_are_usage_errors_that_name_the_file() {
        rejected(
            "[scan]\nmax-gap = 4\n",
            "--max-gap is now --fragment-max-gap",
        );
        rejected("[scan]\nmode = \"bogus\"\n", "line 2)");
        rejected("[scan]\nnope = 1\n", "unknown option `nope` in [scan]");
        rejected("mode = \"raw\"\n", "belongs in a command's table");
        rejected("[scan]\ncolor = \"never\"\n", "is a global option");
        rejected("[scans]\n", "is not a command");
        rejected("[scan]\nquiet = \"yes\"\n", "is a switch");
        rejected("[scan]\nmode = [\"raw\"]\n", "takes one value");
        rejected("[scan]\nmax-size = true\n", "takes a value");
        rejected("[scan]\nimage = \"x\"\n", "unknown option `image`");
        rejected("[scan]\nhelp = true\n", "unknown option `help`");
        rejected("[scan\n", "is not valid TOML");
        rejected("[image]\ncompresion = \"best\"\n", "in [image]");
        rejected(
            "[scan]\nfragment-max-gap = 4\n",
            "(`scan.fragment-max-gap` (line 2) in config file",
        );
        rejected(&"#".repeat(2 << 20), "is larger than");
        let missing = parse(&[
            "--config",
            "/nonexistent/lazare.toml",
            "scan",
            "d",
            "-o",
            "o",
        ]);
        assert_eq!(missing.err().map(|e| e.exit_code()), Some(2));
    }

    /// D-199 (S5): safety switches a config file turns on are named; the
    /// same switch typed on the command line is not.
    #[test]
    fn d199_config_safety_switches_are_named() {
        let f = file("[scan]\nforce = true\nallow-same-device = true\n");
        let path = f.path().to_str().unwrap().to_string();
        let cli = parse(&["--config", &path, "scan", "disk.img", "-o", "out"]).unwrap();
        let notes = &cli.general.config_overrides;
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes
            .iter()
            .any(|n| n.starts_with("--force ") && n.contains("line 2")));
        assert!(notes.iter().any(|n| n.starts_with("--allow-same-device ")));
        let typed = parse(&["scan", "disk.img", "-o", "out", "--force"]).unwrap();
        assert!(typed.general.config_overrides.is_empty());
    }

    /// D-233: a safety switch set to `false` in a config file is not named.
    #[test]
    fn d233_a_safety_switch_set_to_false_is_not_named() {
        let f = file("[scan]\nforce = false\nallow-same-device = true\n");
        let path = f.path().to_str().unwrap().to_string();
        let cli = parse(&["--config", &path, "scan", "disk.img", "-o", "out"]).unwrap();
        let notes = &cli.general.config_overrides;
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with("--allow-same-device "), "{notes:?}");
    }

    #[test]
    fn d158_config_may_follow_the_command_and_values_may_look_like_options() {
        let f = file("[scan]\nspool-dir = \"-odd\"\n");
        let path = f.path().to_str().unwrap();
        let joined = format!("--config={path}");
        for list in [
            vec!["scan", "disk.img", "-o", "out", "--config", path],
            vec!["scan", joined.as_str(), "disk.img", "-o", "out"],
        ] {
            let Ok(Cli {
                command: Cmd::Scan(args),
                ..
            }) = parse(&list)
            else {
                panic!("{list:?}");
            };
            assert_eq!(
                args.source.spool_dir.as_deref(),
                Some(std::path::Path::new("-odd"))
            );
        }
    }

    const EXAMPLE: &str = include_str!("../../docs/examples/lazare.toml");

    fn command_line(table: &str) -> Vec<&'static str> {
        match table.split('.').next().unwrap_or_default() {
            "info" => vec!["info", "disk.img"],
            "image" => vec!["image", "/dev/null", "-o", "copy.E01"],
            "verify" => vec!["verify", "out"],
            "man" => vec!["man"],
            "signatures" => vec!["signatures"],
            _ => vec!["scan", "disk.img", "-o", "out"],
        }
    }

    fn parse_with(config: &str, table: &str) -> Result<Cli, clap::Error> {
        let f = file(config);
        let path = f.path().to_str().unwrap().to_string();
        let mut list = vec!["--config", path.as_str()];
        list.extend(command_line(table));
        parse(&list)
    }

    /// `(table, key, value)` of every `# key = value` line of the example.
    fn example_options() -> Vec<(String, String, String)> {
        let mut table = String::new();
        let mut out = Vec::new();
        for line in EXAMPLE.lines() {
            if let Some(name) = line.strip_prefix('[') {
                table = name.split(']').next().unwrap().to_string();
                continue;
            }
            let Some(rest) = line.strip_prefix("# ") else {
                continue;
            };
            let Some((key, value)) = rest.split_once(" = ") else {
                continue;
            };
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
                continue;
            }
            let value = value.split("  #").next().unwrap().trim().to_string();
            out.push((table.clone(), key.to_string(), value));
        }
        out
    }

    #[test]
    fn d158_the_example_file_parses_as_shipped() {
        for table in ["scan", "info", "image"] {
            if let Err(err) = parse_with(EXAMPLE, table) {
                panic!("{table}: {err}");
            }
        }
    }

    #[test]
    fn d158_every_line_of_the_example_is_valid_when_set() {
        let options = example_options();
        assert!(options.len() > 80, "found only {} options", options.len());
        for (table, key, value) in options {
            let mut config = String::new();
            if !table.is_empty() {
                config.push_str(&format!("[{table}]\n"));
            }
            if key.starts_with("fragment-") || key == "history-sources" {
                config.push_str("recover = [\"fragments\", \"ntfs-history\"]\n");
            }
            config.push_str(&format!("{key} = {value}\n"));
            let target = if table.is_empty() {
                "scan"
            } else {
                table.as_str()
            };
            if let Err(err) = parse_with(&config, target) {
                panic!("[{table}] {key} = {value}: {err}");
            }
        }
    }

    /// D-789: the example shows the work limit a run gets by default, which
    /// follows `--max-size`, not the 256 MiB floor.
    #[test]
    fn d789_the_example_shows_the_default_work_limit() {
        let options = example_options();
        let value = |key: &str| {
            let (_, _, value) = options.iter().find(|(_, k, _)| k == key).unwrap();
            crate::util::parse_size(value.trim_matches('"')).unwrap()
        };
        assert_eq!(
            value("max-work-per-candidate"),
            crate::scan::default_max_work_per_candidate(value("max-size"))
        );
    }

    /// The example lists every option, each once, under its own section.
    #[test]
    fn d158_the_example_lists_every_option_once() {
        use clap::CommandFactory;
        let mut root = Cli::command();
        root.build();
        let listed = example_options();
        let mut expected: Vec<(String, String)> = root
            .get_arguments()
            .filter(|a| a.is_global_set() && super::usable(a) && !a.is_hide_set())
            .map(|a| (String::new(), a.get_long().unwrap().to_string()))
            .collect();
        for command in root.get_subcommands() {
            for arg in command.get_arguments() {
                if super::usable(arg) && !arg.is_global_set() && !arg.is_hide_set() {
                    let section = arg.get_help_heading().unwrap().to_lowercase();
                    expected.push((
                        format!("{}.{section}", command.get_name()),
                        arg.get_long().unwrap().to_string(),
                    ));
                }
            }
        }
        let mut got: Vec<(String, String)> = listed
            .into_iter()
            .map(|(table, key, _)| (table, key))
            .collect();
        expected.sort();
        got.sort();
        assert_eq!(got, expected);
    }
}
