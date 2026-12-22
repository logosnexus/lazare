#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! `lazare image`: copy a source to one raw file and say what could not be
//! read (D-132). The copy itself lives in [`crate::imaging`]; this module
//! parses the options, opens the source and reports.

use super::args::{ContainerArgs, RunDisplay, SourceArgs};
use crate::ewf_write::{EwfCompression, EwfMetadata};
use crate::imaging::{
    self, ImageMap, ImageOutcome, ImageSpec, OutputFormat, Resume, ResumeCheck, ResumeSpec,
};
use crate::io::{
    open_image_with_read_retries, ContainerLimits, ImageSource, OnReadError, OpenOptions,
};
use crate::scan::{self, Interrupt};
use crate::ui;
use crate::util::{human_size, parse_size};
use anyhow::{bail, Context, Result};
use clap::{Parser, ValueEnum};
use std::path::{Path, PathBuf};

/// The container `lazare image` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum OutputFormatArg {
    /// `e01` when the output is named *.E01, otherwise `raw`.
    Auto,
    /// One raw file, byte for byte.
    Raw,
    /// One EWF-E01 segment file with MD5.
    E01,
}

/// What `lazare image` does with a range the source cannot return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum ReadErrorPolicy {
    /// Write zeroes for the range, record it, and keep going.
    ZeroFill,
    /// Stop at the first unreadable range and publish nothing.
    Abort,
}

#[derive(Parser)]
#[command(
    override_usage = "lazare image <SOURCE> -o <FILE> [--output-format raw|e01] [OPTIONS]\n       \
lazare image <SOURCE> --hash-only [OPTIONS]",
    disable_help_flag = true,
    after_help = "NOTE: this is one pass with a sector retry, not a data-recovery tool. A range \
that stays unreadable is written as zeroes and listed in the map; for a failing disk use a \
dedicated imager (for example ddrescue) first.\n\n\
RESUME: the image is written to FILE.lazare-partial and saved for a resume every \
--checkpoint-every bytes and when the copy is interrupted. Run the same command with --resume \
to continue; the copied part is read back and compared with the source first (see \
--resume-check), and a source that changed is refused.\n\n\
HASHES: an E01 source's stored MD5 and SHA-1 are checked against the data read from it. \
--hash-only does that, and prints the SHA-256, MD5 and SHA-1 of any source, without writing \
an image.\n\n\
Exit status: 0 complete, 3 complete but some ranges were unreadable, 5 complete but the data \
differs from the hash the E01 source stores, 4 interrupted (the copy so far is kept for \
--resume), 130 after a second interrupt (a third ends the process at once; \
--resume then continues from the last checkpoint), 1 error.\n\n\
Examples:\n  \
lazare image /dev/sdb -o disk.raw --map disk.map.json\n  \
lazare image /dev/sdb -o disk.E01 --case-number 2026-17 --examiner \"J. Doe\"\n  \
lazare image /dev/sdb -o disk.E01 --resume\n  \
lazare image evidence.E01 --hash-only\n  \
lazare image evidence.E01 -o evidence.raw --sparse"
)]
pub(super) struct ImageArgs {
    /// Disk, device or image to copy (`-` reads stdin; never modified)
    #[arg(help_heading = "Input", display_order = 100, value_name = "SOURCE")]
    source: PathBuf,
    #[command(flatten)]
    input: SourceArgs,
    /// What to do when a byte range cannot be read
    #[arg(help_heading = "Input", display_order = 160, long, value_enum, value_name = "POLICY", default_value_t = ReadErrorPolicy::ZeroFill)]
    on_read_error: ReadErrorPolicy,
    /// Extra attempts for a sector that fails to read (not used for E01)
    #[arg(
        help_heading = "Input",
        display_order = 170,
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(0..=16),
        default_value_t = imaging::DEFAULT_RETRIES
    )]
    retries: u32,
    /// Image to write (never replaced without --force)
    #[arg(
        help_heading = "Output",
        display_order = 600,
        short = 'o',
        long,
        value_name = "FILE",
        required_unless_present = "hash_only"
    )]
    output: Option<PathBuf>,
    /// Write no image: read the source, print its hashes and check those an E01 stores
    #[arg(
        help_heading = "Output",
        display_order = 602,
        long,
        conflicts_with_all = ["output", "output_format", "force", "sparse", "map", "resume"]
    )]
    hash_only: bool,
    /// Container to write; auto picks e01 for a name ending in .E01
    #[arg(help_heading = "Output", display_order = 605, long, value_enum, value_name = "FORMAT", default_value_t = OutputFormatArg::Auto)]
    output_format: OutputFormatArg,
    /// Replace an existing image or map
    #[arg(help_heading = "Output", display_order = 610, long)]
    force: bool,
    /// Allow the image, map or log file on the device being copied
    #[arg(help_heading = "Output", display_order = 615, long)]
    allow_same_device: bool,
    /// Leave holes for all-zero blocks (the SHA-256 is still of the full image)
    #[arg(help_heading = "Output", display_order = 620, long)]
    sparse: bool,
    /// Print the map as JSON on stdout
    #[arg(help_heading = "Output", display_order = 650, long)]
    json: bool,
    /// Continue an interrupted copy to the same output
    #[arg(help_heading = "Resume", display_order = 660, long)]
    resume: bool,
    /// How much of the copied part --resume compares with the source (ignored without --resume)
    #[arg(help_heading = "Resume", display_order = 665, long, value_enum, value_name = "HOW", default_value_t = ResumeCheck::Sample)]
    resume_check: ResumeCheck,
    /// Bytes copied between two resume checkpoints
    #[arg(help_heading = "Resume", display_order = 670, long, value_name = "SIZE", value_parser = parse_checkpoint, default_value = "1G")]
    checkpoint_every: u64,
    /// Write the SHA-256 and the unreadable ranges to this JSON file
    #[arg(
        help_heading = "Reports",
        display_order = 700,
        long,
        value_name = "FILE"
    )]
    map: Option<PathBuf>,
    /// E01 chunk compression [default: fast]
    #[arg(
        help_heading = "E01",
        display_order = 760,
        long,
        value_enum,
        value_name = "LEVEL"
    )]
    compression: Option<EwfCompression>,
    /// Case number stored in the E01 header
    #[arg(help_heading = "E01", display_order = 770, long, value_name = "TEXT")]
    case_number: Option<String>,
    /// Evidence number stored in the E01 header
    #[arg(help_heading = "E01", display_order = 780, long, value_name = "TEXT")]
    evidence_number: Option<String>,
    /// Description of the evidence stored in the E01 header
    #[arg(help_heading = "E01", display_order = 790, long, value_name = "TEXT")]
    description: Option<String>,
    /// Examiner name stored in the E01 header
    #[arg(help_heading = "E01", display_order = 791, long, value_name = "TEXT")]
    examiner: Option<String>,
    /// Notes stored in the E01 header
    #[arg(help_heading = "E01", display_order = 792, long, value_name = "TEXT")]
    notes: Option<String>,
    /// Maximum memory for the source's index, cache and read buffers plus one --chunk-size buffer
    #[arg(help_heading = "Limits", display_order = 820, long, value_name = "SIZE", value_parser = parse_size, default_value = "1G")]
    max_memory: u64,
    #[command(flatten)]
    container: ContainerArgs,
    /// Bytes read per request, 4K to 256M
    #[arg(help_heading = "Limits", display_order = 890, long, value_name = "SIZE", value_parser = parse_chunk_size, default_value = "1M")]
    chunk_size: usize,
    #[command(flatten)]
    pub(super) display: RunDisplay,
}

impl ImageArgs {
    /// The source as typed (`-` for stdin).
    pub(super) fn source(&self) -> &Path {
        &self.source
    }

    /// The image path; empty with `--hash-only`, which clap requires
    /// whenever `-o` is absent.
    fn output(&self) -> &Path {
        self.output.as_deref().unwrap_or_else(|| Path::new(""))
    }

    /// The image and map this run writes, with the option that names each.
    pub(super) fn written_files(&self) -> Vec<(&'static str, &Path)> {
        let mut files: Vec<(&'static str, &Path)> = self
            .output
            .as_deref()
            .map(|output| ("--output", output))
            .into_iter()
            .collect();
        if let Some(map) = &self.map {
            files.push(("--map", map.as_path()));
        }
        files
    }
}

/// D-161: the source and the files this run writes, for the same-device check
/// in `cli::run`; empty when `--allow-same-device` was given.
pub(super) fn device_guard_paths(args: &ImageArgs) -> (&Path, Vec<(&'static str, &Path)>) {
    let mut outputs = Vec::new();
    if !args.allow_same_device {
        if let Some(output) = &args.output {
            outputs.push(("--output", output.as_path()));
        }
        if let Some(map) = &args.map {
            outputs.push(("--map", map.as_path()));
        }
        if let Some(log) = &args.display.log_file {
            outputs.push(("--log-file", log.as_path()));
        }
    }
    (args.source.as_path(), outputs)
}

fn parse_checkpoint(text: &str) -> Result<u64, String> {
    parse_size(text).and_then(|bytes| {
        if bytes < 64 * 1024 {
            Err("must be at least 64K".to_string())
        } else {
            Ok(bytes)
        }
    })
}

fn parse_chunk_size(text: &str) -> Result<usize, String> {
    let bytes = parse_size(text)?;
    usize::try_from(bytes)
        .ok()
        .filter(|n| (imaging::MIN_CHUNK..=imaging::MAX_CHUNK).contains(n))
        .ok_or_else(|| {
            format!(
                "must be between {} and {}",
                human_size(imaging::MIN_CHUNK as u64),
                human_size(imaging::MAX_CHUNK as u64)
            )
        })
}

/// The container to write, from `--output-format` and the output name. The
/// E01 options are refused for a raw image so they are never silently lost.
fn output_format(args: &ImageArgs) -> Result<OutputFormat> {
    let named_e01 = args
        .output()
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("e01"));
    let e01 = match args.output_format {
        OutputFormatArg::Auto => named_e01,
        OutputFormatArg::Raw => false,
        OutputFormatArg::E01 => true,
    };
    let fields = [
        ("--compression", args.compression.is_some()),
        ("--case-number", args.case_number.is_some()),
        ("--evidence-number", args.evidence_number.is_some()),
        ("--description", args.description.is_some()),
        ("--examiner", args.examiner.is_some()),
        ("--notes", args.notes.is_some()),
    ];
    if e01 && args.resume {
        // D-442: the headers of the partial E01 already hold the first run's
        // fields; the continuation keeps them.
        if let Some((flag, _)) = fields.iter().find(|(_, set)| *set) {
            anyhow::bail!(
                "{flag} cannot be given with --resume: the partial E01 keeps the case fields \
                 and compression of the first run"
            );
        }
    }
    if !e01 {
        if let Some((flag, _)) = fields.iter().find(|(_, set)| *set) {
            // D-539 (P-I7): --hash-only conflicts with --output-format, so
            // the hint names no flag that cannot be added.
            if args.hash_only {
                anyhow::bail!("{flag} applies to an E01 image, and --hash-only writes no image");
            }
            anyhow::bail!(
                "{flag} applies to an E01 image; name the output *.E01 or add --output-format e01"
            );
        }
        return Ok(OutputFormat::Raw);
    }
    let metadata = EwfMetadata {
        case_number: args.case_number.clone().unwrap_or_default(),
        evidence_number: args.evidence_number.clone().unwrap_or_default(),
        description: args.description.clone().unwrap_or_default(),
        examiner: args.examiner.clone().unwrap_or_default(),
        notes: args.notes.clone().unwrap_or_default(),
    };
    metadata.validate()?;
    crate::ewf_write::check_output_name(args.output())?;
    anyhow::ensure!(!args.sparse, "--sparse applies to a raw image only");
    Ok(OutputFormat::E01 {
        compression: args.compression.unwrap_or(EwfCompression::Fast),
        metadata,
    })
}

/// Exit status of an interrupted copy: 130 after a second signal, else 4.
fn interrupted_status(interrupt: &Interrupt) -> i32 {
    if interrupt.forced() {
        130
    } else {
        4
    }
}

/// Run `lazare image`.
pub(super) fn image(args: ImageArgs) -> Result<i32> {
    ui::banner();
    anyhow::ensure!(
        !(args.resume && args.source == Path::new("-")),
        "--resume cannot continue a copy of stdin, which cannot be read again"
    );
    let format = output_format(&args)?;
    let interrupt = scan::install_interrupt_handler()?;
    if let Some(map) = &args.map {
        imaging::check_map_path(map, args.force)?;
    }
    let Some(source) = open_source(&args, &interrupt)? else {
        ui::warn(format_args!(
            "interrupted while opening the source; nothing was written"
        ));
        return Ok(interrupted_status(&interrupt));
    };
    for notice in &source.warnings {
        ui::warn(format_args!("warning[{}]: {}", notice.code, notice.message));
    }
    check_working_memory(&*source.source, args.chunk_size, args.max_memory)?;
    let backing: Vec<PathBuf> = source
        .identity
        .as_ref()
        .map(|identity| identity.files().iter().map(|f| f.path.clone()).collect())
        .unwrap_or_default();
    if let Some(output) = &args.output {
        imaging::refuse_same_file(&backing, output, "source")?;
        if let Some(map) = &args.map {
            imaging::refuse_same_file(&backing, map, "source")?;
            imaging::refuse_same_file(std::slice::from_ref(output), map, "image")?;
        }
    }
    if let Some(log) = &args.display.log_file {
        imaging::refuse_same_file(&backing, log, "source")
            .context("--log-file would overwrite the source")?;
    }
    // D-527: nothing this run writes may become the next segment of the
    // source set (`-o t.003` beside `t.001` and `t.002`).
    let mut written = args.written_files();
    if let Some(log) = &args.display.log_file {
        written.push(("--log-file", log.as_path()));
    }
    super::refuse_outputs_as_segments(&written, source.format, &backing)?;
    crate::ui::release_log()?;
    if args.hash_only {
        return hash_only(&args, &source, &interrupt);
    }
    ui::info(format_args!(
        "Imaging {} ({}, {}) to {}{}",
        args.source.display(),
        source.format.as_str(),
        human_size(source.len),
        args.output().display(),
        match &format {
            OutputFormat::Raw => String::new(),
            OutputFormat::E01 { compression, .. } => {
                format!(" as E01 ({} compression)", compression.as_str())
            }
        }
    ));
    if let OutputFormat::E01 { .. } = format {
        let media = crate::ewf_write::media_len(source.len);
        if media != source.len {
            ui::warn(format_args!(
                "warning[IMAGE_E01_PADDED]: the source is {} bytes, not whole 512-byte sectors; \
                 the E01 holds it padded with {} zero byte(s), and the hashes cover the padding",
                source.len,
                media - source.len
            ));
        }
    }

    if args.resume {
        announce_resume(&args, source.len)?;
    }
    let outcome = copy_with_status(&args, &source, &format, &interrupt)?;
    if outcome.interrupted {
        match outcome.kept {
            Some(kept) => ui::warn(format_args!(
                "interrupted after {} of {}; the copy so far is kept in '{}'. Run the same \
                 command with --resume to continue",
                human_size(kept),
                human_size(source.len),
                imaging::resume_paths(args.output()).partial.display()
            )),
            None => ui::warn(format_args!(
                "interrupted; no image was written (a partial copy is never published)"
            )),
        }
        return Ok(interrupted_status(&interrupt));
    }
    let stored = imaging::StoredCheck::of(&source.stored_hashes, &outcome);
    report(
        &args,
        source.format.as_str(),
        source.len,
        &format,
        &outcome,
        stored.as_ref(),
    )
}

/// D-448: `--hash-only`: read and hash the source, write nothing.
fn hash_only(
    args: &ImageArgs,
    source: &crate::io::OpenedImage,
    interrupt: &Interrupt,
) -> Result<i32> {
    ui::info(format_args!(
        "Hashing {} ({}, {}); no image is written",
        args.source.display(),
        source.format.as_str(),
        human_size(source.len)
    ));
    let outcome = copy_with_status(args, source, &OutputFormat::Raw, interrupt)?;
    if outcome.interrupted {
        ui::warn(format_args!("interrupted; the hashes are incomplete"));
        return Ok(interrupted_status(interrupt));
    }
    let stored = imaging::StoredCheck::of(&source.stored_hashes, &outcome);
    let mut rows = vec![
        ("Source".to_string(), args.source.display().to_string()),
        (
            "Size".to_string(),
            format!("{} ({} bytes)", human_size(outcome.bytes), outcome.bytes),
        ),
        ("SHA-256".to_string(), outcome.sha256.clone()),
    ];
    if let Some(md5) = outcome.md5 {
        rows.push(("MD5".to_string(), crate::util::hex(&md5)));
    }
    if let Some(sha1) = outcome.sha1 {
        rows.push(("SHA-1".to_string(), crate::util::hex(&sha1)));
    }
    stored_rows(&mut rows, stored.as_ref());
    rows.push(unreadable_row(&outcome));
    ui::footer(rows);
    if args.json {
        let doc = serde_json::json!({
            "format": "lazare-hash",
            "version": 1,
            "tool": format!("lazare {}", env!("CARGO_PKG_VERSION")),
            "source": args.source.display().to_string(),
            "source_format": source.format.as_str(),
            "size": outcome.bytes,
            "sha256": outcome.sha256,
            "md5": outcome.md5.map(|v| crate::util::hex(&v)),
            "sha1": outcome.sha1.map(|v| crate::util::hex(&v)),
            "source_stored_hashes": stored,
            "complete": outcome.unreadable.is_empty(),
            "unreadable_bytes": outcome.unreadable_bytes(),
            "unreadable_regions": outcome.unreadable,
        });
        ui::out_line(format_args!("{}", serde_json::to_string_pretty(&doc)?));
    }
    Ok(final_status(&outcome, stored.as_ref()))
}

/// D-447: the rows that say whether an E01 source's stored hashes match.
fn stored_rows(rows: &mut Vec<(String, String)>, stored: Option<&imaging::StoredCheck>) {
    let Some(stored) = stored else {
        return;
    };
    let verdict = |matches: Option<bool>| match matches {
        Some(true) => "matches the data",
        Some(false) => "DIFFERS from the data",
        None => "not checked",
    };
    if let Some(md5) = &stored.md5 {
        rows.push((
            "Stored MD5".to_string(),
            format!("{md5} ({})", verdict(stored.md5_matches)),
        ));
    }
    if let Some(sha1) = &stored.sha1 {
        rows.push((
            "Stored SHA-1".to_string(),
            format!("{sha1} ({})", verdict(stored.sha1_matches)),
        ));
    }
}

fn unreadable_row(outcome: &ImageOutcome) -> (String, String) {
    let value = if outcome.unreadable.is_empty() {
        "none".to_string()
    } else {
        format!(
            "{} range(s), {} read as zeroes",
            outcome.unreadable.len(),
            human_size(outcome.unreadable_bytes())
        )
    };
    ("Unreadable".to_string(), value)
}

/// D-447: 3 when ranges were unreadable (a zero-filled range also changes
/// the hash), 5 when the data differs from a stored hash, else 0; with the
/// warnings that say why.
fn final_status(outcome: &ImageOutcome, stored: Option<&imaging::StoredCheck>) -> i32 {
    if let Some(problem) = stored.and_then(|s| s.problem.as_deref()) {
        ui::warn(format_args!(
            "warning[E01_STORED_HASH_UNUSABLE]: {problem}; that hash was not checked"
        ));
    }
    let differs = stored.is_some_and(imaging::StoredCheck::differs);
    if !outcome.unreadable.is_empty() {
        if differs {
            ui::warn(format_args!(
                "warning[E01_STORED_HASH_DIFFERS]: the data differs from the hash the E01 \
                 stores; the unreadable ranges, read as zeroes, are one cause"
            ));
        }
        return 3;
    }
    if differs {
        ui::warn(format_args!(
            "warning[E01_STORED_HASH_DIFFERS]: the data read from the E01 differs from the hash \
             it stores: the evidence changed after acquisition, or the acquisition was damaged"
        ));
        return 5;
    }
    0
}

/// D-440: say where the copy continues (the checks run in the copy).
fn announce_resume(args: &ImageArgs, len: u64) -> Result<()> {
    let paths = imaging::resume_paths(args.output());
    if !paths.state.exists() {
        return Ok(());
    }
    let state = imaging::ResumeState::load(&paths.state, args.max_memory)?;
    let percent = state.done.saturating_mul(100) / len.max(1);
    ui::info(format_args!(
        "Continuing the interrupted copy at {} ({percent}%) after checking it against the \
         source ({})",
        human_size(state.done),
        match args.resume_check {
            ResumeCheck::Sample => "16 samples",
            ResumeCheck::Full => "every copied byte",
        }
    ));
    Ok(())
}

/// D-313: what imaging holds (the source's index, cache and read buffers,
/// and one copy chunk) has to fit `--max-memory`; checked before any byte
/// is written.
fn check_working_memory(
    source: &dyn ImageSource,
    chunk_size: usize,
    max_memory: u64,
) -> Result<()> {
    let held = source
        .retained_bytes(1)
        .saturating_add(source.cache_bytes())
        .saturating_add(chunk_size as u64);
    if max_memory != 0 && held > max_memory {
        bail!(
            "imaging needs {} (the source's index and read buffers plus one --chunk-size \
             buffer), more than --max-memory {}; raise --max-memory or lower --chunk-size",
            human_size(held),
            human_size(max_memory)
        );
    }
    Ok(())
}

/// Open the source; `None` means a stop request ended the open.
fn open_source(args: &ImageArgs, interrupt: &Interrupt) -> Result<Option<crate::io::OpenedImage>> {
    let stop = interrupt.clone();
    let options = OpenOptions {
        allow_external_extents: args.input.allow_external_extents,
        on_read_error: match args.on_read_error {
            ReadErrorPolicy::ZeroFill => OnReadError::ZeroFill,
            ReadErrorPolicy::Abort => OnReadError::Abort,
        },
        max_stdin_bytes: args.input.max_stdin_bytes,
        spool_dir: args.input.spool_dir.clone(),
        vhd_sector_bitmap: args.input.vhd_sector_bitmap,
        container: ContainerLimits {
            max_sections: args.container.max_container_sections,
            max_bytes: args.max_memory,
            stop: Some(Box::new(move || stop.requested())),
        },
    };
    match open_image_with_read_retries(
        &args.source,
        args.input.input_format,
        &options,
        args.retries,
    ) {
        Ok(image) => Ok(Some(image)),
        Err(error) if error.downcast_ref::<crate::image::OpenStopped>().is_some() => Ok(None),
        Err(error) => Err(error),
    }
}

fn copy_with_status(
    args: &ImageArgs,
    source: &crate::io::OpenedImage,
    format: &OutputFormat,
    interrupt: &Interrupt,
) -> Result<ImageOutcome> {
    let status = ui::status(ui::PhaseSpec {
        label: "Imaging",
        unit: ui::Unit::Bytes,
        total: source.len,
        hits_label: Some("bad sectors"),
    });
    let hook = std::cell::Cell::new(test_stop_at());
    let progress = |done: u64, unreadable: u64| {
        status.update_status(done, unreadable.div_ceil(512));
        if hook.get().is_some_and(|at| done >= at) {
            hook.set(None);
            interrupt.request();
        }
    };
    let files = source
        .identity
        .as_ref()
        .map(|identity| identity.files().to_vec())
        .unwrap_or_default();
    let name = args.source.display().to_string();
    let run = |spec: &ImageSpec<'_>, format: &OutputFormat| {
        if args.hash_only {
            imaging::hash_source(spec)
        } else {
            imaging::image_to_file_as(spec, format)
        }
    };
    run(
        &ImageSpec {
            source: source.source.as_ref(),
            regions: &source.unreadable_regions,
            len: source.len,
            output: args.output(),
            force: args.force,
            sparse: args.sparse,
            chunk_size: args.chunk_size,
            max_regions: imaging::MAX_REGIONS,
            interrupt: Some(interrupt),
            progress: Some(&progress),
            resume: ResumeSpec {
                mode: if args.resume {
                    Resume::Continue(args.resume_check)
                } else {
                    Resume::Fresh
                },
                every: args.checkpoint_every,
                source_name: &name,
                source_format: source.format.as_str(),
                source_files: &files,
                keep: args.source != Path::new("-"),
                max_state_bytes: args.max_memory,
            },
            md5_sha1: source.stored_hashes.any(),
        },
        format,
    )
}

/// D-440: `LAZARE_TEST_IMAGE_STOP_AT=N` asks for a stop once N bytes are
/// copied, as Ctrl-C would (tests of `--resume`; test builds only).
#[cfg(feature = "test-hooks")]
fn test_stop_at() -> Option<u64> {
    std::env::var("LAZARE_TEST_IMAGE_STOP_AT")
        .ok()
        .and_then(|value| value.parse().ok())
}

#[cfg(not(feature = "test-hooks"))]
fn test_stop_at() -> Option<u64> {
    None
}

/// Write the map, print the summary, and choose the exit status.
fn report(
    args: &ImageArgs,
    format: &str,
    len: u64,
    output_format: &OutputFormat,
    outcome: &ImageOutcome,
    stored: Option<&imaging::StoredCheck>,
) -> Result<i32> {
    // An E01 output stores MD5 and SHA-1; a raw copy of an E01 source has
    // them computed to check the source (D-447).
    let md5 = outcome
        .e01
        .as_ref()
        .map(|summary| summary.md5)
        .or(outcome.md5)
        .map(|v| crate::util::hex(&v));
    let sha1 = outcome
        .e01
        .as_ref()
        .map(|summary| summary.sha1)
        .or(outcome.sha1)
        .map(|v| crate::util::hex(&v));
    let unreadable_bytes = outcome.unreadable_bytes();
    let complete = outcome.unreadable.is_empty();
    let source = args.source.display().to_string();
    let output = args.output().display().to_string();
    let map = ImageMap {
        format: imaging::MAP_FORMAT,
        version: imaging::MAP_VERSION,
        tool: format!("lazare {}", env!("CARGO_PKG_VERSION")),
        source: &source,
        source_format: format,
        size: len,
        output_format: output_format.as_str(),
        image_size: outcome.bytes,
        output: &output,
        sparse: args.sparse,
        sha256: &outcome.sha256,
        md5: md5.as_deref(),
        complete,
        unreadable_bytes,
        unreadable_regions: &outcome.unreadable,
        chunk_size: args.chunk_size,
        retries: args.retries,
        elapsed_secs: outcome.elapsed.as_secs_f64(),
        resumes: outcome.resumes,
        sha1: sha1.as_deref(),
        source_stored_hashes: stored,
    };
    let written = args
        .map
        .as_deref()
        .map(|path| imaging::write_map(path, &map))
        .transpose();
    summarize(args, &map, outcome);
    if let Err(error) = written {
        return Err(error).context(format!(
            "the image was written ({}), but its map was not",
            args.output().display()
        ));
    }
    if args.json {
        ui::out_line(format_args!("{}", serde_json::to_string_pretty(&map)?));
    }
    Ok(final_status(outcome, stored))
}

fn summarize(args: &ImageArgs, map: &ImageMap<'_>, outcome: &ImageOutcome) {
    let secs = outcome.elapsed.as_secs_f64();
    let rate = human_size(bytes_per_second(map.size, outcome.elapsed));
    let mut rows = vec![
        ("Image".to_string(), args.output().display().to_string()),
        (
            "Size".to_string(),
            format!("{} ({} bytes)", human_size(map.size), map.size),
        ),
        ("SHA-256".to_string(), outcome.sha256.clone()),
    ];
    if let Some(summary) = &outcome.e01 {
        rows.insert(
            1,
            (
                "Format".to_string(),
                format!(
                    "E01, one segment, {} chunk(s), {} on disk",
                    summary.chunks,
                    human_size(summary.file_len)
                ),
            ),
        );
    }
    if let Some(md5) = map.md5 {
        rows.push(("MD5".to_string(), md5.to_string()));
    }
    if let Some(sha1) = map.sha1 {
        rows.push(("SHA-1".to_string(), sha1.to_string()));
    }
    stored_rows(&mut rows, map.source_stored_hashes);
    if outcome.resumes > 0 {
        rows.push((
            "Resumed".to_string(),
            format!(
                "{} time(s), last at {}",
                outcome.resumes,
                human_size(outcome.resumed_at)
            ),
        ));
    }
    rows.extend([("Elapsed".to_string(), format!("{secs:.1} s ({rate}/s)"))]);
    if let Some(path) = &args.map {
        rows.push(("Map".to_string(), path.display().to_string()));
    }
    if map.complete {
        rows.push(("Unreadable".to_string(), "none".to_string()));
    } else {
        rows.push((
            "Unreadable".to_string(),
            format!(
                "{} range(s), {} written as zeroes",
                outcome.unreadable.len(),
                human_size(map.unreadable_bytes)
            ),
        ));
    }
    ui::footer(rows);
    if !map.complete {
        ui::warn(format_args!(
            "warning[IMAGE_UNREADABLE_RANGES]: {} range(s) could not be read and are zeroes in \
             the image{}",
            outcome.unreadable.len(),
            if args.map.is_some() {
                " (listed in the map)"
            } else {
                "; add --map FILE to list them"
            }
        ));
    }
}

/// Whole bytes per second over `elapsed`, saturating, in integer arithmetic.
fn bytes_per_second(bytes: u64, elapsed: std::time::Duration) -> u64 {
    let millis = elapsed.as_millis().max(1);
    u64::try_from(u128::from(bytes) * 1000 / millis).unwrap_or(u64::MAX)
}
