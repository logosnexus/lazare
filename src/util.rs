#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Hash a byte slice with SHA-256 and return lowercase hexadecimal.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finalize())
}

/// Hash a logical output that ends with a repair suffix without building a
/// second owned copy of the carved bytes.
pub fn sha256_hex_with_suffix(data: &[u8], suffix: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.update(suffix);
    hex(&h.finalize())
}

/// D-819: true when every byte of `data` is `byte`.
///
/// Meant for whole pages and clusters. A comparison of two slices is a call to
/// `memcmp` of the C library, and the one in the static Linux builds looks at
/// one byte at a time; this loop is compiled to vector instructions.
pub fn is_filled_with(data: &[u8], byte: u8) -> bool {
    let (blocks, rest) = data.as_chunks::<64>();
    blocks
        .iter()
        .all(|block| block.iter().fold(0, |diff, &b| diff | (b ^ byte)) == 0)
        && rest.iter().all(|&b| b == byte)
}

/// H-58: create a new private temporary file next to `path`.
///
/// `create_new` is `O_CREAT | O_EXCL`, so an existing entry — including a
/// symlink planted at a guessed name — is never followed or truncated. The
/// random suffix makes the name unpredictable; on a collision a fresh name is
/// tried, so a stale file from a crashed run cannot block the same path.
pub fn create_private_temp(path: &Path) -> Result<(PathBuf, File)> {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("tmp");
    let pid = std::process::id();
    for _ in 0..8 {
        let tmp = path.with_extension(format!("{extension}.tmp{pid}-{:016x}", random_u64()));
        match open_create_new(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot create temporary file '{}'", tmp.display()))
            }
        }
    }
    bail!(
        "cannot create a unique temporary file next to '{}'",
        path.display()
    )
}

/// D-440: create `path` owner-only, failing if it exists.
pub fn create_private_file(path: &Path) -> Result<File> {
    open_create_new(path).with_context(|| format!("cannot create '{}'", path.display()))
}

/// H-38/D-143: replace `final_path` with a finished temporary file.
///
/// `std::fs::rename` replaces an existing file atomically on POSIX and, through
/// `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`, on Windows too. Removing the old
/// file first would open a window in which a crash leaves neither copy and in
/// which another process can plant an entry at the final name (LZ-07).
pub fn publish_file(tmp: &Path, final_path: &Path) -> Result<()> {
    std::fs::rename(tmp, final_path).with_context(|| {
        format!(
            "cannot rename '{}' to '{}'",
            tmp.display(),
            final_path.display()
        )
    })
}

/// H-38: flush one directory entry table after the renames in a batch.
#[cfg(unix)]
pub fn sync_directory(dir: &Path) -> Result<()> {
    let handle = File::open(dir)
        .with_context(|| format!("cannot open output directory '{}'", dir.display()))?;
    handle
        .sync_all()
        .with_context(|| format!("cannot flush output directory '{}'", dir.display()))
}

/// Directory entries cannot be flushed through `std` on this platform; the
/// file data itself is still flushed before the rename.
#[cfg(not(unix))]
pub fn sync_directory(_dir: &Path) -> Result<()> {
    Ok(())
}

/// D-144 (LZ-15): flush the directory that holds `path` after it was renamed
/// into place, so the new name survives a power loss.
pub fn sync_parent(path: &Path) -> Result<()> {
    sync_directory(parent_or_dot(path))
}

/// The directory that holds `path`. D-181 (M8): a bare name such as
/// `disk.001` has the empty path as its parent, which no directory call
/// accepts; it is the current directory.
pub fn parent_or_dot(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// D-525: open an input file for reading only when it is a regular file.
///
/// A FIFO named as an input would block the open (and the run) forever and a
/// device would stream without end, so the file is opened without blocking
/// and checked through the opened handle. With `follow_link` false the last
/// component must not be a symbolic link either (on Unix the open itself
/// refuses it, so a link swapped in after a check is never followed).
pub fn open_regular_file(path: &Path, follow_link: bool) -> io::Result<File> {
    let file = open_for_check(path, follow_link)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

/// D-648: open a disk image, which may also be a block or character device,
/// for reading. A FIFO would block the open (and the run, Ctrl-C included)
/// until something wrote to it, and a socket is no image, so on Unix the
/// file is opened without blocking, both are refused through the opened
/// handle, and blocking reads are restored for what is kept. Links are
/// followed (`/dev/disk/by-id/...` names are links).
pub fn open_image_file(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Through `OpenOptions` (`openat`, `O_CLOEXEC`) as before, with only
        // `O_NONBLOCK` added.
        let nonblock = i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or(0);
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nonblock)
            .open(path)?;
        refuse_stream(&file)?;
        clear_nonblock(&file)?;
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        File::open(path)
    }
}

/// D-648: what a FIFO or socket is refused as, where a file or a device is
/// expected.
pub const NOT_A_FILE_OR_DEVICE: &str = "a FIFO or socket, not a file or a device";

/// D-648: refuse an opened FIFO or socket.
#[cfg(unix)]
pub fn refuse_stream(file: &File) -> io::Result<()> {
    use std::os::unix::fs::FileTypeExt;
    let kind = file.metadata()?.file_type();
    if kind.is_fifo() || kind.is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            NOT_A_FILE_OR_DEVICE,
        ));
    }
    Ok(())
}

/// D-648: make reads and writes on a file opened with `O_NONBLOCK` block
/// again (a terminal or another character device would otherwise answer
/// `EAGAIN`).
#[cfg(unix)]
pub fn clear_nonblock(file: &File) -> io::Result<()> {
    use rustix::fs::OFlags;
    let flags = rustix::fs::fcntl_getfl(file)?;
    rustix::fs::fcntl_setfl(file, flags.difference(OFlags::NONBLOCK))?;
    Ok(())
}

#[cfg(unix)]
fn open_for_check(path: &Path, follow_link: bool) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    let mut flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    if !follow_link {
        flags |= OFlags::NOFOLLOW;
    }
    match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => Ok(File::from(fd)),
        Err(rustix::io::Errno::LOOP) if !follow_link => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a symbolic link, which is not followed",
        )),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
fn open_for_check(path: &Path, follow_link: bool) -> io::Result<File> {
    let meta = if follow_link {
        std::fs::metadata(path)?
    } else {
        std::fs::symlink_metadata(path)?
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a symbolic link, which is not followed",
        ));
    }
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    File::open(path)
}

fn open_create_new(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(OUTPUT_FILE_MODE);
    }
    options.open(path)
}

/// H-58: an unpredictable 64-bit suffix for a temporary name. `RandomState`
/// is seeded from the OS; no new dependency is needed.
fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::hash::RandomState::new().build_hasher().finish()
}

/// D-196 (S4): carved files are owner-only (`0o600` before the umask). They
/// are recovered evidence, often someone's private photos or documents.
pub const OUTPUT_FILE_MODE: u32 = 0o600;

/// D-196 (S4): directories a run creates are owner-only (`0o700` before the
/// umask), so another local user cannot list or read recovered files.
pub const OUTPUT_DIR_MODE: u32 = 0o700;

/// D-121/D-196: create `path` and any missing parents with mode
/// [`OUTPUT_DIR_MODE`] (before the umask is applied).
///
/// `create_dir_all` asks for `0o777`, so under the user-private-group
/// `umask 002` of Debian, Ubuntu, Kali and Fedora every directory a run created
/// was `0775` and tripped its own `OUTPUT_DIR_INSECURE` warning. A umask can
/// still narrow the mode (`077` gives `0700`); it can no longer leave a
/// directory that lazare created group-writable. An existing directory is left
/// as it is.
pub fn create_output_dir_all(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(OUTPUT_DIR_MODE)
            .create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

/// D-195 (S1): create the directories of `path` below `base` one level at a
/// time, refusing any component below `base` that is a symlink or not a
/// directory. `create_dir_all` follows an existing `part1` symlink, so a
/// shared output directory could redirect recovered files elsewhere. `base`
/// itself is created and checked by the caller.
pub fn create_dir_beneath(base: &Path, path: &Path) -> io::Result<()> {
    let Ok(rest) = path.strip_prefix(base) else {
        return create_output_dir_all(path);
    };
    let mut current = base.to_path_buf();
    for component in rest.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "output path component '{}' is not a plain name",
                    component.as_os_str().to_string_lossy()
                ),
            ));
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if let Err(err) = create_one_dir(&current) {
                    if err.kind() != io::ErrorKind::AlreadyExists {
                        return Err(err);
                    }
                }
            }
            Err(err) => return Err(err),
        }
        let meta = std::fs::symlink_metadata(&current)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::other(format!(
                "refusing output directory '{}': it is a symlink or not a directory",
                current.display()
            )));
        }
    }
    Ok(())
}

fn create_one_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(OUTPUT_DIR_MODE)
            .create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)
    }
}

/// Encode bytes as lowercase hexadecimal.
pub fn hex(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(data.len() * 2);
    for b in data {
        s.push(HEX.get((b >> 4) as usize).copied().unwrap_or(b'0') as char);
        s.push(HEX.get((b & 0x0f) as usize).copied().unwrap_or(b'0') as char);
    }
    s
}

/// Decode `N` bytes of hexadecimal (either case), as written by [`hex`].
pub fn unhex<const N: usize>(text: &str) -> Result<[u8; N]> {
    let digits = text.as_bytes();
    ensure!(
        digits.len() == N * 2,
        "expected {} hex digits, got {}",
        N * 2,
        digits.len()
    );
    ensure!(digits.iter().all(u8::is_ascii_hexdigit), "not hexadecimal");
    let mut out = [0u8; N];
    for (slot, pair) in out.iter_mut().zip(digits.as_chunks::<2>().0) {
        let pair = std::str::from_utf8(pair.as_slice()).context("not hexadecimal")?;
        *slot = u8::from_str_radix(pair, 16).context("not hexadecimal")?;
    }
    Ok(out)
}

/// Format a byte count for humans, using binary units.
pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i + 1 < UNITS.len() {
        v /= 1024.0;
        i += 1;
    }
    let unit = UNITS.get(i).copied().unwrap_or("B");
    if v >= 100.0 {
        format!("{v:.0} {unit}")
    } else if v >= 10.0 {
        format!("{v:.1} {unit}")
    } else {
        format!("{v:.2} {unit}")
    }
}

/// Format a duration in milliseconds for humans.
pub fn human_duration(ms: u128) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.2} s", ms as f64 / 1000.0)
    } else {
        let m = ms / 60_000;
        let s = (ms % 60_000) as f64 / 1000.0;
        format!("{m} min {s:.1} s")
    }
}

/// Current Unix time in seconds.
pub fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Current UTC time as an ISO-8601 string with second precision.
pub fn iso8601_utc(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Convert days since 1970-01-01 to a proleptic Gregorian date.
///
/// This is the well-known Howard Hinnant algorithm; it avoids pulling in a
/// date/time crate for one timestamp field.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

/// Parse a size with optional binary suffix (`K`, `KiB`, `M`, `MiB`, …).
pub fn parse_size(text: &str) -> Result<u64, String> {
    // D-143 (LZ-10): exact decimal arithmetic. The old `f64` path accepted
    // any number of digits and saturated to `u64::MAX` on the cast, so an
    // impossible `--max-memory` was taken as "no limit" without a word.
    let t = text.trim();
    if t.is_empty() {
        return Err("empty size".to_string());
    }
    let digits_end = t
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '_')
        .unwrap_or(t.len());
    let num = t[..digits_end].replace('_', "");
    let suffix = t[digits_end..].trim().to_ascii_lowercase();
    let mult: u128 = match suffix.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return Err(format!("unknown size suffix '{suffix}'")),
    };
    let invalid = || format!("invalid number in size: {text}");
    let (whole, fraction) = num.split_once('.').unwrap_or((num.as_str(), ""));
    if (whole.is_empty() && fraction.is_empty()) || fraction.contains('.') {
        return Err(invalid());
    }
    let too_large = || format!("size is too large: {text} (largest is {} bytes)", u64::MAX);
    let mut bytes: u128 = 0;
    for digit in whole.bytes() {
        bytes = bytes
            .checked_mul(10)
            .and_then(|v| v.checked_add(u128::from(digit - b'0')))
            .filter(|v| *v <= u128::from(u64::MAX))
            .ok_or_else(too_large)?;
    }
    bytes = bytes.checked_mul(mult).ok_or_else(too_large)?;
    // Up to 18 fractional digits keep `numerator * mult` far inside u128;
    // further digits cannot change a whole-byte result for these multipliers.
    let fraction = fraction.get(..fraction.len().min(18)).unwrap_or(fraction);
    if !fraction.is_empty() {
        let scale = 10u128.pow(u32::try_from(fraction.len()).unwrap_or(18));
        let numerator: u128 = fraction.parse().map_err(|_| invalid())?;
        // Round half up, as `f64::round` did for these non-negative values.
        bytes = bytes
            .checked_add((numerator * mult * 2 + scale) / (scale * 2))
            .ok_or_else(too_large)?;
    }
    u64::try_from(bytes).map_err(|_| too_large())
}

/// Parse a duration (D-157): a whole number with an optional unit `ms`, `s`,
/// `m` or `h`. A bare number is seconds, so every duration option reads the
/// same way.
pub fn parse_duration(text: &str) -> Result<std::time::Duration, String> {
    let t = text.trim();
    let digits_end = t
        .find(|c: char| !c.is_ascii_digit() && c != '_')
        .unwrap_or(t.len());
    let num = t[..digits_end].replace('_', "");
    if num.is_empty() {
        return Err(format!(
            "invalid duration: {text} (examples: 500ms, 30s, 10m, 2h)"
        ));
    }
    let unit_ms: u64 = match t[digits_end..].trim().to_ascii_lowercase().as_str() {
        "ms" => 1,
        "" | "s" => 1_000,
        "m" | "min" => 60_000,
        "h" => 3_600_000,
        other => {
            return Err(format!(
                "unknown duration unit '{other}' (use ms, s, m or h)"
            ))
        }
    };
    num.parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(unit_ms))
        .map(std::time::Duration::from_millis)
        .ok_or_else(|| format!("duration is too large: {text}"))
}

/// Return file size and mtime (Unix seconds) without opening the file.
///
/// D-136: a Windows disk or volume (`\\.\PhysicalDrive2`) cannot be
/// `stat`ed; its identity is its device length, with no mtime.
pub fn file_identity(path: &Path) -> Result<(u64, Option<u64>)> {
    let meta = std::fs::metadata(path);
    #[cfg(windows)]
    if !meta.as_ref().is_ok_and(std::fs::Metadata::is_file) {
        if let Some(len) = crate::io::device_len(path) {
            return Ok((len, None));
        }
    }
    let meta = meta.with_context(|| format!("cannot stat '{}'", path.display()))?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    Ok((meta.len(), mtime))
}

/// Merge overlapping or physically adjacent extents (sorted by offset).
///
/// The merge runs in place, so a large free-space list is never copied
/// (D-175).
pub fn merge_extents(mut extents: Vec<Extent>) -> Vec<Extent> {
    extents.retain(|e| e.len > 0);
    if !extents.is_sorted_by_key(|e| e.offset) {
        extents.sort_by_key(|e| e.offset);
    }
    let mut kept = 0usize;
    for index in 0..extents.len() {
        let Some(e) = extents.get(index).copied() else {
            break;
        };
        if let Some(last) = kept.checked_sub(1).and_then(|k| extents.get_mut(k)) {
            if e.offset <= last.end() {
                let end = last.end().max(e.end());
                last.len = end.saturating_sub(last.offset);
                continue;
            }
        }
        if let Some(slot) = extents.get_mut(kept) {
            *slot = e;
        }
        kept += 1;
    }
    extents.truncate(kept);
    extents
}

/// Complement of `free` within `[start, start + len)`.
///
/// `free` may be in any order: input that is not sorted by offset is merged
/// first, so a parser that forgets to merge cannot turn allocated space into
/// free space (D-172).
pub fn complement_extents(start: u64, len: u64, free: &[Extent]) -> Vec<Extent> {
    if !free.is_sorted_by_key(|e| e.offset) {
        return complement_extents(start, len, &merge_extents(free.to_vec()));
    }
    let end = start.saturating_add(len);
    let mut out = Vec::new();
    let mut cur = start;
    for e in free {
        let e_end = e.offset.saturating_add(e.len).min(end);
        if e.offset > cur {
            out.push(Extent {
                offset: cur,
                len: e.offset.min(end).saturating_sub(cur),
            });
        }
        cur = cur.max(e_end);
        if cur >= end {
            break;
        }
    }
    if cur < end {
        out.push(Extent {
            offset: cur,
            len: end.saturating_sub(cur),
        });
    }
    out
}

/// `base` minus every byte covered by `cut`.  Both lists may be in any order
/// and may overlap; the result is sorted and merged (D-172).
pub fn subtract_extents(base: Vec<Extent>, cut: Vec<Extent>) -> Vec<Extent> {
    let base = merge_extents(base);
    let cut = merge_extents(cut);
    let mut out = Vec::with_capacity(base.len());
    let mut cuts = cut.iter().peekable();
    for part in base {
        let mut cur = part.offset;
        let end = part.end();
        while let Some(c) = cuts.peek() {
            if c.end() <= cur {
                cuts.next();
                continue;
            }
            if c.offset >= end {
                break;
            }
            if c.offset > cur {
                out.push(Extent {
                    offset: cur,
                    len: c.offset - cur,
                });
            }
            cur = cur.max(c.end());
            if c.end() > end {
                break;
            }
            cuts.next();
        }
        if cur < end {
            out.push(Extent {
                offset: cur,
                len: end - cur,
            });
        }
    }
    out
}

/// A half-open byte range `[offset, offset + len)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Extent {
    /// Absolute byte offset in the image.
    pub offset: u64,
    /// Length in bytes.
    pub len: u64,
}

impl Extent {
    /// Exclusive end offset, saturating on overflow.
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.len)
    }

    /// Whether `offset` lies inside this extent.
    pub fn contains(&self, offset: u64) -> bool {
        offset >= self.offset && offset < self.end()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;

    /// D-195 (S1): a `part1` symlink planted in the output directory is
    /// refused, and nothing is created where it points.
    #[cfg(unix)]
    #[test]
    fn d195_symlinked_component_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), base.path().join("part1")).unwrap();
        let target = base.path().join("part1").join("sub");
        assert!(create_dir_beneath(base.path(), &target).is_err());
        assert!(!elsewhere.path().join("sub").exists());
        let plain = base.path().join("part2").join("sub");
        create_dir_beneath(base.path(), &plain).unwrap();
        assert!(plain.is_dir());
        create_dir_beneath(base.path(), &plain).unwrap();
    }

    /// D-819: one other byte anywhere is seen, in whole blocks and behind them.
    #[test]
    fn d819_is_filled_with_sees_every_byte() {
        for byte in [0u8, 0x5A, 0xFF] {
            for len in [0usize, 1, 63, 64, 65, 200] {
                let mut data = vec![byte; len];
                assert!(is_filled_with(&data, byte), "{len} x {byte:#x}");
                for at in 0..len {
                    for other in [byte ^ 1, byte ^ 0x80, !byte] {
                        data[at] = other;
                        assert!(!is_filled_with(&data, byte), "{at} of {len}: {other:#x}");
                    }
                    data[at] = byte;
                }
            }
        }
    }

    fn ext(offset: u64, len: u64) -> Extent {
        Extent { offset, len }
    }

    /// D-172: subtraction handles overlaps and any input order.
    #[test]
    fn d172_subtract_extents_removes_every_cut_byte() {
        let base = vec![ext(100, 100), ext(0, 50)];
        let cut = vec![ext(150, 10), ext(40, 70), ext(190, 100)];
        assert_eq!(
            subtract_extents(base, cut),
            vec![ext(0, 40), ext(110, 40), ext(160, 30)]
        );
        assert!(subtract_extents(vec![ext(0, 10)], vec![ext(0, 10)]).is_empty());
        assert_eq!(subtract_extents(vec![ext(0, 10)], vec![]), vec![ext(0, 10)]);
    }

    /// D-172 (Low #17): unsorted free lists no longer turn allocated space free.
    #[test]
    fn d172_complement_accepts_unsorted_input() {
        let free = [ext(60, 10), ext(10, 10)];
        assert_eq!(
            complement_extents(0, 100, &free),
            vec![ext(0, 10), ext(20, 40), ext(70, 30)]
        );
    }

    #[test]
    fn d157_durations_take_a_unit_and_default_to_seconds() {
        use std::time::Duration;
        assert_eq!(parse_duration("30").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(parse_duration("2h").unwrap(), Duration::from_secs(7200));
        assert_eq!(parse_duration(" 5 s ").unwrap(), Duration::from_secs(5));
        assert!(parse_duration("1.5s").is_err());
        assert!(parse_duration("s").is_err());
        assert!(parse_duration("5d").is_err());
        assert!(parse_duration("99999999999999999999h").is_err());
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert_eq!(parse_size("4K").unwrap(), 4096);
        assert_eq!(parse_size("1.5 MiB").unwrap(), 1_572_864);
        assert!(parse_size("nope").is_err());
    }

    #[test]
    fn d143_parse_size_is_exact_and_rejects_overflow() {
        assert_eq!(parse_size("0.5k").unwrap(), 512);
        assert_eq!(parse_size(".25K").unwrap(), 256);
        assert_eq!(parse_size("1_000").unwrap(), 1000);
        assert_eq!(parse_size("0.0001").unwrap(), 0);
        assert_eq!(parse_size("1.5").unwrap(), 2);
        assert_eq!(parse_size("18446744073709551615").unwrap(), u64::MAX);
        assert_eq!(
            parse_size("16777215.999999 TiB").unwrap(),
            18_446_744_073_708_452_104
        );
        for bad in [
            "18446744073709551616",
            "999999999999999999999999999999",
            "16777216T",
            "1.2.3",
            ".",
            "1e3",
        ] {
            assert!(parse_size(bad).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn formats_iso_time() {
        assert_eq!(iso8601_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn merges_and_complements() {
        let m = merge_extents(vec![
            Extent { offset: 10, len: 0 },
            Extent { offset: 0, len: 10 },
            Extent { offset: 20, len: 5 },
            Extent {
                offset: 10,
                len: 10,
            },
        ]);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].offset, 0);
        assert_eq!(m[0].len, 25);

        let c = complement_extents(
            0,
            100,
            &[Extent {
                offset: 10,
                len: 20,
            }],
        );
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].offset, 0);
        assert_eq!(c[0].len, 10);
        assert_eq!(c[1].offset, 30);
        assert_eq!(c[1].len, 70);
    }
}
