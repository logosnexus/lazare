//! D-155: an incremental PNG decoder for probabilistic reassembly.
//!
//! Fed one cluster at a time, it walks the chunk structure, checks every
//! chunk CRC-32 as soon as the chunk ends, inflates the `IDAT` stream with a
//! decompressor that can be cloned at a cluster boundary, undoes the row
//! filters and scores each cluster by how closely its reconstructed bytes
//! follow the row above. An inflate error, a filter type above 4, data past
//! the last row or a CRC that does not match make the cluster `Invalid`. A
//! CRC that matches over a chunk which began in an earlier cluster proves the
//! junction (`Score::proof`).

use super::{Score, Step};
use crc32fast::Hasher;
use miniz_oxide::inflate::core::inflate_flags::{
    TINFL_FLAG_HAS_MORE_INPUT, TINFL_FLAG_PARSE_ZLIB_HEADER,
};
use miniz_oxide::inflate::core::{decompress, DecompressorOxide};
use miniz_oxide::inflate::TINFLStatus;

const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
/// Inflate window: the deflate maximum distance, a power of two.
const WINDOW: usize = 32 * 1024;
/// Largest ancillary chunk accepted (an `IDAT` may be any size).
const MAX_ANCILLARY: u32 = 16 * 1024 * 1024;
/// Row mean used before any cluster was kept, and its floor.
const PRIOR_MEAN: f64 = 12.0;
const FLOOR_MEAN: f64 = 2.0;
const EMA: f64 = 0.2;

#[derive(Clone, Copy, Debug)]
enum Phase {
    Sig(usize),
    Header([u8; 8], usize),
    Data { left: u32, ctype: [u8; 4] },
    Crc([u8; 4], usize),
}

#[derive(Clone, Copy, Debug)]
struct Ihdr {
    height: u64,
    bpp: usize,
    row_bytes: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct Trial {
    raw: f64,
    rawn: u64,
    proof: bool,
}

/// The incremental decoder; a snapshot is a clone.
#[derive(Clone)]
pub(in crate::scan) struct PngDecoder {
    phase: Phase,
    crc: Hasher,
    ctype: [u8; 4],
    /// The current chunk began in an earlier cluster.
    chunk_from_before: bool,
    ihdr_bytes: Vec<u8>,
    ihdr: Option<Ihdr>,
    chunks: u32,
    idat_seen: bool,
    idat_closed: bool,
    stream_done: bool,
    inflater: Box<DecompressorOxide>,
    window: Vec<u8>,
    out_pos: usize,
    cur: Vec<u8>,
    prev: Vec<u8>,
    filter: u8,
    fill: usize,
    rows_done: u64,
    mean: f64,
    seen: bool,
    trial: Trial,
    max_row_bytes: usize,
}

fn be32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?))
}

/// D-306: the row length the `IHDR` in `head` declares.
pub(in crate::scan) fn head_row_bytes(head: &[u8]) -> Option<usize> {
    if head.get(..8)? != SIGNATURE || head.get(12..16)? != b"IHDR" {
        return None;
    }
    Some(parse_ihdr(head.get(16..29)?)?.row_bytes)
}

/// D-306: what one decoder, or one of its snapshots, holds for rows of
/// `row_bytes`: the two rows, the inflate window and state, and the
/// struct itself.
pub(in crate::scan) fn decoder_bytes(row_bytes: usize) -> u64 {
    (row_bytes as u64)
        .saturating_mul(2)
        .saturating_add(
            (WINDOW + std::mem::size_of::<DecompressorOxide>() + std::mem::size_of::<PngDecoder>())
                as u64,
        )
        .saturating_add(64)
}

fn parse_ihdr(body: &[u8]) -> Option<Ihdr> {
    let width = u64::from(be32(body)?);
    let height = u64::from(be32(body.get(4..)?)?);
    let depth = *body.get(8)?;
    let color = *body.get(9)?;
    let (compression, filter, interlace) = (*body.get(10)?, *body.get(11)?, *body.get(12)?);
    if width == 0 || height == 0 || compression != 0 || filter != 0 || interlace != 0 {
        return None;
    }
    let channels = match (color, depth) {
        (0, 1 | 2 | 4 | 8 | 16) => 1u64,
        (3, 1 | 2 | 4 | 8) => 1,
        (2, 8 | 16) => 3,
        (4, 8 | 16) => 2,
        (6, 8 | 16) => 4,
        _ => return None,
    };
    let bits = channels * u64::from(depth);
    let row_bytes = usize::try_from((width * bits).div_ceil(8)).ok()?;
    let bpp = usize::try_from(bits.div_ceil(8)).ok()?.max(1);
    Some(Ihdr {
        height,
        bpp,
        row_bytes,
    })
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = (
        (p - i16::from(a)).abs(),
        (p - i16::from(b)).abs(),
        (p - i16::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

impl PngDecoder {
    /// A decoder that refuses rows longer than `max_row_bytes`.
    pub(in crate::scan) fn new(max_row_bytes: usize) -> Self {
        Self {
            phase: Phase::Sig(0),
            crc: Hasher::new(),
            ctype: [0; 4],
            chunk_from_before: false,
            ihdr_bytes: Vec::new(),
            ihdr: None,
            chunks: 0,
            idat_seen: false,
            idat_closed: false,
            stream_done: false,
            inflater: Box::default(),
            window: vec![0u8; WINDOW],
            out_pos: 0,
            cur: Vec::new(),
            prev: Vec::new(),
            filter: 0,
            fill: 0,
            rows_done: 0,
            mean: PRIOR_MEAN,
            seen: false,
            trial: Trial::default(),
            max_row_bytes,
        }
    }

    fn push_row_byte(&mut self, raw: u8) -> Result<(), ()> {
        let ihdr = self.ihdr.ok_or(())?;
        if self.rows_done >= ihdr.height {
            return Err(());
        }
        if self.fill == 0 {
            if raw > 4 {
                return Err(());
            }
            self.filter = raw;
            self.fill = 1;
            return Ok(());
        }
        let x = self.fill - 1;
        let a = if x >= ihdr.bpp {
            self.cur.get(x - ihdr.bpp).copied().unwrap_or(0)
        } else {
            0
        };
        let b = self.prev.get(x).copied().unwrap_or(0);
        let c = if x >= ihdr.bpp {
            self.prev.get(x - ihdr.bpp).copied().unwrap_or(0)
        } else {
            0
        };
        let value = match self.filter {
            0 => raw,
            1 => raw.wrapping_add(a),
            2 => raw.wrapping_add(b),
            3 => raw.wrapping_add(((u16::from(a) + u16::from(b)) / 2) as u8),
            _ => raw.wrapping_add(paeth(a, b, c)),
        };
        if let Some(slot) = self.cur.get_mut(x) {
            *slot = value;
        }
        if self.rows_done > 0 {
            self.trial.raw += f64::from(value.abs_diff(b));
            self.trial.rawn += 1;
        }
        self.fill += 1;
        if self.fill == ihdr.row_bytes + 1 {
            std::mem::swap(&mut self.cur, &mut self.prev);
            self.fill = 0;
            self.rows_done += 1;
        }
        Ok(())
    }

    fn inflate(&mut self, mut input: &[u8]) -> Result<(), ()> {
        if self.stream_done {
            return if input.is_empty() { Ok(()) } else { Err(()) };
        }
        let flags = TINFL_FLAG_PARSE_ZLIB_HEADER | TINFL_FLAG_HAS_MORE_INPUT;
        loop {
            let mut window = std::mem::take(&mut self.window);
            let (status, consumed, written) =
                decompress(&mut self.inflater, input, &mut window, self.out_pos, flags);
            let produced = window
                .get(self.out_pos..self.out_pos + written)
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            self.window = window;
            self.out_pos = (self.out_pos + written) & (WINDOW - 1);
            for byte in produced {
                self.push_row_byte(byte)?;
            }
            input = input.get(consumed..).unwrap_or(&[]);
            match status {
                TINFLStatus::Done => {
                    self.stream_done = true;
                    return if input.is_empty() { Ok(()) } else { Err(()) };
                }
                TINFLStatus::NeedsMoreInput => {
                    return if input.is_empty() { Ok(()) } else { Err(()) };
                }
                TINFLStatus::HasMoreOutput => {}
                _ => return Err(()),
            }
        }
    }

    /// A chunk header is complete: check it and open the chunk.
    fn open_chunk(&mut self, header: [u8; 8]) -> Result<Phase, ()> {
        let len = be32(&header).ok_or(())?;
        let mut ctype = [0u8; 4];
        ctype.copy_from_slice(header.get(4..8).ok_or(())?);
        if len > 0x7FFF_FFFF || !ctype.iter().all(u8::is_ascii_alphabetic) {
            return Err(());
        }
        let is_idat = &ctype == b"IDAT";
        if self.chunks == 0 && (&ctype != b"IHDR" || len != 13) {
            return Err(());
        }
        if !is_idat && len > MAX_ANCILLARY {
            return Err(());
        }
        // D-277: one IHDR, first. A later one would reinitialise the rows.
        if self.chunks > 0 && &ctype == b"IHDR" {
            return Err(());
        }
        if is_idat {
            if self.ihdr.is_none() || self.idat_closed {
                return Err(());
            }
            self.idat_seen = true;
        } else if self.idat_seen {
            // The image data ended with the last IDAT.
            if !self.stream_done {
                return Err(());
            }
            self.idat_closed = true;
        }
        if &ctype == b"IEND" && (len != 0 || !self.stream_done) {
            return Err(());
        }
        self.chunks += 1;
        self.ctype = ctype;
        self.crc = Hasher::new();
        self.crc.update(&ctype);
        self.chunk_from_before = false;
        Ok(if len == 0 {
            Phase::Crc([0; 4], 0)
        } else {
            Phase::Data { left: len, ctype }
        })
    }

    fn chunk_data(&mut self, ctype: [u8; 4], data: &[u8]) -> Result<(), ()> {
        self.crc.update(data);
        if &ctype == b"IHDR" {
            self.ihdr_bytes.extend_from_slice(data);
            if self.ihdr_bytes.len() > 13 {
                return Err(());
            }
            Ok(())
        } else if &ctype == b"IDAT" {
            self.inflate(data)
        } else {
            Ok(())
        }
    }

    /// The CRC of the current chunk was read. Returns true at `IEND`.
    fn close_chunk(&mut self, stored: [u8; 4]) -> Result<bool, ()> {
        let computed = std::mem::replace(&mut self.crc, Hasher::new()).finalize();
        if computed != u32::from_be_bytes(stored) {
            return Err(());
        }
        if self.chunk_from_before {
            self.trial.proof = true;
        }
        if &self.ctype == b"IHDR" {
            let ihdr = parse_ihdr(&self.ihdr_bytes).ok_or(())?;
            if ihdr.row_bytes > self.max_row_bytes {
                return Err(());
            }
            self.cur = vec![0u8; ihdr.row_bytes];
            self.prev = vec![0u8; ihdr.row_bytes];
            self.ihdr = Some(ihdr);
        }
        if &self.ctype == b"IEND" {
            let ihdr = self.ihdr.ok_or(())?;
            return if self.rows_done == ihdr.height {
                Ok(true)
            } else {
                Err(())
            };
        }
        Ok(false)
    }

    fn score(&self) -> Score {
        let n_eff = u32::try_from((self.trial.rawn / 32).min(64)).unwrap_or(64);
        let sum = if self.trial.rawn == 0 {
            0.0
        } else if !self.seen {
            // Nothing kept yet to compare against: neutral.
            f64::from(n_eff)
        } else {
            let mean = self.trial.raw / self.trial.rawn as f64;
            mean / self.mean.max(FLOOR_MEAN) * f64::from(n_eff)
        };
        Score {
            sum,
            n: n_eff,
            proof: self.trial.proof,
        }
    }

    /// Run the chunk walker over `bytes`. `Ok(Some(used))` at `IEND`.
    fn walk(&mut self, bytes: &[u8]) -> Result<Option<usize>, ()> {
        let mut at = 0usize;
        while at < bytes.len() {
            match self.phase {
                Phase::Sig(got) => {
                    let byte = *bytes.get(at).ok_or(())?;
                    if Some(&byte) != SIGNATURE.get(got) {
                        return Err(());
                    }
                    at += 1;
                    self.phase = if got + 1 == 8 {
                        Phase::Header([0; 8], 0)
                    } else {
                        Phase::Sig(got + 1)
                    };
                }
                Phase::Header(mut buf, got) => {
                    let take = (8 - got).min(bytes.len() - at);
                    buf.get_mut(got..got + take)
                        .ok_or(())?
                        .copy_from_slice(bytes.get(at..at + take).ok_or(())?);
                    at += take;
                    self.phase = if got + take == 8 {
                        self.open_chunk(buf)?
                    } else {
                        Phase::Header(buf, got + take)
                    };
                }
                Phase::Data { left, ctype } => {
                    let take = (left as usize).min(bytes.len() - at);
                    let piece = bytes.get(at..at + take).ok_or(())?;
                    self.chunk_data(ctype, piece)?;
                    at += take;
                    let left = left - u32::try_from(take).map_err(|_| ())?;
                    self.phase = if left == 0 {
                        Phase::Crc([0; 4], 0)
                    } else {
                        Phase::Data { left, ctype }
                    };
                }
                Phase::Crc(mut buf, got) => {
                    let take = (4 - got).min(bytes.len() - at);
                    buf.get_mut(got..got + take)
                        .ok_or(())?
                        .copy_from_slice(bytes.get(at..at + take).ok_or(())?);
                    at += take;
                    if got + take == 4 {
                        if self.close_chunk(buf)? {
                            return Ok(Some(at));
                        }
                        self.phase = Phase::Header([0; 8], 0);
                    } else {
                        self.phase = Phase::Crc(buf, got + take);
                    }
                }
            }
        }
        Ok(None)
    }
}

impl super::ClusterDecoder for PngDecoder {
    type Snap = PngDecoder;

    fn snapshot(&self) -> PngDecoder {
        self.clone()
    }

    fn restore(&mut self, snap: &PngDecoder) {
        self.clone_from(snap);
    }

    fn commit(&mut self) {
        if self.trial.rawn > 0 {
            let mean = self.trial.raw / self.trial.rawn as f64;
            self.mean = if self.seen {
                (1.0 - EMA) * self.mean + EMA * mean
            } else {
                mean
            };
            self.seen = true;
        }
        self.trial = Trial::default();
    }

    fn held_bytes(&self) -> u64 {
        // D-306: every allocation of the decoder, so that a snapshot (a
        // clone) is counted at what it really holds.
        (std::mem::size_of::<Self>()
            + std::mem::size_of::<DecompressorOxide>()
            + self.window.capacity()
            + self.cur.capacity()
            + self.prev.capacity()
            + self.ihdr_bytes.capacity()) as u64
    }

    fn snap_bytes(snap: &PngDecoder) -> u64 {
        super::ClusterDecoder::held_bytes(snap)
    }

    fn feed(&mut self, bytes: &[u8]) -> Step {
        self.trial = Trial::default();
        // Whatever chunk is open now began before this cluster.
        self.chunk_from_before = !matches!(self.phase, Phase::Header(_, 0) | Phase::Sig(0));
        match self.walk(bytes) {
            Ok(Some(used)) => Step::End {
                used,
                score: self.score(),
            },
            Ok(None) => Step::More(self.score()),
            Err(()) => Step::Invalid,
        }
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::scan::prob_images::ClusterDecoder;

    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc = Hasher::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(&crc.finalize().to_be_bytes());
        out
    }

    /// D-277: a second IHDR, even an empty one, is not part of a PNG.
    #[test]
    fn d277_second_ihdr_is_invalid() {
        let mut ihdr = 1u32.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.extend(chunk(b"IHDR", &ihdr));
        let mut decoder = PngDecoder::new(1 << 20);
        assert!(matches!(decoder.feed(&data), Step::More(_)));
        assert!(matches!(decoder.feed(&chunk(b"IHDR", &[])), Step::Invalid));
    }
}
