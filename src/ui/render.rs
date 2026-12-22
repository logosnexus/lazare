//! The renderer: the one thread that writes to the terminal.
//!
//! It receives [`Event`]s, appends styled text to a buffer and writes the
//! buffer once per batch. The in-place status line is redrawn at most ten
//! times a second with a carriage return and padding (no cursor movement, no
//! hidden cursor), so there is nothing to restore on any exit path.

use super::status::{self, RateEstimator, StatusView};
use super::table::TypeRow;
use super::{
    lines, term, BlockKind, Counters, Event, Finding, Level, Phase, Row, Settings, Shared,
};
use anstream::{AutoStream, StripStream};
use anstyle::{AnsiColor, Style};
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The status line is redrawn at most this often.
const DRAW_INTERVAL: Duration = Duration::from_millis(100);

/// How long to wait for an event when no phase needs redrawing.
const IDLE_WAIT: Duration = Duration::from_secs(3600);

/// Buffered output is written once it reaches this size.
const FLUSH_BYTES: usize = 64 * 1024;

/// Width used for tables and truncation when stderr is not a terminal.
const PIPE_WIDTH: usize = 80;

struct ActivePhase {
    id: u64,
    label: &'static str,
    unit: status::Unit,
    total: u64,
    hits_label: Option<&'static str>,
    probe: Box<dyn Fn() -> Counters + Send>,
    started: Instant,
    rate: RateEstimator,
}

#[derive(PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

/// D-253: the most log text held before release.
const MAX_HELD_LOG: usize = 1 << 20;

/// Where the log file stands when the renderer starts.
pub(super) enum LogTarget {
    None,
    /// Written from the start.
    Open(File),
    /// Held until released; `file` is the existing file opened at start.
    Held {
        file: Option<File>,
        path: PathBuf,
    },
}

enum LogState {
    None,
    Open(StripStream<File>),
    Held {
        file: Option<File>,
        path: PathBuf,
        text: String,
        /// D-299: bytes past [`MAX_HELD_LOG`] that were not kept.
        dropped: usize,
    },
}

pub(super) struct Renderer {
    settings: Settings,
    shared: Arc<Shared>,
    err: AutoStream<io::Stderr>,
    err_dead: bool,
    out_dead: bool,
    log: LogState,
    buf: String,
    log_buf: String,
    phase: Option<ActivePhase>,
    status_cols: usize,
    spinner: usize,
    last_draw: Instant,
    /// A banner is on the screen, so the configuration block leaves out the
    /// rows the banner and the closing line already carry.
    banner_shown: bool,
    /// The column header above the findings has been printed.
    header_shown: bool,
}

/// Rows of the configuration block that a terminal with a banner does not
/// repeat: the banner shows the version, the closing line the date.
const BANNER_ROWS: [&str; 2] = ["Version", "Started"];

fn status_style() -> Style {
    Style::new().fg_color(Some(AnsiColor::Green.into()))
}

impl Renderer {
    pub(super) fn new(settings: Settings, shared: Arc<Shared>, log: LogTarget) -> Self {
        let err = if settings.color {
            AutoStream::always(io::stderr())
        } else {
            AutoStream::never(io::stderr())
        };
        let mut renderer = Self {
            settings,
            shared,
            err,
            err_dead: false,
            out_dead: false,
            log: match log {
                LogTarget::None => LogState::None,
                LogTarget::Open(file) => LogState::Open(StripStream::new(file)),
                LogTarget::Held { file, path } => LogState::Held {
                    file,
                    path,
                    text: String::new(),
                    dropped: 0,
                },
            },
            buf: String::new(),
            log_buf: String::new(),
            phase: None,
            status_cols: 0,
            spinner: 0,
            last_draw: Instant::now(),
            banner_shown: false,
            header_shown: false,
        };
        renderer.log_header();
        renderer
    }

    /// A marker so several runs appended to one log file stay readable.
    fn log_header(&mut self) {
        if !matches!(self.log, LogState::None) {
            let now = crate::util::unix_timestamp();
            self.log_buf.push_str(&format!(
                "# Lazare v{} log started {}\n",
                env!("CARGO_PKG_VERSION"),
                term::date_time(now)
            ));
            self.flush();
        }
    }

    /// Process events until the queue closes or a shutdown arrives.
    pub(super) fn run(mut self, rx: &Receiver<Event>) {
        loop {
            let wait = if self.phase.is_some() && self.settings.interactive {
                DRAW_INTERVAL
            } else {
                IDLE_WAIT
            };
            match rx.recv_timeout(wait) {
                Ok(event) => {
                    if self.handle(event) == Flow::Stop {
                        return;
                    }
                    while let Ok(more) = rx.try_recv() {
                        if self.handle(more) == Flow::Stop {
                            return;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.caught_up();
            self.tick();
            self.flush();
        }
        self.finish();
    }

    fn handle(&mut self, event: Event) -> Flow {
        match event {
            Event::Log { unix, level, text } => self.log_line(level, unix, &text),
            Event::Hint(text) => self.hint(&text),
            Event::Finding(finding) => self.finding(&finding),
            Event::Banner => self.banner(),
            Event::Block { kind, rows } => self.block(kind, &rows),
            Event::Table(rows) => self.table(&rows),
            Event::Ending(unix) => self.ending(unix),
            Event::Data(text) => self.data(&text),
            Event::PhaseStart(phase) => self.start_phase(phase),
            Event::PhaseEnd(id) => self.end_phase(id),
            Event::LogRelease(created) => self.release_log(created),
            Event::Shutdown(ack) => {
                self.finish();
                let _ = ack.send(());
                return Flow::Stop;
            }
        }
        Flow::Continue
    }

    fn width(&self) -> usize {
        if self.settings.tty {
            term::terminal_width()
        } else {
            PIPE_WIDTH
        }
    }

    /// Queue `text` for the terminal and, if `to_log`, for the log file.
    fn emit(&mut self, text: &str, to_log: bool) {
        self.emit_split(text, to_log.then_some(text));
    }

    /// Queue different renderings for the terminal and the log file.
    fn emit_split(&mut self, terminal: &str, log: Option<&str>) {
        self.clear_status();
        self.buf.push_str(terminal);
        if let Some(text) = log {
            self.log_buf.push_str(text);
        }
        if self.buf.len() >= FLUSH_BYTES || self.log_buf.len() >= FLUSH_BYTES {
            self.flush();
        }
    }

    fn log_line(&mut self, level: Level, unix: u64, text: &str) {
        let mut line = String::new();
        lines::log_line(level, unix, text, &mut line);
        self.emit(&line, true);
    }

    fn hint(&mut self, text: &str) {
        let mut line = String::new();
        lines::hint_line(text, &mut line);
        self.emit(&line, true);
    }

    fn finding(&mut self, finding: &Finding) {
        let limit = self.settings.tty.then(|| self.width());
        if self.settings.rich && !self.header_shown {
            self.header_shown = true;
            let mut header = String::from("\n");
            lines::finding_header(limit, &mut header);
            self.emit(&header, false);
        }
        let mut terminal = String::new();
        lines::finding_line(finding, limit, &mut terminal);
        if limit.is_none() {
            self.emit(&terminal, true);
            return;
        }
        let mut full = String::new();
        lines::finding_line(finding, None, &mut full);
        self.emit_split(&terminal, Some(&full));
    }

    fn banner(&mut self) {
        if !self.settings.banner {
            return;
        }
        let version = env!("CARGO_PKG_VERSION");
        let width = self.width();
        let mut text = String::new();
        let window = self.settings.charset == term::Charset::Unicode
            && lines::window_banner_block(version, width, &mut text);
        if !window {
            lines::banner_block(version, width, &mut text);
        }
        self.banner_shown = true;
        self.emit(&text, false);
    }

    fn block(&mut self, kind: BlockKind, rows: &[Row]) {
        let title = kind.title();
        let pairs: Vec<(String, String)> = rows
            .iter()
            .map(|row| (row.key.clone(), row.value.clone()))
            .collect();
        let mut full = String::new();
        lines::block(title, &pairs, None, &mut full);
        if !self.settings.tty {
            self.emit(&full, true);
            return;
        }
        let end = match kind {
            BlockKind::Config => lines::BlockEnd::Blank,
            BlockKind::Summary => lines::BlockEnd::Rule,
        };
        let shown: Vec<Row> = rows
            .iter()
            .filter(|row| {
                !(kind == BlockKind::Config
                    && self.banner_shown
                    && BANNER_ROWS.contains(&row.key.as_str()))
            })
            .cloned()
            .collect();
        let layout = lines::BlockLayout::terminal(self.width().saturating_sub(1), end);
        let mut terminal = String::new();
        lines::block_rows(title, &shown, layout, &mut terminal);
        self.emit_split(&terminal, Some(&full));
    }

    fn table(&mut self, rows: &[TypeRow]) {
        let width = self.width();
        let mut full = String::new();
        lines::table_block(rows, width, &mut full);
        if !self.settings.rich {
            self.emit(&full, true);
            return;
        }
        let mut terminal = String::from("\n");
        let rule_width = lines::terminal_rule_width(width.saturating_sub(1));
        lines::table_block_with(rows, width, rule_width, &mut terminal);
        self.emit_split(&terminal, Some(&full));
    }

    fn ending(&mut self, unix: u64) {
        let mut text = String::new();
        lines::ending_line(unix, &mut text);
        self.emit(&text, true);
    }

    /// stdout: command output and NDJSON. A closed pipe is not an error; the
    /// run goes on and only this stream stops.
    fn data(&mut self, text: &str) {
        if self.out_dead {
            return;
        }
        self.clear_status();
        self.flush();
        let mut stdout = io::stdout().lock();
        let result = stdout
            .write_all(text.as_bytes())
            .and_then(|()| stdout.flush());
        drop(stdout);
        let Err(error) = result else {
            return;
        };
        self.out_dead = true;
        if error.kind() != ErrorKind::BrokenPipe {
            let message =
                format!("stdout is no longer writable ({error}); output on it stops here");
            self.log_line(Level::Warn, crate::util::unix_timestamp(), &message);
        }
    }

    fn start_phase(&mut self, phase: Phase) {
        let Phase { id, spec, probe } = phase;
        self.phase = Some(ActivePhase {
            id,
            label: spec.label,
            unit: spec.unit,
            total: spec.total,
            hits_label: spec.hits_label,
            probe,
            started: Instant::now(),
            rate: RateEstimator::new(0.0),
        });
        // Draw the first frame on the next tick instead of after a full interval.
        self.last_draw = Instant::now()
            .checked_sub(DRAW_INTERVAL)
            .unwrap_or_else(Instant::now);
    }

    /// D-342: the queue is empty, so producers may wait for room again. Say
    /// how many display events were dropped while it was full, and clear the
    /// phases whose end was among them.
    fn caught_up(&mut self) {
        self.shared.congested.store(false, Ordering::SeqCst);
        let ended: Vec<u64> = self
            .shared
            .ended
            .lock()
            .map(|mut ended| std::mem::take(&mut *ended))
            .unwrap_or_default();
        for id in ended {
            self.end_phase(id);
        }
        let dropped = self.shared.dropped.swap(0, Ordering::SeqCst);
        if dropped > 0 {
            self.log_line(
                Level::Warn,
                super::unix_now(),
                &format!(
                    "{dropped} display line(s) were dropped because the terminal or log did not keep up (reports and recovered files are not affected)"
                ),
            );
        }
    }

    fn end_phase(&mut self, id: u64) {
        if self.phase.as_ref().is_some_and(|phase| phase.id == id) {
            self.phase = None;
            self.clear_status();
        }
    }

    /// Redraw the status line when a phase is active and a frame is due.
    fn tick(&mut self) {
        if !self.settings.interactive {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_draw) < DRAW_INTERVAL {
            return;
        }
        let stopping = self.shared.stopping.load(Ordering::SeqCst);
        let width = term::terminal_width();
        let spinner = self.spinner.wrapping_add(1);
        let Some(phase) = self.phase.as_mut() else {
            return;
        };
        let counters = (phase.probe)();
        let elapsed = now.duration_since(phase.started).as_secs_f64();
        let rate = phase.rate.update(elapsed, counters.done);
        let line = status::render_status(
            &StatusView {
                label: phase.label,
                unit: phase.unit,
                done: counters.done,
                total: phase.total,
                rate,
                hits: phase.hits_label.map(|label| (label, counters.hits)),
                spinner,
                stopping,
            },
            width,
        );
        self.spinner = spinner;
        self.last_draw = now;
        self.draw_status(&line);
    }

    fn draw_status(&mut self, line: &str) {
        let cols = line.len();
        self.buf.push('\r');
        self.buf.push_str(&format!(
            "{}{line}{}",
            status_style().render(),
            status_style().render_reset()
        ));
        if self.status_cols > cols {
            self.buf.push_str(&" ".repeat(self.status_cols - cols));
        }
        self.status_cols = self.status_cols.max(cols);
        self.shared
            .status_cols
            .store(self.status_cols, Ordering::SeqCst);
    }

    /// Blank the status line so the next write starts on a clean row.
    fn clear_status(&mut self) {
        if self.status_cols == 0 {
            return;
        }
        self.buf.push('\r');
        self.buf.push_str(&" ".repeat(self.status_cols));
        self.buf.push('\r');
        self.status_cols = 0;
        self.shared.status_cols.store(0, Ordering::SeqCst);
    }

    fn flush(&mut self) {
        if !self.buf.is_empty() {
            if !self.err_dead {
                let result = self
                    .err
                    .write_all(self.buf.as_bytes())
                    .and_then(|()| self.err.flush());
                if result.is_err() {
                    // A closed stderr is not worth dying for; stop writing to it.
                    self.err_dead = true;
                }
            }
            self.buf.clear();
        }
        let mut log_error = None;
        if !self.log_buf.is_empty() {
            match &mut self.log {
                LogState::Open(log) => {
                    let result = log
                        .write_all(self.log_buf.as_bytes())
                        .and_then(|()| log.flush());
                    if let Err(error) = result {
                        self.log = LogState::None;
                        log_error = Some(error);
                    }
                }
                LogState::Held { text, dropped, .. } => {
                    // D-253: kept for release; a run that never releases
                    // has little to say, so the hold is bounded.
                    let room = MAX_HELD_LOG.saturating_sub(text.len());
                    let take = self.log_buf.len().min(room);
                    let cut = (0..=take)
                        .rev()
                        .find(|&i| self.log_buf.is_char_boundary(i))
                        .unwrap_or(0);
                    text.push_str(self.log_buf.get(..cut).unwrap_or_default());
                    // D-299: what did not fit is counted, and the released
                    // log says so instead of losing it silently.
                    *dropped = dropped.saturating_add(self.log_buf.len() - cut);
                }
                LogState::None => {}
            }
            self.log_buf.clear();
        }
        // D-649: a log that can no longer be written is said once, on the
        // terminal (the log itself is closed now), and the run ends with an
        // error exit; it used to stop short without a word.
        if let Some(error) = log_error {
            self.shared.log_failed.store(true, Ordering::SeqCst);
            let message =
                format!("the log file can no longer be written ({error}); nothing more is logged");
            self.log_line(Level::Warn, crate::util::unix_timestamp(), &message);
            self.flush();
        }
    }

    /// D-253: start writing the held log, beginning with what was held.
    ///
    /// D-299: only a held log is released; a second release, or one of a log
    /// that is already open, changes nothing.
    fn release_log(&mut self, created: Option<File>) {
        if !matches!(self.log, LogState::Held { .. }) {
            return;
        }
        let LogState::Held {
            file,
            mut text,
            dropped,
            ..
        } = std::mem::replace(&mut self.log, LogState::None)
        else {
            return;
        };
        if let Some(file) = created.or(file) {
            if dropped > 0 {
                text.push_str(&format!(
                    "[log] {dropped} byte(s) written before the image was checked were not kept\n"
                ));
            }
            self.log = LogState::Open(StripStream::new(file));
            self.log_buf.insert_str(0, &text);
            self.flush();
        }
    }

    fn finish(&mut self) {
        self.phase = None;
        self.clear_status();
        self.flush();
        // D-253: a log never released belongs to a run that stopped before
        // its image was checked. A file that did not exist cannot back the
        // image, so it is created and written; an existing one is left as it
        // was, since it may be one of the image's files.
        if let LogState::Held {
            file: None, path, ..
        } = &self.log
        {
            if super::held_log_refused() {
                return;
            }
            // D-523: through the same opener as a released log (owner-only,
            // no link followed).
            let created = super::open_log_file(path).ok();
            if created.is_some() {
                self.release_log(created);
            }
        }
    }
}

/// Print one log line from the calling thread, without the renderer: clear
/// `status_cols` columns of status line, then write the line to stderr.
pub(super) fn write_urgent(color: bool, status_cols: usize, level: Level, unix: u64, text: &str) {
    let mut line = String::new();
    if status_cols > 0 {
        line.push('\r');
        line.push_str(&" ".repeat(status_cols));
        line.push('\r');
    }
    lines::log_line(level, unix, text, &mut line);
    let mut stream = if color {
        AutoStream::always(io::stderr())
    } else {
        AutoStream::never(io::stderr())
    };
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn renderer(file: File, path: PathBuf) -> Renderer {
        let settings = Settings {
            color: false,
            tty: false,
            interactive: false,
            banner: false,
            charset: super::super::term::Charset::Ascii,
            rich: false,
        };
        Renderer::new(
            settings,
            Arc::new(Shared::default()),
            LogTarget::Held {
                file: Some(file),
                path,
            },
        )
    }

    #[test]
    fn d299_release_is_idempotent_and_marks_what_was_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.log");
        let file = File::create(&path).unwrap();
        let mut r = renderer(file, path.clone());
        r.log_buf.push_str(&"x".repeat(MAX_HELD_LOG + 10));
        r.flush();
        r.release_log(None);
        r.release_log(None);
        r.log_buf.push_str("after the second release\n");
        r.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(" byte(s) written before the image was checked were not kept"));
        assert!(
            text.ends_with("after the second release\n"),
            "a second release turned the log off"
        );
    }
}
