//! Bounded structural validation for PDF decode mode (H-19 stage 2).
//!
//! This module deliberately does not render page content. It verifies the
//! cross-reference graph, trailer fields, object headers and catalog chain so
//! that `validity=verified` means every mandatory *structural* check passed.
//! Work is bounded by [`ValidationLimits`] and by fixed caps on entries,
//! dictionary scans and inflated streams.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{
    Analysis, Validation, ValidationCheck, ValidationDetail, ValidationLimits, WorkExhausted,
    WorkMeter,
};
use flate2::{Decompress, FlushDecompress, Status as InflateStatus};
use std::collections::{HashMap, HashSet};

const MAX_XREF_ENTRIES: usize = 1_000_000;
const MAX_XREF_STREAM_BYTES: usize = 16 * 1024 * 1024;
const MAX_OBJECT_SCAN: usize = 64 * 1024;
const MAX_HEADER_PAIRS: usize = 1_000_000;
const MAX_PREV_DEPTH: usize = 8;
const INFLATE_BUFFER: usize = 64 * 1024;
// H-04 R2: bounded page-tree walk used only when validating a rebuilt PDF.
const MAX_PAGE_TREE_NODES: usize = 64;
const MAX_PAGE_TREE_KIDS: usize = 256;
const MAX_PAGE_TREE_DEPTH: usize = 8;
/// ISO 32000-1, annex F: the linearization dictionary lies within these bytes.
const LINEARIZED_HEAD: usize = 1024;

#[derive(Clone, Debug)]
enum ObjEntry {
    Uncompressed { offset: u64, generation: u16 },
    Compressed { object_stream: u64, index: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamKind {
    Classic,
    Xref,
}

#[derive(Debug)]
struct Section {
    /// The entries in use. D-813: `None` is one at offset 0, where no object
    /// can be.
    entries: Vec<(u64, Option<ObjEntry>)>,
    /// D-760 (review N4): object numbers this section marks free (`f` in a
    /// classic table, type 0 in a stream). They are tombstones in the
    /// newest-first merge, so an older revision cannot bring a freed object
    /// back.
    free: Vec<u64>,
    /// D-761: a classic section whose `/XRefStm` stream was merged into it.
    hybrid: bool,
    size: Option<u64>,
    root: Option<(u64, u16)>,
    prev: Option<u64>,
    xref_stm: Option<u64>,
    encrypt: bool,
    kind: StreamKind,
}

#[derive(Debug)]
enum Issue {
    Fail(&'static str, String),
    Unsupported(&'static str, String),
}

impl Issue {
    fn fail(name: &'static str, reason: impl Into<String>) -> Self {
        Self::Fail(name, reason.into())
    }

    fn unsupported(name: &'static str, reason: impl Into<String>) -> Self {
        Self::Unsupported(name, reason.into())
    }
}

#[derive(Default)]
struct Collector {
    checks: Vec<ValidationCheck>,
    notes: Vec<String>,
    failed: bool,
    unsupported: bool,
}

impl Collector {
    fn record(&mut self, name: &str, ok: Option<bool>, note: impl Into<String>) {
        let note = note.into();
        if let Some(existing) = self.checks.iter_mut().find(|c| c.name == name) {
            let overwrite = match (existing.ok, ok) {
                (Some(false), _) => false,
                (_, Some(false)) => true,
                (Some(true), None) => true,
                _ => false,
            };
            if overwrite {
                existing.ok = ok;
                existing.note = note;
            }
        } else {
            self.checks.push(ValidationCheck::new(name, ok, note));
        }
    }

    fn pass(&mut self, name: &str, note: impl Into<String>) {
        self.record(name, Some(true), note);
    }

    /// D-798: a part of the file that was not checked, in a file whose other
    /// checks still count.
    fn open(&mut self, name: &'static str, note: impl Into<String>) {
        let note = note.into();
        self.notes.push(note.clone());
        self.record(name, None, note);
    }

    fn fail(&mut self, name: &'static str, note: impl Into<String>) {
        let note = note.into();
        self.failed = true;
        self.notes.push(note.clone());
        self.record(name, Some(false), note);
    }

    fn unsupported(&mut self, name: &'static str, note: impl Into<String>) {
        let note = note.into();
        self.unsupported = true;
        self.notes.push(note.clone());
        self.record(name, None, note);
    }

    fn issue(&mut self, issue: Issue) {
        match issue {
            Issue::Fail(name, reason) => self.fail(name, reason),
            Issue::Unsupported(name, reason) => self.unsupported(name, reason),
        }
    }

    fn finish(mut self) -> ValidationDetail {
        let validation = if self.failed {
            Validation::Partial
        } else if self.unsupported {
            Validation::Unverified
        } else {
            self.notes.push(
                "PDF cross-reference, trailer, size and catalog checks passed; page content was not rendered"
                    .into(),
            );
            Validation::Decoded
        };
        ValidationDetail {
            validation,
            notes: self.notes,
            checks: self.checks,
            // The checks are structural and visit scattered offsets; they do
            // not certify a contiguous decoded byte prefix.
            validated_bytes: 0,
        }
    }
}

fn collect_xref_sections(
    selected: &[u8],
    limits: ValidationLimits,
    out: &mut Collector,
    startxref: u64,
    work: Option<&WorkMeter>,
) -> Result<Vec<Section>, WorkExhausted> {
    let mut sections: Vec<Section> = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut target = startxref;
    // D-220 (Low 19): one entry budget for the whole /Prev chain and its
    // /XRefStm sections, not a fresh one per section.
    let mut room = max_entries(limits);
    for depth in 0..=MAX_PREV_DEPTH {
        if !seen.insert(target) {
            out.fail("prev_chain", format!("/Prev cycle at byte {target}"));
            break;
        }
        match parse_section(selected, target, limits, work, room) {
            Ok(mut section) => {
                room = room.saturating_sub(section.entries.len() + section.free.len());
                check_section_start(out, selected, target);
                if let Some(stream_target) = section.xref_stm {
                    check_section_start(out, selected, stream_target);
                    match parse_section(selected, stream_target, limits, work, room) {
                        Ok(stream) if stream.kind == StreamKind::Xref => {
                            room = room.saturating_sub(stream.entries.len() + stream.free.len());
                            merge_hybrid(&mut section, stream);
                        }
                        Ok(_) => out.fail(
                            "xref_stream",
                            format!("/XRefStm at byte {stream_target} is not an xref stream"),
                        ),
                        Err(ValidatorAbort::Issue(issue)) => out.issue(issue),
                        Err(ValidatorAbort::Work(_)) => return Err(WorkExhausted),
                    }
                }
                let prev = section.prev;
                sections.push(section);
                match prev {
                    Some(prev) if depth < MAX_PREV_DEPTH => target = prev,
                    Some(_) => {
                        out.fail(
                            "prev_chain",
                            format!("/Prev chain exceeds {MAX_PREV_DEPTH} revisions"),
                        );
                        break;
                    }
                    None => break,
                }
            }
            Err(ValidatorAbort::Issue(issue)) => {
                out.issue(issue);
                break;
            }
            Err(ValidatorAbort::Work(_)) => return Err(WorkExhausted),
        }
    }
    Ok(sections)
}

/// D-798: an offset has to name the first byte of its section. White space
/// before it is read over here and by most readers, but not by all, so the
/// check stays open instead of passing.
fn check_section_start(out: &mut Collector, data: &[u8], target: u64) {
    let exact = usize::try_from(target).is_ok_and(|start| skip_ws(data, start) == start);
    if exact {
        out.pass(
            "startxref_target",
            format!("startxref target validated at byte {target}"),
        );
    } else {
        out.open(
            "startxref_target",
            format!("white space precedes the cross-reference section at byte {target}, which not every reader accepts"),
        );
    }
}

/// D-798: whether the file asks to be read as a linearized one. Its hint
/// tables, which place the objects of each page, are not checked here. With an
/// `/L` that is not the file's length, as after an incremental update, a
/// reader has to ignore them (ISO 32000-1, annex F), and so does this.
fn is_linearized(data: &[u8]) -> bool {
    let head = data.get(..LINEARIZED_HEAD).unwrap_or(data);
    let end = head.len();
    find_code(head, 0, end, b"<<", |_, _, _| true).is_some_and(|dict| {
        find_key(head, dict, end, b"/Linearized").is_some()
            && direct_int(head, dict..end, b"/L") == Some(data.len() as u64)
    })
}

/// D-761 (review N6): ISO 32000-1 7.5.8.4. In a hybrid-reference file the
/// classic trailer is the document trailer, so `/Root`, `/Size`, `/Prev` and
/// `/Encrypt` stay the classic section's. The stream named by `/XRefStm`
/// belongs to the same update section and is read before `/Prev`; a reader
/// that supports streams finds the objects it holds there, typically objects
/// in object streams that the table leaves out or marks free. Its in-use
/// entries are therefore placed first, and within the section an in-use
/// entry, from either part, outranks a free one. `/Encrypt` in either part
/// flags the file.
fn merge_hybrid(section: &mut Section, stream: Section) {
    let classic = std::mem::take(&mut section.entries);
    section.entries = stream.entries;
    section.entries.extend(classic);
    section.free.extend(stream.free);
    section.encrypt |= stream.encrypt;
    section.hybrid = true;
}

/// H-44: validation with the candidate's work budget. `Err` means the budget,
/// not the document, ended the checks; the scanner reports `WORK_LIMIT`.
pub(super) fn validate_meter(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    validate_inner(data, analysis, limits, false, work)
}

/// H-04 R2: a rebuilt trailer is only a proof of repair if the document still
/// has a readable page. Ordinary validation deliberately stays structural; the
/// stricter check applies only to the repair path. H-44 threads the work meter.
pub(super) fn validate_for_repair_meter(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    validate_inner(data, analysis, limits, true, work)
}

fn charge(work: Option<&WorkMeter>, bytes: u64) -> Result<(), WorkExhausted> {
    match work {
        Some(meter) => meter.charge(bytes),
        None => Ok(()),
    }
}

fn validate_inner(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
    require_readable_page: bool,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    let mut out = Collector::default();
    let selected = data.get(..analysis.end).unwrap_or(data);
    let Some(startxref) = find_startxref(selected) else {
        out.fail(
            "startxref_target",
            "no startxref value before the selected %%EOF",
        );
        return Ok(out.finish());
    };

    let sections = collect_xref_sections(selected, limits, &mut out, startxref, work)?;

    let Some(newest) = sections.first() else {
        return Ok(out.finish());
    };

    check_size(&mut out, newest, &sections);
    let has_stream = newest.kind == StreamKind::Xref || newest.hybrid;
    out.record(
        "xref_stream",
        Some(true),
        if has_stream {
            "xref stream parsed with bounded inflation"
        } else {
            "classic xref table parsed; no xref stream present"
        },
    );
    out.record(
        "stream_length",
        Some(true),
        if has_stream {
            "direct /Length matched the endstream position"
        } else {
            "classic xref has no xref stream length to check"
        },
    );
    out.record(
        "prev_chain",
        Some(true),
        if newest.prev.is_some() {
            "/Prev chain parsed with cycle and depth limits"
        } else {
            "no /Prev chain present"
        },
    );
    if newest.encrypt {
        out.pass(
            "encrypt",
            "encrypted PDF flagged; structure checked, encrypted content not decoded",
        );
    } else {
        out.pass("encrypt", "no /Encrypt entry in the selected trailer");
    }
    if is_linearized(selected) {
        out.open(
            "linearization",
            "the hint tables of this linearized PDF were not checked",
        );
    }

    // P13a: newest-first merge with a set instead of a linear scan per entry.
    // The order (first occurrence wins) is unchanged. D-760 (review N4): a
    // section's free entries come after its in-use ones and only mark the
    // number as seen, so an older revision's entry for an object a newer one
    // freed is discarded instead of resurrected. The tombstone holds for any
    // generation: a freed object's older generations are gone too.
    let mut entries: Vec<(u64, ObjEntry)> = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut lookup: HashMap<u64, usize> = HashMap::new();
    let mut at_zero = 0u64;
    for section in &sections {
        for (number, entry) in &section.entries {
            charge(work, 16)?;
            if !seen.insert(*number) {
                continue;
            }
            if let Some(entry) = entry {
                lookup.insert(*number, entries.len());
                entries.push((*number, entry.clone()));
            } else {
                at_zero += 1;
            }
        }
        for number in &section.free {
            charge(work, 16)?;
            seen.insert(*number);
        }
    }
    let mut cache = StreamCache::new(limits);
    match validate_compressed_entries(selected, &entries, &lookup, limits, &mut cache, work) {
        Ok(()) => {}
        Err(ValidatorAbort::Issue(issue)) => out.issue(issue),
        Err(ValidatorAbort::Work(_)) => return Err(WorkExhausted),
    }
    out.record(
        "xref_entries",
        Some(true),
        format!(
            "{} xref entries resolved to object headers or object streams",
            entries.len()
        ),
    );
    // D-813: some writers mark a deleted object this way instead of as free.
    // Readers take it for missing, which harms only a file that refers to it.
    if at_zero > 0 {
        out.open(
            "xref_entries",
            format!("{at_zero} object(s) in use have offset 0, as if deleted; whether the file needs them was not checked"),
        );
    }
    let view = XrefView {
        data: selected,
        entries: &entries,
        lookup: &lookup,
        limits,
    };
    check_root(&mut out, view, newest, &mut cache, work)?;
    if require_readable_page && !out.failed {
        check_page_tree(&mut out, view, newest, &mut cache, work)?;
    }
    Ok(out.finish())
}

/// H-22/D-124: the read-only xref view that every object lookup needs, so the
/// helpers take one argument instead of four.
#[derive(Clone, Copy)]
struct XrefView<'a> {
    data: &'a [u8],
    entries: &'a [(u64, ObjEntry)],
    lookup: &'a HashMap<u64, usize>,
    limits: ValidationLimits,
}

/// Resolve one xref object to its dictionary body, using only bounded helpers.
/// Missing or malformed objects are reported with the same check name as
/// `check_root`; the page-tree walk treats them as unreadable pages.
fn object_body_bytes(
    view: XrefView<'_>,
    number: u64,
    cache: &mut StreamCache,
    work: Option<&WorkMeter>,
) -> Result<Vec<u8>, ValidatorAbort> {
    let entry = view
        .lookup
        .get(&number)
        .and_then(|index| view.entries.get(*index))
        .map(|(_, entry)| entry)
        .ok_or_else(|| Issue::fail("startxref_target", format!("object {number} is absent")))?;
    object_bytes(view, number, entry, cache, work)
}

/// Body bytes for one already-resolved xref entry (H-44: shared by the root,
/// page-tree and compressed-entry checks).
fn object_bytes(
    view: XrefView<'_>,
    number: u64,
    entry: &ObjEntry,
    cache: &mut StreamCache,
    work: Option<&WorkMeter>,
) -> Result<Vec<u8>, ValidatorAbort> {
    match entry {
        ObjEntry::Uncompressed {
            offset,
            generation: gen,
        } => {
            let offset = usize::try_from(*offset)
                .map_err(|_| Issue::fail("startxref_target", "object offset is out of range"))?;
            let range = object_body(view.data, offset, number, *gen)?;
            charge(work, range.len() as u64)?;
            Ok(view.data.get(range).unwrap_or_default().to_vec())
        }
        ObjEntry::Compressed {
            object_stream,
            index,
        } => {
            let stream = cache.stream(
                view.data,
                view.entries,
                view.lookup,
                *object_stream,
                view.limits,
                work,
            )?;
            let range = object_stream_range(stream, *index, number)?;
            charge(work, range.len() as u64)?;
            Ok(stream.decoded.get(range).unwrap_or_default().to_vec())
        }
    }
}

/// H-04 R2: walk the catalog's page tree with hard node/depth bounds. A `/Count 0`
/// tree claims no page and is left alone (the synthetic repair fixtures use it);
/// otherwise at least one `/Type /Page` object must resolve inside the carved
/// bytes. Nested `/Pages` nodes are followed one bounded level at a time.
fn check_page_tree(
    out: &mut Collector,
    view: XrefView<'_>,
    newest: &Section,
    cache: &mut StreamCache,
    work: Option<&WorkMeter>,
) -> Result<(), WorkExhausted> {
    let Some((number, _)) = newest.root else {
        return Ok(());
    };
    let catalog = match object_body_bytes(view, number, cache, work) {
        Ok(body) => body,
        Err(ValidatorAbort::Work(_)) => return Err(WorkExhausted),
        Err(ValidatorAbort::Issue(_)) => return Ok(()),
    };
    let Some((pages_number, _)) = ref_value(&catalog, 0..catalog.len(), b"/Pages") else {
        out.fail("page_tree", "catalog has no direct /Pages reference");
        return Ok(());
    };
    let pages = match object_body_bytes(view, pages_number, cache, work) {
        Ok(body) => body,
        Err(ValidatorAbort::Work(_)) => return Err(WorkExhausted),
        Err(ValidatorAbort::Issue(_)) => {
            out.fail(
                "page_tree",
                format!("/Pages {pages_number} could not be resolved in the carved bytes"),
            );
            return Ok(());
        }
    };
    if name_value(&pages, 0..pages.len(), b"/Type") != Some(b"/Pages") {
        out.fail(
            "page_tree",
            format!("/Pages {pages_number} has no /Type /Pages entry"),
        );
        return Ok(());
    }
    let Some(declared) = direct_int(&pages, 0..pages.len(), b"/Count") else {
        out.fail("page_tree", "page tree has no direct /Count value");
        return Ok(());
    };
    if declared == 0 {
        out.pass("page_tree", "page tree declares no pages");
        return Ok(());
    }
    let mut queue = vec![(pages_number, 0usize)];
    let mut visited = HashSet::new();
    let mut readable = 0usize;
    let mut examined = 0usize;
    while let Some((number, depth)) = queue.pop() {
        if !visited.insert(number) || examined >= MAX_PAGE_TREE_NODES {
            continue;
        }
        examined += 1;
        let body = match object_body_bytes(view, number, cache, work) {
            Ok(body) => body,
            Err(ValidatorAbort::Work(_)) => return Err(WorkExhausted),
            Err(ValidatorAbort::Issue(_)) => continue,
        };
        match name_value(&body, 0..body.len(), b"/Type") {
            Some(b"/Page") => readable += 1,
            Some(b"/Pages") if depth < MAX_PAGE_TREE_DEPTH => {
                let Some(kids) = array_refs(&body, 0..body.len(), b"/Kids") else {
                    continue;
                };
                for kid in kids.into_iter().take(MAX_PAGE_TREE_KIDS) {
                    queue.push((kid.0, depth + 1));
                }
            }
            _ => {}
        }
    }
    if readable == 0 {
        out.fail(
            "page_tree",
            format!(
                "page tree declares {declared} page(s) but no /Type /Page object resolved ({examined} node(s) examined)"
            ),
        );
    } else {
        out.pass(
            "page_tree",
            format!("{readable} readable page object(s) resolved in the page tree"),
        );
    }
    Ok(())
}

fn check_size(out: &mut Collector, newest: &Section, sections: &[Section]) {
    let Some(size) = newest.size else {
        out.fail("xref_size", "selected trailer has no direct /Size");
        return;
    };
    if size == 0 {
        out.fail("xref_size", "/Size is zero");
        return;
    }
    if let Some((root, _)) = newest.root {
        if root >= size {
            out.fail(
                "xref_size",
                format!("/Root object {root} is outside /Size {size}"),
            );
            return;
        }
    }
    let mut seen = HashSet::new();
    for section in sections {
        for (number, _) in &section.entries {
            if *number >= size && seen.insert(*number) {
                out.fail(
                    "xref_size",
                    format!("object {number} is outside /Size {size}"),
                );
            }
        }
    }
    if !out.failed {
        out.pass("xref_size", format!("/Size {size} covers every xref entry"));
    }
}

fn check_root(
    out: &mut Collector,
    view: XrefView<'_>,
    newest: &Section,
    cache: &mut StreamCache,
    work: Option<&WorkMeter>,
) -> Result<(), WorkExhausted> {
    let Some((number, generation)) = newest.root else {
        out.fail(
            "root_catalog",
            "selected trailer has no direct /Root reference",
        );
        return Ok(());
    };
    let Some(entry) = view
        .lookup
        .get(&number)
        .and_then(|index| view.entries.get(*index))
        .map(|(_, entry)| entry)
    else {
        out.fail(
            "root_catalog",
            format!("/Root {number} {generation} R is absent from the xref"),
        );
        return Ok(());
    };
    // D-760: a reference names one generation of the object. A compressed
    // object has generation zero (ISO 32000-1 7.5.7).
    let held = match entry {
        ObjEntry::Uncompressed { generation, .. } => *generation,
        ObjEntry::Compressed { .. } => 0,
    };
    if held != generation {
        out.fail(
            "root_catalog",
            format!("/Root {number} {generation} R names generation {generation}, but the xref holds generation {held}"),
        );
        return Ok(());
    }
    let body = match object_bytes(view, number, entry, cache, work) {
        Ok(body) => body,
        Err(ValidatorAbort::Work(_)) => return Err(WorkExhausted),
        Err(ValidatorAbort::Issue(issue)) => {
            out.issue(issue);
            return Ok(());
        }
    };
    let body_range = 0..body.len();
    match name_value(&body, body_range, b"/Type") {
        Some(b"/Catalog") => out.pass(
            "root_catalog",
            format!("/Root {number} {generation} R resolves to /Type /Catalog"),
        ),
        Some(other) => out.fail(
            "root_catalog",
            format!(
                "/Root {number} {generation} R has /Type {} instead of /Catalog",
                String::from_utf8_lossy(other)
            ),
        ),
        None => out.fail(
            "root_catalog",
            format!("/Root {number} {generation} R has no /Type entry"),
        ),
    }
    Ok(())
}

fn parse_section(
    data: &[u8],
    offset: u64,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
    room: usize,
) -> Result<Section, ValidatorAbort> {
    let start = usize::try_from(offset).map_err(|_| {
        Issue::fail(
            "startxref_target",
            "startxref does not fit the address space",
        )
    })?;
    let pos = skip_ws(data, start);
    if starts_token(data, pos, b"xref") {
        parse_classic(data, pos, work, room)
    } else {
        let (number, _generation, body) = object_header(data, pos)?;
        if number == 0 {
            return Err(Issue::fail("startxref_target", "startxref points at object 0").into());
        }
        parse_xref_stream(data, body, limits, work, room)
    }
}

fn parse_classic(
    data: &[u8],
    start: usize,
    work: Option<&WorkMeter>,
    room: usize,
) -> Result<Section, ValidatorAbort> {
    let mut pos = start + b"xref".len();
    let mut entries = Vec::new();
    let mut free = Vec::new();
    let mut max_entries = room;
    loop {
        pos = skip_ws(data, pos);
        if starts_token(data, pos, b"trailer") {
            break;
        }
        let (first, next) = parse_uint(data, pos).ok_or_else(|| {
            Issue::fail("xref_entries", "malformed classic xref subsection header")
        })?;
        let (count, next) = parse_uint(data, next).ok_or_else(|| {
            Issue::fail("xref_entries", "malformed classic xref subsection count")
        })?;
        let count = usize::try_from(count).map_err(|_| {
            Issue::unsupported(
                "xref_entries",
                "xref subsection count exceeds address space",
            )
        })?;
        if count > max_entries {
            return Err(Issue::unsupported(
                "xref_entries",
                format!("xref subsection has {count} entries, budget allows {max_entries}"),
            )
            .into());
        }
        max_entries = max_entries.saturating_sub(count);
        pos = next;
        for index in 0..count {
            let object_number = first.checked_add(u64::try_from(index).unwrap_or(u64::MAX));
            let object_number = object_number
                .ok_or_else(|| Issue::fail("xref_entries", "xref object number overflow"))?;
            let (offset, next) = parse_uint(data, pos).ok_or_else(|| {
                Issue::fail(
                    "xref_entries",
                    format!("xref entry {object_number} has no offset"),
                )
            })?;
            let (generation, next) = parse_uint(data, next).ok_or_else(|| {
                Issue::fail(
                    "xref_entries",
                    format!("xref entry {object_number} has no generation"),
                )
            })?;
            let kind_pos = skip_ws(data, next);
            let kind = *data.get(kind_pos).ok_or_else(|| {
                Issue::fail(
                    "xref_entries",
                    format!("xref entry {object_number} has no n/f field"),
                )
            })?;
            pos = kind_pos + 1;
            if kind == b'n' && offset == 0 {
                entries.push((object_number, None));
            } else if kind == b'n' {
                let generation = u16::try_from(generation).map_err(|_| {
                    Issue::fail(
                        "xref_entries",
                        format!("xref entry {object_number} has generation {generation}"),
                    )
                })?;
                let (_, scanned) = object_body_scan(
                    data,
                    usize::try_from(offset).map_err(|_| {
                        Issue::fail(
                            "xref_entries",
                            format!("object {object_number} offset is out of range"),
                        )
                    })?,
                    object_number,
                    generation,
                )
                .map_err(|issue| match issue {
                    Issue::Fail(_, reason) => Issue::fail(
                        "xref_entries",
                        format!("object {object_number} xref entry: {reason}"),
                    ),
                    other => other,
                })?;
                // D-219 (Low 18), D-270: what is read to find the object is
                // work, not only the body it finds; charge it so a huge
                // classic table meets the work budget.
                charge(work, 16u64.saturating_add(scanned))?;
                let entry = ObjEntry::Uncompressed { offset, generation };
                entries.push((object_number, Some(entry)));
            } else if kind == b'f' {
                // D-760: kept as a tombstone for the revision merge.
                free.push(object_number);
            } else {
                return Err(Issue::fail(
                    "xref_entries",
                    format!("xref entry {object_number} has invalid type byte"),
                )
                .into());
            }
        }
    }

    let trailer = find_token(data, pos, data.len(), b"trailer")
        .ok_or_else(|| Issue::fail("xref_entries", "classic xref has no trailer dictionary"))?;
    let dict_end = find_token(data, trailer, data.len(), b"startxref")
        .unwrap_or_else(|| data.len().min(trailer.saturating_add(MAX_OBJECT_SCAN)));
    let dict = trailer + b"trailer".len()..dict_end;
    Ok(common_fields(
        data,
        dict,
        (entries, free),
        StreamKind::Classic,
    )?)
}

struct XrefStreamHeader {
    dict: std::ops::Range<usize>,
    pos: usize,
    stream_end: usize,
}

fn xref_stream_header(data: &[u8], body: usize) -> Result<XrefStreamHeader, Issue> {
    let stream = find_token(
        data,
        body,
        data.len().min(body + MAX_OBJECT_SCAN),
        b"stream",
    )
    .ok_or_else(|| Issue::fail("xref_stream", "xref stream object has no stream keyword"))?;
    let dict = body..stream;
    let pos = skip_eol(data, stream + b"stream".len());
    let length = direct_int(data, dict.clone(), b"/Length").ok_or_else(|| {
        Issue::unsupported(
            "stream_length",
            "xref stream /Length is not a direct integer",
        )
    })?;
    let length = usize::try_from(length)
        .map_err(|_| Issue::fail("stream_length", "xref stream /Length exceeds address space"))?;
    let stream_end = pos
        .checked_add(length)
        .ok_or_else(|| Issue::fail("stream_length", "xref stream /Length overflows"))?;
    if stream_end > data.len() {
        return Err(Issue::fail(
            "stream_length",
            "xref stream /Length extends past the selected PDF revision",
        ));
    }
    if !stream_length_matches(data, stream_end) {
        return Err(Issue::fail(
            "stream_length",
            "direct /Length does not agree with the endstream position",
        ));
    }
    Ok(XrefStreamHeader {
        dict,
        pos,
        stream_end,
    })
}

fn xref_widths(data: &[u8], dict: &std::ops::Range<usize>) -> Result<(u64, u64, u64), Issue> {
    let widths = array_ints(data, dict.clone(), b"/W")
        .ok_or_else(|| Issue::fail("xref_stream", "xref stream has no direct /W array"))?;
    let [w1, w2, w3] = widths.as_slice() else {
        return Err(Issue::fail(
            "xref_stream",
            "xref stream /W must contain three field widths",
        ));
    };
    if [w1, w2, w3].iter().any(|width| **width > 8) {
        return Err(Issue::unsupported(
            "xref_stream",
            "xref stream /W field wider than 64 bits",
        ));
    }
    let (w1, w2, w3) = (*w1, *w2, *w3);
    if w1.saturating_add(w2).saturating_add(w3) == 0 {
        return Err(Issue::fail(
            "xref_stream",
            "xref stream /W fields are all zero",
        ));
    }
    Ok((w1, w2, w3))
}

fn xref_index(data: &[u8], dict: &std::ops::Range<usize>, size: u64) -> Result<Vec<u64>, Issue> {
    let index = array_ints(data, dict.clone(), b"/Index").unwrap_or_else(|| vec![0, size]);
    if !index.len().is_multiple_of(2) {
        return Err(Issue::fail(
            "xref_entries",
            "xref stream /Index has an odd number of fields",
        ));
    }
    Ok(index)
}

fn decode_xref_entries(
    data: &[u8],
    payload: &[u8],
    index: &[u64],
    widths: (u64, u64, u64),
    room: usize,
    work: Option<&WorkMeter>,
) -> Result<XrefEntries, ValidatorAbort> {
    let (w1, w2, w3) = widths;
    let mut entries = Vec::new();
    let mut free = Vec::new();
    let mut budget = room;
    let mut cursor = 0usize;
    for pair in index.chunks(2) {
        let first = *pair.first().ok_or_else(|| {
            Issue::fail("xref_entries", "xref stream /Index has an empty field pair")
        })?;
        let count = *pair.get(1).ok_or_else(|| {
            Issue::fail(
                "xref_entries",
                "xref stream /Index has an odd number of fields",
            )
        })?;
        let count = usize::try_from(count).map_err(|_| {
            Issue::unsupported(
                "xref_entries",
                "xref stream range count exceeds address space",
            )
        })?;
        if count > budget {
            return Err(ValidatorAbort::from(Issue::unsupported(
                "xref_entries",
                format!("xref stream has {count} entries, budget allows {budget}"),
            )));
        }
        budget -= count;
        // H-43: every entry has a fixed stride; reading past the payload used
        // to yield type 0 (a free entry) and accept a truncated stream.
        let stride = w1
            .checked_add(w2)
            .and_then(|v| v.checked_add(w3))
            .ok_or_else(|| Issue::fail("xref_entries", "xref stream entry stride overflow"))?;
        let required = u64::try_from(count)
            .ok()
            .and_then(|count| count.checked_mul(stride))
            .and_then(|bytes| u64::try_from(cursor).ok()?.checked_add(bytes))
            .ok_or_else(|| Issue::fail("xref_entries", "xref stream payload size overflow"))?;
        if required > payload.len() as u64 {
            return Err(ValidatorAbort::from(Issue::fail(
                "xref_entries",
                format!(
                    "xref stream payload is {} byte(s), but {count} entries of {stride} byte(s) require {}",
                    payload.len(),
                    required
                ),
            )));
        }
        for item in 0..count {
            let number = first.checked_add(u64::try_from(item).unwrap_or(u64::MAX));
            let number = number
                .ok_or_else(|| Issue::fail("xref_entries", "xref stream object number overflow"))?;
            // PDF 32000-1 7.5.8.2: a zero-width type field defaults to 1.
            let (field_type, next) = if w1 == 0 {
                (1, cursor)
            } else {
                read_be(payload, cursor, w1)
            };
            let (field_two, next) = read_be(payload, next, w2);
            let (field_three, next) = read_be(payload, next, w3);
            cursor = next;
            match field_type {
                // D-760: a free entry is a tombstone for the revision merge.
                0 => free.push(number),
                1 if field_two == 0 => entries.push((number, None)),
                1 => {
                    let offset = usize::try_from(field_two).map_err(|_| {
                        Issue::fail(
                            "xref_entries",
                            format!("object {number} offset is out of range"),
                        )
                    })?;
                    let generation = u16::try_from(field_three).map_err(|_| {
                        Issue::fail(
                            "xref_entries",
                            format!("object {number} generation is out of range"),
                        )
                    })?;
                    let (_, scanned) =
                        object_body_scan(data, offset, number, generation).map_err(|issue| {
                            match issue {
                                Issue::Fail(_, reason) => Issue::fail(
                                    "xref_entries",
                                    format!("object {number} xref entry: {reason}"),
                                ),
                                other => other,
                            }
                        })?;
                    // D-270: what is read to find the object is work, as it
                    // is for a classic table.
                    charge(work, 16u64.saturating_add(scanned))?;
                    entries.push((
                        number,
                        Some(ObjEntry::Uncompressed {
                            offset: field_two,
                            generation,
                        }),
                    ));
                }
                2 => entries.push((
                    number,
                    Some(ObjEntry::Compressed {
                        object_stream: field_two,
                        index: field_three,
                    }),
                )),
                other => {
                    return Err(ValidatorAbort::from(Issue::fail(
                        "xref_entries",
                        format!("object {number} has unsupported xref type {other}"),
                    )))
                }
            }
        }
    }
    Ok((entries, free))
}

/// The in-use entries and the free object numbers of one xref section.
type XrefEntries = (Vec<(u64, Option<ObjEntry>)>, Vec<u64>);

fn parse_xref_stream(
    data: &[u8],
    body: usize,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
    room: usize,
) -> Result<Section, ValidatorAbort> {
    let header = xref_stream_header(data, body)?;
    let payload = decode_stream(
        data,
        header.dict.clone(),
        data.get(header.pos..header.stream_end).unwrap_or_default(),
        max_inflate(limits),
        "xref_stream",
    )?;
    let widths = xref_widths(data, &header.dict)?;
    let size = direct_int(data, header.dict.clone(), b"/Size")
        .ok_or_else(|| Issue::fail("xref_size", "xref stream has no direct /Size"))?;
    let index = xref_index(data, &header.dict, size)?;
    let entries = decode_xref_entries(data, &payload, &index, widths, room, work)?;
    Ok(common_fields(data, header.dict, entries, StreamKind::Xref)?)
}

fn common_fields(
    data: &[u8],
    dict: std::ops::Range<usize>,
    (entries, free): XrefEntries,
    kind: StreamKind,
) -> Result<Section, Issue> {
    let type_name = name_value(data, dict.clone(), b"/Type");
    if kind == StreamKind::Xref && type_name != Some(b"/XRef".as_slice()) {
        return Err(Issue::fail(
            "xref_stream",
            format!(
                "xref stream /Type is {} instead of /XRef",
                String::from_utf8_lossy(type_name.unwrap_or_default())
            ),
        ));
    }
    let size = direct_int(data, dict.clone(), b"/Size");
    let root = ref_value(data, dict.clone(), b"/Root");
    let prev = direct_offset(data, &dict, b"/Prev", "prev_chain")?;
    let xref_stm = direct_offset(data, &dict, b"/XRefStm", "xref_stream")?;
    let encrypt = find_key(data, dict.start, dict.end, b"/Encrypt").is_some();
    Ok(Section {
        entries,
        free,
        hybrid: false,
        size,
        root,
        prev,
        xref_stm,
        encrypt,
        kind,
    })
}

/// D-762: a byte offset key of a trailer (`/Prev`, `/XRefStm`). Absent is
/// `None`; present but not a direct integer (an indirect reference, say) is
/// unsupported rather than silently taken as absent.
fn direct_offset(
    data: &[u8],
    dict: &std::ops::Range<usize>,
    key: &[u8],
    check: &'static str,
) -> Result<Option<u64>, Issue> {
    if find_key(data, dict.start, dict.end, key).is_none() {
        return Ok(None);
    }
    direct_int(data, dict.clone(), key)
        .map(Some)
        .ok_or_else(|| {
            Issue::unsupported(
                check,
                format!(
                    "trailer {} is not a direct integer",
                    String::from_utf8_lossy(key)
                ),
            )
        })
}

fn object_header(data: &[u8], offset: usize) -> Result<(u64, u16, usize), Issue> {
    let pos = skip_ws(data, offset);
    let (number, next) = parse_uint(data, pos)
        .ok_or_else(|| Issue::fail("startxref_target", "expected an object header at startxref"))?;
    let (generation, next) = parse_uint(data, next)
        .ok_or_else(|| Issue::fail("startxref_target", "object header has no generation"))?;
    let obj_token = skip_ws(data, next);
    if !starts_token(data, obj_token, b"obj") {
        return Err(Issue::fail(
            "startxref_target",
            "startxref does not point at an object header",
        ));
    }
    let pos = obj_token + b"obj".len();
    let generation = u16::try_from(generation)
        .map_err(|_| Issue::fail("startxref_target", "object generation is out of range"))?;
    Ok((number, generation, pos))
}

fn object_body(
    data: &[u8],
    offset: usize,
    expected_number: u64,
    expected_generation: u16,
) -> Result<std::ops::Range<usize>, Issue> {
    object_body_scan(data, offset, expected_number, expected_generation).map(|(range, _)| range)
}

/// [`object_body`] and the bytes read to find it, for the work meter (D-270).
/// D-816: they count from `offset`, because white space without a limit may
/// stand in front of the header.
fn object_body_scan(
    data: &[u8],
    offset: usize,
    expected_number: u64,
    expected_generation: u16,
) -> Result<(std::ops::Range<usize>, u64), Issue> {
    let (number, generation, body) = object_header(data, offset)?;
    if number != expected_number || generation != expected_generation {
        return Err(Issue::fail(
            "startxref_target",
            format!(
                "expected {expected_number} {expected_generation} obj at byte {offset}, found {number} {generation}"
            ),
        ));
    }
    // D-229: the body is the object's dictionary or value. It ends at its
    // `endobj`, or just after its `stream` keyword, so stream data is never
    // searched for keys or for the next object header. D-173 (H2): an object
    // without its own `endobj` must not borrow the next object's dictionary,
    // so the body also ends at the next `N G obj` header. D-815: one walk
    // stops at the first of the three, so an object costs its own length.
    let window = data.len().min(body.saturating_add(MAX_OBJECT_SCAN));
    let mut end = window;
    let stop = walk_code(data, body, window, |pos, _, _| {
        let at = |token: &[u8]| pos + token.len() <= window && is_token(data, pos, token);
        end = match data.get(pos) {
            Some(b'e') if at(b"endobj") => pos,
            Some(b's') if at(b"stream") => pos + b"stream".len(),
            Some(b'o') if at(b"obj") => match header_before(data, body, pos) {
                Some(header) => header,
                None => return false,
            },
            _ => return false,
        };
        true
    });
    let read = stop.unwrap_or(window).saturating_sub(offset) as u64;
    Ok((body..end, read))
}

/// Where the `N G` of a header ending in the `obj` at `obj` starts, when the
/// two numbers are there and both lie at or after `floor`.
fn header_before(data: &[u8], floor: usize, obj: usize) -> Option<usize> {
    let digits_back = |end: usize| -> Option<usize> {
        let mut at = end;
        while at > floor && data.get(at - 1).is_some_and(u8::is_ascii_digit) {
            at -= 1;
        }
        (at < end).then_some(at)
    };
    let ws_back = |end: usize| -> Option<usize> {
        let mut at = end;
        while at > floor
            && data
                .get(at - 1)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == 0)
        {
            at -= 1;
        }
        (at < end).then_some(at)
    };
    let generation = digits_back(ws_back(obj)?)?;
    let number = digits_back(ws_back(generation)?)?;
    let before = number.checked_sub(1).and_then(|p| data.get(p)).copied();
    (number == floor || before.is_none_or(is_delim)).then_some(number)
}

struct ObjectStream {
    decoded: Vec<u8>,
    first: usize,
    numbers: Vec<u64>,
    offsets: Vec<u64>,
    /// Offsets sorted once per stream (P13b/P13g): the next object's start is
    /// a binary search instead of a linear scan per compressed entry.
    sorted_offsets: Vec<u64>,
}

/// A validator-local object-stream cache (P13g). One inflated stream can be
/// referenced by many compressed objects and by the root/page-tree walk; it is
/// inflated once. The cache is bounded by the validator memory budget and is
/// cleared when a new stream would exceed it, so at most one stream over the
/// budget is retained.
struct StreamCache {
    streams: HashMap<u64, ObjectStream>,
    decoded_bytes: usize,
    max_bytes: usize,
}

enum ValidatorAbort {
    Issue(Issue),
    Work(WorkExhausted),
}

impl From<Issue> for ValidatorAbort {
    fn from(issue: Issue) -> Self {
        Self::Issue(issue)
    }
}

impl From<WorkExhausted> for ValidatorAbort {
    fn from(_: WorkExhausted) -> Self {
        Self::Work(WorkExhausted)
    }
}

impl StreamCache {
    fn new(limits: ValidationLimits) -> Self {
        Self {
            streams: HashMap::new(),
            decoded_bytes: 0,
            max_bytes: usize::try_from(limits.max_validator_memory).unwrap_or(usize::MAX),
        }
    }

    fn stream<'a>(
        &'a mut self,
        data: &[u8],
        entries: &[(u64, ObjEntry)],
        lookup: &HashMap<u64, usize>,
        object_stream: u64,
        limits: ValidationLimits,
        work: Option<&WorkMeter>,
    ) -> Result<&'a ObjectStream, ValidatorAbort> {
        if !self.streams.contains_key(&object_stream) {
            let loaded = load_object_stream(data, entries, lookup, object_stream, limits)?;
            // The inflate output and parsed header tables are validator
            // scratch; charge the decoded bytes so a stream farm cannot run
            // outside --max-work-per-candidate.
            charge(work, loaded.decoded.len() as u64)?;
            let footprint = loaded
                .decoded
                .len()
                .saturating_add(loaded.numbers.len().saturating_mul(8))
                .saturating_add(loaded.offsets.len().saturating_mul(8))
                .saturating_add(loaded.sorted_offsets.len().saturating_mul(8));
            if self.decoded_bytes.saturating_add(footprint) > self.max_bytes {
                self.streams.clear();
                self.decoded_bytes = 0;
            }
            self.decoded_bytes = self.decoded_bytes.saturating_add(footprint);
            self.streams.insert(object_stream, loaded);
        }
        self.streams.get(&object_stream).ok_or_else(|| {
            ValidatorAbort::Issue(Issue::fail(
                "xref_entries",
                format!("object stream {object_stream} was not loaded"),
            ))
        })
    }
}

fn validate_compressed_entries(
    data: &[u8],
    entries: &[(u64, ObjEntry)],
    lookup: &HashMap<u64, usize>,
    limits: ValidationLimits,
    cache: &mut StreamCache,
    work: Option<&WorkMeter>,
) -> Result<(), ValidatorAbort> {
    for (number, entry) in entries {
        let ObjEntry::Compressed {
            object_stream,
            index,
        } = entry
        else {
            continue;
        };
        charge(work, 32)?;
        let stream = cache.stream(data, entries, lookup, *object_stream, limits, work)?;
        charge(work, 16)?;
        object_stream_range(stream, *index, *number)?;
    }
    Ok(())
}

fn load_object_stream(
    data: &[u8],
    entries: &[(u64, ObjEntry)],
    lookup: &HashMap<u64, usize>,
    object_stream: u64,
    limits: ValidationLimits,
) -> Result<ObjectStream, Issue> {
    let entry = lookup
        .get(&object_stream)
        .and_then(|index| entries.get(*index))
        .map(|(_, entry)| entry)
        .ok_or_else(|| {
            Issue::fail(
                "xref_entries",
                format!("compressed object references missing object stream {object_stream}"),
            )
        })?;
    let (offset, generation) = match entry {
        ObjEntry::Uncompressed { offset, generation } => (*offset, *generation),
        ObjEntry::Compressed { .. } => {
            return Err(Issue::unsupported(
                "xref_entries",
                "object stream is itself compressed",
            ))
        }
    };
    let offset = usize::try_from(offset).map_err(|_| {
        Issue::fail(
            "xref_entries",
            format!("object stream {object_stream} offset is out of range"),
        )
    })?;
    let body = object_body(data, offset, object_stream, generation)?;
    let stream = find_token(data, body.start, body.end, b"stream")
        .ok_or_else(|| Issue::fail("xref_entries", "object stream has no stream keyword"))?;
    let dict = body.start..stream;
    if name_value(data, dict.clone(), b"/Type") != Some(b"/ObjStm".as_slice()) {
        return Err(Issue::fail(
            "xref_entries",
            format!("object {object_stream} is not an /ObjStm"),
        ));
    }
    let count = direct_int(data, dict.clone(), b"/N")
        .ok_or_else(|| Issue::unsupported("xref_entries", "object stream has no direct /N"))?;
    let first = direct_int(data, dict.clone(), b"/First")
        .ok_or_else(|| Issue::unsupported("xref_entries", "object stream has no direct /First"))?;
    let length = direct_int(data, dict.clone(), b"/Length").ok_or_else(|| {
        Issue::unsupported("stream_length", "object stream /Length is not direct")
    })?;
    let pos = skip_eol(data, stream + b"stream".len());
    let length = usize::try_from(length).map_err(|_| {
        Issue::fail(
            "stream_length",
            "object stream /Length exceeds address space",
        )
    })?;
    let end = pos
        .checked_add(length)
        .ok_or_else(|| Issue::fail("stream_length", "object stream /Length overflows"))?;
    if end > data.len() {
        return Err(Issue::fail(
            "stream_length",
            "object stream /Length extends past the selected PDF revision",
        ));
    }
    if !stream_length_matches(data, end) {
        return Err(Issue::fail(
            "stream_length",
            "object stream /Length does not agree with endstream",
        ));
    }
    let decoded = decode_stream(
        data,
        dict,
        data.get(pos..end).unwrap_or_default(),
        max_inflate(limits),
        "xref_entries",
    )?;
    let first = usize::try_from(first)
        .map_err(|_| Issue::fail("xref_entries", "object stream /First exceeds address space"))?;
    let count = usize::try_from(count).map_err(|_| {
        Issue::unsupported("xref_entries", "object stream /N exceeds address space")
    })?;
    if count > MAX_HEADER_PAIRS {
        return Err(Issue::unsupported(
            "xref_entries",
            format!("object stream has {count} headers, budget allows {MAX_HEADER_PAIRS}"),
        ));
    }
    let mut cursor = 0usize;
    let mut numbers = Vec::new();
    let mut offsets = Vec::new();
    for _ in 0..count {
        let (number, next) = parse_uint(&decoded, cursor).ok_or_else(|| {
            Issue::fail(
                "xref_entries",
                "object stream header has a malformed object number",
            )
        })?;
        let (offset, next) = parse_uint(&decoded, next).ok_or_else(|| {
            Issue::fail(
                "xref_entries",
                "object stream header has a malformed offset",
            )
        })?;
        numbers.push(number);
        offsets.push(offset);
        cursor = next;
    }
    let mut sorted_offsets = offsets.clone();
    sorted_offsets.sort_unstable();
    Ok(ObjectStream {
        decoded,
        first,
        numbers,
        offsets,
        sorted_offsets,
    })
}

fn object_stream_range(
    stream: &ObjectStream,
    index: u64,
    expected_number: u64,
) -> Result<std::ops::Range<usize>, Issue> {
    let index = usize::try_from(index)
        .map_err(|_| Issue::fail("xref_entries", "compressed index exceeds address space"))?;
    let number = *stream.numbers.get(index).ok_or_else(|| {
        Issue::fail(
            "xref_entries",
            format!("compressed index {index} is outside the object stream"),
        )
    })?;
    if number != expected_number {
        return Err(Issue::fail(
            "xref_entries",
            format!("compressed index {index} holds object {number}, expected {expected_number}"),
        ));
    }
    let raw_offset = *stream
        .offsets
        .get(index)
        .ok_or_else(|| Issue::fail("xref_entries", "compressed object offset is missing"))?;
    let offset = usize::try_from(raw_offset).map_err(|_| {
        Issue::fail(
            "xref_entries",
            "compressed object offset exceeds address space",
        )
    })?;
    let start = stream
        .first
        .checked_add(offset)
        .ok_or_else(|| Issue::fail("xref_entries", "compressed object offset overflows"))?;
    // P13b/P13g: the next offset is the first sorted value greater than this
    // one; the old code rescanned every offset for every compressed object.
    let next = stream
        .sorted_offsets
        .partition_point(|value| *value <= raw_offset);
    let end = stream
        .sorted_offsets
        .get(next..)
        .unwrap_or(&[])
        .iter()
        .find_map(|value| usize::try_from(*value).ok())
        .and_then(|value| stream.first.checked_add(value))
        .unwrap_or(stream.decoded.len())
        .min(stream.decoded.len());
    if start > end || start > stream.decoded.len() {
        return Err(Issue::fail(
            "xref_entries",
            "compressed object offset is outside the inflated object stream",
        ));
    }
    Ok(start..end)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    Raw,
    Flate,
}

fn stream_filter(data: &[u8], dict: std::ops::Range<usize>) -> Result<Filter, Issue> {
    let Some(at) = find_key(data, dict.start, dict.end, b"/Filter") else {
        return Ok(Filter::Raw);
    };
    let pos = skip_ws_comments(data, at, dict.end);
    // D-231: a one-element filter array is the same filter as its name.
    let filter = if data.get(pos) == Some(&b'[') {
        let inner = skip_ws_comments(data, pos + 1, dict.end);
        let name = name_at(data, inner, dict.end);
        let close = name.map(|n| skip_ws_comments(data, inner + n.len(), dict.end));
        match (name, close.and_then(|c| data.get(c))) {
            (Some(name), Some(b']')) => Some(name),
            _ => None,
        }
    } else {
        name_at(data, pos, dict.end)
    };
    match filter {
        Some(b"/FlateDecode" | b"/Fl") => Ok(Filter::Flate),
        Some(other) => Err(Issue::unsupported(
            "xref_stream",
            format!(
                "unsupported stream filter {}; only FlateDecode is validated",
                String::from_utf8_lossy(other)
            ),
        )),
        None => Err(Issue::unsupported(
            "xref_stream",
            "stream /Filter is not one direct filter name",
        )),
    }
}

/// The name token starting at `pos`, if one starts there.
fn name_at(data: &[u8], pos: usize, end: usize) -> Option<&[u8]> {
    if data.get(pos) != Some(&b'/') || pos >= end {
        return None;
    }
    let mut stop = pos + 1;
    while stop < end && !data.get(stop).is_some_and(|byte: &u8| is_delim(*byte)) {
        stop += 1;
    }
    data.get(pos..stop)
}

/// D-230: PNG predictor parameters from a stream's `/DecodeParms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PngPredictor {
    /// Bytes per complete pixel, at least one.
    bpp: usize,
    /// Bytes per row, without the filter-type byte.
    row: usize,
}

/// The predictor a stream's `/DecodeParms` asks for: `None` for no predictor,
/// unsupported for anything other than a direct dictionary with predictor 1
/// or a PNG predictor (10-15).
fn decode_parms(
    data: &[u8],
    dict: std::ops::Range<usize>,
    max: usize,
    check: &'static str,
) -> Result<Option<PngPredictor>, Issue> {
    let Some(at) = find_key(data, dict.start, dict.end, b"/DecodeParms") else {
        return Ok(None);
    };
    let open = skip_ws_comments(data, at, dict.end);
    let unsupported = |why: &str| Issue::unsupported(check, format!("stream /DecodeParms {why}"));
    if data.get(open..open + 2) != Some(b"<<".as_slice()) {
        return Err(unsupported("is not a direct dictionary"));
    }
    let close = find_code(data, open, dict.end, b">>", |_, dicts, _| dicts == 1)
        .ok_or_else(|| unsupported("is not closed"))?;
    let parms = open..close + 2;
    let int = |key: &[u8], default: u64| -> Result<u64, Issue> {
        match find_key(data, parms.start, parms.end, key) {
            None => Ok(default),
            Some(_) => direct_int(data, parms.clone(), key)
                .ok_or_else(|| unsupported("has a value that is not a direct integer")),
        }
    };
    let predictor = int(b"/Predictor", 1)?;
    if predictor == 1 {
        return Ok(None);
    }
    if !(10..=15).contains(&predictor) {
        return Err(unsupported(&format!(
            "asks for predictor {predictor}; only PNG predictors are validated"
        )));
    }
    let colors = int(b"/Colors", 1)?;
    let bits = int(b"/BitsPerComponent", 8)?;
    let columns = int(b"/Columns", 1)?;
    if !(1..=4).contains(&colors) || ![1, 2, 4, 8, 16].contains(&bits) || columns == 0 {
        return Err(unsupported("has predictor parameters out of range"));
    }
    let bits_per_pixel = colors * bits;
    let row = columns
        .checked_mul(bits_per_pixel)
        .map(|b| b.div_ceil(8))
        .and_then(|b| usize::try_from(b).ok())
        // D-271: the row (and the prior row `unpredict` keeps) is held in
        // memory, so it is bounded by the validator limit, not a constant.
        .filter(|&b| b <= max.min(MAX_XREF_STREAM_BYTES))
        .ok_or_else(|| unsupported("has a row length out of range"))?;
    let bpp = usize::try_from(bits_per_pixel.div_ceil(8))
        .unwrap_or(1)
        .max(1);
    Ok(Some(PngPredictor { bpp, row }))
}

/// Undo the PNG row filters of an inflated stream.
fn unpredict(input: &[u8], png: PngPredictor, check: &'static str) -> Result<Vec<u8>, Issue> {
    let stride = png.row.saturating_add(1);
    if !input.len().is_multiple_of(stride) {
        return Err(Issue::fail(
            check,
            format!(
                "predicted stream of {} bytes is not a whole number of {stride}-byte rows",
                input.len()
            ),
        ));
    }
    let mut out = Vec::with_capacity(input.len() / stride * png.row);
    let mut prior = vec![0u8; png.row];
    for line in input.chunks_exact(stride) {
        let (kind, raw) = line.split_first().unwrap_or((&0, &[]));
        let mut row = raw.to_vec();
        for i in 0..row.len() {
            let left = i
                .checked_sub(png.bpp)
                .and_then(|j| row.get(j))
                .copied()
                .unwrap_or(0);
            let up = prior.get(i).copied().unwrap_or(0);
            let corner = i
                .checked_sub(png.bpp)
                .and_then(|j| prior.get(j))
                .copied()
                .unwrap_or(0);
            let add = match kind {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => paeth(left, up, corner),
                other => {
                    return Err(Issue::fail(
                        check,
                        format!("predicted stream row has filter type {other}"),
                    ))
                }
            };
            if let Some(byte) = row.get_mut(i) {
                *byte = byte.wrapping_add(add);
            }
        }
        out.extend_from_slice(&row);
        prior = row;
    }
    Ok(out)
}

fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    let p = i16::from(left) + i16::from(up) - i16::from(corner);
    let (pa, pb, pc) = (
        (p - i16::from(left)).abs(),
        (p - i16::from(up)).abs(),
        (p - i16::from(corner)).abs(),
    );
    if pa <= pb && pa <= pc {
        left
    } else if pb <= pc {
        up
    } else {
        corner
    }
}

/// Inflate a stream and undo its predictor.
fn decode_stream(
    data: &[u8],
    dict: std::ops::Range<usize>,
    input: &[u8],
    max: usize,
    check: &'static str,
) -> Result<Vec<u8>, Issue> {
    let filter = stream_filter(data, dict.clone())?;
    let predictor = decode_parms(data, dict, max, check)?;
    let decoded = inflate_bounded(input, filter, max, check)?;
    match predictor {
        Some(png) => unpredict(&decoded, png, check),
        None => Ok(decoded),
    }
}

fn inflate_bounded(
    input: &[u8],
    filter: Filter,
    max: usize,
    check: &'static str,
) -> Result<Vec<u8>, Issue> {
    if filter == Filter::Raw {
        if input.len() > max {
            return Err(Issue::unsupported(
                check,
                format!("stream has {} bytes, budget allows {max}", input.len()),
            ));
        }
        return Ok(input.to_vec());
    }
    let mut decoder = Decompress::new(true);
    let mut out = Vec::new();
    let mut buffer = vec![0u8; INFLATE_BUFFER];
    let mut pos = 0usize;
    loop {
        let before_in = decoder.total_in();
        let before_out = decoder.total_out();
        let status = decoder
            .decompress(
                input.get(pos..).unwrap_or_default(),
                &mut buffer,
                FlushDecompress::None,
            )
            .map_err(|e| Issue::fail(check, format!("stream inflate failed: {e}")))?;
        let consumed = usize::try_from(decoder.total_in() - before_in).unwrap_or(usize::MAX);
        let written = usize::try_from(decoder.total_out() - before_out).unwrap_or(usize::MAX);
        pos = pos.saturating_add(consumed);
        let allowed = max.saturating_sub(out.len());
        if written > allowed {
            return Err(Issue::unsupported(
                check,
                format!("inflated stream exceeds the {max} byte budget"),
            ));
        }
        out.extend_from_slice(buffer.get(..written).unwrap_or_default());
        if status == InflateStatus::StreamEnd {
            return Ok(out);
        }
        if consumed == 0 && written == 0 {
            return Err(Issue::fail(check, "stream inflate made no progress"));
        }
    }
}

fn max_entries(limits: ValidationLimits) -> usize {
    usize::try_from(limits.max_validator_memory)
        .unwrap_or(usize::MAX)
        .checked_div(20)
        .unwrap_or(MAX_XREF_ENTRIES)
        .clamp(1, MAX_XREF_ENTRIES)
}

fn max_inflate(limits: ValidationLimits) -> usize {
    usize::try_from(limits.max_validator_memory)
        .unwrap_or(usize::MAX)
        .clamp(1, MAX_XREF_STREAM_BYTES)
}

fn find_startxref(data: &[u8]) -> Option<u64> {
    let pos = memchr::memmem::rfind(data, b"startxref")?;
    let pos = skip_ws(data, pos + b"startxref".len());
    let (value, _) = parse_uint(data, pos)?;
    Some(value)
}

/// D-229: the first `pat` in `data[start..end]` that lies in PDF code, not
/// inside a literal string, a hex string or a comment, and that `accept`
/// takes. `accept` gets the match position and the dictionary and array depth
/// there, counted from `start`.
fn find_code(
    data: &[u8],
    start: usize,
    end: usize,
    pat: &[u8],
    mut accept: impl FnMut(usize, usize, usize) -> bool,
) -> Option<usize> {
    let end = end.min(data.len());
    let first = pat.first()?;
    walk_code(data, start, end, |pos, dicts, arrays| {
        data.get(pos) == Some(first)
            && pos.saturating_add(pat.len()) <= end
            && data.get(pos..pos + pat.len()) == Some(pat)
            && accept(pos, dicts, arrays)
    })
}

/// The first position of PDF code in `data[start..end]` that `stop` takes.
/// It gets the position and the dictionary and array depth there.
fn walk_code(
    data: &[u8],
    start: usize,
    end: usize,
    mut stop: impl FnMut(usize, usize, usize) -> bool,
) -> Option<usize> {
    let end = end.min(data.len());
    let mut pos = start;
    let (mut dicts, mut arrays) = (0usize, 0usize);
    while pos < end {
        let byte = *data.get(pos)?;
        if stop(pos, dicts, arrays) {
            return Some(pos);
        }
        pos = match byte {
            b'(' => skip_literal(data, pos, end),
            b'%' => skip_comment(data, pos, end),
            b'<' if data.get(pos + 1) == Some(&b'<') => {
                dicts = dicts.saturating_add(1);
                pos + 2
            }
            b'<' => skip_hex(data, pos, end),
            b'>' if data.get(pos + 1) == Some(&b'>') => {
                dicts = dicts.saturating_sub(1);
                pos + 2
            }
            b'[' => {
                arrays = arrays.saturating_add(1);
                pos + 1
            }
            b']' => {
                arrays = arrays.saturating_sub(1);
                pos + 1
            }
            _ => pos + 1,
        };
    }
    None
}

/// Past a literal string opening at `pos`: balanced parentheses, with `\`
/// escaping the next byte.
fn skip_literal(data: &[u8], pos: usize, end: usize) -> usize {
    let mut depth = 0usize;
    let mut at = pos;
    while at < end {
        match data.get(at) {
            Some(b'\\') => at += 2,
            Some(b'(') => {
                depth += 1;
                at += 1;
            }
            Some(b')') => {
                depth = depth.saturating_sub(1);
                at += 1;
                if depth == 0 {
                    return at;
                }
            }
            Some(_) => at += 1,
            None => return end,
        }
    }
    end
}

/// Past a comment starting at `pos`, through its end of line.
fn skip_comment(data: &[u8], pos: usize, end: usize) -> usize {
    let slice = data.get(pos..end).unwrap_or_default();
    memchr::memchr2(b'\n', b'\r', slice).map_or(end, |eol| pos + eol + 1)
}

/// Past a hex string opening at `pos`.
fn skip_hex(data: &[u8], pos: usize, end: usize) -> usize {
    let slice = data.get(pos..end).unwrap_or_default();
    memchr::memchr(b'>', slice).map_or(end, |close| pos + close + 1)
}

fn find_token(data: &[u8], start: usize, end: usize, token: &[u8]) -> Option<usize> {
    find_code(data, start, end, token, |pos, _, _| {
        is_token(data, pos, token)
    })
}

/// Whether `token` stands at `pos` with a delimiter on both sides.
fn is_token(data: &[u8], pos: usize, token: &[u8]) -> bool {
    let before = pos.checked_sub(1).and_then(|p| data.get(p)).copied();
    before.is_none_or(is_delim) && starts_token(data, pos, token)
}

/// D-229: a key of the dictionary in `data[start..end]`. A name delimits
/// itself, so only the byte after the key is checked; keys of nested
/// dictionaries and names inside arrays are not this dictionary's keys.
fn find_key(data: &[u8], start: usize, end: usize, key: &[u8]) -> Option<usize> {
    find_code(data, start, end, key, |pos, dicts, arrays| {
        let after = data.get(pos + key.len()).copied();
        dicts <= 1 && arrays == 0 && after.is_none_or(is_delim)
    })
    .map(|pos| pos + key.len())
}

fn skip_ws(data: &[u8], mut pos: usize) -> usize {
    while data
        .get(pos)
        .is_some_and(|b| b.is_ascii_whitespace() || *b == 0)
    {
        pos += 1;
    }
    pos
}

fn skip_ws_comments(data: &[u8], mut pos: usize, end: usize) -> usize {
    loop {
        pos = skip_ws(data, pos).min(end);
        if data.get(pos) != Some(&b'%') || pos >= end {
            return pos;
        }
        while pos < end && !data.get(pos).is_some_and(|b| *b == b'\n' || *b == b'\r') {
            pos += 1;
        }
    }
}

fn skip_eol(data: &[u8], pos: usize) -> usize {
    if data.get(pos) == Some(&b'\r') && data.get(pos + 1) == Some(&b'\n') {
        pos + 2
    } else if data.get(pos).is_some_and(|b| *b == b'\r' || *b == b'\n') {
        pos + 1
    } else {
        pos
    }
}

fn stream_length_matches(data: &[u8], stream_end: usize) -> bool {
    if starts_token(data, stream_end, b"endstream") {
        // A trailing EOL belongs after the stream data, not inside /Length.
        return !stream_end
            .checked_sub(1)
            .and_then(|pos| data.get(pos))
            .is_some_and(|byte| *byte == b'\r' || *byte == b'\n');
    }
    let after_eol = skip_eol(data, stream_end);
    after_eol > stream_end && starts_token(data, after_eol, b"endstream")
}

fn is_delim(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn starts_token(data: &[u8], pos: usize, token: &[u8]) -> bool {
    data.get(pos..pos.saturating_add(token.len())) == Some(token)
        && data
            .get(pos + token.len())
            .is_none_or(|byte: &u8| is_delim(*byte))
}

fn parse_uint(data: &[u8], mut pos: usize) -> Option<(u64, usize)> {
    pos = skip_ws(data, pos);
    let start = pos;
    let mut value = 0u64;
    while let Some(byte) = data.get(pos) {
        if !byte.is_ascii_digit() {
            break;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
        pos += 1;
    }
    if pos == start {
        None
    } else {
        Some((value, pos))
    }
}

fn read_be(data: &[u8], pos: usize, width: u64) -> (u64, usize) {
    let width = usize::try_from(width).unwrap_or(usize::MAX).min(8);
    let mut value = 0u64;
    for byte in data.get(pos..pos.saturating_add(width)).unwrap_or_default() {
        value = value.checked_shl(8).unwrap_or(0) | u64::from(*byte);
    }
    (value, pos.saturating_add(width))
}

fn name_value<'a>(data: &'a [u8], dict: std::ops::Range<usize>, key: &[u8]) -> Option<&'a [u8]> {
    let pos = find_key(data, dict.start, dict.end, key)?;
    let pos = skip_ws_comments(data, pos, dict.end);
    if data.get(pos) != Some(&b'/') || pos >= dict.end {
        return None;
    }
    let mut end = pos + 1;
    while end < dict.end && !data.get(end).is_some_and(|byte: &u8| is_delim(*byte)) {
        end += 1;
    }
    data.get(pos..end)
}

fn direct_int(data: &[u8], dict: std::ops::Range<usize>, key: &[u8]) -> Option<u64> {
    let pos = find_key(data, dict.start, dict.end, key)?;
    let (value, next) = parse_uint(data, skip_ws_comments(data, pos, dict.end))?;
    // D-762 (review N10): `12 0 R` is an indirect reference to object 12,
    // not the integer 12.
    if let Some((_, after)) = parse_uint(data, next).filter(|&(_, at)| at <= dict.end) {
        if starts_token(data, skip_ws(data, after), b"R") {
            return None;
        }
    }
    Some(value)
}

fn ref_value(data: &[u8], dict: std::ops::Range<usize>, key: &[u8]) -> Option<(u64, u16)> {
    let pos = find_key(data, dict.start, dict.end, key)?;
    let (number, pos) = parse_uint(data, skip_ws_comments(data, pos, dict.end))?;
    let (generation, pos) = parse_uint(data, skip_ws(data, pos))?;
    if !starts_token(data, skip_ws(data, pos), b"R") {
        return None;
    }
    Some((number, u16::try_from(generation).ok()?))
}

fn array_ints(data: &[u8], dict: std::ops::Range<usize>, key: &[u8]) -> Option<Vec<u64>> {
    let pos = find_key(data, dict.start, dict.end, key)?;
    let mut pos = skip_ws_comments(data, pos, dict.end);
    if data.get(pos) != Some(&b'[') {
        return None;
    }
    pos += 1;
    let mut values = Vec::new();
    loop {
        pos = skip_ws_comments(data, pos, dict.end);
        match data.get(pos) {
            Some(b']') => return Some(values),
            Some(byte) if byte.is_ascii_digit() => {
                let (value, next) = parse_uint(data, pos)?;
                values.push(value);
                pos = next;
            }
            _ => return None,
        }
    }
}

/// Bounded `/Kids [ n g R ... ]` reader for the repair page-tree check.
fn array_refs(data: &[u8], dict: std::ops::Range<usize>, key: &[u8]) -> Option<Vec<(u64, u16)>> {
    let pos = find_key(data, dict.start, dict.end, key)?;
    let mut pos = skip_ws_comments(data, pos, dict.end);
    if data.get(pos) != Some(&b'[') {
        return None;
    }
    pos += 1;
    let mut values = Vec::new();
    loop {
        pos = skip_ws_comments(data, pos, dict.end);
        match data.get(pos) {
            Some(b']') => return Some(values),
            Some(byte) if byte.is_ascii_digit() => {
                let (number, next) = parse_uint(data, pos)?;
                let (generation, next) = parse_uint(data, skip_ws(data, next))?;
                let rpos = skip_ws(data, next);
                if !starts_token(data, rpos, b"R") {
                    return None;
                }
                pos = rpos.saturating_add(1);
                if values.len() >= MAX_PAGE_TREE_KIDS {
                    return Some(values);
                }
                values.push((number, u16::try_from(generation).ok()?));
            }
            _ => return None,
        }
    }
}

/// D-839: what a joined PDF shows at its junction, the byte where the head
/// ends and the tail begins. `None` when the selected revision never reads a
/// byte of the tail, or when the compressed stream that crosses the junction
/// does not inflate to its checksum: either way the pieces are not shown to
/// belong together. Otherwise the checks to add to the stitch's validation.
///
/// The cross-reference walk of [`validate_meter`] does not decompress content
/// streams, so a cluster of another file inside one passes it. A Flate stream
/// ends with an Adler-32 checksum of its data, which a foreign cluster cannot
/// match. A stream of another filter, or none, is left open, which keeps the
/// stitch from `verified`. A linearized head whose `/L` is not the length of
/// the stitch is open too: the whole file that it describes is not the one
/// that was put together.
pub(crate) fn junction_checks(
    data: &[u8],
    head_len: usize,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<Option<Vec<ValidationCheck>>, WorkExhausted> {
    let Some(startxref) = find_startxref(data) else {
        return Ok(None);
    };
    let mut ignored = Collector::default();
    let sections = collect_xref_sections(data, limits, &mut ignored, startxref, work)?;
    let mut tail_read = startxref >= head_len as u64;
    let mut seen: HashSet<u64> = HashSet::new();
    // The direct object that starts last in front of the junction.
    let mut before: Option<(u64, u64, u16)> = None;
    for section in &sections {
        tail_read |= section.prev.is_some_and(|at| at >= head_len as u64)
            || section.xref_stm.is_some_and(|at| at >= head_len as u64);
        for (number, entry) in &section.entries {
            charge(work, 16)?;
            if !seen.insert(*number) {
                continue;
            }
            if let Some(ObjEntry::Uncompressed { offset, generation }) = entry {
                if *offset >= head_len as u64 {
                    tail_read = true;
                } else if before.is_none_or(|(at, _, _)| *offset > at) {
                    before = Some((*offset, *number, *generation));
                }
            }
        }
        for number in &section.free {
            seen.insert(*number);
        }
    }
    let mut checks = Vec::new();
    if let Some((offset, number, generation)) = before {
        match junction_stream(data, offset, number, generation, head_len, limits, work)? {
            Crossing::Inside => tail_read = true,
            Crossing::None => {}
            Crossing::Failed => return Ok(None),
            Crossing::Checked(check) => {
                tail_read = true;
                checks.push(check);
            }
        }
    }
    if !tail_read {
        return Ok(None);
    }
    let head = data.get(..LINEARIZED_HEAD).unwrap_or(data);
    let end = head.len();
    let declared = find_code(head, 0, end, b"<<", |_, _, _| true).and_then(|dict| {
        find_key(head, dict, end, b"/Linearized")?;
        direct_int(head, dict..end, b"/L")
    });
    if let Some(declared) = declared.filter(|&length| length != data.len() as u64) {
        checks.push(ValidationCheck::new(
            "linearization",
            None,
            format!(
                "the joined file is {} bytes long, but its linearization dictionary declares {declared}",
                data.len()
            ),
        ));
    }
    Ok(Some(checks))
}

/// How the object in front of a junction meets it.
enum Crossing {
    /// The object ends before the junction.
    None,
    /// The object's dictionary or value runs past the junction.
    Inside,
    /// Its stream crosses the junction and does not inflate to its checksum.
    Failed,
    /// Its stream crosses the junction; the check says what was shown.
    Checked(ValidationCheck),
}

fn junction_stream(
    data: &[u8],
    offset: u64,
    number: u64,
    generation: u16,
    head_len: usize,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<Crossing, WorkExhausted> {
    const CHECK: &str = "junction_stream";
    let Ok(offset) = usize::try_from(offset) else {
        return Ok(Crossing::None);
    };
    let Ok((body, read)) = object_body_scan(data, offset, number, generation) else {
        return Ok(Crossing::None);
    };
    charge(work, read)?;
    let is_stream = body
        .end
        .checked_sub(b"stream".len())
        .and_then(|start| data.get(start..body.end))
        == Some(b"stream".as_slice());
    if !is_stream {
        return Ok(if body.end > head_len {
            Crossing::Inside
        } else {
            Crossing::None
        });
    }
    let start = skip_eol(data, body.end);
    let input = data.get(start..).unwrap_or_default();
    let stream_end = memchr::memmem::find(input, b"endstream").map_or(data.len(), |at| start + at);
    if stream_end <= head_len {
        return Ok(Crossing::None);
    }
    let dict = body.start..body.end.saturating_sub(b"stream".len());
    let Ok(Filter::Flate) = stream_filter(data, dict) else {
        return Ok(Crossing::Checked(ValidationCheck::new(
            CHECK,
            None,
            format!(
                "object {number} crosses the junction in a stream that is not Flate-compressed, so its bytes were not checked"
            ),
        )));
    };
    charge(work, stream_end.saturating_sub(start) as u64)?;
    let input = data.get(start..stream_end).unwrap_or_default();
    Ok(
        match inflate_bounded(input, Filter::Flate, max_inflate(limits), CHECK) {
            Ok(_) => Crossing::Checked(ValidationCheck::new(
                CHECK,
                Some(true),
                format!(
                    "the compressed stream of object {number} crosses the junction and inflates to its checksum"
                ),
            )),
            Err(Issue::Fail(..)) => Crossing::Failed,
            Err(Issue::Unsupported(_, reason)) => Crossing::Checked(ValidationCheck::new(
                CHECK,
                None,
                format!("the stream of object {number} crosses the junction: {reason}"),
            )),
        },
    )
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A PDF under construction: objects are appended and their offsets kept.
    struct Builder {
        data: Vec<u8>,
        offsets: HashMap<u64, usize>,
    }

    impl Builder {
        fn new() -> Self {
            Self {
                data: b"%PDF-1.5\n".to_vec(),
                offsets: HashMap::new(),
            }
        }

        fn obj(&mut self, number: u64, generation: u16, body: &[u8]) -> usize {
            let at = self.data.len();
            self.offsets.insert(number, at);
            self.data
                .extend_from_slice(format!("{number} {generation} obj\n").as_bytes());
            self.data.extend_from_slice(body);
            self.data.extend_from_slice(b"\nendobj\n");
            at
        }

        /// A classic table, one subsection per entry: `Some(generation)` is
        /// an in-use entry at the object's offset, `None` a free one.
        fn classic(&mut self, entries: &[(u64, Option<u16>)], trailer: &str) -> usize {
            let at = self.data.len();
            self.data.extend_from_slice(b"xref\n");
            for (number, entry) in entries {
                let line = match entry {
                    Some(generation) => format!(
                        "{number} 1\n{:010} {generation:05} n \n",
                        self.offsets[number]
                    ),
                    None => format!("{number} 1\n0000000000 65535 f \n"),
                };
                self.data.extend_from_slice(line.as_bytes());
            }
            self.data
                .extend_from_slice(format!("trailer\n<< {trailer} >>\n").as_bytes());
            at
        }

        /// An xref stream object with a raw `/W [1 2 1]` payload.
        fn xref_stream(&mut self, number: u64, rows: &[(u8, u16, u8)], dict: &str) -> usize {
            let mut payload = Vec::new();
            for (kind, two, three) in rows {
                payload.push(*kind);
                payload.extend_from_slice(&two.to_be_bytes());
                payload.push(*three);
            }
            let mut body = format!(
                "<< /Type /XRef /W [1 2 1] {dict} /Length {} >>\nstream\n",
                payload.len()
            )
            .into_bytes();
            body.extend_from_slice(&payload);
            body.extend_from_slice(b"\nendstream");
            self.obj(number, 0, &body)
        }

        fn footer(&mut self, startxref: usize) {
            self.data
                .extend_from_slice(format!("startxref\n{startxref}\n%%EOF\n").as_bytes());
        }

        fn offset(&self, number: u64) -> u16 {
            u16::try_from(self.offsets[&number]).unwrap()
        }
    }

    fn validate_pdf(data: &[u8]) -> ValidationDetail {
        let analysis = Analysis {
            end: data.len(),
            complete: true,
            score: 100,
            width: None,
            height: None,
            notes: Vec::new(),
            repair_suffix: &[],
            integrity_checks: Vec::new(),
            validated_prefix: 0,
        };
        validate_meter(data, &analysis, ValidationLimits::default(), None).unwrap()
    }

    fn check_ok(detail: &ValidationDetail, name: &str) -> Option<bool> {
        detail
            .checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no {name} check: {:?}", detail.checks))
            .ok
    }

    /// The first revision of a two-revision file: object 5 is the catalog.
    fn first_revision() -> (Builder, usize) {
        let mut pdf = Builder::new();
        pdf.obj(2, 0, b"<< /Type /Pages /Kids [] /Count 0 >>");
        pdf.obj(5, 0, b"<< /Type /Catalog /Pages 2 0 R >>");
        let xref = pdf.classic(
            &[(0, None), (2, Some(0)), (5, Some(0))],
            "/Size 6 /Root 5 0 R",
        );
        pdf.footer(xref);
        (pdf, xref)
    }

    /// D-760 (review N4): a free entry in a newer revision is a tombstone. An
    /// older revision's in-use entry for the same object is no longer the
    /// object, so a `/Root` the newest table frees is absent, in a classic
    /// table and in an xref stream (type 0) alike.
    #[test]
    fn d760_an_object_freed_by_a_newer_revision_is_not_resurrected() {
        let (mut pdf, prev) = first_revision();
        let xref = pdf.classic(&[(5, None)], &format!("/Size 6 /Root 5 0 R /Prev {prev}"));
        pdf.footer(xref);
        let detail = validate_pdf(&pdf.data);
        assert_eq!(detail.validation, Validation::Partial, "{:?}", detail.notes);
        assert_eq!(check_ok(&detail, "root_catalog"), Some(false));

        let (mut pdf, prev) = first_revision();
        let xref = pdf.xref_stream(
            6,
            &[(0, 0, 1)],
            &format!("/Size 7 /Index [5 1] /Root 5 0 R /Prev {prev}"),
        );
        pdf.footer(xref);
        let detail = validate_pdf(&pdf.data);
        assert_eq!(detail.validation, Validation::Partial, "{:?}", detail.notes);
        assert_eq!(check_ok(&detail, "root_catalog"), Some(false));

        // A newer revision that frees another object leaves the root alone.
        let (mut pdf, prev) = first_revision();
        let xref = pdf.classic(&[(3, None)], &format!("/Size 6 /Root 5 0 R /Prev {prev}"));
        pdf.footer(xref);
        let detail = validate_pdf(&pdf.data);
        assert_eq!(detail.validation, Validation::Decoded, "{:?}", detail.notes);
    }

    /// D-813: an entry in use at offset 0, where no object can be, is how some
    /// writers mark a deleted object. Readers take the object for missing, so
    /// the check stays open, in a classic table and in an xref stream alike.
    #[test]
    fn d813_an_object_at_offset_zero_is_a_missing_one() {
        let (mut pdf, prev) = first_revision();
        pdf.offsets.insert(3, 0);
        let trailer = format!("/Size 6 /Root 5 0 R /Prev {prev}");
        let xref = pdf.classic(&[(3, Some(0))], &trailer);
        pdf.footer(xref);
        let detail = validate_pdf(&pdf.data);
        assert_eq!(detail.validation, Validation::Decoded, "{:?}", detail.notes);
        assert_eq!(check_ok(&detail, "xref_entries"), None);

        // A newer revision that has the object somewhere settles it.
        pdf.obj(3, 0, b"<< >>");
        let xref = pdf.classic(
            &[(3, Some(0))],
            &format!("/Size 6 /Root 5 0 R /Prev {xref}"),
        );
        pdf.footer(xref);
        let detail = validate_pdf(&pdf.data);
        assert_eq!(check_ok(&detail, "xref_entries"), Some(true));

        let (mut pdf, prev) = first_revision();
        let xref = pdf.xref_stream(
            6,
            &[(1, 0, 0)],
            &format!("/Size 7 /Index [3 1] /Root 5 0 R /Prev {prev}"),
        );
        pdf.footer(xref);
        let detail = validate_pdf(&pdf.data);
        assert_eq!(detail.validation, Validation::Decoded, "{:?}", detail.notes);
        assert_eq!(check_ok(&detail, "xref_entries"), None);

        // The document needs its catalog, and an older one does not come back.
        let (mut pdf, prev) = first_revision();
        pdf.offsets.insert(5, 0);
        let trailer = format!("/Size 6 /Root 5 0 R /Prev {prev}");
        let xref = pdf.classic(&[(5, Some(0))], &trailer);
        pdf.footer(xref);
        let detail = validate_pdf(&pdf.data);
        assert_eq!(detail.validation, Validation::Partial, "{:?}", detail.notes);
        assert_eq!(check_ok(&detail, "root_catalog"), Some(false));
    }

    /// D-760: the generation of the `/Root` reference is the generation of
    /// the object the xref holds; `5 0 R` does not name `5 1 obj`.
    #[test]
    fn d760_root_reference_generation_must_match_the_xref() {
        let mut pdf = Builder::new();
        pdf.obj(2, 0, b"<< /Type /Pages /Kids [] /Count 0 >>");
        pdf.obj(5, 1, b"<< /Type /Catalog /Pages 2 0 R >>");
        let xref = pdf.classic(
            &[(0, None), (2, Some(0)), (5, Some(1))],
            "/Size 6 /Root 5 0 R",
        );
        pdf.footer(xref);
        let detail = validate_pdf(&pdf.data);
        assert_eq!(
            check_ok(&detail, "root_catalog"),
            Some(false),
            "{:?}",
            detail.notes
        );
        let fixed = String::from_utf8(pdf.data.clone())
            .unwrap()
            .replace("/Root 5 0 R", "/Root 5 1 R");
        let detail = validate_pdf(fixed.as_bytes());
        assert_eq!(detail.validation, Validation::Decoded, "{:?}", detail.notes);
    }

    /// A hybrid-reference file: the classic table marks object 2 free and
    /// the stream named by `/XRefStm` holds it.
    fn hybrid(trailer_extra: &str) -> Vec<u8> {
        let mut pdf = Builder::new();
        pdf.obj(1, 0, b"<< /Type /Catalog /Pages 2 0 R >>");
        pdf.obj(2, 0, b"<< /Type /Pages /Kids [] /Count 0 >>");
        let two = pdf.offset(2);
        let stream = pdf.xref_stream(3, &[(1, two, 0)], "/Size 4 /Index [2 1]");
        let xref = pdf.classic(
            &[(0, None), (1, Some(0)), (2, None), (3, Some(0))],
            &format!("/Size 4 /Root 1 0 R /XRefStm {stream} {trailer_extra}"),
        );
        pdf.footer(xref);
        pdf.data
    }

    /// D-761 (review N6): in a hybrid-reference file the classic trailer is
    /// the document trailer, so `/Root`, `/Size` and `/Encrypt` come from it
    /// even when the stream does not repeat them; the stream's entries take
    /// precedence over the table's for the same section.
    #[test]
    fn d761_hybrid_file_uses_the_classic_trailer() {
        let detail = validate_pdf(&hybrid(""));
        assert_eq!(detail.validation, Validation::Decoded, "{:?}", detail.notes);
        let detail = validate_pdf(&hybrid("/Encrypt 9 0 R"));
        let encrypt = detail.checks.iter().find(|c| c.name == "encrypt").unwrap();
        assert!(
            encrypt.note.contains("encrypted PDF flagged"),
            "{encrypt:?}"
        );
    }

    /// D-762 (review N10): an indirect reference is not a direct integer;
    /// `/Length 8 0 R` used to read as 8.
    #[test]
    fn d762_direct_int_refuses_an_indirect_reference() {
        let dict = b"<< /Length 12 0 R /Size 7 /N 3 /First 0 R >>";
        let range = 0..dict.len();
        assert_eq!(direct_int(dict, range.clone(), b"/Length"), None);
        assert_eq!(direct_int(dict, range.clone(), b"/Size"), Some(7));
        assert_eq!(direct_int(dict, range, b"/N"), Some(3));

        let mut pdf = Builder::new();
        pdf.obj(1, 0, b"<< /Type /Catalog /Pages 2 0 R >>");
        pdf.obj(2, 0, b"<< /Type /Pages /Kids [] /Count 0 >>");
        let (one, two) = (pdf.offset(1), pdf.offset(2));
        let xref = pdf.xref_stream(
            3,
            &[(1, one, 0), (1, two, 0)],
            "/Size 4 /Index [1 2] /Root 1 0 R",
        );
        pdf.footer(xref);
        let direct = pdf.data.clone();
        assert_eq!(validate_pdf(&direct).validation, Validation::Decoded);
        let indirect = String::from_utf8(direct)
            .unwrap()
            .replace("/Length 8 >>", "/Length 8 0 R >>");
        let detail = validate_pdf(indirect.as_bytes());
        assert_eq!(
            detail.validation,
            Validation::Unverified,
            "{:?}",
            detail.notes
        );
        assert_eq!(check_ok(&detail, "stream_length"), None);
    }

    /// D-219 (Low 18): each in-use entry of a classic xref table is charged
    /// to the work meter, so a table of many entries meets the work budget.
    #[test]
    fn d219_classic_xref_entries_are_metered() {
        let mut data = b"%PDF-1.4\n1 0 obj << >> endobj\n2 0 obj << >> endobj\n".to_vec();
        let xref = data.len();
        data.extend_from_slice(
            b"xref\n1 2\n0000000009 00000 n \n0000000030 00000 n \ntrailer << /Size 3 >>\nstartxref\n",
        );
        let ample = WorkMeter::new(1 << 20);
        assert!(parse_classic(&data, xref, Some(&ample), 1000).is_ok());
        let tight = WorkMeter::new(8);
        assert!(matches!(
            parse_classic(&data, xref, Some(&tight), 1000),
            Err(ValidatorAbort::Work(_))
        ));
    }

    /// D-220 (Low 19): the entry room left to a section bounds its table.
    #[test]
    fn d220_a_section_gets_only_the_room_left() {
        let mut data = b"%PDF-1.4\n1 0 obj << >> endobj\n2 0 obj << >> endobj\n".to_vec();
        let xref = data.len();
        data.extend_from_slice(
            b"xref\n1 2\n0000000009 00000 n \n0000000030 00000 n \ntrailer << /Size 3 >>\nstartxref\n",
        );
        assert!(parse_classic(&data, xref, None, 2).is_ok());
        assert!(matches!(
            parse_classic(&data, xref, None, 1),
            Err(ValidatorAbort::Issue(Issue::Unsupported(..)))
        ));
    }

    /// D-173 (H2): the body of an object with no `endobj` stops at the next
    /// object header, so a dangling `/Pages` (repair path) or `/Root` cannot
    /// borrow the following dictionary.
    #[test]
    fn d173_object_body_stops_at_the_next_header() {
        let data = b"2 0 obj\n3 0 obj << /Type /Pages /Count 0 >> endobj\n";
        let range = object_body(data, 0, 2, 0).unwrap();
        let body = &data[range];
        assert!(!body.windows(6).any(|w| w == b"/Pages"), "{body:?}");
        let data = b"2 0 obj << /Type /Pages /Count 0 >> endobj\n3 0 obj\n";
        let range = object_body(data, 0, 2, 0).unwrap();
        assert!(data[range].windows(6).any(|w| w == b"/Pages"));
        // A reference such as `3 0 R` is not a header.
        let data = b"1 0 obj << /Pages 3 0 R /X (12 0 objective) >> endobj";
        let range = object_body(data, 0, 1, 0).unwrap();
        assert!(data[range].windows(6).any(|w| w == b"/Pages"));
    }

    /// D-271 (N2): a PNG predictor row is held in memory, so its length is
    /// bounded by the validator memory limit.
    #[test]
    fn d271_predictor_row_is_bounded_by_the_memory_limit() {
        let data = b"<< /DecodeParms << /Predictor 12 /Columns 100000 >> >>";
        let dict = 0..data.len();
        assert!(matches!(
            decode_parms(data, dict.clone(), 4096, "xref_stream"),
            Err(Issue::Unsupported(..))
        ));
        let png = decode_parms(data, dict, 1 << 20, "xref_stream")
            .unwrap()
            .unwrap();
        assert_eq!(png.row, 100_000);
    }

    /// D-270 (F2): each type-1 entry of an xref stream charges the window
    /// scans that find its object's end.
    #[test]
    fn d270_xref_stream_entries_are_metered() {
        let data = b"%PDF-1.7\n1 0 obj << >> endobj\n";
        let payload = [1u8, 0, 9, 0];
        let ample = WorkMeter::new(1 << 20);
        let entries = decode_xref_entries(data, &payload, &[1, 1], (1, 2, 1), 10, Some(&ample));
        assert!(matches!(entries, Ok(ref e) if e.0.len() == 1));
        let tight = WorkMeter::new(8);
        assert!(matches!(
            decode_xref_entries(data, &payload, &[1, 1], (1, 2, 1), 10, Some(&tight)),
            Err(ValidatorAbort::Work(_))
        ));
    }

    /// The search for an object's end before D-815: `stream` first, then
    /// `endobj` in front of it, then the next header in front of both.
    fn end_by_three_searches(data: &[u8], body: usize) -> usize {
        let window = data.len().min(body + MAX_OBJECT_SCAN);
        let stream = find_token(data, body, window, b"stream");
        let end = find_token(data, body, stream.unwrap_or(window), b"endobj")
            .unwrap_or_else(|| stream.map_or(window, |at| at + b"stream".len()));
        let mut from = body;
        while let Some(obj) = find_token(data, from, end, b"obj") {
            if let Some(header) = header_before(data, body, obj) {
                return header;
            }
            from = obj + 1;
        }
        end
    }

    /// D-815: one walk ends an object where the three searches did, on random
    /// rows of the tokens that matter, some of them across the window's end.
    #[test]
    fn d815_one_walk_ends_an_object_where_three_searches_did() {
        let tokens: Vec<&str> = "endobj|stream|endstream|obj| 3 0 obj|\n12 0 obj|7 0|(|)|\\|%|\n|<|>|<<|>>|[|]|/Key| | |a|0|\0"
            .split('|')
            .collect();
        let mut state = 0x2026_1226_u64;
        let mut random = |below: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % below
        };
        let mut ends = [0usize; 2];
        for case in 0..40_000 {
            let mut data = b"1 0 obj ".to_vec();
            if case % 100 == 0 {
                let filler = MAX_OBJECT_SCAN - random(60);
                data.extend(std::iter::repeat_n(b' ', filler));
            }
            for _ in 0..random(30) {
                data.extend_from_slice(tokens[random(tokens.len())].as_bytes());
            }
            let (range, read) = object_body_scan(&data, 0, 1, 0).unwrap();
            let expected = end_by_three_searches(&data, range.start);
            assert_eq!(range.end, expected, "{}", String::from_utf8_lossy(&data));
            let read = usize::try_from(read).unwrap();
            assert!(read <= range.start + MAX_OBJECT_SCAN);
            assert!(read + b"stream".len() >= range.end);
            ends[usize::from(range.end < data.len())] += 1;
        }
        assert!(ends.iter().all(|n| *n > 4_000), "{ends:?}");
    }

    /// D-816: entries of one object behind a long run of white space cost
    /// the run each time.
    #[test]
    fn d816_white_space_before_a_header_is_charged() {
        let mut data = b"%PDF-1.4\n".to_vec();
        data.resize(100_000, b' ');
        data.extend_from_slice(b"1 0 obj << >> endobj\n");
        let xref = data.len();
        data.extend_from_slice(b"xref\n");
        for _ in 0..50 {
            data.extend_from_slice(b"1 1\n0000000009 00000 n \n");
        }
        data.extend_from_slice(b"trailer << /Size 2 >>\nstartxref\n");
        let charged = |limit| parse_classic(&data, xref, Some(&WorkMeter::new(limit)), 1000);
        assert!(charged(6_000_000).is_ok());
        assert!(matches!(charged(4_000_000), Err(ValidatorAbort::Work(_))));
    }

    /// D-839: a document of a catalog, a page tree and one stream of `noise`
    /// bytes that do not compress, so it is long enough to cross a junction,
    /// under `filter`; `linearized` puts a linearization dictionary with that
    /// `/L` first. The stream's data starts at the second value.
    fn with_stream(noise: usize, filter: &str, linearized: Option<u64>) -> (Vec<u8>, usize) {
        let mut state = 0x2545_f491_u32;
        let raw: Vec<u8> = (0..noise)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect();
        let mut packed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut packed, &raw).unwrap();
        let packed = packed.finish().unwrap();
        let mut b = Builder::new();
        let mut entries = vec![(1, Some(0)), (2, Some(0)), (3, Some(0))];
        if let Some(length) = linearized {
            b.obj(4, 0, format!("<< /Linearized 1 /L {length} >>").as_bytes());
            entries.push((4, Some(0)));
        }
        b.obj(1, 0, b"<< /Type /Catalog /Pages 2 0 R >>");
        b.obj(2, 0, b"<< /Type /Pages /Kids [] /Count 0 >>");
        let mut body =
            format!("<< /Length {} /Filter {filter} >>\nstream\n", packed.len()).into_bytes();
        let start = b.data.len() + "3 0 obj\n".len() + body.len();
        body.extend_from_slice(&packed);
        body.extend_from_slice(b"\nendstream");
        b.obj(3, 0, &body);
        let xref = b.classic(&entries, "/Size 5 /Root 1 0 R");
        b.footer(xref);
        (b.data, start)
    }

    fn junction(data: &[u8], head_len: usize) -> Option<Vec<ValidationCheck>> {
        junction_checks(data, head_len, ValidationLimits::new(1 << 26), None).unwrap()
    }

    #[test]
    fn d839_a_stream_across_the_junction_has_to_inflate_to_its_checksum() {
        let (data, start) = with_stream(12_000, "/FlateDecode", None);
        let head_len = start + 6_000;
        // An intact stream passes.
        let checks = junction(&data, head_len).unwrap();
        assert!(checks
            .iter()
            .any(|check| check.name == "junction_stream" && check.ok == Some(true)));
        // A cluster of another file behind the junction.
        let mut foreign = data;
        for byte in &mut foreign[head_len..head_len + 4096] {
            *byte = byte.wrapping_mul(31).wrapping_add(7);
        }
        assert!(junction(&foreign, head_len).is_none());
    }

    #[test]
    fn d839_a_stream_of_another_filter_across_the_junction_is_left_open() {
        let (data, start) = with_stream(12_000, "/DCTDecode", None);
        let checks = junction(&data, start + 100).unwrap();
        assert!(checks
            .iter()
            .any(|check| check.name == "junction_stream" && check.ok.is_none()));
    }

    #[test]
    fn d839_a_tail_that_the_document_never_reads_is_no_join() {
        let (mut data, _) = with_stream(200, "/FlateDecode", None);
        // Everything the revision reads lies in front of the junction; the
        // tail holds only another file's end.
        let head_len = data.len() - 30;
        let xref = find_startxref(&data).unwrap();
        data.truncate(head_len);
        data.extend_from_slice(format!("junk\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        assert!(junction(&data, head_len).is_none());
        // An object behind the junction is read.
        let (data, _) = with_stream(200, "/FlateDecode", None);
        assert!(junction(&data, 20).is_some());
    }

    #[test]
    fn d839_a_linearized_head_of_another_length_is_left_open() {
        let (data, _) = with_stream(200, "/FlateDecode", Some(99_999));
        let checks = junction(&data, 20).unwrap();
        assert!(checks
            .iter()
            .any(|check| check.name == "linearization" && check.ok.is_none()));
    }
}
