#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! Thumbnails for the HTML report: decode a recovered JPEG or PNG, shrink it
//! with a box filter and re-encode it as a tiny PNG that can be embedded as a
//! `data:` URI.
//!
//! The input is whatever a carver found, so decoding is bounded in both memory
//! and work: pixel counts are capped before anything is allocated, PNG
//! inflation stops at the size the header promises, and a damaged image
//! decodes as far as it goes instead of failing outright (a recovered half
//! picture is still worth a preview).

use crate::signatures::FileType;
use std::io::{Cursor, Read, Write};

/// Most pixels a JPEG may declare before it is not decoded for a preview.
const MAX_JPEG_PIXELS: u64 = 100_000_000;
/// Most pixels a PNG may declare (it is inflated in full before shrinking).
const MAX_PNG_PIXELS: u64 = 16_000_000;
/// D-135 (review bug 3): default bound on the memory one preview decode may
/// use; the CLI passes the smaller of `--max-validator-memory` and
/// `--max-memory`.
pub const DEFAULT_PREVIEW_MEMORY: u64 = crate::signatures::DEFAULT_MAX_VALIDATOR_MEMORY;
/// A Huffman-coded 8x8 block needs at least two entropy bits, so one byte of
/// a JPEG can justify at most 256 samples; twice that is the most a preview
/// accepts (the same bound as `--validate decode`).
const JPEG_SAMPLES_PER_BYTE: u64 = 512;
/// A PNG whose inflated scanlines and RGB copy fit in this many bytes is
/// previewed whatever its compression ratio ...
const PNG_SMALL_DECODE: u64 = 32 * 1024 * 1024;
/// ... a larger one only when that memory is at most this many times its
/// compressed `IDAT` length (a deflate bomb reaches about 1,000).
const PNG_MAX_INFLATE_RATIO: u64 = 64;
/// A decoded RGB preview source, bytes.
const GRAY: u8 = 0x80;

/// An embeddable preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumb {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// A complete PNG file.
    pub png: Vec<u8>,
}

/// Decoded 8-bit RGB pixels.
struct Rgb {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

/// Preview of `bytes` no larger than `max_side` pixels on its longest side, or
/// `None` when the data is not a decodable JPEG/PNG or exceeds the bounds.
/// `max_memory` bounds what the decoder may allocate; an image that would need
/// more gets no preview.
pub fn thumbnail(kind: FileType, bytes: &[u8], max_side: u32, max_memory: u64) -> Option<Thumb> {
    let max_side = max_side.clamp(16, 512);
    let image = match kind {
        FileType::Jpeg => decode_jpeg(bytes, max_side, max_memory)?,
        FileType::Png => decode_png(bytes, max_memory)?,
        FileType::Pdf
        | FileType::Docx
        | FileType::Xlsx
        | FileType::Sqlite
        | FileType::Pptx
        | FileType::Mp4
        | FileType::Zip
        | FileType::Rar
        | FileType::Custom => return None,
    };
    let small = shrink(&image, max_side)?;
    let png = encode_png(&small)?;
    Some(Thumb {
        width: small.width,
        height: small.height,
        png,
    })
}

/// D-135 (review bug 3): the bytes a `jpeg-decoder` 0.3 decode of this frame
/// may allocate, or `None` when the frame claim is not plausible for the
/// file.  A progressive decoder keeps an `i16` coefficient for every sample
/// of the full-resolution frame whatever `scale()` asks for; a sequential one
/// works at the scaled size.  `scaled` is the output size `scale()` chose.
fn jpeg_decode_cost(bytes: &[u8], scaled: (u16, u16)) -> Option<u64> {
    let claim = crate::signatures::jpeg::frame_claim(bytes)?;
    let samples = u64::from(claim.width)
        .checked_mul(u64::from(claim.height))?
        .checked_mul(u64::from(claim.components))?;
    let plausible = u64::try_from(bytes.len())
        .ok()?
        .saturating_mul(JPEG_SAMPLES_PER_BYTE);
    if !claim.arithmetic && samples > plausible {
        return None;
    }
    let output = u64::from(scaled.0)
        .checked_mul(u64::from(scaled.1))?
        .checked_mul(u64::from(claim.components))?;
    let working = if claim.progressive {
        samples.checked_mul(2)?
    } else {
        output.checked_mul(2)?
    };
    // The decoded output and the RGB copy made from it.
    working.checked_add(output.checked_mul(2)?)
}

fn decode_jpeg(bytes: &[u8], max_side: u32, max_memory: u64) -> Option<Rgb> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    if u64::from(info.width) * u64::from(info.height) > MAX_JPEG_PIXELS {
        return None;
    }
    // Let the decoder drop resolution in the DCT domain: a 24 MP photo then
    // costs about as much as a 0.4 MP one.
    let side = u16::try_from(max_side).unwrap_or(u16::MAX);
    let (width, height) = decoder.scale(side, side).ok()?;
    if jpeg_decode_cost(bytes, (width, height))? > max_memory {
        return None;
    }
    let data = decoder.decode().ok()?;
    let count = usize::from(width) * usize::from(height);
    let pixels = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 if data.len() >= count * 3 => {
            data.get(..count * 3)?.to_vec()
        }
        jpeg_decoder::PixelFormat::L8 if data.len() >= count => data
            .get(..count)?
            .iter()
            .flat_map(|g| [*g, *g, *g])
            .collect(),
        _ => return None,
    };
    Some(Rgb {
        width: u32::from(width),
        height: u32::from(height),
        pixels,
    })
}

struct PngHeader {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
}

impl PngHeader {
    fn channels(&self) -> usize {
        match self.color {
            0 | 3 => 1,
            4 => 2,
            2 => 3,
            _ => 4,
        }
    }

    /// Bits per pixel, and bytes between a sample and the same sample of the
    /// pixel to its left (what the PNG filters call `bpp`, at least 1).
    fn pixel_bits(&self) -> usize {
        self.channels() * usize::from(self.depth)
    }

    /// Whether the colour type and bit depth are a legal, supported pair.
    fn supported(&self) -> bool {
        match self.color {
            0 => matches!(self.depth, 1 | 2 | 4 | 8 | 16),
            3 => matches!(self.depth, 1 | 2 | 4 | 8),
            2 | 4 | 6 => matches!(self.depth, 8 | 16),
            _ => false,
        }
    }
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *bytes.get(at)?,
        *bytes.get(at + 1)?,
        *bytes.get(at + 2)?,
        *bytes.get(at + 3)?,
    ]))
}

/// Collect the header, palette and concatenated `IDAT` bytes of a PNG.
fn png_chunks(bytes: &[u8]) -> Option<(PngHeader, Vec<u8>, Vec<u8>)> {
    if bytes.get(..8)? != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return None;
    }
    let (mut header, mut palette, mut idat) = (None, Vec::new(), Vec::new());
    let mut pos = 8usize;
    while let Some(len) = be32(bytes, pos).and_then(|l| usize::try_from(l).ok()) {
        let kind = bytes.get(pos + 4..pos + 8)?;
        let data = bytes.get(pos + 8..pos.checked_add(8)?.checked_add(len)?);
        let Some(data) = data else {
            // A truncated chunk: keep what an `IDAT` still holds.
            if kind == b"IDAT" {
                idat.extend_from_slice(bytes.get(pos + 8..)?);
            }
            break;
        };
        match kind {
            b"IHDR" => {
                let (width, height) = (be32(data, 0)?, be32(data, 4)?);
                // Adam7-interlaced images are not previewed.
                if *data.get(12)? != 0 {
                    return None;
                }
                header = Some(PngHeader {
                    width,
                    height,
                    depth: *data.get(8)?,
                    color: *data.get(9)?,
                });
            }
            b"PLTE" => palette = data.to_vec(),
            b"IDAT" => {
                if idat.len().saturating_add(data.len()) > 64 * 1024 * 1024 {
                    return None;
                }
                idat.extend_from_slice(data);
            }
            b"IEND" => break,
            _ => {}
        }
        pos = pos.checked_add(12)?.checked_add(len)?;
    }
    Some((header?, palette, idat))
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (i32::from(a), i32::from(b), i32::from(c));
    let p = ia + ib - ic;
    let (pa, pb, pc) = ((p - ia).abs(), (p - ib).abs(), (p - ic).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Undo the per-row PNG filters in place; returns how many rows were valid.
fn unfilter(raw: &mut [u8], row_len: usize, channels: usize, rows: usize) -> usize {
    let stride = row_len + 1;
    for row in 0..rows {
        let Some(start) = row.checked_mul(stride) else {
            return row;
        };
        let (before, rest) = raw.split_at_mut(start);
        let Some((filter, line)) = rest.split_first_mut() else {
            return row;
        };
        let Some(line) = line.get_mut(..row_len) else {
            return row;
        };
        let previous: &[u8] = before
            .get(start.saturating_sub(stride) + 1..start)
            .filter(|_| row > 0)
            .unwrap_or(&[]);
        for index in 0..row_len {
            let left = index
                .checked_sub(channels)
                .and_then(|i| line.get(i))
                .copied()
                .unwrap_or(0);
            let up = previous.get(index).copied().unwrap_or(0);
            let up_left = index
                .checked_sub(channels)
                .and_then(|i| previous.get(i))
                .copied()
                .unwrap_or(0);
            let predictor = match *filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => u8::try_from((u16::from(left) + u16::from(up)) / 2).unwrap_or(0),
                4 => paeth(left, up, up_left),
                _ => return row,
            };
            if let Some(byte) = line.get_mut(index) {
                *byte = byte.wrapping_add(predictor);
            }
        }
    }
    rows
}

/// The colour of pixel `x` of an unfiltered scanline.
fn pixel_rgb(header: &PngHeader, palette: &[u8], line: &[u8], x: usize) -> Option<[u8; 3]> {
    let depth = usize::from(header.depth);
    // One sample, scaled to 8 bits (16-bit samples keep their high byte).
    let sample = |channel: usize| -> Option<u8> {
        if depth >= 8 {
            let at = (x * header.channels() + channel) * (depth / 8);
            return line.get(at).copied();
        }
        let bit = x * depth;
        let byte = *line.get(bit / 8)?;
        let mask = (1u16 << depth) - 1;
        let value = (u16::from(byte) >> (8 - depth - bit % 8)) & mask;
        if header.color == 3 {
            u8::try_from(value).ok()
        } else {
            u8::try_from(value * 255 / mask).ok()
        }
    };
    match header.color {
        0 | 4 => {
            let g = sample(0)?;
            Some([g, g, g])
        }
        2 | 6 => Some([sample(0)?, sample(1)?, sample(2)?]),
        _ => {
            let at = usize::from(sample(0)?) * 3;
            Some([
                palette.get(at).copied().unwrap_or(0),
                palette.get(at + 1).copied().unwrap_or(0),
                palette.get(at + 2).copied().unwrap_or(0),
            ])
        }
    }
}

fn decode_png(bytes: &[u8], max_memory: u64) -> Option<Rgb> {
    let (header, palette, idat) = png_chunks(bytes)?;
    let (width, height) = (
        usize::try_from(header.width).ok()?,
        usize::try_from(header.height).ok()?,
    );
    if width == 0
        || height == 0
        || u64::from(header.width) * u64::from(header.height) > MAX_PNG_PIXELS
        || !header.supported()
        || (header.color == 3 && palette.len() < 3)
    {
        return None;
    }
    let row_len = width.checked_mul(header.pixel_bits())?.div_ceil(8);
    let expected = row_len.checked_add(1)?.checked_mul(height)?;
    // D-135 (review bug 3): the inflated scanlines and the RGB copy are both
    // held at full size, so bound them by `max_memory` and, past a small
    // floor, by the compressed size: a 124 KB zlib bomb declaring 4000x4000
    // 16-bit RGBA would otherwise take 180 MB for a 128-pixel preview.
    let cost = u64::try_from(expected)
        .ok()?
        .checked_add(u64::try_from(width.checked_mul(height)?.checked_mul(3)?).ok()?)?;
    let by_ratio = u64::try_from(idat.len())
        .ok()?
        .saturating_mul(PNG_MAX_INFLATE_RATIO)
        .max(PNG_SMALL_DECODE);
    if cost > max_memory.min(by_ratio) {
        return None;
    }
    let mut raw = Vec::with_capacity(expected.min(1 << 20));
    // A truncated stream still yields the rows that were intact.
    let _ = flate2::read::ZlibDecoder::new(idat.as_slice())
        .take(u64::try_from(expected).ok()?)
        .read_to_end(&mut raw);
    let rows = (raw.len() / (row_len + 1)).min(height);
    if rows == 0 {
        return None;
    }
    let rows = unfilter(&mut raw, row_len, (header.pixel_bits() / 8).max(1), rows);
    if rows == 0 {
        return None;
    }
    let mut pixels = vec![GRAY; width.checked_mul(height)?.checked_mul(3)?];
    for (row, out) in raw
        .chunks_exact(row_len + 1)
        .take(rows)
        .zip(pixels.chunks_exact_mut(width * 3))
    {
        let line = row.get(1..)?;
        for (x, target) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            target.copy_from_slice(&pixel_rgb(&header, &palette, line, x)?);
        }
    }
    Some(Rgb {
        width: header.width,
        height: header.height,
        pixels,
    })
}

/// Box-filter `image` down so its longest side is at most `max_side`.
fn shrink(image: &Rgb, max_side: u32) -> Option<Rgb> {
    let longest = image.width.max(image.height);
    if longest == 0 {
        return None;
    }
    let scale = |side: u32| -> u32 {
        if longest <= max_side {
            side
        } else {
            u32::try_from(u64::from(side) * u64::from(max_side) / u64::from(longest))
                .unwrap_or(1)
                .max(1)
        }
    };
    let (tw, th) = (scale(image.width), scale(image.height));
    let (sw, sh) = (
        usize::try_from(image.width).ok()?,
        usize::try_from(image.height).ok()?,
    );
    let (tw_us, th_us) = (usize::try_from(tw).ok()?, usize::try_from(th).ok()?);
    let mut pixels = Vec::with_capacity(tw_us.checked_mul(th_us)?.checked_mul(3)?);
    for ty in 0..th_us {
        let y0 = ty * sh / th_us;
        let y1 = ((ty + 1) * sh / th_us).max(y0 + 1).min(sh);
        for tx in 0..tw_us {
            let x0 = tx * sw / tw_us;
            let x1 = ((tx + 1) * sw / tw_us).max(x0 + 1).min(sw);
            let mut sum = [0u64; 3];
            let mut count = 0u64;
            for y in y0..y1 {
                let row = image.pixels.get(y * sw * 3..(y + 1) * sw * 3)?;
                for pixel in row.get(x0 * 3..x1 * 3)?.as_chunks::<3>().0 {
                    for (total, value) in sum.iter_mut().zip(pixel) {
                        *total += u64::from(*value);
                    }
                    count += 1;
                }
            }
            for total in sum {
                let value = total.checked_div(count).unwrap_or(0);
                pixels.push(u8::try_from(value).unwrap_or(u8::MAX));
            }
        }
    }
    Some(Rgb {
        width: tw,
        height: th,
        pixels,
    })
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) -> Option<()> {
    out.extend_from_slice(&u32::try_from(data.len()).ok()?.to_be_bytes());
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
    Some(())
}

/// Encode 8-bit RGB pixels as a PNG file.
fn encode_png(image: &Rgb) -> Option<Vec<u8>> {
    let width = usize::try_from(image.width).ok()?;
    let mut raw = Vec::with_capacity(image.pixels.len() + usize::try_from(image.height).ok()?);
    for row in image.pixels.chunks_exact(width.checked_mul(3)?) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&raw).ok()?;
    let compressed = encoder.finish().ok()?;
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&image.width.to_be_bytes());
    header.extend_from_slice(&image.height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    chunk(&mut out, b"IHDR", &header)?;
    chunk(&mut out, b"IDAT", &compressed)?;
    chunk(&mut out, b"IEND", &[])?;
    Some(out)
}

/// Standard base64 with padding.
pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for group in data.chunks(3) {
        let [a, b, c] = [
            group.first().copied().unwrap_or(0),
            group.get(1).copied().unwrap_or(0),
            group.get(2).copied().unwrap_or(0),
        ];
        let word = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
        let symbol = |shift: u32| {
            let index = usize::try_from((word >> shift) & 63).unwrap_or(0);
            ALPHABET.get(index).copied().map_or('=', char::from)
        };
        out.push(symbol(18));
        out.push(symbol(12));
        out.push(if group.len() > 1 { symbol(6) } else { '=' });
        out.push(if group.len() > 2 { symbol(0) } else { '=' });
    }
    out
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_4648_vectors() {
        for (plain, coded) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain), coded);
        }
    }

    /// An RGB PNG built here with every filter type, to exercise `unfilter`.
    fn png_with_all_filters(width: usize, height: usize) -> (Vec<u8>, Vec<u8>) {
        let pixel = |x: usize, y: usize| -> [u8; 3] {
            [
                u8::try_from((x * 37 + y * 11) % 256).unwrap(),
                u8::try_from((x * 5 + y * 91) % 256).unwrap(),
                u8::try_from((x * 13 + y * 3) % 256).unwrap(),
            ]
        };
        let mut plain = Vec::new();
        for y in 0..height {
            for x in 0..width {
                plain.extend_from_slice(&pixel(x, y));
            }
        }
        let row_len = width * 3;
        let mut raw = Vec::new();
        for y in 0..height {
            let filter = u8::try_from(y % 5).unwrap();
            raw.push(filter);
            for i in 0..row_len {
                let current = plain[y * row_len + i];
                let left = if i >= 3 {
                    plain[y * row_len + i - 3]
                } else {
                    0
                };
                let up = if y > 0 {
                    plain[(y - 1) * row_len + i]
                } else {
                    0
                };
                let up_left = if y > 0 && i >= 3 {
                    plain[(y - 1) * row_len + i - 3]
                } else {
                    0
                };
                let predictor = match filter {
                    0 => 0,
                    1 => left,
                    2 => up,
                    3 => u8::try_from((u16::from(left) + u16::from(up)) / 2).unwrap(),
                    _ => paeth(left, up, up_left),
                };
                raw.push(current.wrapping_sub(predictor));
            }
        }
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&raw).unwrap();
        let compressed = z.finish().unwrap();
        let mut header = Vec::new();
        header.extend_from_slice(&u32::try_from(width).unwrap().to_be_bytes());
        header.extend_from_slice(&u32::try_from(height).unwrap().to_be_bytes());
        header.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        chunk(&mut out, b"IHDR", &header).unwrap();
        chunk(&mut out, b"IDAT", &compressed).unwrap();
        chunk(&mut out, b"IEND", &[]).unwrap();
        (out, plain)
    }

    #[test]
    fn png_unfiltering_round_trips_every_filter_type() {
        let (png, plain) = png_with_all_filters(23, 17);
        let decoded = decode_png(&png, DEFAULT_PREVIEW_MEMORY).expect("decodes");
        assert_eq!((decoded.width, decoded.height), (23, 17));
        assert_eq!(decoded.pixels, plain);
    }

    #[test]
    fn a_truncated_png_still_previews_its_intact_rows() {
        let (png, plain) = png_with_all_filters(23, 17);
        let cut = png.len() - 80;
        let decoded =
            decode_png(png.get(..cut).unwrap(), DEFAULT_PREVIEW_MEMORY).expect("partial decode");
        assert_eq!(decoded.height, 17);
        // The first rows match the original, the tail is the gray fill.
        assert_eq!(decoded.pixels.get(..23 * 3 * 4), plain.get(..23 * 3 * 4));
        assert!(decoded.pixels.ends_with(&[GRAY, GRAY, GRAY]));
    }

    #[test]
    fn thumbnails_respect_the_longest_side_and_stay_valid_pngs() {
        let (png, _) = png_with_all_filters(300, 150);
        let thumb = thumbnail(FileType::Png, &png, 64, DEFAULT_PREVIEW_MEMORY).expect("thumb");
        assert_eq!((thumb.width, thumb.height), (64, 32));
        let again = decode_png(&thumb.png, DEFAULT_PREVIEW_MEMORY)
            .expect("the thumbnail is itself a PNG we can read");
        assert_eq!((again.width, again.height), (64, 32));
    }

    #[test]
    fn oversized_or_unsupported_images_are_refused_before_allocation() {
        // 100000 x 100000 pixels declared, no pixel data at all.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut header = Vec::new();
        header.extend_from_slice(&100_000u32.to_be_bytes());
        header.extend_from_slice(&100_000u32.to_be_bytes());
        header.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &header).unwrap();
        assert!(thumbnail(FileType::Png, &png, 64, DEFAULT_PREVIEW_MEMORY).is_none());
        assert!(thumbnail(FileType::Pdf, b"%PDF-1.4", 64, DEFAULT_PREVIEW_MEMORY).is_none());
        assert!(thumbnail(FileType::Jpeg, b"not a jpeg", 64, DEFAULT_PREVIEW_MEMORY).is_none());
    }

    #[test]
    fn interlaced_and_illegal_colour_depth_pairs_are_not_previewed() {
        let (png, _) = png_with_all_filters(9, 9);
        assert!(decode_png(&png, DEFAULT_PREVIEW_MEMORY).is_some());
        let mut interlaced = png.clone();
        interlaced[8 + 8 + 12] = 1;
        assert!(decode_png(&interlaced, DEFAULT_PREVIEW_MEMORY).is_none());
        let mut illegal = png;
        illegal[8 + 8 + 8] = 4; // 4-bit truecolour does not exist
        assert!(decode_png(&illegal, DEFAULT_PREVIEW_MEMORY).is_none());
    }

    /// A PNG with the given header fields and raw (already unfiltered, filter
    /// type 0) scanlines.
    fn png_from_rows(
        width: u32,
        height: u32,
        depth: u8,
        color: u8,
        palette: &[u8],
        rows: &[&[u8]],
    ) -> Vec<u8> {
        let mut raw = Vec::new();
        for row in rows {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&raw).unwrap();
        let mut header = Vec::new();
        header.extend_from_slice(&width.to_be_bytes());
        header.extend_from_slice(&height.to_be_bytes());
        header.extend_from_slice(&[depth, color, 0, 0, 0]);
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        chunk(&mut out, b"IHDR", &header).unwrap();
        if !palette.is_empty() {
            chunk(&mut out, b"PLTE", palette).unwrap();
        }
        chunk(&mut out, b"IDAT", &z.finish().unwrap()).unwrap();
        chunk(&mut out, b"IEND", &[]).unwrap();
        out
    }

    #[test]
    fn low_and_high_bit_depths_decode_to_the_expected_colours() {
        // 1-bit gray: alternating white/black.
        let one = decode_png(
            &png_from_rows(8, 1, 1, 0, &[], &[&[0b1010_1010]]),
            DEFAULT_PREVIEW_MEMORY,
        )
        .unwrap();
        let grays: Vec<u8> = one.pixels.chunks(3).map(|p| p[0]).collect();
        assert_eq!(grays, [255, 0, 255, 0, 255, 0, 255, 0]);
        // 2-bit gray: four levels scaled to 0..255.
        let two = decode_png(
            &png_from_rows(4, 1, 2, 0, &[], &[&[0b0001_1011]]),
            DEFAULT_PREVIEW_MEMORY,
        )
        .unwrap();
        let grays: Vec<u8> = two.pixels.chunks(3).map(|p| p[0]).collect();
        assert_eq!(grays, [0, 85, 170, 255]);
        // 4-bit palette, odd width so the last nibble is padding.
        let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255];
        let four = decode_png(
            &png_from_rows(3, 1, 4, 3, &palette, &[&[0x01, 0x20]]),
            DEFAULT_PREVIEW_MEMORY,
        )
        .unwrap();
        assert_eq!(four.pixels, [255, 0, 0, 0, 255, 0, 0, 0, 255]);
        // 16-bit RGB keeps the high byte of every sample.
        let sixteen = decode_png(
            &png_from_rows(1, 1, 16, 2, &[], &[&[0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC]]),
            DEFAULT_PREVIEW_MEMORY,
        )
        .unwrap();
        assert_eq!(sixteen.pixels, [0x12, 0x56, 0x9A]);
        // 8-bit gray + alpha ignores the alpha channel.
        let ga = decode_png(
            &png_from_rows(2, 1, 8, 4, &[], &[&[10, 255, 200, 0]]),
            DEFAULT_PREVIEW_MEMORY,
        )
        .unwrap();
        assert_eq!(ga.pixels, [10, 10, 10, 200, 200, 200]);
    }

    /// A JPEG that is only SOI, an SOF of the given marker and size, and EOI.
    fn jpeg_claim(marker: u8, width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, marker, 0x00, 0x11, 8];
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.push(3);
        for id in 1..=3u8 {
            out.extend_from_slice(&[id, 0x11, 0]);
        }
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    /// D-135 (review bug 3): a few hundred bytes declaring a 10000x10000
    /// progressive frame made `jpeg-decoder` allocate about 578 MB of
    /// coefficients for a 128-pixel preview.  The claim is refused first.
    #[test]
    fn a_tiny_jpeg_claiming_a_huge_progressive_frame_is_not_decoded() {
        let mut huge = jpeg_claim(0xC2, 10_000, 10_000);
        huge.resize(569, 0);
        assert_eq!(jpeg_decode_cost(&huge, (128, 128)), None, "implausible");
        assert!(thumbnail(FileType::Jpeg, &huge, 128, DEFAULT_PREVIEW_MEMORY).is_none());
        // A plausible progressive frame is charged at full resolution, a
        // sequential one at the scaled size.
        let mut photo = jpeg_claim(0xC2, 4000, 3000);
        photo.resize(4 * 1024 * 1024, 0);
        let progressive = jpeg_decode_cost(&photo, (128, 96)).unwrap();
        assert!(progressive >= 4000 * 3000 * 3 * 2, "{progressive}");
        assert!(progressive > 64 * 1024 * 1024);
        photo[3] = 0xC0;
        let sequential = jpeg_decode_cost(&photo, (128, 96)).unwrap();
        assert!(sequential < 1024 * 1024, "{sequential}");
        // The memory bound applies to what is plausible.
        photo[3] = 0xC2;
        assert!(thumbnail(FileType::Jpeg, &photo, 128, 64 * 1024 * 1024).is_none());
    }

    /// D-135 (review bug 3): a zlib bomb declaring 2000x2000 16-bit RGBA
    /// inflates to 32 MB of scanlines from about 32 KB; it is refused before
    /// any of it is inflated, while a small image with the same ratio is not.
    #[test]
    fn a_png_zlib_bomb_is_refused_relative_to_its_compressed_size() {
        let (width, height) = (2000u32, 2000u32);
        let row = vec![0u8; 2000 * 8];
        let rows: Vec<&[u8]> = (0..height).map(|_| row.as_slice()).collect();
        let bomb = png_from_rows(width, height, 16, 6, &[], &rows);
        assert!(bomb.len() < 256 * 1024, "{}", bomb.len());
        assert!(decode_png(&bomb, DEFAULT_PREVIEW_MEMORY).is_none());
        assert!(
            decode_png(&bomb, u64::MAX).is_none(),
            "the ratio still applies"
        );
        let small_row = vec![0u8; 200 * 8];
        let small_rows: Vec<&[u8]> = (0..200).map(|_| small_row.as_slice()).collect();
        let small = png_from_rows(200, 200, 16, 6, &[], &small_rows);
        assert!(decode_png(&small, DEFAULT_PREVIEW_MEMORY).is_some());
        assert!(decode_png(&small, 1024).is_none(), "and so does max_memory");
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        let (png, _) = png_with_all_filters(9, 9);
        for at in 0..png.len() {
            let mut bad = png.clone();
            bad[at] ^= 0xFF;
            let _ = thumbnail(FileType::Png, &bad, 32, DEFAULT_PREVIEW_MEMORY);
        }
    }
}
