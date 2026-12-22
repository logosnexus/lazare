#![allow(dead_code)]
//! Shared helpers for the cargo-fuzz targets.

use lazare::io::ImageSource;
use std::io;
use std::sync::Arc;

#[derive(Clone)]
pub struct MemSource {
    data: Arc<Vec<u8>>,
}

impl MemSource {
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            data: Arc::new(data),
        }
    }
}

impl ImageSource for MemSource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - start);
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        Ok(n)
    }
}

/// Byte offset of `$MFT` in [`ntfs_image`]: LCN 1 with 512-byte clusters.
pub const NTFS_MFT_OFFSET: usize = 512;

/// Smallest [`ntfs_image`]: room for the first 16 `$MFT` records.
pub const NTFS_MIN_IMAGE: usize = NTFS_MFT_OFFSET + 16 * 1024;

/// Build an NTFS-looking image whose bytes after the boot sector are the
/// fuzzer-controlled `$MFT` area.  The boot fields are plausible so the parser
/// reaches the MFT/attribute code instead of rejecting at the signature.
/// D-608: the area starts where the boot sector puts `$MFT` (LCN 1 of
/// 512-byte clusters, byte 512); it used to start at byte 4096, so record 0
/// read as zeros and no input reached the record parser.
pub fn ntfs_image(mft: &[u8]) -> Vec<u8> {
    // Zeros after a short input, so the volume holds the first records.
    let len = (NTFS_MFT_OFFSET + mft.len()).max(NTFS_MIN_IMAGE);
    let mut image = vec![0u8; len];
    image[3..7].copy_from_slice(b"NTFS");
    image[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes()); // bytes/sector
    image[0x0D] = 1; // sectors/cluster
    image[0x28..0x30].copy_from_slice(&8192u64.to_le_bytes()); // total sectors
    image[0x30..0x38].copy_from_slice(&1u64.to_le_bytes()); // $MFT LCN
    image[0x38..0x40].copy_from_slice(&1u64.to_le_bytes()); // $MFTMirr LCN
    image[0x40] = 0xF6; // 1024-byte MFT records (-10)
    image[510..512].copy_from_slice(&[0x55, 0xAA]);
    image[NTFS_MFT_OFFSET..NTFS_MFT_OFFSET + mft.len()].copy_from_slice(mft);
    image
}
