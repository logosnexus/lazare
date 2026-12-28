//! H-09: deterministic work limits and the wall-clock safety net must produce
//! coded warnings, a partial report and `nondeterministic_stop` only for time.

mod common;

use common::{scan_options, MemSource, JPEG_1X1};
use lazare::io::ImageSource;
use lazare::scan::{run_scan, ScanContext, ScanInput, ScanMode, ScanReport};
use lazare::signatures::{FileType, ValidationMode, Validity};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn run_raw(image: Vec<u8>, opts: &lazare::scan::ScanOptions) -> anyhow::Result<ScanReport> {
    let source = MemSource::new(image);
    let dir = tempfile::tempdir()?;
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &source,
        image: "work-budgets.img",
        image_identity: None,
        image_len: source.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    run_scan(&input, opts, &ScanContext::default())
}

fn assert_code(report: &ScanReport, code: &str) {
    assert!(
        report
            .warnings
            .iter()
            .any(|w| { w.code == code && w.incomplete() }),
        "expected incomplete warning {code}, got {:?}",
        report.warnings
    );
}

#[test]
fn candidate_limit_keeps_a_deterministic_prefix() {
    let mut image = JPEG_1X1.to_vec();
    image.extend_from_slice(&[0u8; 512]);
    image.extend_from_slice(JPEG_1X1);
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_candidates = 1;
    opts.threads = 1;

    let report = run_raw(image, &opts).unwrap();
    assert_code(&report, "CANDIDATE_LIMIT");
    assert_eq!(
        report.files.len(),
        1,
        "only the in-quota candidate is written"
    );
    assert!(!report.nondeterministic_stop);
}

#[test]
fn work_limit_skips_an_oversized_candidate() {
    let mut image = JPEG_1X1[..2].to_vec();
    image.extend_from_slice(&[0xff, 0xfe]);
    image.extend_from_slice(&4100u16.to_be_bytes());
    image.extend_from_slice(&vec![b'C'; 4098]);
    image.extend_from_slice(&JPEG_1X1[2..]);

    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_work_per_candidate = 1024;

    let report = run_raw(image, &opts).unwrap();
    assert_code(&report, "WORK_LIMIT");
    assert!(report.files.is_empty());
    assert!(!report.nondeterministic_stop);
}

#[test]
fn output_limit_stops_after_the_last_file_that_fits() {
    let mut image = JPEG_1X1.to_vec();
    image.extend_from_slice(&[0u8; 512]);
    image.extend_from_slice(JPEG_1X1);
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_output = JPEG_1X1.len() as u64;
    opts.threads = 1;

    let report = run_raw(image, &opts).unwrap();
    assert_code(&report, "OUTPUT_LIMIT");
    assert_eq!(report.files.len(), 1, "only the file that fits is written");
    assert_eq!(report.stats.bytes_written, JPEG_1X1.len() as u64);
    assert!(!report.nondeterministic_stop);
}

/// L6/H-45: pin the number of candidates reported as skipped once the
/// `--max-output` limit is reached. The existing test above pins the file
/// count and the coded warning; this one pins `skipped_output` itself.
#[test]
fn output_limit_reports_the_skipped_candidate_count() {
    let mut image = JPEG_1X1.to_vec();
    for _ in 0..2 {
        image.extend_from_slice(&[0u8; 512]);
        image.extend_from_slice(JPEG_1X1);
    }
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.max_output = JPEG_1X1.len() as u64;
    opts.threads = 1;

    let report = run_raw(image, &opts).unwrap();
    assert_code(&report, "OUTPUT_LIMIT");
    assert_eq!(report.files.len(), 1, "only the file that fits is written");
    let warning = report
        .warnings
        .iter()
        .find(|warning| warning.code == "OUTPUT_LIMIT")
        .expect("OUTPUT_LIMIT warning");
    assert!(
        warning.message.contains("2 candidate(s) were not written"),
        "skipped candidate count changed: {}",
        warning.message
    );
}

/// D-802: complete files are written before truncated ones. A cut archive in
/// front of two photos used to take all of `--max-output`, and the photos
/// were not written. A file keeps the name it has without the limit.
#[test]
fn d802_complete_files_are_written_before_truncated_ones() {
    let mut image = streamed_zip(3, 20_000);
    image.truncate(50_000);
    for _ in 0..2 {
        image.extend_from_slice(&[0u8; 4096]);
        image.extend_from_slice(JPEG_1X1);
    }
    let mut opts = scan_options(vec![FileType::Zip, FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;

    let all = run_raw(image.clone(), &opts).unwrap();
    let names: Vec<&str> = all.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(names[0].starts_with("00001_zip"), "{names:?}");

    let photos = 2 * JPEG_1X1.len() as u64;
    opts.max_output = all.files[0].size;
    let report = run_raw(image.clone(), &opts).unwrap();
    let kept: Vec<&str> = report.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(kept, names[1..]);
    assert_eq!(report.stats.bytes_written, photos);
    let limit = |report: &ScanReport| {
        let mut found = report.warnings.iter().filter(|w| w.code == "OUTPUT_LIMIT");
        found.next().expect("OUTPUT_LIMIT warning").message.clone()
    };
    let message = limit(&report);
    assert!(
        message.contains("1 candidate(s) were not written, 0 of them complete"),
        "{message}"
    );

    // No room for the second photo: nothing after it is written either.
    opts.max_output = photos - 1;
    let report = run_raw(image, &opts).unwrap();
    let kept: Vec<&str> = report.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(kept, names[1..2]);
    let message = limit(&report);
    assert!(
        message.contains("2 candidate(s) were not written, 1 of them complete"),
        "{message}"
    );
}

#[test]
fn wall_clock_budget_flags_partial_results_as_nondeterministic() {
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.time_budget = Duration::from_nanos(1);

    let report = run_raw(JPEG_1X1.to_vec(), &opts).unwrap();
    assert_code(&report, "TIME_LIMIT");
    assert!(report.nondeterministic_stop);
    assert!(report.files.is_empty());
}

/// A source that sleeps on every read so the wall-clock budget expires after
/// some work has started but before a chunk finishes.
struct SlowSource {
    len: u64,
}

impl ImageSource for SlowSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        std::thread::sleep(Duration::from_millis(25));
        if offset >= self.len {
            return Ok(0);
        }
        let n = buf
            .len()
            .min((self.len - offset).min(usize::MAX as u64) as usize);
        buf[..n].fill(0);
        Ok(n)
    }
}

#[test]
fn time_budget_reports_only_finished_scan_bytes() {
    let source = SlowSource {
        len: 8 * 1024 * 1024,
    };
    let dir = tempfile::tempdir().unwrap();
    let regions = Arc::new(Mutex::new(Vec::new()));
    let input = ScanInput {
        source: &source,
        image: "slow.img",
        image_identity: None,
        image_len: source.len(),
        volumes: &[],
        extra_extents: &[],
        out_dir: dir.path(),
        unreadable_regions: &regions,
        skip_unreadable: false,
        interrupt: None,
    };
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.chunk_size = 64 * 1024;
    // D-824: the clock starts before the scan is set up. On a busy machine the
    // setup alone can take longer than 50 ms, and then nothing is read. One
    // second leaves room for it. 128 chunks of at least 25 ms each need 3.2 s,
    // so the scan still stops well short of full coverage.
    opts.time_budget = Duration::from_secs(1);
    opts.threads = 1;
    let report = run_scan(&input, &opts, &ScanContext::default()).unwrap();
    assert_code(&report, "TIME_LIMIT");
    assert!(report.nondeterministic_stop);
    assert!(!report.interrupted);
    assert!(
        report.bytes_scanned < source.len(),
        "time-budget stop claimed full coverage: {} of {}",
        report.bytes_scanned,
        source.len()
    );
    assert!(
        report.bytes_scanned > 0,
        "time-budget stop reported no scanned bytes"
    );
    // duration_ms truncates the elapsed time to whole milliseconds, so the
    // exact rate lies between scanned/(duration+1) and scanned/duration.
    let ms = report.duration_ms.max(1) as f64 / 1000.0;
    let lo = report.bytes_scanned as f64 / (ms + 0.001) / (1024.0 * 1024.0);
    let hi = report.bytes_scanned as f64 / ms / (1024.0 * 1024.0);
    assert!(
        report.throughput_mib_s >= lo - 1.0 && report.throughput_mib_s <= hi + 1.0,
        "throughput {} does not match {} bytes / {} ms",
        report.throughput_mib_s,
        report.bytes_scanned,
        report.duration_ms
    );
}

#[test]
fn completed_scan_keeps_full_coverage() {
    let mut image = JPEG_1X1.to_vec();
    image.resize(512 * 1024, 0);
    let mut opts = scan_options(vec![FileType::Jpeg], ScanMode::Raw);
    opts.min_size = 1;
    opts.time_budget = Duration::from_secs(5);
    let report = run_raw(image.clone(), &opts).unwrap();
    assert!(!report.nondeterministic_stop);
    assert_eq!(report.bytes_scanned, image.len() as u64);
}

/// A valid RGB PNG of `width` x `height` whose rows are pseudo-random bytes
/// stored without compression, so the file is as large as its pixels.
fn incompressible_png(width: u32, height: u32) -> Vec<u8> {
    use std::io::Write;
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let row = 1 + 3 * width as usize;
    let mut raw = vec![0u8; row * height as usize];
    for (index, byte) in raw.iter_mut().enumerate() {
        if index % row == 0 {
            continue; // filter type 0
        }
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = (state >> 24) as u8;
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
    encoder.write_all(&raw).unwrap();
    let idat = encoder.finish().unwrap();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    out.extend_from_slice(&common::chunk(b"IHDR", &ihdr));
    out.extend_from_slice(&common::chunk(b"IDAT", &idat));
    out.extend_from_slice(&common::chunk(b"IEND", b""));
    out
}

/// D-497: a valid PNG of 48 MiB, well under the default `--max-size` of
/// 64 MiB, is carved with the default `--max-work-per-candidate`. The fixed
/// 256 MiB default refused it: analysis, deep validation and the inflated
/// pixels cost about five times the file.
#[test]
fn d497_large_png_under_the_default_max_size_fits_the_default_work_limit() {
    let png = incompressible_png(2048, 8192);
    assert!(png.len() > 47 << 20 && png.len() < 64 << 20);
    let mut image = vec![0u8; 4096];
    image.extend_from_slice(&png);
    image.extend_from_slice(&[0u8; 4096]);
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("big.img");
    let out = dir.path().join("out");
    let json = dir.path().join("report.json");
    std::fs::write(&img, &image).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_lazare"))
        .arg("scan")
        .arg(&img)
        .arg("-o")
        .arg(&out)
        .args(["--quiet", "--types", "png", "--mode", "raw", "--no-fs"])
        .arg("--json-report")
        .arg(&json)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{report}");
    assert_eq!(files[0]["size"], png.len() as u64);
    assert_eq!(
        report["options"]["max_work_per_candidate"],
        lazare::scan::default_max_work_per_candidate(64 << 20)
    );
}

/// A ZIP written to a stream: every entry has bit 3 set, no sizes in its
/// local header, and a data descriptor after its data.
fn streamed_zip(entries: usize, body_len: usize) -> Vec<u8> {
    use std::io::Write;
    let mut out = Vec::new();
    let mut central = Vec::new();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for index in 0..entries {
        let body: Vec<u8> = (0..body_len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&body).unwrap();
        let packed = encoder.finish().unwrap();
        let name = format!("d/{index:05}.bin");
        let offset = u32::try_from(out.len()).unwrap();
        let sizes = [
            crc32fast::hash(&body),
            u32::try_from(packed.len()).unwrap(),
            u32::try_from(body.len()).unwrap(),
        ];
        // Version 2.0, bit 3, deflate, then time and date.
        let shared = [20u16, 8, 8, 0, 0x21];
        out.extend_from_slice(b"PK\x03\x04");
        shared
            .iter()
            .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
        out.extend_from_slice(&[0u8; 12]);
        out.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&[0u8; 2]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&packed);
        out.extend_from_slice(b"PK\x07\x08");
        sizes
            .iter()
            .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes());
        shared
            .iter()
            .for_each(|v| central.extend_from_slice(&v.to_le_bytes()));
        sizes
            .iter()
            .for_each(|v| central.extend_from_slice(&v.to_le_bytes()));
        central.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        central.extend_from_slice(&[0u8; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let directory = u32::try_from(out.len()).unwrap();
    let count = u16::try_from(entries).unwrap().to_le_bytes();
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&count);
    out.extend_from_slice(&count);
    out.extend_from_slice(&u32::try_from(central.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&directory.to_le_bytes());
    out.extend_from_slice(&[0u8; 2]);
    out
}

/// D-792: finding an entry's data descriptor costs the bytes searched, not
/// the whole rest of the buffer. An intact archive of 1,000 streamed entries
/// (1.6 MB) used to pass 512 MiB of work and was not written.
#[test]
fn d792_a_zip_of_many_streamed_entries_fits_the_default_work_limit() {
    let zip = streamed_zip(1000, 1500);
    let mut image = vec![0u8; 4096];
    image.extend_from_slice(&zip);
    image.extend_from_slice(&[0u8; 4096]);
    let mut opts = scan_options(vec![FileType::Zip], ScanMode::Raw);
    opts.max_work_per_candidate = lazare::scan::default_max_work_per_candidate(opts.max_size);

    let report = run_raw(image, &opts).unwrap();
    assert!(
        report.warnings.iter().all(|w| w.code != "WORK_LIMIT"),
        "{:?}",
        report.warnings
    );
    assert_eq!(report.files.len(), 1);
    assert_eq!(report.files[0].offset, 4096);
    assert_eq!(report.files[0].size, zip.len() as u64);
    assert_eq!(report.files[0].sha256, lazare::util::sha256_hex(&zip));
}

/// D-792: the search for a descriptor that never comes is still charged: the
/// reads of the growing buffer take 1.6 MB of the 2.5 MB allowed, the search
/// takes the rest. The entry in front is complete, since a file without a
/// complete entry is not carved at all (D-801).
#[test]
fn d792_a_missing_zip_descriptor_is_still_charged() {
    let mut image = streamed_zip(2, 600);
    let second = image.windows(4).rposition(|w| w == b"PK\x03\x04").unwrap();
    image.truncate(second + 300);
    for _ in 0..40_000 {
        // A descriptor signature whose compressed size does not match.
        image.extend_from_slice(b"PK\x07\x08\0\0\0\0\x01\0\0\0\x01\0\0\0");
    }
    let mut opts = scan_options(vec![FileType::Zip], ScanMode::Raw);
    opts.max_work_per_candidate = 2_500_000;

    let report = run_raw(image, &opts).unwrap();
    assert_code(&report, "WORK_LIMIT");
    assert!(report.files.is_empty());
}

/// A PDF of `count` objects: a catalog, an empty page tree and objects with
/// this body, all listed in one classic cross-reference table.
fn pdf_of_objects(count: usize, body: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut table = String::from("0000000000 65535 f \n");
    for number in 1..=count {
        table.push_str(&format!("{:010} 00000 n \n", out.len()));
        let object = match number {
            1 => "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".into(),
            2 => "2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n".into(),
            _ => format!("{number} 0 obj\n{body}"),
        };
        out.extend_from_slice(object.as_bytes());
    }
    let xref = out.len();
    let size = count + 1;
    out.extend_from_slice(
        format!(
            "xref\n0 {size}\n{table}trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    out
}

/// D-815: an object without a stream costs its own length to check, not three
/// searches through the 64 KiB behind it. An intact PDF of a few thousand
/// such objects used to pass 512 MiB of work and was not written.
#[test]
fn d815_a_pdf_of_many_plain_objects_fits_the_default_work_limit() {
    let pdf = pdf_of_objects(5_000, "<< /Type /Annot /Subtype /Link >>\nendobj\n");
    let mut image = vec![0u8; 4096];
    image.extend_from_slice(&pdf);
    image.extend_from_slice(&[0u8; 4096]);
    let mut opts = scan_options(vec![FileType::Pdf], ScanMode::Raw);
    opts.validate = ValidationMode::Decode;
    opts.max_work_per_candidate = lazare::scan::default_max_work_per_candidate(opts.max_size);

    let report = run_raw(image, &opts).unwrap();
    assert!(
        report.warnings.iter().all(|w| w.code != "WORK_LIMIT"),
        "{:?}",
        report.warnings
    );
    assert_eq!(report.files.len(), 1);
    assert_eq!(report.files[0].sha256, lazare::util::sha256_hex(&pdf));
    assert_eq!(report.files[0].validity, Validity::Verified);
}

/// D-815: a search that runs through all of its window is still charged for
/// it. The string that each of these objects opens never ends.
#[test]
fn d815_objects_that_never_end_are_still_charged() {
    let image = pdf_of_objects(2_000, "( ");
    let mut opts = scan_options(vec![FileType::Pdf], ScanMode::Raw);
    opts.validate = ValidationMode::Decode;
    opts.max_work_per_candidate = 32 * 1024 * 1024;

    let report = run_raw(image, &opts).unwrap();
    assert_code(&report, "WORK_LIMIT");
    assert!(report.files.is_empty());
}
