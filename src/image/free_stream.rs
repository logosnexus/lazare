//! H-27: read-only logical stream over one volume's free extents.
//!
//! The stream concatenates free extents in ascending physical order.  It never
//! reads an allocated byte: [`FreeStreamSource::read_at`] translates each
//! logical range back to a physical range that is wholly inside one extent.

use crate::io::ImageSource;
use crate::util::{merge_extents, Extent};
use std::io;

/// A logical byte stream made only from a volume's free extents.
pub struct FreeStreamSource<'a> {
    backing: &'a dyn ImageSource,
    extents: Vec<Extent>,
    /// Logical start offset of each extent (H-37).
    starts: Vec<u64>,
    len: u64,
}

impl<'a> FreeStreamSource<'a> {
    /// Build a stream from one volume's free extents. Empty extents are
    /// discarded and adjacent extents are merged before use.
    pub fn new(backing: &'a dyn ImageSource, extents: &[Extent]) -> Self {
        let extents = merge_extents(
            extents
                .iter()
                .copied()
                .filter(|extent| extent.len > 0 && extent.end() > extent.offset)
                .collect(),
        );
        let mut starts = Vec::with_capacity(extents.len());
        let mut len = 0u64;
        for extent in &extents {
            starts.push(len);
            len = len.saturating_add(extent.len);
        }
        Self {
            backing,
            extents,
            starts,
            len,
        }
    }

    /// Physical free extents contributing to this stream.
    pub fn extents(&self) -> &[Extent] {
        &self.extents
    }

    /// Logical stream length.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the stream is empty.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Locate the extent containing `logical_offset`, returning its index and
    /// the byte offset inside that extent.
    fn locate(&self, logical_offset: u64) -> Option<(usize, u64)> {
        // Stateless prefix-sum lookup: safe on the shared `&self` used by
        // rayon workers and correct for non-monotonic reads (H-37).
        let index = self
            .starts
            .partition_point(|start| *start <= logical_offset)
            .checked_sub(1)?;
        let start = *self.starts.get(index)?;
        let extent = self.extents.get(index)?;
        let within = logical_offset - start;
        (within < extent.len).then_some((index, within))
    }

    /// Translate one logical byte offset into its physical image offset.
    pub fn map_offset(&self, logical_offset: u64) -> Option<u64> {
        let (index, within) = self.locate(logical_offset)?;
        let extent = self.extents.get(index)?;
        Some(extent.offset.saturating_add(within))
    }

    /// Translate a logical range into physical ranges. Each returned range is
    /// wholly inside one free extent, so provenance never spans allocated
    /// clusters. The range is clamped to the end of the logical stream.
    pub fn physical_ranges(&self, logical_offset: u64, len: u64) -> Vec<Extent> {
        let mut out = Vec::new();
        if len == 0 || logical_offset >= self.len {
            return out;
        }
        let mut logical = logical_offset;
        let mut remaining = len.min(self.len.saturating_sub(logical_offset));
        while remaining > 0 {
            let Some((index, within)) = self.locate(logical) else {
                break;
            };
            let Some(extent) = self.extents.get(index) else {
                break;
            };
            let available = extent.len.saturating_sub(within);
            if available == 0 {
                break;
            }
            let take = available.min(remaining);
            out.push(Extent {
                offset: extent.offset.saturating_add(within),
                len: take,
            });
            logical = logical.saturating_add(take);
            remaining -= take;
        }
        out
    }
}

impl ImageSource for FreeStreamSource<'_> {
    fn len(&self) -> u64 {
        self.len
    }

    fn set_cache_bytes(&self, bytes: u64) {
        self.backing.set_cache_bytes(bytes);
    }

    fn cache_bytes(&self) -> u64 {
        self.backing.cache_bytes()
    }

    fn retained_bytes(&self, readers: usize) -> u64 {
        self.backing
            .retained_bytes(readers)
            .saturating_add((self.extents.capacity() * std::mem::size_of::<Extent>()) as u64)
            .saturating_add((self.starts.capacity() * std::mem::size_of::<u64>()) as u64)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || offset >= self.len {
            return Ok(0);
        }
        let mut logical = offset;
        let mut written = 0usize;
        while written < buf.len() {
            let Some((index, within)) = self.locate(logical) else {
                break;
            };
            let Some(extent) = self.extents.get(index) else {
                break;
            };
            let available = extent.len.saturating_sub(within);
            if available == 0 {
                break;
            }
            let want_u64 = available.min((buf.len() - written) as u64);
            let Ok(want_usize) = usize::try_from(want_u64) else {
                break;
            };
            let Some(dest) = buf.get_mut(written..written.saturating_add(want_usize)) else {
                break;
            };
            let physical = extent.offset.saturating_add(within);
            let n = self.backing.read_at(physical, dest)?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(n);
            logical = logical.saturating_add(n as u64);
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(Vec<u8>);
    impl ImageSource for Mem {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            let Some(src) = self.0.get(start..) else {
                return Ok(0);
            };
            let n = src.len().min(buf.len());
            let (Some(dst), Some(part)) = (buf.get_mut(..n), src.get(..n)) else {
                return Ok(0);
            };
            dst.copy_from_slice(part);
            Ok(n)
        }
    }

    #[test]
    fn stream_skips_allocated_island() {
        let backing = Mem(b"aaaaaBBbbbccccc".to_vec());
        let stream = FreeStreamSource::new(
            &backing,
            &[Extent { offset: 0, len: 5 }, Extent { offset: 7, len: 8 }],
        );
        assert_eq!(stream.len(), 13);
        let mut buf = vec![0u8; 13];
        assert!(matches!(stream.read_at(0, &mut buf), Ok(13)));
        assert_eq!(buf, b"aaaaabbbccccc".to_vec());
        assert_eq!(stream.map_offset(5), Some(7));
        assert_eq!(
            stream.physical_ranges(4, 4),
            vec![Extent { offset: 4, len: 1 }, Extent { offset: 7, len: 3 },]
        );
    }

    #[test]
    fn prefix_sum_lookup_matches_the_linear_reference_on_50k_extents() {
        const N: usize = 50_000;
        let backing = Mem(vec![0u8; N.saturating_mul(2)]);
        let extents: Vec<Extent> = (0..N)
            .map(|i| Extent {
                offset: u64::try_from(i.saturating_mul(2)).unwrap_or(u64::MAX),
                len: 1,
            })
            .collect();
        let stream = FreeStreamSource::new(&backing, &extents);
        assert_eq!(stream.len(), u64::try_from(N).unwrap_or(u64::MAX));
        assert_eq!(stream.map_offset(0), Some(0));
        assert_eq!(stream.map_offset(49_999), Some(99_998));
        assert_eq!(stream.map_offset(50_000), None);

        // Linear reference: walk the extents in logical order exactly as the
        // pre-H-37 `locate` did.
        let mut expected = Vec::new();
        let mut logical = 0u64;
        for extent in &extents {
            expected.push(Extent {
                offset: extent.offset,
                len: extent.len,
            });
            logical = logical.saturating_add(extent.len);
        }
        assert_eq!(logical, stream.len());
        assert_eq!(stream.physical_ranges(0, stream.len()), expected);
        assert_eq!(
            stream.physical_ranges(25_000, 10),
            expected
                .get(25_000..25_010)
                .map(<[Extent]>::to_vec)
                .unwrap_or_default()
        );
    }
}
