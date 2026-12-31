//! D-152: what B-06 knows about each file type: how the end of a split file
//! is found, which heads are valid, and what a stitch has to show.

use super::*;
use crate::signatures::{Status, ValidationLimits};

struct Mem(Vec<u8>);

impl ImageSource for Mem {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let take = buf.len().min(self.0.len() - start);
        buf[..take].copy_from_slice(&self.0[start..start + take]);
        Ok(take)
    }
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

fn candidate(kind: FileType, offset: u64, extent_end: u64) -> Candidate {
    Candidate {
        offset,
        extent_end,
        extent_id: 0,
        kind,
    }
}

#[test]
fn d152_every_type_is_joined_by_a_footer_or_a_declared_length() {
    for kind in FileType::all() {
        assert!(kind.supports_fragment_join(), "{kind:?}");
        let profile = join_profile(kind);
        assert!(
            profile.footer || profile.declared,
            "{kind:?} has no way to find the end of a split file"
        );
        assert_eq!(!footer_needles(kind).is_empty(), profile.footer, "{kind:?}");
        let legacy = matches!(kind, FileType::Jpeg | FileType::Png | FileType::Pdf);
        assert_eq!(profile.legacy, legacy, "{kind:?}");
        // The types whose analyzers cannot tell a spliced file from a whole
        // one are the ones checked for a second stitch, and PDF (D-839),
        // whose check does not read every byte.
        assert_eq!(
            profile.ambiguity.is_some(),
            profile.declared || kind == FileType::Pdf,
            "{kind:?}"
        );
        assert_eq!(profile.latest_footer, kind == FileType::Pdf, "{kind:?}");
    }
    assert_eq!(join_profile(FileType::Sqlite).proof, Proof::JunctionPages);
    assert_eq!(join_profile(FileType::Mp4).proof, Proof::NalAfterJunction);
    assert_eq!(join_profile(FileType::Zip).proof, Proof::Verified);
}

/// `image` searched in `chunk`, the way the footer scan sees it.
fn footer_in(
    image: &[u8],
    chunk: std::ops::Range<usize>,
    kind: FileType,
    needle: &[u8],
    at: usize,
) -> Option<u64> {
    let source = Mem(image.to_vec());
    let scan = FooterScan {
        source: &source,
        buf: &image[chunk.clone()],
        start: chunk.start as u64,
    };
    footer_end(&scan, kind, needle, at as u64)
}

fn whole(image: &[u8], kind: FileType, needle: &[u8], at: usize) -> Option<u64> {
    footer_in(image, 0..image.len(), kind, needle, at)
}

#[test]
fn d152_jpeg_png_and_pdf_footers_end_where_they_always_did() {
    let mut image = vec![0x55u8; 64];
    image[10..12].copy_from_slice(&[0xFF, 0xD9]);
    assert_eq!(whole(&image, FileType::Jpeg, &[0xFF, 0xD9], 10), Some(12));
    let png = footer_needles(FileType::Png)[0];
    image[20..32].copy_from_slice(png);
    assert_eq!(whole(&image, FileType::Png, png, 20), Some(32));
    // The line ending after `%%EOF` is part of the file.
    for (tail, eol) in [(&b""[..], 0), (b"\n", 1), (b"\r", 1), (b"\r\n", 2)] {
        let mut pdf = b"%PDF-1.4 body %%EOF".to_vec();
        pdf.extend_from_slice(tail);
        pdf.extend_from_slice(b"junk");
        let at = pdf.windows(5).position(|w| w == b"%%EOF").unwrap();
        assert_eq!(
            whole(&pdf, FileType::Pdf, b"%%EOF", at),
            Some((at + 5 + eol) as u64)
        );
    }
}

fn eocd(comment: &[u8]) -> Vec<u8> {
    let mut record = b"PK\x05\x06".to_vec();
    record.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
    record.extend_from_slice(&[0u8; 8]);
    record.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    record.extend_from_slice(comment);
    record
}

#[test]
fn d152_a_zip_footer_is_the_end_record_and_its_comment() {
    for kind in [
        FileType::Zip,
        FileType::Docx,
        FileType::Xlsx,
        FileType::Pptx,
    ] {
        let mut image = vec![0x41u8; 100];
        image.extend_from_slice(&eocd(b"a comment"));
        image.extend_from_slice(&[0x42; 50]);
        let end = Some(100 + 22 + 9);
        assert_eq!(whole(&image, kind, b"PK\x05\x06", 100), end, "{kind:?}");
        // The record runs past the end of the chunk: it is read from the image.
        assert_eq!(footer_in(&image, 0..110, kind, b"PK\x05\x06", 100), end);
        assert_eq!(footer_in(&image, 90..104, kind, b"PK\x05\x06", 100), end);
    }
    // Four bytes that spell the signature in the middle of data are not a record.
    let mut image = vec![0x41u8; 100];
    image.extend_from_slice(b"PK\x05\x06");
    image.extend_from_slice(&[0xEE; 40]);
    assert_eq!(whole(&image, FileType::Zip, b"PK\x05\x06", 100), None);
}

#[test]
fn d152_a_rar_footer_is_an_end_block_with_the_right_header_crc() {
    // The end-of-archive blocks of `d142_rar4.rar` and `d142_rar5.rar`.
    let rar4: [u8; 7] = [0xc4, 0x3d, 0x7b, 0x00, 0x40, 0x07, 0x00];
    let rar5: [u8; 8] = [0x19, 0xb2, 0x3a, 0x35, 0x03, 0x05, 0x00, 0x00];
    for (block, needle) in [(&rar4[..], &rar4[2..]), (&rar5[..], &rar5[4..])] {
        let lead = block.len() - needle.len();
        let mut image = vec![0x41u8; 60];
        image.extend_from_slice(block);
        image.extend_from_slice(&[0x42; 20]);
        let (at, end) = (60 + lead, Some((60 + block.len()) as u64));
        assert_eq!(whole(&image, FileType::Rar, needle, at), end);
        // The CRC is in front of the marker: a chunk that starts at the marker
        // still finds it.
        assert_eq!(
            footer_in(&image, at..image.len(), FileType::Rar, needle, at),
            end
        );
        image[60] ^= 0xFF;
        assert_eq!(whole(&image, FileType::Rar, needle, at), None);
    }
    // A marker at the very start of the image has no CRC in front of it.
    assert_eq!(whole(&rar4[2..], FileType::Rar, &rar4[2..], 0), None);
}

#[test]
fn d152_an_mp4_footer_is_the_movie_box_that_starts_with_a_movie_header() {
    let mut moov = 0x100u32.to_be_bytes().to_vec();
    moov.extend_from_slice(b"moov");
    moov.extend_from_slice(&0x6cu32.to_be_bytes());
    moov.extend_from_slice(b"mvhd");
    moov.resize(0x100, 0);
    let mut image = vec![0x41u8; 64];
    image.extend_from_slice(&moov);
    image.extend_from_slice(&[0x42; 30]);
    // The marker is the name; the size is the four bytes before it.
    assert_eq!(whole(&image, FileType::Mp4, b"moov", 68), Some(64 + 0x100));
    assert_eq!(
        footer_in(&image, 0..70, FileType::Mp4, b"moov", 68),
        Some(64 + 0x100)
    );
    // Not a movie header after the name, or no room for a size before it.
    image[64 + 12..64 + 16].copy_from_slice(b"free");
    assert_eq!(whole(&image, FileType::Mp4, b"moov", 68), None);
    assert_eq!(whole(&moov[4..], FileType::Mp4, b"moov", 0), None);
    // SQLite has no footer at all.
    assert_eq!(whole(&image, FileType::Sqlite, b"x", 3), None);
}

#[test]
fn d152_sqlite_declares_page_size_times_page_count() {
    let db = fixture("d137_autovac.sqlite");
    let source = Mem(db.clone());
    let opts = ScanOptions::default();
    let cand = candidate(FileType::Sqlite, 0, db.len() as u64);
    assert_eq!(declared_length(&source, &cand, &opts), Some(90_112));
    // Longer than `--max-size` allows.
    let small = ScanOptions {
        max_size: 4096,
        ..ScanOptions::default()
    };
    assert_eq!(declared_length(&source, &cand, &small), None);
    // The extent ends inside the header, or there is no header.
    let cut = candidate(FileType::Sqlite, 0, 99);
    assert_eq!(declared_length(&source, &cut, &opts), None);
    let zeros = Mem(vec![0u8; 4096]);
    let cand = candidate(FileType::Sqlite, 0, 4096);
    assert_eq!(declared_length(&zeros, &cand, &opts), None);
    // Other types declare nothing here.
    let cand = candidate(FileType::Zip, 0, db.len() as u64);
    assert_eq!(declared_length(&source, &cand, &opts), None);
}

#[test]
fn d152_mp4_declares_the_end_of_the_media_data_when_the_index_is_in_the_head() {
    let opts = ScanOptions::default();
    let faststart = fixture("d142_h264.mp4");
    let len = faststart.len() as u64;
    // The head holds the boxes up to the media data; what follows in the image
    // is the gap.
    let mut head = faststart[..3000].to_vec();
    head.resize(faststart.len(), 0);
    let cand = candidate(FileType::Mp4, 0, len);
    assert_eq!(declared_length(&Mem(head), &cand, &opts), Some(len));
    assert_eq!(
        declared_length(&Mem(faststart.clone()), &cand, &opts),
        Some(len)
    );
    // Index last: the movie box is not in a head that is cut in the media data,
    // so the end is found by the footer instead.
    let last = fixture("d142_h265.mp4");
    let mut head = last[..5000].to_vec();
    head.resize(last.len(), 0);
    let cand = candidate(FileType::Mp4, 0, last.len() as u64);
    assert_eq!(declared_length(&Mem(head), &cand, &opts), None);
    // The head starts somewhere in the image, not at its start.
    let mut image = vec![0u8; 4096];
    image.extend_from_slice(&faststart);
    let cand = candidate(FileType::Mp4, 4096, image.len() as u64);
    assert_eq!(declared_length(&Mem(image), &cand, &opts), Some(len));
}

fn analysis(complete: bool) -> Analysis {
    Analysis {
        end: 100,
        complete,
        score: 100,
        width: None,
        height: None,
        notes: Vec::new(),
        repair_suffix: &[],
        integrity_checks: Vec::new(),
        validated_prefix: 0,
    }
}

#[test]
fn d152_a_head_is_valid_when_its_type_can_say_so() {
    // JPEG, PNG and PDF: a carve that decodes.
    for kind in [FileType::Jpeg, FileType::Png, FileType::Pdf] {
        assert!(carve_is_valid(kind, Validation::Decoded, &analysis(true)));
        for validation in [Validation::Structure, Validation::Unverified] {
            assert!(
                !carve_is_valid(kind, validation, &analysis(true)),
                "{kind:?}"
            );
        }
        assert!(!carve_is_valid(kind, Validation::Decoded, &analysis(false)));
    }
    // The other types go as far as their format does: a structural carve is
    // a whole file, a partial or truncated one is a head.
    for kind in [
        FileType::Docx,
        FileType::Xlsx,
        FileType::Pptx,
        FileType::Zip,
        FileType::Rar,
        FileType::Sqlite,
        FileType::Mp4,
    ] {
        for validation in [
            Validation::Decoded,
            Validation::Structure,
            Validation::Unverified,
        ] {
            assert!(
                carve_is_valid(kind, validation, &analysis(true)),
                "{kind:?}"
            );
        }
        assert!(!carve_is_valid(kind, Validation::Partial, &analysis(true)));
        assert!(!carve_is_valid(kind, Validation::Decoded, &analysis(false)));
    }
    assert_eq!(analysis(true).status(false), Status::Complete);
}

fn stitch(gap: u64, matches: u64) -> FragmentJoin {
    FragmentJoin {
        cut: 0,
        tail_start: 0,
        footer_end: 0,
        gap_clusters: gap,
        gap_matches: matches,
        png_oracle: false,
    }
}

fn accepts(kind: FileType, validity: Validity, bytes: &[u8], head_len: u64) -> bool {
    let join = stitch(3, 3);
    let limits = ValidationLimits::default();
    accepts_stitch(kind, validity, bytes, &join, head_len, limits, None).unwrap()
}

#[test]
fn d152_a_stitch_with_a_footer_has_to_be_verified() {
    for kind in [FileType::Jpeg, FileType::Zip, FileType::Docx, FileType::Rar] {
        assert!(accepts(kind, Validity::Verified, &[], 0), "{kind:?}");
        for validity in [Validity::Structural, Validity::Suspect, Validity::Partial] {
            assert!(!accepts(kind, validity, &[], 0), "{kind:?} {validity:?}");
        }
    }
}

#[test]
fn d152_a_sqlite_stitch_needs_checked_pages_at_the_junction() {
    let db = fixture("d137_autovac.sqlite");
    // Page 57 is a b-tree page; page 56 is an overflow page.
    assert!(accepts(
        FileType::Sqlite,
        Validity::Verified,
        &db,
        113 * 512
    ));
    assert!(accepts(
        FileType::Sqlite,
        Validity::Verified,
        &db,
        114 * 512
    ));
    assert!(!accepts(
        FileType::Sqlite,
        Validity::Verified,
        &db,
        112 * 512
    ));
    assert!(!accepts(
        FileType::Sqlite,
        Validity::Structural,
        &db,
        113 * 512
    ));
    assert!(!accepts(
        FileType::Sqlite,
        Validity::Suspect,
        &db,
        113 * 512
    ));
}

#[test]
fn d152_an_mp4_stitch_needs_a_checked_sample_after_the_junction_and_no_gap_left() {
    let movie = fixture("d142_h264.mp4");
    let last = crate::signatures::mp4::last_video_sample_start(&movie, None)
        .unwrap()
        .unwrap();
    let join = stitch(3, 3);
    let limits = ValidationLimits::default();
    let check = |join: &FragmentJoin, validity, head_len| {
        accepts_stitch(
            FileType::Mp4,
            validity,
            &movie,
            join,
            head_len,
            limits,
            None,
        )
        .unwrap()
    };
    assert!(check(&join, Validity::Structural, last));
    assert!(check(&join, Validity::Structural, 1000));
    // Nothing checked lies behind a junction in or after the last sample.
    assert!(!check(&join, Validity::Structural, last + 1));
    // MP4 cannot be `verified`, and a gap with a cluster that is neither
    // filler nor another file is unexplained.
    assert!(!check(&join, Validity::Verified, last));
    assert!(!check(&stitch(3, 2), Validity::Structural, last));
    // Bytes that are no movie anchor nothing.
    assert!(!accepts(
        FileType::Mp4,
        Validity::Structural,
        &[0xAB; 4096],
        100
    ));
}

#[test]
fn d152_only_the_types_that_cannot_tell_a_splice_look_for_another_file() {
    for kind in FileType::all() {
        let expected = matches!(kind, FileType::Sqlite | FileType::Mp4);
        assert_eq!(
            gap_signal(kind) == GapSignal::FillerOrHeader,
            expected,
            "{kind:?}"
        );
    }
}

/// A footer of the types added by D-152 belongs to the chunk it starts in, even
/// when the record runs past the end of it, and to no other chunk.
#[test]
fn d152_a_footer_that_starts_in_a_chunk_is_found_once() {
    let chunk = 1024 * 1024usize;
    let mut data = vec![0x41u8; 3 * chunk];
    let record = eocd(b"x");
    // Across the first boundary, in the middle of the second chunk, and at the
    // very start of the third.
    let starts = [chunk - 2, chunk + 4096, 2 * chunk];
    for at in starts {
        data[at..at + record.len()].copy_from_slice(&record);
    }
    let len = data.len() as u64;
    let source = Mem(data);
    let budget = MemoryBudget::new(64 * 1024 * 1024);
    let ends: Vec<u64> = starts
        .iter()
        .map(|&at| (at + record.len()) as u64)
        .collect();
    let mut footers = FooterWindow::new(&ScanOptions::default());
    let mut search = |reach: u64| {
        let request = FooterRequest {
            kind: FileType::Docx,
            from: 0,
            reach,
            extent_end: len,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        footers
            .search(&source, &budget, &Stop::never(), &request)
            .to_vec()
    };
    // A footer that would end past the reach of the head is of no use to it.
    let window = (chunk + 4096 + 10) as u64;
    assert_eq!(search(window), ends[..1]);
    assert_eq!(search(len), ends);
}

/// The D-152 fuzz entry for the footer search and declared lengths runs on
/// whole fixtures, cut ones and noisy ones without panicking.
#[test]
fn d152_footer_fuzz_entry_never_panics() {
    for name in [
        "d142_deflate.zip",
        "d142_rar4.rar",
        "d142_rar5.rar",
        "d142_h264.mp4",
        "d152_btree.sqlite",
    ] {
        let data = fixture(name);
        crate::scan::fuzz_fragment_footers(&data);
        for cut in (1..data.len()).step_by(data.len().div_ceil(8).max(1)) {
            crate::scan::fuzz_fragment_footers(&data[..cut]);
            crate::scan::fuzz_fragment_footers(&data[cut..]);
        }
        let mut noisy = data;
        for (i, byte) in noisy.iter_mut().enumerate().step_by(13) {
            *byte ^= i as u8;
        }
        crate::scan::fuzz_fragment_footers(&noisy);
    }
}
