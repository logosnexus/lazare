#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! Refuse to write recovered files, reports or logs onto the disk that is
//! being recovered (D-161).
//!
//! Writing to the disk being read reuses the very free space a deleted file
//! still sits in, so a careless `-o` can destroy the evidence the scan is
//! looking for.  Before anything is opened for writing, every output path is
//! mapped to the byte ranges it occupies on a physical disk and compared with
//! the ranges of the source device.  Any overlap stops the run unless
//! `--allow-same-device` is given.
//!
//! Only sources that are devices are checked: an image file on the same disk
//! as the output is the normal case and harmless.  When the layout cannot be
//! worked out (an unusual device stack, a network path, a platform without a
//! way to ask) the check does not refuse a valid run; since D-198 it prints a
//! `SAME_DEVICE_UNCHECKED` warning naming what it could not check.
//!
//! * Linux: the source and the output's file system are resolved through
//!   `/sys/dev/block` to (disk, byte range) pieces, following partitions and
//!   stacked devices (LVM, dm-crypt, md RAID) down to the disks under them.
//! * Windows: physical disks and volumes are resolved with
//!   `IOCTL_STORAGE_GET_DEVICE_NUMBER` and `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`.
//! * Other Unix systems: only an output on the very device named as the
//!   source is recognised; a partition of a whole-disk source is not.

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

/// One byte range of a physical disk. `end` is exclusive; `u64::MAX` means
/// "to the end of the disk".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Span {
    /// Stable name of the disk the range is on (`8:0` on Linux,
    /// `PhysicalDrive2` on Windows).
    pub(crate) disk: String,
    pub(crate) start: u64,
    pub(crate) end: u64,
}

impl Span {
    fn whole(disk: String) -> Self {
        Self {
            disk,
            start: 0,
            end: u64::MAX,
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.disk == other.disk && self.start < other.end && other.start < self.end
    }
}

/// True when any piece of `a` overlaps any piece of `b`.
pub(crate) fn spans_overlap(a: &[Span], b: &[Span]) -> bool {
    a.iter().any(|x| b.iter().any(|y| x.overlaps(y)))
}

/// Refuse when one of `outputs` (flag, path) would be written to the disk
/// area of one of the device `sources`.  Sources that are not devices, and
/// `-` for stdin, are skipped.
///
/// D-198 (S3): the check still fails open when a device's layout cannot be
/// worked out, but it no longer does so silently: each output it could not
/// check is returned as a notice for the caller to print.
pub fn refuse_outputs_on_source(
    sources: &[&Path],
    outputs: &[(&str, &Path)],
) -> Result<Vec<String>> {
    let mut unchecked = Vec::new();
    for source in sources {
        if *source == Path::new("-") || !is_device(source) {
            continue;
        }
        let Some(source_spans) = source_spans(source) else {
            unchecked.push(format!(
                "could not work out the disk layout of '{}', so Lazare cannot tell whether \
                 the outputs are on it; make sure they are on another disk",
                source.display()
            ));
            continue;
        };
        for (flag, output) in outputs {
            let Some(output_spans) = output_spans(output) else {
                unchecked.push(format!(
                    "could not tell which disk {flag} '{}' is on, so it was not checked \
                     against the source device '{}'",
                    output.display(),
                    source.display()
                ));
                continue;
            };
            if spans_overlap(&source_spans, &output_spans) {
                bail!(
                    "{flag} '{}' is on the device being recovered ('{}'); writing there can \
                     overwrite the deleted data the scan is looking for. Choose a path on \
                     another disk, or pass --allow-same-device if you are sure",
                    output.display(),
                    source.display()
                );
            }
        }
    }
    Ok(unchecked)
}

/// Whether `path` names a device rather than a regular file (D-198).
fn is_device(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path).is_ok_and(|meta| {
            let kind = meta.file_type();
            kind.is_block_device() || kind.is_char_device()
        })
    }
    #[cfg(windows)]
    {
        path.to_str()
            .is_some_and(|text| windows_device_name(text).is_some())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        false
    }
}

/// D-344 (review R8): the `\\.\NAME` or `\\?\NAME` spelling of a Windows
/// device source, or `None` for a path to a file. Forward slashes count as
/// backslashes, as they do for Windows itself; a bare drive letter (`D:`,
/// `D:\`) names that volume; `GLOBALROOT` paths are devices whose layout
/// cannot be looked up, so they get the unchecked notice. A path below a
/// volume (`\\?\D:\images\disk.img`) is a file.
#[cfg(any(windows, test))]
fn windows_device_name(text: &str) -> Option<String> {
    let unified = text.replace('/', "\\");
    let prefix = unified.get(..4).map(str::to_ascii_lowercase);
    if let Some(prefix @ (r"\\.\" | r"\\?\")) = prefix.as_deref() {
        let rest = unified.get(4..)?.trim_end_matches('\\');
        if rest.is_empty() {
            return None;
        }
        let globalroot = rest
            .get(..11)
            .is_some_and(|start| start.eq_ignore_ascii_case(r"globalroot\"));
        if rest.contains('\\') && !globalroot {
            return None;
        }
        return Some(format!("{prefix}{rest}"));
    }
    match unified.trim_end_matches('\\').as_bytes() {
        [letter, b':'] if letter.is_ascii_alphabetic() => {
            Some(format!(r"\\.\{}:", char::from(*letter)))
        }
        _ => None,
    }
}

/// The nearest part of `path` that exists: the path itself, or the closest
/// existing parent directory of a file or directory still to be created.
fn existing_ancestor(path: &Path) -> Option<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    absolute
        .ancestors()
        .find(|candidate| std::fs::symlink_metadata(candidate).is_ok())
        .map(Path::to_path_buf)
}

#[cfg(target_os = "linux")]
use linux::{output_spans, source_spans};
#[cfg(all(unix, not(target_os = "linux")))]
use other_unix::{output_spans, source_spans};
#[cfg(windows)]
use windows::{output_spans, source_spans};

#[cfg(not(any(unix, windows)))]
fn source_spans(_: &Path) -> Option<Vec<Span>> {
    None
}
#[cfg(not(any(unix, windows)))]
fn output_spans(_: &Path) -> Option<Vec<Span>> {
    None
}

/// Linux device numbers and the sysfs walk, kept free of the live system so
/// that the walk can be tested against a made-up sysfs tree.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) mod sysfs {
    use super::Span;
    use std::path::Path;

    /// Bytes per sector in sysfs `start` and `size` files, on every disk.
    const SYSFS_SECTOR: u64 = 512;
    /// Deepest device stack followed (dm on md on partition is 3).
    const MAX_DEPTH: u32 = 8;

    /// Major number of a glibc `dev_t`.
    pub(crate) fn major(dev: u64) -> u64 {
        ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0000_0fff)
    }

    /// Minor number of a glibc `dev_t`.
    pub(crate) fn minor(dev: u64) -> u64 {
        ((dev >> 12) & 0xffff_ff00) | (dev & 0x0000_00ff)
    }

    fn read_trimmed(path: &Path) -> Option<String> {
        std::fs::read_to_string(path)
            .ok()
            .map(|text| text.trim().to_string())
    }

    fn read_number(path: &Path) -> Option<u64> {
        read_trimmed(path)?.parse().ok()
    }

    /// The disk pieces under block device `major:minor`, read from the sysfs
    /// tree at `root` (normally `/sys`).  `None` when the device is unknown.
    pub(crate) fn spans(root: &Path, major: u64, minor: u64) -> Option<Vec<Span>> {
        let dir = root
            .join("dev")
            .join("block")
            .join(format!("{major}:{minor}"));
        let dir = std::fs::canonicalize(dir).ok()?;
        spans_of_dir(&dir, 0)
    }

    fn spans_of_dir(dir: &Path, depth: u32) -> Option<Vec<Span>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let name = read_trimmed(&dir.join("dev"))?;
        if dir.join("partition").exists() {
            // D-246: a partition of a stacked device (md, loop, nbd, dm) lies
            // on that device's own lower disks. Its exact place there is not
            // worked out; the whole stacked device stands for it, which can
            // only refuse more.
            let parent = dir.parent()?;
            let stacked = std::fs::read_dir(parent.join("slaves"))
                .is_ok_and(|mut entries| entries.next().is_some());
            if stacked {
                return spans_of_dir(parent, depth + 1);
            }
            let disk = read_trimmed(&parent.join("dev"))?;
            let start = read_number(&dir.join("start"))?.checked_mul(SYSFS_SECTOR)?;
            let size = read_number(&dir.join("size"))?.checked_mul(SYSFS_SECTOR)?;
            return Some(vec![Span {
                disk,
                start,
                end: start.checked_add(size)?,
            }]);
        }
        let mut lower = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir.join("slaves")) {
            for entry in entries {
                let below = std::fs::canonicalize(entry.ok()?.path()).ok()?;
                lower.extend(spans_of_dir(&below, depth + 1)?);
            }
        }
        if lower.is_empty() {
            Some(vec![Span::whole(name)])
        } else {
            Some(lower)
        }
    }

    /// The device a file system is mounted from, for a mount whose `st_dev`
    /// is not a block device (btrfs subvolumes, for example), read from the
    /// text of `/proc/self/mountinfo`.
    pub(crate) fn mount_source(mountinfo: &str, major: u64, minor: u64) -> Option<String> {
        let wanted = format!("{major}:{minor}");
        mountinfo.lines().find_map(|line| {
            let mut fields = line.split_whitespace();
            if fields.nth(2)? != wanted {
                return None;
            }
            let mut after = line.split(" - ").nth(1)?.split_whitespace();
            let source = after.nth(1)?;
            source.starts_with("/dev/").then(|| source.to_string())
        })
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{existing_ancestor, sysfs, Span};
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::path::Path;

    const SYSFS: &str = "/sys";

    pub(super) fn source_spans(source: &Path) -> Option<Vec<Span>> {
        let meta = std::fs::metadata(source).ok()?;
        if !meta.file_type().is_block_device() {
            return None;
        }
        let dev = meta.rdev();
        sysfs::spans(Path::new(SYSFS), sysfs::major(dev), sysfs::minor(dev))
    }

    pub(super) fn output_spans(output: &Path) -> Option<Vec<Span>> {
        let dev = std::fs::metadata(existing_ancestor(output)?).ok()?.dev();
        let (major, minor) = (sysfs::major(dev), sysfs::minor(dev));
        if major != 0 {
            return sysfs::spans(Path::new(SYSFS), major, minor);
        }
        // Anonymous device numbers (btrfs, overlay): find the backing device
        // of the mount instead.
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
        let device = sysfs::mount_source(&mountinfo, major, minor)?;
        source_spans(Path::new(&device))
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
mod other_unix {
    use super::{existing_ancestor, Span};
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::path::Path;

    pub(super) fn source_spans(source: &Path) -> Option<Vec<Span>> {
        let meta = std::fs::metadata(source).ok()?;
        let kind = meta.file_type();
        if !(kind.is_block_device() || kind.is_char_device()) {
            return None;
        }
        Some(vec![Span::whole(meta.rdev().to_string())])
    }

    pub(super) fn output_spans(output: &Path) -> Option<Vec<Span>> {
        let dev = std::fs::metadata(existing_ancestor(output)?).ok()?.dev();
        Some(vec![Span::whole(dev.to_string())])
    }
}

#[cfg(windows)]
mod windows {
    use super::{existing_ancestor, Span};
    use std::fs::File;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Component, Path, Prefix};

    /// `FILE_SHARE_READ | FILE_SHARE_WRITE`.
    const SHARE_READ_WRITE: u32 = 0x1 | 0x2;

    /// Open a device for queries only: no read or write access is asked
    /// for, so this works without administrator rights and never locks.
    fn open_for_query(path: &str) -> Option<File> {
        std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(SHARE_READ_WRITE)
            .open(path)
            .ok()
    }

    fn volume_spans(device: &str) -> Option<Vec<Span>> {
        let file = open_for_query(device)?;
        let extents = lazare_winio::volume_extents(&file).ok()?;
        Some(
            extents
                .into_iter()
                .map(|extent| Span {
                    disk: format!("PhysicalDrive{}", extent.disk),
                    start: extent.start,
                    end: extent.start.saturating_add(extent.length),
                })
                .collect(),
        )
    }

    pub(super) fn source_spans(source: &Path) -> Option<Vec<Span>> {
        // D-344: every spelling `is_device` accepts, in one form.
        let name = super::windows_device_name(source.to_str()?)?;
        let text = name.as_str();
        let lower = text.to_ascii_lowercase();
        let device = lower
            .strip_prefix(r"\\.\")
            .or_else(|| lower.strip_prefix(r"\\?\"))?;
        if device.starts_with("physicaldrive") {
            let file = open_for_query(text)?;
            let number = lazare_winio::device_number(&file).ok()?;
            return Some(vec![Span::whole(format!("PhysicalDrive{number}"))]);
        }
        // A volume (`\\.\E:`, `\\?\Volume{...}`), never a path inside one.
        let volume = device.trim_end_matches('\\');
        if volume.contains('\\') {
            return None;
        }
        volume_spans(text.trim_end_matches('\\'))
    }

    pub(super) fn output_spans(output: &Path) -> Option<Vec<Span>> {
        let real = std::fs::canonicalize(existing_ancestor(output)?).ok()?;
        let Some(Component::Prefix(prefix)) = real.components().next() else {
            return None;
        };
        let device = match prefix.kind() {
            Prefix::VerbatimDisk(letter) | Prefix::Disk(letter) => {
                format!(r"\\.\{}:", char::from(letter))
            }
            Prefix::Verbatim(name) => {
                let name = name.to_str()?;
                if !name.starts_with("Volume{") {
                    return None;
                }
                format!(r"\\?\{name}")
            }
            // Network shares and device namespaces other than volumes.
            _ => return None,
        };
        volume_spans(&device)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
    use super::sysfs::{self, mount_source};

    /// D-198 (S3): a device whose layout cannot be worked out (here the
    /// character device /dev/null, which sysfs does not map) is no longer
    /// skipped silently; an image file is still skipped.
    #[cfg(target_os = "linux")]
    #[test]
    fn d198_unmapped_device_is_reported_not_skipped() {
        let out = std::env::temp_dir();
        let notices = super::refuse_outputs_on_source(
            &[Path::new("/dev/null")],
            &[("--output", out.as_path())],
        )
        .unwrap();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("/dev/null"));
        let image = tempfile::NamedTempFile::new().unwrap();
        let none = super::refuse_outputs_on_source(&[image.path()], &[("--output", out.as_path())])
            .unwrap();
        assert!(none.is_empty());
    }
    use super::{spans_overlap, Span};
    #[cfg(unix)]
    use std::path::Path;

    /// D-344 (review R8): the spellings Windows accepts for a disk or volume
    /// all reach the check, and a file path below a volume does not.
    #[test]
    fn d344_windows_device_spellings_are_recognised() {
        use super::windows_device_name as name;
        for (text, want) in [
            (r"\\.\PhysicalDrive2", r"\\.\PhysicalDrive2"),
            ("//./PhysicalDrive2", r"\\.\PhysicalDrive2"),
            (r"\\.\E:\", r"\\.\E:"),
            ("//?/Volume{1234}/", r"\\?\Volume{1234}"),
            ("D:", r"\\.\D:"),
            (r"d:\", r"\\.\d:"),
            ("D:/", r"\\.\D:"),
            (
                r"\\?\GLOBALROOT\Device\Harddisk0\Partition1",
                r"\\?\GLOBALROOT\Device\Harddisk0\Partition1",
            ),
        ] {
            assert_eq!(name(text).as_deref(), Some(want), "{text}");
        }
        for text in [
            r"\\?\D:\images\disk.img",
            "D:/images/disk.img",
            "disk.img",
            r"\\.\",
            "",
            "DD:",
        ] {
            assert_eq!(name(text), None, "{text}");
        }
    }

    fn span(disk: &str, start: u64, end: u64) -> Span {
        Span {
            disk: disk.to_string(),
            start,
            end,
        }
    }

    #[test]
    fn d161_overlap_needs_the_same_disk_and_a_shared_byte() {
        let part1 = [span("8:0", 1_048_576, 2_048_576)];
        let part2 = [span("8:0", 2_048_576, 9_000_000)];
        let whole = [Span::whole("8:0".to_string())];
        let other = [Span::whole("8:16".to_string())];
        assert!(!spans_overlap(&part1, &part2));
        assert!(spans_overlap(&whole, &part2));
        assert!(spans_overlap(&part1, &part1));
        assert!(!spans_overlap(&whole, &other));
        assert!(!spans_overlap(&[], &part1));
    }

    #[test]
    fn d161_dev_t_split_matches_glibc() {
        // glibc's makedev, written out.
        let makedev = |major: u64, minor: u64| {
            ((major & 0xffff_f000) << 32)
                | ((major & 0x0fff) << 8)
                | ((minor & 0xffff_ff00) << 12)
                | (minor & 0x00ff)
        };
        assert_eq!(makedev(8, 1), 0x801);
        for (major, minor) in [(8, 1), (259, 70_000), (4_100, 300)] {
            let dev = makedev(major, minor);
            assert_eq!((sysfs::major(dev), sysfs::minor(dev)), (major, minor));
        }
    }

    #[cfg(unix)]
    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[cfg(unix)]
    fn link(root: &Path, dev: &str, target: &Path) {
        let dir = root.join("dev/block");
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(target, dir.join(dev)).unwrap();
    }

    /// A made-up sysfs: disk sda (8:0) with partitions sda1 and sda2, disk
    /// sdb (8:16), and dm-0 (253:0) stacked on sda2.
    #[cfg(unix)]
    fn fake_sysfs() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let block = root.path().join("devices/block");
        let sda = block.join("sda");
        write(&sda.join("dev"), "8:0\n");
        write(&sda.join("sda1/dev"), "8:1\n");
        write(&sda.join("sda1/partition"), "1\n");
        write(&sda.join("sda1/start"), "2048\n");
        write(&sda.join("sda1/size"), "4096\n");
        write(&sda.join("sda2/dev"), "8:2\n");
        write(&sda.join("sda2/partition"), "2\n");
        write(&sda.join("sda2/start"), "6144\n");
        write(&sda.join("sda2/size"), "8192\n");
        write(&block.join("sdb/dev"), "8:16\n");
        let dm = block.join("dm-0");
        write(&dm.join("dev"), "253:0\n");
        std::fs::create_dir_all(dm.join("slaves")).unwrap();
        std::os::unix::fs::symlink(sda.join("sda2"), dm.join("slaves/sda2")).unwrap();
        link(root.path(), "8:0", &sda);
        link(root.path(), "8:1", &sda.join("sda1"));
        link(root.path(), "8:2", &sda.join("sda2"));
        link(root.path(), "8:16", &block.join("sdb"));
        link(root.path(), "253:0", &dm);
        root
    }

    #[cfg(unix)]
    #[test]
    fn d161_sysfs_walk_maps_partitions_and_stacks_to_disk_ranges() {
        let root = fake_sysfs();
        let at = |major, minor| sysfs::spans(root.path(), major, minor).unwrap();
        assert_eq!(at(8, 0), vec![Span::whole("8:0".to_string())]);
        assert_eq!(at(8, 1), vec![span("8:0", 2048 * 512, 6144 * 512)]);
        assert_eq!(at(253, 0), vec![span("8:0", 6144 * 512, 14_336 * 512)]);
        assert!(sysfs::spans(root.path(), 9, 9).is_none());
        // Whole disk vs. one of its partitions; partition vs. its sibling;
        // a mapped device vs. the partition under it; two different disks.
        assert!(spans_overlap(&at(8, 0), &at(8, 1)));
        assert!(!spans_overlap(&at(8, 1), &at(8, 2)));
        assert!(spans_overlap(&at(253, 0), &at(8, 2)));
        assert!(!spans_overlap(&at(253, 0), &at(8, 1)));
        assert!(!spans_overlap(&at(8, 0), &at(8, 16)));
    }

    /// D-246: md0 (9:0) is stacked on sdb, and md0p1 (259:0) is one of its
    /// partitions; the partition stands on sdb, not on a disk named md0.
    #[cfg(unix)]
    #[test]
    fn d246_partition_of_a_stacked_device_maps_to_the_lower_disk() {
        let root = fake_sysfs();
        let block = root.path().join("devices/block");
        let md = block.join("md0");
        write(&md.join("dev"), "9:0\n");
        std::fs::create_dir_all(md.join("slaves")).unwrap();
        std::os::unix::fs::symlink(block.join("sdb"), md.join("slaves/sdb")).unwrap();
        write(&md.join("md0p1/dev"), "259:0\n");
        write(&md.join("md0p1/partition"), "1\n");
        write(&md.join("md0p1/start"), "2048\n");
        write(&md.join("md0p1/size"), "4096\n");
        link(root.path(), "9:0", &md);
        link(root.path(), "259:0", &md.join("md0p1"));
        let at = |major, minor| sysfs::spans(root.path(), major, minor).unwrap();
        assert_eq!(at(259, 0), vec![Span::whole("8:16".to_string())]);
        assert!(spans_overlap(&at(259, 0), &at(8, 16)));
        assert!(!spans_overlap(&at(259, 0), &at(8, 0)));
    }

    #[test]
    fn d161_mountinfo_names_the_backing_device_of_an_anonymous_mount() {
        let text = "29 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw\n\
                    41 29 0:42 /@home /home rw shared:20 - btrfs /dev/nvme0n1p3 rw,ssd\n\
                    50 29 0:51 / /run rw - tmpfs tmpfs rw\n";
        assert_eq!(mount_source(text, 0, 42).as_deref(), Some("/dev/nvme0n1p3"));
        assert_eq!(mount_source(text, 0, 51), None);
        assert_eq!(mount_source(text, 0, 99), None);
    }
}
