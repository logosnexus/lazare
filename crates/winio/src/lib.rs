//! D-136: Windows disk and volume queries for lazare.
//!
//! On Windows a raw device such as `\\.\PhysicalDrive2` or `\\.\E:` cannot be
//! sized with `File::metadata` (it fails with "Incorrect function"), and it
//! only accepts reads whose offset and length are multiples of its logical
//! sector size.  Both facts come from `DeviceIoControl`, which is an `unsafe`
//! FFI call.  The lazare crate forbids `unsafe`, so the device queries
//! live here, behind small `unsafe` calls, each with its safety argument
//! written next to it.
//!
//! On other platforms this crate is empty.

#![cfg_attr(not(windows), forbid(unsafe_code))]
#![deny(missing_docs)]

/// Size facts of an opened disk or volume device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceGeometry {
    /// Length of the device in bytes (`IOCTL_DISK_GET_LENGTH_INFO`).
    pub length: u64,
    /// Logical sector size in bytes, when the device reports one
    /// (`IOCTL_DISK_GET_DRIVE_GEOMETRY_EX`).  Reads must be aligned to it.
    pub logical_sector: Option<u32>,
}

/// One piece of a volume on a physical disk (`DISK_EXTENT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskExtent {
    /// The disk number, as in `\\.\PhysicalDrive<N>`.
    pub disk: u32,
    /// Byte offset of the piece on that disk.
    pub start: u64,
    /// Length of the piece in bytes.
    pub length: u64,
}

#[cfg(windows)]
mod imp {
    use super::{DeviceGeometry, DiskExtent};
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use windows_sys::Win32::System::Ioctl::{
        DISK_EXTENT, DISK_GEOMETRY, DISK_GEOMETRY_EX, FSCTL_ALLOW_EXTENDED_DASD_IO,
        GET_LENGTH_INFORMATION, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_LENGTH_INFO,
        IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER,
    };

    /// `CTL_CODE(IOCTL_VOLUME_BASE, 0, METHOD_BUFFERED, FILE_ANY_ACCESS)`; the
    /// constant lives in another windows-sys feature, so it is spelled here.
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

    /// Most extents read for one volume.  A spanned or striped volume with
    /// more pieces makes the call fail with `ERROR_MORE_DATA`, which the
    /// caller treats as "unknown", never as "no overlap".
    const MAX_EXTENTS: usize = 16;

    /// `VOLUME_DISK_EXTENTS` with room for [`MAX_EXTENTS`] entries instead
    /// of the declared one.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct VolumeExtents {
        count: u32,
        extents: [DISK_EXTENT; MAX_EXTENTS],
    }
    use windows_sys::Win32::System::IO::DeviceIoControl;

    /// Issue one synchronous `DeviceIoControl` whose output is a plain `T`.
    ///
    /// Returns the filled `T` and the byte count the driver wrote.
    fn ioctl_out<T: Copy + Default>(file: &File, code: u32) -> io::Result<(T, u32)> {
        let mut out = T::default();
        let mut returned = 0u32;
        let out_len = u32::try_from(size_of::<T>())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ioctl buffer too large"))?;
        // SAFETY: the handle is borrowed from `file`, which stays open for the
        // whole call.  `out` is a live, writable `T` of exactly `out_len`
        // bytes, `returned` is a live u32, there is no input buffer, and the
        // overlapped pointer is null, so the call is synchronous and nothing
        // outlives this frame.  `T` is a `#[repr(C)]` plain-data struct from
        // windows-sys for which every bit pattern is valid.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as _,
                code,
                ptr::null(),
                0,
                ptr::from_mut(&mut out).cast::<c_void>(),
                out_len,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((out, returned))
    }

    pub fn device_geometry(file: &File) -> io::Result<DeviceGeometry> {
        let (info, returned) =
            ioctl_out::<GET_LENGTH_INFORMATION>(file, IOCTL_DISK_GET_LENGTH_INFO)?;
        if (returned as usize) < size_of::<GET_LENGTH_INFORMATION>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "device returned a short length record",
            ));
        }
        let length = u64::try_from(info.Length).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "device reported a negative length",
            )
        })?;
        // The geometry record ends in a variable-length `Data` tail that is
        // not read; only `Geometry.BytesPerSector` is used, so a reply that
        // covers the `Geometry` field is enough.
        let logical_sector =
            match ioctl_out::<DISK_GEOMETRY_EX>(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX) {
                Ok((geometry, returned)) if returned as usize >= size_of::<DISK_GEOMETRY>() => {
                    Some(geometry.Geometry.BytesPerSector).filter(|s| *s > 0)
                }
                // A driver may reject a buffer without room for its partition
                // and detection tails; the length above is still valid.
                _ => None,
            };
        Ok(DeviceGeometry {
            length,
            logical_sector,
        })
    }

    pub fn device_number(file: &File) -> io::Result<u32> {
        let (number, returned) =
            ioctl_out::<STORAGE_DEVICE_NUMBER>(file, IOCTL_STORAGE_GET_DEVICE_NUMBER)?;
        if (returned as usize) < size_of::<STORAGE_DEVICE_NUMBER>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "device returned a short device number record",
            ));
        }
        Ok(number.DeviceNumber)
    }

    pub fn volume_extents(file: &File) -> io::Result<Vec<DiskExtent>> {
        let (raw, returned) =
            ioctl_out::<VolumeExtents>(file, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS)?;
        let count = raw.count as usize;
        let needed = size_of::<u64>() + count.saturating_mul(size_of::<DISK_EXTENT>());
        if count == 0 || count > MAX_EXTENTS || (returned as usize) < needed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "volume returned an unusable extent list",
            ));
        }
        raw.extents
            .iter()
            .take(count)
            .map(|extent| {
                let start = u64::try_from(extent.StartingOffset);
                let length = u64::try_from(extent.ExtentLength);
                match (start, length) {
                    (Ok(start), Ok(length)) => Ok(DiskExtent {
                        disk: extent.DiskNumber,
                        start,
                        length,
                    }),
                    _ => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "volume reported a negative extent",
                    )),
                }
            })
            .collect()
    }

    /// Longest path `GetFinalPathNameByHandleW` can return, in UTF-16 units.
    const MAX_FINAL_PATH: usize = 32_768;

    pub fn final_path(file: &File) -> io::Result<std::path::PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, VOLUME_NAME_DOS,
        };
        let mut buffer = vec![0u16; MAX_FINAL_PATH];
        let capacity = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        // SAFETY: the handle is owned by `file` and open for the whole call;
        // `buffer` is a live, writable allocation of `capacity` UTF-16 units,
        // and the call writes at most that many (it returns the needed size
        // instead when the buffer is too small, checked below).
        let written = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle() as _,
                buffer.as_mut_ptr(),
                capacity,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        };
        let written = written as usize;
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if written >= buffer.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the opened file's path is longer than Windows allows",
            ));
        }
        buffer.truncate(written);
        Ok(std::ffi::OsString::from_wide(&buffer).into())
    }

    pub fn allow_extended_volume_reads(file: &File) -> io::Result<()> {
        let mut returned = 0u32;
        // SAFETY: as in `ioctl_out`; this control code takes no input and
        // writes no output, so both buffers are null with length zero.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as _,
                FSCTL_ALLOW_EXTENDED_DASD_IO,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Query the length and logical sector size of an opened disk or volume.
///
/// Fails (usually with "Incorrect function") when `file` is not a disk or
/// volume device, for example a regular file.
#[cfg(windows)]
pub fn device_geometry(file: &std::fs::File) -> std::io::Result<DeviceGeometry> {
    imp::device_geometry(file)
}

/// Let reads on a volume handle (`\\.\E:`) reach past the end of the file
/// system it holds (`FSCTL_ALLOW_EXTENDED_DASD_IO`), so the whole volume,
/// including a backup boot sector after the file system's last cluster, can
/// be imaged.  Disks do not need it and may reject it; callers ignore errors.
#[cfg(windows)]
pub fn allow_extended_volume_reads(file: &std::fs::File) -> std::io::Result<()> {
    imp::allow_extended_volume_reads(file)
}

/// The disk number of an opened physical disk (`IOCTL_STORAGE_GET_DEVICE_NUMBER`),
/// the `N` of `\\.\PhysicalDrive<N>`.  The handle may be opened with no
/// read or write access.
#[cfg(windows)]
pub fn device_number(file: &std::fs::File) -> std::io::Result<u32> {
    imp::device_number(file)
}

/// Where an opened volume (`\\.\E:`) lies on the physical disks
/// (`IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`).  The handle may be opened with
/// no read or write access.  Fails for a volume of more than 16 pieces and
/// for a handle that is not a volume.
#[cfg(windows)]
pub fn volume_extents(file: &std::fs::File) -> std::io::Result<Vec<DiskExtent>> {
    imp::volume_extents(file)
}

/// The full path of the file behind an opened handle
/// (`GetFinalPathNameByHandleW`, normalized, in the `\\?\C:\...` form that
/// `std::fs::canonicalize` also returns). The path is the one the handle was
/// opened at after every link was followed, so a check on it is a check on
/// the file actually opened (D-343).
#[cfg(windows)]
pub fn final_path(file: &std::fs::File) -> std::io::Result<std::path::PathBuf> {
    imp::final_path(file)
}
