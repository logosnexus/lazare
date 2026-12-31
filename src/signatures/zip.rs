//! ZIP container walk shared by the OOXML formats (DOCX, XLSX, PPTX —
//! D-137, D-142) and by plain ZIP archives (D-142).
//!
//! A candidate starts at a ZIP local file header. The analyzer walks the
//! local entries in file order, then the central directory, then the
//! end-of-central-directory record (EOCD), so the carve end is the EOCD's
//! last byte and every byte in between is accounted for. The central
//! directory is cross-checked against the local headers it points to, and a
//! central directory whose offset does not equal its position relative to the
//! candidate means the candidate is an interior entry of a larger archive,
//! which is rejected. The OOXML kind comes from `[Content_Types].xml`.
//!
//! Decode validation inflates every entry through a fixed buffer and checks
//! its CRC-32 and size against the central directory. Repair of a truncated
//! archive keeps the local entries whose data is complete and whose CRC-32
//! verifies, and appends a rebuilt central directory and EOCD.
//!
//! The OOXML types are strict: ZIP64, encryption and compression methods
//! other than stored/deflate are rejected, because Office producers do not use
//! them for ordinary documents. The plain `zip` type walks encrypted entries and
//! any registered compression method (their sizes are in the headers), but it
//! can only decode stored and deflated entries; an archive with other entries
//! stays `structural`. A package that a selected OOXML type owns is never
//! carved as a plain ZIP (D-142). ZIP64 is not supported by either.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{
    Analysis, FileType, Need, Validation, ValidationCheck, ValidationDetail, ValidationLimits,
    WorkExhausted, WorkMeter,
};
use flate2::{Decompress, FlushDecompress, Status as InflateStatus};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const DESCRIPTOR_SIG: u32 = 0x0807_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;

const LOCAL_LEN: usize = 30;
const CENTRAL_LEN: usize = 46;
/// Length of an end-of-central-directory record without its comment.
pub(crate) const EOCD_LEN: usize = 22;
const DESCRIPTOR_LEN: usize = 16;
const DESCRIPTOR_NOSIG_LEN: usize = 12;

/// Classic (non-ZIP64) archives hold at most 65 535 entries.
const MAX_ENTRIES: usize = 65_535;
/// OOXML part names are short; a longer name is not a plausible header.
const MAX_NAME: usize = 1024;
/// `[Content_Types].xml` is a few KiB in practice.
const MAX_CONTENT_TYPES: usize = 1024 * 1024;
/// Output buffer for streamed inflation; no entry is materialized.
const INFLATE_BUFFER: usize = 64 * 1024;

/// Compression methods a plain ZIP entry may name (APPNOTE 4.4.5). Only
/// stored and deflate can be decoded here.
const KNOWN_METHODS: [u16; 21] = [
    0, 1, 2, 3, 4, 5, 6, 8, 9, 10, 12, 14, 18, 19, 20, 93, 94, 95, 96, 97, 98,
];
/// `WinZip` AES encryption (APPNOTE 4.4.5, AE-x).
const METHOD_AES: u16 = 99;

/// How strictly a local header is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    /// OOXML packages: stored/deflate only, no encryption.
    Ooxml,
    /// Plain archives: any registered method, encrypted entries walked.
    Archive,
}

impl Profile {
    fn of(kind: FileType) -> Self {
        if kind == FileType::Zip {
            Self::Archive
        } else {
            Self::Ooxml
        }
    }

    fn method_allowed(self, method: u16) -> bool {
        match self {
            Self::Ooxml => method == METHOD_STORED || method == METHOD_DEFLATE,
            Self::Archive => KNOWN_METHODS.contains(&method) || method == METHOD_AES,
        }
    }
}

const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_DESCRIPTOR: u16 = 0x0008;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

fn le16(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(<[u8; 2]>::try_from(bytes).ok()?))
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(<[u8; 4]>::try_from(bytes).ok()?))
}

fn charge(work: Option<&WorkMeter>, bytes: usize) -> Result<(), WorkExhausted> {
    match work {
        Some(meter) => meter.charge_len(bytes),
        None => Ok(()),
    }
}

/// One local entry as found by the sequential walk.
#[derive(Debug, Clone)]
pub(crate) struct LocalEntry {
    pub offset: usize,
    pub version: u16,
    pub flags: u16,
    pub method: u16,
    pub time: u16,
    pub date: u16,
    /// Effective CRC-32 (from the data descriptor when bit 3 is set).
    pub crc: u32,
    pub csize: u64,
    pub usize: u64,
    pub name_start: usize,
    pub name_len: usize,
    pub data_start: usize,
    pub data_end: usize,
    /// First byte after the entry (after any data descriptor).
    pub next: usize,
    /// The local header's own CRC/size fields disagree with the descriptor.
    pub header_mismatch: bool,
}

impl LocalEntry {
    /// The entry's data can be decoded and checked here: not encrypted, and
    /// stored or deflated.
    fn decodable(&self) -> bool {
        self.flags & FLAG_ENCRYPTED == 0
            && (self.method == METHOD_STORED || self.method == METHOD_DEFLATE)
    }

    fn name<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        data.get(self.name_start..self.name_start.saturating_add(self.name_len))
            .unwrap_or(&[])
    }
}

/// One central directory record.
#[derive(Debug, Clone)]
struct CentralEntry {
    flags: u16,
    method: u16,
    crc: u32,
    csize: u64,
    usize: u64,
    name_start: usize,
    name_len: usize,
    local_offset: usize,
}

impl CentralEntry {
    fn name<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        data.get(self.name_start..self.name_start.saturating_add(self.name_len))
            .unwrap_or(&[])
    }
}

/// Why the local walk stopped.
enum LocalStop {
    /// The central directory starts here.
    Central(usize),
    /// The buffer ends inside the walk.
    NeedMore,
    /// Bytes at this position are not a ZIP structure (cut or overwritten).
    Damaged(usize, String),
    /// The candidate is not a supported ZIP archive at all.
    Reject(String),
}

struct LocalWalk {
    entries: Vec<LocalEntry>,
    stop: LocalStop,
}

/// A fully parsed archive.
struct Archive {
    locals: Vec<LocalEntry>,
    centrals: Vec<CentralEntry>,
    end: usize,
    problems: Vec<String>,
}

enum Walk {
    Complete(Archive),
    /// The archive is cut or damaged; `entries` are the complete local
    /// entries before `at`.
    Cut {
        entries: Vec<LocalEntry>,
        at: usize,
        reason: String,
        /// The buffer ended: a longer read may reach more of the archive.
        open: bool,
    },
    More,
    Reject(String),
}

fn name_plausible(name: &[u8]) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && name.iter().all(|&b| b >= 0x20 && b != 0x7f)
}

/// A data descriptor found after a bit-3 entry's data.
struct Descriptor {
    /// End of the entry's compressed data (start of the descriptor).
    data_end: usize,
    /// First byte after the descriptor.
    next: usize,
    crc: u32,
    csize: u64,
    usize: u64,
}

/// Locate the data descriptor of a bit-3 entry without inflating: the
/// descriptor's compressed size must equal the distance from the data start.
///
/// D-792: the work charged is the bytes searched. The searched spans of an
/// intact archive's entries do not overlap, so walking it costs its length;
/// charging the whole rest of the buffer for every entry made an archive of a
/// few hundred streamed entries exceed the default work limit.
fn find_descriptor(
    data: &[u8],
    data_start: usize,
    work: Option<&WorkMeter>,
) -> Result<Option<Descriptor>, WorkExhausted> {
    let Some(tail) = data.get(data_start..) else {
        return Ok(None);
    };
    let mut searched = 0usize;
    for rel in memchr::memmem::find_iter(tail, b"PK") {
        charge(work, rel.saturating_sub(searched))?;
        searched = rel;
        if let Some(found) = descriptor_at(data, data_start.saturating_add(rel), rel as u64) {
            return Ok(Some(found));
        }
    }
    charge(work, tail.len().saturating_sub(searched))?;
    Ok(None)
}

/// The data descriptor that the `PK` at `q` starts, or that lies in front of
/// the header it starts, for an entry whose data begins `rel` bytes before
/// `q`.
fn descriptor_at(data: &[u8], q: usize, rel: u64) -> Option<Descriptor> {
    let sig = le32(data, q)?;
    if sig == DESCRIPTOR_SIG {
        if let (Some(crc), Some(csize), Some(usz)) =
            (le32(data, q + 4), le32(data, q + 8), le32(data, q + 12))
        {
            if u64::from(csize) == rel {
                return Some(Descriptor {
                    data_end: q,
                    next: q + DESCRIPTOR_LEN,
                    crc,
                    csize: u64::from(csize),
                    usize: u64::from(usz),
                });
            }
        }
    }
    if (sig == LOCAL_SIG || sig == CENTRAL_SIG) && rel >= DESCRIPTOR_NOSIG_LEN as u64 {
        let start = q.checked_sub(DESCRIPTOR_NOSIG_LEN)?;
        let (crc, csize, usz) = (
            le32(data, start)?,
            le32(data, start + 4)?,
            le32(data, start + 8)?,
        );
        if u64::from(csize) == rel - DESCRIPTOR_NOSIG_LEN as u64 {
            return Some(Descriptor {
                data_end: start,
                next: q,
                crc,
                csize: u64::from(csize),
                usize: u64::from(usz),
            });
        }
    }
    None
}

/// The fixed part of a local header.
#[derive(Debug, Clone, Copy)]
struct LocalHeader {
    version: u16,
    flags: u16,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    csize: u32,
    usize: u32,
    name_len: usize,
    extra_len: usize,
}

impl LocalHeader {
    /// `None` when the data ends inside the header.
    fn parse(data: &[u8], pos: usize) -> Option<Self> {
        if data.len() < pos.saturating_add(LOCAL_LEN) {
            return None;
        }
        Some(Self {
            version: le16(data, pos + 4)?,
            flags: le16(data, pos + 6)?,
            method: le16(data, pos + 8)?,
            time: le16(data, pos + 10)?,
            date: le16(data, pos + 12)?,
            crc: le32(data, pos + 14)?,
            csize: le32(data, pos + 18)?,
            usize: le32(data, pos + 22)?,
            name_len: usize::from(le16(data, pos + 26)?),
            extra_len: usize::from(le16(data, pos + 28)?),
        })
    }

    /// Why a walk under `profile` cannot use this entry, if it cannot.
    fn problem(&self, profile: Profile) -> Option<String> {
        if self.version & 0xff > 63 {
            return Some(format!("implausible ZIP version {}", self.version & 0xff));
        }
        if self.flags & FLAG_ENCRYPTED != 0 && profile == Profile::Ooxml {
            return Some("encrypted ZIP entry is not supported".into());
        }
        if !profile.method_allowed(self.method) {
            return Some(format!(
                "ZIP compression method {} is not supported",
                self.method
            ));
        }
        if self.csize == u32::MAX || self.usize == u32::MAX {
            return Some("ZIP64 entries are not supported".into());
        }
        None
    }

    /// The sizes follow the data instead of standing in the header.
    fn streamed(&self) -> bool {
        self.flags & FLAG_DESCRIPTOR != 0
    }

    /// The data is stored as it is, so both sizes must be the same. An
    /// encrypted stored entry carries its encryption header in `csize`.
    fn stored_plain(&self) -> bool {
        self.method == METHOD_STORED && self.flags & FLAG_ENCRYPTED == 0
    }
}

/// D-801: the bytes of a local header that [`entry_extent`] looks at.
pub(crate) const HEADER_SPAN: usize = LOCAL_LEN + MAX_NAME;

/// D-801: how far one local entry reaches, counted from its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryExtent {
    /// The entry is this long.
    Known(u64),
    /// The sizes are in a descriptor behind the data, which starts here.
    Streamed {
        data: u64,
        /// The data is stored as it is, so both sizes must be the same.
        stored: bool,
    },
}

/// D-801: the entry whose header `header` starts with, by the rules for plain
/// archives; `None` where [`walk`] stops too. `header` holds [`HEADER_SPAN`]
/// bytes, or all there are.
pub(crate) fn entry_extent(header: &[u8]) -> Option<EntryExtent> {
    if le32(header, 0)? != LOCAL_SIG {
        return None;
    }
    let local = LocalHeader::parse(header, 0)?;
    if local.problem(Profile::Archive).is_some() {
        return None;
    }
    let name = header.get(LOCAL_LEN..LOCAL_LEN + local.name_len)?;
    if !name_plausible(name) {
        return None;
    }
    let data = (LOCAL_LEN + local.name_len + local.extra_len) as u64;
    let stored = local.stored_plain();
    if local.streamed() {
        return Some(EntryExtent::Streamed { data, stored });
    }
    if stored && local.csize != local.usize {
        return None;
    }
    Some(EntryExtent::Known(data + u64::from(local.csize)))
}

/// D-801: the most bytes before and from a `PK` that [`descriptor_end`]
/// needs.
pub(crate) const DESCRIPTOR_REACH: (usize, usize) = (DESCRIPTOR_NOSIG_LEN, DESCRIPTOR_LEN);

/// D-801: the end of an entry whose sizes are behind its data, when the `PK`
/// at `q` belongs to its descriptor: the index of the first byte after the
/// entry, and whether the sizes allow it. `rel` is the length of the data in
/// front of `q`.
pub(crate) fn descriptor_end(
    data: &[u8],
    q: usize,
    rel: u64,
    stored: bool,
) -> Option<(usize, bool)> {
    let found = descriptor_at(data, q, rel)?;
    Some((found.next, !stored || found.csize == found.usize))
}

/// D-801: the bytes [`directory_record`] looks at: a ZIP64 end record.
pub(crate) const DIRECTORY_SPAN: usize = 56;

/// D-801: one record of a central directory, or what ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectoryRecord {
    /// The record of one entry, this long.
    Entry(u64),
    /// The end record, this long with its comment. The directory starts
    /// `offset` bytes after the archive.
    End { len: u64, offset: u64 },
    /// The end of a ZIP64 archive that does not say here where it starts.
    Zip64,
}

/// D-801: the record that `data` starts with; `None` when it is cut or no
/// record of a central directory.
pub(crate) fn directory_record(data: &[u8]) -> Option<DirectoryRecord> {
    let length = |at: usize| le16(data, at).map(u64::from);
    match le32(data, 0)? {
        CENTRAL_SIG if data.len() >= CENTRAL_LEN => Some(DirectoryRecord::Entry(
            CENTRAL_LEN as u64 + length(28)? + length(30)? + length(32)?,
        )),
        EOCD_SIG if data.len() >= EOCD_LEN => {
            let offset = le32(data, 16)?;
            if offset == u32::MAX || length(10)? == u64::from(u16::MAX) {
                return Some(DirectoryRecord::Zip64);
            }
            Some(DirectoryRecord::End {
                len: EOCD_LEN as u64 + length(20)?,
                offset: u64::from(offset),
            })
        }
        ZIP64_EOCD_SIG => match data.get(48..DIRECTORY_SPAN) {
            Some(offset) => Some(DirectoryRecord::End {
                len: DIRECTORY_SPAN as u64,
                offset: u64::from_le_bytes(<[u8; 8]>::try_from(offset).ok()?),
            }),
            None => Some(DirectoryRecord::Zip64),
        },
        ZIP64_LOCATOR_SIG => Some(DirectoryRecord::Zip64),
        _ => None,
    }
}

/// D-801: `data` starts with the signature of a local header, or of a central
/// directory.
pub(crate) fn goes_on_with(data: &[u8]) -> Option<ZipPart> {
    match le32(data, 0)? {
        LOCAL_SIG => Some(ZipPart::Entry),
        CENTRAL_SIG => Some(ZipPart::Directory),
        _ => None,
    }
}

/// D-801: what follows a complete entry inside an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ZipPart {
    Entry,
    Directory,
}

/// Parse one local header at `pos`. `first` decides whether an unsupported
/// feature rejects the candidate or only marks the archive as damaged.
fn parse_local(
    data: &[u8],
    pos: usize,
    first: bool,
    profile: Profile,
    work: Option<&WorkMeter>,
) -> Result<Result<LocalEntry, LocalStop>, WorkExhausted> {
    let fail = |reason: String| {
        if first {
            LocalStop::Reject(reason)
        } else {
            LocalStop::Damaged(pos, reason)
        }
    };
    let Some(header) = LocalHeader::parse(data, pos) else {
        return Ok(Err(LocalStop::NeedMore));
    };
    if let Some(problem) = header.problem(profile) {
        return Ok(Err(fail(problem)));
    }
    let LocalHeader {
        version,
        flags,
        method,
        time,
        date,
        crc,
        csize,
        usize: usz,
        name_len,
        extra_len,
    } = header;
    let name_start = pos + LOCAL_LEN;
    let data_start = name_start + name_len + extra_len;
    if data.len() < data_start {
        return Ok(Err(LocalStop::NeedMore));
    }
    let name = data.get(name_start..name_start + name_len).unwrap_or(&[]);
    if !name_plausible(name) {
        return Ok(Err(fail("implausible ZIP entry name".into())));
    }
    let mut entry = LocalEntry {
        offset: pos,
        version,
        flags,
        method,
        time,
        date,
        crc,
        csize: u64::from(csize),
        usize: u64::from(usz),
        name_start,
        name_len,
        data_start,
        data_end: data_start,
        next: data_start,
        header_mismatch: false,
    };
    if header.streamed() {
        match find_descriptor(data, data_start, work)? {
            Some(found) => {
                entry.header_mismatch = (crc != 0 && crc != found.crc)
                    || (csize != 0 && u64::from(csize) != found.csize)
                    || (usz != 0 && u64::from(usz) != found.usize);
                entry.crc = found.crc;
                entry.csize = found.csize;
                entry.usize = found.usize;
                entry.data_end = found.data_end;
                entry.next = found.next;
            }
            None => return Ok(Err(LocalStop::NeedMore)),
        }
    } else {
        let Some(end) = data_start.checked_add(csize as usize) else {
            return Ok(Err(fail("ZIP entry size overflows".into())));
        };
        if end > data.len() {
            return Ok(Err(LocalStop::NeedMore));
        }
        entry.data_end = end;
        entry.next = end;
    }
    if header.stored_plain() && entry.csize != entry.usize {
        return Ok(Err(fail("stored ZIP entry has different sizes".into())));
    }
    Ok(Ok(entry))
}

fn walk_locals(
    data: &[u8],
    profile: Profile,
    work: Option<&WorkMeter>,
) -> Result<LocalWalk, WorkExhausted> {
    let mut entries: Vec<LocalEntry> = Vec::new();
    let mut pos = 0usize;
    let stop = loop {
        let Some(sig) = le32(data, pos) else {
            break LocalStop::NeedMore;
        };
        if sig != LOCAL_SIG {
            if entries.is_empty() {
                break LocalStop::Reject("no ZIP local file header".into());
            }
            if sig == CENTRAL_SIG {
                break LocalStop::Central(pos);
            }
            break LocalStop::Damaged(pos, "no ZIP structure after the last entry".into());
        }
        if entries.len() >= MAX_ENTRIES {
            break LocalStop::Damaged(pos, "more ZIP entries than a classic archive holds".into());
        }
        charge(work, LOCAL_LEN)?;
        match parse_local(data, pos, entries.is_empty(), profile, work)? {
            Ok(entry) => {
                pos = entry.next;
                entries.push(entry);
            }
            Err(stop) => break stop,
        }
    };
    Ok(LocalWalk { entries, stop })
}

/// Parse the central directory starting at `start` and the EOCD after it.
/// The buffer ends inside the central directory: the local entries are all
/// present, and a longer read may complete the directory.
fn ends_in_directory(locals: Vec<LocalEntry>, cd_start: usize) -> Walk {
    Walk::Cut {
        entries: locals,
        at: cd_start,
        reason: "archive ends inside the central directory".into(),
        open: true,
    }
}

fn walk_central(
    data: &[u8],
    start: usize,
    locals: Vec<LocalEntry>,
    work: Option<&WorkMeter>,
) -> Result<Walk, WorkExhausted> {
    let mut centrals = Vec::new();
    let mut pos = start;
    loop {
        let Some(sig) = le32(data, pos) else {
            return Ok(ends_in_directory(locals, start));
        };
        match sig {
            CENTRAL_SIG => {
                if data.len() < pos.saturating_add(CENTRAL_LEN) {
                    return Ok(ends_in_directory(locals, start));
                }
                charge(work, CENTRAL_LEN)?;
                let f16 = |off: usize| le16(data, pos + off).unwrap_or(0);
                let f32_ = |off: usize| le32(data, pos + off).unwrap_or(0);
                let name_len = usize::from(f16(28));
                let extra_len = usize::from(f16(30));
                let comment_len = usize::from(f16(32));
                let next = pos + CENTRAL_LEN + name_len + extra_len + comment_len;
                if data.len() < next {
                    return Ok(ends_in_directory(locals, start));
                }
                let (csize, usz, local) = (f32_(20), f32_(24), f32_(42));
                if csize == u32::MAX || usz == u32::MAX || local == u32::MAX {
                    return Ok(Walk::Reject("ZIP64 archives are not supported".into()));
                }
                if centrals.len() >= MAX_ENTRIES {
                    return Ok(Walk::Cut {
                        entries: locals,
                        at: start,
                        reason: "central directory has too many records".into(),
                        open: false,
                    });
                }
                centrals.push(CentralEntry {
                    flags: f16(8),
                    method: f16(10),
                    crc: f32_(16),
                    csize: u64::from(csize),
                    usize: u64::from(usz),
                    name_start: pos + CENTRAL_LEN,
                    name_len,
                    local_offset: local as usize,
                });
                pos = next;
            }
            ZIP64_EOCD_SIG | ZIP64_LOCATOR_SIG => {
                return Ok(Walk::Reject("ZIP64 archives are not supported".into()));
            }
            EOCD_SIG => return finish_eocd(data, start, pos, locals, centrals),
            _ => {
                return Ok(Walk::Cut {
                    entries: locals,
                    at: start,
                    reason: "central directory is damaged or cut".into(),
                    open: false,
                })
            }
        }
    }
}

fn finish_eocd(
    data: &[u8],
    cd_start: usize,
    pos: usize,
    locals: Vec<LocalEntry>,
    centrals: Vec<CentralEntry>,
) -> Result<Walk, WorkExhausted> {
    if data.len() < pos.saturating_add(EOCD_LEN) {
        return Ok(ends_in_directory(locals, cd_start));
    }
    let f16 = |off: usize| le16(data, pos + off).unwrap_or(0);
    let f32_ = |off: usize| le32(data, pos + off).unwrap_or(0);
    let comment_len = usize::from(f16(20));
    let end = pos + EOCD_LEN + comment_len;
    if data.len() < end {
        return Ok(ends_in_directory(locals, cd_start));
    }
    let cd_offset = f32_(16) as usize;
    if f16(8) == u16::MAX || f16(10) == u16::MAX || f32_(12) == u32::MAX || f32_(16) == u32::MAX {
        return Ok(Walk::Reject("ZIP64 archives are not supported".into()));
    }
    if cd_offset != cd_start {
        // The central directory counts offsets from the real archive start.
        // A mismatch means this header is an interior entry (or the archive
        // was prefixed), not the first byte of the file.
        return Ok(Walk::Reject(format!(
            "central directory offset {cd_offset} does not match its position {cd_start}; \
             header is inside a larger ZIP archive"
        )));
    }
    if centrals.first().is_some_and(|c| c.local_offset != 0) {
        return Ok(Walk::Reject(
            "first central record does not point at this header".into(),
        ));
    }
    let mut problems = Vec::new();
    if f16(4) != 0 || f16(6) != 0 {
        problems.push("EOCD names a multi-disk archive".to_string());
    }
    let total = usize::from(f16(10));
    if usize::from(f16(8)) != total || total != centrals.len() {
        problems.push(format!(
            "EOCD counts {total} entries, central directory has {}",
            centrals.len()
        ));
    }
    if f32_(12) as usize != pos - cd_start {
        problems.push("EOCD central directory size does not match".to_string());
    }
    cross_check(data, &locals, &centrals, &mut problems);
    Ok(Walk::Complete(Archive {
        locals,
        centrals,
        end,
        problems,
    }))
}

fn cross_check(
    data: &[u8],
    locals: &[LocalEntry],
    centrals: &[CentralEntry],
    problems: &mut Vec<String>,
) {
    if locals.len() != centrals.len() {
        problems.push(format!(
            "{} local entries but {} central records",
            locals.len(),
            centrals.len()
        ));
    }
    for central in centrals {
        let name = String::from_utf8_lossy(central.name(data)).into_owned();
        let Ok(index) = locals.binary_search_by_key(&central.local_offset, |l| l.offset) else {
            problems.push(format!("central record {name} points at no local header"));
            continue;
        };
        let Some(local) = locals.get(index) else {
            continue;
        };
        if local.name(data) != central.name(data) {
            problems.push(format!(
                "central record {name} names a different local entry"
            ));
        } else if local.method != central.method
            || local.crc != central.crc
            || local.csize != central.csize
            || local.usize != central.usize
            || (local.flags & FLAG_DESCRIPTOR) != (central.flags & FLAG_DESCRIPTOR)
        {
            problems.push(format!("{name}: local header and central record disagree"));
        } else if local.header_mismatch {
            problems.push(format!(
                "{name}: local header disagrees with its data descriptor"
            ));
        }
    }
}

fn walk(data: &[u8], profile: Profile, work: Option<&WorkMeter>) -> Result<Walk, WorkExhausted> {
    let locals = walk_locals(data, profile, work)?;
    Ok(match locals.stop {
        LocalStop::Central(pos) => walk_central(data, pos, locals.entries, work)?,
        LocalStop::NeedMore => match locals.entries.last() {
            Some(last) => Walk::Cut {
                at: last.next,
                entries: locals.entries,
                reason: "archive ends inside a local entry".into(),
                open: true,
            },
            None => Walk::More,
        },
        LocalStop::Damaged(at, reason) => Walk::Cut {
            entries: locals.entries,
            at,
            reason,
            open: false,
        },
        LocalStop::Reject(reason) => Walk::Reject(reason),
    })
}

/// What `[Content_Types].xml` says the package is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PackageKind {
    Docx,
    Xlsx,
    Pptx,
    /// An OOXML package of another kind (XLSB, ...).
    Other(&'static str),
}

impl PackageKind {
    fn file_type(&self) -> Option<FileType> {
        match self {
            Self::Docx => Some(FileType::Docx),
            Self::Xlsx => Some(FileType::Xlsx),
            Self::Pptx => Some(FileType::Pptx),
            Self::Other(_) => None,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Docx => "DOCX",
            Self::Xlsx => "XLSX",
            Self::Pptx => "PPTX",
            Self::Other(label) => label,
        }
    }
}

/// Main-part content types, longest-first where one is a prefix of another.
/// Only main parts are listed: a `PowerPoint` package also overrides slide,
/// layout and master parts whose types share the `presentationml` stem.
const MAIN_TYPES: [(&str, PackageKind, &str); 15] = [
    (
        "wordprocessingml.document.main+xml",
        PackageKind::Docx,
        "document",
    ),
    (
        "wordprocessingml.template.main+xml",
        PackageKind::Docx,
        "template (.dotx)",
    ),
    (
        "ms-word.document.macroEnabled.main+xml",
        PackageKind::Docx,
        "macro-enabled (.docm)",
    ),
    (
        "ms-word.template.macroEnabledTemplate.main+xml",
        PackageKind::Docx,
        "macro-enabled template (.dotm)",
    ),
    (
        "spreadsheetml.sheet.main+xml",
        PackageKind::Xlsx,
        "workbook",
    ),
    (
        "spreadsheetml.template.main+xml",
        PackageKind::Xlsx,
        "template (.xltx)",
    ),
    (
        "ms-excel.sheet.macroEnabled.main+xml",
        PackageKind::Xlsx,
        "macro-enabled (.xlsm)",
    ),
    (
        "ms-excel.template.macroEnabled.main+xml",
        PackageKind::Xlsx,
        "macro-enabled template (.xltm)",
    ),
    (
        "ms-excel.sheet.binary.macroEnabled.main",
        PackageKind::Other("XLSB"),
        "binary workbook",
    ),
    (
        "presentationml.presentation.main+xml",
        PackageKind::Pptx,
        "presentation",
    ),
    (
        "presentationml.slideshow.main+xml",
        PackageKind::Pptx,
        "slide show (.ppsx)",
    ),
    (
        "presentationml.template.main+xml",
        PackageKind::Pptx,
        "template (.potx)",
    ),
    (
        "ms-powerpoint.presentation.macroEnabled.main+xml",
        PackageKind::Pptx,
        "macro-enabled (.pptm)",
    ),
    (
        "ms-powerpoint.slideshow.macroEnabled.main+xml",
        PackageKind::Pptx,
        "macro-enabled slide show (.ppsm)",
    ),
    (
        "ms-powerpoint.template.macroEnabled.main+xml",
        PackageKind::Pptx,
        "macro-enabled template (.potm)",
    ),
];

/// Extract the value of `attr="..."` (either quote) from one XML tag.
fn attribute<'a>(tag: &'a [u8], attr: &[u8]) -> Option<&'a [u8]> {
    let mut search = tag;
    loop {
        let at = memchr::memmem::find(search, attr)?;
        let before_ok = at == 0 || search.get(at - 1).is_some_and(u8::is_ascii_whitespace);
        let rest = search.get(at + attr.len()..)?;
        let trimmed = rest.strip_prefix(b"=").and_then(|r| {
            let quote = *r.first()?;
            if quote != b'"' && quote != b'\'' {
                return None;
            }
            let body = r.get(1..)?;
            let close = memchr::memchr(quote, body)?;
            body.get(..close)
        });
        if before_ok {
            if let Some(value) = trimmed {
                return Some(value);
            }
        }
        search = rest;
    }
}

/// The main part of the package from `[Content_Types].xml`:
/// `(kind, flavour, part name without the leading slash)`.
fn main_part(xml: &[u8]) -> Option<(PackageKind, &'static str, Vec<u8>)> {
    for tag_start in memchr::memmem::find_iter(xml, b"<Override") {
        let tag = xml.get(tag_start..)?;
        let close = memchr::memchr(b'>', tag)?;
        let tag = tag.get(..close)?;
        let Some(content_type) = attribute(tag, b"ContentType") else {
            continue;
        };
        for (suffix, kind, flavour) in &MAIN_TYPES {
            if memchr::memmem::find(content_type, suffix.as_bytes()).is_some() {
                let part = attribute(tag, b"PartName")?;
                let part = part.strip_prefix(b"/").unwrap_or(part);
                return Some((kind.clone(), flavour, part.to_vec()));
            }
        }
    }
    None
}

/// Inflate (or copy) one entry through a fixed buffer, feeding `sink`.
/// Returns `(crc, output length)`, or an error when the stream is invalid,
/// longer than `max_out`, or does not end exactly at the compressed size.
/// `decode_entry` error when an entry inflates past `max_out`.
const PAST_LIMIT: &str = "entry inflates past its declared size";

fn decode_entry(
    data: &[u8],
    entry: &LocalEntry,
    max_out: u64,
    work: Option<&WorkMeter>,
    mut sink: impl FnMut(&[u8]),
) -> Result<Result<(u32, u64), String>, WorkExhausted> {
    let Some(input) = data.get(entry.data_start..entry.data_end) else {
        return Ok(Err("entry data is outside the carve".into()));
    };
    charge(work, input.len())?;
    let mut crc = crc32fast::Hasher::new();
    if entry.method == METHOD_STORED {
        if input.len() as u64 > max_out {
            return Ok(Err(PAST_LIMIT.into()));
        }
        crc.update(input);
        sink(input);
        return Ok(Ok((crc.finalize(), input.len() as u64)));
    }
    let mut inflater = Decompress::new(false);
    let mut out = vec![0u8; INFLATE_BUFFER];
    let mut rest = input;
    let mut produced = 0u64;
    loop {
        let before_in = inflater.total_in();
        let before_out = inflater.total_out();
        let status = inflater.decompress(rest, &mut out, FlushDecompress::None);
        let consumed = usize::try_from(inflater.total_in() - before_in)
            .unwrap_or(usize::MAX)
            .min(rest.len());
        let written = usize::try_from(inflater.total_out() - before_out)
            .unwrap_or(usize::MAX)
            .min(out.len());
        rest = rest.get(consumed..).unwrap_or(&[]);
        let chunk = out.get(..written).unwrap_or(&[]);
        produced = produced.saturating_add(written as u64);
        charge(work, written)?;
        if produced > max_out {
            return Ok(Err(PAST_LIMIT.into()));
        }
        crc.update(chunk);
        sink(chunk);
        match status {
            Ok(InflateStatus::StreamEnd) => {
                if !rest.is_empty() {
                    return Ok(Err("deflate stream ends before the compressed size".into()));
                }
                return Ok(Ok((crc.finalize(), produced)));
            }
            Ok(_) if consumed == 0 && written == 0 => {
                return Ok(Err("deflate stream is cut".into()));
            }
            Ok(_) => {}
            Err(e) => return Ok(Err(format!("deflate error: {e}"))),
        }
    }
}

/// Inflate a small entry into memory (capped).
fn read_small(
    data: &[u8],
    entry: &LocalEntry,
    cap: usize,
    work: Option<&WorkMeter>,
) -> Result<Option<Vec<u8>>, WorkExhausted> {
    let mut buf = Vec::new();
    let result = decode_entry(data, entry, cap as u64, work, |chunk| {
        buf.extend_from_slice(chunk);
    })?;
    Ok(match result {
        Ok((crc, len)) if crc == entry.crc && len == entry.usize => Some(buf),
        _ => None,
    })
}

/// A classified OOXML package.
struct Package {
    kind: PackageKind,
    detail: String,
    /// Main part name without the leading slash.
    main: Vec<u8>,
}

/// Classify a package from `[Content_Types].xml`.
fn classify(
    data: &[u8],
    entries: &[LocalEntry],
    work: Option<&WorkMeter>,
) -> Result<Result<Package, String>, WorkExhausted> {
    let find = |name: &[u8]| entries.iter().find(|e| e.name(data) == name);
    let Some(types) = find(b"[Content_Types].xml") else {
        return Ok(Err(
            "ZIP archive has no [Content_Types].xml; not an OOXML package".into(),
        ));
    };
    let Some(xml) = read_small(data, types, MAX_CONTENT_TYPES, work)? else {
        return Ok(Err("[Content_Types].xml does not decode".into()));
    };
    let Some((kind, flavour, part)) = main_part(&xml) else {
        return Ok(Err(
            "[Content_Types].xml names no DOCX/XLSX/PPTX main part".into()
        ));
    };
    if find(&part).is_none() {
        return Ok(Err(format!(
            "main part /{} named by [Content_Types].xml is missing",
            String::from_utf8_lossy(&part)
        )));
    }
    let detail = format!(
        "{} {flavour}, main part /{}",
        kind.label(),
        String::from_utf8_lossy(&part)
    );
    Ok(Ok(Package {
        kind,
        detail,
        main: part,
    }))
}

/// Fallback when `[Content_Types].xml` is absent from a cut prefix or does
/// not decode: the part-name folders alone. Only ever used to keep evidence,
/// never to claim a verified package.
fn kind_from_names(data: &[u8], entries: &[LocalEntry]) -> Option<FileType> {
    let has = |prefix: &[u8]| entries.iter().any(|e| e.name(data).starts_with(prefix));
    match (has(b"word/"), has(b"xl/"), has(b"ppt/")) {
        (true, false, false) => Some(FileType::Docx),
        (false, true, false) => Some(FileType::Xlsx),
        (false, false, true) => Some(FileType::Pptx),
        _ => None,
    }
}

/// D-142: the OOXML type that owns these entries, if any. A plain-ZIP
/// candidate that an OOXML type would carve is left to that type, so one
/// package is never written twice under two names.
fn ooxml_owner(
    data: &[u8],
    entries: &[LocalEntry],
    work: Option<&WorkMeter>,
) -> Result<Option<FileType>, WorkExhausted> {
    Ok(match classify(data, entries, work)? {
        Ok(package) => package.kind.file_type(),
        Err(_) => kind_from_names(data, entries),
    })
}

/// What a plain ZIP holds, for the notes: an `OpenDocument` or EPUB `mimetype`
/// entry, a Java manifest, or an OOXML package kind no type owns.
fn archive_flavour(
    data: &[u8],
    entries: &[LocalEntry],
    work: Option<&WorkMeter>,
) -> Result<String, WorkExhausted> {
    if let Some(first) = entries.first() {
        if first.name(data) == b"mimetype" && first.method == METHOD_STORED && first.decodable() {
            if let Some(text) = data.get(first.data_start..first.data_end) {
                let text = text.get(..text.len().min(80)).unwrap_or(text);
                if !text.is_empty() && text.iter().all(u8::is_ascii_graphic) {
                    return Ok(format!("mimetype {}", String::from_utf8_lossy(text)));
                }
            }
        }
    }
    if entries
        .iter()
        .any(|e| e.name(data) == b"META-INF/MANIFEST.MF")
    {
        return Ok("Java archive manifest".into());
    }
    if let Ok(package) = classify(data, entries, work)? {
        return Ok(format!("OOXML {} package", package.kind.label()));
    }
    Ok("ZIP archive".into())
}

/// Entries whose content this build cannot check (encrypted, or a method
/// other than stored/deflate).
fn opaque_entries(entries: &[LocalEntry]) -> (usize, usize) {
    let encrypted = entries
        .iter()
        .filter(|e| e.flags & FLAG_ENCRYPTED != 0)
        .count();
    let other_method = entries
        .iter()
        .filter(|e| e.flags & FLAG_ENCRYPTED == 0 && !e.decodable())
        .count();
    (encrypted, other_method)
}

fn opaque_note(entries: &[LocalEntry]) -> Option<String> {
    let (encrypted, other) = opaque_entries(entries);
    let mut parts = Vec::new();
    if encrypted > 0 {
        parts.push(format!("{encrypted} encrypted entr{}", plural(encrypted)));
    }
    if other > 0 {
        parts.push(format!(
            "{other} entr{} compressed with a method other than stored/deflate",
            plural(other)
        ));
    }
    (!parts.is_empty()).then(|| format!("{}: content not checked", parts.join(" and ")))
}

/// Structural analysis for a DOCX, XLSX, PPTX or plain ZIP candidate.
pub(crate) fn analyze(
    kind: FileType,
    data: &[u8],
    at_limit: bool,
    work: Option<&WorkMeter>,
) -> Need {
    match analyze_inner(kind, data, at_limit, work) {
        Ok(need) => need,
        Err(WorkExhausted) => Need::WorkLimit,
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        "y"
    } else {
        "ies"
    }
}

/// A candidate's identity: its score, the detail note, and a problem to
/// report (D-142).
type Identity = (u8, String, Option<String>);

/// What a set of entries is, for `kind`: `Ok((score, detail, problem))` or
/// the reason the candidate is not this type. `cut` relaxes the OOXML rule that the
/// classifying parts be present (they may be in the missing tail).
fn identify(
    kind: FileType,
    data: &[u8],
    entries: &[LocalEntry],
    cut: bool,
    work: Option<&WorkMeter>,
) -> Result<Result<Identity, String>, WorkExhausted> {
    if kind == FileType::Zip {
        if let Some(owner) = ooxml_owner(data, entries, work)? {
            return Ok(Err(format!(
                "ZIP archive is a {} package; the {} type carves it",
                owner.label(),
                owner.ext()
            )));
        }
        let mut detail = archive_flavour(data, entries, work)?;
        if let Some(note) = opaque_note(entries) {
            detail = format!("{detail}; {note}");
        }
        return Ok(Ok((if cut { 50 } else { 100 }, detail, None)));
    }
    Ok(match classify(data, entries, work)? {
        Ok(package) if package.kind.file_type() == Some(kind) => {
            Ok((if cut { 50 } else { 100 }, package.detail, None))
        }
        Ok(package) => Err(format!(
            "ZIP package is {}, not {}",
            package.kind.label(),
            kind.label()
        )),
        // The parts that classify the package may be in the missing tail.
        Err(reason) if cut && kind_from_names(data, entries) == Some(kind) => Ok((
            20,
            format!("kind inferred from part names only ({reason})"),
            None,
        )),
        Err(reason) if kind_from_names(data, entries) == Some(kind) => Ok((
            100,
            format!("{} identified by part names only", kind.label()),
            Some(reason),
        )),
        Err(reason) if cut => Err(format!("truncated ZIP: {reason}")),
        Err(reason) => Err(reason),
    })
}

fn analyze_inner(
    kind: FileType,
    data: &[u8],
    at_limit: bool,
    work: Option<&WorkMeter>,
) -> Result<Need, WorkExhausted> {
    let profile = Profile::of(kind);
    let (entries, at, reason) = match walk(data, profile, work)? {
        Walk::More => {
            return Ok(if at_limit {
                Need::Reject("no complete ZIP entry before the size limit".into())
            } else {
                Need::More
            })
        }
        Walk::Reject(reason) => return Ok(Need::Reject(reason)),
        Walk::Complete(archive) => return finish_complete(kind, data, archive, work),
        // A cut at the end of the buffer is final only when the buffer
        // cannot grow; a cut inside it (damage) is final now.
        Walk::Cut { open: true, .. } if !at_limit => return Ok(Need::More),
        Walk::Cut {
            entries,
            at,
            reason,
            ..
        } => (entries, at, reason),
    };
    let (score, detail) = match identify(kind, data, &entries, true, work)? {
        Ok((score, detail, _)) => (score, detail),
        Err(reason) => return Ok(Need::Reject(reason)),
    };
    Ok(Need::Analyzed(Analysis {
        end: at.min(data.len()),
        complete: false,
        score,
        width: None,
        height: None,
        notes: vec![
            format!(
                "truncated {} ({reason}); {} entr{} found, content not checked; {detail}",
                kind.label(),
                entries.len(),
                plural(entries.len())
            ),
            "repair rebuilds the central directory".into(),
        ],
        repair_suffix: &[],
        integrity_checks: Vec::new(),
        validated_prefix: 0,
    }))
}

fn finish_complete(
    kind: FileType,
    data: &[u8],
    archive: Archive,
    work: Option<&WorkMeter>,
) -> Result<Need, WorkExhausted> {
    let mut problems = archive.problems;
    let detail = match identify(kind, data, &archive.locals, false, work)? {
        Ok((_, detail, problem)) => {
            problems.extend(problem);
            detail
        }
        Err(reason) => return Ok(Need::Reject(reason)),
    };
    let failures = problems.len().min(4) as u8;
    let mut notes = vec![format!(
        "{detail}; {} entries, central directory checked",
        archive.centrals.len()
    )];
    notes.extend(problems.iter().take(3).cloned());
    let integrity_checks = problems
        .iter()
        .take(8)
        .map(|problem| ValidationCheck::new("zip_directory", Some(false), problem.clone()))
        .collect();
    Ok(Need::Analyzed(Analysis {
        end: archive.end,
        complete: true,
        score: 100u8.saturating_sub(failures.saturating_mul(15)),
        width: None,
        height: None,
        notes,
        repair_suffix: &[],
        integrity_checks,
        validated_prefix: 0,
    }))
}

/// Check that the main XML part starts like an XML document.
fn looks_like_xml(head: &[u8]) -> bool {
    let body = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = body.iter().position(|b| !b.is_ascii_whitespace());
    start.is_some_and(|i| body.get(i) == Some(&b'<'))
}

/// Decode validation: every entry inflates, with the CRC-32 and size the
/// central directory records.
pub(crate) fn validate_meter(
    kind: FileType,
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    let archive = match walk(data, Profile::of(kind), work)? {
        Walk::Complete(archive) if analysis.complete => archive,
        Walk::Cut { entries, .. } => {
            return Ok(partial(
                format!(
                    "truncated {}: only {} local entries; no central directory",
                    kind.label(),
                    entries.len()
                ),
                0,
            ))
        }
        _ => return Ok(partial("ZIP structure does not parse".into(), 0)),
    };
    // Inflation streams through a fixed buffer; the budget bounds the total
    // inflated bytes. Declared sizes are not trusted for this: a damaged
    // size field must not skip the check, so each entry is inflated up to
    // the smaller of its declared size and the budget left.
    let mut remaining = limits.max_validator_memory;
    let main_name = if kind == FileType::Zip {
        None
    } else {
        match classify(data, &archive.locals, work)? {
            Ok(package) => Some(package.main),
            Err(reason) => return Ok(partial(reason, 0)),
        }
    };
    let mut main_head: Option<Vec<u8>> = None;
    for entry in &archive.locals {
        if !entry.decodable() {
            // Only a plain ZIP walks such entries (D-142); they are counted
            // below and keep the archive structural.
            continue;
        }
        let is_main = main_name.as_deref() == Some(entry.name(data));
        let mut head = Vec::new();
        let cap = entry.usize.min(remaining);
        let result = decode_entry(data, entry, cap, work, |chunk| {
            if is_main && head.len() < 64 {
                let room = 64 - head.len();
                head.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or(chunk));
            }
        })?;
        let name = String::from_utf8_lossy(entry.name(data)).into_owned();
        if cap < entry.usize && matches!(&result, Err(reason) if reason == PAST_LIMIT) {
            return Ok(ValidationDetail {
                validation: Validation::Unverified,
                notes: vec![format!(
                    "{name}: inflated entries exceed the validator budget of {} bytes",
                    limits.max_validator_memory
                )],
                checks: vec![ValidationCheck::new(
                    "zip_entry_crc",
                    None,
                    "not checked: over the decode budget",
                )],
                validated_bytes: entry.offset as u64,
            });
        }
        if let Ok((_, len)) = &result {
            remaining = remaining.saturating_sub(*len);
        }
        let problem = match result {
            Ok((crc, len)) if crc == entry.crc && len == entry.usize => None,
            Ok((_, len)) if len != entry.usize => Some(format!(
                "{name}: {len} bytes decoded, {} declared",
                entry.usize
            )),
            Ok(_) => Some(format!("{name}: CRC-32 mismatch")),
            Err(reason) => Some(format!("{name}: {reason}")),
        };
        if let Some(problem) = problem {
            return Ok(ValidationDetail {
                validation: Validation::Partial,
                notes: vec![problem.clone()],
                checks: vec![ValidationCheck::new("zip_entry_crc", Some(false), problem)],
                validated_bytes: entry.offset as u64,
            });
        }
        if is_main {
            main_head = Some(head);
        }
    }
    let decoded = archive.locals.iter().filter(|e| e.decodable()).count();
    let checks = vec![ValidationCheck::new(
        "zip_entry_crc",
        Some(true),
        format!("{decoded} entries decoded; CRC-32 and sizes match"),
    )];
    if kind == FileType::Zip {
        return Ok(finish_archive_validation(&archive, data, checks));
    }
    Ok(finish_package_validation(
        &archive,
        data,
        main_head.as_deref(),
        checks,
    ))
}

/// The end of an OOXML decode pass: every entry passed; the main part must
/// start as XML.
fn finish_package_validation(
    archive: &Archive,
    data: &[u8],
    main_head: Option<&[u8]>,
    mut checks: Vec<ValidationCheck>,
) -> ValidationDetail {
    let xml_ok = main_head.is_some_and(looks_like_xml);
    checks.push(ValidationCheck::new(
        "ooxml_main_part",
        Some(xml_ok),
        if xml_ok {
            "main part starts as XML"
        } else {
            "main part does not start as XML"
        },
    ));
    if !xml_ok {
        return ValidationDetail {
            validation: Validation::Partial,
            notes: vec!["main part does not start as XML".into()],
            checks,
            validated_bytes: 0,
        };
    }
    if !archive.problems.is_empty() {
        return ValidationDetail {
            validation: Validation::Partial,
            notes: archive.problems.clone(),
            checks,
            validated_bytes: 0,
        };
    }
    ValidationDetail {
        validation: Validation::Decoded,
        notes: vec![format!(
            "{} entries decoded; CRC-32 and sizes match the central directory",
            archive.locals.len()
        )],
        checks,
        validated_bytes: data.len() as u64,
    }
}

/// The end of a plain-ZIP decode pass: every decodable entry passed. Opaque
/// entries (encrypted, other methods) leave the archive unverified.
fn finish_archive_validation(
    archive: &Archive,
    data: &[u8],
    mut checks: Vec<ValidationCheck>,
) -> ValidationDetail {
    if !archive.problems.is_empty() {
        return ValidationDetail {
            validation: Validation::Partial,
            notes: archive.problems.clone(),
            checks,
            validated_bytes: 0,
        };
    }
    // The analysis notes already name the opaque entries.
    if let Some(note) = opaque_note(&archive.locals) {
        checks.push(ValidationCheck::new("zip_entry_content", None, note));
        return ValidationDetail {
            validation: Validation::Unverified,
            notes: Vec::new(),
            checks,
            validated_bytes: 0,
        };
    }
    ValidationDetail {
        validation: Validation::Decoded,
        notes: vec![format!(
            "{} entries decoded; CRC-32 and sizes match the central directory",
            archive.locals.len()
        )],
        checks,
        validated_bytes: data.len() as u64,
    }
}

fn partial(note: String, validated: u64) -> ValidationDetail {
    ValidationDetail {
        validation: Validation::Partial,
        notes: vec![note.clone()],
        checks: vec![ValidationCheck::new("zip_directory", Some(false), note)],
        validated_bytes: validated,
    }
}

/// Repair a truncated package: keep the leading local entries whose data is
/// complete and verifies, then append a rebuilt central directory and EOCD.
/// No entry content is invented.
pub(crate) fn build_repair(
    kind: FileType,
    data: &[u8],
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<Result<Vec<u8>, String>, WorkExhausted> {
    let locals = walk_locals(data, Profile::of(kind), work)?;
    if let LocalStop::Reject(reason) = locals.stop {
        return Ok(Err(reason));
    }
    let mut kept: Vec<LocalEntry> = Vec::new();
    let mut decoded = 0u64;
    for entry in locals.entries {
        // An entry that cannot be decoded cannot be shown intact; the salvage
        // stops before it rather than keep unchecked bytes.
        if !entry.decodable() {
            break;
        }
        decoded = decoded.saturating_add(entry.usize);
        if decoded > limits.max_validator_memory {
            break;
        }
        let ok = matches!(
            decode_entry(data, &entry, entry.usize, work, |_| {})?,
            Ok((crc, len)) if crc == entry.crc && len == entry.usize
        );
        if !ok {
            break;
        }
        kept.push(entry);
    }
    if kept.is_empty() {
        return Ok(Err("no complete ZIP entry verifies".into()));
    }
    if kind == FileType::Zip {
        if let Some(owner) = ooxml_owner(data, &kept, work)? {
            return Ok(Err(format!(
                "salvaged entries are a {} package",
                owner.label()
            )));
        }
    } else {
        match classify(data, &kept, work)? {
            Ok(package) if package.kind.file_type() == Some(kind) => {}
            Ok(package) => {
                return Ok(Err(format!("salvaged package is {}", package.kind.label())));
            }
            Err(reason) => return Ok(Err(format!("salvaged entries: {reason}"))),
        }
    }
    let prefix_end = kept.last().map_or(0, |e| e.next);
    let Some(prefix) = data.get(..prefix_end) else {
        return Ok(Err("salvaged prefix is outside the carve".into()));
    };
    let Ok(cd_offset) = u32::try_from(prefix_end) else {
        return Ok(Err("salvaged prefix needs ZIP64".into()));
    };
    let mut out = prefix.to_vec();
    for entry in &kept {
        let (Ok(csize), Ok(usz), Ok(local), Ok(name_len)) = (
            u32::try_from(entry.csize),
            u32::try_from(entry.usize),
            u32::try_from(entry.offset),
            u16::try_from(entry.name_len),
        ) else {
            return Ok(Err("salvaged entry needs ZIP64".into()));
        };
        out.extend_from_slice(&CENTRAL_SIG.to_le_bytes());
        out.extend_from_slice(&entry.version.to_le_bytes()); // made by
        out.extend_from_slice(&entry.version.to_le_bytes()); // needed
        out.extend_from_slice(&entry.flags.to_le_bytes());
        out.extend_from_slice(&entry.method.to_le_bytes());
        out.extend_from_slice(&entry.time.to_le_bytes());
        out.extend_from_slice(&entry.date.to_le_bytes());
        out.extend_from_slice(&entry.crc.to_le_bytes());
        out.extend_from_slice(&csize.to_le_bytes());
        out.extend_from_slice(&usz.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&[0u8; 12]); // extra, comment, disk, attributes
        out.extend_from_slice(&local.to_le_bytes());
        out.extend_from_slice(entry.name(data));
    }
    let cd_size = out.len() - prefix_end;
    let (Ok(count), Ok(cd_size)) = (u16::try_from(kept.len()), u32::try_from(cd_size)) else {
        return Ok(Err("rebuilt central directory needs ZIP64".into()));
    };
    out.extend_from_slice(&EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&[0u8; 2]);
    Ok(Ok(out))
}

/// D-800: how many bytes of the damaged archive a file made by
/// [`build_repair`] starts with; the rebuilt directory follows them.
pub(crate) fn repaired_prefix(rebuilt: &[u8]) -> Option<u64> {
    let record = rebuilt.len().checked_sub(EOCD_LEN)?;
    if le32(rebuilt, record)? != EOCD_SIG {
        return None;
    }
    le32(rebuilt, record + 16).map(u64::from)
}

/// The signature that opens an end-of-central-directory record, as the
/// bytes B-06 searches for (D-152).
pub(crate) const EOCD_NEEDLE: &[u8] = b"PK\x05\x06";

/// D-152: the length of the end-of-central-directory record, comment
/// included, that starts at `record`, when it is a plausible classic
/// single-disk record. B-06 uses it to find where a split archive ends; the
/// stitched archive is then checked by the analyzer and the CRC-32 of every
/// entry, so a false hit only costs one join attempt.
pub(crate) fn eocd_len(record: &[u8]) -> Option<usize> {
    if le32(record, 0)? != EOCD_SIG {
        return None;
    }
    let (disk, directory_disk) = (le16(record, 4)?, le16(record, 6)?);
    let (here, total) = (le16(record, 8)?, le16(record, 10)?);
    // ZIP64 archives keep 0xFFFF / 0xFFFFFFFF markers in these fields and are
    // not carved at all.
    let zip64 = total == u16::MAX || le32(record, 12)? == u32::MAX || le32(record, 16)? == u32::MAX;
    if disk != 0 || directory_disk != 0 || here != total || total == 0 || zip64 {
        return None;
    }
    Some(EOCD_LEN + usize::from(le16(record, 20)?))
}

/// Cheap header filter: a plausible local header whose first entry name can
/// belong to the given type. Interior `word/` entries cannot start an XLSX
/// and vice versa, which halves the duplicate candidates. A plain ZIP accepts
/// any plausible first name and any registered method (D-142).
pub(crate) fn plausible_header(kind: FileType, buf: &[u8], rel: usize) -> bool {
    let (Some(version), Some(flags), Some(method), Some(name_len)) = (
        le16(buf, rel + 4),
        le16(buf, rel + 6),
        le16(buf, rel + 8),
        le16(buf, rel + 26),
    ) else {
        return false;
    };
    let profile = Profile::of(kind);
    if version & 0xff > 63
        || (flags & FLAG_ENCRYPTED != 0 && profile == Profile::Ooxml)
        || !profile.method_allowed(method)
        || name_len == 0
        || usize::from(name_len) > MAX_NAME
    {
        return false;
    }
    let start = rel + LOCAL_LEN;
    let Some(name) = buf.get(start..start + usize::from(name_len)) else {
        // The name straddles the chunk boundary; let the analyzer decide.
        return true;
    };
    let shared: [&[u8]; 4] = [
        b"[Content_Types].xml",
        b"_rels/",
        b"docProps/",
        b"customXml/",
    ];
    let own: &[u8] = match kind {
        FileType::Docx => b"word/",
        FileType::Xlsx => b"xl/",
        FileType::Pptx => b"ppt/",
        FileType::Zip => return name_plausible(name),
        _ => return false,
    };
    name.starts_with(own) || shared.iter().any(|p| name.starts_with(p))
}

#[cfg(test)]
// Test fixtures build archives with fixed layouts.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use flate2::{write::DeflateEncoder, Compression};
    use std::io::Write;

    pub(crate) struct Part<'a> {
        pub name: &'a str,
        pub body: &'a [u8],
        pub deflate: bool,
        pub descriptor: bool,
    }

    fn part(name: &'static str, body: &'static [u8]) -> Part<'static> {
        Part {
            name,
            body,
            deflate: true,
            descriptor: false,
        }
    }

    pub(crate) fn build_zip(parts: &[Part<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for p in parts {
            let crc = crc32fast::hash(p.body);
            let payload = if p.deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(p.body).unwrap();
                enc.finish().unwrap()
            } else {
                p.body.to_vec()
            };
            let method: u16 = if p.deflate { 8 } else { 0 };
            let flags: u16 = if p.descriptor { 8 } else { 0 };
            let offset = out.len() as u32;
            let (h_crc, h_c, h_u) = if p.descriptor {
                (0, 0, 0)
            } else {
                (crc, payload.len() as u32, p.body.len() as u32)
            };
            out.extend_from_slice(&LOCAL_SIG.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0, 0, 0x21, 0]);
            out.extend_from_slice(&h_crc.to_le_bytes());
            out.extend_from_slice(&h_c.to_le_bytes());
            out.extend_from_slice(&h_u.to_le_bytes());
            out.extend_from_slice(&(p.name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(p.name.as_bytes());
            out.extend_from_slice(&payload);
            if p.descriptor {
                out.extend_from_slice(&DESCRIPTOR_SIG.to_le_bytes());
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                out.extend_from_slice(&(p.body.len() as u32).to_le_bytes());
            }
            central.extend_from_slice(&CENTRAL_SIG.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&flags.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&[0, 0, 0x21, 0]);
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            central.extend_from_slice(&(p.body.len() as u32).to_le_bytes());
            central.extend_from_slice(&(p.name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0u8; 12]);
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(p.name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&(parts.len() as u16).to_le_bytes());
        out.extend_from_slice(&(parts.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&[0u8; 2]);
        out
    }

    const DOCX_TYPES: &[u8] = br#"<?xml version="1.0"?><Types xmlns="x"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    const XLSX_TYPES: &[u8] = br#"<?xml version="1.0"?><Types><Override ContentType='application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml' PartName='/xl/workbook.xml'/></Types>"#;
    const BODY: &[u8] = b"<?xml version=\"1.0\"?><w:document>hello hello hello hello</w:document>";

    fn docx(descriptor: bool) -> Vec<u8> {
        let mut parts = vec![
            part("[Content_Types].xml", DOCX_TYPES),
            part("_rels/.rels", b"<Relationships/>"),
            part("word/document.xml", BODY),
        ];
        for p in &mut parts {
            p.descriptor = descriptor;
        }
        parts[1].deflate = false;
        build_zip(&parts)
    }

    fn analysis(need: Need) -> Analysis {
        match need {
            Need::Analyzed(a) => a,
            Need::More => panic!("more"),
            Need::Reject(r) => panic!("reject: {r}"),
            Need::WorkLimit => panic!("work"),
        }
    }

    #[test]
    fn d137_docx_complete_and_verified() {
        for descriptor in [false, true] {
            let mut data = docx(descriptor);
            let len = data.len();
            data.extend_from_slice(&[0xAA; 300]);
            let a = analysis(analyze(FileType::Docx, &data, false, None));
            assert!(a.complete);
            assert_eq!(a.end, len);
            assert_eq!(a.score, 100, "{:?}", a.notes);
            let d = validate_meter(
                FileType::Docx,
                &data[..len],
                &a,
                ValidationLimits::default(),
                None,
            )
            .unwrap();
            assert_eq!(d.validation, Validation::Decoded, "{:?}", d.notes);
        }
    }

    #[test]
    fn d137_docx_is_not_xlsx_and_vice_versa() {
        let data = docx(false);
        assert!(matches!(
            analyze(FileType::Xlsx, &data, false, None),
            Need::Reject(r) if r.contains("DOCX")
        ));
        let xlsx = build_zip(&[
            part("[Content_Types].xml", XLSX_TYPES),
            part("xl/workbook.xml", b"<workbook/>"),
        ]);
        assert!(analysis(analyze(FileType::Xlsx, &xlsx, false, None)).complete);
        assert!(matches!(
            analyze(FileType::Docx, &xlsx, false, None),
            Need::Reject(_)
        ));
    }

    #[test]
    fn d137_plain_zip_is_rejected() {
        let data = build_zip(&[part("a.txt", b"hello")]);
        assert!(matches!(
            analyze(FileType::Docx, &data, true, None),
            Need::Reject(r) if r.contains("Content_Types")
        ));
    }

    #[test]
    fn d137_interior_entry_is_rejected() {
        let data = docx(false);
        let second = memchr::memmem::find_iter(&data, &LOCAL_SIG.to_le_bytes())
            .nth(1)
            .unwrap();
        assert!(matches!(
            analyze(FileType::Docx, &data[second..], true, None),
            Need::Reject(r) if r.contains("larger ZIP")
        ));
    }

    #[test]
    fn d137_prefix_needs_more_then_truncates() {
        let data = docx(false);
        let cut = data.len() - 30;
        assert!(matches!(
            analyze(FileType::Docx, &data[..cut], false, None),
            Need::More
        ));
        let a = analysis(analyze(FileType::Docx, &data[..cut], true, None));
        assert!(!a.complete);
    }

    /// LZ-08 (D-837): an entry whose header and size fit is only found; its
    /// content was not read, so the note of a cut archive does not call it
    /// complete.
    #[test]
    fn d837_a_cut_archive_counts_entries_found_not_complete() {
        let data = docx(false);
        let cut = data.len() - 30;
        let a = analysis(analyze(FileType::Docx, &data[..cut], true, None));
        assert!(!a.complete);
        let note = &a.notes[0];
        assert!(!note.contains("complete"), "{note}");
        assert!(
            note.contains("entries found, content not checked"),
            "{note}"
        );
    }

    #[test]
    fn d137_crc_mismatch_is_partial() {
        let mut data = docx(false);
        // Flip a byte inside the stored _rels/.rels payload.
        let at = memchr::memmem::find(&data, b"<Relationships/>").unwrap();
        data[at + 1] ^= 0x20;
        let a = analysis(analyze(FileType::Docx, &data, false, None));
        let d =
            validate_meter(FileType::Docx, &data, &a, ValidationLimits::default(), None).unwrap();
        assert_eq!(d.validation, Validation::Partial);
        assert!(d.notes[0].contains("CRC"));
    }

    #[test]
    fn d137_false_declared_size_does_not_skip_the_decode_check() {
        let mut data = docx(false);
        let name = b"word/document.xml";
        let local = memchr::memmem::find(&data, name).unwrap() - 30;
        let central = memchr::memmem::rfind(&data, name).unwrap() - 46;
        let huge = 0x4000_0000u32.to_le_bytes();
        data[local + 22..local + 26].copy_from_slice(&huge);
        data[central + 24..central + 28].copy_from_slice(&huge);
        let a = analysis(analyze(FileType::Docx, &data, false, None));
        let d = validate_meter(
            FileType::Docx,
            &data,
            &a,
            ValidationLimits::new(1 << 20),
            None,
        )
        .unwrap();
        assert_eq!(d.validation, Validation::Partial, "{:?}", d.notes);
        assert!(d.notes[0].contains("declared"), "{:?}", d.notes);

        // An honest entry larger than the budget is left unverified.
        let honest = docx(false);
        let a = analysis(analyze(FileType::Docx, &honest, false, None));
        let d =
            validate_meter(FileType::Docx, &honest, &a, ValidationLimits::new(8), None).unwrap();
        assert_eq!(d.validation, Validation::Unverified, "{:?}", d.notes);
    }

    #[test]
    fn d137_repair_rebuilds_central_directory() {
        for descriptor in [false, true] {
            let data = docx(descriptor);
            let cd = memchr::memmem::find(&data, &CENTRAL_SIG.to_le_bytes()).unwrap();
            let cut = &data[..cd + 10];
            let repaired = build_repair(FileType::Docx, cut, ValidationLimits::default(), None)
                .unwrap()
                .unwrap();
            let a = analysis(analyze(FileType::Docx, &repaired, true, None));
            assert!(a.complete && a.end == repaired.len());
            let d = validate_meter(
                FileType::Docx,
                &repaired,
                &a,
                ValidationLimits::default(),
                None,
            )
            .unwrap();
            assert_eq!(d.validation, Validation::Decoded, "{:?}", d.notes);
        }
    }

    #[test]
    fn d137_repair_refuses_without_main_part() {
        let data = docx(false);
        let main = memchr::memmem::find(&data, b"word/document.xml").unwrap();
        let cut = &data[..main + 5];
        assert!(
            build_repair(FileType::Docx, cut, ValidationLimits::default(), None)
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn d137_plausible_header_splits_by_first_name() {
        let data = docx(false);
        assert!(plausible_header(FileType::Docx, &data, 0));
        assert!(plausible_header(FileType::Xlsx, &data, 0));
        let word = memchr::memmem::find_iter(&data, &LOCAL_SIG.to_le_bytes())
            .find(|&p| data[p + 30..].starts_with(b"word/"))
            .unwrap();
        assert!(plausible_header(FileType::Docx, &data, word));
        assert!(!plausible_header(FileType::Xlsx, &data, word));
    }

    #[test]
    fn d137_garbage_never_panics() {
        let data = docx(true);
        for cut in 0..data.len() {
            let _ = analyze(FileType::Docx, &data[..cut], true, None);
            let _ = build_repair(
                FileType::Docx,
                &data[..cut],
                ValidationLimits::default(),
                None,
            );
        }
        let mut noisy = data;
        for i in (0..noisy.len()).step_by(7) {
            noisy[i] = noisy[i].wrapping_mul(31).wrapping_add(7);
            let _ = analyze(FileType::Docx, &noisy, true, None);
        }
    }

    const PPTX_TYPES: &[u8] = br#"<Types><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/></Types>"#;

    fn decoded(kind: FileType, data: &[u8]) -> ValidationDetail {
        let a = analysis(analyze(kind, data, true, None));
        validate_meter(kind, data, &a, ValidationLimits::default(), None).unwrap()
    }

    #[test]
    fn d142_pptx_is_its_own_type() {
        let data = build_zip(&[
            part("[Content_Types].xml", PPTX_TYPES),
            part("ppt/presentation.xml", b"<p:presentation/>"),
        ]);
        let a = analysis(analyze(FileType::Pptx, &data, true, None));
        assert!(a.complete, "{:?}", a.notes);
        assert_eq!(a.score, 100);
        assert_eq!(
            decoded(FileType::Pptx, &data).validation,
            Validation::Decoded
        );
        for other in [FileType::Docx, FileType::Xlsx, FileType::Zip] {
            assert!(
                matches!(analyze(other, &data, true, None), Need::Reject(_)),
                "{other:?}"
            );
        }
    }

    #[test]
    fn d142_plain_zip_is_carved_and_verified() {
        let mut stored = part("b.bin", b"stored bytes stored bytes");
        stored.deflate = false;
        let data = build_zip(&[part("a.txt", b"hello hello hello"), stored]);
        let a = analysis(analyze(FileType::Zip, &data, true, None));
        assert!(a.complete);
        assert!(a.notes[0].starts_with("ZIP archive"), "{:?}", a.notes);
        assert_eq!(
            decoded(FileType::Zip, &data).validation,
            Validation::Decoded
        );
        let a = analysis(analyze(FileType::Zip, &data[..data.len() - 10], true, None));
        assert!(!a.complete);
    }

    #[test]
    fn d142_plain_zip_never_takes_an_office_package() {
        assert!(matches!(
            analyze(FileType::Zip, &docx(false), true, None),
            Need::Reject(r) if r.contains("DOCX")
        ));
    }

    /// Rewrite every method field (local and central) of `data` to `method`.
    fn with_method(mut data: Vec<u8>, method: u16, flags: u16) -> Vec<u8> {
        for sig in [LOCAL_SIG, CENTRAL_SIG] {
            let (method_at, flags_at) = if sig == LOCAL_SIG { (8, 6) } else { (10, 8) };
            let hits: Vec<usize> = memchr::memmem::find_iter(&data, &sig.to_le_bytes()).collect();
            for at in hits {
                data[at + method_at..at + method_at + 2].copy_from_slice(&method.to_le_bytes());
                data[at + flags_at..at + flags_at + 2].copy_from_slice(&flags.to_le_bytes());
            }
        }
        data
    }

    #[test]
    fn d142_opaque_zip_entries_stay_structural() {
        for (method, flags, word) in [(12u16, 0u16, "method"), (0, 1, "encrypted")] {
            let mut stored = part("a.bin", b"pretend these bytes are bzip2");
            stored.deflate = false;
            let data = with_method(build_zip(&[stored]), method, flags);
            let a = analysis(analyze(FileType::Zip, &data, true, None));
            assert!(a.complete, "{:?}", a.notes);
            assert!(a.notes.iter().any(|n| n.contains(word)), "{:?}", a.notes);
            let d = decoded(FileType::Zip, &data);
            assert_eq!(d.validation, Validation::Unverified, "{:?}", d.notes);
        }
    }

    #[test]
    fn d137_attribute_parser() {
        let tag = br#"<Override XPartName="/no" PartName='/a.xml' ContentType="t""#;
        assert_eq!(attribute(tag, b"PartName"), Some(&b"/a.xml"[..]));
        assert_eq!(attribute(tag, b"ContentType"), Some(&b"t"[..]));
        assert_eq!(attribute(tag, b"Missing"), None);
    }

    /// An end-of-central-directory record with `comment`, the way B-06 meets
    /// one at the end of a split archive.
    fn eocd_record(disk: u16, here: u16, total: u16, comment: &[u8]) -> Vec<u8> {
        let mut out = EOCD_NEEDLE.to_vec();
        out.extend_from_slice(&disk.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&here.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
        out.extend_from_slice(comment);
        out
    }

    #[test]
    fn d152_eocd_len_is_the_record_and_its_comment() {
        assert_eq!(eocd_len(&eocd_record(0, 3, 3, b"")), Some(EOCD_LEN));
        assert_eq!(
            eocd_len(&eocd_record(0, 3, 3, b"a comment")),
            Some(EOCD_LEN + 9)
        );
        // B-06 reads the fixed part only; the comment length says the rest.
        let record = eocd_record(0, 1, 1, b"abc");
        assert_eq!(eocd_len(&record[..EOCD_LEN]), Some(EOCD_LEN + 3));
    }

    #[test]
    fn d152_eocd_len_refuses_what_is_not_a_classic_single_disk_record() {
        assert_eq!(eocd_len(&eocd_record(1, 3, 3, b"")), None);
        assert_eq!(eocd_len(&eocd_record(0, 2, 3, b"")), None);
        assert_eq!(eocd_len(&eocd_record(0, 0, 0, b"")), None);
        assert_eq!(eocd_len(&eocd_record(0, u16::MAX, u16::MAX, b"")), None);
        let mut zip64 = eocd_record(0, 1, 1, b"");
        zip64[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(eocd_len(&zip64), None);
        assert_eq!(eocd_len(&[0u8; 30]), None);
        assert_eq!(eocd_len(&eocd_record(0, 1, 1, b"")[..21]), None);
        assert_eq!(eocd_len(&[]), None);
    }

    #[test]
    fn d152_eocd_len_never_panics() {
        let record = eocd_record(0, 1, 1, b"comment");
        for cut in 0..record.len() {
            let _ = eocd_len(&record[..cut]);
        }
        for i in 0..record.len() {
            let mut noisy = record.clone();
            noisy[i] = noisy[i].wrapping_mul(31).wrapping_add(7);
            let _ = eocd_len(&noisy);
        }
    }
}
