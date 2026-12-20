//! D-156: the free space of one volume, cluster arithmetic, and the layout of
//! a file being reassembled from runs of clusters.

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
    /// bytes. Returns the cluster starts, or `None` when more than
    /// `cap` clusters match or the deadline passes.
    pub(super) fn sweep(
        &self,
        rel: u64,
        skip: &dyn Fn(u64) -> bool,
        hit: &dyn Fn(&[u8]) -> bool,
        deadline: Instant,
        cap: usize,
    ) -> Option<Vec<u64>> {
        let mut out = Vec::new();
        for extent in &self.extents {
            let mut at = extent.offset;
            while at < extent.end() {
                if Instant::now() >= deadline {
                    return None;
                }
                let step = SWEEP_CHUNK.min(extent.end() - at);
                // Read a little past the step so a window may cross into the
                // next cluster of the same extent.
                let extra = (SWEEP_WINDOW as u64 + rel).min(extent.end() - at - step);
                let buf = self.read(at, usize::try_from(step + extra).ok()?)?;
                let mut cluster = 0u64;
                while cluster < step {
                    let start = at + cluster;
                    if !skip(start) {
                        let from = usize::try_from(cluster + rel).ok()?;
                        let to = from.saturating_add(SWEEP_WINDOW).min(buf.len());
                        if let Some(window) = buf.get(from..to) {
                            if !window.is_empty() && hit(window) {
                                out.push(start);
                                if out.len() > cap {
                                    return None;
                                }
                            }
                        }
                    }
                    cluster += self.cs;
                }
                at += step;
            }
        }
        Some(out)
    }

    /// Every occurrence of `needle` in free space, at any byte.
    pub(super) fn find_all(&self, needle: &[u8], cap: usize, deadline: Instant) -> Vec<u64> {
        let mut out = Vec::new();
        let finder = memchr::memmem::Finder::new(needle);
        let overlap = needle.len().saturating_sub(1) as u64;
        for extent in &self.extents {
            let mut at = extent.offset;
            while at < extent.end() && out.len() < cap && Instant::now() < deadline {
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
        out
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
