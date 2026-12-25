//! D-795: whether a carved file inside a larger complete one is stored in it.
//!
//! Lying inside the range is not enough. A fragmented PDF is complete as soon
//! as some `%%EOF` follows it, and what lies between its pieces are files of
//! their own; dropping them as embedded lost them. Only the child's position
//! can show that the parent stores it, and it does so without decoding
//! anything.

use super::*;
use std::collections::BTreeMap;

/// Marker segments looked at before a JPEG's first scan. Real files have a few
/// dozen; the bound keeps a run of fill bytes from costing a read each.
const MAX_JPEG_SEGMENTS: usize = 4096;

/// Answers "does this parent store that child?" for one list of candidates.
pub(super) struct Embedding<'a> {
    source: &'a dyn ImageSource,
    /// The first scan of each JPEG parent, by its index in the list.
    first_scans: HashMap<usize, Option<u64>>,
}

impl<'a> Embedding<'a> {
    pub(super) fn new(source: &'a dyn ImageSource) -> Self {
        Self {
            source,
            first_scans: HashMap::new(),
        }
    }

    /// True when a file at `child_start`, inside the complete file `parent`
    /// (number `index` of the list), lies where that format stores files. A
    /// position that cannot be read proves nothing, so the child is kept.
    pub(super) fn holds(&mut self, index: usize, parent: &CarvedData, child_start: u64) -> bool {
        let start = parent.candidate.offset;
        let relative = child_start.saturating_sub(start);
        match parent.candidate.kind {
            // An image or an attachment is the data of a stream object.
            FileType::Pdf => follows_stream_keyword(self.source, start, child_start),
            // A thumbnail or preview lies in a marker segment. The scan data
            // after them is one coded stream with no place for a file.
            FileType::Jpeg => {
                let end = parent.analysis.end as u64;
                self.first_scans
                    .entry(index)
                    .or_insert_with(|| first_scan(self.source, start, end))
                    .is_some_and(|scan| relative < scan)
            }
            // A chunk whose CRC matches has no foreign bytes in it.
            FileType::Png => !parent
                .analysis
                .integrity_checks
                .iter()
                .any(|check| check.name == "chunk_crc" && check.ok == Some(false)),
            // Every database page starts with a header or a page number.
            FileType::Sqlite => sqlite_page_size(self.source, start)
                .is_some_and(|page| !relative.is_multiple_of(page)),
            // Archive entries, RAR blocks and MP4 boxes follow one another
            // without gaps, so a complete one has no foreign bytes in it.
            _ => true,
        }
    }
}

/// `stream` and an end of line just before `at`, but not `endstream`.
fn follows_stream_keyword(source: &dyn ImageSource, start: u64, at: u64) -> bool {
    let mut before = [0u8; b"endstream\r\n".len()];
    let len = at.saturating_sub(start).min(before.len() as u64);
    let Some(before) = before.get_mut(..len as usize) else {
        return false;
    };
    if read_exact_at(source, before, at.saturating_sub(len)).is_err() {
        return false;
    }
    [&b"\r\n"[..], b"\n", b"\r"]
        .iter()
        .find_map(|eol| before.strip_suffix(*eol))
        .is_some_and(|line| line.ends_with(b"stream") && !line.ends_with(b"endstream"))
}

/// Offset of the first SOS marker of the JPEG at `start`, found by walking
/// its marker segments; `None` when the walk leaves the file or takes too
/// long.
fn first_scan(source: &dyn ImageSource, start: u64, len: u64) -> Option<u64> {
    let mut at = 2u64;
    for _ in 0..MAX_JPEG_SEGMENTS {
        if at.saturating_add(4) > len {
            return None;
        }
        let mut head = [0u8; 4];
        read_exact_at(source, &mut head, start.checked_add(at)?).ok()?;
        at = match head {
            [0xFF, 0xDA, ..] => return Some(at),
            [0xFF, 0xFF, ..] => at.saturating_add(1),
            [0xFF, _, high, low] => {
                at.saturating_add(2 + u64::from(u16::from_be_bytes([high, low])))
            }
            _ => return None,
        };
    }
    None
}

/// Page size from a database header, where 1 stands for 65,536.
fn sqlite_page_size(source: &dyn ImageSource, start: u64) -> Option<u64> {
    let mut raw = [0u8; 2];
    read_exact_at(source, &mut raw, start.checked_add(16)?).ok()?;
    match u16::from_be_bytes(raw) {
        0 => None,
        1 => Some(65_536),
        size => Some(u64::from(size)),
    }
}

/// D-796: fill `nested_in` with the innermost complete file that surrounds
/// each written one. A joined file has no single range, so it takes no part.
pub(super) fn link_nested(files: &mut [CarvedFile]) {
    let mut order: Vec<(u64, u64, usize)> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.source == file_source::CARVE)
        .map(|(index, file)| (file.offset, file.carved_size, index))
        .collect();
    order.sort_by_key(|&(start, len, index)| (start, std::cmp::Reverse(len), index));
    // The complete files around the current one: end, length, sequence.
    let mut around: Vec<(u64, u64, u64)> = Vec::new();
    for (start, len, index) in order {
        let end = start.saturating_add(len);
        while around.last().is_some_and(|&(last, _, _)| last <= start) {
            around.pop();
        }
        let Some(file) = files.get_mut(index) else {
            continue;
        };
        file.nested_in = around
            .iter()
            .rev()
            .find(|&&(outer_end, outer_len, _)| outer_end >= end && outer_len > len)
            .map(|&(_, _, seq)| seq);
        if file.status == Status::Complete {
            around.push((end, len, file.seq));
        }
    }
}

/// How many files inside a larger complete one were kept, by its type.
#[derive(Default)]
pub(super) struct KeptInside(BTreeMap<&'static str, u64>);

impl KeptInside {
    pub(super) fn add(&mut self, parent: FileType) {
        *self.0.entry(parent.label()).or_default() += 1;
    }

    /// The note for the report, or `None` when no file was kept this way.
    pub(super) fn note(&self) -> Option<Warning> {
        if self.0.is_empty() {
            return None;
        }
        let total: u64 = self.0.values().sum();
        let parents: Vec<String> = self
            .0
            .iter()
            .map(|(parent, count)| format!("{count} in {parent}"))
            .collect();
        Some(Warning::new(
            "NESTED_KEPT",
            format!(
                "{total} file(s) inside a larger complete file count as files of their own, \
                 because their position does not show that the larger file stores them ({}); \
                 such a larger file is often damaged or fragmented",
                parents.join(", ")
            ),
        ))
    }
}
