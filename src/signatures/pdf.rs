#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
use super::{jpeg, Analysis, Need, PdfEofMode, ValidationLimits, WorkExhausted, WorkMeter};

const EOF_SUFFIX: &[u8] = b"\n%%EOF\n";

#[derive(Debug)]
struct EofCandidate {
    end: usize,
    startxref: Option<u64>,
    xref_target: bool,
    objects: u32,
    has_root: bool,
}

impl EofCandidate {
    fn plausible(&self) -> bool {
        self.objects > 0 && (self.xref_target || self.has_root)
    }
}

/// Analyze a PDF candidate with the default decode budget.
pub fn analyze(data: &[u8], at_limit: bool, mode: PdfEofMode) -> Need {
    analyze_with_limits(data, at_limit, mode, ValidationLimits::default())
}

/// Analyze a PDF candidate and return structural parse results (H-25).
pub fn analyze_with_limits(
    data: &[u8],
    at_limit: bool,
    mode: PdfEofMode,
    limits: ValidationLimits,
) -> Need {
    analyze_with_meter(data, at_limit, mode, limits, None)
}

/// H-44: analyzer variant that charges its token loops to the per-candidate
/// work budget. Without a meter the historical output is unchanged.
pub(super) fn analyze_with_meter(
    data: &[u8],
    at_limit: bool,
    mode: PdfEofMode,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Need {
    if data.len() < 8 {
        return if at_limit {
            Need::Reject("too short for PDF".into())
        } else {
            Need::More
        };
    }
    if data.get(0..5) != Some(b"%PDF-") {
        return Need::Reject("missing PDF header".into());
    }
    let (Some(&major), Some(&dot), Some(&minor)) = (data.get(5), data.get(6), data.get(7)) else {
        return if at_limit {
            Need::Reject("truncated PDF header".into())
        } else {
            Need::More
        };
    };
    if !(major.is_ascii_digit() && dot == b'.' && minor.is_ascii_digit()) {
        return Need::Reject("invalid PDF version in header".into());
    }
    let version = format!("{}.{}", major as char, minor as char);

    // A `%PDF-` header immediately after a `%%EOF` starts the next document.
    // A `%PDF-` anywhere else (for example inside an uncompressed attachment)
    // belongs to this document and must not cut it short.
    let boundaries = document_boundaries(data);
    let search_end = boundaries.first().copied().unwrap_or(data.len());
    if search_end <= 8 {
        // H-47: with no boundary the buffer itself is exactly the header, so
        // only a longer buffer can supply a document. With a boundary already
        // inside the first eight bytes the empty-document verdict is decided.
        if !at_limit && boundaries.is_empty() {
            return Need::More;
        }
        return Need::Reject("PDF document is empty".into());
    }

    let Ok(mut eofs) = find_eofs(data.get(..search_end).unwrap_or(data), work) else {
        return Need::WorkLimit;
    };
    if eofs.is_empty() {
        if !at_limit && boundaries.is_empty() {
            return Need::More;
        }
        let Ok((end, bound_note)) = conservative_truncated_end(data, search_end, limits, work)
        else {
            return Need::WorkLimit;
        };
        let mut need = truncated(
            end,
            true,
            data.get(..end).unwrap_or(data),
            &version,
            if boundaries.is_empty() {
                "no %%EOF marker within the scan limit"
            } else {
                "next document header before any %%EOF"
            },
        );
        if let (Need::Analyzed(analysis), Some(note)) = (&mut need, bound_note) {
            analysis.notes.push(note);
        }
        return need;
    }

    // D-127: in Smart mode only the footers that follow one another count. A
    // later `%%EOF` after bytes that are not a continuation is not part of
    // this document, so the choice cannot depend on how far the window reads.
    if mode == PdfEofMode::Smart {
        let attached = attached_footer_count(data, search_end, &eofs);
        eofs.truncate(attached);
    }

    let chosen_idx = match mode {
        PdfEofMode::First => 0,
        PdfEofMode::Last => eofs.len() - 1,
        PdfEofMode::Smart => eofs
            .iter()
            .rposition(EofCandidate::plausible)
            .unwrap_or(eofs.len() - 1),
    };
    let Some(chosen) = eofs.get(chosen_idx) else {
        return Need::Reject("PDF internal EOF selection error".into());
    };
    // The initial read window is deliberately small.  If the last footer of
    // the document touches the end of the buffer, or the bytes immediately
    // after it look like an incremental update, ask for more before declaring
    // completion.
    if mode == PdfEofMode::Smart && !at_limit {
        // D-127: only a longer chain can change the choice, so the guard asks
        // about the last footer of the chain. The chosen footer can sit
        // earlier (the later ones are not plausible); its own tail is attached
        // by construction and would answer `More` for every window size.
        let Some(last) = eofs.last() else {
            return Need::Reject("PDF internal EOF selection error".into());
        };
        let at_buffer_end = last.end >= data.len().saturating_sub(1);
        let tail = data.get(last.end..search_end).unwrap_or(&[]);
        // Only ASCII whitespace up to the end of the current window means the
        // document may continue beyond it (linearized files put page 1 before
        // the rest of the document).  NUL padding, JPEG bytes or other data
        // after %%EOF end the candidate immediately and must not trigger
        // unbounded read-ahead.
        let whitespace_to_window_end =
            search_end == data.len() && tail.iter().all(u8::is_ascii_whitespace);
        // L6/D-119: a cut token can only sit at the window end, so a tail that
        // a document boundary already ended (`search_end < data.len()`) is not
        // cut at all.
        // D-127: the same holds for the revision window. Until `REVISION_WINDOW`
        // bytes past the footer's whitespace are visible, a marker could still
        // arrive inside it, so the footer is not final.
        if at_buffer_end
            || whitespace_to_window_end
            || looks_like_more_revision(tail)
            || (search_end == data.len()
                && (!revision_window_is_complete(tail) || looks_like_partial_revision(tail)))
        {
            return Need::More;
        }
    }

    // D-127: an object-less footer is rejected only after the guard above, so
    // a revision that could still follow it is not cut off by a final verdict.
    if chosen.objects == 0 {
        return Need::Reject("PDF has no object headers".into());
    }

    complete_analysis(data, &version, &eofs, chosen, chosen_idx)
}

/// Assemble the accepted PDF result after the footer has been selected.
/// Split out for the A-10 line limit; scoring and note order are unchanged.
fn complete_analysis(
    data: &[u8],
    version: &str,
    eofs: &[EofCandidate],
    chosen: &EofCandidate,
    chosen_idx: usize,
) -> Need {
    // H-40/L23: the xref bonus belongs to the chosen revision. An earlier
    // incremental revision having a valid xref must not raise this score.
    let revision_start = if chosen_idx == 0 {
        0
    } else {
        eofs.get(chosen_idx - 1).map_or(0, |previous| previous.end)
    };
    let has_xref = chosen.xref_target
        || memchr::memmem::find(
            data.get(revision_start..chosen.end).unwrap_or(&[]),
            b"/XRef",
        )
        .is_some();
    let mut score = 50i32;
    score += 10; // objects > 0
    if chosen.startxref.is_some() && chosen.xref_target {
        score += 20;
    } else if chosen.startxref.is_some() {
        score += 5;
    }
    if chosen.has_root {
        score += 10;
    }
    if has_xref {
        score += 10;
    }
    score = score.clamp(0, 100);

    let mut notes = vec![format!(
        "PDF {version}, {} object(s), {} %%EOF candidate(s), selected revision {}",
        chosen.objects,
        eofs.len(),
        chosen_idx + 1
    )];
    if let Some(startxref) = chosen.startxref {
        notes.push(format!(
            "startxref={startxref} ({})",
            if chosen.xref_target {
                "target validated"
            } else {
                "target not an xref/object"
            }
        ));
    } else {
        notes.push("no startxref before selected %%EOF".into());
    }
    Need::Analyzed(Analysis {
        end: chosen.end,
        complete: true,
        score: score as u8,
        width: None,
        height: None,
        notes,
        repair_suffix: EOF_SUFFIX,
        integrity_checks: Vec::new(),
        validated_prefix: 0,
    })
}

/// Positions of `%PDF-` headers that start a new document.
///
/// A header starts a new document when it follows a `%%EOF` (whitespace
/// allowed), or when it is not inside an uncompressed `stream`.  An embedded
/// PDF attachment is normally stored inside a stream, so its header must not
/// cut the containing document short.  The first document is never a boundary.
fn document_boundaries(data: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut inside_stream = false;
    let mut scanned = 0usize;
    for pos in memchr::memmem::find_iter(data, b"%PDF-") {
        // Track `stream`/`endstream` tokens between the previous header and
        // this one.  This keeps the whole walk linear in the document size.
        let from = scanned.min(pos);
        for m in memchr::memmem::find_iter(data.get(from..pos).unwrap_or_default(), b"stream") {
            let abs = from + m;
            let is_end = abs >= 3 && data.get(abs - 3..abs) == Some(b"end");
            inside_stream = !is_end;
        }
        scanned = pos;
        if pos == 0 {
            continue;
        }
        if data.get(pos + 5..pos + 8).is_none_or(|v| {
            !(v.first().is_some_and(u8::is_ascii_digit)
                && v.get(1) == Some(&b'.')
                && v.get(2).is_some_and(u8::is_ascii_digit))
        }) {
            continue;
        }
        let mut q = pos;
        while q > 0 && data.get(q - 1).is_some_and(u8::is_ascii_whitespace) {
            q -= 1;
        }
        let after_eof = q >= 5 && data.get(q - 5..q) == Some(b"%%EOF");
        if after_eof || !inside_stream {
            out.push(pos);
            // A new document cannot inherit an open stream from the previous
            // one; reset so a missing `endstream` cannot hide later boundaries.
            inside_stream = false;
        }
        if out.len() >= 1024 {
            break;
        }
    }
    out
}

/// D-127: how many bytes after a footer (past its leading whitespace) decide
/// whether a revision follows. Revision markers appear immediately after
/// `%%EOF` (H-07), so nothing beyond this window can change that decision, and
/// a window the buffer has not yet shown completely is not a decision yet.
const REVISION_WINDOW: usize = 64;

/// The part of `tail` that decides whether a revision follows: the tail without
/// its leading ASCII whitespace (blank lines between revisions are skipped,
/// however many), capped at `REVISION_WINDOW` bytes.
fn revision_window(tail: &[u8]) -> &[u8] {
    let start = tail
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(tail.len());
    let rest = tail.get(start..).unwrap_or_default();
    rest.get(..REVISION_WINDOW).unwrap_or(rest)
}

/// D-127: true once the buffer shows the whole revision window of a footer.
fn revision_window_is_complete(tail: &[u8]) -> bool {
    revision_window(tail).len() >= REVISION_WINDOW
}

fn looks_like_more_revision(tail: &[u8]) -> bool {
    // Bounded window (H-07): revision markers appear immediately after %%EOF;
    // keep the scan small to avoid per-candidate overhead. D-127: leading
    // whitespace is skipped, and a following `%%EOF` counts as a continuation.
    let window = revision_window(tail);
    [
        b"xref".as_slice(),
        b"startxref",
        b"trailer",
        b" obj",
        b"%%EOF",
    ]
    .iter()
    .any(|needle| memchr::memmem::find(window, needle).is_some())
}

/// D-127: how many footers, counted from the first, belong to one document. A
/// footer is followed by the next one only while a revision continues right
/// after it (`looks_like_more_revision`). Anything else after a footer (junk,
/// zeros, another file) ends the document there: a `%%EOF` that follows such
/// bytes is not part of it, in a short window and in a long one alike.
fn attached_footer_count(data: &[u8], search_end: usize, eofs: &[EofCandidate]) -> usize {
    let mut count = 1;
    while let (Some(footer), Some(_)) = (eofs.get(count - 1), eofs.get(count)) {
        let tail = data.get(footer.end..search_end).unwrap_or_default();
        if !looks_like_more_revision(tail) {
            break;
        }
        count += 1;
    }
    count.min(eofs.len())
}

/// H-47: a footer is not final while the buffer ends inside a marker that can
/// start the next revision. Without this, a read window cut between the `%`
/// and the rest of `%%EOF` declared the earlier revision complete, and a
/// larger window selected a later one (the H-47 prefix property). The same
/// applies to a cut inside a new object header (`8 `, `8 0`, `8 0 o`), which
/// is how the sampled corpus mutation reached the hole.
///
/// L6/D-119: the cut is at the window end, so only the last line of the tail
/// can be a cut token. The guard used to read the *first* 64 bytes: its verdict
/// then did not change when the window grew, so a `%` or a digit run at byte 63
/// of unrelated data held the window open to the hard limit (a 2.0x read ratio
/// for one PDF), while a header cut after a long whitespace run was missed.
fn looks_like_partial_revision(tail: &[u8]) -> bool {
    /// Longest text a cut can leave of a following token: `startxref` is 9
    /// bytes and `4294967295 65535 obj` is 21, so anything longer is data.
    const MAX_CUT_TOKEN: usize = 32;
    let window = tail.get(tail.len().saturating_sub(64)..).unwrap_or(tail);
    let line = window
        .rsplit(|b| *b == b'\n' || *b == b'\r')
        .next()
        .unwrap_or(window);
    let mut start = 0usize;
    while let Some(byte) = line.get(start) {
        if !byte.is_ascii_whitespace() {
            break;
        }
        start += 1;
    }
    let rest = line.get(start..).unwrap_or_default();
    if rest.is_empty() || rest.len() > MAX_CUT_TOKEN {
        return false;
    }
    if rest.first().is_some_and(u8::is_ascii_digit) && object_header_prefix(rest) {
        return true;
    }
    [
        b"%%EOF".as_slice(),
        b"%PDF-",
        b"xref",
        b"startxref",
        b"trailer",
    ]
    .iter()
    .any(|marker| rest.len() < marker.len() && marker.starts_with(rest))
}

/// True while `data` can still become `N G obj` when more bytes arrive.
fn object_header_prefix(data: &[u8]) -> bool {
    let Some(first) = digit_run(data) else {
        return false;
    };
    let mut at = first;
    if at == data.len() {
        return true;
    }
    while let Some(byte) = data.get(at) {
        if !byte.is_ascii_whitespace() {
            break;
        }
        at += 1;
    }
    if at == data.len() {
        return true;
    }
    let Some(second) = data.get(at..).and_then(digit_run) else {
        return false;
    };
    at += second;
    if at == data.len() {
        return true;
    }
    while let Some(byte) = data.get(at) {
        if !byte.is_ascii_whitespace() {
            break;
        }
        at += 1;
    }
    let rest = data.get(at..).unwrap_or_default();
    rest.is_empty() || b"obj".starts_with(rest) || rest.starts_with(b"obj")
}

fn digit_run(data: &[u8]) -> Option<usize> {
    let mut len = 0usize;
    while let Some(byte) = data.get(len) {
        if !byte.is_ascii_digit() {
            break;
        }
        len += 1;
    }
    (len > 0).then_some(len)
}

fn find_eofs(data: &[u8], work: Option<&WorkMeter>) -> Result<Vec<EofCandidate>, WorkExhausted> {
    let charge = |bytes: u64| -> Result<(), WorkExhausted> {
        match work {
            Some(meter) => meter.charge(bytes),
            None => Ok(()),
        }
    };
    // Precompute once: " obj" offsets and first /Root position. This keeps the
    // per-EOF work O(log N) instead of rescanning the whole prefix (H-07/X04).
    let mut obj_offsets: Vec<usize> = Vec::new();
    for p in obj_keywords(data) {
        charge(16)?;
        obj_offsets.push(p);
        if obj_offsets.len() >= 2_000_000 {
            break;
        }
    }
    let first_root = memchr::memmem::find(data, b"/Root");

    let mut eofs = Vec::new();
    for p in memchr::memmem::find_iter(data, b"%%EOF") {
        charge(16)?;
        if p < 8 {
            continue;
        }
        let marker_end = p + 5;
        let mut end = marker_end;
        if end < data.len() {
            if data.get(end) == Some(&b'\r') && data.get(end + 1) == Some(&b'\n') {
                end += 2;
            } else if data.get(end) == Some(&b'\r') || data.get(end) == Some(&b'\n') {
                end += 1;
            }
        }
        // D-269: the startxref window and the bounded target check are work.
        charge((p.min(4096) + STARTXREF_TOKEN_WINDOW) as u64)?;
        let (startxref, xref_target) = find_startxref(data, p);
        let objects = obj_offsets.partition_point(|&off| off < end) as u32;
        let has_root = first_root.is_some_and(|r| r < end);
        eofs.push(EofCandidate {
            end,
            startxref,
            xref_target,
            objects,
            has_root,
        });
        if eofs.len() >= 4096 {
            break;
        }
    }
    Ok(eofs)
}

/// True when the buffer tail is a fill pattern the generic carve trimmer will
/// remove: a long zero run, or a long `0xFF` run after the trailing zeros.
/// The 16 KiB zero threshold is above the 8 KiB trailer used by the S-TAIL
/// fixtures, so random padding followed by that trailer still takes the
/// conservative path.
fn padding_after_cut_is_trim_only(prefix: &[u8]) -> bool {
    let mut end = prefix.len();
    let zero_run = prefix
        .get(..end)
        .unwrap_or(prefix)
        .iter()
        .rev()
        .take_while(|b| **b == 0)
        .count();
    if zero_run >= 16 * 1024 {
        return true;
    }
    end = end.saturating_sub(zero_run);
    let ff_run = prefix
        .get(..end)
        .unwrap_or(prefix)
        .iter()
        .rev()
        .take_while(|b| **b == 0xFF)
        .count();
    ff_run >= 512
}

/// Conservative end for a PDF with no footer (H-25). The last complete
/// top-level `endobj` is the structural floor; a cut `FlateDecode` stream with a
/// provable inflate prefix may extend it. The decode budget is the validator's
/// bounded budget, so no stream is inflated without a cap.
fn conservative_truncated_end(
    data: &[u8],
    search_end: usize,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<(usize, Option<String>), WorkExhausted> {
    let charge = |bytes: u64| -> Result<(), WorkExhausted> {
        match work {
            Some(meter) => meter.charge(bytes),
            None => Ok(()),
        }
    };
    let prefix = data.get(..search_end).unwrap_or(data);
    // A long zero/FF fill after the cut is removed by the generic O(tail)
    // trimmer in `carve_one`. Letting it see the whole buffer keeps zero-padded
    // cuts byte-identical (S-REPAIR PDF and S-TAIL zero rows) while random or
    // text padding still gets the conservative structural end below.
    if padding_after_cut_is_trim_only(prefix) {
        return Ok((search_end, None));
    }
    // P13d: find the first " obj" once. Re-searching the whole prefix for
    // every `endobj` token was quadratic on a token flood.
    let first_obj = memchr::memmem::find(prefix, b" obj");
    let mut end = 0usize;
    for pos in memchr::memmem::find_iter(prefix, b"endobj") {
        charge(b"endobj".len() as u64)?;
        let mut candidate = pos.saturating_add(b"endobj".len());
        // The line terminator belongs to the object, not to the padding that
        // follows a cut. Take at most one line ending so a padded stream is
        // never extended on the strength of whitespace alone.
        if prefix.get(candidate) == Some(&b'\r') {
            candidate += 1;
        }
        if prefix.get(candidate) == Some(&b'\n') {
            candidate += 1;
        }
        // The original search was over `prefix[..pos]`, so the whole token
        // must start before `pos`.
        if candidate <= search_end
            && first_obj.is_some_and(|first| first.saturating_add(b" obj".len()) <= pos)
        {
            end = candidate;
        }
    }

    let mut bound_note = None;
    let open = last_open_stream(prefix, search_end, work)?;
    if let Some((stream_start, stream, filter)) = open {
        let consumed = match filter {
            StreamFilter::Flate => super::zlib_prefix(&[stream], limits.max_validator_memory)
                .map(|(_, consumed)| consumed),
            // A large-scan PDF commonly embeds a JPEG (DCTDecode). Its own
            // marker structure gives a much tighter cut boundary than the
            // declared /Length, which would swallow the padding.
            StreamFilter::Dct => match jpeg::analyze(stream, true) {
                Need::Analyzed(analysis) if !analysis.complete => Some(analysis.end),
                _ => None,
            },
            StreamFilter::Other => None,
        };
        if let Some(consumed) = consumed {
            let stream_end = stream_start.saturating_add(consumed).min(search_end);
            if stream_end > end {
                end = stream_end;
                bound_note = Some(format!(
                    "end set to last verifiable {} stream byte",
                    filter.label()
                ));
            }
        }
    }

    // No complete object: keep only the header and the last object header that
    // is actually present. A cut before the first `endobj` has no verified
    // body; claiming `search_end` would swallow arbitrary padding.
    if end < 8 {
        end = 8.min(prefix.len());
    }
    // D-763 (review N8): an end set by a verified stream boundary stays
    // there; any `" obj"` after it is stream data or padding. Otherwise only
    // a real `N G obj` header that lies before the open stream's data (which
    // runs to the cut) extends the structural end.
    if bound_note.is_none() {
        let limit = open.map_or(search_end, |(start, _, _)| start.min(search_end));
        for pos in memchr::memmem::rfind_iter(prefix, b" obj") {
            charge(b" obj".len() as u64)?;
            let candidate = pos.saturating_add(b" obj".len());
            if candidate <= end {
                break;
            }
            if candidate <= limit && is_object_header(prefix, pos) {
                end = candidate;
                break;
            }
        }
    }
    Ok((end, bound_note))
}

/// D-763: whether the `" obj"` at `space` ends an `N G obj` header: digits,
/// whitespace and digits before it, a delimiter (or the start) before the
/// object number and a delimiter (or the end) after `obj`.
fn is_object_header(data: &[u8], space: usize) -> bool {
    let after = space.saturating_add(b" obj".len());
    if data
        .get(after)
        .is_some_and(|b| !(b.is_ascii_whitespace() || b"<[(/%".contains(b)))
    {
        return false;
    }
    let digits_back = |end: usize| {
        let mut at = end;
        while at > 0 && data.get(at - 1).is_some_and(u8::is_ascii_digit) {
            at -= 1;
        }
        (at < end).then_some(at)
    };
    let Some(generation) = digits_back(space) else {
        return false;
    };
    let mut gap = generation;
    while gap > 0 && data.get(gap - 1).is_some_and(u8::is_ascii_whitespace) {
        gap -= 1;
    }
    if gap == generation {
        return false;
    }
    let Some(number) = digits_back(gap) else {
        return false;
    };
    number == 0
        || data
            .get(number - 1)
            .is_some_and(|b| b.is_ascii_whitespace() || b"<>[]()/%".contains(b))
}

#[derive(Clone, Copy)]
enum StreamFilter {
    Flate,
    Dct,
    Other,
}

impl StreamFilter {
    fn label(self) -> &'static str {
        match self {
            Self::Flate => "FlateDecode",
            Self::Dct => "DCTDecode",
            Self::Other => "stream",
        }
    }
}

/// An open `stream` keyword: payload start, bounded payload and declared
/// filter (H-44/P13e).
type OpenStream<'a> = Option<(usize, &'a [u8], StreamFilter)>;

/// Last `stream` keyword that has no `endstream` after it. Returns the payload
/// start, the bounded slice ending at `search_end` and its declared filter.
///
/// P13e: the last `endstream` position is computed once instead of rescanning
/// the rest of the file for every `stream` token (quadratic on a token flood).
fn last_open_stream<'a>(
    prefix: &'a [u8],
    search_end: usize,
    work: Option<&WorkMeter>,
) -> Result<OpenStream<'a>, WorkExhausted> {
    let charge = |bytes: u64| -> Result<(), WorkExhausted> {
        match work {
            Some(meter) => meter.charge(bytes),
            None => Ok(()),
        }
    };
    let region = prefix.get(..search_end).unwrap_or(prefix);
    let last_endstream = memchr::memmem::rfind(region, b"endstream");
    let mut found = None;
    for pos in memchr::memmem::find_iter(region, b"stream") {
        charge(b"stream".len() as u64)?;
        if pos >= 3 && prefix.get(pos - 3..pos) == Some(b"end".as_slice()) {
            continue;
        }
        let after = pos.saturating_add(b"stream".len());
        if after > search_end {
            continue;
        }
        if last_endstream.is_some_and(|endstream| endstream >= after) {
            continue;
        }
        let dict_start = pos.saturating_sub(512);
        let dict = prefix.get(dict_start..pos).unwrap_or(&[]);
        let filter = if memchr::memmem::find(dict, b"/FlateDecode").is_some() {
            StreamFilter::Flate
        } else if memchr::memmem::find(dict, b"/DCTDecode").is_some() {
            StreamFilter::Dct
        } else {
            StreamFilter::Other
        };
        let mut start = after;
        if prefix.get(start) == Some(&b'\r') {
            start += 1;
        }
        if prefix.get(start) == Some(&b'\n') {
            start += 1;
        }
        found = Some((start, prefix.get(start..search_end).unwrap_or(&[]), filter));
    }
    Ok(found)
}

fn truncated(end: usize, at_limit: bool, prefix: &[u8], version: &str, why: &str) -> Need {
    if !at_limit {
        return Need::More;
    }
    let objects = count_objects(prefix);
    if objects == 0 {
        return Need::Reject("PDF candidate has no object headers".into());
    }
    let has_xref = memchr::memmem::find(prefix, b"/XRef").is_some();
    let mut score = 50i32 + 10; // header + at least one object
    if has_xref {
        score += 5;
    }
    Need::Analyzed(Analysis {
        end,
        complete: false,
        score: score.clamp(0, 100) as u8,
        width: None,
        height: None,
        notes: vec![format!(
            "truncated PDF {version} ({why}); {objects} object(s); repair rebuilds xref/trailer when possible"
        )],
        repair_suffix: EOF_SUFFIX,
        integrity_checks: Vec::new(),
        validated_prefix: 0,
    })
}

fn find_startxref(data: &[u8], eof_pos: usize) -> (Option<u64>, bool) {
    let window_start = eof_pos.saturating_sub(4096);
    let Some(window) = data.get(window_start..eof_pos) else {
        return (None, false);
    };
    let Some(rel) = memchr::memmem::rfind(window, b"startxref") else {
        return (None, false);
    };
    let mut pos = window_start + rel + b"startxref".len();
    while pos < eof_pos && data.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }
    let num_start = pos;
    while pos < eof_pos && data.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
    }
    if pos == num_start {
        return (None, false);
    }
    let val = std::str::from_utf8(data.get(num_start..pos).unwrap_or(&[]))
        .ok()
        .and_then(|s| s.parse::<u64>().ok());
    match val {
        Some(target) => {
            let target = target as usize;
            let kind = target < data.len() && looks_like_xref_or_obj(data, target);
            (Some(target as u64), kind)
        }
        None => (None, false),
    }
}

/// D-269: how far past a `startxref` target the xref/object token check
/// looks. A real target is the `xref` keyword or an `N G obj` header after at
/// most a little whitespace; a crafted run of whitespace must not be walked
/// once per `%%EOF` candidate.
const STARTXREF_TOKEN_WINDOW: usize = 256;

fn looks_like_xref_or_obj(data: &[u8], pos: usize) -> bool {
    let end = pos.saturating_add(STARTXREF_TOKEN_WINDOW).min(data.len());
    let Some(data) = data.get(..end) else {
        return false;
    };
    let mut pos = pos;
    while pos < data.len() && data.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }
    if data.get(pos..).is_some_and(|s| s.starts_with(b"xref")) {
        return true;
    }
    // "N G obj" xref-stream object header.
    let mut digits = 0;
    while pos < data.len() && data.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
        digits += 1;
    }
    if digits == 0 {
        return false;
    }
    while pos < data.len() && matches!(data.get(pos), Some(b' ' | b'\t')) {
        pos += 1;
    }
    let mut gen = 0;
    while pos < data.len() && data.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
        gen += 1;
    }
    if gen == 0 {
        return false;
    }
    while pos < data.len() && data.get(pos).is_some_and(u8::is_ascii_whitespace) {
        pos += 1;
    }
    data.get(pos..).is_some_and(|s| s.starts_with(b"obj"))
}

fn count_objects(data: &[u8]) -> u32 {
    obj_keywords(data).take(2_000_000).count() as u32
}

/// D-221 (Low 20): offsets of the byte before each `obj` keyword that
/// follows PDF whitespace (space, CR, LF, tab, form feed or NUL), as the
/// header parser accepts, not only a space.
fn obj_keywords(data: &[u8]) -> impl Iterator<Item = usize> + '_ {
    memchr::memmem::find_iter(data, b"obj").filter_map(move |p| {
        let before = p.checked_sub(1)?;
        matches!(
            data.get(before),
            Some(b' ' | b'\r' | b'\n' | b'\t' | 0x0c | 0)
        )
        .then_some(before)
    })
}

#[cfg(test)]
// Test fixtures use fixed slices and expect valid layouts; the production
// parser above remains subject to the deny list.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {

    #[test]
    fn d221_obj_keyword_after_any_whitespace_is_counted() {
        assert_eq!(
            super::count_objects(b"1 0 obj\n<<>>\nendobj\n2 0\nobj\n3 0\tobj"),
            3
        );
        assert_eq!(super::count_objects(b"endobj /Subj"), 0);
    }
    use super::*;

    fn base_pdf() -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let o1 = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let o2 = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [1 0 R] /Count 0 >>\nendobj\n");
        let xref = out.len();
        out.extend_from_slice(
            format!(
                "xref\n0 3\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n\
                 trailer\n<< /Size 3 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );
        out
    }

    fn incremental(base: &[u8]) -> Vec<u8> {
        let mut out = base.to_vec();
        let o3 = out.len();
        out.extend_from_slice(b"3 0 obj\n<< /Type /Metadata >>\nendobj\n");
        let xref = out.len();
        let prev = find_prev_xref(base);
        out.extend_from_slice(
            format!(
                "xref\n0 1\n0000000000 65535 f \n3 1\n{o3:010} 00000 n \n\
                 trailer\n<< /Size 4 /Root 1 0 R /Prev {prev} >>\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );
        out
    }

    fn find_prev_xref(base: &[u8]) -> u64 {
        let s = String::from_utf8_lossy(base);
        let pos = s.rfind("startxref\n").unwrap() + "startxref\n".len();
        s[pos..].lines().next().unwrap().trim().parse().unwrap()
    }

    /// A footerless PDF cut after the data of a `FlateDecode` stream, before
    /// its `endstream`, followed by padding; and where the padding starts.
    fn cut_flate_pdf(padding: &[u8]) -> (Vec<u8>, usize) {
        use std::io::Write;
        let mut d = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec();
        d.extend_from_slice(b"2 0 obj\n<< /Filter /FlateDecode /Length 99999 >>\nstream\n");
        let text: Vec<u8> = (0..4000u32)
            .flat_map(|i| (i * 7919).to_le_bytes())
            .collect();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&text).unwrap();
        let z = z.finish().unwrap();
        // The whole zlib stream, but neither `endstream` nor `endobj`: the
        // inflater stops at its end, which is the verified boundary.
        d.extend_from_slice(&z);
        let pad = d.len();
        d.extend_from_slice(padding);
        (d, pad)
    }

    /// D-763 (review N8): once the end of a cut PDF is the last verifiable
    /// byte of its open stream, a later `" obj"` (in the stream data or the
    /// padding) does not move it further, and only a real `N G obj` header
    /// before the open stream extends a structural end.
    #[test]
    fn d763_a_later_obj_does_not_move_a_stream_bounded_end() {
        let (d, pad) = cut_flate_pdf(b"\n%% padding line, 12 0 obj in text, more text\n");
        let Need::Analyzed(a) = analyze(&d, true, PdfEofMode::Smart) else {
            panic!("expected an analysis");
        };
        assert!(!a.complete);
        assert!(
            a.notes
                .iter()
                .any(|n| n.contains("last verifiable FlateDecode")),
            "{:?}",
            a.notes
        );
        let obj = memchr::memmem::find(&d[pad..], b" obj").unwrap() + pad;
        assert_eq!(a.end, pad);
        assert!(
            a.end <= obj,
            "end {} past the padding's obj at {obj}",
            a.end
        );

        // With no stream bound, `" obj"` that is not a header is ignored.
        let mut d = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec();
        let floor = d.len();
        d.extend_from_slice(b"(a string that says the obj word) x obj y\n");
        let Need::Analyzed(a) = analyze(&d, true, PdfEofMode::Smart) else {
            panic!("expected an analysis");
        };
        assert_eq!(a.end, floor);
        // A real header after the last endobj still extends the end.
        d.extend_from_slice(b"7 0 obj\n<< /Cut");
        let header = d.len() - b"\n<< /Cut".len();
        let Need::Analyzed(a) = analyze(&d, true, PdfEofMode::Smart) else {
            panic!("expected an analysis");
        };
        assert_eq!(a.end, header);
    }

    #[test]
    fn parses_pdf_with_valid_xref() {
        let d = base_pdf();
        match analyze(&d, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert!(a.complete);
                assert_eq!(a.end, d.len());
                assert_eq!(a.score, 100);
                assert!(a.notes.iter().any(|n| n.contains("target validated")));
            }
            _ => panic!("expected complete PDF"),
        }
    }

    #[test]
    fn xref_bonus_uses_only_the_chosen_revision() {
        let mut d = base_pdf();
        d.extend_from_slice(
            b"\n3 0 obj\n<< /Type /Metadata >>\nendobj\nstartxref\n999999\n%%EOF\n",
        );
        match analyze(&d, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert_eq!(a.score, 75, "notes: {:?}", a.notes);
                assert!(a.notes.iter().any(|n| n.contains("target not an xref")));
            }
            _ => panic!("expected complete PDF"),
        }
    }

    #[test]
    fn smart_selects_last_incremental_revision() {
        let d = incremental(&base_pdf());
        match analyze(&d, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert!(a.complete);
                assert_eq!(a.end, d.len());
                assert!(a.notes[0].contains("2 %%EOF"));
            }
            _ => panic!("expected complete PDF"),
        }
        match analyze(&d, true, PdfEofMode::First) {
            Need::Analyzed(a) => {
                assert!(a.complete);
                assert!(a.end < d.len());
            }
            _ => panic!("expected first revision"),
        }
    }

    #[test]
    fn ignores_fake_eof_inside_stream() {
        let mut d = b"%PDF-1.4\n".to_vec();
        d.extend_from_slice(
            b"1 0 obj\n<< /Length 20 >>\nstream\nFAKE %%EOF HERE\nendstream\nendobj\n",
        );
        let o1 = 9usize;
        let xref = d.len();
        d.extend_from_slice(
            format!(
                "xref\n0 2\n0000000000 65535 f \n{o1:010} 00000 n \n\
                 trailer\n<< /Size 2 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );
        match analyze(&d, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert!(a.complete);
                assert_eq!(a.end, d.len());
            }
            _ => panic!("expected complete PDF"),
        }
    }

    #[test]
    fn partial_next_revision_marker_requests_more() {
        assert!(looks_like_partial_revision(b"\n%"));
        assert!(looks_like_partial_revision(b"\n%%EOF\n%%E"));
        assert!(looks_like_partial_revision(b"\nstartxre"));
        assert!(looks_like_partial_revision(b"\n8 "));
        assert!(looks_like_partial_revision(b"\n8 0"));
        assert!(looks_like_partial_revision(b"\n8 0 o"));
        assert!(looks_like_partial_revision(b"\n12 3 obj"));
        assert!(!looks_like_partial_revision(b"\n8 x"));
        assert!(!looks_like_partial_revision(b"\n8 0 x"));
        assert!(!looks_like_partial_revision(b"\n%%EOF\n"));
        assert!(!looks_like_partial_revision(b"\nnot a marker"));
        assert!(!looks_like_partial_revision(b"\n%PDF-1.4"));
        // The H-47 failure: the chosen footer is complete, but the window
        // ends inside a following %%EOF that a longer window selects.
        let d = base_pdf();
        let mut cut = d;
        cut.extend_from_slice(b"\n%");
        assert!(matches!(
            analyze(&cut, false, PdfEofMode::Smart),
            Need::More
        ));
        let mut full = cut.clone();
        full.extend_from_slice(b"%EOF\n");
        match analyze(&full, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => assert!(a.complete),
            _ => panic!("expected complete PDF"),
        }
    }

    #[test]
    fn marker_lookalike_far_from_the_window_end_does_not_keep_asking_for_more() {
        // L6 (review of H-47): the guard looked at the first 64 bytes of the
        // tail, so a `%` at byte 63 of unrelated data answered `More` for
        // every window size up to the hard limit (a 2.0x read ratio on a
        // 40 MiB image for one PDF). The filler lengths cover a footer that
        // does and does not absorb its end-of-line.
        for filler in 60..=63usize {
            let mut d = base_pdf();
            d.push(b'\n');
            d.extend_from_slice(&vec![b'A'; filler]);
            d.extend_from_slice(b"\n%");
            d.extend_from_slice(&vec![b'B'; 4096]);
            assert!(
                matches!(
                    analyze(&d, false, PdfEofMode::Smart),
                    Need::Analyzed(ref a) if a.complete
                ),
                "filler {filler}: the footer must be accepted while the window is not cut"
            );
        }
    }

    #[test]
    fn cut_object_header_after_long_whitespace_requests_more() {
        // L6: a cut is judged at the window end however long the whitespace
        // run before it is. The first-64-bytes guard accepted this footer and
        // a longer window then chose another revision (the H-47 failure).
        let mut d = base_pdf();
        d.extend_from_slice(&[b'\n'; 200]);
        d.extend_from_slice(b"8 0 o");
        assert!(matches!(analyze(&d, false, PdfEofMode::Smart), Need::More));
    }

    #[test]
    fn a_long_digit_run_is_not_a_cut_object_header() {
        // L6: `N G obj` is at most about 21 bytes, so a run of digits that
        // fills the window end must not hold the window open to the limit.
        let mut d = base_pdf();
        d.push(b'\n');
        d.extend_from_slice(&vec![b'7'; 100_000]);
        assert!(matches!(
            analyze(&d, false, PdfEofMode::Smart),
            Need::Analyzed(ref a) if a.complete
        ));
    }

    #[test]
    fn truncated_pdf_requests_more_or_reports() {
        let d = base_pdf();
        let cut = &d[..d.len() - 6];
        assert!(matches!(analyze(cut, false, PdfEofMode::Smart), Need::More));
        match analyze(cut, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert!(!a.complete);
                // H-25: a footerless PDF ends after the last complete object
                // and its line terminator, not at the buffer end (the cut
                // trailer is not verified).
                assert_eq!(a.end, 114 + 1);
                assert!(a.end < cut.len());
                assert!(a.score >= 50);
                assert_eq!(a.repair_suffix, EOF_SUFFIX);
            }
            _ => panic!("expected truncated PDF"),
        }
    }

    #[test]
    fn stops_at_next_pdf_header_without_eof() {
        let first = b"%PDF-1.4\n1 0 obj\n<< /Length 0 >>\nstream\nendstream\nendobj\n".to_vec();
        let second = base_pdf();
        let mut d = first;
        d.extend_from_slice(&second);
        match analyze(&d, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert!(!a.complete);
                // H-25: the object's own newline is kept, but the next
                // document header is not swallowed.
                assert_eq!(a.end, 56 + 1);
            }
            _ => panic!("expected truncated first PDF"),
        }
    }

    #[test]
    fn embedded_pdf_is_not_a_document_boundary() {
        let inner = base_pdf();
        let mut outer = b"%PDF-1.5\n1 0 obj\n<< /Length 0 >>\nstream\n".to_vec();
        outer.extend_from_slice(&inner);
        outer.extend_from_slice(b"\nendstream\nendobj\n");
        let xref = outer.len();
        outer.extend_from_slice(
            format!(
                "xref\n0 2\n0000000000 65535 f \n0000000009 00000 n \n\
                 trailer\n<< /Size 2 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );
        match analyze(&outer, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert!(a.complete);
                assert_eq!(a.end, outer.len(), "outer PDF must not stop at inner %PDF-");
            }
            _ => panic!("expected complete outer PDF"),
        }
    }

    #[test]
    fn adjacent_pdfs_are_split_at_the_second_header() {
        let first = base_pdf();
        let second = base_pdf();
        let mut d = first.clone();
        d.extend_from_slice(&second);
        match analyze(&d, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert_eq!(a.end, first.len());
            }
            _ => panic!("expected first PDF"),
        }
    }

    #[test]
    fn early_eof_requests_more_when_incremental_update_follows() {
        let mut base = base_pdf();
        // Pad the first revision immediately before its %%EOF so that the
        // marker sits 64 bytes before the end of the initial 1 MiB read
        // window, exactly the S2 condition from the review.
        let target = 1024 * 1024 - base.len() - 64;
        let eof = base.len() - b"%%EOF\n".len();
        base.splice(eof..eof, std::iter::repeat_n(b' ', target));
        let d = incremental(&base);
        let window = &d[..1024 * 1024];
        assert!(matches!(
            analyze(window, false, PdfEofMode::Smart),
            Need::More
        ));
        match analyze(&d, true, PdfEofMode::Smart) {
            Need::Analyzed(a) => {
                assert!(a.complete);
                assert_eq!(a.end, d.len());
            }
            _ => panic!("expected complete incremental PDF"),
        }
    }

    #[test]
    fn rejects_pdf_without_objects() {
        let d = b"%PDF-1.4\nxref\n0 0\ntrailer\n<< >>\nstartxref\n9\n%%EOF\n";
        assert!(matches!(
            analyze(d, true, PdfEofMode::Smart),
            Need::Reject(_)
        ));
    }

    /// What a verdict says, so a prefix can be compared with the whole input.
    /// `More` and `WorkLimit` are not verdicts.
    fn verdict(need: &Need) -> Option<String> {
        match need {
            Need::Analyzed(a) => Some(format!(
                "end={} complete={} score={} notes={:?}",
                a.end, a.complete, a.score, a.notes
            )),
            Need::Reject(reason) => Some(format!("reject: {reason}")),
            Need::More | Need::WorkLimit => None,
        }
    }

    /// H-47 / D-127: every prefix that is answered (not `More`) must be
    /// answered as the whole input is. Returns the verdict of the whole input.
    fn assert_every_final_prefix_matches_the_whole(data: &[u8]) -> String {
        let whole = verdict(&analyze(data, true, PdfEofMode::Smart))
            .expect("the whole input at the limit is decided");
        for len in 0..=data.len() {
            if let Some(early) = verdict(&analyze(&data[..len], false, PdfEofMode::Smart)) {
                assert_eq!(early, whole, "prefix of {len} of {} bytes", data.len());
            }
        }
        whole
    }

    fn stray_text(len: usize) -> Vec<u8> {
        // Page-description text, as found between revisions of damaged files.
        let line = b"(signature cluster) Tj\nT*\n";
        line.iter().copied().cycle().take(len).collect()
    }

    #[test]
    fn a_footer_after_unrelated_bytes_is_not_part_of_the_document() {
        // D-127: a later `%%EOF` that follows 64 or more bytes which are no
        // revision belongs to something else. Whether the window was long
        // enough to reach it must not change which footer ends the document.
        let base = base_pdf();
        for junk_len in [64usize, 65, 100, 227, 1000] {
            let mut with_junk = base.clone();
            with_junk.extend_from_slice(&stray_text(junk_len));
            let d = incremental(&with_junk);
            let whole = assert_every_final_prefix_matches_the_whole(&d);
            assert!(
                whole.starts_with(&format!("end={} ", base.len())),
                "junk {junk_len}: {whole}"
            );
            assert!(
                whole.contains("1 %%EOF candidate(s), selected revision 1"),
                "junk {junk_len}: {whole}"
            );
            // `last` and `first` keep their literal meaning.
            match analyze(&d, true, PdfEofMode::Last) {
                Need::Analyzed(a) => assert_eq!(a.end, d.len(), "junk {junk_len}"),
                _ => panic!("expected the last footer"),
            }
            match analyze(&d, true, PdfEofMode::First) {
                Need::Analyzed(a) => assert_eq!(a.end, base.len(), "junk {junk_len}"),
                _ => panic!("expected the first footer"),
            }
        }
    }

    #[test]
    fn blank_lines_between_revisions_do_not_detach_the_update() {
        // D-127: leading whitespace is not "other bytes", however long the
        // run is (L6 judges a cut token after any whitespace run the same way).
        for blanks in [1usize, 63, 64, 65, 300] {
            let mut with_blanks = base_pdf();
            with_blanks.extend_from_slice(&vec![b'\n'; blanks]);
            let d = incremental(&with_blanks);
            let whole = assert_every_final_prefix_matches_the_whole(&d);
            assert!(
                whole.starts_with(&format!("end={} ", d.len())),
                "blanks {blanks}: {whole}"
            );
            assert!(
                whole.contains("2 %%EOF candidate(s), selected revision 2"),
                "blanks {blanks}: {whole}"
            );
        }
    }

    #[test]
    fn a_footer_repeated_right_away_is_still_the_end_of_the_document() {
        // D-127: a second `%%EOF` straight after the first continues it.
        let mut d = base_pdf();
        d.extend_from_slice(b"%%EOF\n");
        let whole = assert_every_final_prefix_matches_the_whole(&d);
        assert!(whole.starts_with(&format!("end={} ", d.len())), "{whole}");
        assert!(whole.contains("2 %%EOF candidate(s)"), "{whole}");
    }

    #[test]
    fn a_short_tail_of_unrelated_bytes_keeps_the_window_open_until_it_is_complete() {
        // D-127: a marker could still arrive inside the 64-byte revision
        // window, so a window that ends before the whole of it is shown is
        // not final; once it is shown, it is.
        let mut d = base_pdf();
        d.extend_from_slice(&stray_text(30));
        assert!(matches!(analyze(&d, false, PdfEofMode::Smart), Need::More));
        assert!(matches!(
            analyze(&d, true, PdfEofMode::Smart),
            Need::Analyzed(ref a) if a.complete
        ));
        d.extend_from_slice(&stray_text(40));
        assert!(matches!(
            analyze(&d, false, PdfEofMode::Smart),
            Need::Analyzed(ref a) if a.complete
        ));
    }

    #[test]
    fn a_marker_inside_the_revision_window_is_found_whatever_the_cut() {
        // D-127: an update that starts a few bytes after the footer (here 20
        // bytes of text first) is attached. A window cut inside those bytes
        // has not shown the whole revision window, so it must not be final.
        let mut with_text = base_pdf();
        with_text.extend_from_slice(&stray_text(20));
        let d = incremental(&with_text);
        let whole = assert_every_final_prefix_matches_the_whole(&d);
        assert!(whole.starts_with(&format!("end={} ", d.len())), "{whole}");
        assert!(
            whole.contains("2 %%EOF candidate(s), selected revision 2"),
            "{whole}"
        );
    }

    #[test]
    fn a_later_revision_that_is_not_plausible_does_not_keep_the_window_growing() {
        // D-127: the first revision is the plausible one (a valid xref; there
        // is no /Root anywhere) and an update with a bad startxref follows
        // it. The chain ends at the update, so a long tail after it is final.
        // A guard that asked about the chosen (first) footer would see its
        // attached update and answer `More` at every window size, up to the
        // hard limit.
        for gap in [0usize, 200] {
            let mut d = b"%PDF-1.4\n".to_vec();
            let o1 = d.len();
            d.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
            let xref = d.len();
            d.extend_from_slice(
                format!(
                    "xref\n0 2\n0000000000 65535 f \n{o1:010} 00000 n \n\
                     trailer\n<< /Size 2 >>\nstartxref\n{xref}\n%%EOF\n"
                )
                .as_bytes(),
            );
            let first_end = d.len();
            d.extend_from_slice(&vec![b'\n'; gap]);
            d.extend_from_slice(b"3 0 obj\n<<>>\nendobj\nstartxref\n999999\n%%EOF\n");
            d.extend_from_slice(&vec![b'B'; 4096]);
            match analyze(&d, false, PdfEofMode::Smart) {
                Need::Analyzed(a) => {
                    assert!(a.complete, "gap {gap}");
                    assert_eq!(a.end, first_end, "gap {gap}: the plausible revision wins");
                }
                _ => panic!("gap {gap}: the tail after the last footer is final"),
            }
            assert_every_final_prefix_matches_the_whole(&d);
        }
    }

    #[test]
    fn an_object_less_first_revision_is_not_rejected_before_the_update_is_seen() {
        // D-127: the footer without objects is rejected only when nothing can
        // follow it. A window that ends at it, or right before an object
        // header, is not final.
        let mut d = b"%PDF-1.4\nxref\n0 0\ntrailer\n<< /Size 1 >>\nstartxref\n9\n%%EOF\n".to_vec();
        assert!(matches!(analyze(&d, false, PdfEofMode::Smart), Need::More));
        d.extend_from_slice(b"\n3 0 obj\n<< /Type /Catalog >>\nendobj\n");
        let xref = d.len();
        d.extend_from_slice(
            format!(
                "xref\n3 1\n0000000064 00000 n \ntrailer\n<< /Size 4 /Root 3 0 R /Prev 9 >>\n\
                 startxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let whole = assert_every_final_prefix_matches_the_whole(&d);
        assert!(whole.starts_with(&format!("end={} ", d.len())), "{whole}");
    }

    /// D-269 (F1): every `%%EOF` candidate charges its startxref window, and
    /// the target check looks only a short way past the target, so a run of
    /// whitespace followed by thousands of footers meets the work budget.
    #[test]
    fn d269_startxref_targets_are_bounded_and_metered() {
        let mut data = b"%PDF-1.4\n".to_vec();
        data.extend(std::iter::repeat_n(b' ', 64 * 1024));
        for i in 0..512 {
            data.extend_from_slice(format!("startxref\n{}\n%%EOF\n", 9 + i).as_bytes());
        }
        assert!(!looks_like_xref_or_obj(&data, 9));
        let tight = WorkMeter::new(64 * 1024);
        assert!(find_eofs(&data, Some(&tight)).is_err());
        let ample = WorkMeter::new(64 << 20);
        assert_eq!(find_eofs(&data, Some(&ample)).unwrap().len(), 512);
    }
}
