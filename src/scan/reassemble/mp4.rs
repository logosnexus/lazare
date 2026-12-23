//! D-156: MP4 placed by its sample table. `stco`/`co64`, `stsc` and `stsz`
//! give the offset and size of every sample; an H.264 or H.265 sample is a
//! run of length-prefixed NAL units that must land exactly on its size, which
//! a sample taken from the wrong place cannot do. Other samples (audio) are
//! placed by contiguity only.

use super::space::{Space, MAX_SWEEP_HITS};
use super::walk::{Clock, Locator, Plan};
use crate::signatures::mp4::{box_head, moov_len, nal_prefix_ok, sample_layout, SampleAt};

/// Top-level boxes followed from the head.
const MAX_HOPS: usize = 64;
/// Most samples one movie may list.
pub(super) const MAX_SAMPLES: usize = 4_000_000;
/// Largest `moov` box read.
pub(super) const MAX_MOOV: u64 = 64 * 1024 * 1024;

/// D-312: the `moov` bytes and sample count one plan may hold, from the
/// memory the stage has.
#[derive(Debug, Clone, Copy)]
pub(super) struct IndexCaps {
    pub(super) moov: u64,
    pub(super) samples: usize,
}

impl IndexCaps {
    /// Bytes a plan holds at most: the best index and the one being read,
    /// each with its sample list.
    pub(super) fn held_bytes(self) -> u64 {
        let samples = (self.samples * std::mem::size_of::<SampleAt>()) as u64;
        2 * self.moov.saturating_add(samples)
    }
}
/// D-282: the bytes of one sample read to check its NAL prefix. The check
/// accepts a prefix, so a huge declared sample costs no more than this.
const MAX_SAMPLE_CHECK: u64 = 1024 * 1024;

/// Whether a sample lies inside the media payload, with checked arithmetic.
fn sample_inside(s: &SampleAt, media_start: u64, media_end: u64) -> bool {
    s.offset >= media_start
        && s.offset
            .checked_add(s.size)
            .is_some_and(|end| end <= media_end)
}

pub(super) struct Mp4Plan {
    len: u64,
    head_proven: u64,
    /// Video samples, in file order.
    samples: Vec<SampleAt>,
    /// A `moov` box after the media data: its file offset, its image offset
    /// and its bytes.
    tail: Option<(u64, u64, Vec<u8>)>,
    /// More than one `moov` box matched the head equally well.
    pub(super) ambiguous_index: bool,
}

impl Plan for Mp4Plan {
    fn len(&self) -> u64 {
        self.len
    }
    fn head_proven(&self) -> u64 {
        self.head_proven
    }
    fn count(&self) -> usize {
        self.samples.len() + usize::from(self.tail.is_some())
    }
    fn span(&self, i: usize) -> (u64, u64) {
        match self.samples.get(i) {
            Some(s) => (s.offset, s.offset.saturating_add(s.size)),
            None => self
                .tail
                .as_ref()
                .map_or((self.len, self.len), |(at, _, bytes)| {
                    (*at, at + bytes.len() as u64)
                }),
        }
    }
    fn check(&self, i: usize, read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<u64> {
        match self.samples.get(i) {
            Some(s) => {
                let len_size = s.nal_len?;
                let bytes = read(s.offset, usize::try_from(s.size).ok()?)?;
                if bytes.len() as u64 != s.size || !nal_prefix_ok(&bytes, s.size, len_size, s.hevc)
                {
                    return None;
                }
                // The NAL walk reads the length fields and unit headers
                // only: a break inside the last unit's payload passes it.
                Some(s.offset + last_unit_header(&bytes, len_size))
            }
            None => {
                let (at, _, bytes) = self.tail.as_ref()?;
                (read(*at, bytes.len()).as_deref() == Some(bytes.as_slice()))
                    .then(|| at + bytes.len() as u64)
            }
        }
    }
    fn locator(&self, i: usize) -> Option<Locator> {
        match self.samples.get(i) {
            Some(s) => Some(Locator::At(s.offset)),
            None => self
                .tail
                .as_ref()
                .map(|(at, image, _)| Locator::Fixed(*at, *image)),
        }
    }
    fn locate(&self, i: usize, window: &[u8]) -> bool {
        self.samples.get(i).is_some_and(|s| {
            s.nal_len
                .is_some_and(|len_size| nal_prefix_ok(window, s.size, len_size, s.hevc))
        })
    }
    fn strong(&self) -> bool {
        false
    }
    /// Compressed video and audio are close to random; text, zeros and
    /// other low-entropy data inside the media data are not.
    fn foreign(&self, cluster: &[u8]) -> bool {
        entropy(cluster) < FOREIGN_ENTROPY
    }
}

/// Bits per byte below which a cluster inside the media data looks foreign.
const FOREIGN_ENTROPY: f64 = 6.0;

fn entropy(bytes: &[u8]) -> f64 {
    let mut counts = [0u32; 256];
    for &b in bytes {
        if let Some(c) = counts.get_mut(usize::from(b)) {
            *c += 1;
        }
    }
    let n = bytes.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = f64::from(c) / n;
            -p * p.log2()
        })
        .sum()
}

/// One top-level box of the head.
#[derive(Debug, Clone, Copy)]
struct Top {
    kind: [u8; 4],
    start: u64,
    size: u64,
}

/// The top-level boxes the head holds, up to and including the media data.
fn head_boxes(space: &Space<'_>, head: u64, room: u64) -> Option<Vec<Top>> {
    let mut out = Vec::new();
    let mut at = 0u64;
    for _ in 0..MAX_HOPS {
        if at.checked_add(16)? > room {
            break;
        }
        let window = space.read(head + at, 16)?;
        let (kind, size) = box_head(&window)?;
        if !kind.iter().all(|b| b.is_ascii_alphanumeric() || *b == b' ') {
            return None;
        }
        out.push(Top {
            kind,
            start: at,
            size,
        });
        if kind == *b"mdat" {
            break;
        }
        at = at.checked_add(size)?;
    }
    (out.first()?.kind == *b"ftyp").then_some(out)
}

/// The payload start of a box (after a 32- or 64-bit size).
fn payload(space: &Space<'_>, head: u64, top: &Top) -> Option<u64> {
    let window = space.read(head + top.start, 4)?;
    let small = u32::from_be_bytes(window.try_into().ok()?);
    Some(top.start + if small == 1 { 16 } else { 8 })
}

/// Build the plan for the MP4 head at image byte `head`.
pub(super) fn plan(
    space: &Space<'_>,
    head: u64,
    clock: Clock<'_>,
    caps: IndexCaps,
) -> Option<Mp4Plan> {
    let extent = space.extent_of(head)?;
    let room = extent.end() - head;
    let boxes = head_boxes(space, head, room)?;
    let mdat = *boxes.iter().find(|b| b.kind == *b"mdat")?;
    let media_start = payload(space, head, &mdat)?;
    let media_end = mdat.start.checked_add(mdat.size)?;
    if let Some(moov) = boxes.iter().find(|b| b.kind == *b"moov") {
        // Index first: the head holds it whole, and the file ends with the
        // media data (D-152 makes the same assumption).
        if moov.start + moov.size > room || moov.size > caps.moov {
            return None;
        }
        let bytes = space.read(head + moov.start, usize::try_from(moov.size).ok()?)?;
        let samples = sample_layout(&bytes, caps.samples, None).ok()??;
        if !samples
            .iter()
            .all(|s| sample_inside(s, media_start, media_end))
        {
            return None;
        }
        return Some(Mp4Plan {
            len: media_end,
            head_proven: media_start,
            samples: samples
                .into_iter()
                .filter(|s| s.nal_len.is_some())
                .collect(),
            tail: None,
            ambiguous_index: false,
        });
    }
    tail_plan(space, head, room, (media_start, media_end), (clock, caps))
}

/// Index last: find the `moov` box that starts where the media data ends,
/// and that describes the samples the head holds.
fn tail_plan(
    space: &Space<'_>,
    head: u64,
    room: u64,
    (media_start, media_end): (u64, u64),
    (clock, caps): (Clock<'_>, IndexCaps),
) -> Option<Mp4Plan> {
    let cs = space.cs;
    let head_end = head + room;
    let skip = |start: u64| start >= head && start < head_end && start - head < media_end.min(room);
    let hit = |window: &[u8]| moov_len(window).is_some();
    // D-721 (review N1): the sweep ends at the stop too; the caller tells
    // the endings apart by the clock.
    let places = space
        .sweep(media_end % cs, &skip, &hit, clock, MAX_SWEEP_HITS)
        .ok()?;
    best_tail(
        space,
        (head, room),
        (media_start, media_end),
        &places,
        (clock, caps),
    )
}

/// The best of the `moov` boxes the sweep found at `places` (cluster
/// starts) for the head at image byte `head`.
///
/// D-628 (review S8): every place reads and parses a whole `moov` box and
/// up to 64 samples, so the deadline is asked before each place and inside
/// [`head_score`]; the file's length is added with a check.
fn best_tail(
    space: &Space<'_>,
    (head, room): (u64, u64),
    (media_start, media_end): (u64, u64),
    places: &[u64],
    (clock, caps): (Clock<'_>, IndexCaps),
) -> Option<Mp4Plan> {
    let cs = space.cs;
    // D-282: only the best candidate is kept; a tie with different bytes
    // only marks the index ambiguous.
    let mut best: Option<(usize, u64, Vec<u8>, Vec<SampleAt>)> = None;
    let mut ambiguous_index = false;
    for &cluster in places {
        if clock.over() {
            return None;
        }
        let at = cluster.checked_add(media_end % cs)?;
        let Some(len) = space.read(at, 16).and_then(|w| moov_len(&w)) else {
            continue;
        };
        let fits = space
            .extent_of(at)
            .is_some_and(|e| at.checked_add(len).is_some_and(|end| end <= e.end()));
        if len > caps.moov || !fits {
            continue;
        }
        let Some(bytes) = usize::try_from(len).ok().and_then(|n| space.read(at, n)) else {
            continue;
        };
        let Some(samples) = sample_layout(&bytes, caps.samples, None).ok().flatten() else {
            continue;
        };
        if samples.is_empty()
            || !samples
                .iter()
                .all(|s| sample_inside(s, media_start, media_end))
        {
            continue;
        }
        let score = head_score(space, (head, room), &samples, clock);
        if score == 0 {
            continue;
        }
        match &best {
            Some(b) if b.0 > score => {}
            Some(b) if b.0 == score => ambiguous_index |= b.2 != bytes,
            _ => {
                best = Some((score, at, bytes, samples));
                ambiguous_index = false;
            }
        }
    }
    let (_, at, bytes, samples) = best?;
    Some(Mp4Plan {
        len: media_end.checked_add(bytes.len() as u64)?,
        head_proven: media_start,
        samples: samples
            .into_iter()
            .filter(|s| s.nal_len.is_some())
            .collect(),
        tail: Some((media_end, at, bytes)),
        ambiguous_index,
    })
}

/// How many video samples from the first one the head's own bytes hold
/// exactly as the index says. D-628: the count ends at the deadline (and,
/// D-721, at the stop).
fn head_score(
    space: &Space<'_>,
    (head, room): (u64, u64),
    samples: &[SampleAt],
    clock: Clock<'_>,
) -> usize {
    let mut score = 0;
    for s in samples.iter().filter(|s| s.nal_len.is_some()).take(64) {
        if clock.over() {
            break;
        }
        let Some(len_size) = s.nal_len else { break };
        if s.offset.checked_add(s.size).is_none_or(|end| end > room) {
            break;
        }
        let ok = usize::try_from(s.size.min(MAX_SAMPLE_CHECK))
            .ok()
            .and_then(|n| space.read(head + s.offset, n))
            .is_some_and(|bytes| nal_prefix_ok(&bytes, s.size, len_size, s.hevc));
        if !ok {
            break;
        }
        score += 1;
    }
    score
}

/// Where the header of the last NAL unit of a checked sample ends.
fn last_unit_header(sample: &[u8], len_size: u8) -> u64 {
    let len_size = u64::from(len_size);
    let mut pos = 0u64;
    let mut last = 0u64;
    while pos < sample.len() as u64 {
        let length = (0..len_size).fold(0u64, |acc, j| {
            let byte = usize::try_from(pos + j)
                .ok()
                .and_then(|at| sample.get(at))
                .copied()
                .unwrap_or(0);
            (acc << 8) | u64::from(byte)
        });
        last = pos + len_size + 2;
        pos = pos.saturating_add(len_size).saturating_add(length);
    }
    last.min(sample.len() as u64)
}

/// D-628 (review S8): the tail plan's loop over `moov` places and its head
/// score end at the deadline.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::super::*;
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CountingSource {
        data: Vec<u8>,
        reads: AtomicU64,
    }

    impl ImageSource for CountingSource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if start >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    #[test]
    fn d628_mp4_tail_plan_ends_at_the_deadline() {
        let source = CountingSource {
            data: vec![0u8; 64 * 512],
            reads: AtomicU64::new(0),
        };
        let space = Space {
            source: &source,
            cs: 512,
            base: 0,
            extents: vec![Extent {
                offset: 0,
                len: 64 * 512,
            }],
        };
        let caps = IndexCaps {
            moov: MAX_MOOV,
            samples: MAX_SAMPLES,
        };
        let places: Vec<u64> = (8..64).map(|c| c * 512).collect();
        let reads = || source.reads.load(Ordering::SeqCst);
        let never = Stop::never();
        let later = Clock {
            deadline: Instant::now() + Duration::from_secs(600),
            stop: &never,
        };
        let expired = Clock {
            deadline: Instant::now(),
            stop: &never,
        };

        assert!(best_tail(&space, (0, 4096), (64, 4096), &places, (later, caps)).is_none());
        let before = reads();
        assert!(before >= places.len() as u64, "every place is read");
        assert!(best_tail(&space, (0, 4096), (64, 4096), &places, (expired, caps)).is_none());
        assert_eq!(reads(), before, "nothing is read past the deadline");

        let samples: Vec<SampleAt> = (0..64)
            .map(|n| SampleAt {
                offset: 64 + n * 16,
                size: 16,
                nal_len: Some(4),
                hevc: false,
            })
            .collect();
        head_score(&space, (0, 4096), &samples, later);
        let before = reads();
        assert!(before > places.len() as u64);
        assert_eq!(head_score(&space, (0, 4096), &samples, expired), 0);
        assert_eq!(reads(), before, "nothing is read past the deadline");
    }

    /// D-721 (review N1): the tail sweep, the moov boxes it finds and the
    /// head score end at the run's stop, not only at the head's deadline.
    #[test]
    fn d721_mp4_tail_plan_ends_at_the_stop() {
        let source = CountingSource {
            data: vec![0u8; 64 * 512],
            reads: AtomicU64::new(0),
        };
        let space = Space {
            source: &source,
            cs: 512,
            base: 0,
            extents: vec![Extent {
                offset: 0,
                len: 64 * 512,
            }],
        };
        let caps = IndexCaps {
            moov: MAX_MOOV,
            samples: MAX_SAMPLES,
        };
        let interrupt = crate::scan::interrupt::Interrupt::new();
        let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt.clone()));
        interrupt.request();
        let clock = Clock {
            deadline: Instant::now() + Duration::from_secs(600),
            stop: &stop,
        };
        let places: Vec<u64> = (8..64).map(|c| c * 512).collect();
        assert!(tail_plan(&space, 0, 4096, (64, 4096), (clock, caps)).is_none());
        assert!(best_tail(&space, (0, 4096), (64, 4096), &places, (clock, caps)).is_none());
        assert_eq!(
            source.reads.load(Ordering::SeqCst),
            0,
            "nothing is read after a stop"
        );
    }
}
