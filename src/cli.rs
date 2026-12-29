#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

mod args;
mod config;
mod image_cmd;
mod legacy;
mod tools_cmd;

use crate::fs::{self, FsInfo, PartitionSel};
use crate::imaging;
use crate::io::{
    open_image_with_options, ContainerLimits, FreeStreamSource, OnReadError, OpenOptions,
    OpenedImage, RegionLog, UnreadableRegion,
};
use crate::report;
use crate::scan::{
    self, Fragment, MetadataPassStats, MetadataResult, ScanContext, ScanMode, ScanOptions,
    ScanReport, VolumeSummary, Warning, DEFAULT_MAX_FRAGMENTS, DEFAULT_MIN_SIZE, SCHEMA_VERSION,
};
use crate::signatures::DEFAULT_MAX_VALIDATOR_MEMORY;
use crate::ui;
use crate::util::{human_size, Extent};
use anyhow::{bail, Context, Result};
use args::{history_sources, Cli, Command, InfoArgs, RecoverMethod, ScanArgs};
use clap::{CommandFactory, FromArgMatches};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Run the CLI and return the process exit code.
///
/// 0 = success, 1 = runtime error (returned as `Err` by `main`),
/// 2 = clap usage error, 3 = finished but incomplete (warnings that mean
/// evidence was skipped, see `Warning::incomplete`).
pub fn run() -> Result<i32> {
    let (cli, notices) = parse_cli();
    // D-135 (review bug 2): the log file is opened (in append mode) by
    // `ui::init`, so the path check has to come first.  The backing files of
    // split and container images are checked again once the image is open.
    if let Command::Scan(args) = &cli.command {
        if args.image != Path::new("-") {
            refuse_scan_outputs_over(args, std::slice::from_ref(&args.image))?;
        }
    }
    refuse_log_file_over_inputs(&cli)?;
    let unchecked_outputs = refuse_outputs_on_source_device(&cli)?;
    ui::init(ui_config(&cli))?;
    for notice in &cli.general.config_overrides {
        ui::warn(format_args!("warning[CONFIG_SAFETY_OVERRIDE]: {notice}"));
    }
    for notice in &unchecked_outputs {
        ui::warn(format_args!("warning[SAME_DEVICE_UNCHECKED]: {notice}"));
    }
    for notice in &notices {
        ui::warn(format_args!(
            "warning[DEPRECATED_OPTION]: {notice}; the old name will be removed in a later release"
        ));
    }
    if let Command::Scan(args) = &cli.command {
        for flag in args.zero_meaning_default() {
            ui::warn(format_args!(
                "warning[DEPRECATED_OPTION]: {flag} 0 means the default limit, not unlimited; \
                 omit the option for the default, as a later release will reject 0"
            ));
        }
    }
    match cli.command {
        Command::Info(args) => info(args),
        Command::Scan(args) => scan(args),
        Command::Image(args) => image_cmd::image(args),
        Command::Signatures(args) => {
            crate::signatures::print_signatures();
            if let Some(custom) = &args.custom {
                crate::signatures::custom::print_custom(custom);
            }
            Ok(0)
        }
        Command::Verify(args) => tools_cmd::verify(&args),
        Command::Completions(args) => tools_cmd::completions(&args),
        Command::Man(args) => tools_cmd::man(&args),
    }
}

/// D-657: fuzz entry for the `verify_lists` target (see
/// `tools_cmd::verify_lists_fuzz`).
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub fn verify_lists_fuzz(data: &[u8]) -> bool {
    tools_cmd::verify_lists_fuzz(data)
}

/// Fuzz entry: check `text` as a config file for `scan` (the `config_file`
/// target). Returns whether it was accepted.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub fn config_fuzz(text: &str) -> bool {
    let mut command = Cli::command();
    command.build();
    config::load_text(
        text,
        "fuzz.toml",
        &command,
        "scan",
        &std::collections::BTreeSet::new(),
    )
    .is_ok()
}

/// `--color` / `--no-color` as clap should see them. clap prints help and usage
/// errors before the UI exists, so it needs the choice from the raw arguments.
fn clap_color_choice(args: &[std::ffi::OsString]) -> clap::ColorChoice {
    let mut choice = clap::ColorChoice::Auto;
    let mut no_color = false;
    let mut iter = args.iter().skip(1).map(|arg| arg.to_string_lossy());
    while let Some(arg) = iter.next() {
        let value = match arg.as_ref() {
            "--" => break,
            "--no-color" => {
                no_color = true;
                continue;
            }
            "--color" => iter.next().map(std::borrow::Cow::into_owned),
            other => other.strip_prefix("--color=").map(str::to_string),
        };
        match value.as_deref() {
            Some("always") => choice = clap::ColorChoice::Always,
            Some("never") => choice = clap::ColorChoice::Never,
            Some("auto") => choice = clap::ColorChoice::Auto,
            _ => {}
        }
    }
    if no_color {
        clap::ColorChoice::Never
    } else {
        choice
    }
}

/// Parse the command line like `Cli::parse`, with help and usage errors
/// coloured according to `--color` / `--no-color`. Returns the deprecation
/// notices for the old option names that were rewritten (D-157).
fn parse_cli() -> (Cli, Vec<String>) {
    let raw: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let color = clap_color_choice(&raw);
    parse_from(&raw, color).unwrap_or_else(|err| err.exit())
}

/// The whole parse: old names rewritten, clap, then the `scan` checks clap
/// cannot express, which fail as usage errors (exit 2) like clap's own.
fn parse_from(
    raw: &[std::ffi::OsString],
    color: clap::ColorChoice,
) -> Result<(Cli, Vec<String>), clap::Error> {
    let (mut args, notices) = legacy::translate(raw);
    let mut command = Cli::command().color(color);
    command.build();
    let typed = config::walk(&args, &command);
    let mut origins = std::collections::BTreeMap::new();
    if let (Some(path), Some(at)) = (&typed.config, typed.command_at) {
        let name = args
            .get(at)
            .map(|a| a.to_string_lossy().into_owned())
            .unwrap_or_default();
        let loaded = config::load(path, &command, &name, &typed.given)
            .map_err(|config::ConfigError(kind, message)| command.error(kind, message))?;
        let tail = args.split_off(at + 1);
        args.extend(loaded.args);
        args.extend(tail);
        origins = loaded.origins;
    }
    let matches = command
        .try_get_matches_from_mut(&args)
        .map_err(|err| from_config(err, &command, &args, &typed, &origins))?;
    let mut cli = Cli::from_arg_matches(&matches)?;
    if let Some(path) = &typed.config {
        let enabled = |id: &str| {
            matches
                .subcommand()
                .is_some_and(|(_, sub)| matches!(sub.try_get_one::<bool>(id), Ok(Some(true))))
        };
        cli.general.config_overrides = config::safety_overrides(&origins, path, enabled);
    }
    if let (Command::Scan(scan), Some(("scan", sub))) = (&mut cli.command, matches.subcommand()) {
        scan.config_file.clone_from(&cli.general.config);
        scan.recover_from_config = origins.contains_key("recover");
        if let Err((kind, mut message)) = scan.finish(sub) {
            if let (Some(path), Some(scan_def)) = (&typed.config, command.find_subcommand("scan")) {
                if let Some(note) = config::note_for(&message, scan_def, path, &origins) {
                    message.push_str(&note);
                }
            }
            let mut scan_command = command
                .find_subcommand_mut("scan")
                .map_or_else(Cli::command, std::mem::take);
            return Err(scan_command.error(kind, message));
        }
    }
    if let Command::Signatures(sig) = &mut cli.command {
        if let Some(path) = &sig.signatures {
            let loaded = crate::signatures::custom::load(path).map_err(|message| {
                let mut sub = command
                    .find_subcommand_mut("signatures")
                    .map_or_else(Cli::command, std::mem::take);
                sub.error(clap::error::ErrorKind::InvalidValue, message)
            })?;
            sig.custom = Some(loaded);
        }
    }
    Ok((cli, notices))
}

/// A clap error about an option that came from the config file names the
/// file, the key and its line, since the user did not type that option.
fn from_config(
    err: clap::Error,
    command: &clap::Command,
    args: &[std::ffi::OsString],
    typed: &config::Typed,
    origins: &std::collections::BTreeMap<String, config::Origin>,
) -> clap::Error {
    let (Some(path), false) = (&typed.config, origins.is_empty()) else {
        return err;
    };
    let active = typed
        .command_at
        .and_then(|at| args.get(at))
        .and_then(|name| command.find_subcommand(name.to_string_lossy().as_ref()));
    let lookup = active
        .and_then(|s| config::error_arg(&err, s))
        .or_else(|| config::error_arg(&err, command));
    let Some(origin) = lookup.and_then(|id| origins.get(&id)) else {
        return err;
    };
    let rendered = err.render().to_string();
    let first = rendered
        .lines()
        .next()
        .unwrap_or_default()
        .trim_start_matches("error: ")
        .to_string();
    let line = origin
        .line
        .map_or_else(String::new, |n| format!(", line {n}"));
    command.clone().error(
        err.kind(),
        format!(
            "{first} (set by `{}` in config file '{}'{line})",
            origin.key,
            path.to_string_lossy()
        ),
    )
}

/// Display settings for this run: the global options plus the verbosity and
/// log-file options of `scan` (D-138), `info` and `image` (D-169), and the
/// JSON option of `scan`. The signature list never shows the banner.
fn ui_config(cli: &Cli) -> ui::Config {
    let mut config = ui::Config {
        color: cli.display.color,
        no_color: cli.display.no_color,
        // D-416: commands whose stdout is data never show the banner.
        no_banner: cli.display.no_banner
            || matches!(
                cli.command,
                Command::Signatures(_)
                    | Command::Verify(_)
                    | Command::Completions(_)
                    | Command::Man(_)
            ),
        debug: cli.display.debug,
        verbosity: ui::Verbosity::from_flags(false, 0, cli.display.debug),
        ..ui::Config::default()
    };
    let display = match &cli.command {
        Command::Scan(args) => {
            config.json = args.json;
            Some((args.quiet, args.verbose, &args.log_file))
        }
        Command::Info(args) => Some((
            args.display.quiet,
            args.display.verbose,
            &args.display.log_file,
        )),
        Command::Image(args) => Some((
            args.display.quiet,
            args.display.verbose,
            &args.display.log_file,
        )),
        Command::Signatures(_) | Command::Verify(_) | Command::Completions(_) | Command::Man(_) => {
            None
        }
    };
    if let Some((quiet, verbose, log_file)) = display {
        config.log_file.clone_from(log_file);
        // D-253: the log waits until the image's own files are known.
        config.hold_log = true;
        config.verbosity = ui::Verbosity::from_flags(quiet, verbose, cli.display.debug);
    }
    config
}

/// Default scan accounting used by `info`: all volumes and gaps are scanned
/// (A-07 step 2), free space only inside the supported volumes.
fn default_scan_flags() -> (bool, bool, bool, bool) {
    // (whole_image_scanned, scans_free, scans_allocated, include_gaps)
    (false, true, false, true)
}

fn print_info(
    args: &InfoArgs,
    image_len: u64,
    primary: &FsInfo,
    volumes: Vec<VolumeSummary>,
    regions: Vec<crate::fs::Region>,
) -> Result<i32> {
    if args.json {
        #[derive(Serialize)]
        struct Doc<'a> {
            schema_version: u8,
            image: String,
            image_size: u64,
            filesystem: &'a FsInfo,
            volumes: &'a [VolumeSummary],
            regions: &'a [crate::fs::Region],
        }
        let doc = Doc {
            schema_version: SCHEMA_VERSION,
            image: args.image.display().to_string(),
            image_size: image_len,
            filesystem: primary,
            volumes: &volumes,
            regions: &regions,
        };
        ui::out_json(&serde_json::to_string_pretty(&doc)?);
        return Ok(0);
    }

    fs::print_info(&args.image, primary);
    ui::out_line(format_args!(""));
    ui::out_line(format_args!(
        "Unallocated space available for carving: {} ({} clusters)",
        human_size(primary.free_bytes()),
        primary.free_clusters
    ));
    if volumes.len() > 1 || !regions.is_empty() {
        ui::out_line(format_args!(""));
        ui::out_line(format_args!(
            "Volumes detected : {} (default scan selects all volumes and gaps)",
            volumes.len()
        ));
        for v in &volumes {
            ui::out_line(format_args!(
                "  [{}] {} at byte {} ({}), default scan: {}",
                v.index,
                v.fs,
                v.offset,
                human_size(v.length),
                if v.scanned { "yes" } else { "NO" }
            ));
        }
        ui::out_line(format_args!("Regions:"));
        for r in &regions {
            ui::out_line(format_args!(
                "  {:<11} offset={:<12} len={:<12} scanned={}",
                r.kind.to_string(),
                r.offset,
                format!("{} ({})", r.len, human_size(r.len)),
                if r.scanned { "yes" } else { "no" }
            ));
        }
    }
    Ok(0)
}

fn info(args: InfoArgs) -> Result<i32> {
    ui::banner();
    let options = OpenOptions {
        allow_external_extents: args.source.allow_external_extents,
        on_read_error: args.on_read_error,
        max_stdin_bytes: args.source.max_stdin_bytes,
        spool_dir: args.source.spool_dir.clone(),
        vhd_sector_bitmap: args.source.vhd_sector_bitmap,
        container: ContainerLimits {
            max_sections: args.container.max_container_sections,
            max_bytes: args.max_memory,
            stop: None,
        },
    };
    let image = open_image_with_options(&args.image, args.source.input_format, &options)?;
    if let Some(log) = &args.display.log_file {
        // D-253: every file behind the image, not just the named one.
        let backing: Vec<PathBuf> = image
            .identity
            .as_ref()
            .map(|identity| identity.files().iter().map(|f| f.path.clone()).collect())
            .unwrap_or_default();
        imaging::refuse_same_file(&backing, log, "image")
            .context("--log-file would overwrite the image")?;
        refuse_outputs_as_segments(&[("--log-file", log.as_path())], image.format, &backing)?;
    }
    ui::release_log()?;
    for notice in &image.warnings {
        ui::warn(format_args!("warning[{}]: {}", notice.code, notice.message));
    }
    let len = image.len;
    let source = image.source.as_ref();

    // A forced offset or one chosen volume is a single-volume view: the user
    // opted out of region accounting (same rule as `scan --offset`).
    // `--partition all` is the default view.
    let wanted = match args.partition {
        Some(PartitionSel::Index(n)) => Some(Some(n)),
        Some(PartitionSel::Largest) => Some(None),
        Some(PartitionSel::All) | None => None,
    };
    if args.offset.is_some() || wanted.is_some() {
        let fs = fs::detect_guarded(source, len, args.offset, wanted.flatten())?;
        let unknown = warn_allocation_unknown(std::slice::from_ref(&fs));
        let volumes = vec![VolumeSummary::from_fs(1, &fs, true)];
        let code = print_info(&args, len, &fs, volumes, Vec::new())?;
        return Ok(if unknown { code.max(3) } else { code });
    }

    let set = fs::detect_all_guarded(source, len)?;
    // D-295: a recognised volume that failed to parse is reported as `scan`
    // reports it, and makes the command exit 3 instead of hiding it.
    for error in &set.errors {
        ui::warn(format_args!(
            "warning[VOLUME_PARSE_FAILED]: partition {} at byte {} could not be parsed: {}",
            error.partition_index, error.offset, error.reason
        ));
    }
    let largest = fs::select_volumes(&set, PartitionSel::Largest)?;
    let selected = fs::select_volumes(&set, PartitionSel::All)?;
    // Keep the largest volume as the `filesystem` summary; `volumes[]` and
    // `regions[]` describe the new all-volumes-plus-gaps default.
    let primary = largest
        .first()
        .or_else(|| selected.first())
        .context("no supported filesystem (FAT12/16/32, exFAT, NTFS, ext2/3/4 or XFS) found")?;
    let volumes: Vec<VolumeSummary> = set
        .volumes
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let chosen = selected
                .iter()
                .any(|s| s.offset == v.offset && s.length == v.length);
            VolumeSummary::from_fs(i + 1, v, chosen)
        })
        .collect();
    let unknown = warn_allocation_unknown(&set.volumes);
    let (whole, free, alloc, gaps) = default_scan_flags();
    let regions = set.regions_with_plan(fs::RegionPlanSpec {
        selected: &selected,
        whole_image_scanned: whole,
        scans_free: free,
        scans_allocated: alloc,
        include_gaps: gaps,
        // The default scan is `--mode auto`.
        scans_unknown: true,
        plan: &[],
        max_regions: 0,
    });
    let code = print_info(&args, len, primary, volumes, regions)?;
    Ok(if set.errors.is_empty() && !unknown {
        code
    } else {
        code.max(3)
    })
}

/// D-600: `info` names each volume whose allocation map could not be used,
/// as `scan` does, and exits 3. Returns true when there was one.
fn warn_allocation_unknown(volumes: &[FsInfo]) -> bool {
    let mut any = false;
    for volume in volumes.iter().filter(|v| v.allocation_unknown()) {
        ui::warn(format_args!(
            "warning[VOLUME_ALLOCATION_UNKNOWN]: {}; the default scan reads the whole volume, \
             live files included",
            allocation_unknown_cause(volume)
        ));
        any = true;
    }
    any
}

fn announce_fs(f: &FsInfo) {
    ui::info(format_args!(
        "Filesystem: {} at offset {}, {} free ({:.1}% in {} extent(s))",
        f.kind,
        f.offset,
        human_size(f.free_bytes()),
        if f.total_clusters == 0 {
            0.0
        } else {
            f.free_clusters as f64 * 100.0 / f.total_clusters as f64
        },
        f.free_extents.len()
    ));
}

/// Every file a scan writes besides the output directory, with the option
/// that names it, plus `--resume` (an input that no report may replace).
fn scan_file_paths(args: &ScanArgs) -> Vec<(&'static str, &Path)> {
    [
        ("--save-session", args.save_session.as_deref()),
        ("--resume", args.resume.as_deref()),
        ("--json-report", args.json_report.as_deref()),
        ("--csv-report", args.csv_report.as_deref()),
        ("--html-report", args.html_report.as_deref()),
        ("--log-file", args.log_file.as_deref()),
    ]
    .into_iter()
    .filter_map(|(flag, path)| path.map(|p| (flag, p)))
    .collect()
}

/// D-169: the `info` and `image` log file is opened before the image, so it
/// is checked first against the named source and the files the run writes.
fn refuse_log_file_over_inputs(cli: &Cli) -> Result<()> {
    let (source, log, written) = match &cli.command {
        Command::Info(args) => (args.image.as_path(), &args.display.log_file, Vec::new()),
        Command::Image(args) => (args.source(), &args.display.log_file, args.written_files()),
        Command::Scan(_)
        | Command::Signatures(_)
        | Command::Verify(_)
        | Command::Completions(_)
        | Command::Man(_) => return Ok(()),
    };
    let Some(log) = log else {
        return Ok(());
    };
    if source != Path::new("-") {
        imaging::refuse_same_file(&[source.to_path_buf()], log, "image")
            .context("--log-file would overwrite the input image")?;
    }
    for (flag, path) in written {
        imaging::refuse_same_file(&[path.to_path_buf()], log, &format!("{flag} file"))
            .with_context(|| format!("{flag} and --log-file name the same file"))?;
    }
    Ok(())
}

/// D-161: refuse a carve directory, report, session or log file on the device
/// being recovered, before the log file is opened or anything is written.
fn refuse_outputs_on_source_device(cli: &Cli) -> Result<Vec<String>> {
    let (source, outputs) = match &cli.command {
        Command::Scan(args) => {
            if args.allow_same_device {
                return Ok(Vec::new());
            }
            let mut outputs = vec![("--output", args.output.as_path())];
            outputs.extend(
                scan_file_paths(args)
                    .into_iter()
                    .filter(|(flag, _)| *flag != "--resume"),
            );
            (args.image.as_path(), outputs)
        }
        Command::Image(args) => image_cmd::device_guard_paths(args),
        Command::Info(args) => match (&args.display.log_file, args.allow_same_device) {
            (Some(log), false) => (args.image.as_path(), vec![("--log-file", log.as_path())]),
            _ => return Ok(Vec::new()),
        },
        Command::Signatures(_) | Command::Verify(_) | Command::Completions(_) | Command::Man(_) => {
            return Ok(Vec::new())
        }
    };
    crate::device_guard::refuse_outputs_on_source(&[source], &outputs)
}

/// D-135 (review bug 2): refuse a session, report or log path that is one of
/// the image's `inputs`, or that is the same file as another of these paths.
/// `lazare image` has had this check (`refuse_same_file`) since D-132; a scan
/// that wrote its session or report over the evidence image destroyed it
/// while still finishing normally through the already open handle.
fn refuse_scan_outputs_over(args: &ScanArgs, inputs: &[PathBuf]) -> Result<()> {
    let files = scan_file_paths(args);
    for (flag, path) in &files {
        if *flag == "--resume" {
            continue;
        }
        refuse_carved_name(args, flag, path)?;
        imaging::refuse_same_file(inputs, path, "image")
            .with_context(|| format!("{flag} would overwrite the input image"))?;
    }
    for (i, (first_flag, first)) in files.iter().enumerate() {
        for (flag, path) in files.iter().skip(i + 1) {
            let label = format!("{first_flag} file");
            imaging::refuse_same_file(&[first.to_path_buf()], path, &label)
                .with_context(|| format!("{first_flag} and {flag} name the same file"))?;
        }
    }
    Ok(())
}

/// D-650: whether `name` has the shape of a carved file's name,
/// `NNNNN_<tag>_<16 hex digits>.<ext>` (see `scan::output`); a custom
/// signature's tag may hold `_` and its extension `.`.
fn looks_carved(name: &str) -> bool {
    let Some((seq, rest)) = name.split_once('_') else {
        return false;
    };
    if seq.len() < 5 || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let bytes = rest.as_bytes();
    (1..bytes.len()).any(|at| {
        bytes.get(at) == Some(&b'_')
            && bytes
                .get(at + 1..at + 17)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            && bytes.get(at + 17) == Some(&b'.')
            && at + 18 < bytes.len()
    })
}

/// D-650: refuse a report, session or log path where the run writes a
/// carved file (`OUT/NNNNN_..._<offset>.<ext>`, also under `OUT/partN/`) or
/// the manifest (`OUT/SHA256SUMS` with `--manifest`): each is published by a
/// rename, so one would silently replace the other. Other names inside the
/// output directory stay allowed.
fn refuse_carved_name(args: &ScanArgs, flag: &str, path: &Path) -> Result<()> {
    let out = imaging::resolve_for_compare(&args.output);
    let target = imaging::resolve_for_compare(path);
    let Some(name) = target.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    let Some(parent) = target.parent() else {
        return Ok(());
    };
    let in_part = parent.parent() == Some(out.as_path())
        && parent
            .file_name()
            .and_then(|dir| dir.to_str())
            .and_then(|dir| dir.strip_prefix("part"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let in_out = parent == out.as_path();
    if (in_out || in_part) && looks_carved(name) {
        bail!(
            "{flag} '{}' has the name of a carved file in the output directory '{}' and could \
             replace one; choose another name",
            path.display(),
            args.output.display()
        );
    }
    if in_out && args.manifest && name == "SHA256SUMS" {
        bail!(
            "{flag} '{}' is the manifest that --manifest writes; choose another name",
            path.display()
        );
    }
    Ok(())
}

/// D-650: the exact check, once the carved files are known: a report is
/// never published over one of them. The `carved` paths are relative to the
/// output directory.
fn refuse_report_over_carved<'a>(
    mut carved: impl Iterator<Item = &'a str>,
    out_dir: &Path,
    flag: &str,
    path: &Path,
) -> Result<()> {
    let target = imaging::resolve_for_compare(path);
    // D-804: a carved file is not a link, so only one with the target's own
    // name can be the target. Resolving the path of every file took nearly as
    // long as writing the report.
    let same = carved.find(|file| {
        Path::new(file).file_name() == target.file_name()
            && imaging::resolve_for_compare(&out_dir.join(file)) == target
    });
    if let Some(file) = same {
        bail!(
            "{flag} '{}' is the carved file '{file}'; it was not replaced and the report was not \
             written; choose another name",
            path.display()
        );
    }
    Ok(())
}

/// D-135 (review bug 2): the check above, against every file that backs the
/// opened image (each split, E01, VHD or VMDK segment, not just the named one).
fn refuse_scan_outputs_over_backing_files(
    args: &ScanArgs,
    image: &crate::io::OpenedImage,
) -> Result<()> {
    let backing: Vec<PathBuf> = image
        .identity
        .as_ref()
        .map(|identity| identity.files().iter().map(|f| f.path.clone()).collect())
        .unwrap_or_default();
    refuse_scan_outputs_over(args, &backing)?;
    let written: Vec<(&'static str, &Path)> = scan_file_paths(args)
        .into_iter()
        .filter(|(flag, _)| *flag != "--resume")
        .collect();
    refuse_outputs_as_segments(&written, image.format, &backing)
}

/// D-293: whether a file with extension `ext` beside the opened set would be
/// read as one more segment of it: the EWF segment after the last one (either
/// case), or a split segment numbered just past the last one or below the
/// first, where the next open would start the image.
fn extends_segment_set(format: crate::io::InputFormat, backing: &[PathBuf], ext: &str) -> bool {
    match format {
        crate::io::InputFormat::E01 => backing
            .last()
            .and_then(|last| crate::image::e01::next_segment_extension(last))
            .is_some_and(|next| next.eq_ignore_ascii_case(ext)),
        crate::io::InputFormat::Split => {
            let number = |e: &str| {
                (!e.is_empty() && e.len() <= 6 && e.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| e.parse::<u64>().ok())
                    .flatten()
            };
            let numbers: Vec<u64> = backing
                .iter()
                .filter_map(|p| p.extension().and_then(|e| e.to_str()).and_then(number))
                .collect();
            match (number(ext), numbers.iter().min(), numbers.iter().max()) {
                (Some(n), Some(&first), Some(&last)) => n < first || Some(n) == last.checked_add(1),
                _ => false,
            }
        }
        _ => false,
    }
}

/// D-293: refuse a report, session or log path that the next open of the
/// image would read as one more segment (`disk.E02` beside `disk.E01`,
/// `t.003` beside `t.001` and `t.002`): it would be added to the evidence, or
/// make the set fail to open. D-527: also `image`'s image, map and log and
/// `info`'s log, each `(option, path)` in `written`.
pub(super) fn refuse_outputs_as_segments(
    written: &[(&str, &Path)],
    format: crate::io::InputFormat,
    backing: &[PathBuf],
) -> Result<()> {
    if !matches!(
        format,
        crate::io::InputFormat::E01 | crate::io::InputFormat::Split
    ) {
        return Ok(());
    }
    let segments: Vec<PathBuf> = backing
        .iter()
        .map(|path| imaging::resolve_for_compare(path))
        .collect();
    let offending = |path: &Path| {
        let target = imaging::resolve_for_compare(path);
        let ext = target.extension().and_then(|ext| ext.to_str())?;
        if !extends_segment_set(format, backing, ext) {
            return None;
        }
        segments
            .iter()
            .find(|segment| {
                segment.parent() == target.parent() && segment.file_stem() == target.file_stem()
            })
            .cloned()
    };
    // D-644: the held log is refused whenever it is an offender, not only
    // when it is the first one; otherwise refusing an earlier path would
    // still publish the log as the next segment.
    if written
        .iter()
        .any(|&(flag, path)| flag == "--log-file" && offending(path).is_some())
    {
        ui::refuse_held_log();
    }
    for &(flag, path) in written {
        if let Some(segment) = offending(path) {
            bail!(
                "{flag} '{}' would be read as a segment of the image '{}' the next time it \
                 is opened; choose another name",
                path.display(),
                segment.display()
            );
        }
    }
    Ok(())
}

fn write_reports(report: &scan::ScanReport, args: &ScanArgs) -> Result<()> {
    for (flag, path) in [
        ("--json-report", &args.json_report),
        ("--csv-report", &args.csv_report),
        ("--html-report", &args.html_report),
    ] {
        if let Some(path) = path {
            let carved = report.files.iter().map(|file| file.path.as_str());
            refuse_report_over_carved(carved, &args.output, flag, path)?;
        }
    }
    if let Some(path) = &args.json_report {
        report::write_json_with_sync(report, path, args.report_schema, args.sync)?;
        ui::info(format_args!("JSON report: {}", path.display()));
    }
    if let Some(path) = &args.csv_report {
        report::write_csv_with_sync(report, path, args.sync)?;
        ui::info(format_args!("CSV report : {}", path.display()));
    }
    if let Some(path) = &args.html_report {
        let summary = crate::html::write_html_report(report, path, &html_options(args))?;
        ui::info(format_args!(
            "HTML report: {} ({} file(s), {} preview(s))",
            path.display(),
            summary.cards,
            summary.thumbnails
        ));
    }
    Ok(())
}

/// The HTML page's bounds for this run.
fn html_options(args: &ScanArgs) -> crate::html::HtmlOptions {
    // D-135 (review bug 3): one preview decode is bounded like one decode
    // validator, and never by more than `--max-memory`.
    let validator = if args.max_validator_memory == 0 {
        DEFAULT_MAX_VALIDATOR_MEMORY
    } else {
        args.max_validator_memory
    };
    // D-646: so are the carved bytes one preview reads and the bytes read in
    // total for camera lines, which had fixed bounds of their own.
    let within = |bound: u64| match args.max_memory {
        0 => bound,
        limit => bound.min(limit),
    };
    let defaults = crate::html::HtmlOptions::default();
    crate::html::HtmlOptions {
        max_decode_memory: validator.min(args.max_memory),
        max_source_bytes: within(defaults.max_source_bytes),
        // D-747 (review N29): and the carved bytes read for previews in all.
        max_decoded_bytes: within(defaults.max_decoded_bytes),
        max_exif_bytes: within(defaults.max_exif_bytes),
        sync: args.sync,
        ..defaults
    }
}

#[derive(Default)]
struct ScanSelection {
    volumes: Vec<FsInfo>,
    extra: Vec<Extent>,
    volume_rows: Vec<VolumeSummary>,
    regions: Vec<crate::fs::Region>,
    warnings: Vec<Warning>,
}

fn forced_offset_selection(
    args: &ScanArgs,
    source: &dyn crate::io::ImageSource,
    len: u64,
    off: u64,
) -> Result<ScanSelection> {
    // Forced boot-sector offset: a single volume, no partition table
    // interpretation, therefore no region accounting (user opt-out).
    let mut selection = ScanSelection::default();
    let f = fs::detect_guarded_within(source, len, (Some(off), None), args.max_memory)
        .context("filesystem detection failed")?;
    selection
        .volume_rows
        .push(VolumeSummary::from_fs(1, &f, true));
    selection.volumes.push(f.clone());
    // A forced offset opts out of partition accounting, but H-27 still
    // reports the real allocation extents of that single volume.
    let single = fs::VolumeSet {
        volumes: vec![f],
        partitions: Vec::new(),
        unsupported: Vec::new(),
        errors: Vec::new(),
        gaps: Vec::new(),
        superfloppy: true,
        image_len: len,
    };
    let whole = args.mode == ScanMode::Raw;
    let scans_free = matches!(args.mode, ScanMode::Auto | ScanMode::Unallocated);
    let scans_alloc = args.mode == ScanMode::Allocated;
    let (_, planned) = scan::plan_extents(args.mode, &selection.volumes, &[], len)?;
    selection.regions = single.regions_with_plan(fs::RegionPlanSpec {
        selected: &selection.volumes,
        whole_image_scanned: whole,
        scans_free,
        scans_allocated: scans_alloc,
        include_gaps: false,
        scans_unknown: args.mode == ScanMode::Auto,
        plan: &planned,
        max_regions: args.max_regions,
    });
    Ok(selection)
}

fn detection_failure_selection(
    args: &ScanArgs,
    set: &fs::VolumeSet,
    len: u64,
    include_gaps: bool,
) -> Result<ScanSelection> {
    // The fallback reads the whole image, so every region of the failed
    // detection is still scanned.
    let volume_rows = set
        .volumes
        .iter()
        .enumerate()
        .map(|(i, v)| VolumeSummary::from_fs(i + 1, v, true))
        .collect();
    let (_, planned) = scan::plan_extents(ScanMode::Raw, &[], &[], len)?;
    let regions = set.regions_with_plan(fs::RegionPlanSpec {
        selected: &[],
        whole_image_scanned: true,
        scans_free: false,
        scans_allocated: false,
        include_gaps,
        scans_unknown: false,
        plan: &planned,
        max_regions: args.max_regions,
    });
    Ok(ScanSelection {
        volume_rows,
        regions,
        ..ScanSelection::default()
    })
}

fn append_not_scanned_warnings(
    selection: &mut ScanSelection,
    set: &fs::VolumeSet,
    include_gaps: bool,
    whole_image: bool,
) {
    // A-07: say out loud what this run does not read.
    if whole_image {
        return;
    }
    for v in &set.volumes {
        let chosen = selection
            .volumes
            .iter()
            .any(|s| s.offset == v.offset && s.length == v.length);
        if !chosen {
            selection.warnings.push(Warning::new(
                "VOLUME_NOT_SCANNED",
                format!(
                    "{} at byte {} ({}) was not scanned; \
                 use --partition all to scan every volume",
                    v.partition_index
                        .map_or_else(|| "volume".into(), |i| format!("partition {i}")),
                    v.offset,
                    human_size(v.length)
                ),
            ));
        }
    }
    if include_gaps {
        return;
    }
    for p in &set.unsupported {
        let detail = set.errors.iter().find(|e| e.partition_index == p.index);
        selection.warnings.push(Warning::new(
            "VOLUME_UNSUPPORTED",
            format!(
                "partition {} (type {}, byte {}) was not scanned: \
             no supported FAT12/16/32, exFAT, NTFS, ext2/3/4 or XFS filesystem{}; \
             drop --no-gaps to scan it raw",
                p.index,
                p.type_name,
                p.byte_offset(512),
                detail.map(|d| format!(" ({d})")).unwrap_or_default()
            ),
        ));
    }
    if !set.gaps.is_empty() {
        let total: u64 = set.gaps.iter().map(|g| g.len).sum();
        selection.warnings.push(Warning::new(
            "GAP_NOT_SCANNED",
            format!(
                "{} image region(s) outside every volume \
             ({} in total) were not scanned; drop --no-gaps to scan them",
                set.gaps.len(),
                human_size(total)
            ),
        ));
    }
}

fn selected_volumes_selection(
    args: &ScanArgs,
    set: &fs::VolumeSet,
    selected: Vec<FsInfo>,
    len: u64,
    include_gaps: bool,
) -> Result<ScanSelection> {
    let mut selection = ScanSelection {
        volumes: selected,
        ..ScanSelection::default()
    };
    if include_gaps {
        selection.extra = set.unscanned_extents();
    }
    let whole_image = args.mode == ScanMode::Raw;
    let scans_free = matches!(args.mode, ScanMode::Auto | ScanMode::Unallocated);
    let scans_alloc = args.mode == ScanMode::Allocated;
    selection.volume_rows = set
        .volumes
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let chosen = selection
                .volumes
                .iter()
                .any(|s| s.offset == v.offset && s.length == v.length);
            VolumeSummary::from_fs(i + 1, v, whole_image || chosen)
        })
        .collect();
    let (_, planned) = scan::plan_extents(args.mode, &selection.volumes, &selection.extra, len)?;
    selection.regions = set.regions_with_plan(fs::RegionPlanSpec {
        selected: &selection.volumes,
        whole_image_scanned: whole_image,
        scans_free,
        scans_allocated: scans_alloc,
        include_gaps,
        scans_unknown: args.mode == ScanMode::Auto,
        plan: &planned,
        max_regions: args.max_regions,
    });
    append_not_scanned_warnings(&mut selection, set, include_gaps, whole_image);
    Ok(selection)
}

fn detect_all_selection(
    args: &ScanArgs,
    source: &dyn crate::io::ImageSource,
    len: u64,
    needs_fs: bool,
    include_gaps: bool,
) -> Result<ScanSelection> {
    let selection_kind = args.partition.unwrap_or(PartitionSel::All);
    let explicit = args.partition.is_some();
    match fs::detect_all_guarded_within(source, len, args.max_memory) {
        Err(e) => {
            if explicit || needs_fs {
                return Err(e).context("filesystem detection failed");
            }
            let mut selection = ScanSelection::default();
            // D-168: an image with no filesystem signature and no partition
            // table is scanned whole, as asked; that is a note, not a
            // degraded run. A recognised but unreadable volume still is.
            let warning = if e.downcast_ref::<fs::NoFilesystem>().is_some() {
                Warning::new(
                    "NO_FILESYSTEM_FOUND",
                    format!("{e}; the whole image was scanned as raw data"),
                )
            } else {
                Warning::new(
                    "FS_DETECTION_FAILED",
                    format!("filesystem detection failed; used raw scan: {e:#}"),
                )
            };
            selection.warnings.push(warning);
            Ok(selection)
        }
        Ok(set) => {
            let mut selection = ScanSelection::default();
            // H-26: a recognised but unparsable volume is a degraded run,
            // even when another volume parsed and the scan can continue.
            for error in &set.errors {
                selection.warnings.push(Warning::new(
                    "VOLUME_PARSE_FAILED",
                    format!(
                        "partition {} at byte {} could not be parsed: {}",
                        error.partition_index, error.offset, error.reason
                    ),
                ));
            }
            match fs::select_volumes(&set, selection_kind) {
                Err(e) => {
                    if explicit || needs_fs {
                        return Err(e).context("filesystem detection failed");
                    }
                    let mut failed = detection_failure_selection(args, &set, len, include_gaps)?;
                    let mut warnings = std::mem::take(&mut selection.warnings);
                    warnings.push(Warning::new(
                        "FS_DETECTION_FAILED",
                        format!("filesystem detection failed; used raw scan: {e:#}"),
                    ));
                    failed.warnings = warnings;
                    Ok(failed)
                }
                Ok(selected) => {
                    let mut selected =
                        selected_volumes_selection(args, &set, selected, len, include_gaps)?;
                    let mut warnings = std::mem::take(&mut selection.warnings);
                    warnings.append(&mut selected.warnings);
                    selected.warnings = warnings;
                    Ok(selected)
                }
            }
        }
    }
}

/// D-600: a selected volume whose allocation map could not be used, and
/// what this mode did with it.
fn allocation_unknown_warning(volume: &FsInfo, mode: ScanMode) -> Warning {
    let done = match mode {
        ScanMode::Auto => "the whole volume was scanned, live files included",
        ScanMode::Unallocated => {
            "none of it was scanned; use --mode auto or raw to scan the whole volume"
        }
        ScanMode::Allocated | ScanMode::Raw => {
            "the whole volume was scanned, its free space included"
        }
    };
    Warning::new(
        "VOLUME_ALLOCATION_UNKNOWN",
        format!("{}; {done}", allocation_unknown_cause(volume)),
    )
}

/// D-600: which volume, and why its allocation map could not be used.
fn allocation_unknown_cause(volume: &FsInfo) -> String {
    let why = volume
        .details
        .get("warning")
        .map_or("its allocation map could not be used", String::as_str);
    format!("{} volume at byte {}: {why}", volume.kind, volume.offset)
}

fn select_scan_regions(
    args: &ScanArgs,
    source: &dyn crate::io::ImageSource,
    len: u64,
) -> Result<ScanSelection> {
    let needs_fs = matches!(args.mode, ScanMode::Unallocated | ScanMode::Allocated);
    // A-07 step 2: gaps are included by default; `--no-gaps` restores the
    // historical step-1 behaviour. `--include-gaps` remains accepted for
    // scripts written against the old CLI.
    let include_gaps = !args.no_gaps;

    let mut selection = if args.no_fs {
        if needs_fs {
            bail!("--no-fs is incompatible with --mode unallocated/allocated");
        }
        // No detection: the user opted out of filesystem and region accounting.
        ScanSelection::default()
    } else if let Some(off) = args.offset {
        forced_offset_selection(args, source, len, off)?
    } else {
        detect_all_selection(args, source, len, needs_fs, include_gaps)?
    };

    // A parser gives this detail only for a backup, with its position.
    for (detail, name, code) in [
        ("boot_sector", "boot sector", "FS_BOOT_BACKUP_USED"),
        ("superblock", "superblock", "FS_SUPERBLOCK_BACKUP_USED"),
    ] {
        for volume in &selection.volumes {
            if let Some(note) = volume.details.get(detail) {
                selection.warnings.push(Warning::new(
                    code,
                    format!(
                        "the primary {name} of the {} volume at byte {} is unusable; \
                         its metadata was read through the {note}",
                        volume.kind, volume.offset
                    ),
                ));
            }
        }
    }
    let raw = args.mode == ScanMode::Raw;
    for volume in selection
        .volumes
        .iter()
        .filter(|v| !raw && v.allocation_unknown())
    {
        selection
            .warnings
            .push(allocation_unknown_warning(volume, args.mode));
    }
    if args.mode == ScanMode::Raw && !selection.volumes.is_empty() {
        selection.warnings.push(Warning::new(
            "RAW_SCANS_ALLOCATED",
            "raw mode also scans allocated clusters",
        ));
    }

    // No filesystem metadata (or detection failed outright): the scanner
    // reads whole-image extents, so report them as scanned gap regions rather
    // than leaving `regions[]` empty (H-27).
    if selection.regions.is_empty() {
        let (_, planned) =
            scan::plan_extents(args.mode, &selection.volumes, &selection.extra, len)?;
        selection.regions = planned
            .iter()
            .enumerate()
            .map(|(extent_id, extent)| fs::Region {
                kind: fs::RegionKind::Gap,
                offset: extent.offset,
                len: extent.len,
                scanned: true,
                partition_index: None,
                may_contain_allocated: false,
                extent_id: Some(extent_id),
                summarized: false,
            })
            .collect();
    }
    Ok(selection)
}

fn build_scan_options(
    args: &ScanArgs,
    include_gaps: bool,
    image_sha256: Option<String>,
    image_mtime: Option<u64>,
    input_format: String,
    input_physical_size: u64,
) -> (ScanOptions, ScanContext) {
    let opts = ScanOptions {
        types: args.types.clone(),
        mode: args.mode,
        min_size: args.min_size.unwrap_or(DEFAULT_MIN_SIZE),
        min_complete_size: args.min_size.unwrap_or(0),
        max_size: args.max_size,
        max_truncated_size: if args.max_truncated_size == 0 {
            u64::MAX
        } else {
            args.max_truncated_size
        },
        max_memory: args.max_memory,
        max_validator_memory: args.max_validator_memory,
        chunk_size: args.chunk_size,
        threads: args.threads,
        min_score: args.min_score,
        repair: args.repair,
        score_repaired: !args.no_repair_rescore,
        complete_only: args.complete_only,
        verified_only: args.verified_only,
        pdf_eof: args.pdf_eof,
        dedupe_hashes: args.dedupe_hashes,
        suppress_nested: !args.keep_nested,
        validate: args.validate,
        align: args.align,
        sync: args.sync,
        force: args.force,
        quiet: args.quiet,
        verbose: args.verbose > 0,
        manifest: args.manifest,
        partition: args.partition.unwrap_or(PartitionSel::All).to_string(),
        include_gaps,
        max_candidates: args.max_candidates,
        max_work_per_candidate: args
            .max_work_per_candidate
            .unwrap_or_else(|| scan::default_max_work_per_candidate(args.max_size)),
        max_output: args.max_output,
        time_budget: std::time::Duration::from_secs(args.time_budget),
        max_regions: args.max_regions,
        fragment_recovery: args.fragment_recovery,
        max_gap: args.max_gap,
        max_frag_candidates: args.max_frag_candidates as usize,
        frag_time_limit: std::time::Duration::from_millis(args.frag_time_limit),
        max_fragments: usize::try_from(args.max_fragments).unwrap_or(DEFAULT_MAX_FRAGMENTS),
        image_reassembly: args.image_reassembly,
        free_stream: args.free_stream,
        metadata: args.metadata,
        metadata_history: history_sources(&args.metadata_history),
        metadata_orphans: args.metadata_orphans,
        index_reassembly: args.index_reassembly,
        custom_signatures: args.custom_signatures.clone(),
    };
    let ctx = ScanContext {
        argv: std::env::args_os().map(|arg| argv_text(&arg)).collect(),
        case_id: args.case_id.clone(),
        examiner: args.examiner.clone(),
        image_sha256,
        image_mtime,
        input_format,
        input_physical_size: Some(input_physical_size),
        session: crate::session::SessionSpec {
            save: args.save_session.clone(),
            resume: args.resume.clone(),
        },
    };
    (opts, ctx)
}

/// The run configuration shown before the scan starts.
fn config_rows(args: &ScanArgs, image: &OpenedImage, volumes: &[FsInfo]) -> Vec<(String, String)> {
    let mut rows = vec![
        // The banner (with the version) exists only on a terminal; the old
        // one-line header carried the version on every run.
        ("Version".to_string(), env!("CARGO_PKG_VERSION").to_string()),
        ("Input".to_string(), image.display.clone()),
        (
            "Size".to_string(),
            format!("{} ({} bytes)", human_size(image.len), image.len),
        ),
        ("Format".to_string(), image.format.as_str().to_string()),
    ];
    if let Some(path) = &args.config_file {
        rows.push(("Config".to_string(), path.display().to_string()));
    }
    if volumes.is_empty() {
        let state = if args.no_fs {
            "not detected (--no-fs)"
        } else {
            "none detected (raw scan)"
        };
        rows.push(("Filesystem".to_string(), state.to_string()));
    }
    for (i, f) in volumes.iter().enumerate() {
        let key = if i == 0 { "Filesystem" } else { "" };
        let text = format!(
            "{} at offset {} ({})",
            f.kind,
            f.offset,
            human_size(f.length)
        );
        rows.push((key.to_string(), text));
    }
    let types: Vec<&str> = args.types.iter().map(|t| t.label()).collect();
    let mode = format!(
        "{}{}",
        args.mode.as_str(),
        if args.repair { " + repair" } else { "" }
    );
    let threads = if args.threads == 0 {
        let cpus = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        format!("{cpus} (auto)")
    } else {
        args.threads.to_string()
    };
    let mut signatures = types.join(", ");
    if let Some(custom) = &args.custom_signatures {
        let names: Vec<&str> = custom.defs.iter().map(|d| d.name.as_str()).collect();
        signatures.push_str(&format!(" + custom: {}", names.join(", ")));
    }
    rows.push(("Signatures".to_string(), signatures));
    rows.push(("Mode".to_string(), mode));
    if !args.recover.is_empty() {
        rows.push(("Recover".to_string(), args.recover_names().join(", ")));
    }
    rows.push(("Output".to_string(), args.output.display().to_string()));
    rows.push((
        "Threads".to_string(),
        format!("{threads}, chunk {}", human_size(args.chunk_size)),
    ));
    rows
}

/// Print the configuration block and one line per detected filesystem.
fn announce_scan(args: &ScanArgs, image: &OpenedImage, volumes: &[FsInfo]) {
    ui::config(config_rows(args, image, volumes));
    for volume in volumes {
        announce_fs(volume);
    }
}

fn unreadable_warning(regions: &[UnreadableRegion]) -> Option<Warning> {
    if regions.is_empty() {
        return None;
    }
    Some(Warning::new(
        "UNREADABLE_REGION",
        format!(
            "{} source byte range(s) could not be read; affected outputs are not verified",
            regions.len()
        ),
    ))
}

/// Inputs to the schema-valid partial report left behind by a read-error
/// abort, grouped for H-22 without changing warning or write order.
struct AbortReportSpec<'a, 'b> {
    input: &'a scan::ScanInput<'b>,
    opts: &'a ScanOptions,
    ctx: &'a ScanContext,
    args: &'a ScanArgs,
    warnings: Vec<Warning>,
    volume_rows: Vec<VolumeSummary>,
    regions: Vec<crate::fs::Region>,
    unreadable_regions: &'a [UnreadableRegion],
}

/// The warning of a run that `--on-read-error abort` ended.
fn read_aborted_warning(args: &ScanArgs, unreadable: &[UnreadableRegion]) -> Option<Warning> {
    let abort = args.on_read_error == OnReadError::Abort;
    let first = unreadable.first().filter(|_| abort)?;
    let reason = first.detail.as_deref().unwrap_or(&first.reason);
    Some(Warning::new(
        "READ_ABORTED",
        format!(
            "scan aborted at byte {} after an unreadable source range: {reason}",
            first.offset
        ),
    ))
}

/// Report a scan that an error ended, and give that error back for the exit
/// status. D-805: files that were written before the error are listed.
fn report_failed_scan(
    mut err: anyhow::Error,
    spec: AbortReportSpec<'_, '_>,
    region_log: &RegionLog,
    interrupt: &scan::Interrupt,
) -> Result<anyhow::Error> {
    let failed = err.downcast_mut::<scan::FailedScan>();
    let Some(mut report) = failed.and_then(scan::FailedScan::take_report) else {
        write_abort_partial_report(spec)?;
        return Ok(err);
    };
    let mut warnings = spec.warnings;
    warnings.extend(read_aborted_warning(spec.args, spec.unreadable_regions));
    refresh_unreadable_regions(&mut report, region_log, &mut warnings);
    finish_scan_report(
        report,
        spec.args,
        spec.volume_rows,
        spec.regions,
        warnings,
        interrupt,
    )?;
    Ok(err)
}

fn write_abort_partial_report(spec: AbortReportSpec<'_, '_>) -> Result<()> {
    let AbortReportSpec {
        input,
        opts,
        ctx,
        args,
        mut warnings,
        volume_rows,
        regions,
        unreadable_regions,
    } = spec;
    // `abort` intentionally returns exit 1, but the run must still leave a
    // schema-valid partial report when unreadable bytes were the reason it
    // stopped.
    let Some(aborted) = read_aborted_warning(args, unreadable_regions) else {
        return Ok(());
    };
    warnings.push(aborted);
    let mut partial = scan::partial_report(input, opts, ctx, warnings);
    partial.volumes = volume_rows;
    partial.regions = regions;
    write_reports(&partial, args)?;
    // D-297: `--json` gets the partial report's lines too, as it gets the
    // final report's, so an aborted run still prints its summary line.
    if args.json {
        for line in report::ndjson_lines(&partial) {
            ui::out_json(&line);
        }
    }
    Ok(())
}

fn finish_scan_report(
    mut report: scan::ScanReport,
    args: &ScanArgs,
    volume_rows: Vec<VolumeSummary>,
    regions: Vec<crate::fs::Region>,
    warnings: Vec<Warning>,
    interrupt: &scan::Interrupt,
) -> Result<i32> {
    // A-07: every detected volume and region, with whether this run read it.
    report.volumes = volume_rows;
    report.regions = regions;
    report.warnings.extend(warnings);
    scan::announce_remaining_findings(&report);
    for warning in &report.warnings {
        if warning.is_info() {
            ui::info(format_args!("note[{}]: {}", warning.code, warning.message));
        } else {
            ui::warn(format_args!(
                "warning[{}]: {}",
                warning.code, warning.message
            ));
        }
    }
    scan::print_results(&report);
    write_reports(&report, args)?;
    if args.json {
        for line in report::ndjson_lines(&report) {
            ui::out_json(&line);
        }
    }
    scan::print_footer(&report);
    let incomplete = report.warnings.iter().any(super::scan::Warning::incomplete);
    Ok(scan_exit_code(report.interrupted, incomplete, interrupt))
}

/// Exit status once the report is on disk (A-07, H-28, H-60/Q24).
///
/// `interrupt.forced()` is read here, after the report was written, and not at
/// the post-scan sample that only decides whether the optional passes run
/// (D-123). A second SIGINT that lands during `--free-stream`, `--metadata`,
/// the summary or the report write used to be missed by that single early
/// sample, so two signals gave 4 or 130 depending on their timing.
///
/// Precedence: a second signal (130, the output temps and the report are
/// already settled, so there is no further stage to skip) beats SIGINT
/// (H-28, 4), which beats the generic incomplete exit (3, evidence left
/// unscanned).
fn scan_exit_code(interrupted: bool, incomplete: bool, interrupt: &scan::Interrupt) -> i32 {
    if interrupt.forced() {
        130
    } else if interrupted {
        4
    } else if incomplete {
        3
    } else {
        0
    }
}

/// H-27: run the unchanged scan pipeline over one volume's free-space stream.
/// The logical source is a read-only adapter; coordinate translation happens
/// when the results are merged back into the physical report.
fn run_free_stream_pass<'a>(
    physical: &'a dyn crate::io::ImageSource,
    volume: &FsInfo,
    base_opts: &ScanOptions,
    ctx: &ScanContext,
    interrupt: scan::Interrupt,
    temp_dir: &'a Path,
    output_budget: u64,
) -> Result<(FreeStreamSource<'a>, Option<ScanReport>)> {
    let stream = FreeStreamSource::new(physical, &volume.free_extents);
    if stream.is_empty() {
        return Ok((stream, None));
    }
    // The nested scan writes into a scratch directory with logical offsets;
    // its files are announced when they are merged into the real output.
    let _mute = ui::mute_findings();
    let mut opts = base_opts.clone();
    opts.mode = ScanMode::Raw;
    opts.free_stream = false;
    // D-160: the nested scan may only spend what the normal pass left of
    // `--max-output` (0 still means unlimited here: the caller never passes
    // an exhausted budget). Its manifest is never wanted: the real one is
    // rewritten after the merge.
    opts.max_output = output_budget;
    opts.manifest = false;
    // D-160: fragment joining and both reassembly stages need a volume's
    // cluster geometry, and the stream has none. Left on, each reported
    // itself skipped although the normal pass had run it.
    opts.fragment_recovery = false;
    opts.image_reassembly = false;
    opts.index_reassembly = false;
    let unreadable: RegionLog = Arc::new(Mutex::new(Vec::new()));
    let input = scan::ScanInput {
        source: &stream,
        image: "free-stream",
        image_identity: None,
        image_len: stream.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: temp_dir,
        unreadable_regions: &unreadable,
        skip_unreadable: false,
        interrupt: Some(interrupt),
    };
    // The nested scan reads a logical stream, not the image a session
    // describes, so it never saves or resumes one.
    let nested_ctx = ScanContext {
        session: crate::session::SessionSpec::default(),
        ..ctx.clone()
    };
    let report = scan::run_scan(&input, &opts, &nested_ctx)
        .context("the free-space stream pass failed; nothing it found is kept")?;
    Ok((stream, Some(report)))
}

/// H-27: rewrite one free-stream result in physical image coordinates and
/// return its physical start offset.
fn relocate_free_stream_file(
    file: &mut scan::CarvedFile,
    stream: &FreeStreamSource<'_>,
    volume: &FsInfo,
    mode: ScanMode,
) -> u64 {
    let physical_offset = stream.map_offset(file.offset).unwrap_or(file.offset);
    let physical_fragments: Vec<Extent> =
        if file.source == scan::file_source::JOINED && !file.fragments.is_empty() {
            file.fragments
                .iter()
                .flat_map(|fragment| {
                    stream
                        .physical_ranges(fragment.offset, fragment.len)
                        .into_iter()
                })
                .collect()
        } else {
            stream.physical_ranges(file.offset, file.carved_size.max(1))
        };
    file.fragments = physical_fragments
        .into_iter()
        .map(|extent| Fragment {
            offset: extent.offset,
            len: extent.len,
        })
        .collect();
    file.offset = physical_offset;
    file.source = scan::file_source::FREE_STREAM.to_string();
    let (lba, cluster, partition_index) = free_stream_allocation_metadata(physical_offset, volume);
    file.lba = lba;
    file.cluster = cluster;
    file.allocated = match mode {
        ScanMode::Allocated => Some(true),
        _ => Some(false),
    };
    file.partition_index = partition_index;
    physical_offset
}

/// H-27: add the free-stream pass's counters to the physical report.
fn add_free_stream_stats(
    report: &mut ScanReport,
    stream_report: &ScanReport,
    added: usize,
    duplicates: usize,
    copied_bytes: u64,
) {
    // D-167: the free stream re-reads clusters the volume pass already
    // covered, so `bytes_scanned` keeps counting image bytes once and still
    // equals the sum of the scanned regions.
    report.duration_ms = report.duration_ms.saturating_add(stream_report.duration_ms);
    report.stats.candidates = report
        .stats
        .candidates
        .saturating_add(stream_report.stats.candidates);
    report.stats.carved = report.stats.carved.saturating_add(added);
    report.stats.duplicate_hashes = report
        .stats
        .duplicate_hashes
        .saturating_add(duplicates + usize::from(stream_report.stats.duplicate_hashes > 0));
    report.stats.bytes_written = report.stats.bytes_written.saturating_add(copied_bytes);
    report.stats.truncated = report
        .stats
        .truncated
        .saturating_add(stream_report.stats.truncated);
    report.stats.repaired = report
        .stats
        .repaired
        .saturating_add(stream_report.stats.repaired);
}

/// D-802: the number for the next file. A file that was not written keeps its
/// number, so this is not the count plus one.
fn next_seq(files: &[scan::CarvedFile]) -> u64 {
    files
        .iter()
        .map(|file| file.seq)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

/// H-27: translate the free-stream report into physical image coordinates and
/// merge it into the physical report. Results already produced by the normal
/// pass are removed by SHA-256, not by name or offset.
fn merge_free_stream_report(
    report: &mut ScanReport,
    mut stream_report: ScanReport,
    stream: &FreeStreamSource<'_>,
    spec: &FreeStreamRunSpec<'_>,
    temp_dir: &Path,
    tally: &mut FreeStreamTally,
) {
    use std::collections::HashSet;

    let (volume, mode, out_dir) = (spec.volume, spec.mode, spec.out_dir);
    // D-160: the merge is the last guard on `--max-output`. Bytes the normal
    // pass wrote count first; a result that would cross the limit stays in
    // the scratch directory, which is removed with everything left in it.
    let output_limit = if spec.opts.max_output == 0 {
        u64::MAX
    } else {
        spec.opts.max_output
    };
    let written_before = report.stats.bytes_written;
    let mut skipped_output = 0usize;
    let mut known = report
        .files
        .iter()
        .map(|file| file.sha256.clone())
        .collect::<HashSet<_>>();
    let mut seq = next_seq(&report.files);
    let mut added = 0usize;
    let mut duplicates = 0usize;
    let mut copied_bytes = 0u64;
    let mut failure = None;
    let mut folder = out_dir.to_path_buf();

    for mut file in std::mem::take(&mut stream_report.files) {
        if !known.insert(file.sha256.clone()) {
            duplicates += 1;
            continue;
        }
        if written_before
            .saturating_add(copied_bytes)
            .saturating_add(file.size)
            > output_limit
        {
            skipped_output += 1;
            continue;
        }
        // The temporary output was named from the logical free-stream offset;
        // preserve that name for the source path while reporting physical
        // coordinates to the examiner.
        let stream_name = file.path.clone();
        let physical_offset = relocate_free_stream_file(&mut file, stream, volume, mode);

        let filename = format!(
            "{}{seq:05}_{}_{physical_offset:016x}.{}",
            scan::volume_folder(spec.volumes, physical_offset),
            file.file_type.ext(),
            file.file_type.ext()
        );
        // D-160: the scratch directory lives inside the output directory, so
        // the finished file is renamed into place like every other result
        // (no second copy, no write through an entry planted at the name).
        let src = temp_dir.join(&stream_name);
        let dst = out_dir.join(&filename);
        folder = dst.parent().unwrap_or(out_dir).to_path_buf();
        let placed = crate::util::create_dir_beneath(out_dir, &folder)
            .map_err(anyhow::Error::from)
            .and_then(|()| crate::util::publish_file(&src, &dst));
        if let Err(error) = placed {
            // D-805: as in the scan's write stage (H-57), the files in place
            // are reported.
            failure = Some(format!(
                "cannot move free-stream result '{stream_name}' to '{filename}': {error:#}"
            ));
            break;
        }
        copied_bytes = copied_bytes.saturating_add(file.size);
        file.path = filename;
        file.seq = seq;
        report.files.push(file);
        added += 1;
        seq += 1;
    }

    add_free_stream_stats(report, &stream_report, added, duplicates, copied_bytes);
    if added > 0 && !matches!(spec.opts.sync, scan::SyncMode::None) {
        // All files of one volume share one folder.
        if let Err(error) = crate::util::sync_directory(&folder) {
            failure = Some(format!(
                "cannot flush output directory '{}': {error:#}",
                folder.display()
            ));
        }
    }
    if let Some(message) = failure {
        let failed = Warning::new("OUTPUT_WRITE_FAILED", message);
        report.warnings.push(failed);
    }
    // D-160: the nested scan's own limit warning names only the budget it was
    // handed; replace it with one that names the real `--max-output`.
    let mut limit_reached = skipped_output > 0;
    let place = match volume.partition_index {
        Some(index) if spec.volumes.len() > 1 => format!(" of partition {index}"),
        _ => String::new(),
    };
    for mut warning in stream_report.warnings {
        if warning.code == "OUTPUT_LIMIT" {
            limit_reached = true;
            continue;
        }
        // D-833: the nested scan counts bytes of the stream, not of the image.
        warning.offset = warning
            .offset
            .map(|offset| stream.map_offset(offset).unwrap_or(offset));
        let names_places = ["offset", "at byte"]
            .iter()
            .any(|word| warning.message.contains(word));
        let counted = if names_places {
            ", whose offsets count free bytes only"
        } else {
            ""
        };
        warning.message = format!(
            "in the free-space stream{place}{counted}: {}",
            warning.message
        );
        report.warnings.push(warning);
    }
    if limit_reached {
        report.warnings.push(Warning::new(
            "OUTPUT_LIMIT",
            format!(
                "--max-output {} reached during the free-space stream pass{place} after {} byte(s); \
                 free-space results past the limit were not written",
                human_size(output_limit),
                written_before.saturating_add(copied_bytes)
            ),
        ));
    }
    report.internal_errors.extend(stream_report.internal_errors);
    report.nondeterministic_stop |= stream_report.nondeterministic_stop;
    report.interrupted |= stream_report.interrupted;
    tally.volumes += 1;
    tally.added += added;
    tally.duplicates += duplicates;
}

/// The one note about the free-space stream pass, and the manifest once more:
/// the normal pass wrote SHA256SUMS before the files of this one existed
/// (D-160).
fn finish_free_stream_pass(
    report: &mut ScanReport,
    opts: &ScanOptions,
    out_dir: &Path,
    tally: &FreeStreamTally,
) {
    if tally.volumes == 0 {
        return;
    }
    let over = if tally.volumes > 1 {
        format!(" over {} volumes", tally.volumes)
    } else {
        String::new()
    };
    report.warnings.push(Warning::new(
        "FREE_STREAM",
        format!(
            "free-space stream pass{over} added {} file(s) and suppressed {} duplicate(s)",
            tally.added, tally.duplicates
        ),
    ));
    if opts.manifest {
        if let Err(error) = scan::write_manifest_with_sync(out_dir, &report.files, opts.sync) {
            report.warnings.push(Warning::new(
                "OUTPUT_WRITE_FAILED",
                format!("cannot write SHA256SUMS: {error:#}"),
            ));
        }
    }
}

fn free_stream_allocation_metadata(
    offset: u64,
    volume: &FsInfo,
) -> (u64, Option<u64>, Option<usize>) {
    let lba = offset / u64::from(volume.bytes_per_sector.max(1));
    let cluster = offset.checked_sub(volume.data_start).and_then(|rel| {
        if volume.cluster_size == 0 || rel % volume.cluster_size != 0 {
            return None;
        }
        let index = rel / volume.cluster_size;
        Some(index.saturating_add(volume.kind.first_cluster_number()))
    });
    (lba, cluster, volume.partition_index)
}

/// H-28/H-29: attach additive metadata fields to matching rows and append new
/// metadata-only rows. Existing rows and their output order are never changed.
fn merge_metadata_report(
    report: &mut ScanReport,
    results: Vec<MetadataResult>,
    stats: MetadataPassStats,
    warnings: Vec<Warning>,
) {
    let mut added_bytes = 0u64;
    for result in results {
        // D-151, D-825: a new row that starts where another one does is
        // cross-referenced from it; neither row nor file is changed otherwise.
        if let Some(related) = result.related {
            if let Some(row) = report.files.get_mut(related.index()) {
                row.metadata_notes
                    .get_or_insert_with(Vec::new)
                    .push(related.back_note(result.file.seq));
            }
        }
        match result
            .attach_to
            .and_then(|index| report.files.get_mut(index))
        {
            Some(row) => {
                row.original_name = result.file.original_name;
                row.mtime = result.file.mtime;
                row.contiguous_assumed = result.file.contiguous_assumed;
                row.overwritten_clusters = result.file.overwritten_clusters;
                // The notes that name other rows stay when the entry that
                // describes this one brings its own.
                let mut notes = result.file.metadata_notes.unwrap_or_default();
                notes.extend(
                    row.metadata_notes
                        .take()
                        .into_iter()
                        .flatten()
                        .filter(|note| {
                            note.starts_with("extended_by_seq_")
                                || note.starts_with("differs_from_seq_")
                        }),
                );
                row.metadata_notes = Some(notes);
                row.sparse_bytes = result.file.sparse_bytes;
                row.notes.extend(result.file.notes);
                row.validation_checks.extend(result.file.validation_checks);
            }
            None => {
                added_bytes = added_bytes.saturating_add(result.file.carved_size);
                report.files.push(result.file);
            }
        }
    }
    // D-290: a Ctrl-C that stopped the metadata pass makes the run
    // interrupted, as one that stopped the scan does.
    report.interrupted |= stats.interrupted;
    // D-745 (review N22): a stop at the time budget is a wall-clock stop,
    // marked as one, as it is when it ends the scan itself.
    report.nondeterministic_stop |= stats.time_limited;
    report.stats.candidates = report.stats.candidates.saturating_add(stats.candidates);
    report.stats.carved = report.stats.carved.saturating_add(stats.added);
    report.stats.bytes_written = report.stats.bytes_written.saturating_add(added_bytes);
    report.warnings.extend(warnings);
    let mft = if stats.mft_scanned == 0 && stats.mft_skipped == 0 && stats.mft_unscanned == 0 {
        String::new()
    } else {
        format!(
            "; NTFS $MFT records: {} scanned, {} skipped, {} unscanned",
            stats.mft_scanned, stats.mft_skipped, stats.mft_unscanned
        )
    };
    let limited = if stats.clipped == 0 && stats.extended == 0 {
        String::new()
    } else {
        format!(
            "; {} file(s) clipped by a size or memory limit, {} extend a carved prefix",
            stats.clipped, stats.extended
        )
    };
    let differing = if stats.differing == 0 {
        String::new()
    } else {
        format!(
            "; {} added file(s) start where another row starts and hold other bytes",
            stats.differing
        )
    };
    let orphans = if stats.orphans.searched_bytes == 0 {
        String::new()
    } else {
        format!(
            "; {} old record(s) in {} of free space, {} file(s) taken from them and {} left out \
             because their clusters no longer hold the whole file",
            stats.orphans.records,
            human_size(stats.orphans.searched_bytes),
            stats.orphans.files,
            stats.orphans.left_out
        )
    };
    let failed = if stats.parse_failed == 0 {
        String::new()
    } else {
        format!("; {} could not be analysed", stats.parse_failed)
    };
    report.warnings.push(Warning::new(
        "METADATA",
        format!(
            "deleted-metadata pass examined {} candidate(s), added {} file(s), \
             annotated {} existing row(s) and suppressed {} duplicate(s)\
             {}{failed}{limited}{differing}{mft}{orphans}",
            stats.candidates, stats.added, stats.attached, stats.duplicates, stats.lost
        ),
    ));
}

/// What the free-space stream pass did over all volumes.
#[derive(Default)]
struct FreeStreamTally {
    volumes: usize,
    added: usize,
    duplicates: usize,
}

struct FreeStreamRunSpec<'a> {
    physical: &'a dyn crate::io::ImageSource,
    volume: &'a FsInfo,
    /// Every selected volume, for the folder of an output.
    volumes: &'a [FsInfo],
    opts: &'a ScanOptions,
    ctx: &'a ScanContext,
    mode: ScanMode,
    out_dir: &'a Path,
}

/// D-160: what is left of `--max-output` for the free-space stream pass: 0 is
/// no limit, `None` a limit that is used up. The nested scan must not get 0
/// then.
fn free_stream_output_budget(report: &ScanReport, opts: &ScanOptions) -> Option<u64> {
    if opts.max_output == 0 {
        return Some(0);
    }
    let left = opts.max_output.saturating_sub(report.stats.bytes_written);
    (left > 0).then_some(left)
}

/// Read one volume's free space as one stream and add what it holds.
fn apply_free_stream_pass(
    report: &mut ScanReport,
    spec: &FreeStreamRunSpec<'_>,
    output_budget: u64,
    interrupt: scan::Interrupt,
    tally: &mut FreeStreamTally,
) -> Result<()> {
    // D-160: the scratch directory is a private (0700) hidden directory inside
    // the output directory, not the system temp directory: its bytes then
    // count where the examiner chose to write, never land on another disk
    // (which may be the evidence disk), and the results can be renamed into
    // place. It is removed with anything left in it when this returns.
    // D-237: owner-only like every directory a run creates (D-196); tempfile
    // otherwise asks for 0o777 and leaves the umask to narrow it.
    let mut builder = tempfile::Builder::new();
    builder.prefix(".lazare-free-stream-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(
            crate::util::OUTPUT_DIR_MODE,
        ));
    }
    let temp = builder.tempdir_in(spec.out_dir).with_context(|| {
        format!(
            "cannot create the free-stream work directory in '{}'",
            spec.out_dir.display()
        )
    })?;
    let (stream, stream_report) = run_free_stream_pass(
        spec.physical,
        spec.volume,
        spec.opts,
        spec.ctx,
        interrupt,
        temp.path(),
        output_budget,
    )?;
    if let Some(stream_report) = stream_report {
        merge_free_stream_report(report, stream_report, &stream, spec, temp.path(), tally);
    }
    Ok(())
}

/// H-43/D-193: reads after the scan's own snapshot (output writing, the
/// free-stream and metadata passes) can discover unreadable regions; report
/// them and keep the exit code honest.
fn refresh_unreadable_regions(
    report: &mut ScanReport,
    regions: &crate::io::RegionLog,
    warnings: &mut Vec<Warning>,
) {
    let refreshed: Vec<UnreadableRegion> = match regions.lock() {
        Ok(regions) => regions.clone(),
        Err(_) => Vec::new(),
    };
    report.unreadable_regions = refreshed.clone();
    warnings.retain(|warning| warning.code != "UNREADABLE_REGION");
    if let Some(warning) = unreadable_warning(&refreshed) {
        warnings.push(warning);
    }
}

fn apply_metadata_pass(
    report: &mut ScanReport,
    source: &dyn crate::io::ImageSource,
    volumes: &[FsInfo],
    opts: &ScanOptions,
    out_dir: &Path,
    reads: crate::fs::MetadataReads<'_>,
    interrupt: &scan::Interrupt,
) -> Result<()> {
    if volumes.is_empty() {
        bail!("--recover metadata requires at least one selected volume");
    }
    let start_seq = next_seq(&report.files);
    let mut known = report
        .files
        .iter()
        .map(|file| file.sha256.clone())
        .collect::<std::collections::HashSet<_>>();
    let initial_output_bytes = report.stats.bytes_written;
    let (results, stats, metadata_warnings) = scan::run_metadata_pass(scan::MetadataPassSpec {
        source,
        volumes,
        existing: &report.files,
        opts,
        out_dir,
        start_seq,
        known: &mut known,
        initial_output_bytes,
        reads,
        interrupt: Some(interrupt),
    });
    merge_metadata_report(report, results, stats, metadata_warnings);
    if opts.manifest {
        // H-57: the metadata pass can add files after the scan's manifest; a
        // manifest failure must not discard the report index.
        if let Err(error) = scan::write_manifest_with_sync(out_dir, &report.files, opts.sync) {
            report.warnings.push(Warning::new(
                "OUTPUT_WRITE_FAILED",
                format!("cannot write SHA256SUMS: {error:#}"),
            ));
        }
    }
    Ok(())
}

/// H-55: container limits plus SIGINT / `--time-budget` polling for the open
/// phase. Returns the options and the instant the budget started.
fn scan_open_options(
    args: &ScanArgs,
    interrupt: &scan::Interrupt,
) -> (OpenOptions, std::time::Instant) {
    let open_started = std::time::Instant::now();
    let open_deadline = (args.time_budget > 0)
        .then(|| open_started + std::time::Duration::from_secs(args.time_budget));
    let open_interrupt = interrupt.clone();
    let options = OpenOptions {
        allow_external_extents: args.source.allow_external_extents,
        on_read_error: args.on_read_error,
        max_stdin_bytes: args.source.max_stdin_bytes,
        spool_dir: args.source.spool_dir.clone(),
        vhd_sector_bitmap: args.source.vhd_sector_bitmap,
        container: ContainerLimits {
            max_sections: args.container.max_container_sections,
            max_bytes: args.max_memory,
            stop: Some(Box::new(move || {
                open_interrupt.requested()
                    || open_deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline)
            })),
        },
    };
    (options, open_started)
}

/// L8/D-125: a stop that ends the open phase (a large E01 parse) has scanned
/// nothing and has no report to write, so it exits with the stop's own status
/// instead of the generic runtime error (1): 130 after a second SIGINT, 4
/// after one, 3 when `--time-budget` expired (opening counts against it).
fn open_stopped_outcome(interrupt: &scan::Interrupt, time_budget: u64) -> (i32, String) {
    if interrupt.forced() {
        (
            130,
            "interrupted twice while opening the image; nothing was scanned and no report \
             was written"
                .to_string(),
        )
    } else if interrupt.requested() {
        (
            4,
            "interrupted while opening the image; nothing was scanned and no report was written"
                .to_string(),
        )
    } else {
        (
            3,
            format!(
                "warning[TIME_LIMIT]: --time-budget of {time_budget} s expired while opening \
                 the image (opening counts against it); nothing was scanned and no report \
                 was written"
            ),
        )
    }
}

/// How opening the scan image ended: ready, or ended by a stop (L8, D-125).
enum Opening {
    Ready(OpenedImage),
    /// The exit status of the stop; its message is already on stderr.
    Stopped(i32),
}

/// Opens the scan image. A stop that lands while it opens is not an error: it
/// reports itself and returns the exit status for `scan` to end with.
fn open_scan_image(
    args: &ScanArgs,
    options: &OpenOptions,
    interrupt: &scan::Interrupt,
) -> Result<Opening> {
    match open_image_with_options(&args.image, args.source.input_format, options) {
        Ok(image) => Ok(Opening::Ready(image)),
        Err(error) if error.downcast_ref::<crate::image::OpenStopped>().is_some() => {
            let (code, message) = open_stopped_outcome(interrupt, args.time_budget);
            ui::warn(format_args!("{message}"));
            Ok(Opening::Stopped(code))
        }
        Err(error) => Err(error),
    }
}

/// The source hash for `--hash-image`, or the exit code when the run stopped.
enum Hashed {
    Done(Option<String>),
    Stopped(i32),
}

/// D-204: hashes the source for `--hash-image`. An interrupt or an expired
/// `--time-budget` ends the hash and the run, as it would end opening the
/// image.
fn hash_scan_source(
    args: &ScanArgs,
    source: &dyn crate::io::ImageSource,
    interrupt: &scan::Interrupt,
    open_started: std::time::Instant,
) -> Result<Hashed> {
    if !args.hash_image {
        return Ok(Hashed::Done(None));
    }
    ui::info(format_args!("hashing source image (SHA-256)..."));
    let budget = std::time::Duration::from_secs(args.time_budget);
    let stopped =
        || interrupt.requested() || (args.time_budget > 0 && open_started.elapsed() > budget);
    let Some(digest) = crate::io::sha256_source_until(source, &stopped)? else {
        let (code, message) = open_stopped_outcome(interrupt, args.time_budget);
        ui::warn(format_args!("{}", message.replace("opening", "hashing")));
        return Ok(Hashed::Stopped(code));
    };
    Ok(Hashed::Done(Some(digest)))
}

/// The passes after the scan that were asked for and can run on `volumes`, as
/// (free-stream, metadata). D-255: one that cannot run is refused before the
/// scan writes anything, not after it. D-806: one from the config file, which
/// serves every image of a case, is left out with a warning instead.
fn runnable_post_passes(
    args: &ScanArgs,
    volumes: &[FsInfo],
    warnings: &mut Vec<Warning>,
) -> Result<(bool, bool)> {
    let mut runnable = |method: &str, fits: bool, needs: &str, code: &str| {
        if fits {
            return Ok(true);
        }
        if !args.recover_from_config {
            bail!("--recover {method} requires {needs}");
        }
        warnings.push(Warning::new(
            code,
            format!("--recover {method} from the config file did not run: it requires {needs}"),
        ));
        Ok(false)
    };
    let free_stream = args.free_stream
        && runnable(
            "free-stream",
            !volumes.is_empty(),
            "at least one selected volume",
            "FREE_STREAM_SKIPPED",
        )?;
    let asked = [
        RecoverMethod::Metadata,
        RecoverMethod::NtfsHistory,
        RecoverMethod::Orphans,
    ]
    .into_iter()
    .find(|method| args.recover.contains(method));
    let metadata = args.metadata
        && runnable(
            asked.map_or("metadata", RecoverMethod::name),
            !volumes.is_empty(),
            "at least one selected volume",
            "METADATA_SKIPPED",
        )?;
    Ok((free_stream, metadata))
}

/// The optional passes that follow the scan and add to its report.
struct PostPasses<'a> {
    free_stream: bool,
    metadata: bool,
    args: &'a ScanArgs,
    image: &'a OpenedImage,
    volumes: &'a [FsInfo],
    ctx: &'a ScanContext,
    interrupt: &'a scan::Interrupt,
    open_started: std::time::Instant,
}

impl PostPasses<'_> {
    /// D-833: one stream per selected volume, because no file continues in
    /// another volume. What an earlier volume gave stays when a later one
    /// fails.
    fn run_free_stream(&self, report: &mut ScanReport, opts: &mut ScanOptions) -> Result<()> {
        let mut tally = FreeStreamTally::default();
        let mut done = Ok(());
        for (index, volume) in self.volumes.iter().enumerate() {
            let Some(output_budget) = free_stream_output_budget(report, opts) else {
                let which = if self.volumes.len() > 1 {
                    let left = self.volumes.len() - index;
                    format!(" on {left} of {} volumes", self.volumes.len())
                } else {
                    String::new()
                };
                report.warnings.push(Warning::new(
                    "OUTPUT_LIMIT",
                    format!(
                        "--max-output {} reached before the free-space stream pass; \
                         the pass was not run{which}",
                        human_size(opts.max_output)
                    ),
                ));
                break;
            };
            // D-254: each post-pass gets what is left of --time-budget now,
            // not what was left when the scan started.
            remaining_time_budget(opts, self.args.time_budget, self.open_started);
            let spec = FreeStreamRunSpec {
                physical: self.image.source.as_ref(),
                volume,
                volumes: self.volumes,
                opts,
                ctx: self.ctx,
                mode: self.args.mode,
                out_dir: &self.args.output,
            };
            let interrupt = self.interrupt.clone();
            done = apply_free_stream_pass(report, &spec, output_budget, interrupt, &mut tally);
            if done.is_err() || report.interrupted {
                break;
            }
        }
        finish_free_stream_pass(report, opts, &self.args.output, &tally);
        done
    }

    fn run(&self, report: &mut ScanReport, opts: &mut ScanOptions) -> Result<()> {
        // H-60/Q24: after a second SIGINT the main thread only finishes the
        // report and cleanup. Optional post-passes would delay that exit. This
        // sample only gates those passes; the exit status re-reads the latch
        // after the report is written (D-123).
        if self.interrupt.forced() {
            return Ok(());
        }
        let source = self.image.source.as_ref();
        if self.free_stream {
            self.run_free_stream(report, opts)?;
        }
        if self.metadata {
            remaining_time_budget(opts, self.args.time_budget, self.open_started);
            apply_metadata_pass(
                report,
                source,
                self.volumes,
                opts,
                &self.args.output,
                crate::fs::MetadataReads {
                    regions: Some(&self.image.unreadable_regions),
                    on_read_error: self.args.on_read_error,
                    ..crate::fs::MetadataReads::default()
                },
                self.interrupt,
            )?;
        }
        Ok(())
    }
}

fn scan(args: ScanArgs) -> Result<i32> {
    ui::banner();
    let interrupt = scan::install_interrupt_handler()?;
    let (options, open_started) = scan_open_options(&args, &interrupt);
    let image = match open_scan_image(&args, &options, &interrupt)? {
        Opening::Ready(image) => image,
        Opening::Stopped(code) => return Ok(code),
    };
    refuse_scan_outputs_over_backing_files(&args, &image)?;
    ui::release_log()?;
    let len = image.len;
    let source = image.source.as_ref();
    let mut selection = select_scan_regions(&args, source, len)?;
    announce_scan(&args, &image, &selection.volumes);

    let image_mtime = image
        .identity
        .as_ref()
        .and_then(super::image::SourceIdentity::initial_mtime);
    let image_sha256 = match hash_scan_source(&args, source, &interrupt, open_started)? {
        Hashed::Done(digest) => digest,
        Hashed::Stopped(code) => return Ok(code),
    };

    let input_format = image.format.as_str().to_string();
    let input_physical_size = image
        .identity
        .as_ref()
        .map_or(len, crate::io::SourceIdentity::initial_size);
    let (mut opts, ctx) = build_scan_options(
        &args,
        !args.no_gaps,
        image_sha256,
        image_mtime,
        input_format,
        input_physical_size,
    );
    // H-55: opening counts against --time-budget; a scan that starts after the
    // deadline stops on its first check instead of inheriting a fresh budget.
    remaining_time_budget(&mut opts, args.time_budget, open_started);
    let (free_stream, metadata) =
        runnable_post_passes(&args, &selection.volumes, &mut selection.warnings)?;
    let input = scan::ScanInput {
        source,
        image: &image.display,
        image_identity: image.identity.as_ref(),
        image_len: len,
        volumes: &selection.volumes,
        extra_extents: &selection.extra,
        out_dir: &args.output,
        unreadable_regions: &image.unreadable_regions,
        skip_unreadable: args.on_read_error == OnReadError::Skip,
        interrupt: Some(interrupt.clone()),
    };
    let run_result = scan::run_scan(&input, &opts, &ctx);
    let unreadable_regions: Vec<UnreadableRegion> = match image.unreadable_regions.lock() {
        Ok(regions) => regions.clone(),
        Err(_) => Vec::new(),
    };
    let mut warnings = selection.warnings;
    for notice in &image.warnings {
        warnings.push(Warning::new(&notice.code, notice.message.clone()));
    }
    if let Some(warning) = unreadable_warning(&unreadable_regions) {
        warnings.push(warning);
    }

    let report = match run_result {
        Ok(report) => report,
        Err(err) => {
            let spec = AbortReportSpec {
                input: &input,
                opts: &opts,
                ctx: &ctx,
                args: &args,
                warnings,
                volume_rows: selection.volume_rows,
                regions: selection.regions,
                unreadable_regions: &unreadable_regions,
            };
            let log = &image.unreadable_regions;
            return Err(report_failed_scan(err, spec, log, &interrupt)?);
        }
    };
    let mut report = report;
    let passes = PostPasses {
        free_stream,
        metadata,
        args: &args,
        image: &image,
        volumes: &selection.volumes,
        ctx: &ctx,
        interrupt: &interrupt,
        open_started,
    };
    let done = passes.run(&mut report, &mut opts);
    if let Err(error) = &done {
        // D-805: the files of the scan itself are in place and stay listed.
        report.note_failure(error);
    }
    // D-193 (B8): output writing and both post-passes read the image again,
    // so take the region log once more after the last of them.
    refresh_unreadable_regions(&mut report, &image.unreadable_regions, &mut warnings);
    let code = finish_scan_report(
        report,
        &args,
        selection.volume_rows,
        selection.regions,
        warnings,
        &interrupt,
    )?;
    done.map(|()| code)
}

/// D-292: one command-line argument as report text. A valid UTF-8 argument
/// is kept as typed; elsewhere each byte that is not UTF-8 becomes `\xNN` on
/// Unix, and an unpaired UTF-16 unit becomes U+FFFD on Windows, so a file
/// name that is not UTF-8 no longer panics the scan.
fn argv_text(arg: &std::ffi::OsStr) -> String {
    if let Some(text) = arg.to_str() {
        return text.to_owned();
    }
    #[cfg(unix)]
    {
        use std::fmt::Write as _;
        use std::os::unix::ffi::OsStrExt;
        let mut out = String::new();
        for chunk in arg.as_bytes().utf8_chunks() {
            out.push_str(chunk.valid());
            for byte in chunk.invalid() {
                let _ = write!(out, "\\x{byte:02x}");
            }
        }
        out
    }
    #[cfg(not(unix))]
    {
        arg.to_string_lossy().into_owned()
    }
}

/// What is left of `--time-budget`, counted from the start of opening. An
/// expired budget becomes 1 ns, so the next pass stops on its first check
/// instead of reading 0 as no limit.
fn remaining_time_budget(
    opts: &mut ScanOptions,
    time_budget_secs: u64,
    open_started: std::time::Instant,
) {
    if time_budget_secs > 0 {
        let total = std::time::Duration::from_secs(time_budget_secs);
        let remaining = total.saturating_sub(open_started.elapsed());
        opts.time_budget = if remaining.is_zero() {
            std::time::Duration::from_nanos(1)
        } else {
            remaining
        };
    }
}

#[cfg(test)]
mod exit_code_tests {
    use super::*;

    /// D-254 (tested by D-304): a post-pass gets what is left of
    /// `--time-budget` when it starts; a spent budget is 1 ns, never 0, which
    /// would mean no limit.
    #[test]
    fn d254_each_post_pass_gets_what_is_left_of_the_time_budget() {
        use std::time::{Duration, Instant};
        // A clock that cannot go back five seconds has nothing to test.
        let Some(opened) = Instant::now().checked_sub(Duration::from_secs(5)) else {
            return;
        };
        let mut opts = ScanOptions {
            time_budget: Duration::from_secs(10),
            ..ScanOptions::default()
        };
        remaining_time_budget(&mut opts, 10, opened);
        assert!(opts.time_budget <= Duration::from_secs(5));
        assert!(opts.time_budget > Duration::from_secs(4));
        remaining_time_budget(&mut opts, 2, opened);
        assert_eq!(opts.time_budget, Duration::from_nanos(1));
        opts.time_budget = Duration::ZERO;
        remaining_time_budget(&mut opts, 0, opened);
        assert_eq!(opts.time_budget, Duration::ZERO);
    }

    #[test]
    fn d293_only_the_next_segment_name_is_refused() {
        use crate::io::InputFormat;
        let ewf = [PathBuf::from("/x/disk.E01"), PathBuf::from("/x/disk.E02")];
        assert!(extends_segment_set(InputFormat::E01, &ewf, "E03"));
        assert!(extends_segment_set(InputFormat::E01, &ewf, "e03"));
        for ext in ["E05", "csv", "json", "E01"] {
            assert!(!extends_segment_set(InputFormat::E01, &ewf, ext), "{ext}");
        }
        let last = [PathBuf::from("/x/disk.E99")];
        assert!(extends_segment_set(InputFormat::E01, &last, "EAA"));
        let split = [PathBuf::from("/x/t.002"), PathBuf::from("/x/t.003")];
        assert!(extends_segment_set(InputFormat::Split, &split, "004"));
        assert!(extends_segment_set(InputFormat::Split, &split, "001"));
        assert!(!extends_segment_set(InputFormat::Split, &split, "009"));
        assert!(!extends_segment_set(InputFormat::Split, &split, "json"));
        assert!(!extends_segment_set(InputFormat::Raw, &split, "004"));
    }

    #[cfg(unix)]
    #[test]
    fn d292_argv_that_is_not_utf8_is_escaped() {
        use std::os::unix::ffi::OsStrExt;
        let arg = std::ffi::OsStr::from_bytes(b"r\xff.json");
        assert_eq!(argv_text(arg), "r\\xff.json");
        assert_eq!(argv_text(std::ffi::OsStr::new("caf\u{e9}")), "caf\u{e9}");
    }

    #[test]
    fn exit_status_follows_the_documented_precedence() {
        let quiet = scan::Interrupt::new();
        assert_eq!(scan_exit_code(false, false, &quiet), 0);
        assert_eq!(scan_exit_code(false, true, &quiet), 3);
        assert_eq!(
            scan_exit_code(true, true, &quiet),
            4,
            "SIGINT beats the generic incomplete exit"
        );
        let forced = scan::Interrupt::new();
        forced.request();
        forced.request();
        for (interrupted, incomplete) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            assert_eq!(
                scan_exit_code(interrupted, incomplete, &forced),
                130,
                "a second signal wins ({interrupted}, {incomplete})"
            );
        }
    }

    /// L8/D-125: a stop that ends the open phase answers with the stop's own
    /// status and says that nothing was scanned.
    #[test]
    fn a_stop_while_opening_exits_with_the_status_of_the_stop() {
        let timed_out = scan::Interrupt::new();
        let (code, message) = open_stopped_outcome(&timed_out, 7);
        assert_eq!(code, 3);
        assert!(message.contains("--time-budget of 7 s"), "{message}");
        assert!(message.contains("no report"), "{message}");

        let once = scan::Interrupt::new();
        once.request();
        let (code, message) = open_stopped_outcome(&once, 7);
        assert_eq!(code, 4, "one SIGINT while opening: {message}");
        assert!(message.contains("while opening"), "{message}");

        let twice = scan::Interrupt::new();
        twice.request();
        twice.request();
        assert_eq!(open_stopped_outcome(&twice, 0).0, 130);
    }

    /// D-123: `scan()` samples `forced()` once to decide whether to skip the
    /// optional passes. A second signal that arrives after that sample (during
    /// `--free-stream`, `--metadata` or the report write) must still decide
    /// the exit status; the old code carried the early sample to the end.
    #[test]
    fn a_second_signal_after_the_post_scan_sample_still_decides_the_exit() {
        let interrupt = scan::Interrupt::new();
        interrupt.request();
        let sampled_before_the_passes = interrupt.forced();
        interrupt.request();
        assert!(!sampled_before_the_passes);
        assert_eq!(scan_exit_code(true, false, &interrupt), 130);
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod display_flag_tests {
    use super::*;
    use clap::Parser;
    use std::ffi::OsString;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn parse(list: &[&str]) -> Cli {
        match Cli::try_parse_from(list) {
            Ok(cli) => cli,
            Err(err) => panic!("{list:?} did not parse: {err}"),
        }
    }

    /// Catches duplicate ids, conflicting short flags and other mistakes in the
    /// clap definition (including the hand-made `-h` / `-V`) at test time
    /// instead of when a user first runs the binary.
    #[test]
    fn the_clap_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    fn scan_with(extra: &[&str]) -> Result<(ScanArgs, Vec<String>), clap::Error> {
        let mut list = vec!["lazare", "scan", "disk.img", "-o", "out"];
        list.extend_from_slice(extra);
        let (cli, notices) = parse_from(&args(&list), clap::ColorChoice::Never)?;
        match cli.command {
            Command::Scan(scan) => Ok((scan, notices)),
            _ => panic!("expected the scan subcommand"),
        }
    }

    fn scan_ok(extra: &[&str]) -> ScanArgs {
        match scan_with(extra) {
            Ok((scan, _)) => scan,
            Err(err) => panic!("{extra:?} did not parse: {err}"),
        }
    }

    /// D-650, D-804: a report path that leads to a carved file is refused
    /// however it is spelled; the same name in another folder is fine.
    #[cfg(unix)]
    #[test]
    fn d804_a_report_over_a_carved_file_is_refused_by_any_path() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let part = out.join("part2");
        std::fs::create_dir_all(&part).unwrap();
        std::fs::write(part.join("b.jpg"), b"carved").unwrap();
        std::os::unix::fs::symlink(&part, dir.path().join("link")).unwrap();
        std::os::unix::fs::symlink(part.join("b.jpg"), dir.path().join("r.json")).unwrap();
        let refused = |path: &Path| {
            let carved = ["a.jpg", "part2/b.jpg"].into_iter();
            refuse_report_over_carved(carved, &out, "--json-report", path).is_err()
        };
        for path in [
            "out/part2/b.jpg",
            "out/./part2/../part2/b.jpg",
            "link/b.jpg",
            "r.json",
        ] {
            assert!(refused(&dir.path().join(path)), "{path}");
        }
        for path in ["b.jpg", "out/b.jpg", "out/part2/r.json", "missing/b.jpg"] {
            assert!(!refused(&dir.path().join(path)), "{path}");
        }
    }

    #[test]
    fn d650_carved_names_are_recognised() {
        for name in [
            "00001_jpg_0000000000001000.jpg",
            "123456_png_00000000deadbeef.png",
            "00002_my_sig_0000000000000000.tar.gz",
        ] {
            assert!(looks_carved(name), "{name}");
        }
        for name in [
            "report.json",
            "0001_jpg_0000000000001000.jpg",
            "00001_jpg_000000000000100.jpg",
            "00001_0000000000001000.jpg",
            "00001_jpg_0000000000001000.",
            "00001_jpg_000000000000100g.jpg",
        ] {
            assert!(!looks_carved(name), "{name}");
        }
    }

    /// D-646: the HTML page's preview source and camera-line reads stay
    /// within `--max-memory`, and keep their own bounds below it.
    #[test]
    fn d646_html_reads_stay_within_max_memory() {
        let defaults = crate::html::HtmlOptions::default();
        let html = html_options(&scan_ok(&[]));
        assert_eq!(html.max_source_bytes, defaults.max_source_bytes);
        assert_eq!(html.max_exif_bytes, defaults.max_exif_bytes);
        let html = html_options(&scan_ok(&["--max-memory", "32M"]));
        assert_eq!(html.max_source_bytes, 32 << 20);
        assert_eq!(html.max_exif_bytes, 32 << 20);
        assert!(html.max_decode_memory <= 32 << 20);
    }

    /// D-747 (review N29): the total carved bytes read for previews is a
    /// bound of the page too, so it is no more than `--max-memory` either.
    #[test]
    fn d747_html_preview_total_stays_within_max_memory() {
        let defaults = crate::html::HtmlOptions::default();
        let html = html_options(&scan_ok(&[]));
        assert_eq!(html.max_decoded_bytes, defaults.max_decoded_bytes);
        let html = html_options(&scan_ok(&["--max-memory", "64M"]));
        assert_eq!(html.max_decoded_bytes, 64 << 20);
    }

    /// D-745 (review N22): a `--recover metadata` pass that stopped at the
    /// time budget makes the report a wall-clock stop.
    #[test]
    fn d745_metadata_time_stop_is_nondeterministic() {
        let source = crate::io::tests::MemSource::new(vec![0u8; 4096]);
        let regions = crate::io::RegionLog::default();
        let out = tempfile::tempdir().unwrap();
        let input = scan::ScanInput {
            source: &source,
            image: "mem",
            image_identity: None,
            image_len: 4096,
            volumes: &[],
            extra_extents: &[],
            out_dir: out.path(),
            unreadable_regions: &regions,
            skip_unreadable: false,
            interrupt: None,
        };
        let opts = ScanOptions::default();
        let ctx = ScanContext::default();
        let mut report = scan::partial_report(&input, &opts, &ctx, Vec::new());
        assert!(!report.nondeterministic_stop);
        let untimed = MetadataPassStats::default();
        merge_metadata_report(&mut report, Vec::new(), untimed, Vec::new());
        assert!(!report.nondeterministic_stop);
        let timed = MetadataPassStats {
            time_limited: true,
            ..MetadataPassStats::default()
        };
        merge_metadata_report(&mut report, Vec::new(), timed, Vec::new());
        assert!(report.nondeterministic_stop);
        assert!(!report.interrupted);
    }

    #[test]
    fn d157_recover_turns_on_each_method_and_its_implied_ones() {
        let none = scan_ok(&[]);
        assert!(!none.metadata && !none.fragment_recovery && !none.free_stream);
        assert!(none.metadata_history.is_empty());

        let scan = scan_ok(&["--recover", "images,index", "--recover=free-stream"]);
        assert!(scan.fragment_recovery, "images implies fragments");
        assert!(scan.image_reassembly && scan.index_reassembly && scan.free_stream);
        assert!(!scan.metadata);

        let scan = scan_ok(&["--recover", "ntfs-history", "--history-sources", "usn,vss"]);
        assert!(scan.metadata, "ntfs-history implies metadata");
        let sources = args::history_sources(&scan.metadata_history);
        assert!(sources.usn && sources.vss && !sources.logfile);

        let scan = scan_ok(&["--recover", "ntfs-history"]);
        assert_eq!(
            args::history_sources(&scan.metadata_history),
            crate::fs::HistorySources::ALL
        );
        let scan = scan_ok(&["--recover", "metadata"]);
        assert_eq!(
            args::history_sources(&scan.metadata_history),
            crate::fs::HistorySources::NONE
        );

        let scan = scan_ok(&[
            "--recover",
            "fragments",
            "--fragment-max-gap",
            "32",
            "--fragment-time-limit",
            "250ms",
            "--validate",
            "decode",
            "--fragment-max-pieces",
            "4",
        ]);
        assert_eq!(
            (scan.max_gap, scan.frag_time_limit, scan.max_fragments),
            (32, 250, 4)
        );
        // D-832: the index method has the limit without the fragments method.
        let scan = scan_ok(&["--recover", "index", "--fragment-time-limit", "7m"]);
        assert_eq!(
            (scan.fragment_recovery, scan.frag_time_limit),
            (false, 420_000)
        );
    }

    #[test]
    fn d157_bad_combinations_are_usage_errors() {
        let cases: [(&[&str], &str); 11] = [
            (
                &["--fragment-max-gap", "4"],
                "--fragment-max-gap only applies to --recover fragments",
            ),
            (
                &["--fragment-time-limit", "1s"],
                "--fragment-time-limit only applies to --recover fragments, images or index",
            ),
            (
                &["--fragment-max-candidates", "9"],
                "--fragment-max-candidates only applies",
            ),
            (
                &["--recover", "fragments", "--fragment-max-pieces", "3"],
                "needs --validate decode",
            ),
            (
                &["--history-sources", "usn"],
                "only applies to --recover ntfs-history",
            ),
            (
                &["--recover", "metadata", "--history-sources", "usn"],
                "only applies to --recover ntfs-history",
            ),
            (
                &["--recover", "metadata", "--no-fs"],
                "--recover metadata reads the filesystem",
            ),
            (
                &["--recover", "index", "--no-fs"],
                "--recover index reads the filesystem",
            ),
            (
                &["--recover", "free-stream", "--mode", "allocated"],
                "cannot be used with --mode allocated",
            ),
            (&["--no-repair-rescore"], "--repair"),
            (&["--recover", "everything"], "invalid value"),
        ];
        for (extra, want) in cases {
            let Err(err) = scan_with(extra) else {
                panic!("{extra:?} parsed");
            };
            assert_eq!(err.exit_code(), 2, "{extra:?}: {err}");
            let text = err.to_string();
            assert!(text.contains(want), "{extra:?}: {text}");
        }
        // A default restated on the command line is still "given".
        assert!(scan_with(&["--fragment-max-gap", "16"]).is_err());
        assert!(scan_with(&["--recover", "images", "--fragment-max-gap", "4"]).is_ok());
    }

    #[test]
    fn d157_the_old_names_still_work_with_a_notice() {
        let Ok((scan, notices)) = scan_with(&[
            "--fragment-recovery",
            "--max-gap",
            "8",
            "--frag-time-limit",
            "300",
            "--metadata",
            "--metadata-history",
            "logfile",
            "--include-gaps",
            "--case-id",
            "CASE-7",
        ]) else {
            panic!("the old names did not parse");
        };
        assert!(scan.fragment_recovery && scan.metadata);
        assert_eq!((scan.max_gap, scan.frag_time_limit), (8, 300));
        assert!(args::history_sources(&scan.metadata_history).logfile);
        assert_eq!(scan.case_id.as_deref(), Some("CASE-7"));
        assert_eq!(notices.len(), 7, "{notices:?}");
    }

    /// An option shared by several commands has one name, value name,
    /// section and help text everywhere (D-157).
    #[test]
    fn d157_shared_options_read_the_same_in_every_command() {
        let root = Cli::command();
        let commands: Vec<&clap::Command> = ["info", "scan", "image"]
            .iter()
            .filter_map(|name| root.find_subcommand(name))
            .collect();
        assert_eq!(commands.len(), 3);
        let shared = [
            "input_format",
            "allow_external_extents",
            "vhd_sector_bitmap",
            "max_stdin_bytes",
            "spool_dir",
            "max_container_sections",
            "max_memory",
            "json",
        ];
        let describe = |command: &clap::Command, id: &str| {
            command.get_arguments().find(|a| a.get_id() == id).map(|a| {
                (
                    a.get_long().map(str::to_string),
                    a.get_value_names()
                        .map(|v| v.iter().map(ToString::to_string).collect::<Vec<_>>()),
                    a.get_help_heading().map(str::to_string),
                )
            })
        };
        for id in shared {
            let first = describe(commands[0], id);
            assert!(first.is_some(), "info has no {id}");
            for command in &commands[1..] {
                assert_eq!(
                    describe(command, id),
                    first,
                    "{id} differs in {}",
                    command.get_name()
                );
            }
        }
        for id in &shared[..6] {
            let help = |c: &clap::Command| {
                c.get_arguments()
                    .find(|a| a.get_id() == *id)
                    .map(|a| a.get_help().map(ToString::to_string))
            };
            assert_eq!(help(commands[0]), help(commands[1]), "{id}");
            assert_eq!(help(commands[1]), help(commands[2]), "{id}");
        }
    }

    /// Help is for users: no decision or review IDs (D-157).
    #[test]
    fn d157_help_carries_no_internal_ids() {
        fn internal(text: &str) -> bool {
            let padded = format!(" {text}");
            let bytes = padded.as_bytes();
            text.contains('§')
                || bytes.windows(4).any(|w| {
                    !w[0].is_ascii_alphanumeric()
                        && matches!(w[1], b'A' | b'B' | b'D' | b'H' | b'L' | b'Q')
                        && w[2] == b'-'
                        && w[3].is_ascii_digit()
                })
        }
        let root = Cli::command();
        for command in root.get_subcommands() {
            for arg in command.get_arguments() {
                let mut texts: Vec<String> = arg
                    .get_help()
                    .map(ToString::to_string)
                    .into_iter()
                    .collect();
                texts.extend(arg.get_long_help().map(ToString::to_string));
                texts.extend(
                    arg.get_possible_values()
                        .iter()
                        .filter_map(|v| v.get_help().map(ToString::to_string)),
                );
                for text in texts {
                    assert!(
                        !internal(&text),
                        "{} {}: {text}",
                        command.get_name(),
                        arg.get_id()
                    );
                }
            }
        }
    }

    #[test]
    fn the_default_scan_types_cover_every_registered_format() {
        let cli = parse(&["lazare", "scan", "image.img", "-o", "out"]);
        let Command::Scan(args) = cli.command else {
            panic!("expected the scan subcommand");
        };
        let mut got = args.types;
        got.sort_by_key(|kind| kind.label());
        let mut want = crate::signatures::FileType::all().to_vec();
        want.sort_by_key(|kind| kind.label());
        assert_eq!(got, want);
    }

    #[test]
    fn the_color_choice_is_read_from_the_raw_arguments() {
        use clap::ColorChoice::{Always, Auto, Never};
        assert_eq!(clap_color_choice(&args(&["lazare", "scan"])), Auto);
        assert_eq!(
            clap_color_choice(&args(&["lazare", "--color", "always", "scan"])),
            Always
        );
        assert_eq!(
            clap_color_choice(&args(&["lazare", "scan", "--color=never"])),
            Never
        );
        assert_eq!(
            clap_color_choice(&args(&["lazare", "--color", "always", "--color", "auto"])),
            Auto,
            "the last --color wins"
        );
        assert_eq!(
            clap_color_choice(&args(&["lazare", "--color", "always", "--no-color"])),
            Never,
            "--no-color wins over --color"
        );
        assert_eq!(
            clap_color_choice(&args(&["lazare", "scan", "--", "--color", "always"])),
            Auto,
            "arguments after -- are not options"
        );
        assert_eq!(
            clap_color_choice(&args(&["lazare", "--color", "sometimes"])),
            Auto,
            "a bad value is left for clap to report"
        );
    }

    #[test]
    fn verbosity_comes_from_the_flags() {
        let base = ["lazare", "scan", "disk.img", "-o", "out"];
        let with = |extra: &[&str]| {
            let mut list = base.to_vec();
            list.extend_from_slice(extra);
            ui_config(&parse(&list)).verbosity
        };
        assert_eq!(with(&[]), ui::Verbosity::Normal);
        assert_eq!(with(&["-q"]), ui::Verbosity::Quiet);
        assert_eq!(with(&["-v"]), ui::Verbosity::Verbose);
        assert_eq!(with(&["-vv"]), ui::Verbosity::Debug);
        assert_eq!(with(&["--debug"]), ui::Verbosity::Debug);
        assert!(Cli::try_parse_from(["lazare", "scan", "d", "-o", "o", "-q", "-v"]).is_err());
    }

    #[test]
    fn display_flags_are_accepted_before_and_after_the_subcommand() {
        let before = parse(&["lazare", "--no-color", "--color", "never", "signatures"]);
        assert!(before.display.no_color);
        let after = parse(&["lazare", "info", "disk.img", "--color", "always", "--debug"]);
        assert_eq!(after.display.color, ui::ColorMode::Always);
        assert!(after.display.debug);
    }

    #[test]
    fn info_image_and_scan_show_the_banner_and_take_no_banner() {
        let info = ui_config(&parse(&["lazare", "info", "disk.img"]));
        assert!(!info.no_banner, "info shows the banner like scan");
        assert!(
            !info.json,
            "info --json prints its own document, not NDJSON"
        );
        let info = ui_config(&parse(&["lazare", "info", "disk.img", "--no-banner"]));
        assert!(info.no_banner);
        let scan = ui_config(&parse(&[
            "lazare",
            "scan",
            "disk.img",
            "-o",
            "out",
            "--json",
            "--no-banner",
            "--log-file",
            "run.log",
        ]));
        assert!(scan.json && scan.no_banner);
        assert_eq!(scan.log_file, Some(PathBuf::from("run.log")));
        let image = ui_config(&parse(&["lazare", "image", "disk.img", "-o", "disk.raw"]));
        assert!(!image.no_banner, "image shows the banner like scan");
        assert!(
            !image.json,
            "image --json prints the map, not NDJSON findings"
        );
        let image = ui_config(&parse(&[
            "lazare",
            "image",
            "disk.img",
            "-o",
            "disk.raw",
            "--no-banner",
        ]));
        assert!(image.no_banner);
        let signatures = ui_config(&parse(&["lazare", "signatures"]));
        assert!(signatures.no_banner, "the signature list stays plain");
    }
}
