//! Read-only image sources.
//!
//! Every filesystem parser and the scanner work against [`ImageSource`] rather
//! than a raw [`std::fs::File`].  That keeps the source read-only by
//! construction and makes it possible to test the same code against an
//! in-memory image, a split raw image, or a block device later.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub use crate::image::{
    open_image, open_image_with_options, open_image_with_read_retries, ContainerLimits,
    FreeStreamSource, InputFormat, OnReadError, OpenOptions, OpenedImage, RegionLog, SourceFile,
    SourceIdentity, UnreadableRegion, VhdSectorBitmap, DEFAULT_MAX_CONTAINER_SECTIONS,
};

/// A random-access, read-only byte source.
pub trait ImageSource: Send + Sync {
    /// Total length of the source in bytes.
    fn len(&self) -> u64;

    /// Read up to `buf.len()` bytes at `offset`.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    /// Whether the source is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// H-49: size an internal container cache to `bytes`.
    ///
    /// Sources without a cache keep the default no-op.  The scanner calls
    /// this before it creates its working-memory budget, so the final
    /// [`Self::cache_bytes`] value is charged to `--max-memory`.
    fn set_cache_bytes(&self, _bytes: u64) {}

    /// H-49: bytes reserved by this source's internal container cache.
    ///
    /// The default is zero.  Container readers that retain decoded chunks
    /// override it so the scanner can subtract the cache from the shared
    /// working-memory budget.
    fn cache_bytes(&self) -> u64 {
        0
    }

    /// D-307: bytes the source keeps outside [`Self::cache_bytes`] while
    /// `readers` threads read it at once: the container index it loaded at
    /// open (an E01 chunk table, a VHD block table, VMDK grain directories)
    /// and the buffers each concurrent read holds (an E01 inflater, its input
    /// and the chunk being decoded). The scanner charges this figure to
    /// `--max-memory` before it creates the working-memory pool. The default
    /// is zero: a plain file or device keeps nothing of its own.
    fn retained_bytes(&self, _readers: usize) -> u64 {
        0
    }

    /// D-136: the size of the unit the source can read on its own, used to
    /// re-read around a read error.  512 unless the source is a device that
    /// reports another logical sector size (a 4Kn disk on Windows).
    fn sector_size(&self) -> u64 {
        512
    }
}

/// A regular file, or a raw disk or volume device, opened read-only.
pub struct RawFile {
    file: File,
    len: u64,
    /// D-136: the device's logical sector size when every read must be
    /// aligned to it (a Windows disk or volume); zero for a regular file.
    align: u64,
}

impl RawFile {
    /// D-343: the path of the file this handle has open, after every link was
    /// followed, from the handle itself: `/proc/self/fd` on Linux,
    /// `F_GETPATH` on macOS, `GetFinalPathNameByHandleW` on Windows. `None`
    /// where the platform cannot tell, or when the file has been deleted.
    pub(crate) fn opened_path(&self) -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let link =
                std::fs::read_link(format!("/proc/self/fd/{}", self.file.as_raw_fd())).ok()?;
            let deleted = link.as_os_str().as_encoded_bytes().ends_with(b" (deleted)");
            (link.is_absolute() && !deleted).then_some(link)
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::ffi::OsStrExt;
            let path = rustix::fs::getpath(&self.file).ok()?;
            Some(PathBuf::from(std::ffi::OsStr::from_bytes(path.as_bytes())))
        }
        #[cfg(windows)]
        {
            lazare_winio::final_path(&self.file).ok()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            None
        }
    }

    /// D-343: whether this handle and `path` are the same file, by device and
    /// inode, for Unix systems where [`Self::opened_path`] cannot tell.
    #[cfg(unix)]
    pub(crate) fn is_file_at(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        match (self.file.metadata(), std::fs::metadata(path)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }

    /// Open `path` read-only and determine its length.
    ///
    /// `metadata().len()` returns zero for block devices on some platforms, so
    /// fall back to seeking to the end.  The fallback is only used when the
    /// metadata length is zero; normal files keep their existing behaviour.
    ///
    /// D-136: on Windows a disk (`\\.\PhysicalDrive2`) or volume (`\\.\E:`)
    /// cannot be sized by `metadata()` at all ("Incorrect function"), so its
    /// length and logical sector size come from the device itself, and every
    /// later read is aligned to that sector size.
    pub fn open(path: &Path) -> Result<Self> {
        // D-648: a FIFO is refused instead of blocking the open forever.
        let mut file = crate::util::open_image_file(path)
            .with_context(|| format!("cannot open image '{}'", path.display()))?;
        let stat = file.metadata();
        #[cfg(windows)]
        if !stat.as_ref().is_ok_and(std::fs::Metadata::is_file) {
            if let Some(device) = windows_device(&file) {
                return Self {
                    file,
                    len: device.len,
                    align: device.align,
                }
                .non_empty(path);
            }
        }
        let mut len = stat
            .with_context(|| format!("cannot stat image '{}'", path.display()))?
            .len();
        if len == 0 {
            let current = file
                .stream_position()
                .with_context(|| format!("cannot query position in '{}'", path.display()))?;
            len = file
                .seek(SeekFrom::End(0))
                .with_context(|| format!("cannot determine size of '{}'", path.display()))?;
            file.seek(SeekFrom::Start(current))
                .with_context(|| format!("cannot rewind '{}'", path.display()))?;
        }
        Self {
            file,
            len,
            align: 0,
        }
        .non_empty(path)
    }

    fn non_empty(self, path: &Path) -> Result<Self> {
        if self.len == 0 {
            bail!("image '{}' is empty", path.display());
        }
        Ok(self)
    }

    #[cfg(unix)]
    fn read_raw(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::unix::fs::FileExt;
        self.file.read_at(buf, offset)
    }

    #[cfg(windows)]
    fn read_raw(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::windows::fs::FileExt;
        self.file.seek_read(buf, offset)
    }
}

/// D-136: length and read alignment of a Windows disk or volume device.
#[cfg(windows)]
struct WindowsDevice {
    len: u64,
    align: u64,
}

/// D-136: ask the handle whether it is a disk or volume, and if so for its
/// length and logical sector size.  `None` for anything else.
#[cfg(windows)]
fn windows_device(file: &File) -> Option<WindowsDevice> {
    let geometry = lazare_winio::device_geometry(file).ok()?;
    // A volume handle stops at the end of its file system unless this is
    // allowed; a disk handle does not need it and may refuse it.
    let _ = lazare_winio::allow_extended_volume_reads(file);
    Some(WindowsDevice {
        len: geometry.length,
        align: device_read_unit(geometry.length, geometry.logical_sector),
    })
}

/// D-136: the alignment to use for a device of `len` bytes that reported
/// `logical_sector`.  A device that reports none is read in 4 KiB units,
/// which also suits a 512-byte device, unless its length is not a multiple
/// of 4 KiB, in which case only 512 can reach its last sector.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn device_read_unit(len: u64, logical_sector: Option<u32>) -> u64 {
    match logical_sector.map(u64::from) {
        Some(sector) if sector.is_power_of_two() && (512..=MAX_DEVICE_SECTOR).contains(&sector) => {
            sector
        }
        _ if len.is_multiple_of(4096) => 4096,
        _ => 512,
    }
}

/// D-136: the size of a Windows disk or volume named by `path`, for the
/// identity snapshot, which cannot `stat` a device either.
#[cfg(windows)]
pub(crate) fn device_len(path: &Path) -> Option<u64> {
    let file = File::open(path).ok()?;
    if file.metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    windows_device(&file).map(|device| device.len)
}

/// D-136: largest logical sector size accepted from a device.
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_DEVICE_SECTOR: u64 = 64 * 1024;

/// D-136: most bytes one aligned device read moves through its bounce buffer.
const MAX_ALIGNED_SPAN: u64 = 4 * 1024 * 1024;

/// D-136: memory alignment of the bounce buffer.  Unbuffered device reads
/// may need the buffer aligned as well as the offset; a page is enough for
/// any sector size up to 4 KiB, and the sector size itself covers larger.
const BUFFER_ALIGN: u64 = 4096;

/// D-136: read up to `buf.len()` bytes at `offset` from a source of `len`
/// bytes that only accepts reads whose offset and length are multiples of
/// `align`, through `read_raw`.
///
/// A request that is already aligned, in offset, length and buffer address,
/// goes straight through; any other is widened to whole sectors, read into an
/// aligned bounce buffer, and the requested bytes are copied out.  At most
/// [`MAX_ALIGNED_SPAN`] bytes are read per call, so the caller may get a
/// short count, as `read_at` allows.  This is platform independent so the
/// arithmetic is tested everywhere, though only Windows devices use it.
pub(crate) fn read_aligned(
    read_raw: &dyn Fn(u64, &mut [u8]) -> io::Result<usize>,
    len: u64,
    align: u64,
    offset: u64,
    buf: &mut [u8],
) -> io::Result<usize> {
    if offset >= len || buf.is_empty() {
        return Ok(0);
    }
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidInput, what.to_string());
    if align == 0 || !align.is_power_of_two() {
        return Err(invalid("device read alignment is not a power of two"));
    }
    let want = (buf.len() as u64).min(len - offset);
    let direct = offset.is_multiple_of(align)
        && want.is_multiple_of(align)
        && (buf.as_ptr() as usize as u64).is_multiple_of(BUFFER_ALIGN.max(align));
    if direct {
        let take =
            usize::try_from(want.min(MAX_ALIGNED_SPAN)).map_err(|_| invalid("read too large"))?;
        let dest = buf
            .get_mut(..take)
            .ok_or_else(|| invalid("read too large"))?;
        return read_raw(offset, dest);
    }

    let start = offset - offset % align;
    // Never ask past the sector that holds the device's last byte.
    let device_end = len.div_ceil(align).saturating_mul(align);
    let want = want.min(MAX_ALIGNED_SPAN - (offset - start));
    let end = (offset + want)
        .div_ceil(align)
        .saturating_mul(align)
        .min(device_end);
    let span = usize::try_from(end - start).map_err(|_| invalid("read too large"))?;
    let mem_align = usize::try_from(BUFFER_ALIGN.max(align)).map_err(|_| invalid("alignment"))?;
    let mut bounce = vec![0u8; span + mem_align];
    let lead = bounce.as_ptr().align_offset(mem_align);
    let window = bounce
        .get_mut(lead..lead + span)
        .ok_or_else(|| invalid("bounce buffer misaligned"))?;

    let mut filled = 0usize;
    while filled < span {
        let rest = window
            .get_mut(filled..)
            .ok_or_else(|| invalid("bounce buffer overrun"))?;
        match read_raw(start + filled as u64, rest)? {
            0 => break,
            n => filled += n,
        }
    }
    let skip = usize::try_from(offset - start).map_err(|_| invalid("alignment"))?;
    let usable = filled.saturating_sub(skip).min(want as usize);
    let src = window
        .get(skip..skip + usable)
        .ok_or_else(|| invalid("bounce buffer overrun"))?;
    let dest = buf
        .get_mut(..usable)
        .ok_or_else(|| invalid("bounce buffer overrun"))?;
    dest.copy_from_slice(src);
    Ok(usable)
}

impl ImageSource for RawFile {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if self.align == 0 {
            return self.read_raw(offset, buf);
        }
        read_aligned(
            &|at, dest| self.read_raw(at, dest),
            self.len,
            self.align,
            offset,
            buf,
        )
    }

    fn sector_size(&self) -> u64 {
        if self.align == 0 {
            512
        } else {
            self.align
        }
    }
}

/// Read exactly `buf.len()` bytes at `offset`.
pub fn read_exact_at(
    source: &dyn ImageSource,
    mut buf: &mut [u8],
    mut offset: u64,
) -> io::Result<()> {
    if offset > source.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "offset lies beyond the end of the image",
        ));
    }
    while !buf.is_empty() {
        let n = source.read_at(offset, buf)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected end of image while reading",
            ));
        }
        let tmp = buf;
        buf = tmp.get_mut(n..).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "image source returned more bytes than requested",
            )
        })?;
        offset = offset.saturating_add(n as u64);
    }
    Ok(())
}

/// Read exactly `len` bytes at `offset`.
///
/// D-143 (LZ-03): the buffer is reserved fallibly, so a length the allocator
/// cannot satisfy is a typed error instead of a process abort that
/// `catch_unwind` cannot contain. Callers still bound `len` before calling.
pub fn read_vec_at(source: &dyn ImageSource, offset: u64, len: usize) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len)
        .map_err(|_| anyhow::anyhow!("cannot allocate {len} bytes to read at offset {offset}"))?;
    buf.resize(len, 0u8);
    read_exact_at(source, &mut buf, offset)
        .with_context(|| format!("cannot read {len} bytes at offset {offset}"))?;
    Ok(buf)
}

/// Compute the SHA-256 of the whole source without loading it into memory.
pub fn sha256_source(source: &dyn ImageSource) -> Result<String> {
    sha256_source_until(source, &|| false)?.ok_or_else(|| anyhow::anyhow!("hashing stopped"))
}

/// D-204: [`sha256_source`] that checks `stopped` before each 8 MiB read and
/// gives `None` when it says stop, so Ctrl-C ends `--hash-image` at once.
pub fn sha256_source_until(
    source: &dyn ImageSource,
    stopped: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    let mut hasher = Sha256::new();
    let mut offset = 0u64;
    let mut buf = vec![0u8; 8 * 1024 * 1024];
    while offset < source.len() {
        if stopped() {
            return Ok(None);
        }
        let want = (source.len() - offset).min(buf.len() as u64) as usize;
        let chunk = buf
            .get_mut(..want)
            .ok_or_else(|| anyhow::anyhow!("hash chunk length {want} exceeds the buffer"))?;
        read_exact_at(source, chunk, offset)
            .with_context(|| format!("cannot hash image at offset {offset}"))?;
        hasher.update(chunk);
        offset += want as u64;
    }
    Ok(Some(crate::util::hex(&hasher.finalize())))
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;

    /// In-memory source used by regression tests.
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
            let start = offset as usize;
            if start >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    /// D-143 (LZ-03): a length the allocator cannot provide is a typed
    /// error, not an abort or a capacity-overflow panic.
    #[test]
    fn d143_read_vec_at_reports_an_impossible_length() {
        let source = MemSource::new(vec![0u8; 16]);
        let error = read_vec_at(&source, 0, usize::MAX).unwrap_err();
        assert!(format!("{error:#}").contains("cannot allocate"));
        assert_eq!(read_vec_at(&source, 4, 8).unwrap(), vec![0u8; 8]);
    }

    #[test]
    fn reads_exactly_and_hashes() {
        let src = MemSource::new(b"lazare".to_vec());
        let mut buf = [0u8; 3];
        read_exact_at(&src, &mut buf, 1).unwrap();
        assert_eq!(&buf, b"aza");
        assert_eq!(
            sha256_source(&src).unwrap(),
            "009c39d34863c3b578df7d10837bb4fb965e7e439a390ee540c0012a94c3588a"
        );
        assert!(read_exact_at(&src, &mut buf, 99).is_err());
        // D-204: a stop before the first read gives no digest.
        assert_eq!(sha256_source_until(&src, &|| true).unwrap(), None);
    }

    /// D-136: a strict device: every read must start and end on a sector
    /// boundary, like a Windows disk or volume handle, which fails such a
    /// read with "The parameter is incorrect".
    fn strict_device(
        data: &[u8],
        sector: u64,
    ) -> impl Fn(u64, &mut [u8]) -> io::Result<usize> + '_ {
        move |offset, dest| {
            if offset % sector != 0 || !(dest.len() as u64).is_multiple_of(sector) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unaligned device read",
                ));
            }
            let start = offset as usize;
            if start >= data.len() {
                return Ok(0);
            }
            let n = dest.len().min(data.len() - start);
            dest[..n].copy_from_slice(&data[start..start + n]);
            Ok(n)
        }
    }

    fn read_all_aligned(data: &[u8], sector: u64, offset: u64, len: usize) -> Vec<u8> {
        let device = strict_device(data, sector);
        let mut out = vec![0u8; len];
        let mut done = 0;
        while done < len {
            let n = read_aligned(
                &device,
                data.len() as u64,
                sector,
                offset + done as u64,
                &mut out[done..],
            )
            .unwrap();
            if n == 0 {
                break;
            }
            done += n;
        }
        out.truncate(done);
        out
    }

    #[test]
    fn aligned_reads_serve_any_offset_and_length_from_a_strict_device() {
        let data: Vec<u8> = (0..64 * 1024u32).map(|i| (i * 7 + i / 251) as u8).collect();
        for sector in [512u64, 4096] {
            for (offset, len) in [
                (0u64, 8usize),
                (1, 1),
                (511, 2),
                (4095, 4098),
                (sector, sector as usize),
                (3 * sector + 17, 10_000),
                (data.len() as u64 - 3, 3),
                (data.len() as u64 - 5, 100), // runs past the end
            ] {
                let got = read_all_aligned(&data, sector, offset, len);
                let end = (offset as usize + len).min(data.len());
                assert_eq!(
                    got,
                    &data[offset as usize..end],
                    "sector {sector}, offset {offset}, len {len}"
                );
            }
        }
    }

    #[test]
    fn an_aligned_read_never_asks_past_the_last_sector() {
        // A 4Kn device of 3 sectors: the bounce span must stop at 12 KiB.
        let data = vec![0xA5u8; 3 * 4096];
        let asked = std::sync::Mutex::new(0u64);
        let device = |offset: u64, dest: &mut [u8]| -> io::Result<usize> {
            let end = offset + dest.len() as u64;
            let mut max = asked.lock().unwrap();
            *max = (*max).max(end);
            strict_device(&data, 4096)(offset, dest)
        };
        let mut buf = vec![0u8; 9000];
        let n = read_aligned(&device, data.len() as u64, 4096, 4000, &mut buf).unwrap();
        assert_eq!(n, 3 * 4096 - 4000);
        assert!(*asked.lock().unwrap() <= data.len() as u64);
        let n = read_aligned(
            &device,
            data.len() as u64,
            4096,
            data.len() as u64,
            &mut buf,
        )
        .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn the_device_read_unit_follows_the_reported_sector() {
        assert_eq!(device_read_unit(1 << 30, Some(512)), 512);
        assert_eq!(device_read_unit(1 << 30, Some(4096)), 4096);
        // Nonsense or missing sizes fall back to a unit that still works.
        assert_eq!(device_read_unit(1 << 30, Some(0)), 4096);
        assert_eq!(device_read_unit(1 << 30, Some(520)), 4096);
        assert_eq!(device_read_unit(1 << 30, None), 4096);
        assert_eq!(device_read_unit((1 << 30) + 512, None), 512);
    }
}
