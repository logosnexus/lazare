//! D-801: the entries of one ZIP archive are looked at together.
//!
//! Every entry starts with the same header as the archive itself, so each of
//! them is a candidate. Carved one by one, each walked the rest of the archive
//! again, and where the archive's end is missing each walk became a file: a
//! cut ZIP came out as as many copies of its tail as it has entries.
//!
//! Before anything is carved, [`ZipRuns::follow`] steps from every entry to
//! the next and records where they lead: to the end record of an archive,
//! which says where that archive starts, or to a place where the entries
//! stop. An entry inside an archive is then settled without a walk of its own.
//! An entry of a cut archive, or of one longer than `--max-size`, is carved
//! only when no file carved before it holds it.

use super::*;
use crate::signatures::zip::{
    descriptor_end, directory_record, entry_extent, goes_on_with, DirectoryRecord, EntryExtent,
    ZipPart, DESCRIPTOR_REACH, DIRECTORY_SPAN, HEADER_SPAN,
};
use std::collections::BTreeMap;

/// Bytes read at a header: several small entries fit in one read.
const HEADER_READ: usize = 4096;
/// Bytes read at once where every byte is looked at.
const BLOCK: usize = 64 * 1024;
/// Candidates taken into one batch at most, settled ones included.
const MAX_BATCH: usize = 4096;

/// Where the entries that begin at one local header lead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lead {
    /// No complete entry starts here, so no archive does either.
    Nothing,
    /// The next entry is the candidate at this offset.
    Entry(u64),
    /// The central directory that starts at this offset.
    Directory(u64),
    /// The entries stop at this offset, without a central directory.
    Cut(u64),
    /// Not followed to the end: a read failed, the work limit was reached or
    /// the archive needs ZIP64. The candidate is carved to find out.
    Unknown,
}

/// An archive, as its central directory and end record describe it.
#[derive(Debug, Clone, Copy)]
struct Archive {
    /// Where the central directory starts.
    directory: u64,
    /// Where the archive starts; there may be no candidate there.
    start: u64,
    /// The first byte after the archive.
    end: u64,
}

/// What the bytes at a central directory turned out to be.
enum Directory {
    Of(Archive),
    /// Cut or damaged: the entries in front of it have no archive.
    Broken,
    Unknown,
}

/// The walk ended before the answer was known.
struct GaveUp;

/// Steps over ZIP entries for one worker.
struct Walker<'a> {
    source: &'a dyn ImageSource,
    stop: &'a Stop,
    /// `--max-size`: a longer entry is in no output.
    max_size: u64,
    max_work: u64,
    block_len: usize,
    /// Work left for the current candidate.
    work: WorkCounter,
    /// The last bytes read, and their offset. Neighbouring candidates often
    /// share them.
    block: Vec<u8>,
    at: u64,
}

impl<'a> Walker<'a> {
    fn new(source: &'a dyn ImageSource, opts: &ScanOptions, stop: &'a Stop) -> Self {
        let max_work = effective_max_work(opts);
        Self {
            source,
            stop,
            max_size: opts.max_size,
            max_work,
            block_len: BLOCK,
            work: WorkCounter::new(max_work),
            block: Vec::new(),
            at: 0,
        }
    }

    /// The bytes at `at`: at least `min` of them, or all there are up to
    /// `end`. Reads `ahead` bytes when the last ones read do not hold them.
    fn read(&mut self, at: u64, end: u64, min: usize, ahead: usize) -> Result<&[u8], GaveUp> {
        let room = end.saturating_sub(at);
        if room == 0 {
            return Ok(&[]);
        }
        let skip = at
            .checked_sub(self.at)
            .and_then(|skip| usize::try_from(skip).ok())
            .filter(|&skip| {
                let held = self.block.len().saturating_sub(skip) as u64;
                held >= room.min(min as u64)
            });
        let skip = if let Some(skip) = skip {
            skip
        } else {
            let len = room.min(ahead.max(min) as u64);
            if self.stop.check() || !self.work.add(len) {
                return Err(GaveUp);
            }
            self.block.clear();
            self.block.resize(len as usize, 0);
            if read_exact_at(self.source, &mut self.block, at).is_err() {
                self.block.clear();
                return Err(GaveUp);
            }
            self.at = at;
            0
        };
        let held = self.block.get(skip..).unwrap_or(&[]);
        let len = usize::try_from(room).map_or(held.len(), |room| room.min(held.len()));
        Ok(held.get(..len).unwrap_or(held))
    }

    /// Where the entry whose header starts at `at` ends; `None` when no
    /// output can hold a complete entry from here.
    fn entry_end(&mut self, at: u64, extent_end: u64) -> Result<Option<u64>, GaveUp> {
        let end = extent_end.min(at.saturating_add(self.max_size));
        let header = self.read(at, end, HEADER_SPAN, HEADER_READ)?;
        Ok(
            match entry_extent(header.get(..HEADER_SPAN).unwrap_or(header)) {
                None => None,
                Some(EntryExtent::Known(len)) => at.checked_add(len).filter(|&next| next <= end),
                Some(EntryExtent::Streamed { data, stored }) => {
                    self.streamed_end(at.saturating_add(data), end, stored)?
                }
            },
        )
    }

    /// Where an entry ends whose data starts at `data` and whose sizes are
    /// behind the data.
    fn streamed_end(&mut self, data: u64, end: u64, stored: bool) -> Result<Option<u64>, GaveUp> {
        let (before, after) = DESCRIPTOR_REACH;
        let block_len = self.block_len;
        // The first byte not searched yet.
        let mut from = data;
        while from < end {
            let start = from.saturating_sub(before as u64).max(data);
            let block = self.read(start, end, before + 2 * after, block_len)?;
            let last = start.saturating_add(block.len() as u64) >= end;
            // A descriptor that starts further on is looked at in the next
            // block, where all of it is in memory.
            let searched = if last {
                block.len()
            } else {
                block.len().saturating_sub(after - 1)
            };
            let skip = (from - start) as usize;
            let found = memchr::memmem::find_iter(block.get(skip..).unwrap_or(&[]), b"PK")
                .map(|rel| skip + rel)
                .take_while(|&q| q < searched)
                .find_map(|q| descriptor_end(block, q, start - data + q as u64, stored));
            if let Some((next, sizes_agree)) = found {
                return Ok(sizes_agree.then(|| start.saturating_add(next as u64)));
            }
            if last {
                break;
            }
            from = start.saturating_add(searched as u64);
        }
        Ok(None)
    }

    /// Where the entries from `offset` on lead, as far as the next candidate.
    fn lead(&mut self, offset: u64, extent_end: u64, entries: &[(u64, Lead)]) -> Lead {
        self.work = WorkCounter::new(self.max_work);
        self.try_lead(offset, extent_end, entries)
            .unwrap_or(Lead::Unknown)
    }

    fn try_lead(
        &mut self,
        offset: u64,
        extent_end: u64,
        entries: &[(u64, Lead)],
    ) -> Result<Lead, GaveUp> {
        let mut at = offset;
        loop {
            let Some(next) = self.entry_end(at, extent_end)? else {
                return Ok(if at == offset {
                    Lead::Nothing
                } else {
                    Lead::Cut(at)
                });
            };
            if next < extent_end && find(entries, next).is_some() {
                return Ok(Lead::Entry(next));
            }
            match goes_on_with(self.read(next, extent_end, 4, HEADER_READ)?) {
                Some(ZipPart::Entry) => at = next,
                Some(ZipPart::Directory) => return Ok(Lead::Directory(next)),
                None => return Ok(Lead::Cut(next)),
            }
        }
    }

    /// The archive that the central directory at `at` belongs to.
    fn directory(&mut self, at: u64, extent_end: u64) -> Directory {
        self.work = WorkCounter::new(self.max_work);
        self.try_directory(at, extent_end)
            .unwrap_or(Directory::Unknown)
    }

    fn try_directory(&mut self, at: u64, extent_end: u64) -> Result<Directory, GaveUp> {
        let block_len = self.block_len;
        let end = extent_end.min(at.saturating_add(self.max_size));
        let mut pos = at;
        loop {
            let record = directory_record(self.read(pos, end, DIRECTORY_SPAN, block_len)?);
            match record {
                Some(DirectoryRecord::Entry(len)) if pos.saturating_add(len) <= end => {
                    pos = pos.saturating_add(len);
                }
                Some(DirectoryRecord::End { len, offset }) if pos.saturating_add(len) <= end => {
                    return Ok(Directory::Of(Archive {
                        directory: at,
                        // An offset that leads out of the image names no
                        // candidate, and neither does the directory itself.
                        start: at.checked_sub(offset).unwrap_or(at),
                        end: pos.saturating_add(len),
                    }));
                }
                Some(DirectoryRecord::Zip64) => return Ok(Directory::Unknown),
                _ => return Ok(Directory::Broken),
            }
        }
    }
}

fn find(entries: &[(u64, Lead)], offset: u64) -> Option<Lead> {
    let index = entries.binary_search_by_key(&offset, |&(at, _)| at).ok()?;
    entries.get(index).map(|&(_, lead)| lead)
}

/// The end of the extent that holds the last candidate before `offset`.
fn extent_end_before(candidates: &[Candidate], offset: u64) -> u64 {
    let after = candidates.partition_point(|cand| cand.offset < offset);
    after
        .checked_sub(1)
        .and_then(|index| candidates.get(index))
        .map_or(offset, |cand| cand.extent_end)
}

/// What the files carved so far from one run of entries hold.
#[derive(Debug, Default)]
struct Covered {
    /// The last entry given to the carver.
    asked: u64,
    /// Its outcome is not known yet.
    pending: bool,
    /// Entries before this offset need no file of their own.
    until: u64,
    /// `--repair`: the bytes of a file that could not be repaired.
    raw: Option<(u64, u64)>,
}

/// What to do with one candidate.
enum Step {
    Carve,
    Settled(CarveOutcome),
    /// It depends on a candidate of the batch being built.
    Wait,
}

/// The candidates of one step of the carve stage.
pub(super) struct Batch<'c> {
    pub(super) carve: Vec<&'c Candidate>,
    /// Outcomes known without carving, by position in the batch.
    settled: Vec<(usize, CarveOutcome)>,
    /// All candidates of the batch.
    pub(super) len: usize,
}

impl Batch<'_> {
    pub(super) fn settled(&self) -> usize {
        self.settled.len()
    }
}

/// The ZIP candidates of a scan and where each of them leads.
pub(super) struct ZipRuns<'a> {
    opts: &'a ScanOptions,
    /// `--on-read-error skip`: the regions whose files are not written.
    unreadable: Option<&'a RegionLog>,
    entries: Vec<(u64, Lead)>,
    /// The archives that entries lead to, by the offset of the directory.
    archives: Vec<Archive>,
    /// The runs being carved, by the offset where their entries stop.
    carved: BTreeMap<u64, Covered>,
    charge: HeldCharge,
}

impl<'a> ZipRuns<'a> {
    /// Follow the entries from every ZIP candidate. Without the memory for it
    /// nothing is known, and every candidate is carved.
    pub(super) fn follow(
        (source, candidates): (&dyn ImageSource, &[Candidate]),
        (opts, unreadable): (&'a ScanOptions, Option<&'a RegionLog>),
        pool: &rayon::ThreadPool,
        stop: &Stop,
        budget: &Arc<MemoryBudget>,
    ) -> Result<Self> {
        let mut runs = Self {
            opts,
            unreadable,
            entries: Vec::new(),
            archives: Vec::new(),
            carved: BTreeMap::new(),
            charge: HeldCharge::new(budget),
        };
        let offsets = || {
            let zips = candidates.iter().filter(|c| c.kind.is_zip_container());
            let mut last = None;
            zips.map(|c| c.offset)
                .filter(move |&offset| last.replace(offset) != Some(offset))
        };
        let count = offsets().count();
        if count == 0 {
            return Ok(runs);
        }
        // The entries and their archives stay. The results of the two passes
        // and a read block per worker do not.
        let own = (count * std::mem::size_of::<(u64, Lead)>()) as u64;
        let blocks = pool.current_num_threads().saturating_mul(BLOCK) as u64;
        let working = own.saturating_mul(3).saturating_add(blocks);
        let what = "following ZIP entries";
        if !runs.charge.try_grow(own, what)? {
            return Ok(runs);
        }
        if !budget.try_reserve(working, what)? {
            runs.charge.shrink_to(0);
            return Ok(runs);
        }
        let working = BudgetGuard::assume(budget, working);
        let mut entries = Vec::with_capacity(count);
        entries.extend(offsets().map(|offset| (offset, Lead::Unknown)));
        let leads: Vec<Lead> = pool.install(|| {
            entries
                .par_iter()
                .map_init(
                    || Walker::new(source, opts, stop),
                    |walker, &(offset, _)| {
                        let first = candidates.partition_point(|cand| cand.offset < offset);
                        let extent_end = candidates.get(first).map_or(offset, |c| c.extent_end);
                        walker.lead(offset, extent_end, &entries)
                    },
                )
                .collect()
        });
        let found = || {
            leads.iter().filter_map(|&lead| match lead {
                Lead::Directory(at) => Some(at),
                _ => None,
            })
        };
        let mut directories = Vec::with_capacity(found().count());
        directories.extend(found());
        directories.sort_unstable();
        directories.dedup();
        let archives: Vec<(u64, Directory)> = pool.install(|| {
            directories
                .par_iter()
                .map_init(
                    || Walker::new(source, opts, stop),
                    |walker, &at| (at, walker.directory(at, extent_end_before(candidates, at))),
                )
                .collect()
        });
        // From the back, so that where the next entry leads is known.
        for (index, lead) in leads.into_iter().enumerate().rev() {
            let resolved = match lead {
                Lead::Entry(next) => match find(&entries, next) {
                    Some(Lead::Nothing) | None => Lead::Cut(next),
                    Some(end) => end,
                },
                Lead::Directory(at) => {
                    let index = archives.binary_search_by_key(&at, |&(found, _)| found);
                    match index.ok().and_then(|index| archives.get(index)) {
                        Some((_, Directory::Of(_))) => lead,
                        Some((_, Directory::Broken)) => Lead::Cut(at),
                        _ => Lead::Unknown,
                    }
                }
                other => other,
            };
            if let Some((_, slot)) = entries.get_mut(index) {
                *slot = resolved;
            }
        }
        runs.entries = entries;
        drop(working);
        let known = |(_, directory): (u64, Directory)| match directory {
            Directory::Of(archive) => Some(archive),
            _ => None,
        };
        let kept = archives
            .iter()
            .filter(|(_, d)| matches!(d, Directory::Of(_)));
        let bytes = (kept.count() * std::mem::size_of::<Archive>()) as u64;
        if runs.charge.try_grow(bytes, what)? {
            runs.archives = Vec::with_capacity(bytes as usize / std::mem::size_of::<Archive>());
            runs.archives.extend(archives.into_iter().filter_map(known));
        }
        Ok(runs)
    }

    fn lead(&self, cand: &Candidate) -> Lead {
        if !cand.kind.is_zip_container() {
            return Lead::Unknown;
        }
        find(&self.entries, cand.offset).unwrap_or(Lead::Unknown)
    }

    /// The next candidates of `rest`, at most `size` of them to be carved.
    pub(super) fn batch<'c>(&mut self, rest: &'c [Candidate], size: usize) -> Batch<'c> {
        let mut batch = Batch {
            carve: Vec::new(),
            settled: Vec::new(),
            len: 0,
        };
        if let Some(first) = rest.first() {
            // Runs that stop before this candidate are done with.
            self.carved = self.carved.split_off(&first.offset);
        }
        for cand in rest.iter().take(MAX_BATCH) {
            if batch.carve.len() >= size.max(1) {
                break;
            }
            match self.step(cand) {
                Step::Carve => batch.carve.push(cand),
                Step::Settled(outcome) => batch.settled.push((batch.len, outcome)),
                Step::Wait => break,
            }
            batch.len += 1;
        }
        batch
    }

    /// The archive whose central directory starts at `at`.
    fn archive(&self, at: u64) -> Option<Archive> {
        let index = self.archives.binary_search_by_key(&at, |a| a.directory);
        self.archives.get(index.ok()?).copied()
    }

    /// The key of the run whose files `cand` depends on: one that has no end
    /// record, or whose end record is further away than `--max-size`.
    fn run(&self, cand: &Candidate) -> Option<u64> {
        match self.lead(cand) {
            Lead::Cut(at) => Some(at),
            Lead::Directory(at) => {
                let archive = self.archive(at)?;
                (archive.end.saturating_sub(cand.offset) > self.opts.max_size).then_some(at)
            }
            _ => None,
        }
    }

    fn step(&mut self, cand: &Candidate) -> Step {
        let rejected = |reason: &str| Step::Settled(CarveOutcome::Rejected(reason.into()));
        let Some(at) = self.run(cand) else {
            return match self.lead(cand) {
                Lead::Nothing => rejected("no complete ZIP entry at this header"),
                Lead::Directory(at) if self.archive(at).is_some_and(|a| a.start != cand.offset) => {
                    rejected("header is inside a larger ZIP archive")
                }
                _ => Step::Carve,
            };
        };
        let state = self.carved.entry(at).or_insert_with(|| Covered {
            asked: cand.offset,
            ..Covered::default()
        });
        // The types that share a header are carved whatever the others gave.
        if cand.offset > state.asked {
            if state.pending {
                return Step::Wait;
            }
            if cand.offset < state.until {
                return Step::Settled(CarveOutcome::ZipPart(cand.offset));
            }
        }
        state.asked = cand.offset;
        state.pending = true;
        Step::Carve
    }

    /// All outcomes of `batch` in candidate order, given those of the carved
    /// ones. What the carved files hold is remembered for the entries to come.
    pub(super) fn finish(
        &mut self,
        batch: Batch<'_>,
        carved: Vec<CarveOutcome>,
    ) -> Vec<CarveOutcome> {
        let mut settled = batch.settled.into_iter().peekable();
        let mut carved = batch.carve.into_iter().zip(carved);
        let mut outcomes = Vec::with_capacity(batch.len);
        for index in 0..batch.len {
            if let Some((_, outcome)) = settled.next_if(|&(at, _)| at == index) {
                outcomes.push(outcome);
            } else if let Some((cand, outcome)) = carved.next() {
                outcomes.push(self.learn(cand, outcome));
            }
        }
        outcomes
    }

    fn learn(&mut self, cand: &Candidate, mut outcome: CarveOutcome) -> CarveOutcome {
        let Some(at) = self.run(cand) else {
            return outcome;
        };
        if let Some(whole) = self
            .archive(at)
            .filter(|archive| archive.start == cand.offset)
            .map(|archive| archive.end.saturating_sub(archive.start))
        {
            say_whole_length(&mut outcome, whole, self.opts.max_size);
        }
        let lost = match &outcome {
            // All bytes read count, also those a repair leaves out.
            CarveOutcome::Carved(data) => {
                let end = cand.offset.saturating_add(data.analysis.end as u64);
                self.last_unreadable(cand.offset, end)
            }
            _ => None,
        };
        let Some(state) = self.carved.get_mut(&at) else {
            return outcome;
        };
        state.pending = false;
        let until = match &outcome {
            // The file will be left out for a region it overlaps, and so
            // would every file that starts before the end of that region.
            CarveOutcome::Carved(_) if lost.is_some() => lost.unwrap_or(0),
            CarveOutcome::Carved(data)
                if self.opts.repair && !data.repaired && !data.analysis.complete =>
            {
                // A later entry may start an archive that can be repaired,
                // but the damaged bytes are written once.
                let end = data.covered_end();
                match state.raw {
                    Some((start, held)) if cand.offset > start && end <= held => {
                        return CarveOutcome::ZipPart(cand.offset);
                    }
                    _ => state.raw = Some((cand.offset, end)),
                }
                0
            }
            CarveOutcome::Carved(data) => data.covered_end(),
            // Every entry further from the end than the limit is too large
            // as well.
            CarveOutcome::TooLargeTruncated { size, .. } => cand
                .offset
                .saturating_add(*size)
                .saturating_sub(self.opts.max_truncated_size),
            CarveOutcome::NotComplete => at,
            _ => 0,
        };
        state.until = state.until.max(until);
        outcome
    }

    /// Under `--on-read-error skip`, the end of the last unreadable region in
    /// `start..end`.
    fn last_unreadable(&self, start: u64, end: u64) -> Option<u64> {
        let regions = self.unreadable?.lock().ok()?;
        regions
            .iter()
            .filter(|region| region.offset < end)
            .map(|region| region.offset.saturating_add(region.len))
            .filter(|&region_end| region_end > start)
            .max()
    }
}

/// The start of an archive that is complete but longer than `--max-size` was
/// carved: say how long the archive is, and that the limit cut it.
fn say_whole_length(outcome: &mut CarveOutcome, whole: u64, max_size: u64) {
    let note = format!(
        "the archive is complete and {whole} byte(s) long, more than --max-size {max_size}"
    );
    match outcome {
        CarveOutcome::Carved(data) => data.analysis.notes.push(note),
        CarveOutcome::TooLargeTruncated { note: slot, .. } => *slot = Some(note),
        _ => {}
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
#[path = "tests/zip_runs.rs"]
mod tests;
