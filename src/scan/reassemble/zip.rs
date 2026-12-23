//! D-156: ZIP and OOXML packages placed by their central directory. The
//! directory gives every entry's local-header offset, compressed size and
//! CRC-32; an entry read from the right clusters inflates to exactly its size
//! with exactly its CRC, which data from anywhere else does not.

use super::space::{read_file, Run, Space};
use super::walk::{Bridge, Clock, Locator, Plan};
use super::Miss;
use super::*;
use crate::scan::budget::MemoryBudget;
use flate2::{Decompress, FlushDecompress, Status as InflateStatus};
use miniz_oxide::inflate::stream::{inflate, InflateState};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

const LOCAL_SIG: &[u8; 4] = b"PK\x03\x04";
const CENTRAL_SIG: &[u8; 4] = b"PK\x01\x02";
const EOCD_SIG: &[u8; 4] = b"PK\x05\x06";
const DESCRIPTOR_SIG: &[u8; 4] = b"PK\x07\x08";
const EOCD_LEN: u64 = 22;
const LOCAL_LEN: u64 = 30;
const CENTRAL_LEN: usize = 46;
/// End-of-directory records looked at per volume.
const MAX_EOCDS: usize = 4096;
/// Largest central directory read.
const MAX_DIRECTORY: u64 = 16 * 1024 * 1024;
/// Largest compressed entry checked in memory.
const MAX_ENTRY: u64 = 256 * 1024 * 1024;
/// Entries of the head read to match a directory to it.
const HEAD_MATCH: usize = 8;

fn le16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

#[derive(Debug, Clone)]
struct Entry {
    flags: u16,
    method: u16,
    crc: u32,
    csize: u64,
    usize: u64,
    name: Vec<u8>,
    local: u64,
    /// Where the next entry's local header (or the directory) starts.
    end: u64,
}

pub(super) struct ZipPlan {
    /// D-281: shared with the index's directory, not copied out of the
    /// bytes it charged.
    entries: Arc<[Entry]>,
    cd_offset: u64,
    /// Directory and end record, and the image byte they start at.
    tail: Arc<[u8]>,
    tail_image: u64,
    pub(super) ambiguous_index: bool,
}

impl Plan for ZipPlan {
    fn len(&self) -> u64 {
        self.cd_offset + self.tail.len() as u64
    }
    fn head_proven(&self) -> u64 {
        0
    }
    fn count(&self) -> usize {
        self.entries.len() + 1
    }
    fn span(&self, i: usize) -> (u64, u64) {
        self.entries
            .get(i)
            .map_or((self.cd_offset, self.len()), |e| (e.local, e.end))
    }
    fn check(&self, i: usize, read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<u64> {
        let Some(entry) = self.entries.get(i) else {
            let bytes = read(self.cd_offset, self.tail.len())?;
            return (bytes.as_slice() == &*self.tail).then(|| self.len());
        };
        let region = read(entry.local, usize::try_from(entry.end - entry.local).ok()?)?;
        entry_ok(entry, &region).then_some(entry.end)
    }
    fn locator(&self, i: usize) -> Option<Locator> {
        Some(match self.entries.get(i) {
            Some(e) => Locator::At(e.local),
            None => Locator::Fixed(self.cd_offset, self.tail_image),
        })
    }
    fn locate(&self, i: usize, window: &[u8]) -> bool {
        self.entries
            .get(i)
            .is_some_and(|e| local_matches(e, window))
    }
    fn strong(&self) -> bool {
        true
    }
    fn bridge(&self, i: usize, bridge: &Bridge<'_, '_>) -> Option<Vec<Run>> {
        let entry = self.entries.get(i)?;
        if entry.method != 8 || entry.flags & 1 != 0 {
            return None;
        }
        let header = read_file(bridge.space, bridge.runs, entry.local, LOCAL_LEN as usize)?;
        if !header.starts_with(LOCAL_SIG) {
            return None;
        }
        let name_len = u64::from(le16(&header, 26)?);
        let extra_len = u64::from(le16(&header, 28)?);
        let data_start = entry.local + LOCAL_LEN + name_len + extra_len;
        let mut search = Splice {
            bridge,
            entry,
            data_end: data_start + entry.csize,
            feeds: 0,
            hit_filler: false,
            splices: 0,
            limit: SPLICE_CALLS,
            out: vec![0u8; INFLATE_OUT],
            input: Vec::new(),
        };
        let start = Stream {
            state: InflateState::new_boxed(DataFormat::Raw),
            crc: crc32fast::Hasher::new(),
            produced: 0,
        };
        let runs = search.extend(bridge.runs.to_vec(), start, data_start, 0)?;
        // The descriptor and the next header must follow from the runs.
        let region = read_file(
            bridge.space,
            &runs,
            entry.local,
            usize::try_from(entry.end - entry.local).ok()?,
        )?;
        entry_ok(entry, &region).then_some(runs)
    }
}

/// Inflater, CRC and output count of a stream fed up to some file byte.
#[derive(Clone)]
struct Stream {
    state: Box<InflateState>,
    crc: crc32fast::Hasher,
    produced: u64,
}

/// How feeding a stream through runs ended.
enum Fed {
    /// The data ended where it should, with the directory's size and CRC.
    Done,
    /// The data cannot continue in file cluster `.0`.
    Bad(u64),
    /// File cluster `.0` is not placed.
    Open(u64),
}

/// Equal bytes that end a deflate stream's data (filler).
const FILLER_RUN: usize = 256;
/// Breaks tried before the cluster where a stream fails: at least this many
/// clusters, and at least `SPLICE_BACK_BYTES` (wrong data can inflate for a
/// while before the inflater sees it).
const SPLICE_BACK: u64 = 4;
const SPLICE_BACK_BYTES: u64 = 4 * 1024;
/// Clusters a candidate continuation is fed to rank it.
const SPLICE_AHEAD: u64 = 24;
/// Candidate continuations followed per break.
const SPLICE_KEEP: usize = 3;
/// Tied candidate continuations kept per break.
const SPLICE_TIES: usize = 16;
/// Break positions tried per entry, over the whole search.
const SPLICE_CALLS: usize = 1024;
/// Breaks inside one entry.
const SPLICE_DEPTH: usize = 16;
/// Clusters fed per entry.
const SPLICE_FEEDS: u64 = 4_000_000;

/// The search for the runs of one deflate entry split more than once: the
/// inflater says where the data stops making sense, and each free cluster is
/// tried as the continuation; the CRC at the end proves the result.
struct Splice<'b, 's, 'a> {
    bridge: &'b Bridge<'s, 'a>,
    entry: &'b Entry,
    data_end: u64,
    feeds: u64,
    /// Whether the last cluster fed was filler.
    hit_filler: bool,
    /// Breaks tried so far, and how many the current branch may reach.
    splices: usize,
    limit: usize,
    /// Inflater output, reused by every feed.
    out: Vec<u8>,
    /// Input read for a feed, reused by every feed.
    input: Vec<u8>,
}

/// Inflater output buffer size.
const INFLATE_OUT: usize = 64 * 1024;

/// D-312: what one splice search holds besides its streams: the chunk read
/// for many clusters at once (at most [`SCAN_CHUNK_BYTES`], but a whole
/// cluster), one cluster of feed input and the inflater's output.
pub(super) fn splice_window(cs: u64) -> u64 {
    SCAN_CHUNK_BYTES
        .max(cs)
        .saturating_add(cs)
        .saturating_add(INFLATE_OUT as u64)
}
/// Free clusters read at once when every one is tried as a continuation.
const SCAN_CHUNK: u64 = 256;
/// D-218: the most bytes one window read asks for, past a single cluster.
const SCAN_CHUNK_BYTES: u64 = 1 << 20;

impl Splice<'_, '_, '_> {
    fn cs(&self) -> u64 {
        self.bridge.space.cs
    }

    fn back(&self) -> u64 {
        SPLICE_BACK.max(SPLICE_BACK_BYTES / self.cs())
    }

    /// Feed file bytes `[from, to)` (inside one cluster) at image `image`.
    fn feed(&mut self, stream: &mut Stream, image: u64, len: usize) -> Option<bool> {
        let mut input = std::mem::take(&mut self.input);
        let fed = match self.bridge.space.read_into(image, len, &mut input) {
            Some(()) => self.feed_bytes(stream, &input),
            None => None,
        };
        self.input = input;
        fed
    }

    /// Feed `input`, the next bytes of the entry's data.
    fn feed_bytes(&mut self, stream: &mut Stream, input: &[u8]) -> Option<bool> {
        self.feeds += 1;
        // Deflate output of any real encoder never holds this many equal
        // bytes in a row; filler (a zeroed gap) would inflate as one literal
        // repeated and hide where the data ends.
        // Compared as two overlapping slices, which is a fast memcmp: free
        // space is mostly zeroed clusters.
        self.hit_filler =
            input.len() >= FILLER_RUN && input.get(1..) == input.get(..input.len() - 1);
        if self.hit_filler {
            return Some(false);
        }
        let mut rest: &[u8] = input;
        let out = &mut self.out;
        loop {
            let result = inflate(&mut stream.state, rest, out, MZFlush::None);
            let written = out.get(..result.bytes_written).unwrap_or(&[]);
            stream.produced += written.len() as u64;
            stream.crc.update(written);
            rest = rest.get(result.bytes_consumed..).unwrap_or(&[]);
            if stream.produced > self.entry.usize {
                return Some(false);
            }
            match result.status {
                Ok(MZStatus::StreamEnd) => return Some(rest.is_empty()),
                Ok(_) | Err(MZError::Buf) => {
                    if rest.is_empty() && result.bytes_written < out.len() {
                        return Some(true);
                    }
                    if result.bytes_consumed == 0 && result.bytes_written == 0 {
                        return Some(rest.is_empty());
                    }
                }
                Err(_) => return Some(false),
            }
        }
    }

    /// Whether a fed stream ended exactly as the directory says.
    fn finished(&self, stream: &Stream) -> bool {
        stream.produced == self.entry.usize && stream.crc.clone().finalize() == self.entry.crc
    }

    /// Feed from file byte `pos` through `runs` until the data ends, fails
    /// or leaves the runs, at most `limit` clusters. Snapshots at cluster
    /// starts go to `snaps`.
    fn run(
        &mut self,
        runs: &[Run],
        stream: &mut Stream,
        mut pos: u64,
        limit: u64,
        snaps: &mut Vec<(u64, Stream)>,
    ) -> Fed {
        let cs = self.cs();
        let mut fed = 0;
        self.hit_filler = false;
        while pos < self.data_end {
            let fc = pos / cs;
            let image = runs.iter().find_map(|r| r.image_offset(pos, cs));
            if fed >= limit || image.is_none() {
                if pos.is_multiple_of(cs) {
                    snaps.push((fc, stream.clone()));
                }
                return Fed::Open(fc);
            }
            let Some(image) = image else {
                return Fed::Open(fc);
            };
            if pos.is_multiple_of(cs) {
                snaps.push((fc, stream.clone()));
                if snaps.len() as u64 > self.back() + 1 {
                    snaps.remove(0);
                }
            }
            let end = ((fc + 1) * cs).min(self.data_end);
            let len = usize::try_from(end - pos).unwrap_or(0);
            match self.feed(stream, image, len) {
                Some(true) => {}
                _ => return Fed::Bad(fc),
            }
            pos = end;
            fed += 1;
        }
        if self.finished(stream) {
            Fed::Done
        } else {
            Fed::Bad((self.data_end.saturating_sub(1)) / cs)
        }
    }

    /// Place the rest of the entry from file byte `pos`, given `runs` and
    /// the stream fed up to `pos`.
    fn extend(
        &mut self,
        runs: Vec<Run>,
        mut stream: Stream,
        pos: u64,
        depth: usize,
    ) -> Option<Vec<Run>> {
        if depth > SPLICE_DEPTH || self.feeds > SPLICE_FEEDS || self.bridge.clock.over() {
            return None;
        }
        let mut snaps = Vec::new();
        let stop = match self.run(&runs, &mut stream, pos, u64::MAX, &mut snaps) {
            Fed::Done => return Some(runs),
            Fed::Bad(fc) | Fed::Open(fc) => fc,
        };
        let lo = self.bridge.lo.max(runs.last()?.fc + 1).max(pos / self.cs());
        // Latest break first: where the runs end, the break most often is.
        let back = self.back();
        let breaks: Vec<(u64, Stream)> = snaps
            .into_iter()
            .rev()
            .filter(|(b, _)| *b >= lo && *b <= stop && *b + back >= stop)
            .collect();
        let count = breaks.len();
        for (n, (b, snap)) in breaks.into_iter().enumerate() {
            // Each break position gets its share of what is left.
            let outer = self.limit;
            let share = outer.saturating_sub(self.splices).div_ceil(count - n);
            self.limit = outer.min(self.splices + share.max(1));
            let found = self.splice_at(&runs, b, snap, depth);
            self.limit = outer;
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// Try every free cluster as the continuation of the file at cluster
    /// `b`, the stream being fed up to there.
    fn splice_at(&mut self, runs: &[Run], b: u64, snap: Stream, depth: usize) -> Option<Vec<Run>> {
        self.splices += 1;
        if self.splices > self.limit {
            return None;
        }
        let cs = self.cs();
        let space = self.bridge.space;
        let mut kept: Vec<Run> = runs
            .iter()
            .filter(|r| r.fc < b)
            .map(|r| Run {
                len: r.len.min(b - r.fc),
                ..*r
            })
            .collect();
        kept.retain(|r| r.len > 0);
        // The best continuations so far, by clusters explained; the stream
        // is fed again from `snap` when one is followed.
        let mut ranked: Vec<(u64, bool, u64, u64)> = Vec::new();
        let last = self.data_end.saturating_sub(1) / cs;
        let mut full = 0;
        // The first cluster of a continuation is fed from `snap`, held in
        // `scratch`, straight from a chunk read for many clusters at once:
        // nearly every free cluster fails there.
        let first = usize::try_from((self.data_end - b * cs).min(cs)).ok()?;
        let mut scratch = snap.clone();
        // Whether `scratch` was fed since it was last set to `snap`.
        let mut dirty = false;
        let mut chunk = Vec::new();
        for extent in &space.extents {
            let mut chunk_at = extent.offset;
            while chunk_at < extent.end() {
                // D-218 (Low 12): at most `SCAN_CHUNK_BYTES` per read (but a
                // whole cluster), so a huge exFAT cluster does not make the
                // window gigabytes of uncharged memory.
                let clusters = SCAN_CHUNK
                    .min((SCAN_CHUNK_BYTES / cs).max(1))
                    .min((extent.end() - chunk_at) / cs);
                if clusters == 0 {
                    break;
                }
                space.read_into(chunk_at, usize::try_from(clusters * cs).ok()?, &mut chunk)?;
                for k in 0..clusters {
                    let image = chunk_at + k * cs;
                    if self.bridge.clock.over() || self.feeds > SPLICE_FEEDS {
                        return None;
                    }
                    let probe = Run {
                        fc: b,
                        vol: image,
                        len: 1,
                    };
                    if super::space::overlaps(&probe, &kept, cs) {
                        continue;
                    }
                    let from = usize::try_from(k * cs).ok()?;
                    let Some(bytes) = chunk.get(from..from + first) else {
                        continue;
                    };
                    if dirty {
                        scratch.clone_from(&snap);
                    }
                    let ok = self.feed_bytes(&mut scratch, bytes);
                    // Filler is refused before the inflater sees it.
                    dirty = !self.hit_filler;
                    if ok != Some(true) {
                        continue;
                    }
                    let room = (extent.end() - image) / cs;
                    let new = Run {
                        fc: b,
                        vol: image,
                        len: room.min(self.bridge.clusters.saturating_sub(b)),
                    };
                    let mut trial = kept.clone();
                    trial.push(new);
                    let mut ignore = Vec::new();
                    let fed = self.run(
                        &trial,
                        &mut scratch,
                        b * cs + first as u64,
                        SPLICE_AHEAD - 1,
                        &mut ignore,
                    );
                    let progress = match fed {
                        Fed::Done => return Some(trial),
                        // A continuation has to explain at least its first cluster.
                        Fed::Bad(fc) if fc <= b + 1 => continue,
                        Fed::Bad(fc) | Fed::Open(fc) => fc - b,
                    };
                    if progress >= SPLICE_AHEAD {
                        full += 1;
                        // Inside a stored block any bytes inflate: the inflater
                        // tells nothing here.
                        if full > SPLICE_KEEP {
                            return None;
                        }
                    }
                    // Among equals, a continuation that ends at filler says where
                    // its next break is; one that runs to the end of the entry
                    // with the wrong CRC needs a break it gives no sign of.
                    // Data that runs to the end of the entry should have
                    // inflated to nearly its size; garbage rarely does.
                    let short = if b + progress >= last {
                        self.entry.usize.saturating_sub(scratch.produced)
                    } else {
                        u64::MAX
                    };
                    ranked.push((progress, !self.hit_filler, short, image));
                    ranked.sort_by_key(|r| (std::cmp::Reverse(r.0), r.1, r.2, r.3));
                    // Keep the best three and those tied with the third, up to
                    // a bound: noise can inflate as far as the right cluster.
                    let floor = ranked.get(SPLICE_KEEP - 1).map(|r| (r.0, r.1));
                    let keep = ranked
                        .iter()
                        .take_while(|r| {
                            floor.is_none_or(|f| r.0 > f.0 || (r.0 == f.0 && r.1 <= f.1))
                        })
                        .count()
                        .min(SPLICE_TIES);
                    ranked.truncate(keep);
                }
                chunk_at += clusters * cs;
            }
        }
        self.follow_ranked(ranked, &kept, &snap, b, depth)
    }

    /// Follows the ranked continuations of a splice at cluster `b`, best
    /// first, each with its share of the splice budget that is left.
    fn follow_ranked(
        &mut self,
        ranked: Vec<(u64, bool, u64, u64)>,
        kept: &[Run],
        snap: &Stream,
        b: u64,
        depth: usize,
    ) -> Option<Vec<Run>> {
        let cs = self.cs();
        let space = self.bridge.space;
        let count = ranked.len();
        for (n, (_, _, _, image)) in ranked.into_iter().enumerate() {
            // Each candidate gets its share of what is left, so that a wrong
            // one cannot use up the search before the right one is tried.
            let outer = self.limit;
            let share = outer.saturating_sub(self.splices).div_ceil(count - n);
            self.limit = outer.min(self.splices + share.max(1));
            let room = space.extent_of(image).map_or(1, |e| (e.end() - image) / cs);
            let mut trial = kept.to_vec();
            trial.push(Run {
                fc: b,
                vol: image,
                len: room.min(self.bridge.clusters.saturating_sub(b)),
            });
            let found = self.extend(trial, snap.clone(), b * cs, depth + 1);
            self.limit = outer;
            if found.is_some() {
                return found;
            }
        }
        None
    }
}

/// Whether `window` starts with the local header of `entry`.
fn local_matches(entry: &Entry, window: &[u8]) -> bool {
    let name_len = usize::from(le16(window, 26).unwrap_or(0));
    window.starts_with(LOCAL_SIG)
        && le16(window, 8) == Some(entry.method)
        && le16(window, 6).is_some_and(|f| f & 1 == entry.flags & 1)
        && name_len == entry.name.len()
        && window
            .get(30..30 + name_len.min(window.len().saturating_sub(30)))
            .is_some_and(|name| entry.name.starts_with(name))
}

/// Whether `region`, the bytes from the entry's local header to the next
/// entry, is exactly that entry: header, data with the directory's CRC, and
/// the data descriptor if one is flagged.
fn entry_ok(entry: &Entry, region: &[u8]) -> bool {
    if !local_matches(entry, region) {
        return false;
    }
    let (Some(name_len), Some(extra_len)) = (le16(region, 26), le16(region, 28)) else {
        return false;
    };
    let start = LOCAL_LEN + u64::from(name_len) + u64::from(extra_len);
    let end = start + entry.csize;
    let Some(data) = usize::try_from(start)
        .ok()
        .zip(usize::try_from(end).ok())
        .and_then(|(a, b)| region.get(a..b))
    else {
        return false;
    };
    if entry.flags & 1 != 0 {
        // Encrypted data has no CRC that can be computed here.
        return false;
    }
    if !data_ok(entry, data) {
        return false;
    }
    let rest = region
        .get(usize::try_from(end).unwrap_or(usize::MAX)..)
        .unwrap_or(&[]);
    if entry.flags & 0x0008 == 0 {
        return rest.is_empty();
    }
    let crc = entry.crc.to_le_bytes();
    let with_sig =
        rest.len() == 16 && rest.starts_with(DESCRIPTOR_SIG) && rest.get(4..8) == Some(&crc[..]);
    let without = rest.len() == 12 && rest.get(0..4) == Some(&crc[..]);
    let zip64 =
        rest.len() == 24 && rest.starts_with(DESCRIPTOR_SIG) && rest.get(4..8) == Some(&crc[..]);
    with_sig || without || zip64
}

/// Whether the entry data decodes to its size and CRC.
fn data_ok(entry: &Entry, data: &[u8]) -> bool {
    let mut crc = crc32fast::Hasher::new();
    match entry.method {
        0 => {
            if data.len() as u64 != entry.usize {
                return false;
            }
            crc.update(data);
        }
        8 => {
            let mut inflater = Decompress::new(false);
            let mut out = vec![0u8; 64 * 1024];
            let mut rest = data;
            let mut produced = 0u64;
            loop {
                let (before_in, before_out) = (inflater.total_in(), inflater.total_out());
                let status = inflater.decompress(rest, &mut out, FlushDecompress::None);
                let consumed = usize::try_from(inflater.total_in() - before_in)
                    .unwrap_or(usize::MAX)
                    .min(rest.len());
                let written = usize::try_from(inflater.total_out() - before_out)
                    .unwrap_or(usize::MAX)
                    .min(out.len());
                rest = rest.get(consumed..).unwrap_or(&[]);
                produced += written as u64;
                if produced > entry.usize {
                    return false;
                }
                crc.update(out.get(..written).unwrap_or(&[]));
                match status {
                    Ok(InflateStatus::StreamEnd) => break,
                    Ok(_) if consumed == 0 && written == 0 => return false,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
            if !rest.is_empty() || produced != entry.usize {
                return false;
            }
        }
        _ => return false,
    }
    crc.finalize() == entry.crc
}

/// One end record found in free space, with the directory before it.
struct Directory {
    image: u64,
    tail: Arc<[u8]>,
    cd_offset: u64,
    entries: Arc<[Entry]>,
}

/// Parse the directory and end record that `tail` holds.
fn parse_directory(tail: &[u8], cd_size: u64, cd_offset: u64, count: usize) -> Option<Vec<Entry>> {
    let mut entries = Vec::with_capacity(count);
    let mut at = 0usize;
    for _ in 0..count {
        if !tail.get(at..)?.starts_with(CENTRAL_SIG) {
            return None;
        }
        let field = |o: usize| le32(tail, at + o);
        let half = |o: usize| le16(tail, at + o);
        let (name_len, extra_len, comment_len) = (
            usize::from(half(28)?),
            usize::from(half(30)?),
            usize::from(half(32)?),
        );
        let csize = u64::from(field(20)?);
        let usize_ = u64::from(field(24)?);
        let local = u64::from(field(42)?);
        if csize == 0xFFFF_FFFF || usize_ == 0xFFFF_FFFF || local == 0xFFFF_FFFF {
            // ZIP64 sizes or offsets are not followed (D-156).
            return None;
        }
        let name = tail
            .get(at + CENTRAL_LEN..at + CENTRAL_LEN + name_len)?
            .to_vec();
        entries.push(Entry {
            flags: half(8)?,
            method: half(10)?,
            crc: field(16)?,
            csize,
            usize: usize_,
            name,
            local,
            end: 0,
        });
        at += CENTRAL_LEN + name_len + extra_len + comment_len;
    }
    if at as u64 != cd_size {
        return None;
    }
    entries.sort_by_key(|e| e.local);
    let mut next = cd_offset;
    for e in entries.iter_mut().rev() {
        if e.local + LOCAL_LEN + e.csize > next {
            return None;
        }
        e.end = next;
        next = e.local;
    }
    (entries.first()?.local == 0).then_some(entries)
}

/// Every end record in free space that fits the cluster grid, with its
/// directory. D-260: each kept directory is charged to `--max-memory`
/// (twice its bytes, for the parsed entries); once the budget is full the
/// search stops and `held` says what was charged.
///
/// D-722 (review P8): the second value is the clock's ending when the search
/// or the reading of the directories stopped early, so that the list is
/// partial.
fn directories(
    space: &Space<'_>,
    clock: Clock<'_>,
    budget: &MemoryBudget,
    held: &mut u64,
) -> (Vec<Directory>, Option<Miss>) {
    let mut out = Vec::new();
    let (found, mut cut) = space.find_all(EOCD_SIG, MAX_EOCDS, clock);
    for image in found {
        // D-281: reading and parsing each directory is work of its own.
        if let Some(end) = clock.ended() {
            cut = Some(end);
            break;
        }
        let Some(record) = space.read(image, EOCD_LEN as usize) else {
            continue;
        };
        let (Some(disk), Some(cd_disk), Some(here), Some(total)) = (
            le16(&record, 4),
            le16(&record, 6),
            le16(&record, 8),
            le16(&record, 10),
        ) else {
            continue;
        };
        let (Some(cd_size), Some(cd_offset), Some(comment)) =
            (le32(&record, 12), le32(&record, 16), le16(&record, 20))
        else {
            continue;
        };
        let (cd_size, cd_offset) = (u64::from(cd_size), u64::from(cd_offset));
        if disk != 0 || cd_disk != 0 || here != total || total == 0 || cd_size > MAX_DIRECTORY {
            continue;
        }
        let end_off = cd_offset + cd_size;
        let Some(start) = image.checked_sub(cd_size) else {
            continue;
        };
        let rel = image.checked_sub(space.base).map(|r| r % space.cs);
        let len = cd_size + EOCD_LEN + u64::from(comment);
        let contiguous = space
            .extent_of(start)
            .is_some_and(|e| e.offset <= start && start + len <= e.end());
        if rel != Some(end_off % space.cs) || !contiguous {
            continue;
        }
        let charge = len.saturating_mul(2);
        if !matches!(
            budget.try_reserve(charge, "a ZIP central directory"),
            Ok(true)
        ) {
            break;
        }
        let Some(tail) = usize::try_from(len).ok().and_then(|n| space.read(start, n)) else {
            budget.release(charge);
            continue;
        };
        let Some(entries) = parse_directory(&tail, cd_size, cd_offset, usize::from(total)) else {
            budget.release(charge);
            continue;
        };
        *held = held.saturating_add(charge);
        out.push(Directory {
            image: start,
            tail: tail.into(),
            cd_offset,
            entries: entries.into(),
        });
    }
    (out, cut)
}

/// The directories of a volume, found once and shared by its heads.
pub(super) struct ZipIndex {
    dirs: Vec<Directory>,
    budget: Arc<MemoryBudget>,
    /// Bytes of `budget` the kept directories hold (D-260).
    held: u64,
    /// D-722: how the clock cut the search short, if it did.
    cut: Option<Miss>,
}

impl Drop for ZipIndex {
    fn drop(&mut self) {
        self.budget.release(self.held);
    }
}

impl ZipIndex {
    pub(super) fn new(space: &Space<'_>, clock: Clock<'_>, budget: &Arc<MemoryBudget>) -> Self {
        let mut held = 0;
        let (dirs, cut) = directories(space, clock, budget, &mut held);
        Self {
            dirs,
            budget: Arc::clone(budget),
            held,
            cut,
        }
    }

    /// D-722 (review P8): [`Miss::Deadline`] or [`Miss::Stopped`] when the
    /// directories were not all looked for, so that a head this index does
    /// not plan may still have one.
    pub(super) fn cut(&self) -> Option<&Miss> {
        self.cut.as_ref()
    }

    /// The plan for the ZIP head at image byte `head`: the directory whose
    /// first entries the head holds. D-260: a package longer than
    /// `max_size` is never kept, so its entries are not read; each entry read
    /// is charged to `--max-memory` while it is checked.
    pub(super) fn plan(
        &self,
        space: &Space<'_>,
        head: u64,
        max_size: u64,
        clock: Clock<'_>,
    ) -> Option<ZipPlan> {
        let extent = space.extent_of(head)?;
        let room = extent.end() - head;
        let mut best: Vec<(usize, &Directory)> = Vec::new();
        for dir in &self.dirs {
            // D-281: matching a head against every directory reads entries;
            // the reassembly deadline bounds it (D-721: and the run's stop).
            if clock.over() {
                break;
            }
            let total = dir.cd_offset.saturating_add(dir.tail.len() as u64);
            if dir.entries.iter().any(|e| e.csize > MAX_ENTRY) || total > max_size {
                continue;
            }
            let mut score = 0usize;
            for entry in dir.entries.iter().take(HEAD_MATCH) {
                if entry.end > room {
                    // The head is cut inside this entry: its header must match.
                    let window = space.read(
                        head + entry.local,
                        256.min(usize::try_from(room - entry.local.min(room)).unwrap_or(0)),
                    );
                    if window.is_some_and(|w| local_matches(entry, &w)) {
                        score += 1;
                    }
                    break;
                }
                let span = entry.end - entry.local;
                if !matches!(self.budget.try_reserve(span, "a ZIP entry"), Ok(true)) {
                    break;
                }
                let region = usize::try_from(span)
                    .ok()
                    .and_then(|n| space.read(head + entry.local, n));
                let ok = region.is_some_and(|region| entry_ok(entry, &region));
                self.budget.release(span);
                if !ok {
                    break;
                }
                score += 1;
            }
            if score == 0 {
                continue;
            }
            if best.first().is_some_and(|b| b.0 > score) {
                continue;
            }
            if best.first().is_some_and(|b| b.0 < score) {
                best.clear();
            }
            best.push((score, dir));
        }
        let ambiguous_index = {
            let distinct: HashSet<&[u8]> = best.iter().map(|b| &*b.1.tail).collect();
            distinct.len() > 1
        };
        let (_, dir) = best.into_iter().next()?;
        Some(ZipPlan {
            entries: Arc::clone(&dir.entries),
            cd_offset: dir.cd_offset,
            tail: Arc::clone(&dir.tail),
            tail_image: dir.image,
            ambiguous_index,
        })
    }
}

/// Every ZIP-family candidate kind, in the order a package is tried.
pub(super) const ZIP_KINDS: [FileType; 4] = [
    FileType::Docx,
    FileType::Xlsx,
    FileType::Pptx,
    FileType::Zip,
];

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &[u8], data: &[u8]) -> (Entry, Vec<u8>) {
        let crc = crc32fast::hash(data);
        let mut local = Vec::new();
        local.extend_from_slice(LOCAL_SIG);
        local.extend_from_slice(&20u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(&[0; 4]);
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&(data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(name.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(name);
        local.extend_from_slice(data);
        let e = Entry {
            flags: 0,
            method: 0,
            crc,
            csize: data.len() as u64,
            usize: data.len() as u64,
            name: name.to_vec(),
            local: 0,
            end: local.len() as u64,
        };
        (e, local)
    }

    #[test]
    fn d156_stored_entry_checks_its_crc() {
        let (e, region) = entry(b"a.txt", b"hello world");
        assert!(entry_ok(&e, &region));
        let mut bad = region.clone();
        if let Some(b) = bad.last_mut() {
            *b ^= 1;
        }
        assert!(!entry_ok(&e, &bad));
        let mut long = region;
        long.push(0);
        assert!(!entry_ok(&e, &long));
    }

    #[test]
    fn d156_directory_must_start_at_offset_zero() {
        assert!(parse_directory(&[], 0, 0, 0).is_none());
    }
}
