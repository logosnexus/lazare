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
    /// D-309: bytes held for the rest of the scan by [`HeldCharge`]. They are
    /// part of `used` and also come off [`Self::limit`], so a request that
    /// only fit before they were pinned fails as too large instead of waiting
    /// for memory that is never given back. Changed under the `used` lock.
    pinned: AtomicU64,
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
            pinned: AtomicU64::new(0),
        }
    }

    /// The most one request can hold: `--max-memory`'s pool less what
    /// [`HeldCharge`]s pin.
    pub(super) fn limit(&self) -> u64 {
        self.limit
            .saturating_sub(self.pinned.load(Ordering::SeqCst))
    }

    fn too_large(&self, bytes: u64, what: &str) -> Option<BudgetWaitError> {
        let limit = self.limit();
        (bytes > limit).then(|| {
            BudgetWaitError::TooLarge(format!(
                "{what} requires {} which exceeds --max-memory {}",
                human_size(bytes),
                human_size(limit)
            ))
        })
    }

    /// D-309: charge `bytes` for the rest of the scan if they fit now.
    ///
    /// D-740: `floor` bytes of the pool must stay free after the pin, so a
    /// later stage that has to reserve them (the write buffer) still can.
    fn try_pin(&self, bytes: u64, floor: u64, what: &str) -> Result<bool> {
        let mut used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(next) = used.checked_add(bytes) else {
            bail!("{what} would overflow the --max-memory accounting");
        };
        if next > self.limit.saturating_sub(floor) {
            return Ok(false);
        }
        *used = next;
        self.pinned.fetch_add(bytes, Ordering::SeqCst);
        Ok(true)
    }

    fn unpin(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        {
            let mut used = self
                .used
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *used = used.saturating_sub(bytes);
            let pinned = self.pinned.load(Ordering::SeqCst);
            self.pinned
                .store(pinned.saturating_sub(bytes), Ordering::SeqCst);
        }
        if self.waiters.load(Ordering::SeqCst) > 0 {
            self.changed.notify_all();
        }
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
        if let Some(error) = self.too_large(bytes, what) {
            return Err(error);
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
        if let Some(error) = self.too_large(want, what) {
            return Err(error);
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

/// D-307: memory a scan holds for its whole run outside the working pool.
///
/// These are allocated before the pool exists and live until the scan ends,
/// so the scanner subtracts them from `--max-memory` when it sizes the pool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct FixedCharge {
    /// The container's decoded-chunk cache ([`ImageSource::cache_bytes`]).
    pub(super) cache: u64,
    /// The container index and per-reader buffers
    /// ([`ImageSource::retained_bytes`]).
    pub(super) source: u64,
    /// Free-run maps and FAT tables of the selected volumes.
    pub(super) volumes: u64,
    /// The planned extents and the extra ranges they came from.
    pub(super) plan: u64,
}

/// Smallest working pool a scan starts with (D-307).
pub(super) const MIN_WORKING_POOL: u64 = 4 * 1024 * 1024;

impl FixedCharge {
    /// Measure what `source`, `volumes` and the plan hold while `readers`
    /// threads read the source.
    pub(super) fn measure(
        source: &dyn ImageSource,
        volumes: &[FsInfo],
        extents: (&[Extent], &[Extent]),
        readers: usize,
    ) -> Self {
        let extent_bytes = |list: &[Extent]| std::mem::size_of_val(list) as u64;
        Self {
            cache: source.cache_bytes(),
            source: source.retained_bytes(readers),
            volumes: volumes.iter().fold(0u64, |sum, volume| {
                sum.saturating_add(volume.retained_bytes())
            }),
            plan: extent_bytes(extents.0).saturating_add(extent_bytes(extents.1)),
        }
    }

    pub(super) fn total(&self) -> u64 {
        self.cache
            .saturating_add(self.source)
            .saturating_add(self.volumes)
            .saturating_add(self.plan)
    }

    /// The working pool left under `max_memory`, or an error that names
    /// what took the memory when less than [`MIN_WORKING_POOL`] is left.
    pub(super) fn working_pool(&self, max_memory: u64) -> Result<u64> {
        let total = self.total();
        let pool = max_memory.saturating_sub(total);
        if pool < MIN_WORKING_POOL {
            bail!(
                "--max-memory {} leaves {} for working memory once the image index and read \
                 buffers ({}), the container cache ({}), the volume maps ({}) and the scan plan \
                 ({}) are held; raise --max-memory to at least {} or lower --threads",
                crate::util::human_size(max_memory),
                crate::util::human_size(pool),
                crate::util::human_size(self.source),
                crate::util::human_size(self.cache),
                crate::util::human_size(self.volumes),
                crate::util::human_size(self.plan),
                crate::util::human_size(total.saturating_add(MIN_WORKING_POOL)),
            );
        }
        Ok(pool)
    }
}

/// D-309: a charge that lives as long as the data it stands for, across
/// stages that hand the shared budget around (the candidate list and the
/// kept result records). Released on drop.
#[derive(Debug)]
pub(super) struct HeldCharge {
    budget: Arc<MemoryBudget>,
    bytes: u64,
    /// D-740: pool bytes this charge never grows into.
    floor: u64,
}

impl HeldCharge {
    pub(super) fn new(budget: &Arc<MemoryBudget>) -> Self {
        Self::keeping(budget, 0)
    }

    /// D-740 (review N5): a charge that leaves `floor` bytes of the pool
    /// free whatever it holds. The kept records use it so that the write
    /// stage can always reserve its buffer: a pin that took the whole pool
    /// made that reservation fail and the run end with no report.
    pub(super) fn keeping(budget: &Arc<MemoryBudget>, floor: u64) -> Self {
        Self {
            budget: Arc::clone(budget),
            bytes: 0,
            floor,
        }
    }

    pub(super) fn held(&self) -> u64 {
        self.bytes
    }

    /// Grow the charge by `bytes` if that fits now; `Ok(false)` leaves it
    /// unchanged.
    pub(super) fn try_grow(&mut self, bytes: u64, what: &str) -> Result<bool> {
        if !self.budget.try_pin(bytes, self.floor, what)? {
            return Ok(false);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(true)
    }

    /// Bring the charge down to `bytes` (no-op when it already is lower).
    pub(super) fn shrink_to(&mut self, bytes: u64) {
        let extra = self.bytes.saturating_sub(bytes);
        self.budget.unpin(extra);
        self.bytes -= extra;
    }
}

impl Drop for HeldCharge {
    fn drop(&mut self) {
        self.budget.unpin(self.bytes);
    }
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
