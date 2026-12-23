//! D-156: the forward walk. A file is placed one run of clusters at a time.
//! The current run is followed while the checkpoints the format's index
//! defines pass; when one fails, the break lies between the last byte a
//! checkpoint proved and the failing checkpoint, and the walk looks for the
//! next locatable checkpoint anywhere in free space. Each place found, with
//! each break position the extents allow, is a hypothesis; a hypothesis
//! holds when every checkpoint up to the located one passes.

use super::space::{overlaps, read_file, Run, Space, MAX_SWEEP_HITS};
use super::*;

/// Checkpoints after a located one that are also tried, to rank places.
const LOOKAHEAD: usize = 4;
/// Checkpoints a failure may lie before the next locatable one.
const MAX_LOCATOR_DISTANCE: usize = 4096;
/// Break positions tried per place.
const MAX_SPLITS: u64 = 4096;
/// Locatable checkpoints tried after one break before the walk gives up.
const MAX_LOCATOR_TRIES: usize = 8;

/// Where a checkpoint can be searched for.
#[derive(Debug, Clone, Copy)]
pub(super) enum Locator {
    /// Its first bytes, at this file offset, can be recognised alone.
    At(u64),
    /// The index fixed where file byte `.0` lies in the image: `.1`.
    Fixed(u64, u64),
}

/// What a format's index says about a file.
pub(super) trait Plan {
    /// File length in bytes.
    fn len(&self) -> u64;
    /// File bytes the head itself proves (its header).
    fn head_proven(&self) -> u64;
    fn count(&self) -> usize;
    /// File byte range checkpoint `i` reads, `[start, end)`.
    fn span(&self, i: usize) -> (u64, u64);
    /// Check `i` against the file bytes `read(offset, len)` returns. On a
    /// pass, the file offset up to which its bytes are proven: a break can
    /// only lie after it.
    fn check(&self, i: usize, read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<u64>;
    fn locator(&self, i: usize) -> Option<Locator>;
    /// Whether `window`, the bytes at the locator, may be checkpoint `i`.
    fn locate(&self, i: usize, window: &[u8]) -> bool;
    /// A passing check proves its bytes (a CRC): the first hypothesis that
    /// passes is taken and no other break position is tried for its place.
    fn strong(&self) -> bool;
    /// Whether a cluster no checkpoint reads looks unlike this file's data.
    /// Ranks placements only; it proves nothing.
    fn foreign(&self, _cluster: &[u8]) -> bool {
        false
    }
    /// Place checkpoint `i` when it holds more than one break, which the
    /// locator search cannot: the runs that make it pass, the last one open.
    /// `lo` is the first file cluster a break may precede.
    fn bridge(&self, _i: usize, _bridge: &Bridge<'_, '_>) -> Option<Vec<Run>> {
        None
    }
}

/// What [`Plan::bridge`] gets to work with.
pub(super) struct Bridge<'s, 'a> {
    pub(super) space: &'s Space<'a>,
    pub(super) runs: &'s [Run],
    pub(super) lo: u64,
    pub(super) clusters: u64,
    pub(super) clock: Clock<'s>,
}

/// The placed file.
#[derive(Debug, Default)]
pub(super) struct Placed {
    pub(super) runs: Vec<Run>,
    /// Breaks where more than one hypothesis held, described.
    pub(super) ambiguous: Vec<String>,
    /// Checkpoints that passed.
    pub(super) checked: u64,
    /// Bytes of the file that no checkpoint read.
    pub(super) unchecked_bytes: u64,
    /// Checkpoints placed across more than one break.
    pub(super) bridged: u64,
}

/// Why a walk stopped without placing the file.
#[derive(Debug)]
pub(super) enum Miss {
    /// No hypothesis held at a break.
    NoPlace,
    /// A checkpoint failed and nothing after it can be searched for.
    NoLocator,
    /// Too many places match a locator.
    TooMany,
    /// The file's last bytes are not placed.
    Unplaced,
    /// The stage's deadline passed.
    Deadline,
    /// D-721: the run's stop (Ctrl-C or `--time-budget`) ended the head.
    Stopped,
    /// D-721: free space could not be read where a sweep looked.
    Unreadable,
}

impl Miss {
    /// The reason as the stage's summary warning gives it.
    pub(super) fn reason(&self) -> &'static str {
        match self {
            Self::NoPlace => "with no placement at a break",
            Self::NoLocator => "with a failed checkpoint and nothing to search for after it",
            Self::TooMany => "with too many matches for a locator",
            Self::Unplaced => "with an unplaced end",
            Self::Deadline => "out of time",
            Self::Stopped => "stopped by Ctrl-C or --time-budget",
            Self::Unreadable => "unreadable",
        }
    }

    /// D-721: whether the head's deadline or the run's stop ended the work,
    /// rather than what the bytes say.
    pub(super) fn is_end(&self) -> bool {
        matches!(self, Self::Deadline | Self::Stopped)
    }
}

/// D-721 (review P7, N1): what ends one head's planning, placing and walk:
/// its deadline, or the run's stop (Ctrl-C, `--time-budget`). The two are
/// told apart so that only a deadline marks the stage timed out; a stop is
/// reported by the run itself.
#[derive(Clone, Copy)]
pub(super) struct Clock<'s> {
    pub(super) deadline: Instant,
    pub(super) stop: &'s Stop,
}

impl Clock<'_> {
    /// How the work ended, if it has: the stop first, then the deadline.
    pub(super) fn ended(&self) -> Option<Miss> {
        if self.stop.check() {
            Some(Miss::Stopped)
        } else if Instant::now() >= self.deadline {
            Some(Miss::Deadline)
        } else {
            None
        }
    }

    pub(super) fn over(&self) -> bool {
        self.ended().is_some()
    }
}

struct Hypothesis {
    place: u64,
    /// Image byte where the new run starts.
    vol: u64,
    split: u64,
    score: usize,
    /// Clusters between the break bounds that look foreign under this
    /// placement.
    foreign: usize,
    proven_to: u64,
    next: usize,
}

pub(super) struct Walker<'s, 'a, P: Plan> {
    pub(super) space: &'s Space<'a>,
    pub(super) plan: &'s P,
    /// D-627 (review S7): Ctrl-C and `--time-budget` end the walk too.
    pub(super) clock: Clock<'s>,
}

impl<P: Plan> Walker<'_, '_, P> {
    /// D-627: whether the head's deadline or the run's stop ends the walk,
    /// and (D-721) which.
    fn out_of_time(&self) -> Option<Miss> {
        self.clock.ended()
    }

    fn clusters(&self) -> u64 {
        self.plan.len().div_ceil(self.space.cs)
    }

    /// An open run from file cluster `fc` at image byte `vol`: as long as its
    /// free extent allows and the file needs.
    fn open_run(&self, fc: u64, vol: u64) -> Option<Run> {
        let extent = self.space.extent_of(vol)?;
        let room = (extent.end() - vol) / self.space.cs;
        Some(Run {
            fc,
            vol,
            len: room.min(self.clusters().saturating_sub(fc)),
        })
    }

    fn passes(&self, runs: &[Run], i: usize) -> Option<u64> {
        let mut read = |at: u64, len: usize| read_file(self.space, runs, at, len);
        self.plan.check(i, &mut read)
    }

    pub(super) fn walk(&self, head: u64) -> Result<Placed, Miss> {
        let cs = self.space.cs;
        let first = self.open_run(0, head).ok_or(Miss::Unplaced)?;
        let mut runs = vec![first];
        let mut placed = Placed::default();
        let mut proven = self.plan.head_proven();
        let mut i = 0;
        while i < self.plan.count() {
            if let Some(end) = self.out_of_time() {
                return Err(end);
            }
            if let Some(end) = self.passes(&runs, i) {
                proven = proven.max(end);
                placed.checked += 1;
                i += 1;
                continue;
            }
            let hyp = match self.relocate(&runs, i, proven, &mut placed) {
                Ok(hyp) => hyp,
                Err(end) if end.is_end() => return Err(end),
                Err(miss) => {
                    let bridge = Bridge {
                        space: self.space,
                        runs: &runs,
                        lo: proven.div_ceil(cs),
                        clusters: self.clusters(),
                        clock: self.clock,
                    };
                    let Some(bridged) = self.plan.bridge(i, &bridge) else {
                        return Err(miss);
                    };
                    placed.bridged += 1;
                    runs = bridged;
                    proven = self.plan.span(i).1;
                    placed.checked += 1;
                    i += 1;
                    continue;
                }
            };
            if let Some(last) = runs.last_mut() {
                last.len = hyp.split - last.fc;
            }
            runs.retain(|r| r.len > 0);
            runs.push(self.open_run(hyp.split, hyp.vol).ok_or(Miss::NoPlace)?);
            placed.checked += (hyp.next - i) as u64;
            proven = hyp.proven_to;
            i = hyp.next;
        }
        let total = self.clusters();
        let last = runs.last().copied().ok_or(Miss::Unplaced)?;
        if last.end_fc() < total {
            return Err(Miss::Unplaced);
        }
        let checked: u64 = (0..self.plan.count())
            .map(|i| {
                let (a, b) = self.plan.span(i);
                b.saturating_sub(a)
            })
            .sum();
        placed.unchecked_bytes = self
            .plan
            .len()
            .saturating_sub(checked + self.plan.head_proven());
        placed.runs = runs;
        Ok(placed)
    }

    /// The file cluster that holds the locator of checkpoint `k`.
    fn locator_cluster(&self, k: usize) -> u64 {
        match self.plan.locator(k) {
            Some(Locator::At(at) | Locator::Fixed(at, _)) => at / self.space.cs,
            None => 0,
        }
    }

    fn relocate(
        &self,
        runs: &[Run],
        i: usize,
        proven: u64,
        placed: &mut Placed,
    ) -> Result<Hypothesis, Miss> {
        let cs = self.space.cs;
        let lo = proven.div_ceil(cs);
        let limit = (i + MAX_LOCATOR_DISTANCE).min(self.plan.count());
        let mut tried = 0;
        let mut last_miss = Miss::NoLocator;
        let mut k = i;
        while k < limit && tried < MAX_LOCATOR_TRIES {
            let cluster_ok = self.plan.locator(k).is_some() && self.locator_cluster(k) >= lo;
            if !cluster_ok {
                k += 1;
                continue;
            }
            tried += 1;
            match self.relocate_at(runs, i, k, lo) {
                Ok(found) if !found.is_empty() => {
                    return Ok(Self::choose(found, proven, placed));
                }
                Ok(_) => last_miss = Miss::NoPlace,
                Err(end) if end.is_end() => return Err(end),
                Err(miss) => last_miss = miss,
            }
            // Skip the rest of this cluster: its checkpoints share the place.
            let p = self.locator_cluster(k);
            k += 1;
            while k < limit && self.locator_cluster(k) == p {
                k += 1;
            }
        }
        Err(last_miss)
    }

    fn choose(mut found: Vec<Hypothesis>, proven: u64, placed: &mut Placed) -> Hypothesis {
        let best = found.iter().map(|h| h.score).max().unwrap_or(0);
        found.retain(|h| h.score == best);
        found.sort_by_key(|h| (h.foreign, std::cmp::Reverse(h.split), h.place));
        if found.len() > 1 {
            let places: HashSet<u64> = found.iter().map(|h| h.place).collect();
            placed.ambiguous.push(format!(
                "{} placements ({} places) hold for the break after file byte {proven}",
                found.len(),
                places.len()
            ));
        }
        // Deterministic choice among equals: the fewest clusters that look
        // foreign, then the longest current run.
        found.swap_remove(0)
    }

    fn relocate_at(
        &self,
        runs: &[Run],
        i: usize,
        k: usize,
        lo: u64,
    ) -> Result<Vec<Hypothesis>, Miss> {
        let cs = self.space.cs;
        let Some(Locator::At(at) | Locator::Fixed(at, _)) = self.plan.locator(k) else {
            return Err(Miss::NoLocator);
        };
        let p = at / cs;
        let closed: Vec<Run> = runs
            .iter()
            .copied()
            .take(runs.len().saturating_sub(1))
            .collect();
        let current = runs.last().copied().ok_or(Miss::NoPlace)?;
        let places = match self.plan.locator(k) {
            Some(Locator::Fixed(_, image)) => vec![image - at % cs],
            _ => {
                let proven_current = Run {
                    len: lo.saturating_sub(current.fc),
                    ..current
                };
                let mut used = closed.clone();
                used.push(proven_current);
                let skip = |start: u64| {
                    let probe = Run {
                        fc: 0,
                        vol: start,
                        len: 1,
                    };
                    overlaps(&probe, &used, cs)
                };
                let hit = |window: &[u8]| self.plan.locate(k, window);
                // D-721 (review P7): the sweep says whether the deadline, the
                // stop, a read or the match cap ended it.
                self.space
                    .sweep(at % cs, &skip, &hit, self.clock, MAX_SWEEP_HITS)?
            }
        };
        let mut found: Vec<Hypothesis> = Vec::new();
        for place in places {
            let ctx = HypCtx {
                closed: &closed,
                current,
                i,
                k,
                lo,
                p,
                place,
            };
            self.try_place(&ctx, &mut found)?;
        }
        Ok(found)
    }

    fn try_place(&self, ctx: &HypCtx<'_>, found: &mut Vec<Hypothesis>) -> Result<(), Miss> {
        let cs = self.space.cs;
        let HypCtx {
            closed,
            current,
            i,
            k,
            lo,
            p,
            place,
        } = *ctx;
        let Some(extent) = self.space.extent_of(place) else {
            return Ok(());
        };
        if place == current.vol + p.saturating_sub(current.fc) * cs {
            return Ok(());
        }
        let back = (place - extent.offset) / cs;
        let min_split = lo.max(p.saturating_sub(back)).max(current.fc + 1);
        // The current run may not reach past its own extent.
        let max_split = p.min(current.end_fc());
        if min_split > max_split {
            return Ok(());
        }
        let splits: Vec<u64> = if self.plan.strong() {
            (min_split..=max_split)
                .rev()
                .take(MAX_SPLITS as usize)
                .collect()
        } else {
            (min_split..=max_split).take(MAX_SPLITS as usize).collect()
        };
        for split in splits {
            if let Some(end) = self.out_of_time() {
                return Err(end);
            }
            let mut hyp: Vec<Run> = closed.to_vec();
            if split > current.fc {
                hyp.push(Run {
                    len: split - current.fc,
                    ..current
                });
            }
            let vol = place - (p - split) * cs;
            let Some(new) = self.open_run(split, vol) else {
                continue;
            };
            if overlaps(&new, &hyp, cs) {
                continue;
            }
            hyp.push(new);
            // Checkpoints before the locator's own must hold; the locator's
            // checkpoint may itself cross a later break, so it only counts
            // towards the score unless it is the one being placed.
            let required = if k > i { k } else { k + 1 };
            let mut proven_to = 0;
            let mut held = true;
            for j in i..required {
                match self.passes(&hyp, j) {
                    Some(end) => proven_to = proven_to.max(end),
                    None => {
                        held = false;
                        break;
                    }
                }
            }
            if !held {
                continue;
            }
            let mut next = required;
            while next < self.plan.count() && next <= k + LOOKAHEAD {
                let Some(end) = self.passes(&hyp, next) else {
                    break;
                };
                proven_to = proven_to.max(end);
                next += 1;
            }
            // D-627 (review S7): `p` comes from the file's own index, so
            // this range can span a whole free extent; each cluster is one
            // read, and the deadline and the stop are polled before each.
            let mut foreign = 0usize;
            for fc in lo..p {
                if let Some(end) = self.out_of_time() {
                    return Err(end);
                }
                if read_file(self.space, &hyp, fc * cs, cs as usize)
                    .is_some_and(|c| self.plan.foreign(&c))
                {
                    foreign += 1;
                }
            }
            found.push(Hypothesis {
                place,
                vol,
                split,
                score: next - k,
                foreign,
                proven_to,
                next,
            });
            if self.plan.strong() {
                break;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct HypCtx<'r> {
    closed: &'r [Run],
    current: Run,
    i: usize,
    k: usize,
    lo: u64,
    p: u64,
    place: u64,
}

/// D-627 (review S7): the foreign-cluster count of a hypothesis ends at a
/// stop, however far the located checkpoint lies.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::image::fuzz_support::MemSource;
    use crate::scan::interrupt::Interrupt;
    use std::sync::atomic::{AtomicU64, Ordering};

    const CS: u64 = 512;
    const MARK: &[u8; 8] = b"CHECKPT1";
    /// File cluster of the second checkpoint, and where it really lies.
    const FAR: u64 = 2000;
    const PLACED: u64 = 3000;

    /// Two checkpoints: the first cluster, which always passes, and file
    /// cluster `FAR`, which passes only where `MARK` is. Every cluster a
    /// hypothesis counts as foreign may set `interrupt`.
    struct FarPlan {
        calls: AtomicU64,
        interrupt: Interrupt,
        stop_after: u64,
    }

    impl Plan for FarPlan {
        fn len(&self) -> u64 {
            2100 * CS
        }
        fn head_proven(&self) -> u64 {
            0
        }
        fn count(&self) -> usize {
            2
        }
        fn span(&self, i: usize) -> (u64, u64) {
            if i == 0 {
                (0, CS)
            } else {
                (FAR * CS, FAR * CS + CS)
            }
        }
        fn check(
            &self,
            i: usize,
            read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>,
        ) -> Option<u64> {
            let (start, end) = self.span(i);
            if i == 0 {
                return Some(end);
            }
            let bytes = read(start, 8)?;
            (bytes == MARK).then_some(end)
        }
        fn locator(&self, i: usize) -> Option<Locator> {
            (i == 1).then_some(Locator::Fixed(FAR * CS, PLACED * CS))
        }
        fn locate(&self, _i: usize, _window: &[u8]) -> bool {
            false
        }
        fn strong(&self) -> bool {
            false
        }
        fn foreign(&self, _cluster: &[u8]) -> bool {
            if self.calls.fetch_add(1, Ordering::SeqCst) + 1 >= self.stop_after {
                self.interrupt.request();
            }
            false
        }
    }

    #[test]
    fn d627_foreign_cluster_count_ends_at_a_stop() {
        let clusters = 4100u64;
        let mut image = vec![0u8; (clusters * CS) as usize];
        let at = (PLACED * CS) as usize;
        image[at..at + 8].copy_from_slice(MARK);
        let source = MemSource::new(image);
        let space = Space {
            source: &source,
            cs: CS,
            base: 0,
            extents: vec![Extent {
                offset: 0,
                len: clusters * CS,
            }],
        };
        let interrupt = Interrupt::new();
        let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt.clone()));
        let plan = FarPlan {
            calls: AtomicU64::new(0),
            interrupt,
            stop_after: 10,
        };
        let walker = Walker {
            space: &space,
            plan: &plan,
            clock: Clock {
                deadline: Instant::now() + Duration::from_secs(600),
                stop: &stop,
            },
        };
        // Unbounded, the count would read about FAR clusters for each of
        // about FAR break positions. D-721: the stop is named as such.
        assert!(matches!(walker.walk(0), Err(Miss::Stopped)));
        assert_eq!(plan.calls.load(Ordering::SeqCst), 10);
    }

    /// A plan whose second checkpoint is found by a locator sweep for
    /// `MARK` at any cluster start.
    struct SweptPlan;

    impl Plan for SweptPlan {
        fn len(&self) -> u64 {
            4 * CS
        }
        fn head_proven(&self) -> u64 {
            0
        }
        fn count(&self) -> usize {
            2
        }
        fn span(&self, i: usize) -> (u64, u64) {
            (i as u64 * 2 * CS, i as u64 * 2 * CS + CS)
        }
        fn check(
            &self,
            i: usize,
            read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>,
        ) -> Option<u64> {
            let (start, end) = self.span(i);
            (i == 0 || read(start, 8)? == MARK).then_some(end)
        }
        fn locator(&self, i: usize) -> Option<Locator> {
            (i == 1).then_some(Locator::At(2 * CS))
        }
        fn locate(&self, _i: usize, window: &[u8]) -> bool {
            window.starts_with(MARK)
        }
        fn strong(&self) -> bool {
            true
        }
    }

    /// D-721 (review P7): a locator sweep that the head's deadline or the
    /// run's stop ends is out of time or stopped, not "too many matches".
    #[test]
    fn d721_locator_sweep_at_the_deadline_is_not_too_many() {
        let source = MemSource::new(vec![0u8; (64 * CS) as usize]);
        let space = Space {
            source: &source,
            cs: CS,
            base: 0,
            extents: vec![Extent {
                offset: 0,
                len: 64 * CS,
            }],
        };
        let runs = [Run {
            fc: 0,
            vol: 0,
            len: 4,
        }];
        let never = Stop::never();
        let expired = Walker {
            space: &space,
            plan: &SweptPlan,
            clock: Clock {
                deadline: Instant::now(),
                stop: &never,
            },
        };
        assert!(matches!(
            expired.relocate_at(&runs, 1, 1, 1),
            Err(Miss::Deadline)
        ));
        let interrupt = Interrupt::new();
        let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt.clone()));
        interrupt.request();
        let stopped = Walker {
            space: &space,
            plan: &SweptPlan,
            clock: Clock {
                deadline: Instant::now() + Duration::from_secs(600),
                stop: &stop,
            },
        };
        assert!(matches!(
            stopped.relocate_at(&runs, 1, 1, 1),
            Err(Miss::Stopped)
        ));
        assert!(matches!(stopped.walk(0), Err(Miss::Stopped)));
    }
}
