//! Read-only Virtual Hard Disk (VHD) image source.
//!
//! Fixed and dynamic VHD images are supported.  Differencing images need a
//! parent chain and are rejected with an explicit error rather than silently
//! returning zeros where a parent would have supplied data.

// H-11: hostile container fields must be handled with checked access.
#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{be_u32, be_u64, ones_complement, ContainerLimits, OpenStopped, VhdSectorBitmap};
use crate::io::{read_vec_at, ImageSource, RawFile};
use anyhow::{anyhow, bail, Context, Result};
use std::io;

const SECTOR: u64 = 512;
/// D-143 (LZ-01): BAT entries kept when the caller sets no byte budget
/// (`ContainerLimits::max_bytes == 0`), the same ceiling E01 uses for its
/// chunk table. 2^26 entries of a 2 MiB block cover 128 TiB, far beyond the
/// 2040 GiB a VHD can address.
const MAX_BAT_ENTRIES: u64 = 1 << 26;
/// Resident bytes per BAT entry while opening: the raw big-endian table and
/// the decoded `Vec<u32>`.
const BAT_BYTES_PER_ENTRY: u64 = 8;
const FIXED: u32 = 2;
const DYNAMIC: u32 = 3;
const DIFFERENCING: u32 = 4;

enum Layout {
    Fixed,
    Dynamic {
        bat: Vec<u32>,
        block_size: u64,
        bitmap_bytes: u64,
        sector_bitmap: VhdSectorBitmap,
    },
}

/// A read-only VHD image.
pub struct VhdImage {
    file: RawFile,
    path: std::path::PathBuf,
    len: u64,
    layout: Layout,
}

impl VhdImage {
    /// Open a fixed or dynamic VHD and expose its guest-visible byte stream.
    pub fn open(path: &std::path::Path) -> Result<Self> {
        Self::open_with(path, VhdSectorBitmap::Ignore)
    }

    /// Open a VHD with an explicit sector-bitmap policy (H-36, §9 Q15).
    pub fn open_with(path: &std::path::Path, sector_bitmap: VhdSectorBitmap) -> Result<Self> {
        Self::open_with_limits(path, sector_bitmap, &ContainerLimits::default())
    }

    /// Open a VHD under the caller's container limits (D-143, LZ-01): the
    /// block allocation table is charged against `limits.max_bytes` before it
    /// is read, and only the entries the declared disk size needs are read.
    pub fn open_with_limits(
        path: &std::path::Path,
        sector_bitmap: VhdSectorBitmap,
        limits: &ContainerLimits,
    ) -> Result<Self> {
        let file = RawFile::open(path)?;
        let file_len = file.len();
        if file_len < 2 * SECTOR {
            bail!("VHD image '{}' is too small", path.display());
        }
        let footer = read_vec_at(&file, file_len - SECTOR, SECTOR as usize)?;
        if !footer.starts_with(b"conectix") {
            bail!("'{}' is not a VHD image", path.display());
        }
        verify_checksum(&footer, 64, "VHD footer")?;

        let data_offset = be_u64(&footer, 16, "VHD data offset")?;
        let current_size = be_u64(&footer, 48, "VHD current size")?;
        let disk_type = be_u32(&footer, 60, "VHD disk type")?;
        if current_size == 0 {
            bail!("VHD image '{}' declares an empty disk", path.display());
        }
        if disk_type == DIFFERENCING {
            bail!("differencing VHD images are not supported (parent chain required)");
        }
        if disk_type == FIXED {
            // A fixed VHD contains every guest byte before its footer.  A
            // dynamic VHD is sparse, so its logical size is usually larger
            // than the physical file and must not be checked here.
            if current_size > file_len - SECTOR {
                bail!(
                    "VHD image '{}' declares more data than the file contains",
                    path.display()
                );
            }
            return Ok(Self {
                file,
                path: path.to_path_buf(),
                len: current_size,
                layout: Layout::Fixed,
            });
        }
        if disk_type != DYNAMIC {
            bail!("unsupported VHD disk type {disk_type}");
        }

        let header_start = data_offset;
        if header_start
            .checked_add(1024)
            .context("VHD header offset overflow")?
            > file_len - SECTOR
        {
            bail!("VHD dynamic header lies past the end of the file");
        }
        let header = read_vec_at(&file, header_start, 1024)?;
        if !header.starts_with(b"cxsparse") {
            bail!("VHD dynamic header cookie is missing");
        }
        verify_checksum(&header, 36, "VHD dynamic header")?;

        let table_offset = be_u64(&header, 16, "VHD BAT offset")?;
        let entries = be_u32(&header, 28, "VHD BAT entry count")? as usize;
        let block_size = u64::from(be_u32(&header, 32, "VHD block size")?);
        if block_size == 0 || !block_size.is_power_of_two() || block_size % SECTOR != 0 {
            bail!("VHD block size {block_size} is invalid");
        }
        let table_bytes = entries.checked_mul(4).context("VHD BAT size overflow")? as u64;
        if table_offset
            .checked_add(table_bytes)
            .context("VHD BAT offset overflow")?
            > file_len
        {
            bail!("VHD block allocation table lies past the end of the file");
        }
        // D-143 (LZ-01): the declared entry count is only an upper bound.
        // Read the entries the disk size needs, after charging them to the
        // caller's budget, so a hostile count cannot force an allocation.
        let needed = current_size.div_ceil(block_size);
        if (entries as u64) < needed {
            bail!("VHD BAT has {entries} entries but {needed} are required");
        }
        limits.check_metadata(
            "VHD block allocation table",
            needed.saturating_mul(BAT_BYTES_PER_ENTRY),
            MAX_BAT_ENTRIES * BAT_BYTES_PER_ENTRY,
        )?;
        if limits.stopped() {
            return Err(OpenStopped.into());
        }
        let needed = usize::try_from(needed).context("VHD BAT entry count overflow")?;
        let needed_bytes = needed.checked_mul(4).context("VHD BAT size overflow")?;
        let raw_bat = read_vec_at(&file, table_offset, needed_bytes)?;
        let mut bat: Vec<u32> = Vec::new();
        bat.try_reserve_exact(needed)
            .map_err(|_| anyhow!("cannot allocate the VHD block allocation table"))?;
        for i in 0..needed {
            bat.push(be_u32(&raw_bat, i * 4, "VHD BAT entry")?);
        }

        let bitmap_bytes = bitmap_size(block_size);
        Ok(Self {
            file,
            path: path.to_path_buf(),
            len: current_size,
            layout: Layout::Dynamic {
                bat,
                block_size,
                bitmap_bytes,
                sector_bitmap,
            },
        })
    }

    /// Backing files tracked for source-change detection.
    pub(crate) fn source_paths(&self) -> Vec<std::path::PathBuf> {
        vec![self.path.clone()]
    }

    fn read_dynamic(
        &self,
        bat: &[u32],
        block_size: u64,
        bitmap_bytes: u64,
        sector_bitmap: VhdSectorBitmap,
        offset: u64,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            if pos >= self.len {
                break;
            }
            let block = (pos / block_size) as usize;
            let within = pos % block_size;
            let entry = *bat.get(block).ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "VHD block index out of range")
            })?;
            if entry == u32::MAX {
                let zeros = (block_size - within)
                    .min((buf.len() - done) as u64)
                    .min(self.len - pos) as usize;
                let end = done
                    .checked_add(zeros)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "VHD zero range"))?;
                buf.get_mut(done..end)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "VHD read destination")
                    })?
                    .fill(0);
                done += zeros;
                continue;
            }

            // H-36: the allocated-block branch must never read past the
            // declared disk length.
            let remaining = (buf.len() - done) as u64;
            let want = if sector_bitmap == VhdSectorBitmap::Honour {
                // Honour one sector at a time so a cleared bit inside the
                // block returns zeroes instead of the stored bytes.  VHD
                // bitmaps are LSB-first within each byte.
                let sector = within / SECTOR;
                let sector_end = (sector + 1).saturating_mul(SECTOR);
                let want = (sector_end - within).min(remaining).min(self.len - pos) as usize;
                if !self.sector_present(entry, sector)? {
                    let end = done.checked_add(want).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "VHD zero range")
                    })?;
                    buf.get_mut(done..end)
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "VHD read destination")
                        })?
                        .fill(0);
                    done += want;
                    continue;
                }
                want
            } else {
                (block_size - within).min(remaining).min(self.len - pos) as usize
            };

            let file_offset = (u64::from(entry) * SECTOR)
                .checked_add(bitmap_bytes)
                .and_then(|n| n.checked_add(within))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "VHD block offset overflow")
                })?;
            let end = done
                .checked_add(want)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "VHD read range"))?;
            let target = buf.get_mut(done..end).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "VHD read destination")
            })?;
            let n = self.file.read_at(file_offset, target)?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(done)
    }

    /// Read one bit of a block's sector bitmap (H-36).  Returns `true` when
    /// the sector is present; callers only ask when the policy is `honour`.
    fn sector_present(&self, entry: u32, sector: u64) -> io::Result<bool> {
        // Bitmap bits are packed LSB-first: bit 0 of byte 0 is sector 0.
        let bit_offset = sector / 8;
        let bitmap_offset = u64::from(entry)
            .checked_mul(SECTOR)
            .and_then(|n| n.checked_add(bit_offset))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "VHD bitmap offset overflow")
            })?;
        let mut byte = [0u8; 1];
        let n = self.file.read_at(bitmap_offset, &mut byte)?;
        if n != 1 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "VHD sector bitmap is truncated",
            ));
        }
        let shift = sector % 8;
        byte.first()
            .map(|b| (b >> shift) & 1 != 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "VHD bitmap read"))
    }
}

impl ImageSource for VhdImage {
    fn len(&self) -> u64 {
        self.len
    }

    /// D-307: the decoded block allocation table.
    fn retained_bytes(&self, _readers: usize) -> u64 {
        match &self.layout {
            Layout::Fixed => 0,
            Layout::Dynamic { bat, .. } => (bat.capacity() * 4) as u64,
        }
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        match &self.layout {
            // D-191 (B9): stop at the guest size so the footer is never
            // returned as disk data.
            Layout::Fixed => {
                let room = usize::try_from(self.len - offset).unwrap_or(usize::MAX);
                let take = buf.len().min(room);
                self.file
                    .read_at(offset, buf.get_mut(..take).unwrap_or_default())
            }
            Layout::Dynamic {
                bat,
                block_size,
                bitmap_bytes,
                sector_bitmap,
            } => self.read_dynamic(bat, *block_size, *bitmap_bytes, *sector_bitmap, offset, buf),
        }
    }
}

/// One bit per sector, rounded up to a whole 512-byte sector.
fn bitmap_size(block_size: u64) -> u64 {
    block_size.div_ceil(SECTOR * 8).div_ceil(SECTOR).max(1) * SECTOR
}

fn verify_checksum(buf: &[u8], checksum_offset: usize, what: &str) -> Result<()> {
    let expected = be_u32(buf, checksum_offset, what)?;
    let mut copy = buf.to_vec();
    let end = checksum_offset
        .checked_add(4)
        .ok_or_else(|| anyhow::anyhow!("{what} checksum offset overflow"))?;
    copy.get_mut(checksum_offset..end)
        .ok_or_else(|| anyhow::anyhow!("{what} checksum field out of range"))?
        .fill(0);
    let actual = ones_complement(&copy);
    if expected != actual {
        bail!("{what} checksum mismatch (expected {expected:08x}, found {actual:08x})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_size_is_sector_aligned() {
        assert_eq!(bitmap_size(2 * 1024 * 1024), 512);
        assert_eq!(bitmap_size(4 * 1024 * 1024), 1024);
        assert_eq!(bitmap_size(64 * 1024), 512);
    }
}
