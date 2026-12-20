//! Validated PNG/JPEG crop repair for `--repair` (external harness H-04).
//!
//! A cut through the payload cannot be repaired by appending a footer: a
//! decoder would fill the missing pixels with invented data.  For non-interlaced
//! PNG and baseline sequential JPEG this module rebuilds a *shorter* file that
//! contains only complete scanlines / MCU rows.  Every emitted pixel is a pixel
//! of the original prefix; the caller still requires a deep decode proof before
//! the rebuilt bytes are written.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::ValidationLimits;
use crc32fast::Hasher;
use flate2::{
    write::ZlibEncoder, Compression, Decompress, FlushDecompress, Status as InflateStatus,
};
use std::collections::HashMap;
use std::io::Write;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const PNG_INFLATE_BUFFER: usize = 64 * 1024;
const MAX_PNG_CHUNK_BYTES: usize = 64 * 1024 * 1024;
const MAX_JPEG_DHT_TABLES: usize = 32;
const MAX_JPEG_MCUS: usize = 8_000_000;

/// A PNG or JPEG crop repair: recovered row count, header row count and the
/// complete rebuilt output.
#[derive(Debug)]
pub(crate) struct CroppedRepair {
    pub output: Vec<u8>,
    pub recovered_rows: u32,
    pub total_rows: u32,
}

fn range(data: &[u8], start: usize, end: usize) -> Option<&[u8]> {
    if end < start {
        return None;
    }
    data.get(start..end)
}

fn u16be(data: &[u8], at: usize) -> Option<u16> {
    let bytes = range(data, at, at.checked_add(2)?)?;
    Some(u16::from_be_bytes([*bytes.first()?, *bytes.get(1)?]))
}

fn u32be(data: &[u8], at: usize) -> Option<u32> {
    let bytes = range(data, at, at.checked_add(4)?)?;
    Some(u32::from_be_bytes([
        *bytes.first()?,
        *bytes.get(1)?,
        *bytes.get(2)?,
        *bytes.get(3)?,
    ]))
}

fn reserve(out: &mut Vec<u8>, additional: usize) -> Result<(), String> {
    let needed = out
        .len()
        .checked_add(additional)
        .ok_or_else(|| "repaired image length is not addressable".to_string())?;
    out.try_reserve_exact(needed.saturating_sub(out.len()))
        .map_err(|_| "cannot reserve repaired image memory".to_string())
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) -> Result<(), String> {
    let len = u32::try_from(body.len()).map_err(|_| "PNG repair chunk is too large".to_string())?;
    let total = body
        .len()
        .checked_add(12)
        .ok_or_else(|| "PNG repair chunk length overflow".to_string())?;
    reserve(out, total)?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let mut crc = Hasher::new();
    crc.update(kind);
    crc.update(body);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
    Ok(())
}

struct PngRepairLayout {
    width: u32,
    height: u32,
    depth: u8,
    colour: u8,
    interlace: u8,
    before_idat: Vec<Vec<u8>>,
    idat: Vec<u8>,
    rowbytes: usize,
    expected: u64,
}

/// Read the PNG header chunks and derive the bounded decode geometry.
fn parse_png_repair(data: &[u8], limits: ValidationLimits) -> Result<PngRepairLayout, String> {
    if !data.starts_with(PNG_SIGNATURE) {
        return Err("not a PNG".into());
    }
    let mut pos = PNG_SIGNATURE.len();
    let mut ihdr: Option<(u32, u32, u8, u8, u8)> = None;
    let mut before_idat: Vec<Vec<u8>> = Vec::new();
    let mut idat = Vec::new();
    while pos
        .checked_add(8)
        .ok_or_else(|| "invalid repair structure".to_string())?
        <= data.len()
    {
        let declared = usize::try_from(
            u32be(data, pos).ok_or_else(|| "invalid repair structure".to_string())?,
        )
        .map_err(|_| "PNG chunk length is not addressable".to_string())?;
        if declared > MAX_PNG_CHUNK_BYTES {
            return Err("PNG chunk exceeds the repair size limit".into());
        }
        let kind_at = pos
            .checked_add(4)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let body_at = pos
            .checked_add(8)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let body_end = body_at
            .checked_add(declared)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let chunk_end = body_end
            .checked_add(4)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let kind = range(data, kind_at, body_at)
            .ok_or_else(|| "PNG chunk type is truncated".to_string())?;
        let body = range(data, body_at, body_end.min(data.len()))
            .ok_or_else(|| "PNG chunk body is truncated".to_string())?;
        let complete = chunk_end <= data.len();

        if kind == b"IHDR" {
            if !complete {
                return Err("PNG IHDR is cut".into());
            }
            let width = u32be(body, 0).ok_or_else(|| "invalid repair structure".to_string())?;
            let height = u32be(body, 4).ok_or_else(|| "invalid repair structure".to_string())?;
            let depth = *body
                .get(8)
                .ok_or_else(|| "invalid repair structure".to_string())?;
            let colour = *body
                .get(9)
                .ok_or_else(|| "invalid repair structure".to_string())?;
            let interlace = *body
                .get(12)
                .ok_or_else(|| "invalid repair structure".to_string())?;
            if interlace != 0 {
                return Err("interlaced PNG is not repairable".into());
            }
            ihdr = Some((width, height, depth, colour, interlace));
        } else if kind == b"IDAT" {
            idat.try_reserve_exact(body.len())
                .map_err(|_| "cannot reserve PNG IDAT repair memory".to_string())?;
            idat.extend_from_slice(body);
            if idat.len() as u64 > limits.max_validator_memory {
                return Err("PNG IDAT exceeds the validator budget".into());
            }
        } else if kind == b"IEND" {
            break;
        } else if idat.is_empty() && complete {
            before_idat.push(
                range(data, pos, chunk_end)
                    .ok_or_else(|| "PNG ancillary chunk is truncated".to_string())?
                    .to_vec(),
            );
        }
        if !complete {
            break;
        }
        pos = chunk_end;
    }
    let (width, height, depth, colour, interlace) =
        ihdr.ok_or_else(|| "no PNG IHDR in the readable prefix".to_string())?;
    let channels = match colour {
        0 => 1u64,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return Err("unsupported PNG colour type".into()),
    };
    let pixels = u64::from(width)
        .checked_mul(channels)
        .and_then(|v| v.checked_mul(u64::from(depth)))
        .ok_or_else(|| "PNG row size overflow".to_string())?;
    let rowbytes = usize::try_from(
        pixels
            .checked_add(7)
            .ok_or_else(|| "invalid repair structure".to_string())?
            / 8,
    )
    .map_err(|_| "PNG row size is not addressable".to_string())?
    .checked_add(1)
    .ok_or_else(|| "PNG row size overflow".to_string())?;
    let expected = (rowbytes as u64)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "PNG image size overflow".to_string())?;
    if expected > limits.max_validator_memory {
        return Err("PNG repair exceeds the decode-validation budget".into());
    }
    Ok(PngRepairLayout {
        width,
        height,
        depth,
        colour,
        interlace,
        before_idat,
        idat,
        rowbytes,
        expected,
    })
}

/// Inflate at most the declared image size; a cut prefix yields fewer rows.
fn inflate_png_prefix(idat: &[u8], expected: u64) -> Result<Vec<u8>, String> {
    let expected = usize::try_from(expected).unwrap_or(usize::MAX);
    let mut raw = Vec::new();
    raw.try_reserve_exact(expected)
        .map_err(|_| "cannot reserve PNG repair memory".to_string())?;
    let mut inflater = Decompress::new(true);
    let mut scratch = vec![0u8; PNG_INFLATE_BUFFER];
    let mut input: &[u8] = idat;
    loop {
        let remaining = expected.saturating_sub(raw.len());
        if remaining == 0 {
            break;
        }
        let before_in = inflater.total_in();
        let before_out = inflater.total_out();
        let status = inflater
            .decompress(input, &mut scratch, FlushDecompress::None)
            .map_err(|e| format!("PNG IDAT inflate failed: {e}"))?;
        let consumed =
            usize::try_from(inflater.total_in().saturating_sub(before_in)).unwrap_or(usize::MAX);
        let written =
            usize::try_from(inflater.total_out().saturating_sub(before_out)).unwrap_or(usize::MAX);
        let produced = range(&scratch, 0, written.min(remaining))
            .ok_or_else(|| "PNG inflate produced an invalid span".to_string())?;
        raw.try_reserve_exact(produced.len())
            .map_err(|_| "cannot reserve PNG repair memory".to_string())?;
        raw.extend_from_slice(produced);
        if raw.len() >= expected
            || status == InflateStatus::StreamEnd
            || (consumed == 0 && written == 0)
        {
            break;
        }
        input = input.get(consumed..).unwrap_or(&[]);
    }
    Ok(raw)
}

/// Rebuild a shorter PNG whose IHDR declares only the complete rows retained.
fn build_png_repair(
    layout: &PngRepairLayout,
    raw_prefix: &[u8],
    rows: usize,
    limits: ValidationLimits,
) -> Result<CroppedRepair, String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(raw_prefix)
        .map_err(|e| format!("PNG repair re-deflate failed: {e}"))?;
    let compressed = encoder
        .finish()
        .map_err(|e| format!("PNG repair re-deflate failed: {e}"))?;

    let mut out = Vec::new();
    reserve(&mut out, PNG_SIGNATURE.len())?;
    out.extend_from_slice(PNG_SIGNATURE);
    let mut repaired_ihdr = Vec::with_capacity(13);
    repaired_ihdr.extend_from_slice(&layout.width.to_be_bytes());
    repaired_ihdr.extend_from_slice(&(rows as u32).to_be_bytes());
    repaired_ihdr.extend_from_slice(&[layout.depth, layout.colour, 0, 0, layout.interlace]);
    png_chunk(&mut out, b"IHDR", &repaired_ihdr)?;
    for chunk in &layout.before_idat {
        reserve(&mut out, chunk.len())?;
        out.extend_from_slice(chunk);
    }
    png_chunk(&mut out, b"IDAT", &compressed)?;
    png_chunk(&mut out, b"IEND", &[])?;
    if out.len() as u64 > limits.max_validator_memory {
        return Err("repaired PNG exceeds the validator budget".into());
    }
    Ok(CroppedRepair {
        output: out,
        recovered_rows: rows as u32,
        total_rows: layout.height,
    })
}

/// Crop a non-interlaced PNG to the scanlines present in the carved prefix.
pub(crate) fn crop_png(data: &[u8], limits: ValidationLimits) -> Result<CroppedRepair, String> {
    let layout = parse_png_repair(data, limits)?;
    let raw = inflate_png_prefix(&layout.idat, layout.expected)?;
    let complete_rows = raw
        .len()
        .checked_div(layout.rowbytes)
        .ok_or_else(|| "PNG row size is zero".to_string())?;
    let rows = complete_rows.min(layout.height as usize);
    if rows == 0 {
        return Err("no complete PNG scanline in the carved prefix".into());
    }
    let keep = rows
        .checked_mul(layout.rowbytes)
        .ok_or_else(|| "PNG repaired size overflow".to_string())?;
    let raw_prefix =
        range(&raw, 0, keep).ok_or_else(|| "PNG decoded rows are short".to_string())?;
    build_png_repair(&layout, raw_prefix, rows, limits)
}

struct BitReader<'a> {
    bytes: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit: 0 }
    }

    /// D-262: `bytes` holds the bits packed, most significant first.
    fn read_bit(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.bit / 8)?;
        let bit = (byte >> (7 - (self.bit % 8) as u32)) & 1;
        self.bit = self.bit.checked_add(1)?;
        Some(bit)
    }

    fn skip(&mut self, count: u8) -> Option<()> {
        let end = self.bit.checked_add(count as usize)?;
        if end > self.bytes.len().checked_mul(8)? {
            return None;
        }
        self.bit = end;
        Some(())
    }
}

type HuffmanTable = HashMap<(u8, u16), u8>;

fn decode_symbol(bits: &mut BitReader<'_>, table: &HuffmanTable) -> Option<u8> {
    let mut code = 0u16;
    for length in 1u8..=16 {
        let bit = u16::from(bits.read_bit()?);
        code = code.checked_shl(1)?.checked_add(bit)?;
        if let Some(symbol) = table.get(&(length, code)) {
            return Some(*symbol);
        }
    }
    None
}

fn parse_dht(body: &[u8], tables: &mut Vec<Option<HuffmanTable>>) -> Option<()> {
    let mut pos = 0usize;
    while pos < body.len() {
        let selector = *body.get(pos)? as usize;
        if selector >= MAX_JPEG_DHT_TABLES {
            return None;
        }
        let counts = range(body, pos.checked_add(1)?, pos.checked_add(17)?)?;
        let total = counts
            .iter()
            .try_fold(0usize, |sum, count| sum.checked_add(*count as usize))?;
        let symbols = range(
            body,
            pos.checked_add(17)?,
            pos.checked_add(17)?.checked_add(total)?,
        )?;
        let mut table = HuffmanTable::new();
        let mut code = 0u16;
        let mut symbol_pos = 0usize;
        for (index, count) in counts.iter().enumerate() {
            let length = (index as u8).checked_add(1)?;
            for _ in 0..*count {
                let symbol = *symbols.get(symbol_pos)?;
                symbol_pos = symbol_pos.checked_add(1)?;
                table.insert((length, code), symbol);
                code = code.checked_add(1)?;
            }
            code = code.checked_shl(1)?;
        }
        while tables.len() <= selector {
            tables.push(None);
        }
        *tables.get_mut(selector)? = Some(table);
        pos = pos.checked_add(17)?.checked_add(total)?;
    }
    Some(())
}

struct JpegMarkerScan {
    pos: usize,
    sof_pos: usize,
    sof_body: Vec<u8>,
    sos_body: Vec<u8>,
    tables: Vec<Option<HuffmanTable>>,
}

struct JpegSofInfo {
    width: u32,
    height: u32,
    components: usize,
    sampling: HashMap<u8, (u32, u32)>,
}

struct JpegFrameLayout {
    height: u32,
    sampling: HashMap<u8, (u32, u32)>,
    scan: Vec<(u8, usize, usize)>,
    mcux: u32,
    mcuy: u32,
}

struct JpegFinishSpec<'a> {
    data: &'a [u8],
    pos: usize,
    sof_pos: usize,
    layout: &'a JpegFrameLayout,
    trimmed: &'a [u8],
    rows: usize,
    limits: ValidationLimits,
}

/// Walk the readable JPEG marker segments up to the start of entropy data.
fn scan_jpeg_repair_markers(data: &[u8]) -> Result<JpegMarkerScan, String> {
    let mut pos = 2usize;
    let mut tables: Vec<Option<HuffmanTable>> = Vec::new();
    let mut sof: Option<(usize, Vec<u8>)> = None;
    let mut sos: Option<Vec<u8>> = None;
    while pos
        .checked_add(4)
        .ok_or_else(|| "invalid repair structure".to_string())?
        <= data.len()
        && data.get(pos) == Some(&0xFF)
    {
        let marker = *data
            .get(
                pos.checked_add(1)
                    .ok_or_else(|| "invalid repair structure".to_string())?,
            )
            .ok_or_else(|| "JPEG marker is truncated".to_string())?;
        let length = u16be(
            data,
            pos.checked_add(2)
                .ok_or_else(|| "invalid repair structure".to_string())?,
        )
        .ok_or_else(|| "invalid repair structure".to_string())? as usize;
        if length < 2 {
            return Err("JPEG segment length is invalid".into());
        }
        let body_at = pos
            .checked_add(4)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let body_end = body_at
            .checked_add(
                length
                    .checked_sub(2)
                    .ok_or_else(|| "invalid repair structure".to_string())?,
            )
            .ok_or_else(|| "JPEG segment length overflow".to_string())?;
        if body_end > data.len() {
            break;
        }
        let body = range(data, body_at, body_end)
            .ok_or_else(|| "JPEG segment body is truncated".to_string())?;
        match marker {
            0xC0 => sof = Some((pos, body.to_vec())),
            0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF => {
                return Err("non-baseline JPEG is not repairable".into())
            }
            0xDD => return Err("JPEG restart intervals are not repairable".into()),
            0xC4 => {
                parse_dht(body, &mut tables)
                    .ok_or_else(|| "JPEG Huffman table is malformed".to_string())?;
            }
            0xDA => {
                sos = Some(body.to_vec());
                pos = pos
                    .checked_add(length)
                    .ok_or_else(|| "invalid repair structure".to_string())?
                    .checked_add(2)
                    .ok_or_else(|| "invalid repair structure".to_string())?;
                break;
            }
            _ => {}
        }
        pos = pos
            .checked_add(length)
            .ok_or_else(|| "invalid repair structure".to_string())?
            .checked_add(2)
            .ok_or_else(|| "invalid repair structure".to_string())?;
    }
    let (sof_pos, sof_body) =
        sof.ok_or_else(|| "no baseline SOF in the readable JPEG prefix".to_string())?;
    let sos_body = sos.ok_or_else(|| "no SOS in the readable JPEG prefix".to_string())?;
    Ok(JpegMarkerScan {
        pos,
        sof_pos,
        sof_body,
        sos_body,
        tables,
    })
}

fn parse_jpeg_sof(sof_body: &[u8]) -> Result<JpegSofInfo, String> {
    let height =
        u32::from(u16be(sof_body, 1).ok_or_else(|| "invalid repair structure".to_string())?);
    let width =
        u32::from(u16be(sof_body, 3).ok_or_else(|| "invalid repair structure".to_string())?);
    let components = *sof_body
        .get(5)
        .ok_or_else(|| "JPEG SOF component count is missing".to_string())?
        as usize;
    if components == 0 {
        return Err("JPEG SOF has no components".into());
    }
    let comp_end = 6usize
        .checked_add(
            components
                .checked_mul(3)
                .ok_or_else(|| "invalid repair structure".to_string())?,
        )
        .ok_or_else(|| "JPEG SOF component table overflow".to_string())?;
    if sof_body.len() < comp_end {
        return Err("JPEG SOF component table is truncated".into());
    }
    let mut sampling = HashMap::new();
    for index in 0..components {
        let at = 6usize
            .checked_add(
                index
                    .checked_mul(3)
                    .ok_or_else(|| "invalid repair structure".to_string())?,
            )
            .ok_or_else(|| "JPEG component index overflow".to_string())?;
        let id = *sof_body
            .get(at)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let hv = *sof_body
            .get(
                at.checked_add(1)
                    .ok_or_else(|| "invalid repair structure".to_string())?,
            )
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let h = u32::from(
            hv.checked_shr(4)
                .ok_or_else(|| "invalid repair structure".to_string())?,
        );
        let v = u32::from(hv & 0x0F);
        if h == 0 || v == 0 {
            return Err("JPEG component sampling is invalid".into());
        }
        sampling.insert(id, (h, v));
    }
    Ok(JpegSofInfo {
        width,
        height,
        components,
        sampling,
    })
}

fn parse_jpeg_scan(sos_body: &[u8], components: usize) -> Result<Vec<(u8, usize, usize)>, String> {
    let scan_count = *sos_body
        .first()
        .ok_or_else(|| "invalid repair structure".to_string())? as usize;
    let scan_end = 1usize
        .checked_add(
            scan_count
                .checked_mul(2)
                .ok_or_else(|| "invalid repair structure".to_string())?,
        )
        .and_then(|v| v.checked_add(3))
        .ok_or_else(|| "JPEG SOS length overflow".to_string())?;
    if sos_body.len() < scan_end {
        return Err("JPEG SOS component table is truncated".into());
    }
    let mut scan = Vec::with_capacity(scan_count);
    for index in 0..scan_count {
        let at = 1usize
            .checked_add(
                index
                    .checked_mul(2)
                    .ok_or_else(|| "invalid repair structure".to_string())?,
            )
            .ok_or_else(|| "JPEG scan index overflow".to_string())?;
        let id = *sos_body
            .get(at)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let hv = *sos_body
            .get(
                at.checked_add(1)
                    .ok_or_else(|| "invalid repair structure".to_string())?,
            )
            .ok_or_else(|| "invalid repair structure".to_string())?;
        scan.push((
            id,
            hv.checked_shr(4)
                .ok_or_else(|| "invalid repair structure".to_string())? as usize,
            (hv & 0x0F) as usize,
        ));
    }
    if scan.len() != components {
        return Err("non-interleaved JPEG scan is not repairable".into());
    }
    Ok(scan)
}

fn jpeg_mcu_geometry(
    width: u32,
    height: u32,
    sampling: &HashMap<u8, (u32, u32)>,
    scan: &[(u8, usize, usize)],
) -> Result<(u32, u32), String> {
    let mut hmax = 0u32;
    let mut vmax = 0u32;
    for &(h, v) in sampling.values() {
        hmax = hmax.max(h);
        vmax = vmax.max(v);
    }
    if hmax == 0 || vmax == 0 {
        return Err("JPEG sampling maximum is invalid".into());
    }
    let mcux = width
        .checked_add(
            8u32.checked_mul(hmax)
                .ok_or_else(|| "invalid repair structure".to_string())?
                .checked_sub(1)
                .ok_or_else(|| "invalid repair structure".to_string())?,
        )
        .and_then(|v| v.checked_div(8u32.checked_mul(hmax)?))
        .ok_or_else(|| "JPEG MCU width overflow".to_string())?;
    let mcuy = height
        .checked_add(
            8u32.checked_mul(vmax)
                .ok_or_else(|| "invalid repair structure".to_string())?
                .checked_sub(1)
                .ok_or_else(|| "invalid repair structure".to_string())?,
        )
        .and_then(|v| v.checked_div(8u32.checked_mul(vmax)?))
        .ok_or_else(|| "JPEG MCU height overflow".to_string())?;
    let mcu_count = (mcux as usize)
        .checked_mul(mcuy as usize)
        .and_then(|v| v.checked_mul(scan.len()))
        .ok_or_else(|| "JPEG MCU count overflow".to_string())?;
    if mcu_count > MAX_JPEG_MCUS {
        return Err("JPEG repair MCU count exceeds the limit".into());
    }
    Ok((mcux, mcuy))
}

fn parse_jpeg_frame(markers: &JpegMarkerScan) -> Result<JpegFrameLayout, String> {
    let sof = parse_jpeg_sof(&markers.sof_body)?;
    let scan = parse_jpeg_scan(&markers.sos_body, sof.components)?;
    let (mcux, mcuy) = jpeg_mcu_geometry(sof.width, sof.height, &sof.sampling, &scan)?;
    Ok(JpegFrameLayout {
        height: sof.height,
        sampling: sof.sampling,
        scan,
        mcux,
        mcuy,
    })
}

/// The next entropy byte at `at`: the byte and where the one after it starts
/// (`FF 00` is one stuffed `FF`), or `None` at a marker or the end.
fn next_entropy_byte(data: &[u8], at: usize) -> Option<(u8, usize)> {
    let byte = *data.get(at)?;
    if byte == 0xFF {
        (data.get(at.checked_add(1)?) == Some(&0)).then_some((byte, at.checked_add(2)?))
    } else {
        Some((byte, at.checked_add(1)?))
    }
}

/// D-262: un-stuff the entropy stream into packed bytes, one byte per input
/// byte at most, charged against `max_bytes`. The byte that owns bit `i` is
/// byte `i / 8`, so no per-bit map is kept; [`trim_jpeg_entropy`] walks the
/// input again to find where that byte ended.
fn unstuff_jpeg_entropy(data: &[u8], pos: usize, max_bytes: u64) -> Result<Vec<u8>, String> {
    let room = data.len().saturating_sub(pos);
    if room as u64 > max_bytes {
        return Err("JPEG entropy data exceeds the validator memory limit".into());
    }
    let mut entropy = Vec::new();
    entropy
        .try_reserve_exact(room)
        .map_err(|_| "cannot reserve JPEG repair memory".to_string())?;
    let mut at = pos;
    while let Some((byte, next)) = next_entropy_byte(data, at) {
        entropy.push(byte);
        at = next;
    }
    if entropy.is_empty() {
        return Err("no JPEG entropy data in the carved prefix".into());
    }
    Ok(entropy)
}

fn decode_jpeg_mcu_rows(
    entropy: &[u8],
    layout: &JpegFrameLayout,
    tables: &[Option<HuffmanTable>],
) -> Result<(usize, usize), String> {
    let mut bits = BitReader::new(entropy);
    let mut rows = 0usize;
    let mut end_bit = 0usize;
    'mcus: for _ in 0..layout.mcuy {
        for _ in 0..layout.mcux {
            for (component, dc, ac) in &layout.scan {
                let (h, v) = *layout
                    .sampling
                    .get(component)
                    .ok_or_else(|| "JPEG scan references an unknown component".to_string())?;
                for _ in 0..h
                    .checked_mul(v)
                    .ok_or_else(|| "invalid repair structure".to_string())?
                {
                    let dc_table = tables
                        .get(*dc)
                        .and_then(Option::as_ref)
                        .ok_or_else(|| "JPEG DC table is missing".to_string())?;
                    let size = decode_symbol(&mut bits, dc_table)
                        .ok_or_else(|| "JPEG entropy data ends before a DC symbol".to_string())?;
                    if size > 0 && bits.skip(size).is_none() {
                        break 'mcus;
                    }
                    let ac_table = tables
                        .get(
                            ac.checked_add(16)
                                .ok_or_else(|| "invalid repair structure".to_string())?,
                        )
                        .and_then(Option::as_ref)
                        .ok_or_else(|| "JPEG AC table is missing".to_string())?;
                    let mut k = 1usize;
                    while k < 64 {
                        let Some(symbol) = decode_symbol(&mut bits, ac_table) else {
                            break 'mcus;
                        };
                        let run = symbol
                            .checked_shr(4)
                            .ok_or_else(|| "invalid repair structure".to_string())?;
                        let extra = symbol & 0x0F;
                        if extra == 0 {
                            if run == 15 {
                                k = k
                                    .checked_add(16)
                                    .ok_or_else(|| "invalid repair structure".to_string())?;
                                continue;
                            }
                            break;
                        }
                        if bits.skip(extra).is_none() {
                            break 'mcus;
                        }
                        k = k
                            .checked_add(run as usize)
                            .ok_or_else(|| "invalid repair structure".to_string())?
                            .checked_add(1)
                            .ok_or_else(|| "invalid repair structure".to_string())?;
                    }
                }
            }
        }
        rows = rows
            .checked_add(1)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        end_bit = bits.bit;
    }
    if rows == 0 || end_bit == 0 {
        return Err("no complete JPEG MCU row in the carved prefix".into());
    }
    Ok((rows, end_bit))
}

fn trim_jpeg_entropy(data: &[u8], pos: usize, end_bit: usize) -> Result<Vec<u8>, String> {
    let owner = end_bit
        .checked_sub(1)
        .ok_or_else(|| "invalid repair structure".to_string())?
        / 8;
    let block_start = owner
        .checked_mul(8)
        .ok_or_else(|| "invalid repair structure".to_string())?;
    let used = end_bit
        .checked_sub(block_start)
        .ok_or_else(|| "JPEG decoded bit map is inconsistent".to_string())?;
    let mut ent_end = pos;
    for _ in 0..=owner {
        let (_, next) =
            next_entropy_byte(data, ent_end).ok_or_else(|| "JPEG byte map is short".to_string())?;
        ent_end = next;
    }
    let mut trimmed = range(data, pos, ent_end)
        .ok_or_else(|| "JPEG entropy span is invalid".to_string())?
        .to_vec();
    if used < 8 && !trimmed.ends_with(&[0xFF, 0]) {
        let last = trimmed
            .len()
            .checked_sub(1)
            .ok_or_else(|| "invalid repair structure".to_string())?;
        let byte = trimmed
            .get_mut(last)
            .ok_or_else(|| "JPEG entropy data is empty".to_string())?;
        *byte |= (1u16
            .checked_shl((8 - used) as u32)
            .ok_or_else(|| "invalid repair structure".to_string())?
            - 1) as u8;
        if *byte == 0xFF {
            trimmed.push(0);
        }
    }
    Ok(trimmed)
}

fn finish_jpeg_repair(spec: &JpegFinishSpec<'_>) -> Result<CroppedRepair, String> {
    let mut out = range(spec.data, 0, spec.pos)
        .ok_or_else(|| "JPEG header is short".to_string())?
        .to_vec();
    let height_at = spec
        .sof_pos
        .checked_add(5)
        .ok_or_else(|| "invalid repair structure".to_string())?;
    let height_end = height_at
        .checked_add(2)
        .ok_or_else(|| "JPEG SOF height offset overflow".to_string())?;
    let height_bytes = out
        .get_mut(height_at..height_end)
        .ok_or_else(|| "JPEG SOF height is outside the header".to_string())?;
    let vmax = spec
        .layout
        .sampling
        .values()
        .map(|&(_, v)| v)
        .max()
        .ok_or_else(|| "JPEG sampling maximum is invalid".to_string())?;
    let repaired_height = (spec.rows as u32)
        .checked_mul(vmax)
        .ok_or_else(|| "invalid repair structure".to_string())?
        .checked_mul(8)
        .ok_or_else(|| "invalid repair structure".to_string())?
        .min(spec.layout.height);
    let repaired_height = u16::try_from(repaired_height)
        .map_err(|_| "JPEG repaired height exceeds the SOF field".to_string())?;
    height_bytes.copy_from_slice(&repaired_height.to_be_bytes());

    reserve(
        &mut out,
        spec.trimmed
            .len()
            .checked_add(2)
            .ok_or_else(|| "invalid repair structure".to_string())?,
    )?;
    out.extend_from_slice(spec.trimmed);
    out.extend_from_slice(&[0xFF, 0xD9]);
    if out.len() as u64 > spec.limits.max_validator_memory {
        return Err("repaired JPEG exceeds the validator budget".into());
    }
    Ok(CroppedRepair {
        output: out,
        recovered_rows: spec.rows as u32,
        total_rows: spec.layout.mcuy,
    })
}

/// Crop baseline sequential JPEG entropy data to complete MCU rows.
pub(crate) fn crop_jpeg(data: &[u8], limits: ValidationLimits) -> Result<CroppedRepair, String> {
    let markers = scan_jpeg_repair_markers(data)?;
    let layout = parse_jpeg_frame(&markers)?;
    let entropy = unstuff_jpeg_entropy(data, markers.pos, limits.max_validator_memory)?;
    let (rows, end_bit) = decode_jpeg_mcu_rows(&entropy, &layout, &markers.tables)?;
    drop(entropy);
    let trimmed = trim_jpeg_entropy(data, markers.pos, end_bit)?;
    finish_jpeg_repair(&JpegFinishSpec {
        data,
        pos: markers.pos,
        sof_pos: markers.sof_pos,
        layout: &layout,
        trimmed: &trimmed,
        rows,
        limits,
    })
}

#[cfg(test)]
// Test fixtures use fixed slices and expect valid layouts; the production
// repair path above remains subject to the deny list.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn png_prefix_never_exceeds_the_declared_size() {
        // A 16x16 greyscale image declares 272 raw bytes (16 rows of a filter
        // byte plus 16 pixels). A hostile IDAT can inflate to 64 MiB with a
        // high compression ratio; the prefix used for a crop must stop at the
        // declared size instead of accumulating `expected` bytes per 64 KiB
        // inflate step.
        const EXPECTED: u64 = 16 * 17;
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        let zeros = vec![0u8; 1024 * 1024];
        for _ in 0..64 {
            encoder.write_all(&zeros).unwrap();
        }
        let idat = encoder.finish().unwrap();
        let raw = inflate_png_prefix(&idat, EXPECTED).unwrap();
        assert!(
            raw.len() as u64 <= EXPECTED + PNG_INFLATE_BUFFER as u64,
            "inflated {} bytes for a {EXPECTED}-byte image",
            raw.len()
        );
    }
}
