//! Terminal presentation for the command line.
//!
//! Everything the tool shows lives here; the engine never prints. Callers use
//! a small facade ([`banner`], [`info`], [`success`], [`warn`], [`error`],
//! [`finding`], [`phase`], [`results_table`], [`footer`], ...) and one
//! renderer thread owns both standard streams.
//!
//! * **Streams.** The banner, log lines, progress, findings, tables and the
//!   footer go to stderr. stdout carries only command output (`info`,
//!   `signatures`) and, with `--json`, one JSON object per finding.
//! * **Hot paths.** The scan only increments atomic counters. A phase hands the
//!   renderer a probe that reads them; the renderer samples it about ten times
//!   a second. Log calls check an atomic verbosity before formatting.
//! * **Default sink.** Until [`init`] runs every call is a no-op (except
//!   [`out_text`] and [`urgent`], which write directly), so library users and
//!   tests print nothing.
//! * **Plain output.** Colour is `anstyle` text; the output stream strips it
//!   when colour is off, so a pipe, `NO_COLOR` and the `--log-file` never see
//!   an escape sequence. Without a terminal there is no banner and no status
//!   line.
//! * **Characters.** Everything is ASCII except the window banner, which uses
//!   block and box-drawing characters and is shown only on a terminal that is
//!   known to draw them (D-134, `term::CharsetPolicy`); every other
//!   terminal gets the ASCII banner, and `--no-banner` removes it.
//! * **Layouts.** A terminal gets the designed layout (green headings as wide
//!   as the results table, a column header above the findings, blank lines
//!   between the parts). A pipe and the log file keep the plain one that
//!   scripts read: narrower rules, a `Version` and a `Started` row, no header.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

mod banner;
mod hint;
mod lines;
mod render;
mod status;
mod table;
pub(crate) mod term;

pub use status::Unit;
pub use table::TypeRow;
pub use term::ColorMode;

use anyhow::{Context, Result};
use std::collections::HashSet;
use std::fmt;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How much a run prints. Warnings, errors and findings are shown at every
/// level; `Quiet` hides everything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verbosity {
    /// `-q`: findings, warnings and errors only.
    Quiet,
    /// Default: also the banner, configuration, progress and summary.
    Normal,
    /// `-v`: also every rejected candidate.
    Verbose,
    /// `-vv` or `--debug`: also offsets and signature matches.
    Debug,
}

impl Verbosity {
    /// Combine `-q`, the number of `-v` flags and `--debug`.
    pub fn from_flags(quiet: bool, verbose: u8, debug: bool) -> Self {
        if quiet {
            Self::Quiet
        } else if debug || verbose >= 2 {
            Self::Debug
        } else if verbose == 1 {
            Self::Verbose
        } else {
            Self::Normal
        }
    }
}

/// What kind of line a message is; it selects the tag and the colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// `[ERROR]` red: the run failed.
    Error,
    /// `[!]` yellow: evidence may be incomplete.
    Warn,
    /// `[*]` blue: progress and facts.
    Info,
    /// `[+]` green: a step finished well.
    Success,
    /// `[-]` dim red: a candidate was rejected (`-v`).
    Negative,
    /// `[DEBUG]` dim magenta: offsets and signature matches (`-vv`).
    Debug,
}

impl Level {
    fn visible(self, verbosity: Verbosity) -> bool {
        match self {
            Self::Error | Self::Warn => true,
            Self::Info | Self::Success => verbosity >= Verbosity::Normal,
            Self::Negative => verbosity >= Verbosity::Verbose,
            Self::Debug => verbosity >= Verbosity::Debug,
        }
    }
}

/// Display options, set once by [`init`].
#[derive(Clone, Debug)]
pub struct Config {
    /// `--color`.
    pub color: ColorMode,
    /// `--no-color`: wins over everything else.
    pub no_color: bool,
    /// `--no-banner`.
    pub no_banner: bool,
    /// `-q`, `-v`, `-vv`, `--debug`.
    pub verbosity: Verbosity,
    /// `--json`: one JSON object per finding on stdout.
    pub json: bool,
    /// `--log-file`: a plain-text copy of the run (appended).
    pub log_file: Option<PathBuf>,
    /// `--debug`: full error chains and backtraces.
    pub debug: bool,
    /// D-253: hold the log until [`release_log`], because the run has not yet
    /// checked the log path against the files behind the image it opens.
    pub hold_log: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            color: ColorMode::Auto,
            no_color: false,
            no_banner: false,
            verbosity: Verbosity::Normal,
            json: false,
            log_file: None,
            debug: false,
            hold_log: false,
        }
    }
}

/// How the value of a key/value row is coloured on a terminal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    /// The terminal's own colour.
    #[default]
    Plain,
    /// Green: the run, or this part of it, went well.
    Good,
    /// Yellow: something needs a look.
    Warn,
}

/// One row of a key/value block (`Status     : finished`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The label, shown in bold.
    pub key: String,
    /// The text after the colon.
    pub value: String,
    /// How the value is coloured.
    pub tone: Tone,
}

impl Row {
    /// A row with an uncoloured value.
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            tone: Tone::Plain,
        }
    }

    /// The same row with its value coloured by `tone`.
    #[must_use]
    pub fn toned(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
}

impl From<(String, String)> for Row {
    fn from((key, value): (String, String)) -> Self {
        Self::new(key, value)
    }
}

/// Which block a [`Event::Block`] is; it selects the layout on a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockKind {
    /// The run configuration under the banner.
    Config,
    /// The closing summary.
    Summary,
}

impl BlockKind {
    fn title(self) -> &'static str {
        match self {
            Self::Config => "Run configuration",
            Self::Summary => "Summary",
        }
    }
}

/// One carved file as the UI shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// Type label such as `JPEG`.
    pub kind: String,
    /// Byte offset of the file in the source image.
    pub offset: u64,
    /// Size of the carved file in bytes.
    pub size: u64,
    /// Validity class: `verified`, `structural`, `suspect`, `partial` or
    /// `repaired`.
    pub validity: String,
    /// Path of the file relative to the output directory.
    pub path: String,
}

/// A snapshot of a running phase, read by the renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Units done so far (bytes or items).
    pub done: u64,
    /// A secondary live count (candidates found, files written); `0` if none.
    pub hits: u64,
}

/// Describes one progress phase.
#[derive(Clone, Copy, Debug)]
pub struct PhaseSpec {
    /// Name shown on the status line, e.g. `Scanning`.
    pub label: &'static str,
    /// What `done` and `total` count.
    pub unit: Unit,
    /// Total units, `0` if unknown (shown as complete).
    pub total: u64,
    /// Name of the secondary counter, e.g. `candidates`.
    pub hits_label: Option<&'static str>,
}

struct Phase {
    id: u64,
    spec: PhaseSpec,
    probe: Box<dyn Fn() -> Counters + Send>,
}

/// Keeps a phase on the status line; dropping it removes the line.
#[derive(Debug)]
pub struct PhaseGuard {
    id: u64,
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        if self.id != 0 {
            send(Event::PhaseEnd(self.id));
        }
    }
}

/// Suppresses [`finding`] while alive; see [`mute_findings`].
#[derive(Debug)]
pub struct MuteGuard {
    active: bool,
}

impl Drop for MuteGuard {
    fn drop(&mut self) {
        if self.active {
            if let Some(sink) = SINK.get() {
                sink.muted.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

enum Event {
    Log {
        unix: u64,
        level: Level,
        text: String,
    },
    Hint(String),
    Finding(Finding),
    Banner,
    Block {
        kind: BlockKind,
        rows: Vec<Row>,
    },
    Table(Vec<TypeRow>),
    Ending(u64),
    Data(String),
    PhaseStart(Phase),
    PhaseEnd(u64),
    /// D-253: the held log may be written, to this newly created file or to
    /// the one opened at start.
    LogRelease(Option<std::fs::File>),
    Shutdown(mpsc::Sender<()>),
}

/// State the renderer thread and the facade both read.
#[derive(Debug, Default)]
struct Shared {
    /// A stop was requested (first Ctrl+C); the status line says so.
    stopping: AtomicBool,
    /// Columns the visible status line occupies (`0` when none).
    status_cols: AtomicUsize,
    /// D-342: a producer gave up waiting for room; later display events are
    /// dropped at once until the renderer empties the queue.
    congested: AtomicBool,
    /// D-342: display events dropped since the renderer last said so.
    dropped: AtomicU64,
    /// D-342: phases whose end event was dropped, so the renderer still
    /// clears their status line.
    ended: Mutex<Vec<u64>>,
    /// D-649: a write to `--log-file` failed, so the log stops short.
    log_failed: AtomicBool,
}

#[derive(Clone, Copy)]
struct Settings {
    color: bool,
    tty: bool,
    interactive: bool,
    banner: bool,
    /// The banner may use block and box-drawing characters.
    charset: term::Charset,
    /// The designed layout: a terminal, and not `-q`.
    rich: bool,
}

struct Sink {
    tx: SyncSender<Event>,
    shared: Arc<Shared>,
    verbosity: Verbosity,
    color: bool,
    json: bool,
    interactive: bool,
    debug: bool,
    muted: AtomicUsize,
    announced: Mutex<HashSet<String>>,
    /// D-253: a held log file that did not exist at start, created only when
    /// the log is released.
    held_log: Mutex<Option<PathBuf>>,
}

static SINK: OnceLock<Sink> = OnceLock::new();
static NEXT_PHASE: AtomicU64 = AtomicU64::new(1);
/// D-527: the held log's path was refused (it would become a segment of the
/// image), so a run that ends without releasing it does not create it.
static HELD_LOG_REFUSED: AtomicBool = AtomicBool::new(false);

/// D-527: never create the held log (see `HELD_LOG_REFUSED`).
pub fn refuse_held_log() {
    HELD_LOG_REFUSED.store(true, Ordering::SeqCst);
}

pub(crate) fn held_log_refused() -> bool {
    HELD_LOG_REFUSED.load(Ordering::SeqCst)
}

/// Events the channel holds before a producer waits for the renderer.
const QUEUE_DEPTH: usize = 4096;

/// How long [`shutdown`] waits for the renderer to drain its queue.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// D-342: how long a producer waits for room in a full queue before it
/// drops a display event. Scan workers report through the UI, so a renderer
/// stuck on a stalled terminal or pipe must not stop them.
const PRODUCER_WAIT: Duration = Duration::from_millis(250);

/// How often a waiting producer retries a full queue.
const PRODUCER_RETRY: Duration = Duration::from_millis(2);

/// D-342: queue a display event without blocking for long. A full queue is
/// retried for at most `wait`; then the event is dropped and counted, and,
/// when `routine`, the queue is marked congested so later routine events are
/// dropped at once instead of each waiting again. An urgent event (the fatal
/// error) waits its full time even then. Returns whether the event was queued.
fn offer(tx: &SyncSender<Event>, shared: &Shared, event: Event, routine: bool) -> bool {
    let wait = if routine {
        PRODUCER_WAIT
    } else {
        SHUTDOWN_WAIT
    };
    let mut event = match tx.try_send(event) {
        Ok(()) => return true,
        Err(TrySendError::Disconnected(_)) => return false,
        Err(TrySendError::Full(back)) => back,
    };
    if !routine || !shared.congested.load(Ordering::SeqCst) {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            std::thread::sleep(PRODUCER_RETRY);
            match tx.try_send(event) {
                Ok(()) => return true,
                Err(TrySendError::Disconnected(_)) => return false,
                Err(TrySendError::Full(back)) => event = back,
            }
        }
        if routine {
            shared.congested.store(true, Ordering::SeqCst);
        }
    }
    if let Event::PhaseEnd(id) = event {
        if let Ok(mut ended) = shared.ended.lock() {
            ended.push(id);
        }
    }
    shared.dropped.fetch_add(1, Ordering::SeqCst);
    false
}

impl Sink {
    fn offer(&self, event: Event) -> bool {
        offer(&self.tx, &self.shared, event, true)
    }
}

fn send(event: Event) {
    if let Some(sink) = SINK.get() {
        sink.offer(event);
    }
}

/// D-523: open the `--log-file` for appending. A new log is created
/// owner-only (0600 before the umask), like every other output; the log
/// names the evidence and what was found in it. A symbolic link at the path
/// is refused rather than followed (on Unix by the open itself), so a link
/// planted where the log goes cannot redirect it. An existing file keeps its
/// mode: the user created it and chose who may read it.
pub(crate) fn open_log_file(path: &std::path::Path) -> Result<std::fs::File> {
    open_log(path, true)
}

fn open_existing_log_file(path: &std::path::Path) -> Result<std::fs::File> {
    open_log(path, false)
}

fn open_log(path: &std::path::Path, create: bool) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(create).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(crate::util::OUTPUT_FILE_MODE);
        // D-648: without blocking, so a FIFO named as the log is refused
        // below instead of blocking the open until something reads it.
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(i32::try_from(flags.bits()).unwrap_or(0));
    }
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        anyhow::bail!(
            "cannot open log file '{}': it is a symbolic link, which is not followed",
            path.display()
        );
    }
    let file = options.open(path).map_err(|error| {
        let meta = std::fs::symlink_metadata(path);
        let link = meta.as_ref().is_ok_and(|m| m.file_type().is_symlink());
        if is_stream(meta.as_ref().ok()) {
            // A FIFO with no reader answers `ENXIO` to a non-blocking open.
            anyhow::anyhow!(
                "cannot open log file '{}': it is {}",
                path.display(),
                crate::util::NOT_A_FILE_OR_DEVICE
            )
        } else if link {
            anyhow::anyhow!(
                "cannot open log file '{}': it is a symbolic link, which is not followed",
                path.display()
            )
        } else {
            anyhow::Error::from(error).context(format!("cannot open log file '{}'", path.display()))
        }
    })?;
    #[cfg(unix)]
    crate::util::refuse_stream(&file)
        .and_then(|()| crate::util::clear_nonblock(&file))
        .with_context(|| format!("cannot open log file '{}'", path.display()))?;
    Ok(file)
}

/// D-648: whether `meta` is a FIFO or a socket.
fn is_stream(meta: Option<&std::fs::Metadata>) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        meta.is_some_and(|m| m.file_type().is_fifo() || m.file_type().is_socket())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

/// D-253: write the held log from now on. Call once the log path has been
/// checked against every file behind the opened image. A missing log file is
/// created here, so an unwritable path is still an error.
pub fn release_log() -> Result<()> {
    let Some(sink) = SINK.get() else {
        return Ok(());
    };
    let created = match sink.held_log.lock().ok().and_then(|mut held| held.take()) {
        Some(path) => Some(open_log_file(&path)?),
        None => None,
    };
    let _ = sink.tx.send(Event::LogRelease(created));
    Ok(())
}

/// Install the UI for this process: decide colour and interactivity, open
/// the log file and start the renderer thread. Later calls do nothing.
pub fn init(config: Config) -> Result<()> {
    if SINK.get().is_some() {
        return Ok(());
    }
    let tty = std::io::stderr().is_terminal();
    let policy = term::ColorPolicy::from_env(config.color, config.no_color, tty);
    let color = policy.enabled();
    let quiet = config.verbosity == Verbosity::Quiet;
    let interactive = tty && !policy.term_dumb && !quiet;
    let forced_color = color && config.color == ColorMode::Always;
    let banner = !config.no_banner && !quiet && ((tty && !policy.term_dumb) || forced_color);
    let charset = term::CharsetPolicy::from_env(tty).charset();
    // D-253: a held log is not written before release. An existing file is
    // opened now (so an unwritable one is still an error up front) but not
    // written; a missing one is not created, because a new file next to a
    // split image could become one of its segments.
    let mut held_path = None;
    let log = match config.log_file.as_deref() {
        None => render::LogTarget::None,
        Some(path) if !config.hold_log => render::LogTarget::Open(open_log_file(path)?),
        Some(path) if path.exists() => render::LogTarget::Held {
            file: Some(open_existing_log_file(path)?),
            path: path.to_path_buf(),
        },
        Some(path) => {
            held_path = Some(path.to_path_buf());
            render::LogTarget::Held {
                file: None,
                path: path.to_path_buf(),
            }
        }
    };
    let shared = Arc::new(Shared::default());
    let (tx, rx) = mpsc::sync_channel(QUEUE_DEPTH);
    let settings = Settings {
        color,
        tty,
        interactive,
        banner,
        charset,
        rich: tty && !quiet,
    };
    let renderer = render::Renderer::new(settings, Arc::clone(&shared), log);
    std::thread::Builder::new()
        .name("lazare-ui".to_string())
        .spawn(move || renderer.run(&rx))
        .context("cannot start the display thread")?;
    let sink = Sink {
        tx,
        shared,
        verbosity: config.verbosity,
        color,
        json: config.json,
        interactive,
        debug: config.debug,
        muted: AtomicUsize::new(0),
        announced: Mutex::new(HashSet::new()),
        held_log: Mutex::new(held_path),
    };
    if SINK.set(sink).is_ok() {
        install_panic_hook(config.debug);
    }
    Ok(())
}

/// D-649: whether a write to `--log-file` failed during the run (the log
/// stops short). Read it after [`shutdown`], which writes the last lines.
pub fn log_failed() -> bool {
    SINK.get()
        .is_some_and(|sink| sink.shared.log_failed.load(Ordering::SeqCst))
}

/// Drain the queue and stop the renderer. Call once before the process exits;
/// it waits at most two seconds.
pub fn shutdown() {
    let Some(sink) = SINK.get() else {
        return;
    };
    let (ack_tx, ack_rx) = mpsc::channel();
    // D-203: a renderer stuck on a stalled stderr (a paused pager, a full
    // pipe) leaves the queue full; a blocking send here would keep the
    // process from exiting after its report was written. The whole shutdown,
    // send included, now takes at most SHUTDOWN_WAIT.
    let deadline = std::time::Instant::now() + SHUTDOWN_WAIT;
    let mut event = Event::Shutdown(ack_tx);
    loop {
        match sink.tx.try_send(event) {
            Ok(()) => {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let _ = ack_rx.recv_timeout(left);
                return;
            }
            Err(mpsc::TrySendError::Full(back)) => {
                if std::time::Instant::now() >= deadline {
                    return;
                }
                event = back;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(mpsc::TrySendError::Disconnected(_)) => return,
        }
    }
}

/// Whether lines of `level` are printed under the current verbosity.
pub fn enabled(level: Level) -> bool {
    SINK.get().is_some_and(|sink| level.visible(sink.verbosity))
}

/// Whether the run was started with `-vv` or `--debug`.
pub fn debug_enabled() -> bool {
    enabled(Level::Debug)
}

/// Whether `--json` asked for NDJSON on stdout.
pub fn json_enabled() -> bool {
    SINK.get().is_some_and(|sink| sink.json)
}

fn unix_now() -> u64 {
    crate::util::unix_timestamp()
}

/// Print one log line. The text is formatted only when the level is visible.
pub fn log(level: Level, args: fmt::Arguments<'_>) {
    let Some(sink) = SINK.get() else {
        return;
    };
    if !level.visible(sink.verbosity) {
        return;
    }
    let text = fmt::format(args);
    sink.offer(Event::Log {
        unix: unix_now(),
        level,
        text,
    });
}

/// `[*]` progress and facts.
pub fn info(args: fmt::Arguments<'_>) {
    log(Level::Info, args);
}

/// `[+]` a step finished well.
pub fn success(args: fmt::Arguments<'_>) {
    log(Level::Success, args);
}

/// `[-]` a candidate was rejected (`-v`).
pub fn negative(args: fmt::Arguments<'_>) {
    log(Level::Negative, args);
}

/// `[!]` evidence may be incomplete.
pub fn warn(args: fmt::Arguments<'_>) {
    log(Level::Warn, args);
}

/// `[ERROR]` the run failed.
pub fn error(args: fmt::Arguments<'_>) {
    log(Level::Error, args);
}

/// `[DEBUG]` offsets and signature matches (`-vv`).
pub fn debug(args: fmt::Arguments<'_>) {
    log(Level::Debug, args);
}

/// Print a line immediately from the calling thread, bypassing the queue.
///
/// This is for the paths that cannot wait for the renderer: the interrupt
/// handler (the third Ctrl+C exits at once), a panic, and an error before the
/// UI exists. It clears the status line first and never blocks on the
/// renderer. Without [`init`] it prints plain text.
pub fn urgent(level: Level, text: &str) {
    let (color, cols, verbosity) = SINK.get().map_or((false, 0, Verbosity::Normal), |sink| {
        (
            sink.color,
            sink.shared.status_cols.swap(0, Ordering::SeqCst),
            sink.verbosity,
        )
    });
    if level.visible(verbosity) {
        render::write_urgent(color, cols, level, unix_now(), text);
    }
}

/// Mark the status line as stopping (the first Ctrl+C was received).
pub fn set_stopping() {
    if let Some(sink) = SINK.get() {
        sink.shared.stopping.store(true, Ordering::SeqCst);
    }
}

/// Show the logo, version, tagline and disclaimer. Printed only on a
/// terminal (or with `--color always`), and never with `--no-banner` or `-q`.
/// The window banner (block and box-drawing characters) is for a terminal that
/// is known to draw them and is wide enough; any other gets the ASCII one.
pub fn banner() {
    send(Event::Banner);
}

/// Print the run configuration as an aligned key/value block. The `Version`
/// and `Started` rows are shown on a terminal only when it has no banner (the
/// banner carries the version and the closing line the date); a pipe and the
/// log file always get them.
pub fn config(rows: Vec<(String, String)>) {
    if !enabled(Level::Info) {
        return;
    }
    let mut rows: Vec<Row> = rows.into_iter().map(Row::from).collect();
    rows.push(Row::new("Started", term::date_time(unix_now())));
    send(Event::Block {
        kind: BlockKind::Config,
        rows,
    });
}

/// Print one finding: `[+] JPEG  0x0000a000 (40960)  12.3 KiB  structural  name`.
/// Shown at every verbosity, once per file, and not while findings are muted.
pub fn finding(finding: &Finding) {
    let Some(sink) = SINK.get() else {
        return;
    };
    if sink.muted.load(Ordering::SeqCst) > 0 {
        return;
    }
    if let Ok(mut seen) = sink.announced.lock() {
        seen.insert(finding.path.clone());
    }
    // D-342: a dropped finding is not marked shown, so the closing list
    // (`findings_not_shown`) offers it again.
    if !sink.offer(Event::Finding(finding.clone())) {
        if let Ok(mut seen) = sink.announced.lock() {
            seen.remove(&finding.path);
        }
    }
}

/// Print every finding that [`finding`] has not shown yet (files merged or
/// recovered by a later pass), so the list always equals the report.
pub fn findings_not_shown(all: &[Finding]) {
    let Some(sink) = SINK.get() else {
        return;
    };
    for item in all {
        let fresh = sink
            .announced
            .lock()
            .is_ok_and(|mut seen| seen.insert(item.path.clone()));
        // D-342: the scan is over here, so this waits for the renderer
        // instead of dropping: the closing list must equal the report.
        if fresh && sink.tx.send(Event::Finding(item.clone())).is_err() {
            return;
        }
    }
}

/// While the guard lives, [`finding`] prints nothing. A nested scan that
/// writes to a scratch directory uses it: its files are announced when they
/// are merged into the real output.
pub fn mute_findings() -> MuteGuard {
    match SINK.get() {
        Some(sink) => {
            sink.muted.fetch_add(1, Ordering::SeqCst);
            MuteGuard { active: true }
        }
        None => MuteGuard { active: false },
    }
}

/// Show a progress phase on the status line until the guard is dropped.
///
/// `probe` is called by the renderer about ten times a second; it should only
/// read atomic counters. Nothing happens, and nothing is sent, when stderr is
/// not a terminal or the run is quiet.
pub fn phase<F>(spec: PhaseSpec, probe: F) -> PhaseGuard
where
    F: Fn() -> Counters + Send + 'static,
{
    let Some(sink) = SINK.get().filter(|sink| sink.interactive) else {
        return PhaseGuard { id: 0 };
    };
    let id = NEXT_PHASE.fetch_add(1, Ordering::SeqCst);
    let phase = Phase {
        id,
        spec,
        probe: Box::new(probe),
    };
    sink.offer(Event::PhaseStart(phase));
    PhaseGuard { id }
}

/// A status line fed by direct calls instead of a probe; see [`status`].
#[derive(Debug)]
pub struct StatusHandle {
    done: Arc<AtomicU64>,
    hits: Arc<AtomicU64>,
    _phase: PhaseGuard,
}

impl StatusHandle {
    /// Publish the latest counts. This is two relaxed stores; the renderer
    /// shows the newest values at its next frame (at most ten a second), so a
    /// loop may call it once per item.
    pub fn update_status(&self, done: u64, hits: u64) {
        self.done.store(done, Ordering::Relaxed);
        self.hits.store(hits, Ordering::Relaxed);
    }
}

/// Show a progress phase that the caller updates with
/// [`StatusHandle::update_status`]; it ends when the handle is dropped. Use
/// [`phase`] instead when the work already keeps atomic counters.
pub fn status(spec: PhaseSpec) -> StatusHandle {
    let done = Arc::new(AtomicU64::new(0));
    let hits = Arc::new(AtomicU64::new(0));
    let probe_done = Arc::clone(&done);
    let probe_hits = Arc::clone(&hits);
    let guard = phase(spec, move || Counters {
        done: probe_done.load(Ordering::Relaxed),
        hits: probe_hits.load(Ordering::Relaxed),
    });
    StatusHandle {
        done,
        hits,
        _phase: guard,
    }
}

/// Print the results table (one row per file type) and its legend.
pub fn results_table(rows: Vec<TypeRow>) {
    if !enabled(Level::Info) {
        return;
    }
    send(Event::Table(rows));
}

/// Print the closing block (elapsed time, bytes scanned, files recovered,
/// output path, ...) followed by `[*] ending @ HH:MM:SS UTC /date/`. Rows are
/// [`Row`]s, or `(key, value)` pairs for plain ones.
pub fn footer<R: Into<Row>>(rows: Vec<R>) {
    if !enabled(Level::Info) {
        return;
    }
    send(Event::Block {
        kind: BlockKind::Summary,
        rows: rows.into_iter().map(Into::into).collect(),
    });
    send(Event::Ending(unix_now()));
}

/// Write text to stdout (command output). Goes through the renderer when
/// there is one, so the status line is cleared first; otherwise it is written
/// directly. A closed pipe is ignored.
pub fn out_text(text: &str) {
    if let Some(sink) = SINK.get() {
        // D-342: command output is the result itself, so it is never
        // dropped; it waits for the renderer like a write to stdout would.
        let _ = sink.tx.send(Event::Data(text.to_string()));
    } else {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
    }
}

/// Write one line to stdout, like `println!`.
///
/// D-294: control characters are written as `\xNN`, as `docs/UI.md` promises
/// for image text, so a volume label or file name cannot drive the terminal.
/// Line breaks inside the text are kept.
pub fn out_line(args: fmt::Arguments<'_>) {
    let raw = fmt::format(args);
    let mut text = String::with_capacity(raw.len() + 1);
    for (index, line) in raw.split('\n').enumerate() {
        if index > 0 {
            text.push('\n');
        }
        text.push_str(&term::sanitize(line));
    }
    text.push('\n');
    out_text(&text);
}

/// D-780: write one JSON document (or one NDJSON line) to stdout. It does
/// not go through [`out_line`], whose `\xNN` and `\u{NNNN}` forms are not
/// JSON escapes: [`term::json_safe`] neutralises the same characters with
/// JSON's own `\uNNNN`, so the output stays valid JSON.
pub fn out_json(json: &str) {
    let mut text = term::json_safe(json).into_owned();
    text.push('\n');
    out_text(&text);
}

/// Print a fatal error: the message, a `hint:` line and, with `--debug`, the
/// whole chain. Works before [`init`] too.
pub fn fatal(err: &anyhow::Error) {
    let message = format!("{err:#}");
    let hint = hint::hint_for(err);
    let Some(sink) = SINK.get() else {
        urgent(Level::Error, &message);
        urgent(Level::Info, &format!("hint: {hint}"));
        return;
    };
    // D-342: the error waits longer than routine lines, but not forever.
    let urgent = |event| offer(&sink.tx, &sink.shared, event, false);
    urgent(Event::Log {
        unix: unix_now(),
        level: Level::Error,
        text: message,
    });
    urgent(Event::Hint(hint.to_string()));
    if sink.debug {
        urgent(Event::Log {
            unix: unix_now(),
            level: Level::Debug,
            text: format!("{err:?}"),
        });
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic payload".to_string())
}

/// Route panics through [`urgent`] so a panic message never lands in the
/// middle of the status line, and keep the backtrace for `--debug`.
fn install_panic_hook(debug: bool) {
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let place = info.location().map_or_else(String::new, |loc| {
            format!(" at {}:{}:{}", loc.file(), loc.line(), loc.column())
        });
        let message = panic_message(info.payload());
        urgent(
            Level::Error,
            &format!("thread '{name}' panicked{place}: {message}"),
        );
        let backtrace = if debug {
            std::backtrace::Backtrace::force_capture()
        } else {
            std::backtrace::Backtrace::capture()
        };
        if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            urgent(Level::Debug, &format!("{backtrace}"));
        }
    }));
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// D-342: with nobody draining the queue, the first producer waits at
    /// most `PRODUCER_WAIT`, later ones drop at once, and a dropped phase end
    /// is kept for the renderer.
    #[test]
    fn d342_a_full_queue_drops_display_events_instead_of_blocking() {
        let (tx, rx) = mpsc::sync_channel(1);
        let shared = Shared::default();
        assert!(offer(&tx, &shared, Event::Banner, true));
        let started = Instant::now();
        assert!(!offer(&tx, &shared, Event::Ending(0), true));
        assert!(started.elapsed() < PRODUCER_WAIT * 4);
        assert!(shared.congested.load(Ordering::SeqCst));
        let quick = Instant::now();
        assert!(!offer(&tx, &shared, Event::PhaseEnd(7), true));
        assert!(quick.elapsed() < PRODUCER_WAIT);
        assert_eq!(shared.dropped.load(Ordering::SeqCst), 2);
        assert_eq!(*shared.ended.lock().unwrap(), vec![7]);
        drop(rx);
        assert!(!offer(&tx, &shared, Event::Banner, true));
    }

    #[test]
    fn verbosity_follows_the_flags() {
        assert_eq!(Verbosity::from_flags(false, 0, false), Verbosity::Normal);
        assert_eq!(Verbosity::from_flags(false, 1, false), Verbosity::Verbose);
        assert_eq!(Verbosity::from_flags(false, 2, false), Verbosity::Debug);
        assert_eq!(Verbosity::from_flags(false, 9, false), Verbosity::Debug);
        assert_eq!(Verbosity::from_flags(false, 0, true), Verbosity::Debug);
        assert_eq!(Verbosity::from_flags(true, 0, false), Verbosity::Quiet);
        assert_eq!(
            Verbosity::from_flags(true, 2, true),
            Verbosity::Quiet,
            "-q wins (the CLI rejects the combination before this)"
        );
    }

    #[test]
    fn levels_appear_at_the_documented_verbosity() {
        let table = [
            (Level::Error, [true, true, true, true]),
            (Level::Warn, [true, true, true, true]),
            (Level::Info, [false, true, true, true]),
            (Level::Success, [false, true, true, true]),
            (Level::Negative, [false, false, true, true]),
            (Level::Debug, [false, false, false, true]),
        ];
        let verbosities = [
            Verbosity::Quiet,
            Verbosity::Normal,
            Verbosity::Verbose,
            Verbosity::Debug,
        ];
        for (level, expected) in table {
            for (verbosity, want) in verbosities.iter().zip(expected) {
                assert_eq!(
                    level.visible(*verbosity),
                    want,
                    "{level:?} at {verbosity:?}"
                );
            }
        }
    }

    #[test]
    fn calls_before_init_are_inert() {
        // No sink in the unit-test process: nothing is printed or panics.
        info(format_args!("ignored"));
        warn(format_args!("ignored"));
        finding(&Finding {
            kind: "JPEG".into(),
            offset: 0,
            size: 1,
            validity: "structural".into(),
            path: "a.jpg".into(),
        });
        findings_not_shown(&[]);
        let _guard = phase(
            PhaseSpec {
                label: "Scanning",
                unit: Unit::Bytes,
                total: 1,
                hits_label: None,
            },
            Counters::default,
        );
        let _mute = mute_findings();
        assert!(!enabled(Level::Error));
        assert!(!json_enabled());
        shutdown();
    }

    #[test]
    fn a_pushed_status_reaches_the_probe_the_renderer_polls() {
        // Without init there is no renderer, but the handle still keeps what
        // it was given, so a caller never needs to know whether a UI exists.
        let handle = status(PhaseSpec {
            label: "Writing",
            unit: Unit::Items,
            total: 10,
            hits_label: None,
        });
        handle.update_status(7, 3);
        assert_eq!(handle.done.load(Ordering::Relaxed), 7);
        assert_eq!(handle.hits.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn a_panic_payload_becomes_text() {
        let text: Box<dyn std::any::Any + Send> = Box::new("boom");
        assert_eq!(panic_message(text.as_ref()), "boom");
        let owned: Box<dyn std::any::Any + Send> = Box::new(String::from("owned"));
        assert_eq!(panic_message(owned.as_ref()), "owned");
        let other: Box<dyn std::any::Any + Send> = Box::new(7_u8);
        assert_eq!(panic_message(other.as_ref()), "unknown panic payload");
    }
}
