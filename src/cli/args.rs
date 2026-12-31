#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! The command line (D-157).
//!
//! Every command shares one layout so that an option has the same name, value
//! syntax, help text and section wherever it appears. The `scan` sections
//! follow the order a scan runs in:
//!
//! | Section  | What it decides                                          |
//! |----------|----------------------------------------------------------|
//! | Input    | how the image is opened and read                         |
//! | Volumes  | which volumes and which space inside them are scanned    |
//! | Find     | which signatures are looked for and where they may start |
//! | Keep     | which candidates are validated, repaired and written     |
//! | Recovery | opt-in methods beyond header/footer carving              |
//! | Output   | the carved files                                         |
//! | Reports  | the report files and the case details they carry         |
//! | Limits   | time, memory and work limits                             |
//! | Display  | what is printed                                          |
//!
//! Rules the definitions follow:
//! - An option that turns something on is `--X`; one that turns a default off
//!   is `--no-X`; no feature has both.
//! - Sizes take `K`/`M`/`G`/`T` suffixes; durations take `ms`/`s`/`m`/`h`
//!   and a bare number is seconds.
//! - Every opt-in method is one value of `--recover`, and an option that only
//!   tunes a method carries the method's name (`--fragment-*`,
//!   `--history-sources`). Using it without the method is a usage error.
//! - Every combination the parser cannot express is checked right after
//!   parsing ([`ScanArgs::finish`]) and reported as a usage error (exit 2).

use crate::fs::{HistorySources, PartitionSel};
use crate::io::{InputFormat, OnReadError, VhdSectorBitmap, DEFAULT_MAX_CONTAINER_SECTIONS};
use crate::scan::{
    self, AlignMode, ScanMode, SyncMode, DEFAULT_MAX_FRAGMENTS, DEFAULT_MAX_FRAG_CANDIDATES,
    DEFAULT_MAX_GAP_CLUSTERS, DEFAULT_MAX_REGIONS, MAX_FRAGMENTS_LIMIT, SCHEMA_VERSION,
};
use crate::signatures::{FileType, PdfEofMode, ValidationMode, DEFAULT_MAX_VALIDATOR_MEMORY};
use crate::ui;
use crate::util::{parse_duration, parse_size};
use clap::builder::styling::{AnsiColor, Effects, Styles};
use clap::parser::ValueSource;
use clap::{ArgMatches, Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "lazare",
    version = env!("LAZARE_VERSION_LINE"),
    about = "Multi-format header/footer file carver for JPEG, PNG, PDF, DOCX, XLSX, PPTX, SQLite, MP4, ZIP and RAR with FAT, exFAT, NTFS, ext2/3/4 and XFS awareness",
    long_about = "Lazare recovers deleted JPEG, PNG, PDF, Word DOCX, Excel XLSX,\n\
PowerPoint PPTX, SQLite, MP4, ZIP and RAR files from disk images (raw, E01,\n\
VHD, VMDK) and devices. All supported signatures are scanned by default;\n\
--types narrows the set and --signatures adds your own. It combines\n\
signature carving (header/footer) with structural validation and,\n\
for FAT12/16/32, exFAT, NTFS, ext2/3/4 and XFS, restricts scanning to\n\
unallocated clusters reported by the filesystem allocation metadata (FAT,\n\
exFAT bitmap, $Bitmap, the ext block bitmaps or the XFS free-space trees).",
    override_usage = "lazare [OPTIONS] <COMMAND>",
    styles = HELP_STYLES,
    disable_help_flag = true,
    disable_version_flag = true,
    after_help = "Examples:\n  \
lazare info disk.img\n  \
lazare scan disk.img -o recovered\n  \
lazare scan disk.img -o recovered --mode unallocated --repair --json-report report.json\n  \
lazare scan disk.img -o recovered --recover metadata,fragments\n  \
lazare scan disk.img -o out --partition 1 -vv --log-file run.log\n\n\
Run 'lazare scan --help' for every option. They are grouped in the order a scan\n\
runs: Input, Volumes, Find, Keep, Recovery, Output, Reports, Limits, Display.\n\
Always work on a forensic copy; Lazare opens the image read-only."
)]
pub(super) struct Cli {
    #[command(flatten)]
    pub(super) display: DisplayArgs,
    #[command(flatten)]
    pub(super) general: GeneralArgs,
    #[command(subcommand)]
    pub(super) command: Command,
}

/// `-h` and `-V`, declared here so they sit under "Misc" with the other
/// general flags instead of alone under clap's default "Options".
#[derive(Args)]
pub(super) struct GeneralArgs {
    /// Print help (see more with '--help')
    #[arg(short = 'h', long = "help", action = clap::ArgAction::Help, global = true, help_heading = "Misc", display_order = 990)]
    help: Option<bool>,
    /// Print version
    #[arg(short = 'V', long = "version", action = clap::ArgAction::Version, help_heading = "Misc", display_order = 980)]
    version: Option<bool>,
    /// Read options from a TOML file; an option typed on the command line replaces the file's value
    #[arg(
        long,
        value_name = "FILE",
        global = true,
        help_heading = "Misc",
        display_order = 970
    )]
    pub(super) config: Option<PathBuf>,
    /// D-199 (S5): safety switches the config file turned on, as notices.
    #[arg(skip)]
    pub(super) config_overrides: Vec<String>,
}

/// Colours for `--help` (clap prints help before the UI is initialised).
const HELP_STYLES: Styles = Styles::styled()
    .header(AnsiColor::Yellow.on_default().effects(Effects::BOLD))
    .usage(AnsiColor::Yellow.on_default().effects(Effects::BOLD))
    .literal(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .placeholder(AnsiColor::Cyan.on_default());

/// Display options that apply to every command.
#[derive(Args)]
pub(super) struct DisplayArgs {
    /// When to use colour (`NO_COLOR` is honoured)
    #[arg(long, value_enum, value_name = "WHEN", default_value_t = ui::ColorMode::Auto, global = true, help_heading = "Display", display_order = 900)]
    pub(super) color: ui::ColorMode,
    /// Same as --color never
    #[arg(long, global = true, hide = true)]
    pub(super) no_color: bool,
    /// Do not print the logo, tagline and disclaimer
    #[arg(long, global = true, help_heading = "Display", display_order = 940)]
    pub(super) no_banner: bool,
    /// Show full error chains and backtraces (implies -vv)
    #[arg(long, global = true, help_heading = "Display", display_order = 950)]
    pub(super) debug: bool,
}

#[derive(Subcommand)]
// A boxed ScanArgs would only move the cost around; the enum lives on the
// stack for one parse.
#[allow(clippy::large_enum_variant)]
pub(super) enum Command {
    /// Identify the filesystem and print volume/allocation statistics
    Info(InfoArgs),
    /// Scan an image and write carved files plus a report
    Scan(ScanArgs),
    /// Copy a source to one raw or E01 image and list what could not be read
    Image(super::image_cmd::ImageArgs),
    /// Show built-in signatures and validators, and check a --signatures file
    #[command(disable_help_flag = true)]
    Signatures(SignaturesArgs),
    /// Hash carved files again and compare them with SHA256SUMS and the report
    Verify(super::tools_cmd::VerifyArgs),
    /// Print a shell completion script
    Completions(super::tools_cmd::CompletionsArgs),
    /// Write the manual pages
    Man(super::tools_cmd::ManArgs),
}

/// `lazare signatures`: the built-in table, and a custom file when given.
#[derive(Args)]
pub(super) struct SignaturesArgs {
    /// Check this custom signature file (as `scan --signatures`) and list it
    #[arg(help_heading = "Input", long, value_name = "FILE")]
    pub(super) signatures: Option<PathBuf>,
    /// The definitions read from `--signatures`, checked at parse time.
    #[arg(skip)]
    pub(super) custom: Option<crate::signatures::custom::CustomSignatures>,
}

/// How the source image is opened; the same for `info`, `scan` and `image`.
#[derive(Args)]
pub(super) struct SourceArgs {
    /// Image container
    #[arg(help_heading = "Input", display_order = 110, long, value_enum, value_name = "FORMAT", default_value_t = InputFormat::Auto)]
    pub(super) input_format: InputFormat,
    /// Allow VMDK extents outside the descriptor directory (unsafe)
    #[arg(help_heading = "Input", display_order = 120, long)]
    pub(super) allow_external_extents: bool,
    /// Dynamic VHD sector bitmap
    #[arg(
        help_heading = "Input",
        display_order = 130,
        long,
        value_enum,
        value_name = "MODE",
        default_value = "ignore"
    )]
    pub(super) vhd_sector_bitmap: VhdSectorBitmap,
    /// Maximum bytes spooled from stdin (0 = unlimited)
    #[arg(help_heading = "Input", display_order = 140, long, value_name = "SIZE", value_parser = parse_size, default_value = "0")]
    pub(super) max_stdin_bytes: u64,
    /// Directory for the stdin spool file (default: the system temp directory)
    #[arg(help_heading = "Input", display_order = 150, long, value_name = "DIR")]
    pub(super) spool_dir: Option<PathBuf>,
}

/// The container limit shared by every command.
#[derive(Args)]
pub(super) struct ContainerArgs {
    /// Maximum sections in one container segment (0 = unlimited)
    #[arg(help_heading = "Limits", display_order = 870, long, value_name = "N", default_value_t = DEFAULT_MAX_CONTAINER_SECTIONS)]
    pub(super) max_container_sections: usize,
}

#[derive(Parser)]
#[command(
    override_usage = "lazare info <IMAGE> [OPTIONS]",
    disable_help_flag = true
)]
pub(super) struct InfoArgs {
    /// Disk image or volume image (`-` reads stdin; never modified)
    #[arg(help_heading = "Input", display_order = 100, value_name = "IMAGE")]
    pub(super) image: PathBuf,
    #[command(flatten)]
    pub(super) source: SourceArgs,
    /// What to do when a byte range cannot be read
    #[arg(help_heading = "Input", display_order = 160, long, value_enum, value_name = "POLICY", default_value_t = OnReadError::ZeroFill)]
    pub(super) on_read_error: OnReadError,
    /// Volumes to describe: all, largest or a 1-based partition number [default: all]
    #[arg(help_heading = "Volumes", display_order = 210, long, value_name = "WHICH", value_parser = parse_partition_sel, conflicts_with = "offset")]
    pub(super) partition: Option<PartitionSel>,
    /// Read one volume at this byte offset (suffix K/M/G allowed)
    #[arg(help_heading = "Volumes", display_order = 220, long, value_name = "SIZE", value_parser = parse_size)]
    pub(super) offset: Option<u64>,
    /// Allow --log-file on the device being described
    #[arg(help_heading = "Output", display_order = 615, long)]
    pub(super) allow_same_device: bool,
    /// Print machine-readable JSON on stdout
    #[arg(help_heading = "Output", display_order = 650, long)]
    pub(super) json: bool,
    /// Maximum container metadata memory
    #[arg(help_heading = "Limits", display_order = 820, long, value_name = "SIZE", value_parser = parse_size, default_value = "1G")]
    pub(super) max_memory: u64,
    #[command(flatten)]
    pub(super) container: ContainerArgs,
    #[command(flatten)]
    pub(super) display: RunDisplay,
}

/// D-169: `-q`, `-v` and `--log-file` for `info` and `image`, with the same
/// meaning as for `scan`.
#[derive(Args, Debug, Clone, Default)]
pub(super) struct RunDisplay {
    /// Print only results, warnings and errors
    #[arg(
        help_heading = "Display",
        display_order = 910,
        short = 'q',
        long,
        conflicts_with = "verbose"
    )]
    pub(super) quiet: bool,
    /// More detail (repeat for more)
    #[arg(help_heading = "Display", display_order = 920, short = 'v', long, action = clap::ArgAction::Count)]
    pub(super) verbose: u8,
    /// Append a plain-text copy of the run (no colour) to this file
    #[arg(
        help_heading = "Display",
        display_order = 930,
        long,
        value_name = "FILE"
    )]
    pub(super) log_file: Option<PathBuf>,
}

/// `--partition all|largest|<N>` (A-07).
/// D-652: `--threads`, 0 to [`crate::scan::MAX_THREADS`].
fn parse_threads(s: &str) -> Result<usize, String> {
    let n: usize = s
        .parse()
        .map_err(|_| format!("'{s}' is not a whole number"))?;
    if n > crate::scan::MAX_THREADS {
        return Err(format!(
            "{n} is more than the {} worker threads one scan may start",
            crate::scan::MAX_THREADS
        ));
    }
    Ok(n)
}

fn parse_partition_sel(s: &str) -> Result<PartitionSel, String> {
    s.parse()
}

/// An opt-in recovery method of `scan --recover` (D-157).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub(super) enum RecoverMethod {
    /// Deleted FAT, exFAT and NTFS directory entries and MFT records, ext inodes (journal copies included) and XFS inodes, with names and times
    Metadata,
    /// Also NTFS history: old MFT records in `$LogFile` and shadow copies, deletions in `$UsnJrnl` (implies metadata)
    NtfsHistory,
    /// Also old records in free space, as a quick format leaves them: NTFS MFT records, FAT and exFAT directories, XFS inodes (implies metadata)
    Orphans,
    /// Join a file split around a small gap of filler or another file's header
    Fragments,
    /// Experimental: JPEG and PNG in any number of fragments, by how each cluster continues the image (implies fragments)
    Images,
    /// Experimental: MP4, ZIP-based and SQLite files in any number of pieces, by the file's own index
    Index,
    /// A second pass over the free space of each volume, read as one stream
    FreeStream,
}

impl RecoverMethod {
    /// The value as typed on the command line.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::NtfsHistory => "ntfs-history",
            Self::Orphans => "orphans",
            Self::Fragments => "fragments",
            Self::Images => "images",
            Self::Index => "index",
            Self::FreeStream => "free-stream",
        }
    }

    /// Methods that read the filesystem and so need its detection.
    fn needs_filesystem(self) -> bool {
        matches!(
            self,
            Self::Metadata | Self::NtfsHistory | Self::Orphans | Self::Index | Self::FreeStream
        )
    }

    /// Methods that work on free space and so cannot run with `--mode allocated`.
    fn needs_free_space(self) -> bool {
        matches!(
            self,
            Self::Metadata | Self::NtfsHistory | Self::Orphans | Self::FreeStream
        )
    }
}

/// One NTFS history source of `--history-sources`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum HistoryArg {
    /// Old `$MFT` record images in `$LogFile`
    Logfile,
    /// Deletions named in `$UsnJrnl` (names and counts only)
    Usn,
    /// The `$MFT` of Volume Shadow Copy snapshots
    Vss,
    /// Every source
    All,
}

pub(super) fn history_sources(args: &[HistoryArg]) -> HistorySources {
    let mut sources = HistorySources::NONE;
    for arg in args {
        match arg {
            HistoryArg::Logfile => sources.logfile = true,
            HistoryArg::Usn => sources.usn = true,
            HistoryArg::Vss => sources.vss = true,
            HistoryArg::All => sources = HistorySources::ALL,
        }
    }
    sources
}

/// `--time-budget`: a duration in whole seconds.
fn parse_whole_seconds(text: &str) -> Result<u64, String> {
    let duration = parse_duration(text)?;
    if duration.subsec_nanos() != 0 {
        return Err(format!("{text} is not a whole number of seconds"));
    }
    Ok(duration.as_secs())
}

/// `--fragment-time-limit`: 1 ms to 10 minutes, kept in milliseconds.
fn parse_fragment_time_limit(text: &str) -> Result<u64, String> {
    let ms = u64::try_from(parse_duration(text)?.as_millis()).unwrap_or(u64::MAX);
    if (1..=600_000).contains(&ms) {
        Ok(ms)
    } else {
        Err("must be between 1ms and 10m".to_string())
    }
}

#[derive(Parser)]
#[command(
    override_usage = "lazare scan <IMAGE> -o <DIR> [OPTIONS]",
    disable_help_flag = true,
    after_help = "NOTE: PDF '--validate decode' verifies the object graph, xref and page \
tree; page content is not rendered. Its validity_reason is decoded_object_graph.\n\n\
Examples:\n  \
lazare scan disk.img -o recovered\n  \
lazare scan disk.img -o recovered --mode unallocated --repair --json-report report.json\n  \
lazare scan disk.img -o recovered --recover metadata,fragments --fragment-max-gap 32\n  \
lazare scan evidence.E01 -o recovered --types jpg,pdf --min-size 4K --log-file run.log\n  \
lazare scan disk.img -o recovered --json -q > findings.ndjson"
)]
pub(super) struct ScanArgs {
    // ---- Input -----------------------------------------------------------
    /// Disk image or volume image (`-` reads stdin; never modified)
    #[arg(help_heading = "Input", display_order = 100, value_name = "IMAGE")]
    pub(super) image: PathBuf,
    #[command(flatten)]
    pub(super) source: SourceArgs,
    /// What to do when a byte range cannot be read
    #[arg(help_heading = "Input", display_order = 160, long, value_enum, value_name = "POLICY", default_value_t = OnReadError::ZeroFill)]
    pub(super) on_read_error: OnReadError,
    /// Hash the complete source image (streaming, can be slow)
    #[arg(help_heading = "Input", display_order = 170, long)]
    pub(super) hash_image: bool,

    // ---- Volumes ---------------------------------------------------------
    /// Space to scan
    #[arg(help_heading = "Volumes", display_order = 200, long, value_enum, value_name = "SPACE", default_value_t = ScanMode::Auto)]
    pub(super) mode: ScanMode,
    /// Volumes to scan: all, largest or a 1-based partition number [default: all]
    #[arg(help_heading = "Volumes", display_order = 210, long, value_name = "WHICH", value_parser = parse_partition_sel, conflicts_with = "offset")]
    pub(super) partition: Option<PartitionSel>,
    /// Scan one volume at this byte offset (suffix K/M/G allowed)
    #[arg(help_heading = "Volumes", display_order = 220, long, value_name = "SIZE", value_parser = parse_size)]
    pub(super) offset: Option<u64>,
    /// Do not detect filesystems; scan the image as raw bytes
    #[arg(help_heading = "Volumes", display_order = 230, long)]
    pub(super) no_fs: bool,
    /// Do not scan gaps between volumes or partitions without a supported filesystem
    #[arg(help_heading = "Volumes", display_order = 240, long)]
    pub(super) no_gaps: bool,

    // ---- Find ------------------------------------------------------------
    /// File types to look for, comma-separated [default: every type]
    #[arg(
        help_heading = "Find",
        display_order = 300,
        short = 't',
        long = "types",
        value_name = "TYPES",
        value_delimiter = ',',
        default_value = "jpeg,png,pdf,docx,xlsx,sqlite,pptx,mp4,zip,rar",
        hide_default_value = true
    )]
    pub(super) types: Vec<FileType>,
    /// Where a header may start
    #[arg(help_heading = "Find", display_order = 310, long, value_enum, value_name = "ALIGN", default_value_t = AlignMode::None)]
    pub(super) align: AlignMode,
    /// Bytes to inspect after a header before giving up
    #[arg(help_heading = "Find", display_order = 320, long, value_name = "SIZE", value_parser = parse_size, default_value = "64M")]
    pub(super) max_size: u64,
    /// Which %%EOF ends a PDF
    #[arg(help_heading = "Find", display_order = 330, long, value_enum, value_name = "RULE", default_value_t = PdfEofMode::Smart)]
    pub(super) pdf_eof: PdfEofMode,
    /// Also carve the user-defined signatures in this TOML file
    #[arg(help_heading = "Find", display_order = 335, long, value_name = "FILE")]
    pub(super) signatures: Option<PathBuf>,
    /// The definitions read from `--signatures`, checked by `finish`.
    #[arg(skip)]
    pub(super) custom_signatures:
        Option<std::sync::Arc<crate::signatures::custom::CustomSignatures>>,
    /// Save the candidates found by discovery so a later run can skip it
    #[arg(
        help_heading = "Find",
        display_order = 340,
        long,
        value_name = "FILE",
        conflicts_with = "resume"
    )]
    pub(super) save_session: Option<PathBuf>,
    /// Skip discovery and carve the candidates saved by --save-session
    #[arg(help_heading = "Find", display_order = 350, long, value_name = "FILE")]
    pub(super) resume: Option<PathBuf>,

    // ---- Keep ------------------------------------------------------------
    /// Validate structure only, or also decode the payload
    #[arg(help_heading = "Keep", display_order = 400, long, value_enum, value_name = "DEPTH", default_value_t = ValidationMode::Structure)]
    pub(super) validate: ValidationMode,
    /// Smallest file to write (suffix K/M/G allowed; default: 256 for a truncated file, any size for a complete one)
    #[arg(help_heading = "Keep", display_order = 410, long, value_name = "SIZE", value_parser = parse_size)]
    pub(super) min_size: Option<u64>,
    /// Lowest validation score to write (0-100)
    #[arg(help_heading = "Keep", display_order = 420, long, value_name = "SCORE", value_parser = clap::value_parser!(u8).range(0..=100), default_value_t = 50)]
    pub(super) min_score: u8,
    /// Largest truncated file to write without --repair (0 = unlimited)
    #[arg(help_heading = "Keep", display_order = 430, long, value_name = "SIZE", value_parser = parse_size, default_value = "16M")]
    pub(super) max_truncated_size: u64,
    /// Only write files whose footer was found
    #[arg(help_heading = "Keep", display_order = 440, long)]
    pub(super) complete_only: bool,
    /// Only write files whose validity is verified
    #[arg(help_heading = "Keep", display_order = 450, long)]
    pub(super) verified_only: bool,
    /// Repair a truncated file when the repair can be proven (PDF xref rebuild,
    /// ZIP-based central directory from verified entries, JPEG/PNG cropped to
    /// the recovered rows); progressive JPEG and interlaced PNG stay partial
    #[arg(help_heading = "Keep", display_order = 460, long)]
    pub(super) repair: bool,
    /// Score a repaired file on the carved bytes, not the repaired ones
    #[arg(help_heading = "Keep", display_order = 470, long, requires = "repair")]
    pub(super) no_repair_rescore: bool,
    /// Drop later files with an identical SHA-256
    #[arg(help_heading = "Keep", display_order = 480, long)]
    pub(super) dedupe_hashes: bool,
    /// Keep images and PDFs embedded inside a complete carved container
    #[arg(help_heading = "Keep", display_order = 490, long)]
    pub(super) keep_nested: bool,

    // ---- Recover ---------------------------------------------------------
    /// Recovery methods beyond header/footer carving, comma-separated or repeated
    #[arg(
        help_heading = "Recovery",
        display_order = 500,
        long,
        value_enum,
        value_name = "METHODS",
        value_delimiter = ','
    )]
    pub(super) recover: Vec<RecoverMethod>,
    /// NTFS history sources read by --recover ntfs-history, comma-separated
    #[arg(
        help_heading = "Recovery",
        display_order = 510,
        long,
        value_enum,
        value_name = "SOURCES",
        value_delimiter = ',',
        default_value = "all"
    )]
    pub(super) history_sources: Vec<HistoryArg>,
    /// Largest gap between two fragments, in clusters (--recover fragments)
    #[arg(
        help_heading = "Recovery",
        display_order = 520,
        long = "fragment-max-gap",
        value_name = "CLUSTERS",
        value_parser = clap::value_parser!(u64).range(1..=1_000_000),
        default_value_t = DEFAULT_MAX_GAP_CLUSTERS
    )]
    pub(super) max_gap: u64,
    /// Most candidate joins evaluated (--recover fragments)
    #[arg(
        help_heading = "Recovery",
        display_order = 530,
        long = "fragment-max-candidates",
        value_name = "N",
        value_parser = clap::value_parser!(u64).range(1..=1_000_000),
        default_value_t = DEFAULT_MAX_FRAG_CANDIDATES as u64
    )]
    pub(super) max_frag_candidates: u64,
    /// Wall-clock limit for joining fragments, 1ms to 10m (--recover fragments, images, index)
    #[arg(
        help_heading = "Recovery",
        display_order = 540,
        long = "fragment-time-limit",
        value_name = "DURATION",
        value_parser = parse_fragment_time_limit,
        default_value = "5m"
    )]
    pub(super) frag_time_limit: u64,
    /// Most fragments joined into one PNG; above 2 needs --validate decode
    /// (--recover fragments)
    #[arg(
        help_heading = "Recovery",
        display_order = 550,
        long = "fragment-max-pieces",
        value_name = "N",
        value_parser = clap::value_parser!(u64).range(DEFAULT_MAX_FRAGMENTS as u64..=MAX_FRAGMENTS_LIMIT as u64),
        default_value_t = DEFAULT_MAX_FRAGMENTS as u64
    )]
    pub(super) max_fragments: u64,
    /// Whether the config file gave `--recover`, not the command line.
    #[arg(skip)]
    pub(super) recover_from_config: bool,
    /// Set from `--recover` by [`ScanArgs::finish`].
    #[arg(skip)]
    pub(super) metadata: bool,
    /// Set from `--recover` and `--history-sources` by [`ScanArgs::finish`].
    #[arg(skip)]
    pub(super) metadata_history: Vec<HistoryArg>,
    /// Set from `--recover` by [`ScanArgs::finish`].
    #[arg(skip)]
    pub(super) metadata_orphans: bool,
    /// Set from `--recover` by [`ScanArgs::finish`].
    #[arg(skip)]
    pub(super) fragment_recovery: bool,
    /// Set from `--recover` by [`ScanArgs::finish`].
    #[arg(skip)]
    pub(super) image_reassembly: bool,
    /// Set from `--recover` by [`ScanArgs::finish`].
    #[arg(skip)]
    pub(super) index_reassembly: bool,
    /// Set from `--recover` by [`ScanArgs::finish`].
    #[arg(skip)]
    pub(super) free_stream: bool,

    // ---- Output ----------------------------------------------------------
    /// Directory for the carved files (must be empty unless --force)
    #[arg(
        help_heading = "Output",
        display_order = 600,
        short,
        long,
        value_name = "DIR"
    )]
    pub(super) output: PathBuf,
    /// Allow writing into a non-empty output directory
    #[arg(help_heading = "Output", display_order = 610, long)]
    pub(super) force: bool,
    /// Allow outputs on the device being recovered (they can overwrite deleted data)
    #[arg(help_heading = "Output", display_order = 615, long)]
    pub(super) allow_same_device: bool,
    /// Write SHA256SUMS for the carved files
    #[arg(help_heading = "Output", display_order = 620, long)]
    pub(super) manifest: bool,
    /// When carved files are flushed to disk
    #[arg(help_heading = "Output", display_order = 630, long, value_enum, value_name = "WHEN", default_value_t = SyncMode::Batch)]
    pub(super) sync: SyncMode,
    /// Most bytes written by one scan (0 = unlimited)
    #[arg(help_heading = "Output", display_order = 640, long, value_name = "SIZE", value_parser = parse_size, default_value = "4G")]
    pub(super) max_output: u64,
    /// Print one JSON object per finding on stdout (NDJSON); the display stays on stderr
    #[arg(help_heading = "Output", display_order = 650, long)]
    pub(super) json: bool,

    // ---- Reports ---------------------------------------------------------
    /// Write the JSON report
    #[arg(
        help_heading = "Reports",
        display_order = 700,
        long,
        value_name = "FILE"
    )]
    pub(super) json_report: Option<PathBuf>,
    /// Write the CSV report
    #[arg(
        help_heading = "Reports",
        display_order = 710,
        long,
        value_name = "FILE"
    )]
    pub(super) csv_report: Option<PathBuf>,
    /// Write a self-contained HTML report with previews, grouped by camera and date
    #[arg(
        help_heading = "Reports",
        display_order = 720,
        long,
        value_name = "FILE"
    )]
    pub(super) html_report: Option<PathBuf>,
    /// JSON report schema: 2 (current) or 1 (legacy shape)
    #[arg(help_heading = "Reports", display_order = 730, long, value_name = "N", default_value_t = SCHEMA_VERSION, value_parser = clap::value_parser!(u8).range(1..=2))]
    pub(super) report_schema: u8,
    /// Most detailed regions[] rows before rows of the same state are summarised (0 = unlimited)
    #[arg(help_heading = "Reports", display_order = 740, long = "report-max-regions", value_name = "N", value_parser = clap::value_parser!(u64), default_value_t = DEFAULT_MAX_REGIONS)]
    pub(super) max_regions: u64,
    /// Case number stored in the reports
    #[arg(
        help_heading = "Reports",
        display_order = 750,
        long = "case-number",
        value_name = "TEXT"
    )]
    pub(super) case_id: Option<String>,
    /// Examiner name stored in the reports
    #[arg(
        help_heading = "Reports",
        display_order = 760,
        long,
        value_name = "TEXT"
    )]
    pub(super) examiner: Option<String>,

    // ---- Limits ----------------------------------------------------------
    /// Stop after this long and write a partial report (0 = no limit)
    #[arg(help_heading = "Limits", display_order = 800, long, value_name = "DURATION", value_parser = parse_whole_seconds, default_value = "0")]
    pub(super) time_budget: u64,
    /// Memory the scan may hold: the image index and read buffers, volume
    /// maps and scan plan first, the rest for carve, join, reassembly and
    /// write buffers. Carved files are streamed, not held in RAM; decode
    /// checks are bounded by --max-validator-memory instead
    #[arg(help_heading = "Limits", display_order = 820, long, value_name = "SIZE", value_parser = parse_size, default_value = "1G")]
    pub(super) max_memory: u64,
    /// Most header candidates evaluated
    #[arg(help_heading = "Limits", display_order = 830, long, value_name = "N", value_parser = clap::value_parser!(u64), default_value_t = scan::DEFAULT_MAX_CANDIDATES)]
    pub(super) max_candidates: u64,
    /// Bytes analysed and validated for one candidate (0 = unlimited; default: 8 x --max-size, at least 256 MiB)
    #[arg(help_heading = "Limits", display_order = 840, long, value_name = "SIZE", value_parser = parse_size)]
    pub(super) max_work_per_candidate: Option<u64>,
    /// Working memory of one decode validator
    #[arg(help_heading = "Limits", display_order = 850, long, value_name = "SIZE", value_parser = parse_size, default_value_t = DEFAULT_MAX_VALIDATOR_MEMORY)]
    pub(super) max_validator_memory: u64,
    #[command(flatten)]
    pub(super) container: ContainerArgs,
    /// Worker threads (0 = one per CPU; at most 1024)
    #[arg(
        help_heading = "Limits",
        display_order = 880,
        long,
        value_name = "N",
        value_parser = parse_threads,
        default_value_t = 0
    )]
    pub(super) threads: usize,
    /// Bytes read per chunk for parallel scanning
    #[arg(help_heading = "Limits", display_order = 890, long, value_name = "SIZE", value_parser = parse_size, default_value = "4M")]
    pub(super) chunk_size: u64,

    // ---- Display ---------------------------------------------------------
    /// Print only findings, warnings and errors
    #[arg(
        help_heading = "Display",
        display_order = 910,
        short = 'q',
        long,
        conflicts_with = "verbose"
    )]
    pub(super) quiet: bool,
    /// More detail: -v lists rejected candidates, -vv adds offsets and signature matches
    #[arg(help_heading = "Display", display_order = 920, short = 'v', long, action = clap::ArgAction::Count)]
    pub(super) verbose: u8,
    /// Append a plain-text copy of the run (no colour) to this file
    #[arg(
        help_heading = "Display",
        display_order = 930,
        long,
        value_name = "FILE"
    )]
    pub(super) log_file: Option<PathBuf>,
    /// The `--config` file, for the summary (set after parsing).
    #[arg(skip)]
    pub(super) config_file: Option<PathBuf>,
}

impl ScanArgs {
    /// D-169: limits where 0 has always meant "the default", unlike the
    /// options where 0 means unlimited. Each is warned about; a later
    /// release will reject 0 for them.
    pub(super) fn zero_meaning_default(&self) -> Vec<&'static str> {
        [
            ("--max-candidates", self.max_candidates),
            ("--max-validator-memory", self.max_validator_memory),
        ]
        .into_iter()
        .filter_map(|(flag, value)| (value == 0).then_some(flag))
        .collect()
    }

    /// Derive the per-method switches from `--recover` and check every
    /// combination clap cannot express. `matches` are this subcommand's
    /// matches; only options typed on the command line count as given.
    pub(super) fn finish(
        &mut self,
        matches: &ArgMatches,
    ) -> Result<(), (clap::error::ErrorKind, String)> {
        use clap::error::ErrorKind::{ArgumentConflict, InvalidValue, MissingRequiredArgument};
        if let Some(path) = &self.signatures {
            if self.report_schema == 1 {
                return Err((
                    ArgumentConflict,
                    "--signatures needs report schema 2: schema 1 has no `custom` type".to_string(),
                ));
            }
            let loaded = crate::signatures::custom::load(path).map_err(|e| (InvalidValue, e))?;
            self.custom_signatures = Some(std::sync::Arc::new(loaded));
        }
        let given = |id: &str| matches.value_source(id) == Some(ValueSource::CommandLine);
        self.recover.sort_unstable();
        self.recover.dedup();
        let has = |method| self.recover.contains(&method);

        self.metadata_orphans = has(RecoverMethod::Orphans);
        self.metadata = has(RecoverMethod::Metadata)
            || has(RecoverMethod::NtfsHistory)
            || self.metadata_orphans;
        self.metadata_history = if has(RecoverMethod::NtfsHistory) {
            self.history_sources.clone()
        } else {
            Vec::new()
        };
        self.fragment_recovery = has(RecoverMethod::Fragments) || has(RecoverMethod::Images);
        self.image_reassembly = has(RecoverMethod::Images);
        self.index_reassembly = has(RecoverMethod::Index);
        self.free_stream = has(RecoverMethod::FreeStream);

        if given("history_sources") && !has(RecoverMethod::NtfsHistory) {
            return Err((
                MissingRequiredArgument,
                "--history-sources only applies to --recover ntfs-history".to_string(),
            ));
        }
        let fragment_options = [
            ("max_gap", "--fragment-max-gap"),
            ("max_frag_candidates", "--fragment-max-candidates"),
            ("frag_time_limit", "--fragment-time-limit"),
            ("max_fragments", "--fragment-max-pieces"),
        ];
        for (id, flag) in fragment_options {
            // D-832: the time limit is the index method's as well.
            let (used, methods) = if id == "frag_time_limit" {
                (
                    self.fragment_recovery || self.index_reassembly,
                    "fragments, images or index",
                )
            } else {
                (self.fragment_recovery, "fragments (or images)")
            };
            if given(id) && !used {
                return Err((
                    MissingRequiredArgument,
                    format!("{flag} only applies to --recover {methods}"),
                ));
            }
        }
        if self.max_fragments > DEFAULT_MAX_FRAGMENTS as u64
            && self.validate != ValidationMode::Decode
        {
            return Err((
                MissingRequiredArgument,
                format!(
                    "--fragment-max-pieces above {DEFAULT_MAX_FRAGMENTS} needs --validate decode"
                ),
            ));
        }
        // D-298: a usage error (exit 2) before anything is opened, as
        // `docs/USAGE.md` promises for contradictions.
        if self.no_fs && matches!(self.mode, ScanMode::Unallocated | ScanMode::Allocated) {
            return Err((
                ArgumentConflict,
                "--no-fs is incompatible with --mode unallocated/allocated".to_string(),
            ));
        }
        // D-651: `--no-fs` scans the whole image, so a volume choice would be
        // silently ignored.
        if self.no_fs && (self.offset.is_some() || self.partition.is_some()) {
            let flag = if self.offset.is_some() {
                "--offset"
            } else {
                "--partition"
            };
            return Err((
                ArgumentConflict,
                format!(
                    "--no-fs scans the whole image as raw bytes and cannot be used with {flag}"
                ),
            ));
        }
        for method in &self.recover {
            if self.no_fs && method.needs_filesystem() {
                return Err((
                    ArgumentConflict,
                    format!(
                        "--recover {} reads the filesystem and cannot be used with --no-fs",
                        method.name()
                    ),
                ));
            }
            if self.mode == ScanMode::Allocated && method.needs_free_space() {
                return Err((
                    ArgumentConflict,
                    format!(
                        "--recover {} works on free space and cannot be used with --mode allocated",
                        method.name()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// The methods given with `--recover`, as typed, for the run summary.
    pub(super) fn recover_names(&self) -> Vec<&'static str> {
        self.recover.iter().map(|method| method.name()).collect()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::scan::DEFAULT_FRAG_TIME_LIMIT_MS;

    /// Defaults written as text in the definitions must match the constants
    /// the engine uses.
    #[test]
    fn text_defaults_match_the_engine_constants() {
        assert_eq!(
            parse_fragment_time_limit("5m"),
            Ok(DEFAULT_FRAG_TIME_LIMIT_MS)
        );
        assert_eq!(parse_whole_seconds("0"), Ok(scan::DEFAULT_TIME_BUDGET_SECS));
    }

    #[test]
    fn durations_parse_for_both_duration_options() {
        assert_eq!(parse_whole_seconds("90"), Ok(90));
        assert_eq!(parse_whole_seconds("2m"), Ok(120));
        assert!(parse_whole_seconds("1500ms").is_err());
        assert_eq!(parse_fragment_time_limit("250ms"), Ok(250));
        assert_eq!(parse_fragment_time_limit("2"), Ok(2000));
        assert!(parse_fragment_time_limit("0ms").is_err());
        assert!(parse_fragment_time_limit("11m").is_err());
    }
}
