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

fn output_paths(seq: u64, data: &CarvedData, volumes: &[FsInfo], out_dir: &Path) -> OutputPaths {
    // D-411: a custom carve is named after its definition and extension.
    let (tag, ext) = data.custom.as_ref().map_or_else(
        || (data.candidate.kind.ext(), data.candidate.kind.ext()),
        |custom| (custom.name.as_str(), custom.extension.as_str()),
    );
    let filename = format!("{seq:05}_{tag}_{:016x}.{ext}", data.candidate.offset);
    // With more than one scanned volume each file goes into its own
    // `part<N>/` sub-directory so outputs of different partitions cannot be
    // confused (A-07 `--partition all`).
    let rel_path = if volumes.len() > 1 {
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

/// What writing the carved files needs from the scan.
#[derive(Clone, Copy)]
pub(super) struct WriteCtx<'a> {
    pub(super) source: &'a dyn ImageSource,
    pub(super) out_dir: &'a Path,
    pub(super) volumes: &'a [FsInfo],
    pub(super) mode: ScanMode,
    pub(super) opts: &'a ScanOptions,
    pub(super) budget: &'a MemoryBudget,
    pub(super) stop: &'a Stop,
    pub(super) pool: &'a rayon::ThreadPool,
}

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

/// The one buffer the write stage streams every carved file through. D-740:
/// the kept records never pin these bytes of the pool, so it always fits.
pub(super) const WRITE_BUF_LEN: u64 = 64 * 1024;

/// Why no more files are taken.
#[derive(Clone, Copy)]
enum End {
    /// The next file did not fit in `--max-output`.
    Full,
    /// Ctrl-C or `--time-budget`.
    Stopped,
}

/// Writes carved files in the order they are given and keeps the report rows
/// of those that are in place.
pub(super) struct FileWriter<'a> {
    ctx: WriteCtx<'a>,
    output_limit: u64,
    /// Written under temporary names, not flushed and renamed yet.
    pending: Vec<PendingOutput>,
    created_dirs: HashSet<PathBuf>,
    /// Bytes of the files in place.
    written: u64,
    /// The same with the pending files, so that `--max-output` selects the
    /// same files in every `--sync` mode.
    accepted: u64,
    rows: Vec<CarvedFile>,
    warnings: Vec<Warning>,
    end: Option<End>,
    /// H-57: a file could not be written. The report still lists those that
    /// were.
    failure: Option<anyhow::Error>,
    /// Files given after the end, and how many of them are complete.
    left_out: (usize, usize),
}

impl<'a> FileWriter<'a> {
    pub(super) fn new(ctx: WriteCtx<'a>) -> Self {
        Self {
            ctx,
            output_limit: effective_max_output(ctx.opts),
            pending: Vec::new(),
            created_dirs: HashSet::new(),
            written: 0,
            accepted: 0,
            rows: Vec::new(),
            warnings: Vec::new(),
            end: None,
            failure: None,
            left_out: (0, 0),
        }
    }

    /// Write `files`, each given with its number. Once the run is stopped,
    /// `--max-output` is reached or a write fails, the rest is only counted.
    pub(super) fn write<'d>(
        &mut self,
        files: impl Iterator<Item = (u64, &'d CarvedData)>,
        stats: &mut ScanStats,
    ) {
        let WriteCtx { budget, stop, .. } = self.ctx;
        let mut buffer = None;
        for (seq, data) in files {
            if self.is_open() && buffer.is_none() {
                // D-340: a stop while waiting for the buffer ends the stage as
                // the stop check below would. D-740 (review N5): a buffer that
                // cannot fit is the stage's failure, not the run's, so the
                // report of the finished scan is still written.
                let what = "allocating the write buffer";
                match BudgetGuard::reserve_or_stop(budget, WRITE_BUF_LEN, what, stop) {
                    Ok(Some(guard)) => buffer = Some((guard, vec![0u8; WRITE_BUF_LEN as usize])),
                    Ok(None) => self.end = Some(End::Stopped),
                    Err(error) => self.failure = Some(error),
                }
            }
            if self.is_open() {
                // H-28: a file is always finished before the stop is checked
                // again, so no partly written one is left behind.
                if stop.check() {
                    self.end = Some(End::Stopped);
                } else if self.accepted.saturating_add(data.output_len) > self.output_limit {
                    self.end = Some(End::Full);
                }
            }
            match &mut buffer {
                Some((_, scratch)) if self.is_open() => {
                    self.failure = self.put(seq, data, scratch, stats).err();
                }
                _ => {
                    self.left_out.0 += 1;
                    if is_whole(data) {
                        self.left_out.1 += 1;
                    }
                }
            }
        }
    }

    fn is_open(&self) -> bool {
        self.end.is_none() && self.failure.is_none()
    }

    /// Write one file and, when enough of them are waiting, move them into
    /// place.
    fn put(
        &mut self,
        seq: u64,
        data: &CarvedData,
        scratch: &mut [u8],
        stats: &mut ScanStats,
    ) -> Result<()> {
        let paths = output_paths(seq, data, self.ctx.volumes, self.ctx.out_dir);
        let staged = match self.stage(data, paths, scratch, stats) {
            Ok(staged) => staged,
            Err(error) => {
                // H-57: the finished files of this batch are still published.
                self.flush(stats)?;
                return Err(error);
            }
        };
        let Some(item) = staged else {
            return Ok(());
        };
        self.accepted = self.accepted.saturating_add(item.output_len);
        self.pending.push(item);
        let waiting = self.accepted.saturating_sub(self.written);
        if batch_is_due(self.ctx.opts.sync, self.pending.len(), waiting) {
            self.flush(stats)?;
        }
        Ok(())
    }

    /// H-38/H-56: publish a batch of finished temporary files under one durability
    /// policy. `each` (batch size 1) keeps the historical flush-then-rename order;
    /// `batch` flushes every temporary (one `syncfs` on Linux) before any rename,
    /// then flushes the touched directories once; `none` skips both explicit
    /// flushes.
    fn flush(&mut self, stats: &mut ScanStats) -> Result<()> {
        let WriteCtx {
            out_dir,
            opts,
            pool,
            ..
        } = self.ctx;
        let sync = opts.sync;
        let mut pending = std::mem::take(&mut self.pending);
        if pending.is_empty() {
            return Ok(());
        }
        let warnings = &mut self.warnings;
        // H-56: batch durability is paid once for the whole batch. The directory
        // that holds the temporary files is the `syncfs` target; sub-directories
        // live on the same file system, so one handle covers them.
        let sync_dir = out_dir;
        if let Err(e) = flush_pending_files(&mut pending, sync, pool, sync_dir) {
            for item in pending {
                discard_output_tmp(&item.paths.tmp, warnings, stats);
            }
            return Err(e);
        }
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        let mut failure: Option<anyhow::Error> = None;
        let mut published: Vec<PendingOutput> = Vec::with_capacity(pending.len());
        let mut items = pending.into_iter();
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
            self.written = self.written.saturating_add(item.output_len);
            stats.bytes_written = stats.bytes_written.saturating_add(item.output_len);
            crate::ui::finding(&ui_finding(&item.record));
            self.rows.push(item.record);
        }
        match failure {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// H-38: write, verify and stage one carved output. `None` means the source
    /// changed under the scan and the temporary file was discarded; the caller
    /// keeps going (historical behaviour).
    fn stage(
        &mut self,
        data: &CarvedData,
        paths: OutputPaths,
        scratch: &mut [u8],
        stats: &mut ScanStats,
    ) -> Result<Option<PendingOutput>> {
        let WriteCtx {
            source,
            out_dir,
            volumes,
            mode,
            opts,
            budget,
            stop,
            ..
        } = self.ctx;
        let warnings = &mut self.warnings;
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
        ensure_output_parent(out_dir, &paths, &mut self.created_dirs)?;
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
        let record =
            build_carved_file(paths.seq, data, paths.rel_path.clone(), volumes, mode, opts);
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

    /// Move the last files into place and return the rows of all of them, by
    /// number. The warnings follow in the order of the events they report.
    fn finish(mut self, stats: &mut ScanStats, warnings: &mut Vec<Warning>) -> Vec<CarvedFile> {
        if let Err(error) = self.flush(stats) {
            self.failure = Some(error);
        }
        if self.ctx.opts.verbose {
            let cleanup_failed = self
                .warnings
                .iter()
                .filter(|warning| warning.code == "OUTPUT_CLEANUP_FAILED")
                .count();
            if cleanup_failed > 0 {
                crate::ui::negative(format_args!(
                    "{cleanup_failed} temporary output file(s) could not be removed"
                ));
            }
        }
        self.rows.sort_by_key(|row| row.seq);
        link_nested(&mut self.rows);
        warnings.append(&mut self.warnings);
        match self.end {
            Some(End::Full) => warnings.push(carve_limit_warning(
                self.left_out,
                self.written,
                self.output_limit,
            )),
            Some(End::Stopped) => {
                warnings.extend(stop_warnings(self.ctx.stop, self.left_out.0));
            }
            None => {}
        }
        if let Some(error) = self.failure {
            // H-57: exit 3 with the partial index rather than losing the
            // report.
            warnings.push(Warning::new("OUTPUT_WRITE_FAILED", format!("{error:#}")));
        }
        self.rows
    }
}

/// Complete, repaired or joined: anything but a truncated prefix.
fn is_whole(data: &CarvedData) -> bool {
    data.analysis.status(data.repaired) != Status::Truncated
}

/// D-802: the files in the order they are written, each with its place in
/// `files`. The complete ones go first, so a stop or `--max-output` costs
/// truncated files before complete ones.
fn write_order(files: &[CarvedData]) -> Vec<(usize, &CarvedData)> {
    let (mut order, truncated): (Vec<_>, Vec<_>) = files
        .iter()
        .enumerate()
        .partition(|(_, data)| is_whole(data));
    order.extend(truncated);
    order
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
    kept: &[CarvedData],
    stats: &mut ScanStats,
    warnings: &mut Vec<Warning>,
) -> Vec<CarvedFile> {
    let WriteCtx {
        out_dir,
        volumes,
        opts,
        ..
    } = ctx;
    warnings.extend(extent_end_hint(kept, opts, volumes));
    if !kept.is_empty() {
        crate::ui::info(format_args!("writing {} file(s)", kept.len()));
    }
    let status = crate::ui::status(crate::ui::PhaseSpec {
        label: "Writing",
        unit: crate::ui::Unit::Items,
        total: kept.len() as u64,
        hits_label: None,
    });
    let mut writer = FileWriter::new(ctx);
    let order = write_order(kept).into_iter().enumerate();
    writer.write(
        order.map(|(done, (place, data))| {
            status.update_status(done as u64, 0);
            (place as u64 + 1, data)
        }),
        stats,
    );
    drop(status);
    let files = writer.finish(stats, warnings);
    update_output_stats(stats, &files);
    if opts.manifest {
        // H-57: the manifest indexes the files that exist; a full disk may
        // prevent it even when the report itself can still be written.
        if let Err(error) = write_manifest_with_sync(out_dir, &files, opts.sync) {
            warnings.push(Warning::new(
                "OUTPUT_WRITE_FAILED",
                format!("cannot write SHA256SUMS: {error:#}"),
            ));
        }
    }
    files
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
