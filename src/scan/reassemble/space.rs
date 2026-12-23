//! D-156: the free space of one volume, cluster arithmetic, and the layout of
//! a file being reassembled from runs of clusters.

use super::walk::{Clock, Miss};
use super::*;

/// Most candidate clusters one locator sweep keeps; more means the locator
/// cannot tell the place apart and the sweep gives up.
pub(super) const MAX_SWEEP_HITS: usize = 64;
/// Bytes of image read per step of a sweep.
pub(super) const SWEEP_CHUNK: u64 = 4 * 1024 * 1024;
/// Bytes past a cluster start a sweep window may reach into the next cluster.
pub(super) const SWEEP_WINDOW: usize = 256;

/// The free clusters of one volume, in image byte offsets.
pub(super) struct Space<'a> {
    pub(super) source: &'a dyn ImageSource,
    /// Cluster size in bytes.
    pub(super) cs: u64,
    /// Image offset of the first addressable cluster.
    pub(super) base: u64,
    /// Free extents, cluster aligned, sorted, non-overlapping.
    pub(super) extents: Vec<Extent>,
}

impl<'a> Space<'a> {
    pub(super) fn new(source: &'a dyn ImageSource, fs: &FsInfo) -> Option<Self> {
        let cs = fs.cluster_size;
        if cs == 0 {
            return None;
        }
        let base = cluster_base(fs);
        let mut extents: Vec<Extent> = fs
            .free_extents
            .iter()
            .filter_map(|e| {
                let start = align_up(e.offset.max(base), base, cs)?;
                let end = align_down(e.end(), base, cs)?;
                (end > start).then_some(Extent {
                    offset: start,
                    len: end - start,
                })
            })
            .collect();
        extents.sort_by_key(|e| e.offset);
        Some(Self {
            source,
            cs,
            base,
            extents,
        })
    }

    /// The free extent holding image byte `at`.
    pub(super) fn extent_of(&self, at: u64) -> Option<Extent> {
        let i = self.extents.partition_point(|e| e.offset <= at);
        let e = *self.extents.get(i.checked_sub(1)?)?;
        (at < e.end()).then_some(e)
    }

    pub(super) fn read(&self, at: u64, len: usize) -> Option<Vec<u8>> {
        // D-282: a read that cannot be allocated is a miss, not an abort.
        let mut buf = Vec::new();
        buf.try_reserve_exact(len).ok()?;
        buf.resize(len, 0);
        read_exact_at(self.source, &mut buf, at).ok()?;
        Some(buf)
    }

    /// [`Space::read`] into `buf`, whose allocation is kept from call to call.
    pub(super) fn read_into(&self, at: u64, len: usize, buf: &mut Vec<u8>) -> Option<()> {
        buf.resize(len, 0);
        read_exact_at(self.source, buf, at).ok()
    }

    /// Every free cluster whose bytes from `rel` (a position inside the
    /// cluster) satisfy `hit`, given a window of up to [`SWEEP_WINDOW`]
    /// bytes. Returns the cluster starts.
    ///
    /// D-721 (review P7, N1): an ending says why: [`Miss::TooMany`] when
    /// more than `cap` clusters match, [`Miss::Deadline`] or
    /// [`Miss::Stopped`] when the clock ends it (polled once per
    /// [`SWEEP_CHUNK`]), [`Miss::Unreadable`] when a chunk cannot be read.
    pub(super) fn sweep(
        &self,
        rel: u64,
        skip: &dyn Fn(u64) -> bool,
        hit: &dyn Fn(&[u8]) -> bool,
        clock: Clock<'_>,
        cap: usize,
    ) -> Result<Vec<u64>, Miss> {
        let mut out = Vec::new();
        for extent in &self.extents {
            let mut at = extent.offset;
            while at < extent.end() {
                if let Some(end) = clock.ended() {
                    return Err(end);
                }
                let step = SWEEP_CHUNK.min(extent.end() - at);
                // Read a little past the step so a window may cross into the
                // next cluster of the same extent.
                let extra = (SWEEP_WINDOW as u64 + rel).min(extent.end() - at - step);
                let buf = usize::try_from(step + extra)
                    .ok()
                    .and_then(|len| self.read(at, len))
                    .ok_or(Miss::Unreadable)?;
                let mut cluster = 0u64;
                while cluster < step {
                    let start = at + cluster;
                    if !skip(start) {
                        let from = usize::try_from(cluster + rel).map_err(|_| Miss::Unreadable)?;
                        let to = from.saturating_add(SWEEP_WINDOW).min(buf.len());
                        if let Some(window) = buf.get(from..to) {
                            if !window.is_empty() && hit(window) {
                                out.push(start);
                                if out.len() > cap {
                                    return Err(Miss::TooMany);
                                }
                            }
                        }
                    }
                    cluster += self.cs;
                }
                at += step;
            }
        }
        Ok(out)
    }

    /// Every occurrence of `needle` in free space, at any byte, up to `cap`.
    ///
    /// D-722 (review P8): the second value is the clock's ending when the
    /// search stopped before the end of free space (the list is then
    /// partial); `None` when it was searched to the end or to `cap`.
    pub(super) fn find_all(
        &self,
        needle: &[u8],
        cap: usize,
        clock: Clock<'_>,
    ) -> (Vec<u64>, Option<Miss>) {
        let mut out = Vec::new();
        let finder = memchr::memmem::Finder::new(needle);
        let overlap = needle.len().saturating_sub(1) as u64;
        for extent in &self.extents {
            let mut at = extent.offset;
            while at < extent.end() && out.len() < cap {
                if let Some(end) = clock.ended() {
                    return (out, Some(end));
                }
                let step = SWEEP_CHUNK.min(extent.end() - at);
                let extra = overlap.min(extent.end() - at - step);
                let Some(buf) = usize::try_from(step + extra)
                    .ok()
                    .and_then(|len| self.read(at, len))
                else {
                    break;
                };
                for pos in finder.find_iter(&buf) {
                    if pos as u64 >= step || out.len() >= cap {
                        break;
                    }
                    out.push(at + pos as u64);
                }
                at += step;
            }
        }
        (out, None)
    }
}

fn align_up(at: u64, base: u64, cs: u64) -> Option<u64> {
    let rel = at.checked_sub(base)?;
    base.checked_add(rel.div_ceil(cs).checked_mul(cs)?)
}

fn align_down(at: u64, base: u64, cs: u64) -> Option<u64> {
    let rel = at.checked_sub(base)?;
    base.checked_add(rel / cs * cs)
}

/// A run of file clusters stored contiguously: file cluster `fc` is at image
/// byte `vol`, and the run is `len` clusters long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Run {
    pub(super) fc: u64,
    pub(super) vol: u64,
    pub(super) len: u64,
}

impl Run {
    pub(super) fn end_fc(&self) -> u64 {
        self.fc.saturating_add(self.len)
    }

    /// The image byte of file byte `at`, when the run holds it.
    pub(super) fn image_offset(&self, at: u64, cs: u64) -> Option<u64> {
        let cluster = at / cs;
        (cluster >= self.fc && cluster < self.end_fc())
            .then(|| self.vol + (cluster - self.fc) * cs + at % cs)
    }
}

/// Read `len` file bytes from `at` through `runs`; `None` when a byte is not
/// placed or cannot be read.
pub(super) fn read_file(space: &Space<'_>, runs: &[Run], at: u64, len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    let mut pos = at;
    let end = at.checked_add(len as u64)?;
    while pos < end {
        let run = runs
            .iter()
            .find(|r| r.image_offset(pos, space.cs).is_some())?;
        let image = run.image_offset(pos, space.cs)?;
        let run_end = run.end_fc().checked_mul(space.cs)?;
        let take = run_end.min(end) - pos;
        out.extend_from_slice(&space.read(image, usize::try_from(take).ok()?)?);
        pos += take;
    }
    Some(out)
}

/// Whether the image clusters of `run` overlap those of any run in `others`.
pub(super) fn overlaps(run: &Run, others: &[Run], cs: u64) -> bool {
    let a = run.vol;
    let b = run.vol + run.len * cs;
    others.iter().any(|o| {
        let c = o.vol;
        let d = o.vol + o.len * cs;
        a < d && c < b
    })
}

/// The fragments of a file of `len` bytes laid out by `runs`.
pub(super) fn fragments_of(runs: &[Run], len: u64, cs: u64) -> Vec<Fragment> {
    let mut out: Vec<Fragment> = Vec::new();
    for run in runs {
        let start = run.fc * cs;
        if start >= len {
            break;
        }
        let bytes = (run.len * cs).min(len - start);
        match out.last_mut() {
            Some(last) if last.offset + last.len == run.vol => last.len += bytes,
            _ => out.push(Fragment {
                offset: run.vol,
                len: bytes,
            }),
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::image::fuzz_support::MemSource;
    use crate::scan::interrupt::Interrupt;

    /// D-721 (review P7, N1): a sweep says whether the match cap, the head's
    /// deadline or the run's stop ended it; before, all three were `None`
    /// and the stop was never polled.
    #[test]
    fn d721_sweep_tells_its_endings_apart() {
        let source = MemSource::new(vec![0xaa; 64 * 512]);
        let space = Space {
            source: &source,
            cs: 512,
            base: 0,
            extents: vec![Extent {
                offset: 0,
                len: 64 * 512,
            }],
        };
        let hit = |w: &[u8]| w.first() == Some(&0xaa);
        let never = Stop::never();
        let later = Instant::now() + Duration::from_secs(600);
        let live = Clock {
            deadline: later,
            stop: &never,
        };
        assert_eq!(
            space.sweep(0, &|_| false, &hit, live, 64).unwrap().len(),
            64
        );
        assert!(matches!(
            space.sweep(0, &|_| false, &hit, live, 63),
            Err(Miss::TooMany)
        ));
        let expired = Clock {
            deadline: Instant::now(),
            stop: &never,
        };
        assert!(matches!(
            space.sweep(0, &|_| false, &hit, expired, 64),
            Err(Miss::Deadline)
        ));
        let interrupt = Interrupt::new();
        let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt.clone()));
        interrupt.request();
        let stopped = Clock {
            deadline: later,
            stop: &stop,
        };
        assert!(matches!(
            space.sweep(0, &|_| false, &hit, stopped, 64),
            Err(Miss::Stopped)
        ));
        // D-722: a search for a byte pattern says that the clock cut it.
        let (found, cut) = space.find_all(&[0xaa, 0xaa], 8, live);
        assert_eq!(found, (0..8).map(|i| 2 * i).collect::<Vec<u64>>());
        assert!(cut.is_none());
        let (found, cut) = space.find_all(&[0xaa, 0xaa], 8, expired);
        assert!(found.is_empty());
        assert!(matches!(cut, Some(Miss::Deadline)));
    }
}
