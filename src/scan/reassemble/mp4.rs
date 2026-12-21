//! D-156: MP4 placed by its sample table. `stco`/`co64`, `stsc` and `stsz`
//! give the offset and size of every sample; an H.264 or H.265 sample is a
//! run of length-prefixed NAL units that must land exactly on its size, which
//! a sample taken from the wrong place cannot do. Other samples (audio) are
//! placed by contiguity only.

use super::space::{Space, MAX_SWEEP_HITS};
use super::walk::{Locator, Plan};
use super::*;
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
    deadline: Instant,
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
    tail_plan(
        space,
        head,
        room,
        (media_start, media_end),
        (deadline, caps),
    )
}

/// Index last: find the `moov` box that starts where the media data ends,
/// and that describes the samples the head holds.
fn tail_plan(
    space: &Space<'_>,
    head: u64,
    room: u64,
    (media_start, media_end): (u64, u64),
    (deadline, caps): (Instant, IndexCaps),
) -> Option<Mp4Plan> {
    let cs = space.cs;
    let head_end = head + room;
    let skip = |start: u64| start >= head && start < head_end && start - head < media_end.min(room);
    let hit = |window: &[u8]| moov_len(window).is_some();
    let places = space.sweep(media_end % cs, &skip, &hit, deadline, MAX_SWEEP_HITS)?;
    // D-282: only the best candidate is kept; a tie with different bytes
    // only marks the index ambiguous.
    let mut best: Option<(usize, u64, Vec<u8>, Vec<SampleAt>)> = None;
    let mut ambiguous_index = false;
    for cluster in places {
        let at = cluster + media_end % cs;
        let Some(len) = space.read(at, 16).and_then(|w| moov_len(&w)) else {
            continue;
        };
        let fits = space.extent_of(at).is_some_and(|e| at + len <= e.end());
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
        let score = head_score(space, head, room, &samples);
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
        len: media_end + bytes.len() as u64,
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
/// exactly as the index says.
fn head_score(space: &Space<'_>, head: u64, room: u64, samples: &[SampleAt]) -> usize {
    let mut score = 0;
    for s in samples.iter().filter(|s| s.nal_len.is_some()).take(64) {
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
