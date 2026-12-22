//! Concatenated raw image segments (`.001`, `.002`, ...).

// H-11: hostile container fields must be handled with checked access.
#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use crate::io::{ImageSource, RawFile};
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// Several raw files presented as one contiguous image.
pub struct SplitRaw {
    files: Vec<RawFile>,
    paths: Vec<PathBuf>,
    starts: Vec<u64>,
    len: u64,
    missing: Vec<u64>,
    /// D-223: the lowest segment number present, where the image starts.
    first: u64,
}

impl SplitRaw {
    /// Discover the segment set containing `path` and open it read-only.
    ///
    /// The segment number is the numeric file extension.  Every numeric
    /// sibling with the same stem is inspected; the image is the contiguous
    /// run starting at the lowest number.  A later segment across a gap is
    /// never concatenated or guessed (H-36, §9 Q17).
    pub fn open(path: &Path) -> Result<Self> {
        let Discovered {
            paths,
            missing,
            first,
        } = discover(path)?;
        let mut files = Vec::with_capacity(paths.len());
        let mut starts = Vec::with_capacity(paths.len());
        let mut len = 0u64;
        for p in &paths {
            let file = RawFile::open(p)?;
            starts.push(len);
            len = len
                .checked_add(file.len())
                .context("split image size overflow")?;
            files.push(file);
        }
        if len == 0 {
            bail!("split image '{}' is empty", path.display());
        }
        Ok(Self {
            files,
            paths,
            starts,
            len,
            missing,
            first,
        })
    }

    /// D-223 (Low 22): the segment number the image starts at.
    pub(crate) fn first_segment(&self) -> u64 {
        self.first
    }

    /// Backing files tracked for source-change detection.
    pub(crate) fn source_paths(&self) -> Vec<PathBuf> {
        self.paths.clone()
    }

    /// Segment numbers missing before the first gap, in ascending order,
    /// including (D-223) any missing before the lowest one present; at most
    /// [`MAX_LISTED_MISSING`] are listed.
    pub(crate) fn missing_segments(&self) -> &[u64] {
        &self.missing
    }
}

impl ImageSource for SplitRaw {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            if pos >= self.len {
                break;
            }
            let idx = segment_index(&self.starts, pos).ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "split index out of range")
            })?;
            let start = *self.starts.get(idx).ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "split index out of range")
            })?;
            let within = pos - start;
            let file = self.files.get(idx).ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "split segment out of range")
            })?;
            let target = buf.get_mut(done..).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "split read destination")
            })?;
            let n = file.read_at(within, target)?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(done)
    }
}

/// D-535 (N-I2): the segment that holds `pos`: the last one that starts at
/// or before it. An empty segment shares its start with the next one, so it
/// is never chosen while a later segment holds `pos` (a binary search could
/// land on it and end the read early). `open` refuses an empty segment today
/// (`RawFile::open`); this keeps the read right if that ever changes.
fn segment_index(starts: &[u64], pos: u64) -> Option<usize> {
    starts.partition_point(|&start| start <= pos).checked_sub(1)
}

/// Whether `path` uses the conventional numeric split-file extension.
pub(crate) fn looks_like_split(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => !ext.is_empty() && ext.len() <= 6 && ext.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// D-223: the most missing segment numbers listed in a warning.
const MAX_LISTED_MISSING: usize = 64;

struct Discovered {
    paths: Vec<PathBuf>,
    missing: Vec<u64>,
    first: u64,
}

/// D-224 (Low 23): only regular files (after following a link) are segments.
/// A FIFO would block the open and a directory would add a bogus length.
fn is_regular(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// D-245: how well a segment file matches the one the user named; lower wins.
fn segment_rank(candidate: &Path, named: &Path) -> (bool, bool, std::ffi::OsString) {
    let width = |p: &Path| p.extension().map_or(0, std::ffi::OsStr::len);
    (
        candidate.file_name() != named.file_name(),
        width(candidate) != width(named),
        candidate.file_name().unwrap_or_default().to_os_string(),
    )
}

fn discover(path: &Path) -> Result<Discovered> {
    if !looks_like_split(path) {
        bail!(
            "split image '{}' needs a numeric extension such as .001",
            path.display()
        );
    }
    // D-181: compare names, not paths, so a bare name matches the entries
    // of `.`, whose paths start with `./`.
    let stem = path.file_name().map(|n| Path::new(n).with_extension(""));
    let parent = crate::util::parent_or_dot(path);
    let mut siblings: BTreeMap<u64, PathBuf> = BTreeMap::new();
    let entries = std::fs::read_dir(parent)
        .with_context(|| format!("cannot list split segment directory '{}'", parent.display()))?;
    for entry in entries {
        let entry = entry.context("cannot read split segment directory entry")?;
        let candidate = entry.path();
        if Some(Path::new(&entry.file_name()).with_extension("")) != stem {
            continue;
        }
        let Some(ext) = candidate.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if ext.is_empty() || ext.len() > 6 || !ext.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(number) = ext.parse::<u64>() {
            if !is_regular(&candidate) {
                if entry.file_name() == path.file_name().unwrap_or_default() {
                    bail!(
                        "split image segment '{}' is not a regular file",
                        path.display()
                    );
                }
                continue;
            }
            // D-245: `disk.001` and `disk.01` are both segment 1. The file
            // named on the command line wins, then the one whose extension
            // has its width, then the first name; never directory order.
            match siblings.entry(number) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(candidate);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    if segment_rank(&candidate, path) < segment_rank(slot.get(), path) {
                        slot.insert(candidate);
                    }
                }
            }
        }
    }
    if siblings.is_empty() {
        bail!("split image segment '{}' does not exist", path.display());
    }

    let present: Vec<u64> = siblings.keys().copied().collect();
    let mut paths = Vec::new();
    let Some(&first) = present.first() else {
        bail!("split image segment '{}' does not exist", path.display());
    };
    let mut expected = first;
    for (&number, candidate) in &siblings {
        if number != expected {
            break;
        }
        paths.push(candidate.clone());
        expected = number
            .checked_add(1)
            .context("split segment number overflow")?;
    }

    let last = present.last().copied().unwrap_or(first);
    let mut missing = Vec::new();
    // D-223 (Low 22): numbering starts at 0 or 1, so segments below the
    // lowest one present are missing too, and the image starts mid-disk.
    if first > 1 {
        missing.extend((1..first).take(MAX_LISTED_MISSING));
    }
    if let Some(&first_present) = present.first() {
        let mut n = first_present;
        while n <= last && missing.len() < MAX_LISTED_MISSING {
            if !siblings.contains_key(&n) {
                missing.push(n);
            }
            match n.checked_add(1) {
                Some(next) => n = next,
                None => break,
            }
        }
    }
    Ok(Discovered {
        paths,
        missing,
        first,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn numeric_extension_is_detected() {
        assert!(looks_like_split(Path::new("disk.001")));
        assert!(looks_like_split(Path::new("disk.00012")));
        assert!(!looks_like_split(Path::new("disk.img")));
        assert!(!looks_like_split(Path::new("disk.E01")));
    }

    #[test]
    fn d535_an_empty_segment_is_never_the_one_read() {
        // Segments of 10, 0 and 20 bytes.
        let starts = [0, 10, 10];
        assert_eq!(segment_index(&starts, 0), Some(0));
        assert_eq!(segment_index(&starts, 9), Some(0));
        assert_eq!(segment_index(&starts, 10), Some(2));
        assert_eq!(segment_index(&starts, 29), Some(2));
        // An empty segment is refused at open, with its name.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("t.001"), [1u8; 10]).unwrap();
        std::fs::write(dir.path().join("t.002"), []).unwrap();
        std::fs::write(dir.path().join("t.003"), [3u8; 20]).unwrap();
        let error = SplitRaw::open(&dir.path().join("t.001")).err().unwrap();
        assert!(format!("{error:#}").contains("t.002"), "{error:#}");
    }

    #[test]
    fn d223_missing_leading_segments_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        for n in ["003", "004"] {
            std::fs::write(dir.path().join(format!("disk.{n}")), [1u8; 512]).unwrap();
        }
        let image = SplitRaw::open(&dir.path().join("disk.003")).unwrap();
        assert_eq!(image.first_segment(), 3);
        assert_eq!(image.missing_segments(), &[1, 2]);
    }

    #[test]
    fn d224_a_directory_sibling_is_not_a_segment() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("disk.001"), [1u8; 512]).unwrap();
        std::fs::create_dir(dir.path().join("disk.002")).unwrap();
        let image = SplitRaw::open(&dir.path().join("disk.001")).unwrap();
        assert_eq!(image.len(), 512);
        assert_eq!(image.missing_segments(), &[] as &[u64]);
        assert!(SplitRaw::open(&dir.path().join("disk.002")).is_err());
    }
}
