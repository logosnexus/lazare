//! Scan planning: input validation, the extent plan, the lazy task list and the
//! worker pool.

use super::*;

/// Inputs describing what to scan and where to write carved files.
pub struct ScanInput<'a> {
    /// Read-only access to the image bytes.
    pub source: &'a dyn ImageSource,
    /// Name used for reporting and display (`-` for stdin).
    pub image: &'a str,
    /// Snapshot of all backing files, when the source has them on disk.
    pub image_identity: Option<&'a crate::io::SourceIdentity>,
    /// Total image size in bytes.
    pub image_len: u64,
    /// Selected filesystem volumes to scan (empty when not filesystem-aware).
    pub volumes: &'a [FsInfo],
    /// Additional raw ranges (e.g. gaps added by `--include-gaps`).
    pub extra_extents: &'a [Extent],
    /// Directory where carved files are written.
    pub out_dir: &'a Path,
    /// Byte ranges reported unreadable by the source reader (H-22).
    pub unreadable_regions: &'a RegionLog,
    /// Drop outputs that intersect an unreadable range instead of zero-filling.
    pub skip_unreadable: bool,
    /// Cooperative interrupt state installed by the CLI (H-28). Library
    /// callers that do not install a handler pass `None`.
    pub interrupt: Option<Interrupt>,
}

pub(super) fn validate_scan_options(opts: &ScanOptions) -> Result<()> {
    if opts.types.is_empty() {
        bail!("no file types selected");
    }
    if opts.max_size < 64 {
        bail!("--max-size must be at least 64 bytes");
    }
    if opts.max_truncated_size < 64 {
        bail!("--max-truncated-size must be at least 64 bytes");
    }
    if opts.chunk_size < 64 * 1024 {
        bail!("--chunk-size must be at least 64 KiB");
    }
    if opts.max_memory < 16 * 1024 * 1024 {
        bail!("--max-memory must be at least 16 MiB");
    }
    if opts.fragment_recovery {
        if opts.max_gap == 0 {
            bail!("--fragment-max-gap must be at least 1 cluster");
        }
        if opts.max_frag_candidates == 0 {
            bail!("--fragment-max-candidates must be at least 1");
        }
        if opts.frag_time_limit.is_zero() {
            bail!("--fragment-time-limit must be at least 1ms");
        }
        if !(DEFAULT_MAX_FRAGMENTS..=MAX_FRAGMENTS_LIMIT).contains(&opts.max_fragments) {
            bail!(
                "--fragment-max-pieces must be between {DEFAULT_MAX_FRAGMENTS} and {MAX_FRAGMENTS_LIMIT}"
            );
        }
        if opts.max_fragments > DEFAULT_MAX_FRAGMENTS && opts.validate != ValidationMode::Decode {
            bail!("--fragment-max-pieces above {DEFAULT_MAX_FRAGMENTS} needs --validate decode");
        }
    }
    Ok(())
}

pub(super) struct ScanPlan {
    pub(super) mode: ScanMode,
    pub(super) extents: Vec<Extent>,
    pub(super) bytes_in_extents: u64,
}

pub(super) fn prepare_scan_plan(
    opts: &ScanOptions,
    volumes: &[FsInfo],
    extra_extents: &[Extent],
    image_len: u64,
) -> Result<ScanPlan> {
    let (mode, extents) = plan_extents(opts.mode, volumes, extra_extents, image_len)?;
    // Extents are disjoint and clamped to `image_len`, so this sum cannot
    // exceed the (u64) image length. It replaces the old per-task sum without
    // materialising a task for every chunk of a declared-size extent.
    let bytes_in_extents = extents
        .iter()
        .fold(0u64, |sum, e| sum.saturating_add(e.len));
    Ok(ScanPlan {
        mode,
        extents,
        bytes_in_extents,
    })
}

/// H-12b: a lazy view of the work implied by resolved extents. No allocation
/// is proportional to a container-declared logical size.
#[derive(Debug, Clone, Copy)]
pub(super) struct TaskPlan<'a> {
    extents: &'a [Extent],
    chunk_size: u64,
}

/// Shared inputs for the header-candidate discovery workers.
pub(super) struct CandidateScanCtx<'a> {
    pub(super) source: &'a dyn ImageSource,
    pub(super) types: &'a [FileType],
    pub(super) opts: &'a ScanOptions,
    pub(super) volumes: &'a [FsInfo],
    pub(super) stop: &'a Stop,
}

impl<'a> TaskPlan<'a> {
    pub(super) fn new(extents: &'a [Extent], chunk_size: u64) -> Self {
        Self {
            extents,
            chunk_size,
        }
    }

    pub(super) fn iter(self) -> TaskIter<'a> {
        TaskIter {
            extents: self.extents,
            extent_id: 0,
            offset: 0,
            end: 0,
            chunk_size: self.chunk_size,
        }
    }
}

/// H-12b: yields one chunk at a time. The caller checks the stop state before
/// each bounded batch, so planning itself remains bounded and cooperative.
pub(super) struct TaskIter<'a> {
    extents: &'a [Extent],
    extent_id: usize,
    offset: u64,
    end: u64,
    chunk_size: u64,
}

impl Iterator for TaskIter<'_> {
    type Item = Task;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.offset >= self.end {
                let extent = *self.extents.get(self.extent_id)?;
                self.extent_id += 1;
                self.offset = extent.offset;
                self.end = extent.end();
                continue;
            }
            let remaining = self.end - self.offset;
            let scan_len = self.chunk_size.min(remaining);
            let read_len = scan_len.saturating_add(16).min(remaining);
            let task = Task {
                start: self.offset,
                scan_len,
                read_len,
                extent_end: self.end,
                extent_id: self.extent_id - 1,
            };
            self.offset = self.offset.saturating_add(scan_len);
            return Some(task);
        }
    }
}

pub(super) fn worker_pool(threads: usize) -> Result<(usize, rayon::ThreadPool)> {
    // D-652: an explicit count above the bound is refused (the CLI already
    // refuses it); one per CPU is held to the bound.
    anyhow::ensure!(
        threads <= super::MAX_THREADS,
        "{threads} worker threads is more than the {} one scan may start",
        super::MAX_THREADS
    );
    let thread_count = if threads == 0 {
        std::thread::available_parallelism()
            .map_or(4, std::num::NonZero::get)
            .min(super::MAX_THREADS)
    } else {
        threads
    };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(thread_count.max(1))
        .build()
        .context("cannot build worker pool")?;
    Ok((thread_count, pool))
}

/// H-09/H-38: the deterministic candidate limit warning, emitted by the caller
/// so the discovery helper stays within the argument and line lint limits.
pub(super) fn candidate_limit_warning(opts: &ScanOptions) -> Warning {
    Warning::new(
        "CANDIDATE_LIMIT",
        format!(
            "candidate work limit {} reached; additional header candidates were not evaluated",
            effective_max_candidates(opts)
        ),
    )
}

/// Resolve the exact byte extents a scan will read.
///
/// This is public because `regions[]` must be built from the same plan;
/// carving itself is unchanged by the coverage report (H-27).
pub fn plan_extents(
    mode: ScanMode,
    volumes: &[FsInfo],
    extra: &[Extent],
    image_len: u64,
) -> Result<(ScanMode, Vec<Extent>)> {
    let (resolved, mut extents) = match mode {
        ScanMode::Raw => (
            ScanMode::Raw,
            vec![Extent {
                offset: 0,
                len: image_len,
            }],
        ),
        ScanMode::Auto => {
            if volumes.is_empty() {
                (
                    ScanMode::Raw,
                    vec![Extent {
                        offset: 0,
                        len: image_len,
                    }],
                )
            } else {
                let mut all = Vec::new();
                for fs in volumes {
                    if fs.allocation_unknown() {
                        // D-600: nothing in it is known to be free or in
                        // use, so auto reads it whole, as it reads a volume
                        // that could not be parsed.
                        all.push(Extent {
                            offset: fs.offset,
                            len: fs.length,
                        });
                    } else {
                        all.extend(fs.free_extents.iter().copied());
                    }
                }
                all.extend_from_slice(extra);
                (ScanMode::Unallocated, all)
            }
        }
        ScanMode::Unallocated => {
            if volumes.is_empty() {
                bail!(
                    "--mode unallocated requires a supported filesystem (FAT12/16/32, exFAT, NTFS, ext2/3/4 or XFS) \
                     (use --mode raw to force)"
                );
            }
            let mut all = Vec::new();
            for fs in volumes {
                all.extend(fs.free_extents.iter().copied());
            }
            all.extend_from_slice(extra);
            (ScanMode::Unallocated, all)
        }
        ScanMode::Allocated => {
            if volumes.is_empty() {
                bail!(
                    "--mode allocated requires a supported filesystem (FAT12/16/32, exFAT, NTFS, ext2/3/4 or XFS) \
                     (use --mode raw to force)"
                );
            }
            let mut all = Vec::new();
            for fs in volumes {
                all.extend(complement_extents(fs.offset, fs.length, &fs.free_extents));
            }
            all.extend_from_slice(extra);
            (ScanMode::Allocated, all)
        }
    };

    // D-172: where malformed partition metadata makes volumes overlap, one
    // volume's free space must not cover bytes another volume allocates.
    if resolved == ScanMode::Unallocated && volumes.len() > 1 {
        // D-600: a volume that auto reads whole claims no allocated bytes.
        let read_whole = |fs: &FsInfo| mode == ScanMode::Auto && fs.allocation_unknown();
        let allocated: Vec<Extent> = volumes
            .iter()
            .filter(|fs| !read_whole(fs))
            .flat_map(|fs| complement_extents(fs.offset, fs.length, &fs.free_extents))
            .collect();
        extents = subtract_extents(extents, allocated);
    }

    for e in &mut extents {
        let end = e.end().min(image_len);
        e.len = end.saturating_sub(e.offset);
    }
    extents.retain(|e| e.len > 0);
    Ok((resolved, merge_extents(extents)))
}

#[cfg(test)]
mod d652_tests {
    use super::*;

    /// D-652: a library caller's thread count is bounded like the CLI's.
    #[test]
    fn d652_the_worker_pool_refuses_too_many_threads() {
        assert!(worker_pool(super::super::MAX_THREADS + 1).is_err());
        let (count, _pool) = worker_pool(0).unwrap_or_else(|e| panic!("{e:#}"));
        assert!((1..=super::super::MAX_THREADS).contains(&count));
    }
}
