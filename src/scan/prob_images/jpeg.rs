//! D-155: an incremental JPEG decoder for probabilistic reassembly.
//!
//! The decoder is fed one cluster at a time, in file order. It parses the
//! marker segments, decodes the Huffman-coded scans of a baseline or
//! progressive frame into a coefficient store, and scores every block whose
//! coefficients a cluster changed by how well its edges continue the blocks
//! above and to its left (Pal, Shanmugasundaram and Memon's boundary match,
//! computed on the reconstruction known so far). Bytes that cannot be JPEG
//! data at this point (a Huffman code that is not in the table, a coefficient
//! out of range, a marker inside a scan, a wrong restart marker, padding bits
//! that are not ones) make the cluster `Invalid`; a cluster that decodes is
//! only more or less likely, never proven.
//!
//! The decoder can be rolled back to any snapshot: the small state is cloned
//! and every change to the coefficient store is recorded in an undo log.

use super::{Score, Step};

/// Natural (row-major) index of each zig-zag position.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Edge mean used for a component before any of its clusters was kept.
const PRIOR_MEAN: f64 = 8.0;
/// Smallest edge mean a cost is normalised by (flat images).
const FLOOR_MEAN: f64 = 3.0;
/// A single block counts at most this many baselines (a true object edge).
const BLOCK_CAP: f64 = 6.0;
/// Weight of a new kept cluster in the running edge mean.
const EMA: f64 = 0.2;

#[derive(Clone, Debug)]
struct Huff {
    maxcode: [i32; 17],
    valptr: [i32; 17],
    mincode: [i32; 17],
    vals: Vec<u8>,
}

impl Huff {
    fn build(counts: &[u8], vals: &[u8]) -> Option<Self> {
        let mut maxcode = [-1i32; 17];
        let mut valptr = [0i32; 17];
        let mut mincode = [0i32; 17];
        let mut code = 0i32;
        let mut k = 0i32;
        for len in 1..=16usize {
            let n = i32::from(*counts.get(len - 1)?);
            if n > 0 {
                *valptr.get_mut(len)? = k;
                *mincode.get_mut(len)? = code;
                code += n;
                k += n;
                *maxcode.get_mut(len)? = code - 1;
            }
            // A code longer than its length allows is not a prefix code.
            if code > (1 << len) {
                return None;
            }
            code <<= 1;
        }
        if usize::try_from(k).ok()? != vals.len() {
            return None;
        }
        Some(Self {
            maxcode,
            valptr,
            mincode,
            vals: vals.to_vec(),
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    /// Blocks per row and rows of blocks in the MCU-padded grid.
    bw: usize,
    bh: usize,
    /// Blocks per row and rows that a single-component scan covers.
    cw: usize,
    ch: usize,
    /// First block of this component in the store.
    base: usize,
}

#[derive(Clone, Debug)]
struct Frame {
    progressive: bool,
    comps: Vec<Comp>,
    mcux: usize,
    mcuy: usize,
    blocks: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct Scan {
    ns: usize,
    /// (component index, DC table, AC table)
    comps: [(usize, usize, usize); 4],
    ss: usize,
    se: usize,
    ah: u8,
    al: u8,
    total: usize,
    done: usize,
    eobrun: u32,
    pred: [i32; 4],
    restart: usize,
    next_rst: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Soi,
    Markers,
    Entropy,
}

#[derive(Clone, Copy, Debug, Default)]
struct Trial {
    sum: f64,
    n: u32,
    raw: [f64; 4],
    rawn: [u32; 4],
}

/// Why decoding stopped inside the bytes at hand.
enum Halt {
    NeedMore,
    Invalid,
}

#[derive(Clone, Debug)]
struct Small {
    phase: Phase,
    qt: [[u16; 64]; 4],
    qt_set: [bool; 4],
    dc: [Option<Huff>; 4],
    ac: [Option<Huff>; 4],
    frame: Option<Frame>,
    scan: Option<Scan>,
    restart: usize,
    scans_done: u32,
    pending: Vec<u8>,
    bitbuf: u32,
    bitcnt: u8,
    mean: [f64; 4],
    seen: [bool; 4],
    trial: Trial,
}

/// A rollback point of [`JpegDecoder`].
#[derive(Clone, Debug)]
pub(in crate::scan) struct JpegSnap {
    small: Small,
    mark: usize,
}

/// The incremental decoder.
pub(in crate::scan) struct JpegDecoder {
    s: Small,
    coef: Vec<i16>,
    stamp: Vec<u32>,
    generation: u32,
    log: Vec<(u32, [i16; 64])>,
    /// Absolute log index of `log[0]` (older entries were forgotten).
    log_base: usize,
    max_store_bytes: u64,
}

fn be16(data: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(*data.get(at)?) << 8 | usize::from(*data.get(at + 1)?))
}

/// What [`store_bytes`] found in the first bytes of a JPEG.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::scan) enum Store {
    /// The coefficient store needs this many bytes.
    Needs(u64),
    /// No supported frame comes before the first scan.
    Unsupported,
    /// D-179 (M6): the segments before the frame run past `head`.
    Truncated,
}

/// Bytes the coefficient store needs for the frame in `head`, if the head
/// declares a supported frame before its first scan.
pub(in crate::scan) fn store_bytes(head: &[u8]) -> Store {
    if head.get(..2) != Some(&[0xFF, 0xD8][..]) {
        return Store::Unsupported;
    }
    let mut i = 2usize;
    loop {
        let (Some(&mark), Some(&marker)) = (head.get(i), head.get(i + 1)) else {
            return Store::Truncated;
        };
        if mark != 0xFF {
            return Store::Unsupported;
        }
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            return Store::Unsupported;
        }
        let Some(len) = be16(head, i + 2) else {
            return Store::Truncated;
        };
        if len < 2 {
            return Store::Unsupported;
        }
        if matches!(marker, 0xC0..=0xC2) {
            let Some(body) = head.get(i + 4..i + 2 + len) else {
                return Store::Truncated;
            };
            return parse_frame(body, marker == 0xC2).map_or(Store::Unsupported, |frame| {
                Store::Needs((frame.blocks as u64).saturating_mul(64 * 2 + 4))
            });
        }
        i += 2 + len;
    }
}

fn parse_frame(body: &[u8], progressive: bool) -> Option<Frame> {
    if *body.first()? != 8 {
        return None;
    }
    let height = be16(body, 1)?;
    let width = be16(body, 3)?;
    let nf = usize::from(*body.get(5)?);
    if width == 0 || height == 0 || nf == 0 || nf > 4 || body.len() != 6 + 3 * nf {
        return None;
    }
    let mut comps = Vec::with_capacity(nf);
    for c in 0..nf {
        let at = 6 + 3 * c;
        let id = *body.get(at)?;
        let hv = *body.get(at + 1)?;
        let tq = usize::from(*body.get(at + 2)?);
        let (h, v) = (usize::from(hv >> 4), usize::from(hv & 15));
        if !(1..=4).contains(&h) || !(1..=4).contains(&v) || tq > 3 {
            return None;
        }
        if comps.iter().any(|other: &Comp| other.id == id) {
            return None;
        }
        comps.push(Comp {
            id,
            h,
            v,
            tq,
            ..Comp::default()
        });
    }
    let hmax = comps.iter().map(|c| c.h).max()?;
    let vmax = comps.iter().map(|c| c.v).max()?;
    let mcux = width.div_ceil(8 * hmax);
    let mcuy = height.div_ceil(8 * vmax);
    let mut base = 0usize;
    for comp in &mut comps {
        comp.bw = mcux * comp.h;
        comp.bh = mcuy * comp.v;
        comp.cw = (width * comp.h).div_ceil(hmax).div_ceil(8);
        comp.ch = (height * comp.v).div_ceil(vmax).div_ceil(8);
        comp.base = base;
        base = base.checked_add(comp.bw.checked_mul(comp.bh)?)?;
    }
    Some(Frame {
        progressive,
        comps,
        mcux,
        mcuy,
        blocks: base,
    })
}

/// Cosine basis with the JPEG scale factors folded in.
fn basis() -> &'static [[f64; 8]; 8] {
    use std::sync::OnceLock;
    static BASIS: OnceLock<[[f64; 8]; 8]> = OnceLock::new();
    BASIS.get_or_init(|| {
        let mut table = [[0f64; 8]; 8];
        for (n, row) in table.iter_mut().enumerate() {
            for (k, cell) in row.iter_mut().enumerate() {
                let scale = if k == 0 {
                    std::f64::consts::FRAC_1_SQRT_2
                } else {
                    1.0
                };
                let angle = ((2 * n + 1) * k) as f64 * std::f64::consts::PI / 16.0;
                *cell = scale * angle.cos() / 2.0;
            }
        }
        table
    })
}

/// One edge line of a block: row `y` (`row = true`) or column `x` of the
/// reconstructed samples, level-shifted and clamped.
fn edge_line(block: &[i16], qt: &[u16; 64], row: bool, at: usize) -> [f64; 8] {
    let cos = basis();
    let line = cos.get(at).copied().unwrap_or([0.0; 8]);
    let mut t = [0f64; 8];
    for (j, tj) in t.iter_mut().enumerate() {
        let mut sum = 0.0;
        for (i, c) in line.iter().enumerate() {
            // row: t[u] = sum_v C[y][v] F(v,u); column: t[v] = sum_u C[x][u] F(v,u)
            let (v, u) = if row { (i, j) } else { (j, i) };
            let index = v * 8 + u;
            let coef = f64::from(block.get(index).copied().unwrap_or(0));
            let q = f64::from(qt.get(index).copied().unwrap_or(0));
            sum += c * coef * q;
        }
        *tj = sum;
    }
    let mut out = [0f64; 8];
    for (value, basis_row) in out.iter_mut().zip(cos.iter()) {
        let sum: f64 = basis_row.iter().zip(t.iter()).map(|(c, tk)| c * tk).sum();
        *value = (sum + 128.0).clamp(0.0, 255.0);
    }
    out
}

impl JpegDecoder {
    /// A decoder that refuses a frame whose coefficient store would exceed
    /// `max_store_bytes`.
    pub(in crate::scan) fn new(max_store_bytes: u64) -> Self {
        Self {
            s: Small {
                phase: Phase::Soi,
                qt: [[1u16; 64]; 4],
                qt_set: [false; 4],
                dc: [None, None, None, None],
                ac: [None, None, None, None],
                frame: None,
                scan: None,
                restart: 0,
                scans_done: 0,
                pending: Vec::new(),
                bitbuf: 0,
                bitcnt: 0,
                mean: [PRIOR_MEAN; 4],
                seen: [false; 4],
                trial: Trial::default(),
            },
            coef: Vec::new(),
            stamp: Vec::new(),
            generation: 0,
            log: Vec::new(),
            log_base: 0,
            max_store_bytes,
        }
    }

    /// Bytes held by the coefficient store, the undo log and the small
    /// state (D-306: with the bytes carried between clusters and the tables).
    pub(in crate::scan) fn held_bytes(&self) -> u64 {
        let store = (self.coef.capacity() as u64) * 2
            + (self.stamp.capacity() as u64) * 4
            + (self.log.capacity() as u64) * std::mem::size_of::<(u32, [i16; 64])>() as u64;
        store
            .saturating_add(std::mem::size_of::<Self>() as u64)
            .saturating_add(self.s.heap_bytes())
    }
}

impl Small {
    /// D-306: the heap a copy of this state holds: the bytes carried to the
    /// next cluster, the Huffman values and the frame's component list.
    fn heap_bytes(&self) -> u64 {
        let huff = self
            .dc
            .iter()
            .chain(self.ac.iter())
            .flatten()
            .map(|table| table.vals.capacity() as u64)
            .sum::<u64>();
        let comps = self.frame.as_ref().map_or(0, |frame| {
            (frame.comps.capacity() * std::mem::size_of::<Comp>()) as u64
        });
        (self.pending.capacity() as u64)
            .saturating_add(huff)
            .saturating_add(comps)
    }
}

/// D-306: the most one rollback point holds: its fixed state and at most
/// [`MAX_PENDING`] carried bytes, plus the tables.
pub(in crate::scan) const SNAP_MAX_BYTES: u64 =
    (std::mem::size_of::<JpegSnap>() + MAX_PENDING + 8 * 256 + 4 * 64) as u64;

/// A suspended MCU or segment never needs more than this many carried bytes.
const MAX_PENDING: usize = 256 * 1024;

impl JpegDecoder {
    fn handle_segment(&mut self, marker: u8, body: &[u8]) -> Result<(), Halt> {
        match marker {
            0xDB => self.parse_dqt(body),
            0xC4 => self.parse_dht(body),
            0xC0..=0xC2 => {
                if self.s.frame.is_some() {
                    return Err(Halt::Invalid);
                }
                let frame = parse_frame(body, marker == 0xC2).ok_or(Halt::Invalid)?;
                let bytes = (frame.blocks as u64).saturating_mul(64 * 2 + 4);
                if bytes > self.max_store_bytes {
                    return Err(Halt::Invalid);
                }
                let coefs = frame.blocks.checked_mul(64).ok_or(Halt::Invalid)?;
                self.coef
                    .try_reserve_exact(coefs)
                    .map_err(|_| Halt::Invalid)?;
                self.coef.resize(coefs, 0);
                self.stamp
                    .try_reserve_exact(frame.blocks)
                    .map_err(|_| Halt::Invalid)?;
                self.stamp.resize(frame.blocks, 0);
                self.s.frame = Some(frame);
                Ok(())
            }
            0xDD => {
                if body.len() != 2 {
                    return Err(Halt::Invalid);
                }
                self.s.restart = be16(body, 0).ok_or(Halt::Invalid)?;
                Ok(())
            }
            0xDA => self.parse_sos(body),
            0xE0..=0xEF | 0xFE => Ok(()),
            // Arithmetic coding, lossless and hierarchical frames, DNL and
            // anything reserved: not decoded here.
            _ => Err(Halt::Invalid),
        }
    }

    fn parse_dqt(&mut self, body: &[u8]) -> Result<(), Halt> {
        let mut i = 0usize;
        while i < body.len() {
            let pq_tq = *body.get(i).ok_or(Halt::Invalid)?;
            let (precision, id) = (pq_tq >> 4, usize::from(pq_tq & 15));
            if precision > 1 || id > 3 {
                return Err(Halt::Invalid);
            }
            let size = if precision == 0 { 1 } else { 2 };
            let mut table = [0u16; 64];
            for (k, &natural) in ZIGZAG.iter().enumerate() {
                let at = i + 1 + k * size;
                let value = if size == 1 {
                    u16::from(*body.get(at).ok_or(Halt::Invalid)?)
                } else {
                    u16::try_from(be16(body, at).ok_or(Halt::Invalid)?)
                        .map_err(|_| Halt::Invalid)?
                };
                if value == 0 {
                    return Err(Halt::Invalid);
                }
                *table.get_mut(natural).ok_or(Halt::Invalid)? = value;
            }
            *self.s.qt.get_mut(id).ok_or(Halt::Invalid)? = table;
            *self.s.qt_set.get_mut(id).ok_or(Halt::Invalid)? = true;
            i += 1 + 64 * size;
        }
        Ok(())
    }

    fn parse_dht(&mut self, body: &[u8]) -> Result<(), Halt> {
        let mut i = 0usize;
        while i < body.len() {
            let tc_th = *body.get(i).ok_or(Halt::Invalid)?;
            let (class, id) = (tc_th >> 4, usize::from(tc_th & 15));
            if class > 1 || id > 3 {
                return Err(Halt::Invalid);
            }
            let counts = body.get(i + 1..i + 17).ok_or(Halt::Invalid)?;
            let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
            if total > 256 {
                return Err(Halt::Invalid);
            }
            let vals = body.get(i + 17..i + 17 + total).ok_or(Halt::Invalid)?;
            let table = Huff::build(counts, vals).ok_or(Halt::Invalid)?;
            let slots = if class == 0 {
                &mut self.s.dc
            } else {
                &mut self.s.ac
            };
            *slots.get_mut(id).ok_or(Halt::Invalid)? = Some(table);
            i += 17 + total;
        }
        Ok(())
    }

    fn parse_sos(&mut self, body: &[u8]) -> Result<(), Halt> {
        let frame = self.s.frame.as_ref().ok_or(Halt::Invalid)?;
        let ns = usize::from(*body.first().ok_or(Halt::Invalid)?);
        if !(1..=4).contains(&ns) || body.len() != 4 + 2 * ns {
            return Err(Halt::Invalid);
        }
        let mut scan = Scan {
            ns,
            ..Scan::default()
        };
        for c in 0..ns {
            let id = *body.get(1 + 2 * c).ok_or(Halt::Invalid)?;
            let tables = *body.get(2 + 2 * c).ok_or(Halt::Invalid)?;
            let index = frame
                .comps
                .iter()
                .position(|comp| comp.id == id)
                .ok_or(Halt::Invalid)?;
            if scan
                .comps
                .iter()
                .take(c)
                .any(|&(other, _, _)| other == index)
            {
                return Err(Halt::Invalid);
            }
            *scan.comps.get_mut(c).ok_or(Halt::Invalid)? =
                (index, usize::from(tables >> 4), usize::from(tables & 15));
        }
        let tail = 1 + 2 * ns;
        scan.ss = usize::from(*body.get(tail).ok_or(Halt::Invalid)?);
        scan.se = usize::from(*body.get(tail + 1).ok_or(Halt::Invalid)?);
        let a = *body.get(tail + 2).ok_or(Halt::Invalid)?;
        scan.ah = a >> 4;
        scan.al = a & 15;
        if frame.progressive {
            let dc = scan.ss == 0;
            if (dc && scan.se != 0) || (!dc && (scan.se < scan.ss || scan.se > 63 || ns != 1)) {
                return Err(Halt::Invalid);
            }
            // D-225 (Low 25): T.81 limits both Ah and Al to 0..=13.
            if scan.al > 13 || scan.ah > 13 || (scan.ah != 0 && scan.ah != scan.al + 1) {
                return Err(Halt::Invalid);
            }
        } else if scan.ss != 0 || scan.se != 63 || scan.ah != 0 || scan.al != 0 {
            return Err(Halt::Invalid);
        }
        for &(index, td, ta) in scan.comps.iter().take(ns) {
            let comp = frame.comps.get(index).ok_or(Halt::Invalid)?;
            if !self.s.qt_set.get(comp.tq).copied().unwrap_or(false) || td > 3 || ta > 3 {
                return Err(Halt::Invalid);
            }
            let needs_dc = scan.ss == 0 && scan.ah == 0;
            let needs_ac = scan.se > 0;
            let has_dc = matches!(self.s.dc.get(td), Some(Some(_)));
            let has_ac = matches!(self.s.ac.get(ta), Some(Some(_)));
            if (needs_dc && !has_dc) || (needs_ac && !has_ac) {
                return Err(Halt::Invalid);
            }
        }
        scan.total = if ns == 1 {
            let first = scan.comps.first().ok_or(Halt::Invalid)?.0;
            let comp = frame.comps.get(first).ok_or(Halt::Invalid)?;
            comp.cw * comp.ch
        } else {
            frame.mcux * frame.mcuy
        };
        scan.restart = self.s.restart;
        // A progressive scan refines what earlier scans left: a DC-only
        // picture is far smoother than the one the first AC scan gives, so
        // each scan's edge statistics start afresh.
        if frame.progressive {
            for &(index, _, _) in scan.comps.iter().take(ns) {
                let slot = index.min(3);
                if let Some(seen) = self.s.seen.get_mut(slot) {
                    *seen = false;
                }
                if let Some(mean) = self.s.mean.get_mut(slot) {
                    *mean = PRIOR_MEAN;
                }
            }
        }
        self.s.scan = Some(scan);
        self.s.bitbuf = 0;
        self.s.bitcnt = 0;
        Ok(())
    }

    /// Restore the coefficient store to its state at absolute log index `mark`.
    fn undo_to(&mut self, mark: usize) {
        let keep = mark.saturating_sub(self.log_base);
        while self.log.len() > keep {
            let Some((block, old)) = self.log.pop() else {
                break;
            };
            let start = block as usize * 64;
            if let Some(slot) = self.coef.get_mut(start..start + 64) {
                slot.copy_from_slice(&old);
            }
        }
    }

    fn write_block(&mut self, block: usize, values: &[i16; 64]) {
        let start = block * 64;
        let Some(slot) = self.coef.get_mut(start..start + 64) else {
            return;
        };
        if slot == values {
            return;
        }
        if self.stamp.get(block).copied() != Some(self.generation) {
            let mut old = [0i16; 64];
            old.copy_from_slice(slot);
            if let Ok(index) = u32::try_from(block) {
                self.log.push((index, old));
            }
            if let Some(stamp) = self.stamp.get_mut(block) {
                *stamp = self.generation;
            }
        }
        if let Some(slot) = self.coef.get_mut(start..start + 64) {
            slot.copy_from_slice(values);
        }
    }

    fn block(&self, block: usize) -> &[i16] {
        self.coef.get(block * 64..block * 64 + 64).unwrap_or(&[])
    }

    /// Mean absolute step across the top and left edges of a block.
    fn edge_cost(&self, comp: &Comp, bx: usize, by: usize) -> Option<f64> {
        let qt = self.s.qt.get(comp.tq)?;
        let here = self.block(comp.base + by * comp.bw + bx);
        let mut total = 0.0;
        let mut edges = 0u32;
        if by > 0 {
            let above = self.block(comp.base + (by - 1) * comp.bw + bx);
            let top = edge_line(here, qt, true, 0);
            let bottom = edge_line(above, qt, true, 7);
            total += top
                .iter()
                .zip(bottom)
                .map(|(a, b)| (a - b).abs())
                .sum::<f64>()
                / 8.0;
            edges += 1;
        }
        if bx > 0 {
            let left = self.block(comp.base + by * comp.bw + bx - 1);
            let first = edge_line(here, qt, false, 0);
            let last = edge_line(left, qt, false, 7);
            total += first
                .iter()
                .zip(last)
                .map(|(a, b)| (a - b).abs())
                .sum::<f64>()
                / 8.0;
            edges += 1;
        }
        (edges > 0).then(|| total / f64::from(edges))
    }

    fn score_block(&mut self, comp_index: usize, bx: usize, by: usize) {
        let Some(comp) = self
            .s
            .frame
            .as_ref()
            .and_then(|f| f.comps.get(comp_index))
            .copied()
        else {
            return;
        };
        let Some(d) = self.edge_cost(&comp, bx, by) else {
            return;
        };
        let slot = comp_index.min(3);
        let mean = self
            .s
            .mean
            .get(slot)
            .copied()
            .unwrap_or(PRIOR_MEAN)
            .max(FLOOR_MEAN);
        // Until a cluster of this component has been kept there is nothing
        // to compare against: the first samples are neutral.
        let seen = self.s.seen.get(slot).copied().unwrap_or(false);
        let trial = &mut self.s.trial;
        trial.sum += if seen { (d / mean).min(BLOCK_CAP) } else { 1.0 };
        trial.n += 1;
        if let (Some(raw), Some(rawn)) = (trial.raw.get_mut(slot), trial.rawn.get_mut(slot)) {
            *raw += d;
            *rawn += 1;
        }
    }
}

/// The coefficient at zigzag position `k` of `block`.
fn zz(block: &mut [i16; 64], k: usize) -> Result<&mut i16, Halt> {
    let natural = *ZIGZAG.get(k).ok_or(Halt::Invalid)?;
    block.get_mut(natural).ok_or(Halt::Invalid)
}

/// Bit reader over the bytes at hand, suspended between MCUs.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u8,
}

impl Bits<'_> {
    fn bit(&mut self) -> Result<u32, Halt> {
        if self.cnt == 0 {
            let byte = *self.data.get(self.pos).ok_or(Halt::NeedMore)?;
            if byte == 0xFF {
                let next = *self.data.get(self.pos + 1).ok_or(Halt::NeedMore)?;
                if next != 0 {
                    // A marker where the scan still needs bits.
                    return Err(Halt::Invalid);
                }
                self.pos += 2;
            } else {
                self.pos += 1;
            }
            self.buf = u32::from(byte);
            self.cnt = 8;
        }
        self.cnt -= 1;
        Ok((self.buf >> self.cnt) & 1)
    }

    fn bits(&mut self, n: u8) -> Result<u32, Halt> {
        let mut value = 0u32;
        for _ in 0..n {
            value = (value << 1) | self.bit()?;
        }
        Ok(value)
    }

    fn decode(&mut self, table: &Huff) -> Result<u8, Halt> {
        let mut code = 0i32;
        for len in 1..=16usize {
            code = (code << 1) | i32::try_from(self.bit()?).unwrap_or(0);
            let max = *table.maxcode.get(len).ok_or(Halt::Invalid)?;
            if code <= max {
                let valptr = *table.valptr.get(len).ok_or(Halt::Invalid)?;
                let mincode = *table.mincode.get(len).ok_or(Halt::Invalid)?;
                let index = valptr + code - mincode;
                let index = usize::try_from(index).map_err(|_| Halt::Invalid)?;
                return table.vals.get(index).copied().ok_or(Halt::Invalid);
            }
        }
        Err(Halt::Invalid)
    }

    fn extend(&mut self, size: u8) -> Result<i32, Halt> {
        if size == 0 {
            return Ok(0);
        }
        let value = i32::try_from(self.bits(size)?).map_err(|_| Halt::Invalid)?;
        Ok(if value < (1 << (size - 1)) {
            value - (1 << size) + 1
        } else {
            value
        })
    }

    /// Discard the bits left in the current byte; they must be ones.
    fn align(&mut self) -> Result<(), Halt> {
        let mask = (1u32 << self.cnt) - 1;
        if self.buf & mask != mask {
            return Err(Halt::Invalid);
        }
        self.cnt = 0;
        Ok(())
    }
}

struct Tables<'a> {
    dc: Option<&'a Huff>,
    ac: Option<&'a Huff>,
}

fn clamp_coef(value: i32, dc: bool) -> Result<i16, Halt> {
    let limit = if dc { 2047 * 8 } else { 1023 * 8 };
    if value.abs() > limit {
        return Err(Halt::Invalid);
    }
    i16::try_from(value).map_err(|_| Halt::Invalid)
}

/// Decode one block of the current scan into `block` (natural order).
fn decode_block(
    bits: &mut Bits<'_>,
    tables: &Tables<'_>,
    scan: &mut Scan,
    slot: usize,
    progressive: bool,
    block: &mut [i16; 64],
) -> Result<(), Halt> {
    if !progressive {
        decode_baseline(bits, tables, scan, slot, block)
    } else if scan.ss == 0 {
        decode_dc_progressive(bits, tables, scan, slot, block)
    } else if scan.ah == 0 {
        decode_ac_first(bits, tables, scan, block)
    } else {
        decode_ac_refine(bits, tables, scan, block)
    }
}

/// A sequential (baseline or extended) block: DC and every AC coefficient.
fn decode_baseline(
    bits: &mut Bits<'_>,
    tables: &Tables<'_>,
    scan: &mut Scan,
    slot: usize,
    block: &mut [i16; 64],
) -> Result<(), Halt> {
    let dc = tables.dc.ok_or(Halt::Invalid)?;
    let ac = tables.ac.ok_or(Halt::Invalid)?;
    let s = bits.decode(dc)?;
    if s > 11 {
        return Err(Halt::Invalid);
    }
    let pred = scan.pred.get_mut(slot).ok_or(Halt::Invalid)?;
    *pred += bits.extend(s)?;
    block[0] = clamp_coef(*pred, true)?;
    let mut k = 1usize;
    while k < 64 {
        let rs = bits.decode(ac)?;
        let (r, s) = (usize::from(rs >> 4), rs & 15);
        if s == 0 {
            if r == 15 {
                k += 16;
                continue;
            }
            break;
        }
        k += r;
        if k > 63 || s > 10 {
            return Err(Halt::Invalid);
        }
        *zz(block, k)? = clamp_coef(bits.extend(s)?, false)?;
        k += 1;
    }
    if k > 64 {
        return Err(Halt::Invalid);
    }
    Ok(())
}

/// A progressive DC scan: the first pass, or one refinement bit.
fn decode_dc_progressive(
    bits: &mut Bits<'_>,
    tables: &Tables<'_>,
    scan: &mut Scan,
    slot: usize,
    block: &mut [i16; 64],
) -> Result<(), Halt> {
    let al = scan.al;
    if scan.ah == 0 {
        let dc = tables.dc.ok_or(Halt::Invalid)?;
        let s = bits.decode(dc)?;
        if s > 11 {
            return Err(Halt::Invalid);
        }
        let pred = scan.pred.get_mut(slot).ok_or(Halt::Invalid)?;
        *pred += bits.extend(s)?;
        block[0] = clamp_coef(*pred << al, true)?;
    } else if bits.bit()? == 1 {
        block[0] |= 1 << al;
    }
    Ok(())
}

/// The first pass of a progressive AC band, with end-of-band runs.
fn decode_ac_first(
    bits: &mut Bits<'_>,
    tables: &Tables<'_>,
    scan: &mut Scan,
    block: &mut [i16; 64],
) -> Result<(), Halt> {
    let ac = tables.ac.ok_or(Halt::Invalid)?;
    let (ss, se) = (scan.ss, scan.se);
    let al = scan.al;
    if scan.eobrun > 0 {
        scan.eobrun -= 1;
        return Ok(());
    }
    let mut k = ss;
    while k <= se {
        let rs = bits.decode(ac)?;
        let (r, s) = (rs >> 4, rs & 15);
        if s == 0 {
            if r < 15 {
                scan.eobrun = (1u32 << r) - 1;
                if r > 0 {
                    scan.eobrun += bits.bits(r)?;
                }
                break;
            }
            k += 16;
            continue;
        }
        k += usize::from(r);
        if k > se || s > 10 {
            return Err(Halt::Invalid);
        }
        *zz(block, k)? = clamp_coef(bits.extend(s)? << al, false)?;
        k += 1;
    }
    Ok(())
}

/// AC refinement, as libjpeg's `decode_mcu_AC_refine`.
fn decode_ac_refine(
    bits: &mut Bits<'_>,
    tables: &Tables<'_>,
    scan: &mut Scan,
    block: &mut [i16; 64],
) -> Result<(), Halt> {
    let ac = tables.ac.ok_or(Halt::Invalid)?;
    let (ss, se) = (scan.ss, scan.se);
    let al = scan.al;
    let p1: i16 = 1 << al;
    let m1: i16 = -p1;
    let mut k = ss;
    let refine = |bits: &mut Bits<'_>, coef: &mut i16| -> Result<(), Halt> {
        if bits.bit()? == 1 && (*coef & p1) == 0 {
            *coef += if *coef >= 0 { p1 } else { m1 };
        }
        Ok(())
    };
    if scan.eobrun == 0 {
        while k <= se {
            let rs = bits.decode(ac)?;
            let (mut r, s) = (i32::from(rs >> 4), rs & 15);
            let mut value: i16 = 0;
            if s != 0 {
                if s != 1 {
                    return Err(Halt::Invalid);
                }
                value = if bits.bit()? == 1 { p1 } else { m1 };
            } else if r != 15 {
                scan.eobrun = 1u32 << r;
                if r > 0 {
                    scan.eobrun += bits.bits(u8::try_from(r).unwrap_or(0))?;
                }
                break;
            }
            while k <= se {
                let coef = zz(block, k)?;
                if *coef != 0 {
                    refine(bits, coef)?;
                } else {
                    r -= 1;
                    if r < 0 {
                        break;
                    }
                }
                k += 1;
            }
            if value != 0 {
                if k > se {
                    return Err(Halt::Invalid);
                }
                *zz(block, k)? = value;
            }
            k += 1;
        }
    }
    if scan.eobrun > 0 {
        while k <= se {
            let coef = zz(block, k)?;
            if *coef != 0 {
                refine(bits, coef)?;
            }
            k += 1;
        }
        scan.eobrun -= 1;
    }
    Ok(())
}

impl JpegDecoder {
    /// Decode MCUs from `data[*at..]` until the scan ends or the bytes run
    /// out. Returns `Ok(true)` when the scan is complete.
    fn decode_entropy(&mut self, data: &[u8], at: &mut usize) -> Result<bool, Halt> {
        let frame = self.s.frame.clone().ok_or(Halt::Invalid)?;
        loop {
            let Some(mut scan) = self.s.scan else {
                return Err(Halt::Invalid);
            };
            let mut bits = Bits {
                data,
                pos: *at,
                buf: self.s.bitbuf,
                cnt: self.s.bitcnt,
            };
            if scan.done == scan.total {
                bits.align()?;
                let first = *data.get(bits.pos).ok_or(Halt::NeedMore)?;
                let second = *data.get(bits.pos + 1).ok_or(Halt::NeedMore)?;
                if first != 0xFF || second == 0 || (0xD0..=0xD7).contains(&second) {
                    return Err(Halt::Invalid);
                }
                *at = bits.pos;
                self.s.scan = None;
                self.s.scans_done += 1;
                self.s.bitbuf = 0;
                self.s.bitcnt = 0;
                return Ok(true);
            }
            if scan.restart > 0 && scan.done > 0 && scan.done % scan.restart == 0 {
                bits.align()?;
                let mut pos = bits.pos;
                while *data.get(pos).ok_or(Halt::NeedMore)? == 0xFF
                    && *data.get(pos + 1).ok_or(Halt::NeedMore)? == 0xFF
                {
                    pos += 1;
                }
                let first = *data.get(pos).ok_or(Halt::NeedMore)?;
                let second = *data.get(pos + 1).ok_or(Halt::NeedMore)?;
                if first != 0xFF || second != 0xD0 + scan.next_rst {
                    return Err(Halt::Invalid);
                }
                bits.pos = pos + 2;
                scan.next_rst = (scan.next_rst + 1) & 7;
                scan.pred = [0; 4];
                scan.eobrun = 0;
                // A suspension below resumes before this marker, which is
                // then checked again: the restart is idempotent.
            }
            // Decode one MCU into scratch blocks; nothing is written to the
            // store until it is complete, so a suspension discards it.
            let mut placed: Vec<(usize, usize, usize, usize, [i16; 64])> = Vec::new();
            let positions = mcu_blocks(&frame, &scan);
            for (slot, comp_index, bx, by) in positions {
                let Some(comp) = frame.comps.get(comp_index) else {
                    return Err(Halt::Invalid);
                };
                let index = comp.base + by * comp.bw + bx;
                let mut block = [0i16; 64];
                block.copy_from_slice(self.block(index).get(..64).ok_or(Halt::Invalid)?);
                let (_, td, ta) = *scan.comps.get(slot).ok_or(Halt::Invalid)?;
                let tables = Tables {
                    dc: self.s.dc.get(td).and_then(Option::as_ref),
                    ac: self.s.ac.get(ta).and_then(Option::as_ref),
                };
                match decode_block(
                    &mut bits,
                    &tables,
                    &mut scan,
                    slot,
                    frame.progressive,
                    &mut block,
                ) {
                    Ok(()) => placed.push((comp_index, bx, by, index, block)),
                    Err(halt) => return Err(halt),
                }
            }
            scan.done += 1;
            for (comp_index, bx, by, index, block) in placed {
                let changed = self.block(index) != block.as_slice();
                self.write_block(index, &block);
                if changed {
                    self.score_block(comp_index, bx, by);
                }
            }
            self.s.scan = Some(scan);
            self.s.bitbuf = bits.buf;
            self.s.bitcnt = bits.cnt;
            *at = bits.pos;
        }
    }
}

/// Blocks of the next MCU: (scan slot, component, x, y).
fn mcu_blocks(frame: &Frame, scan: &Scan) -> Vec<(usize, usize, usize, usize)> {
    let mut out = Vec::new();
    if scan.ns == 1 {
        let index = scan.comps[0].0;
        if let Some(comp) = frame.comps.get(index) {
            let cw = comp.cw.max(1);
            out.push((0, index, scan.done % cw, scan.done / cw));
        }
        return out;
    }
    let mx = scan.done % frame.mcux.max(1);
    let my = scan.done / frame.mcux.max(1);
    for (slot, &(index, _, _)) in scan.comps.iter().take(scan.ns).enumerate() {
        if let Some(comp) = frame.comps.get(index) {
            for i in 0..comp.v {
                for j in 0..comp.h {
                    out.push((slot, index, mx * comp.h + j, my * comp.v + i));
                }
            }
        }
    }
    out
}

impl super::ClusterDecoder for JpegDecoder {
    type Snap = JpegSnap;

    fn snapshot(&self) -> JpegSnap {
        JpegSnap {
            small: self.s.clone(),
            mark: self.log_base + self.log.len(),
        }
    }

    fn restore(&mut self, snap: &JpegSnap) {
        self.undo_to(snap.mark);
        self.s = snap.small.clone();
    }

    fn forget_before(&mut self, snap: &JpegSnap) {
        let drop = snap.mark.saturating_sub(self.log_base).min(self.log.len());
        if drop > 0 {
            self.log.drain(..drop);
            self.log_base += drop;
        }
    }

    fn commit(&mut self) {
        let trial = self.s.trial;
        let slots = trial
            .raw
            .iter()
            .zip(trial.rawn)
            .zip(self.s.mean.iter_mut().zip(self.s.seen.iter_mut()));
        for ((&raw, rawn), (avg, seen)) in slots {
            if rawn > 0 {
                let mean = raw / f64::from(rawn);
                *avg = if *seen {
                    (1.0 - EMA) * *avg + EMA * mean
                } else {
                    mean
                };
                *seen = true;
            }
        }
        self.s.trial = Trial::default();
    }

    fn held_bytes(&self) -> u64 {
        JpegDecoder::held_bytes(self)
    }

    fn snap_bytes(snap: &JpegSnap) -> u64 {
        (std::mem::size_of::<JpegSnap>() as u64).saturating_add(snap.small.heap_bytes())
    }

    fn feed(&mut self, bytes: &[u8]) -> Step {
        self.generation = self.generation.wrapping_add(1);
        self.s.trial = Trial::default();
        let mut data = std::mem::take(&mut self.s.pending);
        let carried = data.len();
        data.extend_from_slice(bytes);
        let mut at = 0usize;
        loop {
            match self.s.phase {
                Phase::Soi => {
                    let Some(head) = data.get(at..at + 2) else {
                        break;
                    };
                    if head != [0xFF, 0xD8] {
                        return Step::Invalid;
                    }
                    at += 2;
                    self.s.phase = Phase::Markers;
                }
                Phase::Markers => {
                    let (Some(&first), Some(&marker)) = (data.get(at), data.get(at + 1)) else {
                        break;
                    };
                    if first != 0xFF {
                        return Step::Invalid;
                    }
                    if marker == 0xFF {
                        at += 1;
                        continue;
                    }
                    if marker == 0xD9 {
                        if self.s.scans_done == 0 {
                            return Step::Invalid;
                        }
                        let end = at + 2;
                        return Step::End {
                            used: end.saturating_sub(carried).max(1),
                            score: self.score(),
                        };
                    }
                    if matches!(marker, 0x00 | 0x01 | 0xD0..=0xD8) {
                        return Step::Invalid;
                    }
                    let Some(len) = be16(&data, at + 2) else {
                        break;
                    };
                    if len < 2 {
                        return Step::Invalid;
                    }
                    let Some(body) = data.get(at + 4..at + 2 + len) else {
                        break;
                    };
                    let body = body.to_vec();
                    if self.handle_segment(marker, &body).is_err() {
                        return Step::Invalid;
                    }
                    at += 2 + len;
                    if marker == 0xDA {
                        self.s.phase = Phase::Entropy;
                    }
                }
                Phase::Entropy => match self.decode_entropy(&data, &mut at) {
                    Ok(_) => self.s.phase = Phase::Markers,
                    Err(Halt::NeedMore) => break,
                    Err(Halt::Invalid) => return Step::Invalid,
                },
            }
        }
        self.s.pending = data.get(at..).unwrap_or(&[]).to_vec();
        if self.s.pending.len() > MAX_PENDING {
            return Step::Invalid;
        }
        Step::More(self.score())
    }
}

impl JpegDecoder {
    fn score(&self) -> Score {
        Score {
            sum: self.s.trial.sum,
            n: self.s.trial.n,
            proof: false,
        }
    }
}
