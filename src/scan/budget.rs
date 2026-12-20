//! Time, work and memory budgets shared by every scan stage (`--time-budget`,
//! `--max-work-per-candidate`, `--max-memory`).

use super::*;

/// Wall-clock safety net. Expiry is latched so every stage sees the same stop
/// decision; `--time-budget` results are flagged as nondeterministic.
#[derive(Debug, Clone)]
struct TimeBudget {
    started: Instant,
    limit: Duration,
    expired: Arc<AtomicBool>,
}

impl TimeBudget {
    fn new(started: Instant, limit: Duration) -> Self {
        Self {
            started,
            limit,
            expired: Arc::new(AtomicBool::new(false)),
        }
    }

    fn check(&self) -> bool {
        if !self.limit.is_zero()
            && !self.expired.load(Ordering::Relaxed)
            && self.started.elapsed() > self.limit
        {
            self.expired.store(true, Ordering::Relaxed);
        }
        self.expired.load(Ordering::Relaxed)
    }

    fn expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }
}

/// Combined stop controller for the optional wall-clock budget and SIGINT.
/// Work-unit limits remain separate so their results stay deterministic.
#[derive(Debug, Clone)]
pub(super) struct Stop {
    time: TimeBudget,
    interrupt: Option<Interrupt>,
}

impl Stop {
    pub(super) fn new(started: Instant, limit: Duration, interrupt: Option<Interrupt>) -> Self {
        Self {
            time: TimeBudget::new(started, limit),
            interrupt,
        }
    }

    pub(super) fn check(&self) -> bool {
        self.time.check() || self.interrupted()
    }

    pub(super) fn interrupted(&self) -> bool {
        self.interrupt.as_ref().is_some_and(Interrupt::requested)
    }

    pub(super) fn expired(&self) -> bool {
        self.time.expired()
    }

    /// D-340: a stop that never fires, for the entry points that run without
    /// a scan (fuzz targets, unit tests) and still have to pass one to every
    /// blocking budget wait.
    pub(super) fn never() -> Self {
        Self::new(Instant::now(), Duration::ZERO, None)
    }
}

/// Bytes examined by one candidate's analyzers and validators.
#[derive(Debug)]
pub(super) struct WorkCounter {
    limit: u64,
    used: u64,
}

impl WorkCounter {
    pub(super) fn new(limit: u64) -> Self {
        Self { limit, used: 0 }
    }

    pub(super) fn add(&mut self, bytes: u64) -> bool {
        if bytes > self.limit.saturating_sub(self.used) {
            false
        } else {
            self.used = self.used.saturating_add(bytes);
            true
        }
    }

    pub(super) fn used(&self) -> u64 {
        self.used
    }

    /// A meter over the remaining per-candidate budget (H-44).
    pub(super) fn meter(&self) -> WorkMeter {
        WorkMeter::new(self.limit.saturating_sub(self.used))
    }

    /// Fold analyzer/validator work back into the candidate total.
    pub(super) fn absorb(&mut self, meter: &WorkMeter) {
        self.used = self.used.saturating_add(meter.used());
    }
}

/// Shared byte budget for concurrent working buffers.
///
/// H-08 changed `--max-memory` from a post-hoc cap on retained output into a
/// blocking permit pool. A request larger than the whole budget fails
/// immediately; [`is_fatal`] treats that failure as ending the scan (D-264),
/// and only callers that catch it before it reaches a stage boundary skip
/// one candidate. Otherwise the caller
/// waits until enough permits are available. Threads waiting for growth first
/// release and drop their old buffer, so a worker holding no permit can always
/// make progress.
#[derive(Debug)]
pub(super) struct MemoryBudget {
    limit: u64,
    pub(super) used: Mutex<u64>,
    /// Number of threads currently parked on `changed` (H-42/P8). A release
    /// only signals when this is non-zero; a successful reserve frees nothing
    /// and must not wake anyone.
    pub(super) waiters: AtomicUsize,
    changed: Condvar,
}

/// How often a blocked budget waiter re-checks `Stop` (H-53). 50 ms keeps a
/// SIGINT/time-budget response prompt without burning CPU on a small host.
const BUDGET_WAIT_POLL: Duration = Duration::from_millis(50);

/// D-186 (B4): the process could not allocate memory that `--max-memory`
/// allowed. The scan cannot go on with less, so the error ends it, like an
/// overflow of the accounting.
#[derive(Debug)]
pub(super) struct AllocationFailed(pub(super) String);

impl std::fmt::Display for AllocationFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (the system is out of memory below --max-memory)",
            self.0
        )
    }
}

impl std::error::Error for AllocationFailed {}

/// D-186 (B4): whether a stage error ends the scan instead of skipping one
/// candidate: a failed allocation, a broken accounting, or a reservation that
/// can never fit `--max-memory`. Typed errors are found by type, anywhere in
/// the chain; the text check remains for errors built with `bail!`.
pub(super) fn is_fatal(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<AllocationFailed>().is_some()
            || matches!(
                cause.downcast_ref::<BudgetWaitError>(),
                Some(BudgetWaitError::Overflow(_) | BudgetWaitError::TooLarge(_))
            )
    }) || error.to_string().contains("--max-memory")
}

/// Why an interruptible budget wait returned without a permit (H-53).
#[derive(Debug)]
pub(super) enum BudgetWaitError {
    /// The request can never fit. [`is_fatal`] counts it as fatal; a caller
    /// that wants a per-candidate skip has to handle it itself (D-264).
    TooLarge(String),
    /// The caller's time budget or SIGINT fired while waiting.
    Interrupted,
    /// The `u64` accounting addition overflowed.
    Overflow(String),
}

impl std::fmt::Display for BudgetWaitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(message) | Self::Overflow(message) => f.write_str(message),
            Self::Interrupted => f.write_str("budget wait interrupted"),
        }
    }
}

impl std::error::Error for BudgetWaitError {}

impl MemoryBudget {
    pub(super) fn new(limit: u64) -> Self {
        Self {
            limit,
            used: Mutex::new(0),
            waiters: AtomicUsize::new(0),
            changed: Condvar::new(),
        }
    }

    pub(super) fn limit(&self) -> u64 {
        self.limit
    }

    /// D-340: test-only. Every blocking wait of a scan goes through
    /// [`Self::reserve_interruptible`], so SIGINT and `--time-budget` can end
    /// it.
    #[cfg(test)]
    fn reserve(&self, bytes: u64, what: &str) -> Result<()> {
        self.reserve_impl(bytes, what, None)
            .map_err(anyhow::Error::new)
    }

    /// H-53: a waiter that honours `Stop`. The 50 ms poll makes a SIGINT or
    /// an expired `--time-budget` end a blocked scan instead of hanging it.
    pub(super) fn reserve_interruptible(
        &self,
        bytes: u64,
        what: &str,
        stop: &Stop,
    ) -> std::result::Result<(), BudgetWaitError> {
        self.reserve_impl(bytes, what, Some(stop))
    }

    fn reserve_impl(
        &self,
        bytes: u64,
        what: &str,
        stop: Option<&Stop>,
    ) -> std::result::Result<(), BudgetWaitError> {
        if bytes > self.limit {
            return Err(BudgetWaitError::TooLarge(format!(
                "{what} requires {} which exceeds --max-memory {}",
                human_size(bytes),
                human_size(self.limit)
            )));
        }
        if bytes == 0 {
            return Ok(());
        }
        let mut used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let Some(next) = used.checked_add(bytes) else {
                return Err(BudgetWaitError::Overflow(format!(
                    "{what} would overflow the --max-memory accounting"
                )));
            };
            if next <= self.limit {
                *used = next;
                // A successful reservation consumes capacity; waking other
                // waiters here would only make them re-check and sleep again.
                return Ok(());
            }
            if stop.is_some_and(Stop::check) {
                return Err(BudgetWaitError::Interrupted);
            }
            // Register while holding the mutex so a release cannot slip in
            // between the waiters increment and the actual wait.
            self.waiters.fetch_add(1, Ordering::SeqCst);
            let (guard, _) = self
                .changed
                .wait_timeout(used, BUDGET_WAIT_POLL)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            used = guard;
            self.waiters.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// H-53: give back `held` and acquire `want` without ever sleeping while
    /// holding a permit (no hold-and-wait). A release may unblock other
    /// workers before this waiter sleeps.
    ///
    /// Error contract (H-53 follow-up, L1): `TooLarge` is a precondition
    /// failure returned before the accounting is touched, so the caller still
    /// owns `held` and must keep it armed. `Interrupted` and `Overflow` are
    /// reported after `held` was given back, so the caller must `disarm` its
    /// guard on those. Disarming after `TooLarge` leaked the permit for the
    /// rest of the scan and wedged it on the next untimed reservation.
    pub(super) fn exchange(
        &self,
        held: u64,
        want: u64,
        what: &str,
        stop: &Stop,
    ) -> std::result::Result<(), BudgetWaitError> {
        if want > self.limit {
            return Err(BudgetWaitError::TooLarge(format!(
                "{what} requires {} which exceeds --max-memory {}",
                human_size(want),
                human_size(self.limit)
            )));
        }
        let mut used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *used = used.saturating_sub(held);
        if self.waiters.load(Ordering::SeqCst) > 0 {
            // Our release can be the event another worker is waiting for.
            self.changed.notify_all();
        }
        if want == 0 {
            return Ok(());
        }
        loop {
            let Some(next) = used.checked_add(want) else {
                return Err(BudgetWaitError::Overflow(format!(
                    "{what} would overflow the --max-memory accounting"
                )));
            };
            if next <= self.limit {
                *used = next;
                return Ok(());
            }
            if stop.check() {
                return Err(BudgetWaitError::Interrupted);
            }
            self.waiters.fetch_add(1, Ordering::SeqCst);
            let (guard, _) = self
                .changed
                .wait_timeout(used, BUDGET_WAIT_POLL)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            used = guard;
            self.waiters.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// H-48: non-blocking sibling of [`Self::reserve`]. `Ok(false)` means the
    /// bytes do not fit now; the caller falls back to the drop-and-block path.
    pub(super) fn try_reserve(&self, bytes: u64, what: &str) -> Result<bool> {
        if bytes == 0 {
            return Ok(true);
        }
        let mut used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(next) = used.checked_add(bytes) else {
            bail!("{what} would overflow the --max-memory accounting");
        };
        if next <= self.limit {
            *used = next;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let wake = {
            let mut used = self
                .used
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *used = used.saturating_sub(bytes);
            // Only a release can unblock a waiter. `notify_all` is required:
            // waiters ask for different sizes, and `notify_one` can wake a
            // waiter that still does not fit while a smaller one sleeps.
            self.waiters.load(Ordering::SeqCst) > 0
        };
        if wake {
            self.changed.notify_all();
        }
    }
}

/// H-49/Q21: decoded-chunk cache size charged to `--max-memory`.
///
/// Two 4 MiB discovery windows per worker (the amount a sequential task can
/// reuse), capped at a quarter of the budget with a 256 KiB floor so small
/// budgets keep the historical working set. The scanner subtracts the applied
/// size from the budget before any worker reserves memory.
pub(super) fn container_cache_bytes(threads: usize, max_memory: u64) -> u64 {
    const WINDOW: u64 = 4 * 1024 * 1024;
    const FLOOR: u64 = 256 * 1024;
    let per_thread = (threads.max(1) as u64).saturating_mul(2 * WINDOW);
    per_thread.min(max_memory / 4).max(FLOOR)
}

/// RAII reservation against a [`MemoryBudget`].
#[derive(Debug)]
pub(super) struct BudgetGuard<'a> {
    budget: &'a MemoryBudget,
    pub(super) bytes: u64,
}

impl<'a> BudgetGuard<'a> {
    /// D-340: test-only, like [`MemoryBudget::reserve`].
    #[cfg(test)]
    pub(super) fn reserve(budget: &'a MemoryBudget, bytes: u64, what: &str) -> Result<Self> {
        budget.reserve(bytes, what)?;
        Ok(Self { budget, bytes })
    }

    /// D-340: a blocking reserve that ends when `stop` fires. `Ok(None)` means
    /// the caller was stopped while waiting and holds nothing; a request that
    /// can never fit, or an accounting overflow, is an error.
    pub(super) fn reserve_or_stop(
        budget: &'a MemoryBudget,
        bytes: u64,
        what: &str,
        stop: &Stop,
    ) -> Result<Option<Self>> {
        match Self::reserve_interruptible(budget, bytes, what, stop) {
            Ok(guard) => Ok(Some(guard)),
            Err(BudgetWaitError::Interrupted) => Ok(None),
            Err(error) => Err(anyhow::Error::new(error)),
        }
    }

    /// H-53: blocking reserve that wakes on `Stop`.
    pub(super) fn reserve_interruptible(
        budget: &'a MemoryBudget,
        bytes: u64,
        what: &str,
        stop: &Stop,
    ) -> std::result::Result<Self, BudgetWaitError> {
        budget.reserve_interruptible(bytes, what, stop)?;
        Ok(Self { budget, bytes })
    }

    /// H-53: adopt a permit that [`MemoryBudget::exchange`] already charged.
    pub(super) fn assume(budget: &'a MemoryBudget, bytes: u64) -> Self {
        Self { budget, bytes }
    }

    pub(super) fn held(&self) -> u64 {
        self.bytes
    }

    /// Drop the guard without releasing: the permit was transferred to a
    /// `MemoryBudget::exchange` call (H-53).
    pub(super) fn disarm(&mut self) {
        self.bytes = 0;
    }

    pub(super) fn release(&mut self) {
        if self.bytes != 0 {
            self.budget.release(self.bytes);
            self.bytes = 0;
        }
    }

    /// H-48: extend this guard after a successful [`MemoryBudget::try_reserve`].
    /// The delta was already charged to the budget by that call.
    pub(super) fn absorb(&mut self, bytes: u64) {
        debug_assert!(self.bytes.checked_add(bytes).is_some());
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

impl Drop for BudgetGuard<'_> {
    fn drop(&mut self) {
        if self.bytes != 0 {
            self.budget.release(self.bytes);
        }
    }
}
