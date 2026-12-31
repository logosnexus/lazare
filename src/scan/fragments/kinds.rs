//! D-152: what B-06 knows about each file type — how the end of a split file
//! is found, what a stitched file has to show, and which types are checked for
//! a second equally good stitch.
//!
//! JPEG, PNG and PDF (D-127, H-29, H-30) keep the behaviour they had. The
//! other types join the same machinery with a profile of their own:
//!
//! * the ZIP family and RAR end at a record that can be searched for (the
//!   end-of-central-directory record, the end-of-archive block) and every
//!   entry or block is checked by a CRC;
//! * SQLite declares its length in the header;
//! * MP4 ends at the `moov` box when the index is last, and at the end of the
//!   media data when the index comes first.

use super::*;
use crate::signatures::{mp4, rar, sqlite, zip, WorkExhausted};

/// What a stitched file has to show before B-06 emits it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::scan) enum Proof {
    /// The deep validator calls the stitch `verified`.
    Verified,
    /// SQLite has no checksum either, and its page walk does not read overflow
    /// payloads or freelist leaves, so a stitch that lost or swapped such a
    /// page can still pass it. The stitch is emitted only when the walk
    /// passes and the pages on both sides of the junction are b-tree pages
    /// (or freelist trunks), whose cells have to make sense.
    JunctionPages,
    /// MP4 has no checksum and Lazare does not decode video, so the best label
    /// is `structural`. The stitch is emitted only when the gap is explained
    /// and H.264/H.265 samples that follow the junction are exact NAL unit
    /// sequences, which a tail taken from the wrong place cannot be.
    NalAfterJunction,
}

/// How a second stitch that also passes is reported (H-30, D-152).
#[derive(Debug, Clone, Copy)]
pub(in crate::scan) struct Ambiguity {
    /// `join.method` of the row: what proved the stitch.
    pub(in crate::scan) method: &'static str,
    /// Name of the validation check that records the ambiguity.
    pub(in crate::scan) check: &'static str,
    /// The format, for the check's note.
    pub(in crate::scan) format: &'static str,
}

/// How B-06 treats one file type.
#[derive(Debug, Clone, Copy)]
pub(in crate::scan) struct JoinProfile {
    /// The end of a split file is found by searching for its footer.
    pub(in crate::scan) footer: bool,
    /// The head declares the length of the file, which fixes where a tail ends.
    pub(in crate::scan) declared: bool,
    /// JPEG, PNG and PDF (H-29, D-127): a head is valid only when its carve
    /// decodes, and a valid carve that looks spliced is still a head. The other
    /// types take a `structural` carve as valid — that is as far as their
    /// format goes — and never replace one.
    pub(in crate::scan) legacy: bool,
    /// What a stitch has to show.
    pub(in crate::scan) proof: Proof,
    /// Whether a second stitch with other bytes that also passes makes the
    /// first one `suspect`. PNG has its own rule (H-30).
    pub(in crate::scan) ambiguity: Option<Ambiguity>,
    /// D-840: the head of a file that can be updated by appending to it (PDF)
    /// may be followed by several footers that each end a revision. Behind
    /// one junction the last footer that passes is the file; the earlier ones
    /// end an older revision of it, which is no second solution.
    pub(in crate::scan) latest_footer: bool,
}

const LEGACY: JoinProfile = JoinProfile {
    footer: true,
    declared: false,
    legacy: true,
    proof: Proof::Verified,
    ambiguity: None,
    latest_footer: false,
};

/// D-839: the cross-reference walk of a PDF does not read every byte of the
/// file, and a stream across the junction is checked only when it is
/// Flate-compressed, so two stitches with other bytes can both pass.
const PDF: JoinProfile = JoinProfile {
    ambiguity: Some(Ambiguity {
        method: "pdf_xref_walk",
        check: "pdf_join_ambiguous",
        format: "PDF",
    }),
    latest_footer: true,
    ..LEGACY
};

/// A footer and a CRC on every entry or block make a second solution with
/// other bytes implausible, so there is no ambiguity rule.
const FOOTER: JoinProfile = JoinProfile {
    legacy: false,
    ..LEGACY
};

/// The page walk leaves overflow payloads, freelist leaves and unused page
/// space unchecked, so two stitches that differ only there can both pass.
const SQLITE: JoinProfile = JoinProfile {
    footer: false,
    declared: true,
    legacy: false,
    proof: Proof::JunctionPages,
    ambiguity: Some(Ambiguity {
        method: "sqlite_page_walk",
        check: "sqlite_join_ambiguous",
        format: "SQLite",
    }),
    latest_footer: false,
};

const MP4: JoinProfile = JoinProfile {
    footer: true,
    declared: true,
    legacy: false,
    proof: Proof::NalAfterJunction,
    ambiguity: Some(Ambiguity {
        method: "mp4_nal_walk",
        check: "mp4_join_ambiguous",
        format: "MP4",
    }),
    latest_footer: false,
};

pub(in crate::scan) fn join_profile(kind: FileType) -> JoinProfile {
    match kind {
        FileType::Jpeg | FileType::Png => LEGACY,
        FileType::Pdf => PDF,
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip | FileType::Rar => FOOTER,
        FileType::Sqlite => SQLITE,
        FileType::Mp4 => MP4,
        // D-410: never reached; `supports_fragment_join` is false for it.
        FileType::Custom => LEGACY,
    }
}

/// D-152: what shows that a carve of `kind` that looks complete may be a
/// splice. Filler is the signal of JPEG, PNG and PDF; for the types whose
/// analyzers call a carve complete from its header alone (SQLite, MP4) another
/// file's first cluster counts as well.
pub(in crate::scan) fn gap_signal(kind: FileType) -> GapSignal {
    match kind {
        FileType::Sqlite | FileType::Mp4 => GapSignal::FillerOrHeader,
        FileType::Jpeg
        | FileType::Png
        | FileType::Pdf
        | FileType::Docx
        | FileType::Xlsx
        | FileType::Pptx
        | FileType::Zip
        | FileType::Rar
        | FileType::Custom => GapSignal::Filler,
    }
}

const JPEG_FOOTER: &[u8] = &[0xFF, 0xD9];
const PNG_FOOTER: &[u8] = &[
    0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
];

/// The byte strings B-06 searches for to find the end of a split file. A type
/// whose end is declared by its head has none.
pub(in crate::scan) fn footer_needles(kind: FileType) -> &'static [&'static [u8]] {
    match kind {
        FileType::Jpeg => &[JPEG_FOOTER],
        FileType::Png => &[PNG_FOOTER],
        FileType::Pdf => &[b"%%EOF"],
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip => &[zip::EOCD_NEEDLE],
        FileType::Rar => &rar::END_NEEDLES,
        FileType::Mp4 => &[b"moov"],
        FileType::Sqlite | FileType::Custom => &[],
    }
}

/// D-152: the type whose footer search stands for that of `kind`. DOCX, XLSX,
/// PPTX and ZIP end at the same record, found the same way, so B-06 searches
/// for it once and gives the footers to each of them.
pub(in crate::scan) fn footer_family(kind: FileType) -> FileType {
    match kind {
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip => FileType::Zip,
        FileType::Jpeg
        | FileType::Png
        | FileType::Pdf
        | FileType::Rar
        | FileType::Mp4
        | FileType::Sqlite
        | FileType::Custom => kind,
    }
}

/// The chunk of the image being searched for footers, with the image behind
/// it for the records that run past the end of the chunk.
pub(in crate::scan) struct FooterScan<'a> {
    pub(in crate::scan) source: &'a dyn ImageSource,
    /// The bytes read for the chunk: its scan range and a short overlap.
    pub(in crate::scan) buf: &'a [u8],
    /// Image offset of the first byte of `buf`.
    pub(in crate::scan) start: u64,
}

impl FooterScan<'_> {
    /// `len` bytes at image offset `at`, taken from the chunk when it holds
    /// them and read from the image otherwise.
    fn bytes(&self, at: u64, len: usize) -> Option<Vec<u8>> {
        let inside = at
            .checked_sub(self.start)
            .and_then(|rel| usize::try_from(rel).ok())
            .and_then(|rel| self.buf.get(rel..rel.checked_add(len)?));
        if let Some(inside) = inside {
            return Some(inside.to_vec());
        }
        let mut out = vec![0u8; len];
        read_exact_at(self.source, &mut out, at).ok()?;
        Some(out)
    }
}

/// The exclusive end of the footer whose marker `needle` starts at image
/// offset `at`, or `None` when the bytes are not a footer.
pub(in crate::scan) fn footer_end(
    scan: &FooterScan<'_>,
    kind: FileType,
    needle: &[u8],
    at: u64,
) -> Option<u64> {
    let marker_end = at.checked_add(u64::try_from(needle.len()).ok()?)?;
    match kind {
        FileType::Jpeg | FileType::Png => Some(marker_end),
        // PDF `%%EOF` is followed by an optional line ending that belongs to
        // the original file; include it so a stitch is byte-identical.
        FileType::Pdf => {
            let after = usize::try_from(marker_end.checked_sub(scan.start)?).ok()?;
            let eol = match (scan.buf.get(after), scan.buf.get(after + 1)) {
                (Some(b'\r'), Some(b'\n')) => 2,
                (Some(b'\r' | b'\n'), _) => 1,
                _ => 0,
            };
            marker_end.checked_add(eol)
        }
        FileType::Docx | FileType::Xlsx | FileType::Pptx | FileType::Zip => {
            let record = scan.bytes(at, zip::EOCD_LEN)?;
            at.checked_add(u64::try_from(zip::eocd_len(&record)?).ok()?)
        }
        FileType::Rar => {
            let lead = rar::end_lead(needle);
            let start = at.checked_sub(u64::try_from(lead).ok()?)?;
            let block = scan.bytes(start, lead + needle.len())?;
            rar::is_end_block(&block).then_some(marker_end)
        }
        // The size field of the `moov` box is the four bytes before its name.
        FileType::Mp4 => {
            let start = at.checked_sub(4)?;
            start.checked_add(mp4::moov_len(&scan.bytes(start, 16)?)?)
        }
        FileType::Sqlite | FileType::Custom => None,
    }
}

/// The length that the head at `cand` declares for its file, when its type
/// declares one and the length is usable. SQLite gives it as page size times
/// page count; MP4 as the end of the last top-level box that the head holds,
/// once both the movie and the media data box are in it.
pub(in crate::scan) fn declared_length(
    source: &dyn ImageSource,
    cand: &Candidate,
    opts: &ScanOptions,
) -> Option<u64> {
    let readable = |at: u64, len: u64| {
        at.checked_add(len)
            .is_some_and(|end| end <= cand.extent_end && end <= source.len())
    };
    let length = match cand.kind {
        FileType::Sqlite => {
            let mut header = [0u8; sqlite::HEADER_LEN];
            if !readable(cand.offset, sqlite::HEADER_LEN as u64) {
                return None;
            }
            read_exact_at(source, &mut header, cand.offset).ok()?;
            sqlite::declared_len(&header)?
        }
        FileType::Mp4 => mp4::declared_len(|at| {
            let start = cand.offset.checked_add(at)?;
            let mut window = [0u8; 16];
            if !readable(start, 16) {
                return None;
            }
            read_exact_at(source, &mut window, start).ok()?;
            Some(window)
        })?,
        _ => return None,
    };
    (length > 0 && length <= opts.max_size).then_some(length)
}

/// Whether a complete contiguous carve of `kind` is a whole file rather than
/// the head of a split one.
pub(in crate::scan) fn carve_is_valid(
    kind: FileType,
    validation: Validation,
    analysis: &Analysis,
) -> bool {
    let validity = Validity::from_legacy(validation, analysis.status(false));
    if join_profile(kind).legacy {
        validation == Validation::Decoded && validity == Validity::Verified
    } else {
        matches!(validity, Validity::Verified | Validity::Structural)
    }
}

/// What a stitch of `bytes` has to show, beyond the label the deep validator
/// gave it, before B-06 emits it. `head_len` is where the junction lies.
pub(in crate::scan) fn accepts_stitch(
    kind: FileType,
    validity: Validity,
    bytes: &[u8],
    join: &FragmentJoin,
    head_len: u64,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<bool, WorkExhausted> {
    match join_profile(kind).proof {
        Proof::Verified => Ok(validity == Validity::Verified),
        Proof::JunctionPages => {
            if validity != Validity::Verified {
                return Ok(false);
            }
            sqlite::junction_checked(bytes, head_len, limits, work)
        }
        Proof::NalAfterJunction => {
            if validity != Validity::Structural || join.unexplained_gap() != 0 {
                return Ok(false);
            }
            let anchor = mp4::last_video_sample_start(bytes, work)?;
            Ok(anchor.is_some_and(|start| start >= head_len))
        }
    }
}
