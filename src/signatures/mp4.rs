//! MP4 / ISO base media files (ISO/IEC 14496-12, QuickTime) — D-142.
//!
//! A candidate starts at an `ftyp` box whose brands name the MP4 family (MP4,
//! M4V/M4A, 3GP, QuickTime and the like; HEIF/AVIF still images are not
//! videos and are rejected). The analyzer walks the top-level boxes by their
//! sizes; the file ends where the next eight bytes are not a top-level box.
//! A file is complete when that walk ends cleanly and it holds a `moov` box
//! with a movie header, and media data when the tracks have samples.
//!
//! Decode validation maps every sample through the sample tables (`stsz`/
//! `stz2`, `stsc`, `stco`/`co64`) and requires it to lie inside an `mdat`
//! payload of the carved file. Chunk offsets count from the first byte of
//! the file, so this also proves the carve starts where the file did. For
//! H.264 and H.265 tracks every sample is also walked as length-prefixed NAL
//! units, which must add up to the sample size exactly. A failed check makes
//! the file `suspect`. Frames are not decoded and MP4 has no checksum, so a
//! file that passes stays `structural`: an MP4 is never `verified`.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{
    Analysis, Need, Validation, ValidationCheck, ValidationDetail, ValidationLimits, WorkExhausted,
    WorkMeter,
};

/// Box types that may follow `ftyp` at the top level of a file.
const TOP_LEVEL: [&[u8; 4]; 17] = [
    b"moov", b"mdat", b"free", b"skip", b"wide", b"uuid", b"moof", b"mfra", b"styp", b"sidx",
    b"ssix", b"prft", b"pdin", b"meta", b"emsg", b"pnot", b"udta",
];

/// Brands of the MP4 family, matched as prefixes of the major or a
/// compatible brand.
const BRAND_PREFIXES: [&[u8]; 9] = [
    b"iso", b"mp4", b"mp7", b"avc", b"3gp", b"3g2", b"M4", b"F4", b"f4",
];

/// Whole brands of the MP4 family that the prefixes miss.
const BRANDS: [&[u8; 4]; 10] = [
    b"dash", b"msdh", b"msix", b"MSNV", b"qt  ", b"XAVC", b"mmp4", b"NDAS", b"CAEP", b"kddi",
];

/// Still-image brands that share the box structure (HEIF, AVIF, Canon CR3).
const IMAGE_BRANDS: [&[u8; 4]; 10] = [
    b"heic", b"heix", b"heim", b"heis", b"mif1", b"msf1", b"avif", b"avis", b"crx ", b"jpeg",
];

const MAX_TOP_BOXES: usize = 1 << 16;
const MAX_TRACKS: usize = 256;
const MAX_FTYP: usize = 1024;

fn be16(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes(<[u8; 2]>::try_from(bytes).ok()?))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(<[u8; 4]>::try_from(bytes).ok()?))
}

fn be64(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(8)?)?;
    Some(u64::from_be_bytes(<[u8; 8]>::try_from(bytes).ok()?))
}

fn fourcc(data: &[u8], at: usize) -> Option<[u8; 4]> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    <[u8; 4]>::try_from(bytes).ok()
}

fn charge(work: Option<&WorkMeter>, bytes: usize) -> Result<(), WorkExhausted> {
    match work {
        Some(meter) => meter.charge_len(bytes),
        None => Ok(()),
    }
}

fn show(code: [u8; 4]) -> String {
    code.iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// One box: its type, where its payload starts and where it ends.
#[derive(Debug, Clone, Copy)]
struct BoxAt {
    kind: [u8; 4],
    start: usize,
    payload: usize,
    end: usize,
}

/// Reading a box header at `pos` inside a parent ending at `limit`.
enum Header {
    Box(BoxAt),
    /// The header or the box runs past `limit`.
    ///
    /// A box of size 0 runs to the end of the file, so it always reads as
    /// short: only the read limit ends it.
    Short {
        kind: Option<[u8; 4]>,
    },
    /// The bytes are not a box header.
    Bad,
}

fn read_header(data: &[u8], pos: usize, limit: usize) -> Header {
    let limit = limit.min(data.len());
    let short = |kind| Header::Short { kind };
    let (Some(size), Some(kind)) = (be32(data, pos), fourcc(data, pos + 4)) else {
        return short(None);
    };
    if pos + 8 > limit {
        return short(Some(kind));
    }
    let (size, payload) = match size {
        0 => return short(Some(kind)),
        1 => match be64(data, pos + 8) {
            Some(large) if pos + 16 <= limit => (large, pos + 16),
            Some(_) | None => return short(Some(kind)),
        },
        2..=7 => return Header::Bad,
        n => (u64::from(n), pos + 8),
    };
    let Some(end) = usize::try_from(size)
        .ok()
        .and_then(|size| pos.checked_add(size))
    else {
        return short(Some(kind));
    };
    if end < payload {
        return Header::Bad;
    }
    if end > limit {
        return short(Some(kind));
    }
    Header::Box(BoxAt {
        kind,
        start: pos,
        payload,
        end,
    })
}

/// The child boxes of a parent payload. Stops at the first malformed child.
fn children(data: &[u8], start: usize, end: usize) -> Vec<BoxAt> {
    tiled_children(data, start, end).0
}

/// The child boxes of a parent payload, and whether they fill it exactly.
fn tiled_children(data: &[u8], start: usize, end: usize) -> (Vec<BoxAt>, bool) {
    let mut out = Vec::new();
    let mut pos = start;
    while pos < end && out.len() < MAX_TOP_BOXES {
        match read_header(data, pos, end) {
            Header::Box(child) => {
                pos = child.end;
                out.push(child);
            }
            Header::Short { .. } | Header::Bad => break,
        }
    }
    (out, pos == end)
}

fn child(data: &[u8], parent: &BoxAt, kind: &[u8; 4]) -> Option<BoxAt> {
    children(data, parent.payload, parent.end)
        .into_iter()
        .find(|b| &b.kind == kind)
}

fn brand_ok(brand: &[u8]) -> bool {
    BRAND_PREFIXES.iter().any(|p| brand.starts_with(p)) || BRANDS.iter().any(|b| brand == *b)
}

/// The `ftyp` box at the start of a candidate: `Ok(major brand)` or why it
/// is not an MP4 file.
fn check_ftyp(data: &[u8]) -> Result<Option<([u8; 4], usize)>, String> {
    let (Some(size), Some(kind)) = (be32(data, 0), fourcc(data, 4)) else {
        return Ok(None);
    };
    let size = size as usize;
    if !(16..=MAX_FTYP).contains(&size) || !size.is_multiple_of(4) {
        return Err(format!("implausible ftyp box size {size}"));
    }
    if kind != *b"ftyp" {
        return Err("no ftyp box at the candidate start".into());
    }
    let Some(body) = data.get(8..size) else {
        return Ok(None);
    };
    let major = fourcc(body, 0).unwrap_or_default();
    let compatible: Vec<&[u8]> = body.get(8..).unwrap_or_default().chunks(4).collect();
    if IMAGE_BRANDS.contains(&&major) {
        return Err(format!(
            "ftyp brand {} is a still-image format, not MP4",
            show(major)
        ));
    }
    if !brand_ok(&major) && !compatible.iter().any(|b| brand_ok(b)) {
        return Err(format!("ftyp brand {} is not an MP4 brand", show(major)));
    }
    Ok(Some((major, size)))
}

/// Why the top-level walk stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopStop {
    /// The bytes after the last box are not a top-level box.
    Clean,
    /// The last box runs past the end of the read limit.
    Cut,
    /// The walk reached [`MAX_TOP_BOXES`] with more boxes after it (D-272):
    /// what follows was not walked, so the carve is not complete.
    Capped,
}

struct TopWalk {
    major: [u8; 4],
    boxes: Vec<BoxAt>,
    end: usize,
    stop: TopStop,
    /// Kind of the box the read limit cut, when its header was readable
    /// (D-151). A cut `mdat` is not a missing `mdat`.
    cut: Option<[u8; 4]>,
    /// Well-formed top-level boxes of a type the walk does not know, which
    /// it stepped over by size (D-272).
    unknown: usize,
}

/// A box type made of printable ASCII, as every registered and private
/// ISO BMFF type is (D-272). Other bytes after the last box are the end of
/// the file, not an unknown box.
fn printable_kind(kind: [u8; 4]) -> bool {
    kind.iter().all(|b| (0x20..=0x7e).contains(b))
        && kind.first() != Some(&b' ')
        && kind != *b"ftyp"
}

enum TopOutcome {
    Walk(TopWalk),
    More,
    Reject(String),
}

fn walk_top(
    data: &[u8],
    at_limit: bool,
    work: Option<&WorkMeter>,
) -> Result<TopOutcome, WorkExhausted> {
    let (major, ftyp_end) = match check_ftyp(data) {
        Ok(Some(found)) => found,
        Ok(None) if at_limit => return Ok(TopOutcome::Reject("ftyp box is cut".into())),
        Ok(None) => return Ok(TopOutcome::More),
        Err(reason) => return Ok(TopOutcome::Reject(reason)),
    };
    let mut boxes = Vec::new();
    let mut pos = ftyp_end;
    let mut cut = None;
    let mut unknown = 0usize;
    let stop = loop {
        charge(work, 16)?;
        let header = read_header(data, pos, data.len());
        if boxes.len() >= MAX_TOP_BOXES {
            // D-272: a cap is not an end. Only a walk whose next bytes are no
            // box at all, or that has reached the end of the data, ended.
            let more = pos < data.len() && !matches!(header, Header::Bad);
            break if more {
                TopStop::Capped
            } else {
                TopStop::Clean
            };
        }
        match header {
            Header::Box(found) if TOP_LEVEL.contains(&&found.kind) => {
                pos = found.end;
                boxes.push(found);
            }
            // D-272: ISO BMFF readers step over a box they do not know by its
            // size, so a well-formed box with a printable type is part of the
            // file, not the end of it.
            Header::Box(found) if printable_kind(found.kind) => {
                unknown += 1;
                pos = found.end;
                boxes.push(found);
            }
            Header::Box(_) | Header::Bad => break TopStop::Clean,
            Header::Short { kind: Some(kind) } if !TOP_LEVEL.contains(&&kind) => {
                break TopStop::Clean
            }
            // The next box, or its header, continues past the buffer: only a
            // longer read decides (H-47).
            Header::Short { .. } if !at_limit => return Ok(TopOutcome::More),
            Header::Short { kind: None, .. } => break TopStop::Clean,
            Header::Short { kind } => {
                cut = kind;
                break TopStop::Cut;
            }
        }
    };
    let end = if stop == TopStop::Cut {
        data.len()
    } else {
        pos
    };
    Ok(TopOutcome::Walk(TopWalk {
        major,
        boxes,
        end,
        stop,
        cut,
        unknown,
    }))
}

/// What one track declares, with the payload ranges of its sample tables.
#[derive(Debug, Clone, Default)]
struct Track {
    handler: [u8; 4],
    codec: [u8; 4],
    /// Length-field size of H.264/H.265 NAL units (from avcC/hvcC).
    nal_len: Option<u8>,
    width: u32,
    height: u32,
    stsz: Option<BoxAt>,
    stsc: Option<BoxAt>,
    stco: Option<BoxAt>,
}

#[derive(Debug, Default)]
struct Movie {
    /// Where the moov box stops holding well-formed boxes, if it does.
    damaged: Option<String>,
    has_mvhd: bool,
    fragmented: bool,
    tracks: Vec<Track>,
    /// Tracks past [`MAX_TRACKS`], which are not parsed or checked (D-273).
    skipped_tracks: usize,
}

/// Width and height from a `tkhd` (16.16 fixed point).
fn track_size(data: &[u8], tkhd: &BoxAt) -> (u32, u32) {
    let base = if data.get(tkhd.payload) == Some(&1) {
        36
    } else {
        24
    };
    let at = tkhd.payload + base + 52;
    (
        be32(data, at).unwrap_or(0) >> 16,
        be32(data, at + 4).unwrap_or(0) >> 16,
    )
}

/// The codec of the first sample entry and, for H.264/H.265, the NAL length
/// size from its configuration record.
fn sample_entry(data: &[u8], stsd: &BoxAt) -> ([u8; 4], Option<u8>) {
    // FullBox header (4) and entry count (4), then sample entries as boxes.
    let Some(entry) = children(data, stsd.payload + 8, stsd.end)
        .into_iter()
        .next()
    else {
        return ([0; 4], None);
    };
    let body = data.get(entry.payload..entry.end).unwrap_or_default();
    let config = |tag: &[u8], index: usize| {
        memchr::memmem::find(body, tag)
            .and_then(|at| body.get(at + 4 + index))
            .map(|b| (b & 3) + 1)
    };
    let nal = match &entry.kind {
        b"avc1" | b"avc3" => config(b"avcC", 4),
        b"hvc1" | b"hev1" => config(b"hvcC", 21),
        _ => None,
    };
    (entry.kind, nal)
}

fn parse_track(data: &[u8], trak: &BoxAt) -> Track {
    let mut track = Track::default();
    if let Some(tkhd) = child(data, trak, b"tkhd") {
        (track.width, track.height) = track_size(data, &tkhd);
    }
    let Some(mdia) = child(data, trak, b"mdia") else {
        return track;
    };
    if let Some(hdlr) = child(data, &mdia, b"hdlr") {
        track.handler = fourcc(data, hdlr.payload + 8).unwrap_or_default();
    }
    let Some(stbl) = child(data, &mdia, b"minf").and_then(|minf| child(data, &minf, b"stbl"))
    else {
        return track;
    };
    for table in children(data, stbl.payload, stbl.end) {
        match &table.kind {
            b"stsd" => (track.codec, track.nal_len) = sample_entry(data, &table),
            b"stsz" | b"stz2" => track.stsz = Some(table),
            b"stsc" => track.stsc = Some(table),
            b"stco" | b"co64" => track.stco = Some(table),
            _ => {}
        }
    }
    track
}

fn parse_moov(data: &[u8], moov: &BoxAt, work: Option<&WorkMeter>) -> Result<Movie, WorkExhausted> {
    charge(work, moov.end.saturating_sub(moov.start))?;
    let mut movie = Movie::default();
    let (parts, tiled) = tiled_children(data, moov.payload, moov.end);
    if !tiled {
        let at = parts.last().map_or(moov.payload, |b| b.end);
        movie.damaged = Some(format!(
            "moov box holds no well-formed box at byte {at}: damaged or cut"
        ));
    }
    for part in parts {
        if movie.damaged.is_none() && part.kind == *b"trak" {
            let (_, ok) = tiled_children(data, part.payload, part.end);
            if !ok {
                movie.damaged = Some(format!("track box at byte {} is damaged", part.start));
            }
        }
        match &part.kind {
            b"mvhd" => movie.has_mvhd = true,
            b"mvex" => movie.fragmented = true,
            b"trak" if movie.tracks.len() < MAX_TRACKS => {
                movie.tracks.push(parse_track(data, &part));
            }
            b"trak" => movie.skipped_tracks += 1,
            _ => {}
        }
    }
    Ok(movie)
}

fn track_summary(track: &Track) -> String {
    let mut text = format!("{} {}", show(track.handler), show(track.codec));
    if track.handler == *b"vide" && track.width > 0 && track.height > 0 {
        text.push_str(&format!(" {}x{}", track.width, track.height));
    }
    text
}

/// Structural analysis of an MP4 candidate.
pub(crate) fn analyze(data: &[u8], at_limit: bool, work: Option<&WorkMeter>) -> Need {
    match analyze_inner(data, at_limit, work) {
        Ok(need) => need,
        Err(WorkExhausted) => Need::WorkLimit,
    }
}

fn analyze_inner(
    data: &[u8],
    at_limit: bool,
    work: Option<&WorkMeter>,
) -> Result<Need, WorkExhausted> {
    let walk = match walk_top(data, at_limit, work)? {
        TopOutcome::Walk(walk) => walk,
        TopOutcome::More => return Ok(Need::More),
        TopOutcome::Reject(reason) => return Ok(Need::Reject(reason)),
    };
    let has = |kind: &[u8; 4]| walk.boxes.iter().any(|b| &b.kind == kind);
    let media = has(b"mdat") || has(b"moof");
    let moov = walk.boxes.iter().find(|b| &b.kind == b"moov");
    if moov.is_none() && !media {
        return Ok(Need::Reject(
            "ftyp is followed by no movie or media data box".into(),
        ));
    }
    let movie = match moov {
        Some(moov) => Some(parse_moov(data, moov, work)?),
        None => None,
    };
    let mut notes = vec![format!(
        "MP4 brand {}, {} top-level boxes",
        show(walk.major),
        walk.boxes.len() + 1
    )];
    let mut problems = Vec::new();
    let (mut width, mut height) = (None, None);
    match &movie {
        Some(movie) => {
            let summary: Vec<String> = movie.tracks.iter().map(track_summary).collect();
            notes.push(format!(
                "{} track{}: {}",
                movie.tracks.len(),
                if movie.tracks.len() == 1 { "" } else { "s" },
                summary.join(", ")
            ));
            if let Some(video) = movie
                .tracks
                .iter()
                .find(|t| t.handler == *b"vide" && t.width > 0)
            {
                (width, height) = (Some(video.width), Some(video.height));
            }
            if !movie.has_mvhd {
                problems.push("moov has no movie header (mvhd)".to_string());
            }
            // D-151: an `mdat` the carve cut off exists; only a file whose
            // walk found no media box at all lacks one.
            let media_cut = matches!(walk.cut, Some(kind) if kind == *b"mdat" || kind == *b"moof");
            if !media && !media_cut && movie.tracks.iter().any(|t| t.stco.is_some()) {
                problems.push("tracks index samples but the file has no mdat box".to_string());
            }
            // D-273: tracks past the limit are not parsed, so their samples
            // were never checked.
            if movie.skipped_tracks > 0 {
                problems.push(format!(
                    "{} track(s) past the {MAX_TRACKS}-track limit were not checked",
                    movie.skipped_tracks
                ));
            }
        }
        None => notes.push("no moov box: the sample index is missing; media data kept".into()),
    }
    let damaged = movie.as_ref().and_then(|m| m.damaged.clone());
    let damaged_free = damaged.is_none();
    // D-272: a structural problem (no mvhd, samples with no mdat, unchecked
    // tracks) leaves the file usable but not complete.
    let complete =
        walk.stop == TopStop::Clean && movie.is_some() && damaged.is_none() && problems.is_empty();
    if let Some(reason) = damaged {
        notes.push(reason);
    }
    if walk.unknown > 0 {
        notes.push(format!(
            "{} top-level box(es) of an unknown type stepped over by size",
            walk.unknown
        ));
    }
    match walk.stop {
        TopStop::Cut => notes.push("the last box runs past the end of the carve".into()),
        TopStop::Capped => notes.push(format!(
            "the walk stopped at the {MAX_TOP_BOXES}-box limit; later boxes are not carved"
        )),
        TopStop::Clean => {}
    }
    let score = if complete {
        100
    } else if movie.is_some() && walk.stop == TopStop::Clean && damaged_free {
        100u8.saturating_sub((problems.len().min(4) as u8).saturating_mul(15))
    } else if movie.is_some() {
        50
    } else {
        40
    };
    notes.extend(problems.iter().cloned());
    let integrity_checks = problems
        .into_iter()
        .map(|p| ValidationCheck::new("mp4_structure", Some(false), p))
        .collect();
    Ok(Need::Analyzed(Analysis {
        end: walk.end,
        complete,
        score,
        width,
        height,
        notes,
        repair_suffix: &[],
        integrity_checks,
        validated_prefix: 0,
    }))
}

/// A sample table read for validation.
struct Tables<'a> {
    data: &'a [u8],
    stsz: BoxAt,
    stsc: BoxAt,
    stco: BoxAt,
    /// Constant sample size, or 0 for a per-sample table.
    constant: u32,
    count: u32,
    /// `stz2` field size in bits (4, 8, 16) or 32 for `stsz`.
    field_bits: u8,
    chunk_count: u32,
    wide_offsets: bool,
    stsc_count: u32,
}

impl<'a> Tables<'a> {
    fn new(data: &'a [u8], track: &Track) -> Result<Self, String> {
        let (Some(stsz), Some(stsc), Some(stco)) = (track.stsz, track.stsc, track.stco) else {
            return Err("track has no complete sample table".into());
        };
        let p = stsz.payload;
        let (constant, count, field_bits) = if stsz.kind == *b"stz2" {
            let bits = data.get(p + 7).copied().unwrap_or(0);
            if ![4, 8, 16].contains(&bits) {
                return Err(format!("stz2 field size {bits} is invalid"));
            }
            (0, be32(data, p + 8).unwrap_or(0), bits)
        } else {
            (
                be32(data, p + 4).unwrap_or(0),
                be32(data, p + 8).unwrap_or(0),
                32,
            )
        };
        let table_bytes = if constant == 0 {
            (u64::from(count) * u64::from(field_bits)).div_ceil(8)
        } else {
            0
        };
        if (p as u64).saturating_add(12).saturating_add(table_bytes) > stsz.end as u64 {
            return Err("sample size table is longer than its box".into());
        }
        let chunk_count = be32(data, stco.payload + 4).unwrap_or(0);
        let wide_offsets = stco.kind == *b"co64";
        let width = if wide_offsets { 8 } else { 4 };
        if (stco.payload as u64 + 8 + u64::from(chunk_count) * width) > stco.end as u64 {
            return Err("chunk offset table is longer than its box".into());
        }
        let stsc_count = be32(data, stsc.payload + 4).unwrap_or(0);
        if (stsc.payload as u64 + 8 + u64::from(stsc_count) * 12) > stsc.end as u64 {
            return Err("sample-to-chunk table is longer than its box".into());
        }
        Ok(Self {
            data,
            stsz,
            stsc,
            stco,
            constant,
            count,
            field_bits,
            chunk_count,
            wide_offsets,
            stsc_count,
        })
    }

    fn sample_size(&self, index: u32) -> Option<u64> {
        if self.constant != 0 {
            return Some(u64::from(self.constant));
        }
        let base = self.stsz.payload + 12;
        let i = index as usize;
        Some(match self.field_bits {
            32 => u64::from(be32(self.data, base + i * 4)?),
            16 => u64::from(be16(self.data, base + i * 2)?),
            8 => u64::from(*self.data.get(base + i)?),
            _ => {
                let byte = *self.data.get(base + i / 2)?;
                u64::from(if i.is_multiple_of(2) {
                    byte >> 4
                } else {
                    byte & 0x0f
                })
            }
        })
    }

    fn chunk_offset(&self, index: u32) -> Option<u64> {
        let base = self.stco.payload + 8;
        if self.wide_offsets {
            be64(self.data, base + index as usize * 8)
        } else {
            be32(self.data, base + index as usize * 4).map(u64::from)
        }
    }

    /// `(first chunk, samples per chunk)` of `stsc` entry `index`.
    fn stsc_entry(&self, index: u32) -> Option<(u32, u32)> {
        let at = self.stsc.payload + 8 + index as usize * 12;
        Some((be32(self.data, at)?, be32(self.data, at + 4)?))
    }
}

/// Where the media data lies: the payloads of the top-level `mdat` boxes.
fn mdat_ranges(boxes: &[BoxAt]) -> Vec<(u64, u64)> {
    boxes
        .iter()
        .filter(|b| &b.kind == b"mdat")
        .map(|b| (b.payload as u64, b.end as u64))
        .collect()
}

/// Walk one sample as length-prefixed NAL units; `Err` names the problem.
fn check_nals(data: &[u8], start: u64, end: u64, len_size: u8) -> Result<u64, String> {
    let mut pos = start;
    let mut units = 0u64;
    while pos < end {
        let mut length = 0u64;
        for i in 0..u64::from(len_size) {
            let byte = usize::try_from(pos + i)
                .ok()
                .and_then(|at| data.get(at))
                .ok_or("NAL length field is outside the file")?;
            length = (length << 8) | u64::from(*byte);
        }
        let header = usize::try_from(pos + u64::from(len_size))
            .ok()
            .and_then(|at| data.get(at));
        if length == 0 || header.is_none_or(|h| h & 0x80 != 0) {
            return Err(format!("invalid NAL unit at byte {pos}"));
        }
        pos = pos
            .saturating_add(u64::from(len_size))
            .saturating_add(length);
        units += 1;
    }
    if pos != end {
        return Err(format!(
            "NAL units of the sample at byte {start} overrun its size"
        ));
    }
    Ok(units)
}

/// What walking one track's samples found.
struct TrackCheck {
    /// Samples walked as H.264/H.265 NAL units.
    nal_checked: u64,
    /// Where the last of them starts (D-152).
    last_nal_start: Option<u64>,
}

/// Check one track's samples.
fn check_track(
    data: &[u8],
    track: &Track,
    mdats: &[(u64, u64)],
    work: Option<&WorkMeter>,
) -> Result<Result<TrackCheck, String>, WorkExhausted> {
    let tables = match Tables::new(data, track) {
        Ok(tables) => tables,
        Err(reason) if track.stco.is_none() && track.stsz.is_none() => {
            // A track with no sample tables at all (some chapter or
            // reference tracks) holds nothing to check.
            let _ = reason;
            return Ok(Ok(TrackCheck {
                nal_checked: 0,
                last_nal_start: None,
            }));
        }
        Err(reason) => return Ok(Err(reason)),
    };
    let mut sample = 0u32;
    let mut nal_checked = 0u64;
    let mut last_nal_start = None;
    for entry in 0..tables.stsc_count {
        let Some((first, per_chunk)) = tables.stsc_entry(entry) else {
            return Ok(Err("sample-to-chunk entry is cut".into()));
        };
        let next_first = match tables.stsc_entry(entry + 1) {
            Some((next, _)) if entry + 1 < tables.stsc_count => next,
            _ => tables.chunk_count.saturating_add(1),
        };
        if first == 0 || next_first < first {
            return Ok(Err("sample-to-chunk entries are out of order".into()));
        }
        for chunk in first..next_first.min(tables.chunk_count.saturating_add(1)) {
            let Some(mut offset) = tables.chunk_offset(chunk - 1) else {
                return Ok(Err("chunk offset is cut".into()));
            };
            charge(work, 8)?;
            for _ in 0..per_chunk {
                if sample >= tables.count {
                    return Ok(Err("chunks hold more samples than the size table".into()));
                }
                charge(work, 8)?;
                let size = tables.sample_size(sample).unwrap_or(u64::MAX);
                let end = offset.saturating_add(size);
                if !mdats.iter().any(|&(s, e)| offset >= s && end <= e) {
                    return Ok(Err(format!(
                        "{} sample {} at byte {offset} lies outside the media data",
                        show(track.handler),
                        sample + 1
                    )));
                }
                if let Some(len_size) = track.nal_len {
                    match check_nals(data, offset, end, len_size) {
                        Ok(units) => charge(work, (units as usize).saturating_mul(4))?,
                        Err(reason) => return Ok(Err(reason)),
                    }
                    nal_checked += 1;
                    last_nal_start = last_nal_start.max(Some(offset));
                }
                offset = end;
                sample += 1;
            }
        }
    }
    if sample != tables.count {
        return Ok(Err(format!(
            "chunks hold {sample} samples, the size table {}",
            tables.count
        )));
    }
    Ok(Ok(TrackCheck {
        nal_checked,
        last_nal_start,
    }))
}

fn partial(note: String) -> ValidationDetail {
    ValidationDetail {
        validation: Validation::Partial,
        notes: vec![note.clone()],
        checks: vec![ValidationCheck::new("mp4_samples", Some(false), note)],
        validated_bytes: 0,
    }
}

/// Decode validation: every sample lies inside `mdat`, and H.264/H.265
/// samples are exact sequences of NAL units. The best verdict is
/// `Unverified` (no frame is decoded).
pub(crate) fn validate_meter(
    data: &[u8],
    analysis: &Analysis,
    _limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    let walk = match walk_top(data, true, work)? {
        TopOutcome::Walk(walk) if analysis.complete && walk.stop == TopStop::Clean => walk,
        _ => return Ok(partial("truncated MP4: sample tables not checked".into())),
    };
    let Some(moov) = walk.boxes.iter().find(|b| &b.kind == b"moov") else {
        return Ok(partial("MP4 has no moov box".into()));
    };
    let movie = parse_moov(data, moov, work)?;
    if movie.fragmented || walk.boxes.iter().any(|b| &b.kind == b"moof") {
        return Ok(ValidationDetail {
            validation: Validation::Unverified,
            notes: vec!["fragmented MP4: samples are indexed by moof boxes, not checked".into()],
            checks: vec![ValidationCheck::new(
                "mp4_samples",
                None,
                "fragmented MP4 not checked",
            )],
            validated_bytes: 0,
        });
    }
    let mdats = mdat_ranges(&walk.boxes);
    let mut nal_samples = 0u64;
    let mut unchecked: Vec<String> = Vec::new();
    for track in &movie.tracks {
        match check_track(data, track, &mdats, work)? {
            Ok(checked) => {
                nal_samples += checked.nal_checked;
                if track.nal_len.is_none() && track.stco.is_some() {
                    unchecked.push(track_summary(track));
                }
            }
            Err(reason) => return Ok(partial(reason)),
        }
    }
    let mut checks = vec![ValidationCheck::new(
        "mp4_sample_ranges",
        Some(true),
        format!(
            "every sample of {} tracks lies inside mdat",
            movie.tracks.len()
        ),
    )];
    if nal_samples == 0 {
        let note = "no H.264/H.265 track: sample content not checked".to_string();
        checks.push(ValidationCheck::new("mp4_nal_lengths", None, note.clone()));
        return Ok(ValidationDetail {
            validation: Validation::Unverified,
            notes: vec![note],
            checks,
            validated_bytes: 0,
        });
    }
    checks.push(ValidationCheck::new(
        "mp4_nal_lengths",
        Some(true),
        format!("{nal_samples} H.264/H.265 samples are exact NAL unit sequences"),
    ));
    let mut notes = vec![format!(
        "sample tables match the media data; {nal_samples} video samples walked as NAL \
         units; frames not decoded"
    )];
    if !unchecked.is_empty() {
        notes.push(format!(
            "content of {} not checked beyond the sample ranges",
            unchecked.join(", ")
        ));
    }
    // MP4 carries no checksum and Lazare does not decode video: a damaged
    // slice keeps every length intact, so the file stays `structural` (the
    // D-142 stress run found such files with ffmpeg).
    Ok(ValidationDetail {
        validation: Validation::Unverified,
        notes,
        checks,
        validated_bytes: 0,
    })
}

/// D-152: the kind and total size of the box whose header starts `window`.
/// `None` when the header is cut, malformed or of unknown size (size 0 runs to
/// the end of the file).
pub(crate) fn box_head(window: &[u8]) -> Option<([u8; 4], u64)> {
    let size = u64::from(be32(window, 0)?);
    let kind = fourcc(window, 4)?;
    match size {
        0 | 2..=7 => None,
        1 => be64(window, 8)
            .filter(|&large| large >= 16)
            .map(|large| (kind, large)),
        size => Some((kind, size)),
    }
}

/// D-152: the size of the `moov` box whose size field starts `window`, when
/// its first child is the movie header: the mark of a real movie box rather
/// than four data bytes that happen to spell `moov`. B-06 uses it to find
/// where a split file with its index at the end stops.
pub(crate) fn moov_len(window: &[u8]) -> Option<u64> {
    let size = be32(window, 0).filter(|&size| size >= 16)?;
    let child = be32(window, 8).filter(|&child| child >= 8)?;
    let is_movie = fourcc(window, 4)? == *b"moov" && fourcc(window, 12)? == *b"mvhd";
    (is_movie && size - 8 >= child).then_some(u64::from(size))
}

/// Top-level boxes B-06 follows from a head's `ftyp` (D-152).
const MAX_DECLARED_HOPS: usize = 64;

/// D-152: the length of an MP4 file whose first top-level boxes are readable,
/// when they include both the movie box and the media data box: where the
/// last readable top-level box ends. `window(at)` returns the 16 bytes at
/// `at` bytes from the file start, if they can be read.
///
/// The boxes of a file split in two are only readable up to the split, so the
/// chain ends at the media data box of a file with its index in front, and at
/// no media data box for one with its index behind it (which B-06 finds by
/// its footer instead). The result assumes the file ends with the last box it
/// reads: a trailing box after the media data is lost from a stitched file.
pub(crate) fn declared_len(mut window: impl FnMut(u64) -> Option<[u8; 16]>) -> Option<u64> {
    let (kind, size) = box_head(&window(0)?)?;
    if kind != *b"ftyp" || size > MAX_FTYP as u64 {
        return None;
    }
    let (mut at, mut movie, mut media) = (size, false, false);
    for _ in 0..MAX_DECLARED_HOPS {
        let Some((kind, size)) = window(at)
            .and_then(|bytes| box_head(&bytes))
            .filter(|(kind, _)| TOP_LEVEL.contains(&kind))
        else {
            break;
        };
        at = at.checked_add(size)?;
        movie |= kind == *b"moov";
        media |= kind == *b"mdat";
    }
    (movie && media).then_some(at)
}

/// D-152: where the last H.264/H.265 sample of the complete MP4 file `data`
/// starts, when every sample of every track checks out (the walk of
/// [`validate_meter`]). `None` when the file is not complete, is fragmented,
/// has a bad sample or has no video samples to walk.
///
/// A stitched file is proven only where a checked sample lies after the
/// junction: such a sample is an exact sequence of NAL units, which a tail
/// taken from the wrong place cannot be.
pub(crate) fn last_video_sample_start(
    data: &[u8],
    work: Option<&WorkMeter>,
) -> Result<Option<u64>, WorkExhausted> {
    let walk = match walk_top(data, true, work)? {
        TopOutcome::Walk(walk) if walk.stop == TopStop::Clean => walk,
        _ => return Ok(None),
    };
    let Some(moov) = walk.boxes.iter().find(|b| &b.kind == b"moov") else {
        return Ok(None);
    };
    let movie = parse_moov(data, moov, work)?;
    if movie.fragmented || walk.boxes.iter().any(|b| &b.kind == b"moof") {
        return Ok(None);
    }
    let mdats = mdat_ranges(&walk.boxes);
    let mut last = None;
    for track in &movie.tracks {
        match check_track(data, track, &mdats, work)? {
            Ok(checked) => last = last.max(checked.last_nal_start),
            Err(_) => return Ok(None),
        }
    }
    Ok(last)
}

/// D-156: one sample of an MP4 file, as its `moov` box places it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SampleAt {
    /// Byte offset of the sample from the start of the file.
    pub(crate) offset: u64,
    /// Sample size in bytes.
    pub(crate) size: u64,
    /// NAL length-field size when the track is H.264 or H.265.
    pub(crate) nal_len: Option<u8>,
    /// The track is H.265 (its NAL header is two bytes).
    pub(crate) hevc: bool,
}

/// D-156: every sample the `moov` box that starts `moov` declares, in file
/// order. `None` when the box is not a complete, undamaged movie box, when it
/// is fragmented (`mvex`), or when a sample table is inconsistent. At most
/// `max_samples` samples are listed.
pub(crate) fn sample_layout(
    moov: &[u8],
    max_samples: usize,
    work: Option<&WorkMeter>,
) -> Result<Option<Vec<SampleAt>>, WorkExhausted> {
    let Header::Box(top) = read_header(moov, 0, moov.len()) else {
        return Ok(None);
    };
    if top.kind != *b"moov" {
        return Ok(None);
    }
    let movie = parse_moov(moov, &top, work)?;
    if movie.damaged.is_some() || !movie.has_mvhd || movie.fragmented {
        return Ok(None);
    }
    let mut out = Vec::new();
    for track in &movie.tracks {
        if track.stco.is_none() && track.stsz.is_none() {
            continue;
        }
        let Ok(tables) = Tables::new(moov, track) else {
            return Ok(None);
        };
        if !track_samples(&tables, track, max_samples, &mut out, work)? {
            return Ok(None);
        }
    }
    out.sort_unstable_by_key(|s| s.offset);
    Ok(Some(out))
}

/// Append one track's samples to `out`; false when its tables disagree.
fn track_samples(
    tables: &Tables<'_>,
    track: &Track,
    max_samples: usize,
    out: &mut Vec<SampleAt>,
    work: Option<&WorkMeter>,
) -> Result<bool, WorkExhausted> {
    let hevc = matches!(&track.codec, b"hvc1" | b"hev1");
    let mut sample = 0u32;
    for entry in 0..tables.stsc_count {
        let Some((first, per_chunk)) = tables.stsc_entry(entry) else {
            return Ok(false);
        };
        let next_first = match tables.stsc_entry(entry + 1) {
            Some((next, _)) if entry + 1 < tables.stsc_count => next,
            _ => tables.chunk_count.saturating_add(1),
        };
        if first == 0 || next_first < first {
            return Ok(false);
        }
        for chunk in first..next_first.min(tables.chunk_count.saturating_add(1)) {
            let Some(mut offset) = tables.chunk_offset(chunk - 1) else {
                return Ok(false);
            };
            for _ in 0..per_chunk {
                charge(work, 8)?;
                if sample >= tables.count || out.len() >= max_samples {
                    return Ok(false);
                }
                let Some(size) = tables.sample_size(sample) else {
                    return Ok(false);
                };
                out.push(SampleAt {
                    offset,
                    size,
                    nal_len: track.nal_len,
                    hevc,
                });
                offset = offset.saturating_add(size);
                sample += 1;
            }
        }
    }
    Ok(sample == tables.count)
}

/// D-156: whether `sample` (the bytes of one H.264/H.265 sample, possibly
/// cut short) is a sequence of NAL units whose lengths land on `size`, the
/// sample's declared size. A cut sample passes when every unit that starts
/// inside it is valid and none runs past `size`.
pub(crate) fn nal_prefix_ok(sample: &[u8], size: u64, len_size: u8, hevc: bool) -> bool {
    let len_size = u64::from(len_size);
    let mut pos = 0u64;
    let mut units = 0u32;
    while pos < size {
        let Some(field) = usize::try_from(pos)
            .ok()
            .and_then(|at| sample.get(at..at.checked_add(len_size as usize)?))
        else {
            return units > 0;
        };
        let length = field.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
        let header_at = usize::try_from(pos + len_size).unwrap_or(usize::MAX);
        let Some(&header) = sample.get(header_at) else {
            return units > 0;
        };
        if length == 0 || !nal_header_ok(header, sample.get(header_at + 1).copied(), hevc) {
            return false;
        }
        pos = pos.saturating_add(len_size).saturating_add(length);
        if pos > size {
            return false;
        }
        units += 1;
    }
    units > 0
}

/// D-156: the first byte (and, for H.265, the second) of a NAL unit header.
fn nal_header_ok(first: u8, second: Option<u8>, hevc: bool) -> bool {
    if first & 0x80 != 0 {
        return false;
    }
    if hevc {
        let kind = (first >> 1) & 0x3f;
        // Reserved and unspecified types are not written by encoders, and
        // nuh_temporal_id_plus1 is never zero.
        kind <= 40 && second.is_none_or(|b| b & 0x07 != 0)
    } else {
        let kind = first & 0x1f;
        (1..=23).contains(&kind)
    }
}

/// Cheap header filter at the candidate start (the `ftyp` size field).
pub(crate) fn plausible_header(buf: &[u8], rel: usize) -> bool {
    let Some(size) = be32(buf, rel) else {
        return false;
    };
    let size = size as usize;
    if !(16..=MAX_FTYP).contains(&size) || !size.is_multiple_of(4) {
        return false;
    }
    match fourcc(buf, rel + 8) {
        Some(major) => {
            !IMAGE_BRANDS.contains(&&major)
                && major.iter().all(|b| b.is_ascii_graphic() || *b == b' ')
        }
        // The brand straddles the chunk end; let the analyzer decide.
        None => true,
    }
}

#[cfg(test)]
// Test fixtures build files with fixed layouts.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut with_version = vec![0u8; 4];
        with_version.extend_from_slice(body);
        boxed(kind, &with_version)
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// Two H.264 samples of two NAL units each, one chunk.
    fn samples() -> Vec<Vec<u8>> {
        let nal = |len: u8| {
            let mut unit = vec![0, 0, 0, len, 0x65];
            unit.extend(std::iter::repeat_n(0x11, usize::from(len) - 1));
            unit
        };
        vec![[nal(5), nal(9)].concat(), [nal(3), nal(7)].concat()]
    }

    fn movie(brand: &[u8; 4], samples: &[Vec<u8>], moov_first: bool) -> Vec<u8> {
        let ftyp = boxed(
            b"ftyp",
            &[brand.as_slice(), &[0, 0, 2, 0], b"isommp41"].concat(),
        );
        let payload: Vec<u8> = samples.concat();
        let mdat = boxed(b"mdat", &payload);
        let build_moov = |chunk_offset: u32| {
            let mut tkhd = vec![0u8; 80];
            tkhd[72..76].copy_from_slice(&(320u32 << 16).to_be_bytes());
            tkhd[76..80].copy_from_slice(&(240u32 << 16).to_be_bytes());
            let mut avc1 = vec![0u8; 78];
            avc1.extend_from_slice(&boxed(b"avcC", &[1, 0x64, 0, 0x1f, 0xff, 0xe0, 0]));
            let stsd = full(
                b"stsd",
                &[1u32.to_be_bytes().as_slice(), &boxed(b"avc1", &avc1)].concat(),
            );
            let sizes: Vec<u32> = samples.iter().map(|s| s.len() as u32).collect();
            let stsz = full(
                b"stsz",
                &words(&[&[0, sizes.len() as u32][..], &sizes].concat()),
            );
            let stsc = full(b"stsc", &words(&[1, 1, samples.len() as u32, 1]));
            let stco = full(b"stco", &words(&[1, chunk_offset]));
            let stbl = boxed(b"stbl", &[stsd, stsz, stsc, stco].concat());
            let minf = boxed(b"minf", &stbl);
            let hdlr = full(b"hdlr", &[0, 0, 0, 0, b'v', b'i', b'd', b'e', 0, 0, 0, 0]);
            let mdia = boxed(b"mdia", &[hdlr, minf].concat());
            let trak = boxed(b"trak", &[full(b"tkhd", &tkhd), mdia].concat());
            boxed(b"moov", &[full(b"mvhd", &[0u8; 96]), trak].concat())
        };
        if moov_first {
            let size = build_moov(0).len();
            let offset = (ftyp.len() + size + 8) as u32;
            [ftyp, build_moov(offset), mdat].concat()
        } else {
            let offset = (ftyp.len() + 8) as u32;
            [ftyp, mdat, build_moov(offset)].concat()
        }
    }

    fn analysis(need: Need) -> Analysis {
        match need {
            Need::Analyzed(a) => a,
            Need::More => panic!("more"),
            Need::Reject(r) => panic!("reject: {r}"),
            Need::WorkLimit => panic!("work"),
        }
    }

    fn validate(data: &[u8]) -> ValidationDetail {
        let a = analysis(analyze(data, true, None));
        validate_meter(data, &a, ValidationLimits::default(), None).unwrap()
    }

    #[test]
    fn d142_complete_movie_checks_samples_but_stays_unverified() {
        for moov_first in [true, false] {
            let data = movie(b"isom", &samples(), moov_first);
            let mut tailed = data.clone();
            tailed.extend_from_slice(&[0xAB; 64]);
            let a = analysis(analyze(&tailed, true, None));
            assert!(a.complete, "{:?}", a.notes);
            assert_eq!(a.end, data.len());
            assert_eq!(a.score, 100);
            assert_eq!((a.width, a.height), (Some(320), Some(240)));
            let d = validate(&data);
            assert_eq!(d.validation, Validation::Unverified, "{:?}", d.notes);
            assert!(
                d.checks.iter().all(|c| c.ok == Some(true)),
                "{:?}",
                d.checks
            );
        }
    }

    #[test]
    fn d142_broken_nal_lengths_and_stray_samples_are_partial() {
        let mut bad = samples();
        bad[1][3] = 200;
        let d = validate(&movie(b"isom", &bad, false));
        assert_eq!(d.validation, Validation::Partial, "{:?}", d.notes);

        let mut data = movie(b"isom", &samples(), false);
        let stco = memchr::memmem::find(&data, b"stco").unwrap();
        data[stco + 12..stco + 16].copy_from_slice(&5u32.to_be_bytes());
        let d = validate(&data);
        assert_eq!(d.validation, Validation::Partial, "{:?}", d.notes);
        assert!(
            d.notes[0].contains("outside the media data"),
            "{:?}",
            d.notes
        );
    }

    #[test]
    fn d142_still_images_and_bare_ftyp_are_rejected() {
        let heic = movie(b"heic", &samples(), true);
        assert!(matches!(analyze(&heic, true, None), Need::Reject(r) if r.contains("still-image")));
        let mut bare = boxed(b"ftyp", b"isom\0\0\0\0isom");
        bare.extend_from_slice(&[0x55; 64]);
        assert!(matches!(analyze(&bare, true, None), Need::Reject(_)));
        assert!(!plausible_header(&heic, 0));
        assert!(plausible_header(&movie(b"mp42", &samples(), true), 0));
    }

    #[test]
    fn d142_media_without_moov_is_kept_as_partial() {
        let data = movie(b"isom", &samples(), false);
        let moov = memchr::memmem::find(&data, b"moov").unwrap() - 4;
        let mut cut = data[..moov].to_vec();
        cut.extend_from_slice(&[0x55; 32]);
        let a = analysis(analyze(&cut, true, None));
        assert!(!a.complete);
        assert_eq!(a.end, moov);
        assert_eq!(a.score, 40);
    }

    #[test]
    fn d142_prefix_needs_more_then_truncates() {
        let data = movie(b"isom", &samples(), false);
        let cut = data.len() - 20;
        assert!(matches!(analyze(&data[..cut], false, None), Need::More));
        let a = analysis(analyze(&data[..cut], true, None));
        assert!(!a.complete);
        assert_eq!(a.end, cut);
    }

    /// D-151: a cut `mdat` is a box that exists. A faststart file whose media
    /// data runs past the carve must not be reported as having no `mdat`.
    #[test]
    fn d151_cut_mdat_is_not_reported_as_missing() {
        let data = movie(b"isom", &samples(), true);
        let cut = &data[..data.len() - 10];
        let a = analysis(analyze(cut, true, None));
        assert!(!a.complete);
        let shown = format!("{:?} {:?}", a.notes, a.integrity_checks);
        assert!(!shown.contains("no mdat"), "{shown}");
        assert!(
            a.notes.iter().any(|n| n.contains("runs past the end")),
            "{:?}",
            a.notes
        );
    }

    /// D-151: a cut `mdat` without any `moov` stays rejected, as before; only
    /// the false "no mdat" problem is gone.
    #[test]
    fn d151_cut_mdat_without_moov_is_still_rejected() {
        let data = movie(b"isom", &samples(), false);
        let moov = memchr::memmem::find(&data, b"moov").unwrap() - 4;
        let cut = &data[..moov - 10];
        assert!(matches!(analyze(cut, true, None), Need::Reject(_)));
    }

    #[test]
    fn d142_garbage_never_panics() {
        let data = movie(b"isom", &samples(), true);
        for cut in 0..data.len() {
            let _ = analyze(&data[..cut], true, None);
        }
        let mut noisy = data;
        for i in (0..noisy.len()).step_by(5) {
            noisy[i] = noisy[i].wrapping_mul(29).wrapping_add(3);
            if let Need::Analyzed(a) = analyze(&noisy, true, None) {
                let _ = validate_meter(&noisy, &a, ValidationLimits::default(), None);
            }
        }
    }

    /// The sixteen bytes at `at` of `data`, the way B-06 reads a head.
    fn head_window(data: &[u8]) -> impl FnMut(u64) -> Option<[u8; 16]> + '_ {
        move |at| {
            let at = usize::try_from(at).ok()?;
            data.get(at..at + 16)?.try_into().ok()
        }
    }

    #[test]
    fn d152_box_head_reads_a_size_and_refuses_the_rest() {
        assert_eq!(box_head(&boxed(b"free", &[0; 4])), Some((*b"free", 12)));
        let mut large = 1u32.to_be_bytes().to_vec();
        large.extend_from_slice(b"mdat");
        large.extend_from_slice(&(1u64 << 33).to_be_bytes());
        assert_eq!(box_head(&large), Some((*b"mdat", 1 << 33)));
        // A box that runs to the end of the file has no size to read, a size
        // below the header's own is wrong, and a 64-bit size has to be one.
        assert_eq!(box_head(&[0, 0, 0, 0, b'm', b'd', b'a', b't']), None);
        assert_eq!(box_head(&[0, 0, 0, 7, b'm', b'd', b'a', b't']), None);
        let mut small = large.clone();
        small[8..16].copy_from_slice(&15u64.to_be_bytes());
        assert_eq!(box_head(&small), None);
        assert_eq!(box_head(&large[..12]), None);
        assert_eq!(box_head(&[]), None);
    }

    /// The `moov` box of a movie with its index last, and where it starts.
    fn moov_of(data: &[u8]) -> (usize, usize) {
        let start = data.windows(4).position(|w| w == b"moov").unwrap() - 4;
        (start, data.len() - start)
    }

    #[test]
    fn d152_moov_len_needs_a_movie_header_inside_the_box() {
        let data = movie(b"isom", &samples(), false);
        let (start, len) = moov_of(&data);
        assert_eq!(moov_len(&data[start..start + 16]), Some(len as u64));
        // Four data bytes that spell `moov` are not a movie box.
        let mut other = data.clone();
        other[start + 12..start + 16].copy_from_slice(b"free");
        assert_eq!(moov_len(&other[start..start + 16]), None);
        let mut other = data.clone();
        other[start + 4..start + 8].copy_from_slice(b"moox");
        assert_eq!(moov_len(&other[start..start + 16]), None);
        // The movie header cannot be larger than the box that holds it.
        let mut other = data;
        other[start + 8..start + 12].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(moov_len(&other[start..start + 16]), None);
        assert_eq!(moov_len(&[0u8; 8]), None);
        assert_eq!(moov_len(&[]), None);
    }

    #[test]
    fn d152_declared_len_ends_where_the_last_readable_box_ends() {
        for moov_first in [true, false] {
            let data = movie(b"isom", &samples(), moov_first);
            let all = declared_len(head_window(&data));
            assert_eq!(all, Some(data.len() as u64), "moov first: {moov_first}");
        }
        // A file split in the media data: its head reads up to the media data
        // box and the box after it is not there.
        let data = movie(b"isom", &samples(), true);
        let mdat = data.windows(4).position(|w| w == b"mdat").unwrap() - 4;
        let head = &data[..mdat + 20];
        assert_eq!(declared_len(head_window(head)), Some(data.len() as u64));
    }

    #[test]
    fn d152_declared_len_wants_a_movie_and_media_data_in_the_head() {
        let data = movie(b"isom", &samples(), false);
        let mdat = data.windows(4).position(|w| w == b"mdat").unwrap() - 4;
        // Index last, split in the media data: no movie box in the head.
        assert_eq!(declared_len(head_window(&data[..mdat + 20])), None);
        // Not an MP4 file: the head must start with `ftyp`.
        let mut other = data;
        other[4..8].copy_from_slice(b"free");
        assert_eq!(declared_len(head_window(&other)), None);
        // A box of another kind ends the chain before the media data.
        let mut other = movie(b"isom", &samples(), true);
        let mdat = other.windows(4).position(|w| w == b"mdat").unwrap();
        other[mdat..mdat + 4].copy_from_slice(b"junk");
        assert_eq!(declared_len(head_window(&other)), None);
        assert_eq!(declared_len(|_| None), None);
    }

    #[test]
    fn d152_last_video_sample_start_is_where_the_last_checked_sample_begins() {
        let samples = samples();
        let last = samples.last().unwrap().len();
        // The media data is the last box of a movie with its index first, and
        // the box before the index of one with its index last.
        let first = movie(b"isom", &samples, true);
        let expected = (first.len() - last) as u64;
        assert_eq!(
            last_video_sample_start(&first, None).unwrap(),
            Some(expected)
        );
        let second = movie(b"isom", &samples, false);
        let (moov, _) = moov_of(&second);
        let expected = (moov - last) as u64;
        assert_eq!(
            last_video_sample_start(&second, None).unwrap(),
            Some(expected)
        );
    }

    #[test]
    fn d152_last_video_sample_start_wants_a_complete_file_with_clean_samples() {
        let data = movie(b"isom", &samples(), true);
        // Cut short, with garbage after, or with a sample whose NAL units do
        // not add up: nothing to anchor a stitch on.
        assert_eq!(
            last_video_sample_start(&data[..data.len() - 6], None).unwrap(),
            None
        );
        let mut broken = data.clone();
        let sample = data.len() - samples().last().unwrap().len();
        broken[sample + 3] = 0x7f;
        assert_eq!(last_video_sample_start(&broken, None).unwrap(), None);
        assert_eq!(last_video_sample_start(&[], None).unwrap(), None);
        assert_eq!(last_video_sample_start(&[0xAB; 200], None).unwrap(), None);
    }

    #[test]
    fn d152_join_helpers_never_panic() {
        let data = movie(b"isom", &samples(), false);
        for cut in 0..data.len() {
            let _ = declared_len(head_window(&data[..cut]));
            let _ = last_video_sample_start(&data[..cut], None);
            let _ = box_head(&data[cut..]);
            let _ = moov_len(&data[cut..]);
        }
        let mut noisy = data;
        for i in 0..noisy.len() {
            noisy[i] = noisy[i].wrapping_mul(29).wrapping_add(3);
            let _ = declared_len(head_window(&noisy));
            let _ = last_video_sample_start(&noisy, None);
        }
    }

    /// D-272 (T1): an unknown, well-formed top-level box is stepped over by
    /// size, so the `mdat` after it is carved.
    #[test]
    fn d272_unknown_top_level_box_is_stepped_over() {
        let whole = movie(b"isom", &samples(), true);
        let ftyp_len = 24;
        let moov_len = u32::from_be_bytes(whole[ftyp_len..ftyp_len + 4].try_into().unwrap());
        let split = ftyp_len + moov_len as usize;
        let zzzz = boxed(b"zzzz", &[0u8; 16]);
        let mut data = whole[..split].to_vec();
        data.extend_from_slice(&zzzz);
        data.extend_from_slice(&whole[split..]);
        let a = analysis(analyze(&data, true, None));
        assert_eq!(a.end, data.len(), "{:?}", a.notes);
        assert!(
            a.notes.iter().any(|n| n.contains("unknown type")),
            "{:?}",
            a.notes
        );
        // Bytes that are no box at all still end the walk cleanly.
        let mut tail = whole.clone();
        tail.extend_from_slice(&[0xffu8; 32]);
        let a = analysis(analyze(&tail, true, None));
        assert_eq!(a.end, whole.len());
        assert!(a.complete);
    }

    /// D-272 (T1): a walk that hits the top-level box cap with more boxes
    /// after it is not complete.
    #[test]
    fn d272_box_cap_is_not_a_clean_end() {
        let mut data = movie(b"isom", &samples(), true);
        let free = boxed(b"free", &[]);
        for _ in 0..MAX_TOP_BOXES + 4 {
            data.extend_from_slice(&free);
        }
        let a = analysis(analyze(&data, true, None));
        assert!(!a.complete);
        assert!(a.end < data.len());
        assert!(
            a.notes.iter().any(|n| n.contains("box limit")),
            "{:?}",
            a.notes
        );
    }

    /// D-272 (T1): a movie whose tracks index samples but that has no media
    /// box is not complete.
    #[test]
    fn d272_samples_without_mdat_are_incomplete() {
        let whole = movie(b"isom", &samples(), true);
        let moov_len = u32::from_be_bytes(whole[24..28].try_into().unwrap()) as usize;
        let data = whole[..24 + moov_len].to_vec();
        let a = analysis(analyze(&data, true, None));
        assert!(!a.complete, "{:?}", a.notes);
        assert!(
            a.notes.iter().any(|n| n.contains("no mdat")),
            "{:?}",
            a.notes
        );
    }

    /// D-273: tracks past the track limit are named, and the file is not
    /// complete, because their samples were never checked.
    #[test]
    fn d273_tracks_past_the_limit_are_reported() {
        let ftyp = boxed(b"ftyp", b"isom\0\0\x02\0isommp41");
        let mut moov_body = full(b"mvhd", &[0u8; 96]);
        for _ in 0..MAX_TRACKS + 2 {
            moov_body.extend_from_slice(&boxed(b"trak", &[]));
        }
        let data = [ftyp, boxed(b"moov", &moov_body), boxed(b"mdat", &[0u8; 8])].concat();
        let a = analysis(analyze(&data, true, None));
        assert!(!a.complete);
        assert!(
            a.notes.iter().any(|n| n.contains("2 track(s) past")),
            "{:?}",
            a.notes
        );
    }
}
