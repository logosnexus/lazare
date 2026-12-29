//! H-27: the opt-in free-space stream skips allocated islands and reports
//! physical provenance. The default scan path is unchanged.

mod common;

use common::fat32_volume_sectors_spc;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

const CLUSTER: usize = 4096;

fn corpus(relative: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("bench/corpus")
        .join(relative);
    fs::read(&path).unwrap_or_else(|e| panic!("missing corpus fixture {}: {e}", path.display()))
}

fn sha256(data: &[u8]) -> String {
    lazare::util::sha256_hex(data)
}

/// FAT32 volume with `payload` split around a four-cluster island at cluster 4.
/// When `allocated_island` is true the island FAT entries are marked allocated,
/// so the free-space stream must skip them; otherwise it is free data from a
/// second deleted file and the stream must not produce a false verified file.
fn image_with_island(payload: &[u8], island: &[u8], allocated_island: bool) -> Vec<u8> {
    let mut image = fat32_volume_sectors_spc(2048, 8);
    let data_start = 19 * 512;
    let first = data_start + CLUSTER;
    let island_offset = data_start + 2 * CLUSTER;
    let second = data_start + 6 * CLUSTER;
    assert!(payload.len() > CLUSTER);
    image[first..first + CLUSTER].copy_from_slice(&payload[..CLUSTER]);
    image[island_offset..island_offset + 4 * CLUSTER].copy_from_slice(&island[..4 * CLUSTER]);
    image[second..second + payload.len() - CLUSTER].copy_from_slice(&payload[CLUSTER..]);
    if allocated_island {
        let fat = 512;
        for cluster in 4..8u32 {
            let entry = fat + cluster as usize * 4;
            image[entry..entry + 4].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        }
    }
    image
}

struct Scan {
    report: Value,
    files: Vec<Vec<u8>>,
}

fn scan(image: &[u8], dir: &Path, free_stream: bool) -> Scan {
    let img_path = dir.join("image.img");
    let out = dir.join("out");
    let json = dir.join("report.json");
    fs::write(&img_path, image).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lazare"));
    cmd.args([
        "scan",
        img_path.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
        "--quiet",
        "--json-report",
        json.to_str().unwrap(),
        "--mode",
        "unallocated",
        "--types",
        "jpeg",
        "--validate",
        "decode",
        "--min-size",
        "1",
    ]);
    if free_stream {
        cmd.arg("--recover=free-stream");
    }
    let status = cmd.status().unwrap();
    assert!(status.success(), "scan failed: {status}");
    let report: Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    let mut files = Vec::new();
    for entry in fs::read_dir(&out).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            files.push(fs::read(path).unwrap());
        }
    }
    Scan { report, files }
}

fn free_stream_files(report: &Value) -> Vec<&Value> {
    report["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|file| file["source"] == "free-stream")
        .collect()
}

#[test]
fn live_island_is_skipped_and_exact_file_has_physical_fragments() {
    let dir = tempfile::tempdir().unwrap();
    let original = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    let island = corpus("jpeg/jpeg_04_grayscale_512x512.jpg");
    let image = image_with_island(&original, &island, true);
    let scan = scan(&image, dir.path(), true);

    assert_eq!(scan.report["options"]["free_stream"], true);
    let recovered = free_stream_files(&scan.report);
    assert_eq!(recovered.len(), 1, "report: {}", scan.report);
    let file = recovered[0];
    assert_eq!(file["sha256"], sha256(&original));
    assert_eq!(file["validity"], "verified");
    assert!(scan
        .files
        .iter()
        .any(|bytes| sha256(bytes) == sha256(&original)));

    let free_extents = scan.report["filesystem"]["free_extents"]
        .as_array()
        .expect("filesystem free extents are reported");
    for fragment in file["fragments"].as_array().unwrap() {
        let offset = fragment["offset"].as_u64().unwrap();
        let len = fragment["len"].as_u64().unwrap();
        assert!(free_extents.iter().any(|extent| {
            let start = extent["offset"].as_u64().unwrap();
            let extent_len = extent["len"].as_u64().unwrap();
            offset >= start && offset + len <= start + extent_len
        }));
    }
}

#[test]
fn dead_island_does_not_produce_a_false_verified_file() {
    let dir = tempfile::tempdir().unwrap();
    let original = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    let island = corpus("jpeg/jpeg_02_large_1280x960.jpg");
    let image = image_with_island(&original, &island, false);
    let scan = scan(&image, dir.path(), true);
    let expected = sha256(&original);
    assert!(
        !scan.files.iter().any(|bytes| sha256(bytes) == expected),
        "free stream invented a verified file from a dead island"
    );
}

#[test]
fn default_scan_unchanged_without_the_flag() {
    let dir = tempfile::tempdir().unwrap();
    let original = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    let island = corpus("jpeg/jpeg_04_grayscale_512x512.jpg");
    let image = image_with_island(&original, &island, true);
    let scan = scan(&image, dir.path(), false);
    assert!(scan.report["options"].get("free_stream").is_none());
    assert!(free_stream_files(&scan.report).is_empty());
}

/// D-167: the free stream re-reads free clusters the volume pass already
/// scanned; `bytes_scanned` counts image bytes once, with or without it.
#[test]
fn d167_free_stream_does_not_count_image_bytes_twice() {
    let original = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    let island = corpus("jpeg/jpeg_04_grayscale_512x512.jpg");
    let image = image_with_island(&original, &island, true);
    let plain_dir = tempfile::tempdir().unwrap();
    let stream_dir = tempfile::tempdir().unwrap();
    let plain = scan(&image, plain_dir.path(), false);
    let stream = scan(&image, stream_dir.path(), true);
    assert_eq!(free_stream_files(&stream.report).len(), 1);
    let scanned = stream.report["bytes_scanned"].as_u64().unwrap();
    assert_eq!(scanned, plain.report["bytes_scanned"].as_u64().unwrap());
    assert!(scanned <= stream.report["image_size"].as_u64().unwrap());
}

/// D-160: run a free-stream scan with extra arguments, `TMPDIR` pointed at
/// `tmp`, and return the exit code, the report and the output directory.
fn scan_free_stream(
    image: &[u8],
    dir: &Path,
    extra: &[&str],
    tmp: &Path,
) -> (i32, Value, std::path::PathBuf) {
    scan_free_stream_with(image, dir, extra, tmp, &[])
}

/// [`scan_free_stream`] with more environment variables.
fn scan_free_stream_with(
    image: &[u8],
    dir: &Path,
    extra: &[&str],
    tmp: &Path,
    envs: &[(&str, &str)],
) -> (i32, Value, std::path::PathBuf) {
    let img_path = dir.join("image.img");
    let out = dir.join("out");
    let json = dir.join("report.json");
    fs::write(&img_path, image).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_lazare"))
        .args([
            "scan",
            img_path.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--quiet",
            "--json-report",
            json.to_str().unwrap(),
            "--mode",
            "unallocated",
            "--types",
            "jpeg",
            "--validate",
            "decode",
            "--min-size",
            "1",
            "--recover=free-stream",
        ])
        .args(extra)
        .env("TMPDIR", tmp)
        .env("TMP", tmp)
        .env("TEMP", tmp)
        .envs(envs.iter().copied())
        .status()
        .unwrap();
    let report: Value = match fs::read(&json) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(_) => panic!("scan exited with {status} and wrote no report"),
    };
    (status.code().unwrap_or(-1), report, out)
}

fn warning_codes(report: &Value) -> Vec<String> {
    report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|warning| warning["code"].as_str().unwrap().to_string())
        .collect()
}

fn carved_bytes(out: &Path) -> u64 {
    fs::read_dir(out)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.file_name().unwrap() != "SHA256SUMS")
        .map(|path| fs::metadata(path).unwrap().len())
        .sum()
}

fn island_image() -> (Vec<u8>, Vec<u8>) {
    let original = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    let island = corpus("jpeg/jpeg_04_grayscale_512x512.jpg");
    let image = image_with_island(&original, &island, true);
    (image, original)
}

#[test]
fn d160_manifest_lists_free_stream_results() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (image, original) = island_image();
    let (code, report, out) = scan_free_stream(&image, dir.path(), &["--manifest"], tmp.path());
    assert_eq!(code, 0, "report: {report}");
    assert_eq!(free_stream_files(&report).len(), 1, "report: {report}");
    let manifest = fs::read_to_string(out.join("SHA256SUMS")).unwrap();
    let listed: Vec<(&str, &str)> = manifest
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.split_once("  ").expect("sha256sum line"))
        .collect();
    let files = report["files"].as_array().unwrap();
    assert_eq!(listed.len(), files.len(), "manifest: {manifest}");
    for file in files {
        let path = file["path"].as_str().unwrap();
        let entry = listed
            .iter()
            .find(|(_, name)| *name == path)
            .unwrap_or_else(|| panic!("{path} missing from SHA256SUMS:\n{manifest}"));
        assert_eq!(entry.0, sha256(&fs::read(out.join(path)).unwrap()));
    }
    assert!(listed.iter().any(|(hash, _)| *hash == sha256(&original)));
}

#[test]
fn d160_free_stream_stays_within_max_output() {
    let (image, _) = island_image();
    let dir = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (code, report, out) = scan_free_stream(&image, dir.path(), &[], tmp.path());
    assert_eq!(code, 0, "report: {report}");
    let total = carved_bytes(&out);
    let added = free_stream_files(&report)[0]["size"].as_u64().unwrap();
    assert!(added > 1 && added <= total);

    // A limit one byte short of the unlimited run leaves no room for the
    // free-stream result: it must not be written, and the run says so.
    let cap = total - 1;
    let dir = tempfile::tempdir().unwrap();
    let cap_arg = cap.to_string();
    let (code, report, out) =
        scan_free_stream(&image, dir.path(), &["--max-output", &cap_arg], tmp.path());
    assert_eq!(code, 3, "report: {report}");
    assert!(carved_bytes(&out) <= cap, "wrote past --max-output {cap}");
    assert_eq!(
        report["stats"]["bytes_written"].as_u64().unwrap(),
        carved_bytes(&out)
    );
    assert!(warning_codes(&report)
        .iter()
        .any(|code| code == "OUTPUT_LIMIT"));
}

#[test]
fn d160_scratch_files_stay_inside_the_output_directory() {
    let (image, _) = island_image();
    let dir = tempfile::tempdir().unwrap();
    // The scratch directory is removed when the pass ends, so an empty system
    // temp directory afterwards proves nothing; one that does not exist does:
    // the pass fails if it tries to put anything there.
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("no-such-temp-dir");
    let (code, report, out) = scan_free_stream(&image, dir.path(), &[], &missing);
    assert_eq!(code, 0, "report: {report}");
    assert_eq!(free_stream_files(&report).len(), 1, "report: {report}");
    assert!(!missing.exists());
    let leftovers: Vec<_> = fs::read_dir(&out)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "scratch left in -o: {leftovers:?}");
}

#[test]
fn d160_nested_pass_does_not_report_volume_stages_as_skipped() {
    let (image, _) = island_image();
    let dir = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (code, report, _) = scan_free_stream(
        &image,
        dir.path(),
        &["--recover=fragments,images,index"],
        tmp.path(),
    );
    assert_eq!(code, 0, "report: {report}");
    let codes = warning_codes(&report);
    for skipped in ["FRAGMENT_RECOVERY_SKIPPED", "INDEX_REASSEMBLY_SKIPPED"] {
        assert!(
            !codes.iter().any(|code| code == skipped),
            "{skipped} in {codes:?}"
        );
    }
}

fn paths(report: &Value) -> Vec<&str> {
    let files = report["files"].as_array().unwrap().iter();
    files.map(|file| file["path"].as_str().unwrap()).collect()
}

/// D-805: a free-space file that cannot be put in place ends that pass; the
/// files of the scan are still reported.
#[test]
fn d805_a_free_stream_file_that_cannot_be_moved_keeps_the_report() {
    let (image, _) = island_image();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (_, whole, _) = scan_free_stream(&image, dir.path(), &[], tmp.path());
    let names = paths(&whole);
    let found = free_stream_files(&whole)[0]["path"].as_str().unwrap();
    assert!(names.len() > 1, "{whole}");

    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("out").join(found)).unwrap();
    let args = ["--force", "--manifest"];
    let (code, report, out) = scan_free_stream(&image, dir.path(), &args, tmp.path());
    assert_eq!(code, 3, "{report}");
    let codes = warning_codes(&report);
    assert!(
        codes.iter().any(|code| code == "OUTPUT_WRITE_FAILED"),
        "{codes:?}"
    );
    let left: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| *name != found)
        .collect();
    assert_eq!(paths(&report), left);
    let manifest = fs::read_to_string(out.join("SHA256SUMS")).unwrap();
    assert!(left.iter().all(|name| manifest.contains(name)));
    assert!(!manifest.contains(found), "{manifest}");
}

/// D-805: an error in the free-space pass exits 1 and the report still lists
/// the files of the scan.
#[cfg(feature = "test-hooks")]
#[test]
fn d805_an_error_in_the_free_stream_pass_keeps_the_report() {
    let (image, _) = island_image();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    // The picture is at byte 0 of the stream. In the image itself that is the
    // boot sector, so only the free-space pass fails.
    let env = [("LAZARE_TEST_FAIL_AT_OFFSET", "0")];
    let (code, report, out) = scan_free_stream_with(&image, dir.path(), &[], tmp.path(), &env);
    assert_eq!(code, 1, "{report}");
    let codes = warning_codes(&report);
    let failed = codes.iter().filter(|code| *code == "SCAN_FAILED").count();
    assert_eq!(failed, 1, "{codes:?}");
    assert!(!paths(&report).is_empty(), "{report}");
    assert!(free_stream_files(&report).is_empty(), "{report}");
    let mut names: Vec<_> = fs::read_dir(&out)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, paths(&report));
}

#[test]
fn d255_a_post_pass_without_a_volume_is_refused_before_output() {
    // A raw image with no file system: neither free-stream nor metadata has a
    // volume to work on, so the run must fail before it creates `-o` or a report.
    for recover in ["--recover=free-stream", "--recover=metadata"] {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("blank.img");
        fs::write(&img, vec![0u8; 1 << 20]).unwrap();
        let out = dir.path().join("out");
        let json = dir.path().join("report.json");
        let status = Command::new(env!("CARGO_BIN_EXE_lazare"))
            .args([
                "scan",
                img.to_str().unwrap(),
                "-o",
                out.to_str().unwrap(),
                "--quiet",
                "--json-report",
                json.to_str().unwrap(),
                recover,
            ])
            .status()
            .unwrap();
        assert!(!status.success(), "{recover}: {status}");
        assert!(!out.exists(), "{recover}: -o was created");
        assert!(!json.exists(), "{recover}: a report was written");
    }
}

/// D-806: a config file serves every image of a case. A pass it asks for that
/// cannot run on this image is left out with a warning, and the scan goes on;
/// typed on the command line, it is still refused.
#[test]
fn d806_a_pass_from_the_config_file_that_cannot_run_is_left_out() {
    let picture = corpus("jpeg/jpeg_04_grayscale_512x512.jpg");
    for (method, code) in [
        ("metadata", "METADATA_SKIPPED"),
        ("ntfs-history", "METADATA_SKIPPED"),
        ("orphans", "METADATA_SKIPPED"),
        ("free-stream", "FREE_STREAM_SKIPPED"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
        let (img, config) = (path("card.img"), path("case.toml"));
        fs::write(&img, &picture).unwrap();
        fs::write(&config, format!("[scan]\nrecover = [\"{method}\"]\n")).unwrap();
        let run = |out: &str, json: &str, extra: &[&str]| {
            let mut scan = Command::new(env!("CARGO_BIN_EXE_lazare"));
            scan.args(["scan", &img, "--config", &config, "-o", out, "--quiet"]);
            scan.args(["--json-report", json]).args(extra);
            scan.output().unwrap()
        };

        let (out, json) = (path("out"), path("report.json"));
        let done = run(&out, &json, &[]);
        assert_eq!(done.status.code(), Some(3), "{method}: {done:?}");
        let report: Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
        let warnings = report["warnings"].as_array().unwrap().iter();
        let skipped: Vec<_> = warnings.filter(|w| w["code"] == code).collect();
        assert_eq!(skipped.len(), 1, "{method}: {report}");
        let message = skipped[0]["message"].as_str().unwrap();
        assert!(
            message.contains(&format!("--recover {method} ")),
            "{message}"
        );
        assert!(!paths(&report).is_empty(), "{method}: {report}");

        let (out, json) = (path("typed-out"), path("typed.json"));
        let typed = run(&out, &json, &[&format!("--recover={method}")]);
        assert_eq!(typed.status.code(), Some(1), "{method}: {typed:?}");
        let stderr = String::from_utf8_lossy(&typed.stderr);
        assert!(
            stderr.contains(&format!("--recover {method} requires")),
            "{stderr}"
        );
        assert!(!Path::new(&out).exists(), "{method}: -o was created");
        assert!(!Path::new(&json).exists(), "{method}: a report was written");
    }
}

/// An MBR disk with two FAT32 volumes, each with one deleted picture split
/// around a file that is still there.
fn two_volume_image() -> (Vec<u8>, [Vec<u8>; 2]) {
    let pictures = [
        corpus("jpeg/jpeg_01_baseline_640x480.jpg"),
        corpus("jpeg/jpeg_02_large_1280x960.jpg"),
    ];
    let island = corpus("jpeg/jpeg_04_grayscale_512x512.jpg");
    let volumes = pictures
        .each_ref()
        .map(|picture| image_with_island(picture, &island, true));
    let second = 2048 + (volumes[0].len() / 512) as u64;
    let image = common::mbr_image(&[(2048, 0x0C, &volumes[0]), (second, 0x0C, &volumes[1])]);
    (image, pictures)
}

fn note<'a>(report: &'a Value, code: &str) -> Vec<&'a str> {
    let warnings = report["warnings"].as_array().unwrap().iter();
    warnings
        .filter(|warning| warning["code"] == code)
        .map(|warning| warning["message"].as_str().unwrap())
        .collect()
}

/// D-833: every selected volume is read as a stream of its own.
#[test]
fn d833_the_pass_reads_every_selected_volume() {
    let (image, pictures) = two_volume_image();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (code, report, out) = scan_free_stream(&image, dir.path(), &["--manifest"], tmp.path());
    assert_eq!(code, 0, "{report}");
    let found = free_stream_files(&report);
    let hashes: Vec<_> = found.iter().map(|file| file["sha256"].clone()).collect();
    assert_eq!(hashes, pictures.each_ref().map(|p| Value::from(sha256(p))));
    for (file, folder) in found.iter().zip(["part1/", "part2/"]) {
        let path = file["path"].as_str().unwrap();
        assert!(path.starts_with(folder), "{path}");
        assert_eq!(file["sha256"], sha256(&fs::read(out.join(path)).unwrap()));
    }

    let volumes = report["volumes"].as_array().unwrap();
    for (index, file) in found.iter().enumerate() {
        assert_eq!(file["partition_index"], volumes[index]["partition_index"]);
        let start = volumes[index]["offset"].as_u64().unwrap();
        let end = start + volumes[index]["length"].as_u64().unwrap();
        let pieces = file["fragments"].as_array().unwrap();
        assert_eq!(pieces.len(), 2, "{file}");
        for piece in pieces {
            let offset = piece["offset"].as_u64().unwrap();
            assert!(offset >= start && offset + piece["len"].as_u64().unwrap() <= end);
        }
    }
    let notes = note(&report, "FREE_STREAM");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("over 2 volumes added 2 file(s)"),
        "{notes:?}"
    );
    let manifest = fs::read_to_string(out.join("SHA256SUMS")).unwrap();
    assert!(paths(&report).iter().all(|name| manifest.contains(name)));

    let dir = tempfile::tempdir().unwrap();
    let (code, report, _) = scan_free_stream(&image, dir.path(), &["--partition=2"], tmp.path());
    assert_eq!(code, 3, "the other volume was not scanned: {report}");
    let found = free_stream_files(&report);
    assert_eq!(found.len(), 1, "{report}");
    assert_eq!(found[0]["sha256"], sha256(&pictures[1]));
    let notes = note(&report, "FREE_STREAM");
    assert!(notes[0].contains("pass added 1 file(s)"), "{notes:?}");
}

/// D-833: the volumes share `--max-output`, and the run names those it could
/// not read.
#[test]
fn d833_the_volumes_share_the_output_limit() {
    let (image, _) = two_volume_image();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (_, report, _) = scan_free_stream(&image, dir.path(), &[], tmp.path());
    let last = free_stream_files(&report)[1]["size"].as_u64().unwrap();
    let cap = report["stats"]["bytes_written"].as_u64().unwrap() - last;

    let dir = tempfile::tempdir().unwrap();
    let limit = format!("--max-output={cap}");
    let (code, report, _) = scan_free_stream(&image, dir.path(), &[&limit], tmp.path());
    assert_eq!(code, 3, "{report}");
    assert_eq!(free_stream_files(&report).len(), 1, "{report}");
    assert_eq!(report["stats"]["bytes_written"], cap);
    let limits = note(&report, "OUTPUT_LIMIT");
    assert_eq!(limits.len(), 1, "{limits:?}");
    assert!(
        limits[0].contains("not run on 1 of 2 volumes"),
        "{limits:?}"
    );
}

/// D-833: the stream has offsets of its own. A warning of the scan over it
/// gives the place in the image, and says so where its text cannot.
#[test]
fn d833_a_warning_of_the_stream_names_the_place_in_the_image() {
    let mut picture = corpus("jpeg/jpeg_01_baseline_640x480.jpg");
    picture.truncate(picture.len() - 2); // without its end marker
    let island = corpus("jpeg/jpeg_04_grayscale_512x512.jpg");
    let image = image_with_island(&picture, &island, true);
    let tmp = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let limit = "--max-truncated-size=1K";
    let (code, report, _) = scan_free_stream(&image, dir.path(), &[limit], tmp.path());
    assert_eq!(code, 3, "{report}");
    let warnings = report["warnings"].as_array().unwrap().iter();
    let cut: Vec<_> = warnings
        .filter(|warning| warning["code"] == "TRUNCATED_TOO_LARGE")
        .collect();
    assert_eq!(cut.len(), 2, "one of the scan, one of the stream: {report}");
    assert_eq!(cut[0]["offset"], cut[1]["offset"], "{cut:?}");
    let text = cut[1]["message"].as_str().unwrap();
    let start = "in the free-space stream, whose offsets count free bytes only: ";
    assert!(text.starts_with(start), "{text}");
}
