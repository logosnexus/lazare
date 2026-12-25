//! Writing carved files: streamed payloads, atomic publication, `--sync`, the
//! output limit and the manifest.

use super::*;

/// Stream one source range into a file and a live SHA-256 context.
fn stream_range(
    source: &dyn ImageSource,
    writer: &mut dyn Write,
    hasher: &mut sha2::Sha256,
    offset: u64,
    len: u64,
    scratch: &mut [u8],
) -> Result<()> {
    let mut remaining = len;
    let mut at = offset;
    while remaining > 0 {
        let chunk = usize::try_from(remaining.min(scratch.len() as u64)).unwrap_or(scratch.len());
        if chunk == 0 {
            bail!("write buffer is empty");
        }
        let Some(scratch_chunk) = scratch.get_mut(..chunk) else {
            bail!("write buffer is smaller than the requested chunk");
        };
        read_exact_at(source, scratch_chunk, at)
            .with_context(|| format!("cannot re-read carved bytes at offset {at}"))?;
        let written: &[u8] = scratch_chunk;
        writer
            .write_all(written)
            .with_context(|| "cannot stream carved bytes to a temporary file")?;
        hasher.update(written);
        at = at.saturating_add(chunk as u64);
        remaining -= chunk as u64;
    }
    Ok(())
}

struct OutputPaths {
    seq: u64,
    rel_path: String,
    path: PathBuf,
    tmp: PathBuf,
}

fn output_paths(
    idx: usize,
    data: &CarvedData,
    volumes: &[FsInfo],
    multi: bool,
    out_dir: &Path,
) -> OutputPaths {
    let seq = idx as u64 + 1;
    // D-411: a custom carve is named after its definition and extension.
    let (tag, ext) = data.custom.as_ref().map_or_else(
        || (data.candidate.kind.ext(), data.candidate.kind.ext()),
        |custom| (custom.name.as_str(), custom.extension.as_str()),
    );
    let filename = format!("{seq:05}_{tag}_{:016x}.{ext}", data.candidate.offset);
    let rel_path = if multi {
        let part = volumes
            .iter()
            .position(|v| {
                data.candidate.offset >= v.offset
                    && data.candidate.offset < v.offset.saturating_add(v.length)
            })
            .map_or(1, |i| {
                volumes
                    .get(i)
                    .and_then(|volume| volume.partition_index)
                    .unwrap_or(i + 1)
            });
        format!("part{part}/{filename}")
    } else {
        filename
    };
    let path = out_dir.join(&rel_path);
    // H-58: the temporary name is created by `create_private_temp` after the
    // parent exists; nothing predictable is reserved here.
    OutputPaths {
        seq,
        rel_path,
        path,
        tmp: PathBuf::new(),
    }
}

fn stream_file_digest(
    source: &dyn ImageSource,
    mut file: File,
    data: (&CarvedData, Option<&[u8]>),
    scratch: &mut [u8],
    fail_after: Option<u64>,
) -> Result<(String, File)> {
    let mut hasher = sha2::Sha256::new();
    // D-144: the failing writer exists only with `test-hooks`; without it
    // `fail_after` is always `None`.
    #[cfg(feature = "test-hooks")]
    if let Some(limit) = fail_after {
        let mut writer = FailingWriter {
            inner: &mut file,
            remaining: limit,
        };
        stream_payload(source, &mut writer, &mut hasher, data, scratch)?;
        return Ok((hex(&hasher.finalize()), file));
    }
    #[cfg(not(feature = "test-hooks"))]
    let _: Option<u64> = fail_after;
    stream_payload(source, &mut file, &mut hasher, data, scratch)?;
    Ok((hex(&hasher.finalize()), file))
}

/// H-57: the payload writer shared by the normal path and the deterministic
/// write-failure test seam.
fn stream_payload(
    source: &dyn ImageSource,
    file: &mut dyn Write,
    hasher: &mut sha2::Sha256,
    data: (&CarvedData, Option<&[u8]>),
    scratch: &mut [u8],
) -> Result<()> {
    let (data, replacement) = data;
    if let Some(bytes) = replacement {
        file.write_all(bytes)
            .with_context(|| "cannot write cropped repair output")?;
        hasher.update(bytes);
    } else {
        match &data.payload {
            PayloadSpec::Range { offset, len } => {
                stream_range(source, file, hasher, *offset, *len, scratch)?;
            }
            PayloadSpec::Join { fragments } => {
                for fragment in fragments {
                    stream_range(source, file, hasher, fragment.offset, fragment.len, scratch)?;
                }
            }
        }
    }
    if !data.repair_suffix.is_empty() {
        file.write_all(&data.repair_suffix)
            .with_context(|| "cannot append repair suffix")?;
        hasher.update(&data.repair_suffix);
    }
    Ok(())
}

/// H-57: deterministic write-failure injection for the CLI test. It is inert
/// unless both variables are set and the target matches the output path, and
/// it exists only in builds with the `test-hooks` feature (D-143, LZ-11).
#[cfg(not(feature = "test-hooks"))]
#[inline(always)]
fn injected_write_limit(_rel_path: &str) -> Option<u64> {
    None
}

#[cfg(feature = "test-hooks")]
fn injected_write_limit(rel_path: &str) -> Option<u64> {
    let target = std::env::var("LAZARE_TEST_WRITE_FAIL_FILE").ok()?;
    let after = std::env::var("LAZARE_TEST_WRITE_FAIL_AFTER")
        .ok()?
        .parse()
        .ok()?;
    let name = Path::new(rel_path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(rel_path);
    (target == rel_path || target == name).then_some(after)
}

#[cfg(feature = "test-hooks")]
struct FailingWriter<'a> {
    inner: &'a mut dyn Write,
    remaining: u64,
}

#[cfg(feature = "test-hooks")]
impl Write for FailingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Err(std::io::Error::other("injected write failure"));
        }
        let allowed = usize::try_from(self.remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let Some(head) = buf.get(..allowed) else {
            return Err(std::io::Error::other(
                "write buffer is smaller than requested",
            ));
        };
        let written = self.inner.write(head)?;
        self.remaining = self.remaining.saturating_sub(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// H-38/H-45: a cleanup failure must be visible and counted, not discarded.
pub(super) fn discard_output_tmp(path: &Path, warnings: &mut Vec<Warning>, stats: &mut ScanStats) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            stats.cleanup_failed = stats.cleanup_failed.saturating_add(1);
            warnings.push(Warning::new(
                "OUTPUT_CLEANUP_FAILED",
                format!("cannot remove temporary file '{}': {e}", path.display()),
            ));
        }
    }
}

fn source_changed_warning(data: &CarvedData, rel_path: &str, digest: &str) -> Warning {
    Warning::new(
        "SOURCE_CHANGED",
        format!(
            "source bytes at offset {} changed before writing {}; expected {}, wrote {}",
            data.candidate.offset, rel_path, data.sha256, digest
        ),
    )
}

fn validity_reason_code(data: &CarvedData) -> String {
    if let Some(custom) = &data.custom {
        // D-501: a later check that failed (an unreadable region under the
        // carve) is why the validity was lowered, so it is the reason; the
        // custom pass's own reason would contradict the lowered validity.
        if let Some(check) = data
            .validation_checks
            .iter()
            .find(|check| check.ok == Some(false) && check.name != "footer")
        {
            return format!("failed_check:{}", check.name);
        }
        return custom.reason.into();
    }
    if data.join.as_ref().is_some_and(|join| !join.unique) {
        return "ambiguous_png_crc_join".into();
    }
    match data.validity {
        Validity::Verified => {
            if data.candidate.kind == FileType::Pdf {
                // H-40/Q16: PDF `verified` means the object graph, xref and
                // page tree verified; the content stream was not rendered.
                "decoded_object_graph".into()
            } else {
                "validator_passed".into()
            }
        }
        Validity::Structural => {
            if data.validation == Validation::Decoded {
                // D-798: the check that was left open is the reason.
                data.validation_checks
                    .iter()
                    .find(|check| check.leaves_part_unchecked())
                    .map_or_else(
                        || "decoded_without_full_proof".into(),
                        |check| format!("not_checked:{}", check.name),
                    )
            } else {
                "structure_only".into()
            }
        }
        Validity::Suspect => data
            .validation_checks
            .iter()
            .find(|check| check.ok == Some(false))
            .map_or_else(
                || "integrity_check_failed".into(),
                |check| format!("failed_check:{}", check.name),
            ),
        Validity::Partial => "truncated_prefix".into(),
        Validity::Repaired => "repair_revalidated".into(),
    }
}

pub(super) fn validity_reason_code_raw(
    validation: Validation,
    status: Status,
    validity: Validity,
    checks: &[ValidationCheck],
) -> String {
    if status == Status::Truncated {
        return "truncated_prefix".to_string();
    }
    if validity == Validity::Suspect {
        return checks
            .iter()
            .find(|check| check.ok == Some(false))
            .map_or_else(
                || "integrity_check_failed".to_string(),
                |check| format!("failed_check:{}", check.name),
            );
    }
    match validation {
        Validation::Decoded => "decoded".to_string(),
        Validation::Structure => "structural".to_string(),
        Validation::Partial => "partial_validation".to_string(),
        Validation::Unverified => "unverified".to_string(),
    }
}

pub(super) fn build_carved_file(
    seq: u64,
    data: &CarvedData,
    rel_path: String,
    volumes: &[FsInfo],
    mode: ScanMode,
    opts: &ScanOptions,
) -> CarvedFile {
    let mut notes = data.analysis.notes.clone();
    notes.extend(data.validation_notes.iter().cloned());
    let (lba, cluster, allocated, partition_index) =
        allocation_metadata(data.candidate.offset, volumes, mode);
    CarvedFile {
        seq,
        file_type: data.candidate.kind,
        offset: data.candidate.offset,
        size: data.output_len,
        carved_size: data.analysis.end as u64,
        sha256: data.sha256.clone(),
        status: data.analysis.status(data.repaired),
        score: data.analysis.score,
        width: data.analysis.width,
        height: data.analysis.height,
        repaired: data.repaired,
        path: rel_path,
        notes,
        validation: data.validation,
        validity: data.validity,
        validity_reason: validity_reason_code(data),
        tail_trimmed_bytes: data.tail_trimmed_bytes,
        aligned: aligned(data.candidate.offset, opts.align, volumes),
        nested_in: None,
        sha256_output: data.repaired.then(|| data.sha256.clone()),
        repair_validated: data.repaired,
        recovered_rows: data.recovered_rows,
        total_rows: data.total_rows,
        recovered_fraction: data
            .recovered_rows
            .zip(data.total_rows)
            .map(|(kept, total)| {
                if total == 0 {
                    0.0
                } else {
                    f64::from(kept) / f64::from(total)
                }
            }),
        validated_bytes: data.validated_bytes,
        lba,
        cluster,
        partition_index,
        extent_id: data.candidate.extent_id,
        allocated,
        source: if data.fragments.len() > 1 {
            file_source::JOINED.into()
        } else {
            file_source::CARVE.into()
        },
        fragments: data.fragments.clone(),
        validation_checks: data.validation_checks.clone(),
        checks: data.checks,
        confidence: data.confidence,
        alternatives: data.alternatives,
        join: data.join.clone(),
        join_alternatives: data.join_alternatives.clone(),
        sha256_original: data.sha256_original.clone(),
        original_name: None,
        mtime: None,
        contiguous_assumed: None,
        overwritten_clusters: None,
        metadata_notes: None,
        sparse_bytes: None,
        signature: data.custom.as_ref().map(|custom| custom.name.clone()),
    }
}

pub(super) fn output_limit_warning(
    skipped_output: usize,
    written: u64,
    output_limit: u64,
) -> Warning {
    Warning::new(
        "OUTPUT_LIMIT",
        format!(
            "--max-output {} reached after {} byte(s); {skipped_output} candidate(s) were not written",
            human_size(output_limit),
            written
        ),
    )
}

/// Shared inputs for output writing. The tuple form keeps the call site short
/// while the mutable stats object stays explicit; byte and rejection counts are
/// updated at the same points as before.
#[derive(Clone, Copy)]
pub(super) struct WriteCtx<'a>(
    pub(super) &'a dyn ImageSource,
    pub(super) &'a Path,
    pub(super) &'a [CarvedData],
    pub(super) &'a [FsInfo],
    pub(super) ScanMode,
    pub(super) &'a ScanOptions,
    pub(super) &'a MemoryBudget,
    pub(super) &'a Stop,
    pub(super) &'a rayon::ThreadPool,
);

/// H-51: a batch is never flushed before it holds this many files.
pub(super) const SYNC_BATCH_MIN: usize = 64;

/// D-804: the most staged files in a batch. On Linux one `syncfs` flushes a
/// batch and costs nearly the same for 64 small files as for a thousand.
/// Elsewhere every file is flushed on its own, which a larger batch does not
/// make cheaper, and has to stay open until then.
pub(super) const SYNC_BATCH_MAX: usize = if cfg!(target_os = "linux") {
    1024
} else {
    SYNC_BATCH_MIN
};

/// D-804: with this much data staged a batch does not wait to fill up.
pub(super) const SYNC_BATCH_BYTES: u64 = 64 * 1024 * 1024;

/// Whether `files` staged outputs of `bytes` in all are to be flushed and
/// renamed into place now.
pub(super) fn batch_is_due(sync: SyncMode, files: usize, bytes: u64) -> bool {
    sync != SyncMode::Batch
        || files >= SYNC_BATCH_MAX
        || (files >= SYNC_BATCH_MIN && bytes >= SYNC_BATCH_BYTES)
}

struct PendingOutput {
    paths: OutputPaths,
    record: CarvedFile,
    output_len: u64,
    /// The staged file, while a flush through its own handle is still to come.
    file: Option<File>,
    /// D-201: removes the temporary file if this output is dropped unpublished.
    tmp_guard: TmpGuard,
}

/// D-201: a staged output that is dropped unpublished (a panic in the write
/// stage, an early return) removes its temporary file. The handled paths still
/// call [`discard_output_tmp`] first so a cleanup failure is reported; this is
/// the backstop, and a second removal finds nothing.
struct TmpGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TmpGuard {
    fn drop(&mut self) {
        if self.armed && !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// H-38/Q22: close and, for the durable modes, flush every staged temporary
/// file before any rename. `each` keeps the historical serial per-file flush;
/// Linux `batch` issues one `syncfs` for the whole batch, which is safe for
/// evidence because the order data -> rename -> directory flush is unchanged.
fn flush_pending_files(
    pending: &mut [PendingOutput],
    sync: SyncMode,
    pool: &rayon::ThreadPool,
    out_dir: &Path,
) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    let _ = out_dir;
    match sync {
        SyncMode::Batch => {
            #[cfg(target_os = "linux")]
            {
                let _ = pool;
                let dir = File::open(out_dir).with_context(|| {
                    format!("cannot open output directory '{}'", out_dir.display())
                })?;
                rustix::fs::syncfs(&dir).with_context(|| {
                    format!(
                        "cannot flush the output file system at '{}'",
                        out_dir.display()
                    )
                })?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                pool.install(|| {
                    pending.par_iter().try_for_each(|item| -> Result<()> {
                        if let Some(file) = item.file.as_ref() {
                            file.sync_all().with_context(|| {
                                format!(
                                    "cannot flush temporary file '{}'",
                                    item.paths.tmp.display()
                                )
                            })?;
                        }
                        Ok(())
                    })
                })?;
            }
        }
        SyncMode::Each => {
            for item in pending.iter() {
                if let Some(file) = item.file.as_ref() {
                    file.sync_all().with_context(|| {
                        format!("cannot flush temporary file '{}'", item.paths.tmp.display())
                    })?;
                }
            }
        }
        SyncMode::None => {}
    }
    // POSIX can rename an open file, but Windows cannot; close every handle
    // before the publish loop.
    for item in pending.iter_mut() {
        item.file = None;
    }
    Ok(())
}

/// H-38/H-56: publish a batch of finished temporary files under one durability
/// policy. `each` (batch size 1) keeps the historical flush-then-rename order;
/// `batch` flushes every temporary (one `syncfs` on Linux) before any rename,
/// then flushes the touched directories once; `none` skips both explicit
/// flushes.
fn flush_output_batch(
    ctx: WriteCtx<'_>,
    pending: &mut Vec<PendingOutput>,
    records: &mut Vec<CarvedFile>,
    written: &mut u64,
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
) -> Result<()> {
    // The durability policy, the pool and the output directory come from the
    // write context (H-22, D-124); the four sinks stay explicit.
    let WriteCtx(_, out_dir, _, _, _, opts, _, _, pool) = ctx;
    let sync = opts.sync;
    if pending.is_empty() {
        return Ok(());
    }
    // H-56: batch durability is paid once for the whole batch. The directory
    // that holds the temporary files is the `syncfs` target; sub-directories
    // live on the same file system, so one handle covers them.
    let sync_dir = out_dir;
    if let Err(e) = flush_pending_files(pending, sync, pool, sync_dir) {
        for item in pending.drain(..) {
            discard_output_tmp(&item.paths.tmp, warnings, stats);
        }
        return Err(e);
    }
    let mut dirs: HashSet<PathBuf> = HashSet::new();
    let mut failure: Option<anyhow::Error> = None;
    let mut published: Vec<PendingOutput> = Vec::with_capacity(pending.len());
    let mut items = std::mem::take(pending).into_iter();
    while let Some(item) = items.next() {
        let mut item = item;
        match publish_file(&item.paths.tmp, &item.paths.path) {
            Ok(()) => {
                item.tmp_guard.armed = false;
                if sync == SyncMode::Batch {
                    if let Some(parent) = item.paths.path.parent() {
                        dirs.insert(parent.to_path_buf());
                    }
                }
                published.push(item);
            }
            Err(e) => {
                discard_output_tmp(&item.paths.tmp, warnings, stats);
                failure = Some(e);
                // H-57: never delete an already renamed output, but remove
                // every temporary of the rest of this batch.
                for rest in items {
                    discard_output_tmp(&rest.paths.tmp, warnings, stats);
                }
                break;
            }
        }
    }
    if failure.is_none() && sync == SyncMode::Batch {
        for dir in &dirs {
            if let Err(e) = sync_directory(dir) {
                failure = Some(e);
                break;
            }
        }
    }
    // H-57: the report is the index of the evidence, so every successful
    // rename is recorded even when a later rename or directory flush fails.
    for item in published {
        *written = written.saturating_add(item.output_len);
        stats.bytes_written = stats.bytes_written.saturating_add(item.output_len);
        crate::ui::finding(&ui_finding(&item.record));
        records.push(item.record);
    }
    match failure {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// H-38: create the output parent once per run; later files reuse the cache.
fn ensure_output_parent(
    out_dir: &Path,
    paths: &OutputPaths,
    created_dirs: &mut HashSet<PathBuf>,
) -> Result<()> {
    let Some(parent) = paths.path.parent() else {
        return Ok(());
    };
    if created_dirs.contains(parent) {
        return Ok(());
    }
    crate::util::create_dir_beneath(out_dir, parent)
        .with_context(|| format!("cannot create output directory '{}'", parent.display()))?;
    created_dirs.insert(parent.to_path_buf());
    Ok(())
}

/// H-38: write, verify and stage one carved output. `None` means the source
/// changed under the scan and the temporary file was discarded; the caller
/// keeps going (historical behaviour).
fn stage_output(
    ctx: WriteCtx<'_>,
    data: &CarvedData,
    paths: OutputPaths,
    scratch: &mut [u8],
    created_dirs: &mut HashSet<PathBuf>,
    warnings: &mut Vec<Warning>,
    stats: &mut ScanStats,
) -> Result<Option<PendingOutput>> {
    let WriteCtx(source, out_dir, _files, volumes, mode, opts, budget, stop, _pool) = ctx;
    // D-310: a crop repair is rebuilt here, under the pool, instead of being
    // held from carving to writing. The guard covers the prefix and the
    // rebuilt bytes until the file is written.
    let (_crop_guard, replacement) = if let Some(CropRepair { limits, .. }) = data.crop_repair {
        // D-340: a stop while waiting for the memory skips this file; the
        // write loop then ends at its next stop check.
        let Some((guard, bytes)) = rebuild_crop_repair(source, data, (limits, stop), budget)?
        else {
            return Ok(None);
        };
        (Some(guard), Some(bytes))
    } else {
        (None, None)
    };
    ensure_output_parent(out_dir, &paths, created_dirs)?;
    let (tmp, file) = create_private_temp(&paths.path)?;
    // D-266: the guard exists from the moment the file does, so a panic
    // while streaming (caught per batch) still removes the temporary file.
    let mut tmp_guard = TmpGuard {
        path: tmp.clone(),
        armed: true,
    };
    let mut paths = paths;
    paths.tmp = tmp;
    let fail_after = injected_write_limit(&paths.rel_path);
    let streamed = (data, replacement.as_deref());
    let (digest, file) = match stream_file_digest(source, file, streamed, scratch, fail_after) {
        Ok(result) => result,
        Err(e) => {
            discard_output_tmp(&paths.tmp, warnings, stats);
            tmp_guard.armed = false;
            return Err(e);
        }
    };
    if digest != data.sha256 {
        drop(file);
        discard_output_tmp(&paths.tmp, warnings, stats);
        tmp_guard.armed = false;
        stats.rejected = stats.rejected.saturating_add(1);
        warnings.push(source_changed_warning(data, &paths.rel_path, &digest));
        return Ok(None);
    }
    let record = build_carved_file(paths.seq, data, paths.rel_path.clone(), volumes, mode, opts);
    // D-804: `syncfs` needs no handle, and a batch may hold more files than a
    // process may keep open.
    let flushed_by_handle = opts.sync == SyncMode::Each
        || (opts.sync == SyncMode::Batch && cfg!(not(target_os = "linux")));
    Ok(Some(PendingOutput {
        paths,
        record,
        output_len: data.output_len,
        file: flushed_by_handle.then_some(file),
        tmp_guard,
    }))
}

/// D-310: rebuild a crop repair from the carved prefix, as the carve stage
/// built it (same kind, bytes and validator limits). A source that changed
/// since carving yields other bytes or none; the digest check that follows
/// reports it as `SOURCE_CHANGED`.
///
/// D-741 (review N16): `limits` are the ones the carve stage recorded. The
/// pool left at write time is smaller (the kept records are pinned), and a
/// rebuild under a smaller validator limit could give other bytes and be
/// reported as a changed source although nothing changed.
pub(super) fn rebuild_crop_repair<'b>(
    source: &dyn ImageSource,
    data: &CarvedData,
    (limits, stop): (ValidationLimits, &Stop),
    budget: &'b MemoryBudget,
) -> Result<Option<(BudgetGuard<'b>, Vec<u8>)>> {
    let PayloadSpec::Range { offset, len } = data.payload else {
        return Ok(Some((BudgetGuard::assume(budget, 0), Vec::new())));
    };
    let need = len.saturating_add(data.output_len);
    let Some(guard) =
        BudgetGuard::reserve_or_stop(budget, need, "rebuilding a repaired file", stop)?
    else {
        return Ok(None);
    };
    let mut prefix = Vec::new();
    let Ok(prefix_len) = usize::try_from(len) else {
        return Ok(Some((guard, Vec::new())));
    };
    if prefix.try_reserve_exact(prefix_len).is_err() {
        bail!("cannot allocate {len} bytes to rebuild a repaired file");
    }
    prefix.resize(prefix_len, 0);
    if read_exact_at(source, &mut prefix, offset).is_err() {
        return Ok(Some((guard, Vec::new())));
    }
    let rebuilt = crate::signatures::build_plan(data.candidate.kind, &prefix, limits, None)
        .ok()
        .and_then(|plan| plan.replacement)
        .unwrap_or_default();
    Ok(Some((guard, rebuilt)))
}

/// H-57: the write stage returns the files it managed to publish together
/// with the first failure, so the caller can still build a report and manifest.
struct WriteOutcome {
    files: Vec<CarvedFile>,
    warnings: Vec<Warning>,
    /// D-797: carved files that a stop left unwritten.
    not_written: usize,
    error: Option<anyhow::Error>,
}

/// The one buffer the write stage streams every carved file through. D-740:
/// the kept records never pin these bytes of the pool, so it always fits.
pub(super) const WRITE_BUF_LEN: u64 = 64 * 1024;

/// Reserves the write buffer (D-340, D-740). A stop while waiting ends the
/// stage before its first file; a buffer that cannot fit is the stage's
/// failure, returned as an outcome with no files, so the report of the
/// finished scan is still written.
fn reserve_write_buffer<'a>(
    budget: &'a MemoryBudget,
    stop: &Stop,
    kept: usize,
) -> std::result::Result<BudgetGuard<'a>, WriteOutcome> {
    let ended = |not_written, error| WriteOutcome {
        files: Vec::new(),
        warnings: Vec::new(),
        not_written,
        error,
    };
    match BudgetGuard::reserve_or_stop(budget, WRITE_BUF_LEN, "allocating the write buffer", stop) {
        Ok(Some(guard)) => Ok(guard),
        Ok(None) => Err(ended(kept, None)),
        Err(error) => Err(ended(0, Some(error))),
    }
}

/// D-802: the files in the order they are written, each with its place in
/// `files`, and how many of them are complete. Those go first, so a stop or
/// `--max-output` costs truncated files before complete ones.
fn write_order(files: &[CarvedData]) -> (Vec<(usize, &CarvedData)>, usize) {
    let (mut order, truncated): (Vec<_>, Vec<_>) = files
        .iter()
        .enumerate()
        .partition(|(_, data)| data.analysis.status(data.repaired) != Status::Truncated);
    let complete = order.len();
    order.extend(truncated);
    (order, complete)
}

/// D-802: `OUTPUT_LIMIT` for the files a scan left out: how many, and how many
/// of them are complete.
fn carve_limit_warning(
    (skipped, complete): (usize, usize),
    written: u64,
    output_limit: u64,
) -> Warning {
    let mut warning = output_limit_warning(skipped, written, output_limit);
    warning
        .message
        .push_str(&format!(", {complete} of them complete"));
    warning
}

fn write_outputs(ctx: WriteCtx<'_>, stats: &mut ScanStats) -> Result<WriteOutcome> {
    let WriteCtx(_, out_dir, files, volumes, _, opts, budget, stop, _) = ctx;
    // With more than one scanned volume each file goes into its own
    // `part<N>/` sub-directory so outputs of different partitions cannot be
    // confused (A-07 `--partition all`).
    let multi = volumes.len() > 1;
    // D-340: a stop while waiting for the buffer ends the stage before its
    // first file, as the stop check at the top of the loop would.
    // D-740 (review N5): a buffer that cannot fit is the stage's failure,
    // not the run's, so the report of the finished scan is still written.
    let _write_guard = match reserve_write_buffer(budget, stop, files.len()) {
        Ok(guard) => guard,
        Err(ended) => return Ok(ended),
    };
    let mut scratch = vec![0u8; WRITE_BUF_LEN as usize];
    let mut records = Vec::with_capacity(files.len());
    let mut warnings = Vec::new();
    if !files.is_empty() {
        crate::ui::info(format_args!("writing {} file(s)", files.len()));
    }
    let write_status = crate::ui::status(crate::ui::PhaseSpec {
        label: "Writing",
        unit: crate::ui::Unit::Items,
        total: files.len() as u64,
        hits_label: None,
    });
    let output_limit = effective_max_output(opts);
    let mut written = 0u64;
    // Batch mode publishes `written` only when a batch flushes; `accepted`
    // tracks the bytes already staged so `--max-output` selects the same files
    // as the historical per-file path.
    let mut accepted = 0u64;
    let mut skipped_output = (0usize, 0usize);
    let mut not_written = 0usize;
    let mut pending: Vec<PendingOutput> = Vec::new();
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    let mut failure: Option<anyhow::Error> = None;
    macro_rules! flush_pending {
        () => {
            flush_output_batch(
                ctx,
                &mut pending,
                &mut records,
                &mut written,
                stats,
                &mut warnings,
            )
        };
    }

    let (order, complete) = write_order(files);
    for (done, (idx, data)) in order.into_iter().enumerate() {
        write_status.update_status(done as u64, 0);
        if stop.check() {
            // H-28: the current output, if any, is always finished and
            // atomically renamed before the next iteration checks the flag.
            // No partially written file is left behind.
            not_written = files.len().saturating_sub(done);
            if let Err(e) = flush_pending!() {
                failure = Some(e);
            }
            break;
        }
        if accepted.saturating_add(data.output_len) > output_limit {
            let left = files.len().saturating_sub(done);
            skipped_output = (left, complete.saturating_sub(done));
            if let Err(e) = flush_pending!() {
                failure = Some(e);
            }
            break;
        }
        let paths = output_paths(idx, data, volumes, multi, out_dir);
        let staged = stage_output(
            ctx,
            data,
            paths,
            &mut scratch,
            &mut created_dirs,
            &mut warnings,
            stats,
        );
        let staged = match staged {
            Ok(staged) => staged,
            Err(e) => {
                // H-57: publish the finished files of this batch, then keep
                // the failure for the report instead of returning early.
                match flush_pending!() {
                    Err(flush_error) => failure = Some(flush_error),
                    Ok(()) => failure = Some(e),
                }
                break;
            }
        };
        let Some(item) = staged else {
            continue;
        };
        accepted = accepted.saturating_add(item.output_len);
        pending.push(item);
        if batch_is_due(opts.sync, pending.len(), accepted.saturating_sub(written)) {
            if let Err(e) = flush_pending!() {
                failure = Some(e);
                break;
            }
        }
    }
    if failure.is_none() {
        if let Err(e) = flush_pending!() {
            failure = Some(e);
        }
    }
    if skipped_output.0 > 0 {
        warnings.push(carve_limit_warning(skipped_output, written, output_limit));
    }
    records.sort_by_key(|record| record.seq);
    if opts.verbose {
        let cleanup_failed = warnings
            .iter()
            .filter(|warning| warning.code == "OUTPUT_CLEANUP_FAILED")
            .count();
        if cleanup_failed > 0 {
            crate::ui::negative(format_args!(
                "{cleanup_failed} temporary output file(s) could not be removed"
            ));
        }
    }
    Ok(WriteOutcome {
        files: records,
        warnings,
        not_written,
        error: failure,
    })
}

/// The warnings for a run that `--time-budget` or Ctrl-C stopped. D-797: files
/// are written after all of them are carved, so a stop loses those not yet
/// written, and the warning says how many.
pub(super) fn stop_warnings(stop: &Stop, not_written: usize) -> Vec<Warning> {
    let lost = if not_written == 0 {
        String::new()
    } else {
        format!("; {not_written} carved file(s) were not written")
    };
    let mut warnings = Vec::new();
    if stop.expired() {
        warnings.push(Warning::new(
            "TIME_LIMIT",
            format!("scan exceeded --time-budget; stopped early with a partial report{lost}"),
        ));
    }
    if stop.interrupted() {
        warnings.push(Warning::new(
            "INTERRUPTED",
            format!("SIGINT requested a cooperative stop; the report is partial{lost}"),
        ));
    }
    warnings
}

/// H-38: write the carved files, fold their warnings into the scan, refresh the
/// output stats and write the optional manifest. Keeping this out of `run_scan`
/// preserves the function-length lint without changing warning order. The
/// `--metadata` hint (D-151) is decided here, before anything is written,
/// because only here are the kept rows and the volumes both in hand.
pub(super) fn publish_scan_outputs(
    ctx: WriteCtx<'_>,
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
) -> Result<Vec<CarvedFile>> {
    let WriteCtx(_, out_dir, kept, volumes, _, opts, _, stop, _) = ctx;
    warnings.extend(extent_end_hint(kept, opts, volumes));
    let mut outcome = write_outputs(ctx, stats)?;
    link_nested(&mut outcome.files);
    warnings.extend(outcome.warnings);
    if outcome.not_written > 0 {
        warnings.extend(stop_warnings(stop, outcome.not_written));
    }
    update_output_stats(stats, &outcome.files);
    if let Some(error) = outcome.error {
        // H-57: exit 3 with the partial index rather than losing the report.
        warnings.push(Warning::new("OUTPUT_WRITE_FAILED", format!("{error:#}")));
    }
    if opts.manifest {
        // H-57: the manifest indexes the files that exist; a full disk may
        // prevent it even when the report itself can still be written.
        if let Err(error) = write_manifest_with_sync(out_dir, &outcome.files, opts.sync) {
            warnings.push(Warning::new(
                "OUTPUT_WRITE_FAILED",
                format!("cannot write SHA256SUMS: {error:#}"),
            ));
        }
    }
    Ok(outcome.files)
}

fn allocation_metadata(
    offset: u64,
    volumes: &[FsInfo],
    mode: ScanMode,
) -> (u64, Option<u64>, Option<bool>, Option<usize>) {
    match volume_at(volumes, offset) {
        Some(fs) => {
            let lba = offset / u64::from(fs.bytes_per_sector.max(1));
            let cluster = offset.checked_sub(fs.data_start).and_then(|rel| {
                if fs.cluster_size == 0 || rel % fs.cluster_size != 0 {
                    return None;
                }
                let index = rel / fs.cluster_size;
                Some(index.saturating_add(fs.kind.first_cluster_number()))
            });
            let allocated = match mode {
                ScanMode::Unallocated => Some(false),
                ScanMode::Allocated => Some(true),
                _ => None,
            };
            (lba, cluster, allocated, fs.partition_index)
        }
        None => (offset / 512, None, None, None),
    }
}

pub(super) fn write_file_atomic(path: &Path, data: &[u8], sync: SyncMode) -> Result<()> {
    let (tmp, mut file) = create_private_temp(path)?;
    let written = (|| -> Result<()> {
        file.write_all(data)
            .with_context(|| format!("cannot write temporary file '{}'", tmp.display()))?;
        if sync != SyncMode::None {
            file.sync_all()
                .with_context(|| format!("cannot flush temporary file '{}'", tmp.display()))?;
        }
        Ok(())
    })();
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = publish_file(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if sync == SyncMode::Batch {
        if let Some(parent) = path.parent() {
            sync_directory(parent)?;
        }
    }
    Ok(())
}

/// Rewrite the manifest after an additive metadata pass so metadata-only rows
/// are included. Normal scans still write it from `run_scan` only.
pub fn write_manifest(out_dir: &Path, files: &[CarvedFile]) -> Result<()> {
    write_manifest_with_sync(out_dir, files, SyncMode::Each)
}

/// H-38: write the manifest under an explicit durability policy.
pub fn write_manifest_with_sync(
    out_dir: &Path,
    files: &[CarvedFile],
    sync: SyncMode,
) -> Result<()> {
    let path = out_dir.join("SHA256SUMS");
    let mut text = String::new();
    for f in files {
        // Comment lines are ignored by sha256sum, so the historical manifest
        // format remains verifiable while carrying the authoritative label.
        text.push_str(&format!(
            "# {} validity={}\n",
            f.path,
            f.validity.display_label()
        ));
        text.push_str(&format!("{}  {}\n", f.sha256, f.path));
    }
    write_file_atomic(&path, text.as_bytes(), sync)
}

/// H-58/Q23: an output directory another user can create entries in is
/// reported, not refused; the temporary-name fix still prevents a plant from
/// being followed.
///
/// Any group or world write bit counts (D-107 clause 5). A directory the run
/// creates itself is made `0o700` whatever the umask (D-121, D-196), so under the
/// user-private-group `umask 002` of Debian, Ubuntu, Kali and Fedora a default
/// run does not trip this on its own directory; only a directory the caller
/// chose that is writable by others does.
#[cfg(unix)]
pub(super) fn insecure_output_dir_warning(out_dir: &Path) -> Option<Warning> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::metadata(out_dir).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    let mode = metadata.permissions().mode();
    if mode & 0o022 == 0 {
        return None;
    }
    Some(Warning::new(
        "OUTPUT_DIR_INSECURE",
        format!(
            "output directory '{}' is group/world-writable (mode {:04o}); \
             another user can create entries there",
            out_dir.display(),
            mode & 0o7777
        ),
    ))
}

#[cfg(not(unix))]
pub(super) fn insecure_output_dir_warning(_out_dir: &Path) -> Option<Warning> {
    None
}

pub(super) fn prepare_output_dir(out_dir: &Path, force: bool) -> Result<()> {
    if out_dir.exists() {
        if !out_dir.is_dir() {
            bail!(
                "output path '{}' exists and is not a directory",
                out_dir.display()
            );
        }
        let non_empty = fs::read_dir(out_dir)
            .with_context(|| format!("cannot list '{}'", out_dir.display()))?
            .next()
            .is_some();
        if non_empty && !force {
            bail!(
                "output directory '{}' is not empty (use --force to write anyway)",
                out_dir.display()
            );
        }
    } else {
        crate::util::create_output_dir_all(out_dir)
            .with_context(|| format!("cannot create '{}'", out_dir.display()))?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::TmpGuard;

    /// D-201: an armed guard removes its temporary file when dropped; a
    /// published output disarms it and keeps the file.
    #[test]
    fn d201_unpublished_temporary_is_removed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join(".carve.tmp");
        std::fs::write(&tmp, b"x").unwrap();
        drop(TmpGuard {
            path: tmp.clone(),
            armed: true,
        });
        assert!(!tmp.exists());
        std::fs::write(&tmp, b"x").unwrap();
        drop(TmpGuard {
            path: tmp.clone(),
            armed: false,
        });
        assert!(tmp.exists());
    }
}
