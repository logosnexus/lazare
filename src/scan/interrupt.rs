//! Cooperative SIGINT/Ctrl-C state for one scan (H-28, H-60, L5).
//!
//! The state is process-global only through the installed handler; each scan
//! owns its `Interrupt` and a completed scan drops the handler target.

use anyhow::{bail, Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// L5/D-122: the SIGINT that gives up on a clean stop. The first asks for a
/// cooperative stop, the second forces the clean unwind (report and cleanup
/// still happen, H-60) and the third leaves at once, because a run blocked
/// where no stop check can run (a read of a hung mount or pipe, a stalled
/// `syncfs`) would otherwise ignore Ctrl-C for ever.
pub(crate) const ESCAPE_SIGNAL: u8 = 3;

/// Exit status of the escape: what a shell reports for a process ended by
/// SIGINT, and what a second signal already returns after its report (Q24).
const ESCAPE_EXIT_CODE: i32 = 130;

#[derive(Debug, Default)]
struct InterruptInner {
    requested: AtomicBool,
    signals: AtomicU8,
    force: AtomicBool,
}

/// Cooperative SIGINT/Ctrl-C state for one scan (H-28, H-60).
///
/// The first signal latches `requested`; every scanner stage polls it and
/// stops taking new work. A second signal latches `force` and returns from the
/// handler without exiting, so the normal unwind still finishes the current
/// output, removes its temporary files and writes the partial report; the CLI
/// then exits 130 (Q24). A third signal is the escape hatch of the handler
/// (`on_sigint`, D-122); the state itself never exits. No process-wide state
/// is shared between scans.
#[derive(Debug, Clone, Default)]
pub struct Interrupt {
    inner: Arc<InterruptInner>,
}

impl Interrupt {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Record one signal and return how many this scan has received so far
    /// (saturating, so a flood of signals cannot wrap the counter back to 0).
    pub(crate) fn request(&self) -> u8 {
        // A compare-exchange loop: `fetch_update` is deprecated on the pinned
        // toolchain and its replacement is newer than the MSRV.
        let mut current = self.inner.signals.load(Ordering::SeqCst);
        let count = loop {
            let next = current.saturating_add(1);
            match self.inner.signals.compare_exchange_weak(
                current,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break next,
                Err(observed) => current = observed,
            }
        };
        self.inner.requested.store(true, Ordering::SeqCst);
        if count >= 2 {
            self.inner.force.store(true, Ordering::SeqCst);
        }
        count
    }

    /// Method.
    pub fn requested(&self) -> bool {
        self.inner.requested.load(Ordering::SeqCst)
    }

    /// H-60: the operator sent a second SIGINT and asked to stop now. The main
    /// thread finishes the report and cleanup, then exits 130.
    pub fn forced(&self) -> bool {
        self.inner.force.load(Ordering::SeqCst)
    }
}

/// H-60: the handler forwards to the latest scan only. A completed scan drops
/// its `Interrupt`, the weak target stops upgrading and a later signal is
/// ignored instead of stopping the next scan.
static INTERRUPT_TARGET: Mutex<Option<Weak<InterruptInner>>> = Mutex::new(None);
static HANDLER_INSTALLED: Mutex<bool> = Mutex::new(false);

/// Forward one signal to the newest scan and return how many signals that scan
/// has received (0 when no scan is live). It only counts: the process exit of
/// the third signal lives in `on_sigint`, so tests can dispatch freely.
pub(crate) fn dispatch_interrupt() -> u8 {
    let target = INTERRUPT_TARGET
        .lock()
        .ok()
        .and_then(|target| target.as_ref().and_then(Weak::upgrade));
    target.map_or(0, |inner| Interrupt { inner }.request())
}

/// L5/D-122: whether the `signals`-th SIGINT of a scan leaves the process.
pub(crate) fn escape_requested(signals: u8) -> bool {
    signals >= ESCAPE_SIGNAL
}

/// D-202: longest the third interrupt waits for its notice to be written.
const ESCAPE_NOTICE_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// L5/D-122: the line the handler prints for the `signals`-th SIGINT of a
/// scan. The first stays silent (the cooperative stop of H-28); the second
/// names what is happening and how to leave sooner; the third says what the
/// exit gives up.
pub(crate) fn signal_notice(signals: u8) -> Option<&'static str> {
    match signals {
        0 | 1 => None,
        2 => Some(
            "lazare: second interrupt: finishing the current output batch and writing the \
             report; interrupt once more to exit at once (temporary files may remain)",
        ),
        _ => Some(
            "lazare: third interrupt: exiting now without a report; '*.tmp*' files may remain \
             in the output directory, and a spooled copy of standard input in the system \
             temporary directory",
        ),
    }
}

/// The process-wide SIGINT handler. It runs on the `ctrlc` thread, not in a
/// signal context, so printing and exiting are allowed; a closed stderr must
/// not panic it, because a dead handler thread would make every later Ctrl-C
/// a no-op.
fn on_sigint() {
    let signals = dispatch_interrupt();
    if signals > 0 {
        // The first signal prints nothing (H-28); the status line shows that
        // the run is stopping.
        crate::ui::set_stopping();
    }
    let Some(notice) = signal_notice(signals) else {
        return;
    };
    if !escape_requested(signals) {
        // Direct write: it must not wait for the renderer thread. D-265: nor
        // may a stalled stderr hold this handler, or the third Ctrl-C would
        // never be seen; the notice goes out from a helper thread.
        let _notice = std::thread::Builder::new()
            .name("lazare-sigint-notice".into())
            .spawn(move || crate::ui::urgent(crate::ui::Level::Warn, notice));
        return;
    }
    // D-202: the escape must not hang on a stalled stderr (a paused pager, a
    // full pipe). The notice is written from a helper thread and the process
    // exits after at most ESCAPE_NOTICE_WAIT whether or not it got out.
    let (done, written) = std::sync::mpsc::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("lazare-escape-notice".into())
        .spawn(move || {
            crate::ui::urgent(crate::ui::Level::Warn, notice);
            let _ = done.send(());
        });
    if spawned.is_ok() {
        let _ = written.recv_timeout(ESCAPE_NOTICE_WAIT);
    }
    std::process::exit(ESCAPE_EXIT_CODE);
}

/// Install the process-wide interrupt handler and return this run's state.
///
/// The OS handler is registered once; every call installs a fresh state and
/// makes it the handler's only target. Library users therefore never share a
/// flag, and a signal aimed at one scan cannot stop a later one (H-60).
pub fn install_interrupt_handler() -> Result<Interrupt> {
    let interrupt = Interrupt::new();
    let Ok(mut target) = INTERRUPT_TARGET.lock() else {
        bail!("cannot install interrupt handler: target state is poisoned")
    };
    *target = Some(Arc::downgrade(&interrupt.inner));
    drop(target);
    let Ok(mut installed) = HANDLER_INSTALLED.lock() else {
        bail!("cannot install interrupt handler: handler state is poisoned")
    };
    if !*installed {
        ctrlc::set_handler(on_sigint).context("cannot install SIGINT/Ctrl-C handler")?;
        *installed = true;
    }
    Ok(interrupt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_counts_signals_and_forces_from_the_second() {
        let interrupt = Interrupt::new();
        assert_eq!(interrupt.request(), 1);
        assert!(interrupt.requested() && !interrupt.forced());
        assert_eq!(interrupt.request(), 2);
        assert!(interrupt.forced());
        assert_eq!(
            interrupt.request(),
            3,
            "counting a third signal never exits"
        );
    }

    #[test]
    fn the_signal_counter_saturates_instead_of_wrapping() {
        let interrupt = Interrupt::new();
        let mut last = 0;
        for _ in 0..400 {
            last = interrupt.request();
        }
        assert_eq!(last, u8::MAX);
        assert!(interrupt.forced(), "a wrapped counter must not clear force");
    }

    #[test]
    fn only_the_third_signal_asks_for_the_escape() {
        assert!(!escape_requested(0));
        assert!(!escape_requested(1));
        assert!(!escape_requested(2), "the second signal must never exit");
        assert!(escape_requested(3));
        assert!(escape_requested(u8::MAX));
    }

    #[test]
    fn the_second_and_third_signals_say_what_happens_next() {
        assert_eq!(signal_notice(0), None);
        assert_eq!(signal_notice(1), None, "the first signal stays silent");
        let second = signal_notice(2).unwrap_or_default();
        assert!(second.contains("once more"), "{second}");
        let third = signal_notice(3).unwrap_or_default();
        assert!(third.contains("without a report"), "{third}");
        assert_eq!(signal_notice(9), signal_notice(3));
    }
}
