//! B-06 fragment recovery: joining a head fragment to a later tail
//! (`--fragment-recovery`), plus its fuzz entry points.

use super::*;

mod gap;
mod head;
mod joins;
mod kinds;

/// D-152: what B-06 reports when more than one stitch of a head passes.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod ambiguity_tests;

/// D-622/D-623: join enumeration bounds and the PNG CRC oracle.
#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod join_tests;

pub(in crate::scan) use gap::*;
pub(in crate::scan) use head::*;
pub(in crate::scan) use joins::*;
pub(in crate::scan) use kinds::*;

/// Hidden fuzz entry point for one B-06 join attempt. It derives bounded
/// candidate offsets from the fuzz bytes and calls the production join path
/// directly; unlike the scan pipeline it deliberately does not catch panics so
/// libFuzzer can report parser defects.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub fn fuzz_fragment_join(data: &[u8]) {
    use crate::image::fuzz_support::{bounded_u64, fragment_fuzz, MemSource};

    let data = fragment_fuzz(data);
    let source = MemSource::new(data.clone());
    let len = source.len();
    if len == 0 {
        return;
    }
    let opts = ScanOptions {
        types: FileType::all().to_vec(),
        fragment_recovery: true,
        max_size: data.len() as u64,
        max_work_per_candidate: 1024 * 1024,
        max_memory: 16 * 1024 * 1024,
        ..ScanOptions::default()
    };
    let budget = Arc::new(MemoryBudget::new(opts.max_memory));

    for (type_index, &kind) in FileType::all().iter().enumerate() {
        let candidate = Candidate {
            offset: 0,
            extent_end: len,
            extent_id: type_index,
            kind,
        };
        for attempt in 0..4usize {
            let base = 64 + (type_index * 4 + attempt) * 32;
            let cut = bounded_u64(fuzz_u64_at(&data, base), 1, len);
            let tail_start = bounded_u64(fuzz_u64_at(&data, base + 8), cut, len);
            let footer_end = bounded_u64(fuzz_u64_at(&data, base + 16), tail_start, len);
            let gap_clusters = fuzz_u64_at(&data, base + 24) % (DEFAULT_MAX_GAP_CLUSTERS + 1);
            let join = FragmentJoin {
                cut,
                tail_start,
                footer_end,
                gap_clusters,
                gap_matches: 0,
                png_oracle: (fuzz_u64_at(&data, base + 28) & 1) == 1,
            };
            let _ = try_fragment_join(&source, &candidate, &join, &opts, &budget, None);
        }
    }
}

/// Hidden fuzz entry point for the D-152 readers of image bytes that a join
/// attempt is never handed directly: the footer search with every footer
/// reader (ZIP end record, RAR end block, MP4 `moov` box, ...) and the length
/// a SQLite or MP4 head declares.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub fn fuzz_fragment_footers(data: &[u8]) {
    use crate::image::fuzz_support::{MemSource, MAX_FUZZ_PAYLOAD};

    // The input as it is, not padded to the fuzz payload size: the search
    // reads every byte it is given, and a padded megabyte of zeros would cost
    // each run milliseconds and find nothing.
    let data = data.get(..MAX_FUZZ_PAYLOAD).unwrap_or(data);
    let len = data.len() as u64;
    if len == 0 {
        return;
    }
    let pick = fuzz_u64_at(data, 0) % len;
    let source = MemSource::new(data.to_vec());
    let opts = ScanOptions {
        types: FileType::all().to_vec(),
        fragment_recovery: true,
        max_size: len,
        max_frag_candidates: 64,
        ..ScanOptions::default()
    };
    let budget = MemoryBudget::new(16 * 1024 * 1024);
    let mut footers = FooterWindow::new(&opts);
    let offsets = [0, pick];
    for (extent_id, kind) in FileType::all().into_iter().enumerate() {
        for offset in offsets {
            let request = FooterRequest {
                kind,
                from: offset,
                reach: len,
                extent_end: len,
                deadline: Instant::now() + Duration::from_secs(60),
            };
            footers.search(&source, &budget, &Stop::never(), &request);
            let candidate = Candidate {
                offset,
                extent_end: len,
                extent_id,
                kind,
            };
            let _ = declared_length(&source, &candidate, &opts);
        }
    }
}

/// Hidden fuzz entry point for the H-30 PNG CRC oracle helpers.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub fn fuzz_png_crc_oracle(data: &[u8]) {
    use crate::image::fuzz_support::fragment_fuzz;

    let data = fragment_fuzz(data);
    let Some(gap) = png_first_crc_gap(&data, data.len()) else {
        let _ = png_chunk_header_plausible(&data);
        return;
    };
    match gap {
        PngCrcGap::Broken {
            ctype,
            data_start,
            chunk_len,
            stored_crc,
            ..
        } => {
            let end = data_start.saturating_add(chunk_len).min(data.len());
            let prefix = data.get(data_start..end).unwrap_or(&[]);
            let stored = stored_crc.unwrap_or_else(|| fuzz_u64_at(&data, 0) as u32);
            let _ = png_split_chunk_crc_ok(&ctype, prefix, &[], stored);
            let _ = png_split_chunk_crc_ok(&ctype, &[], prefix, stored);
        }
        PngCrcGap::Boundary { last_chunk_end } => {
            let _ = png_chunk_header_plausible(data.get(last_chunk_end..).unwrap_or(&[]));
        }
    }
}

#[cfg(any(test, feature = "fuzzing"))]
fn fuzz_u64_at(data: &[u8], offset: usize) -> u64 {
    let mut bytes = [0u8; 8];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = data.get(offset + i).copied().unwrap_or(0);
    }
    u64::from_le_bytes(bytes)
}

// ---------------------------------------------------------------------------
// B-06: bounded bifragment gap carving
//
// A stitch is attempted only between two volume-cluster-aligned fragments.
// The head comes from a normal header candidate; the tail starts at a later
// cluster boundary and ends at a format footer, or where the head says the
// file ends (D-152, `kinds.rs`).  Every structurally complete join must pass
// the deep validator before it is accepted, so a stitched file can never be
// reported as verified on structural evidence alone.

#[derive(Debug, Clone, Copy)]
pub(super) struct FragmentJoin {
    /// Exclusive end of the head fragment (a cluster boundary).
    pub(super) cut: u64,
    /// Start of the tail fragment (a cluster boundary).
    pub(super) tail_start: u64,
    /// Exclusive end of the footer bytes.
    pub(super) footer_end: u64,
    /// Number of clusters skipped between the two fragments.
    pub(super) gap_clusters: u64,
    /// How many skipped clusters look like filler or another file's header.
    pub(super) gap_matches: u64,
    /// H-30: this gap was found by the PNG chunk-CRC/chunk-header oracle and
    /// must be tried before the weaker filler/header-only candidates.
    pub(super) png_oracle: bool,
}

impl FragmentJoin {
    /// Clusters between the fragments with no simple filler/header signal.
    /// Lower is better: a real split leaves filler, not ordinary file bytes.
    fn unexplained_gap(&self) -> u64 {
        self.gap_clusters.saturating_sub(self.gap_matches)
    }
}

pub(super) struct JoinAttempt {
    pub(super) data: Option<CarvedData>,
    pub(super) deep_checked: bool,
    pub(super) skipped_budget: Option<(u64, u64)>,
    pub(super) work_limit: Option<WorkLimit>,
}

const MAX_FRAG_ALTERNATIVES: u64 = 16;
const MAX_JOIN_ATTEMPTS_PER_HEAD: usize = 32;

struct FragmentHeadClassification {
    required: HashMap<(u64, FileType), bool>,
    force: HashMap<(u64, FileType), bool>,
    contiguous_hashes: HashMap<(u64, FileType), String>,
    /// H-30: PNG heads whose already-read bytes contain a chunk-CRC oracle gap.
    png_crc_heads: HashSet<(u64, FileType)>,
    /// D-621: the PNG chunk-CRC probes stopped at their allowance.
    png_crc_limit: bool,
}

/// Per head (offset, type): whether the head pass visits it.
pub(in crate::scan) type HeadFlags = HashMap<(u64, FileType), bool>;

/// What a carved file says about its head.
#[derive(Debug, Clone, Copy)]
pub(in crate::scan) struct HeadSigns {
    /// The head pass visits it, so a join may take the file's place.
    pub(in crate::scan) needs_probe: bool,
    /// The head is joined even if the carve decodes.
    forced: bool,
}

/// [`HeadSigns`] by the offset and type of the head.
pub(in crate::scan) type SignsByHead = HashMap<(u64, FileType), HeadSigns>;

/// Whether `file`, as it was carved, may be only the first fragment of a
/// split file. For a complete one this reads its bytes again.
pub(in crate::scan) fn head_signs(
    source: &dyn ImageSource,
    volumes: &[FsInfo],
    file: &CarvedData,
    stop: &Stop,
) -> HeadSigns {
    let (offset, kind) = (file.candidate.offset, file.candidate.kind);
    if !file.fragments.is_empty() || file.repaired || !kind.supports_fragment_join() {
        return HeadSigns {
            needs_probe: false,
            forced: false,
        };
    }
    if file.analysis.status(file.repaired) != Status::Complete {
        return HeadSigns {
            needs_probe: true,
            forced: true,
        };
    }
    // D-842: a split PDF is carved from its header to the `%%EOF` behind the
    // gap, so it looks complete; the full check that failed on it says that
    // it is not.
    if kind == FileType::Pdf && file.validation == Validation::Partial {
        return HeadSigns {
            needs_probe: true,
            forced: false,
        };
    }
    let cluster_size = volume_at(volumes, offset).map_or(0, |fs| fs.cluster_size);
    let suspicious = contiguous_range_has_gap(
        source,
        cluster_size,
        offset,
        file.output_len,
        gap_signal(kind),
        stop,
    ) || (kind == FileType::Pdf
        && (contiguous_range_has_multiple_footers(source, kind, offset, file.output_len, stop)
            || footer_follows_carve(
                source,
                &file.candidate,
                offset.saturating_add(file.output_len),
                stop,
            )));
    HeadSigns {
        needs_probe: suspicious,
        forced: suspicious && join_profile(kind).legacy,
    }
}

/// D-204/D-314: the PNG heads whose first bytes hold a chunk-CRC oracle gap.
/// Each probe reads up to [`png_oracle_cap`] bytes into one buffer charged to
/// `--max-memory`; a stop ends the probing.
///
/// D-505 (review N-S2): only the candidates the head pass can visit are
/// probed (in a volume, on a cluster boundary), the fragment stage's deadline
/// ends the probing (the head pass then reports the time limit), and it stops
/// once `--max-frag-candidates` heads are found: each costs the head pass a
/// work unit, so it could not try more.
///
/// D-621 (review R15): a probe is a work unit too. Only the PNG candidates
/// the head pass would otherwise skip are probed (a PNG head that needs a
/// probe anyway is forced, so the oracle changes nothing for it), and at most
/// `--max-frag-candidates` probes are made: their own allowance, so that clean
/// PNGs cannot use up the units of the heads and joins. The second value says
/// that the allowance ran out (the stage then reports its candidate limit).
pub(in crate::scan) fn png_crc_join_heads(
    source: &dyn ImageSource,
    (candidates, volumes, required): (&[Candidate], &[FsInfo], &HeadFlags),
    (opts, stop, deadline): (&ScanOptions, &Stop, Instant),
    budget: &MemoryBudget,
    warnings: &mut Vec<Warning>,
) -> (HashSet<(u64, FileType)>, bool) {
    let probed = |cand: &&Candidate| {
        cand.kind == FileType::Png
            && !required
                .get(&(cand.offset, cand.kind))
                .copied()
                .unwrap_or(true)
            && volume_at(volumes, cand.offset)
                .is_some_and(|fs| is_cluster_boundary(cand.offset, fs))
    };
    if opts.validate != ValidationMode::Decode || !candidates.iter().any(|cand| probed(&cand)) {
        return (HashSet::new(), false);
    }
    let cap = png_oracle_cap(budget);
    let mut head = Vec::new();
    let charged = budget
        .try_reserve(cap, "reading PNG heads for CRC joins")
        .unwrap_or(false);
    if !charged
        || head
            .try_reserve_exact(usize::try_from(cap).unwrap_or(usize::MAX))
            .is_err()
    {
        if charged {
            budget.release(cap);
        }
        warnings.push(Warning::new(
            "FRAGMENT_RECOVERY_SKIPPED",
            "--max-memory cannot hold a PNG head now, so PNG heads were not checked for a \
             chunk-CRC join (raise --max-memory to check them)",
        ));
        return (HashSet::new(), false);
    }
    let _guard = BudgetGuard::assume(budget, cap);
    let mut found = HashSet::new();
    for (probes, cand) in candidates.iter().filter(probed).enumerate() {
        if stop.check() || Instant::now() >= deadline {
            break;
        }
        if probes >= opts.max_frag_candidates {
            return (found, true);
        }
        if png_head_needs_crc_join(source, cand, opts, (&mut head, cap)) {
            found.insert((cand.offset, cand.kind));
        }
    }
    (found, false)
}

fn classify_fragment_heads(
    source: &dyn ImageSource,
    candidates: &[Candidate],
    (kept, volumes, signs): (&[CarvedData], &[FsInfo], &SignsByHead),
    (opts, stop, deadline): (&ScanOptions, &Stop, Instant),
    (budget, warnings): (&MemoryBudget, &mut Vec<Warning>),
) -> FragmentHeadClassification {
    let mut required: HashMap<(u64, FileType), bool> = candidates
        .iter()
        .map(|cand| ((cand.offset, cand.kind), true))
        .collect();
    // A suspicious contiguous carve is still a B-06 head even if the legacy
    // deep validator labels it `verified`: an interleaved splice can contain a
    // valid selected revision and a valid startxref while its bytes are wrong.
    // D-152: only JPEG, PNG and PDF force a head that deep-validates; the
    // other types never replace a carve that is as valid as its format gets.
    let mut force: HashMap<(u64, FileType), bool> = candidates
        .iter()
        .map(|cand| ((cand.offset, cand.kind), join_profile(cand.kind).legacy))
        .collect();
    for file in kept {
        let key = (file.candidate.offset, file.candidate.kind);
        let known = signs.get(&key).copied();
        let signs = known.unwrap_or_else(|| head_signs(source, volumes, file, stop));
        required.insert(key, signs.needs_probe);
        force.insert(key, signs.forced);
    }
    // Reuse the digest already computed by the carve stage for unchanged
    // contiguous outputs. Duplicate copies then need no second read, hash or
    // decode, which keeps an ordinary image cheap while still deep-validating
    // every distinct head.
    let contiguous_hashes: HashMap<(u64, FileType), String> = kept
        .iter()
        .filter(|file| {
            !file.repaired
                && file.fragments.is_empty()
                && matches!(
                    file.payload,
                    PayloadSpec::Range { offset, len }
                        if offset == file.candidate.offset && len == file.output_len
                )
        })
        .map(|file| {
            (
                (file.candidate.offset, file.candidate.kind),
                file.sha256.clone(),
            )
        })
        .collect();
    let (png_crc_heads, png_crc_limit) = if opts.fragment_recovery {
        png_crc_join_heads(
            source,
            (candidates, volumes, &required),
            (opts, stop, deadline),
            budget,
            warnings,
        )
    } else {
        (HashSet::new(), false)
    };
    FragmentHeadClassification {
        required,
        force,
        contiguous_hashes,
        png_crc_heads,
        png_crc_limit,
    }
}

pub(super) struct FragmentScanState {
    started: Instant,
    panicked: HashSet<(u64, FileType)>,
    pub(super) successes: Vec<CarvedData>,
    pub(super) successful_keys: HashSet<(u64, FileType)>,
    pub(super) seen_hashes: HashSet<String>,
    pub(super) work_units: usize,
    candidate_limit: bool,
    pub(super) time_limit: bool,
    /// D-261: image reassembly stopped at its wall-clock deadline, so what it
    /// joined depends on the machine's speed.
    pub(super) image_time_limit: bool,
    /// D-267: joins that failed with a non-fatal error (a read error, a
    /// budget wait that stopped) and were skipped.
    join_errors: u64,
    pub(super) work_limits: Vec<WorkLimit>,
    validated_heads: HashMap<(FileType, String), bool>,
}

impl FragmentScanState {
    pub(super) fn new(
        started: Instant,
        kept: &[CarvedData],
        opts: &ScanOptions,
        internal_errors: &[InternalError],
    ) -> Self {
        // A candidate that already panicked in the carve stage is not probed a
        // second time; the single contained panic is enough evidence for the run.
        let panicked = internal_errors
            .iter()
            .map(|error| (error.offset, error.file_type))
            .collect();
        let seen_hashes = if opts.dedupe_hashes {
            kept.iter().map(|f| f.sha256.clone()).collect()
        } else {
            HashSet::new()
        };
        Self {
            started,
            panicked,
            successes: Vec::new(),
            successful_keys: HashSet::new(),
            seen_hashes,
            work_units: 0,
            candidate_limit: false,
            time_limit: false,
            image_time_limit: false,
            join_errors: 0,
            work_limits: Vec::new(),
            validated_heads: HashMap::new(),
        }
    }

    pub(super) fn work_budget(&self, opts: &ScanOptions) -> usize {
        // H-29: work units are authoritative. One head probe and one join
        // attempt each consume one unit of `--max-frag-candidates`. Wall-clock
        // time is only a safety net and is reported as nondeterministic.
        opts.max_frag_candidates
    }

    pub(super) fn work_exhausted(&mut self, budget: usize) -> bool {
        if self.work_units >= budget {
            self.candidate_limit = true;
            true
        } else {
            false
        }
    }

    pub(super) fn time_exhausted(&mut self, opts: &ScanOptions) -> bool {
        if self.started.elapsed() >= opts.frag_time_limit {
            self.time_limit = true;
            true
        } else {
            false
        }
    }

    /// H-39: absolute deadline for the fragment stage. Inner loops consult it
    /// so one head cannot overshoot the wall-clock safety net. D-724: image
    /// reassembly shares it.
    pub(super) fn deadline(&self, opts: &ScanOptions) -> Instant {
        self.started + opts.frag_time_limit
    }
}

/// Shared inputs for the probe of each candidate. Mutable outputs stay
/// explicit at the call site so work-budget and warning provenance remain
/// auditable.
#[derive(Clone, Copy)]
struct FragmentProbeCtx<'a> {
    source: &'a dyn ImageSource,
    volumes: &'a [FsInfo],
    opts: &'a ScanOptions,
    budget: &'a Arc<MemoryBudget>,
    stop: &'a Stop,
    classification: &'a FragmentHeadClassification,
}

/// What the probe of one candidate says.
enum Probed<'a> {
    /// It may be the first fragment of a file in this volume.
    Head(&'a FsInfo),
    NoHead,
    /// A stop or a limit of the stage was reached before the probe.
    Ended,
}

/// Whether a candidate is a head to join. One that decodes as it is, is not.
fn probe_fragment_head<'a>(
    ctx: &FragmentProbeCtx<'a>,
    cand: &Candidate,
    state: &mut FragmentScanState,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> Result<Probed<'a>> {
    let FragmentProbeCtx {
        source,
        volumes,
        opts,
        budget,
        stop,
        classification,
    } = *ctx;
    if stop.check() {
        return Ok(Probed::Ended);
    }
    let key = (cand.offset, cand.kind);
    let png_crc = classification.png_crc_heads.contains(&key);
    let required = classification.required.get(&key).copied().unwrap_or(true);
    if state.panicked.contains(&key) || !cand.kind.supports_fragment_join() {
        return Ok(Probed::NoHead);
    }
    if !required && !png_crc {
        return Ok(Probed::NoHead);
    }
    let volume = volume_at(volumes, cand.offset);
    let Some(fs) = volume.filter(|fs| is_cluster_boundary(cand.offset, fs)) else {
        return Ok(Probed::NoHead);
    };
    let known_hash = classification.contiguous_hashes.get(&key);
    let cached = known_hash
        .and_then(|hash| state.validated_heads.get(&(cand.kind, hash.clone())))
        .copied();
    let probe = if let Some(deep_valid) = cached {
        HeadProbe {
            deep_valid,
            skipped_budget: None,
            work_limit: None,
        }
    } else {
        // D-811: a limit is reached by a probe that is needed, not by the
        // candidates that need none.
        if state.work_exhausted(state.work_budget(opts)) || state.time_exhausted(opts) {
            return Ok(Probed::Ended);
        }
        state.work_units += 1;
        match catch_unwind(AssertUnwindSafe(|| {
            deep_validate_head(
                source,
                cand,
                opts,
                budget,
                stop,
                &mut state.validated_heads,
                known_hash.map(String::as_str),
            )
        })) {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                if opts.verbose {
                    crate::ui::negative(format_args!(
                        "fragment recovery: head at {} failed: {e}",
                        cand.offset
                    ));
                }
                if super::budget::is_fatal(&e) {
                    return Err(e);
                }
                return Ok(Probed::NoHead);
            }
            Err(payload) => {
                internal_errors.push(InternalError {
                    offset: cand.offset,
                    file_type: cand.kind,
                    message: panic_message(payload.as_ref()),
                });
                return Ok(Probed::NoHead);
            }
        }
    };
    if let Some((offset, needed)) = probe.skipped_budget {
        warnings.push(Warning::new(
            "CANDIDATE_SKIPPED_BUDGET",
            format!(
                "fragment recovery: head at byte {} needs {} which exceeds --max-memory {}",
                offset,
                human_size(needed),
                human_size(budget.limit())
            ),
        ));
    }
    let limited = probe.skipped_budget.is_some() || probe.work_limit.is_some();
    state.work_limits.extend(probe.work_limit);
    // A clean contiguous copy that deep-validates is not a fragmented head; a
    // budget-limited probe cannot safely be classified either way. A
    // suspicious splice remains a head even when deep validation accepts its
    // selected revision.
    let forced = classification.force.get(&key).copied().unwrap_or(false);
    if limited || (probe.deep_valid && !forced && !png_crc) {
        return Ok(Probed::NoHead);
    }
    Ok(Probed::Head(fs))
}

/// The footers to look for behind a head.
///
/// D-810: a joined file is at most `--max-size` long without its gap, and its
/// tail lies in the head's extent, so no footer behind either end can be used.
/// Its tail starts two clusters behind the head at the earliest, but the
/// marker of a footer may begin in the gap, when that ends in the same bytes:
/// a PNG `IEND` chunk starts with zeros, and most gaps hold nothing else.
fn footer_request(
    cand: &Candidate,
    fs: &FsInfo,
    opts: &ScanOptions,
    deadline: Instant,
) -> FooterRequest {
    let clusters = |count: u64| fs.cluster_size.saturating_mul(count);
    let reach = cand
        .offset
        .saturating_add(opts.max_size)
        .saturating_add(clusters(opts.max_gap));
    FooterRequest {
        kind: cand.kind,
        from: cand
            .offset
            .saturating_add(clusters(2))
            .saturating_sub(FOOTER_LOOKAHEAD),
        reach: reach.min(cand.extent_end),
        extent_end: cand.extent_end,
        deadline,
    }
}

/// Shared inputs for one head's bounded B-06 join attempts. Mutable outputs
/// remain explicit so the attempt, warning and panic order is unchanged.
#[derive(Clone, Copy)]
pub(super) struct FragmentJoinCtx<'a> {
    pub(super) source: &'a dyn ImageSource,
    pub(super) cand: &'a Candidate,
    pub(super) fs: &'a FsInfo,
    /// The footers that a tail can end at; see [`footer_request`].
    footers: &'a [u64],
    /// D-152: the length of the file, from a head that declares it. Such a
    /// head needs no footer, and a footer would only repeat the same file with
    /// a longer tail.
    declared: Option<u64>,
    pub(super) extents: &'a [Extent],
    pub(super) opts: &'a ScanOptions,
    pub(super) budget: &'a Arc<MemoryBudget>,
    pub(super) stop: &'a Stop,
    /// H-39: fragment-stage wall-clock safety net shared by the inner loops.
    pub(super) frag_deadline: Instant,
    /// What is known about the clusters behind the head.
    gap_flags: &'a RefCell<GapFlagWindow>,
}

#[derive(Default)]
struct JoinAttemptState {
    work_budget: usize,
    checks: u64,
    alternatives: u64,
    head_attempts: usize,
    first_success: Option<CarvedData>,
    /// The stitch that produced `first_success`.
    first_join: Option<FragmentJoin>,
    oracle_results: Vec<(FragmentJoin, JoinAlternative)>,
    /// D-624 (review R18): the bytes of every oracle result, so a stitch
    /// with the bytes of one already kept is the same solution.
    oracle_hashes: HashSet<String>,
    /// D-152: accepted stitches of a type that is checked for a second
    /// solution, one per distinct result and as well explained as the best.
    solutions: Vec<(FragmentJoin, JoinAlternative)>,
    solution_hashes: HashSet<String>,
    best_unexplained: Option<u64>,
    /// D-840: the last footer, behind the junction of `first_join`, whose
    /// stitch did not pass.
    failed_later_footer: Option<u64>,
}

/// D-840: two stitches that cut the head at the same byte and take the same
/// tail, which may still end at different footers.
fn same_junction(a: &FragmentJoin, b: &FragmentJoin) -> bool {
    a.cut == b.cut && a.tail_start == b.tail_start && a.gap_clusters == b.gap_clusters
}

impl JoinAttemptState {
    fn new(work_budget: usize) -> Self {
        Self {
            work_budget,
            ..Self::default()
        }
    }

    /// Keep the first stitch that produced new bytes as the head's result,
    /// together with the stitch itself, so its evidence describes its bytes.
    fn note_success(&mut self, join: &FragmentJoin, data: CarvedData) {
        if self.first_success.is_none() {
            self.first_join = Some(*join);
            self.first_success = Some(data);
        }
    }

    /// D-152: note an accepted stitch of a type that is checked for a second
    /// solution. A stitch whose gap is worse explained than the best one
    /// cannot make the best one ambiguous, and a stitch with the bytes of one
    /// already noted is the same solution.
    fn note_solution(&mut self, join: &FragmentJoin, data: &CarvedData, latest_footer: bool) {
        let unexplained = join.unexplained_gap();
        if self.best_unexplained.is_some_and(|best| unexplained > best) {
            return;
        }
        self.best_unexplained = Some(unexplained);
        // D-840: a later revision behind the same junction replaces the
        // earlier one; it is the same solution, read further.
        if latest_footer {
            let solution_hashes = &mut self.solution_hashes;
            self.solutions.retain(|(noted, row)| {
                let older = same_junction(noted, join) && noted.footer_end < join.footer_end;
                if older {
                    solution_hashes.remove(&row.sha256);
                }
                !older
            });
        }
        if self.solution_hashes.insert(data.sha256.clone())
            && self.solutions.len() < MAX_FRAG_ALTERNATIVES as usize
        {
            self.solutions.push((
                *join,
                JoinAlternative {
                    cut: join.cut,
                    tail_start: join.tail_start,
                    gap_clusters: join.gap_clusters,
                    sha256: data.sha256.clone(),
                    validity: data.validity,
                },
            ));
        }
    }

    /// H-30: note a deep-validated PNG chunk-CRC stitch. D-624 (review
    /// R18): keyed by the generated bytes alone: a different cut and gap
    /// that produce the same output are not a second solution.
    fn note_oracle(&mut self, join: &FragmentJoin, data: &CarvedData) {
        if self.oracle_hashes.insert(data.sha256.clone())
            && self.oracle_results.len() < MAX_FRAG_ALTERNATIVES as usize
        {
            self.oracle_results.push((
                *join,
                JoinAlternative {
                    cut: join.cut,
                    tail_start: join.tail_start,
                    gap_clusters: join.gap_clusters,
                    sha256: data.sha256.clone(),
                    validity: data.validity,
                },
            ));
        }
    }

    fn limit_reached(&self, ctx: &FragmentJoinCtx<'_>, state: &mut FragmentScanState) -> bool {
        ctx.stop.check()
            || state.work_exhausted(self.work_budget)
            || self.head_attempts >= MAX_JOIN_ATTEMPTS_PER_HEAD
            || state.time_exhausted(ctx.opts)
    }

    fn done(&self) -> bool {
        self.alternatives >= MAX_FRAG_ALTERNATIVES
            || self.head_attempts >= MAX_JOIN_ATTEMPTS_PER_HEAD
    }
}

fn run_join_attempt(
    ctx: &FragmentJoinCtx<'_>,
    state: &mut FragmentScanState,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
    join: &FragmentJoin,
    attempt: &mut JoinAttemptState,
) -> Result<()> {
    let FragmentJoinCtx {
        source,
        cand,
        opts,
        budget,
        stop,
        ..
    } = *ctx;
    state.work_units += 1;
    attempt.head_attempts += 1;
    let outcome = match catch_unwind(AssertUnwindSafe(|| {
        try_fragment_join(source, cand, join, opts, budget, Some(stop))
    })) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            if opts.verbose {
                crate::ui::negative(format_args!(
                    "fragment recovery: join at {} failed: {e}",
                    cand.offset
                ));
            }
            if super::budget::is_fatal(&e) {
                return Err(e);
            }
            state.join_errors = state.join_errors.saturating_add(1);
            return Ok(());
        }
        Err(payload) => {
            internal_errors.push(InternalError {
                offset: cand.offset,
                file_type: cand.kind,
                message: panic_message(payload.as_ref()),
            });
            return Ok(());
        }
    };
    if outcome.deep_checked {
        attempt.checks += 1;
    }
    if let Some(limit) = outcome.work_limit {
        state.work_limits.push(limit);
    }
    if let Some((offset, needed)) = outcome.skipped_budget {
        warnings.push(Warning::new(
            "CANDIDATE_SKIPPED_BUDGET",
            format!(
                "fragment recovery: candidate at byte {} needs {} which exceeds --max-memory {}",
                offset,
                human_size(needed),
                human_size(budget.limit())
            ),
        ));
    }
    let profile = join_profile(cand.kind);
    // D-840: whether this stitch reads the result of the head further, to a
    // later footer behind the same junction.
    let later = profile.latest_footer
        && attempt
            .first_join
            .is_some_and(|first| same_junction(&first, join) && join.footer_end > first.footer_end);
    let Some(mut data) = outcome.data else {
        if later {
            attempt.failed_later_footer = attempt.failed_later_footer.max(Some(join.footer_end));
        }
        return Ok(());
    };
    attempt.alternatives = attempt.alternatives.saturating_add(1);
    if join.png_oracle && data.validity == Validity::Verified {
        attempt.note_oracle(join, &data);
    }
    if profile.ambiguity.is_some() {
        attempt.note_solution(join, &data, profile.latest_footer);
    }
    if !state.seen_hashes.insert(data.sha256.clone()) {
        return Ok(());
    }
    data.checks = Some(attempt.checks);
    data.alternatives = Some(attempt.alternatives);
    if later {
        if let Some(older) = attempt.first_success.take() {
            state.seen_hashes.remove(&older.sha256);
        }
        attempt.first_join = Some(*join);
        attempt.first_success = Some(data);
        return Ok(());
    }
    attempt.note_success(join, data);
    Ok(())
}

/// D-840: a later footer behind the junction of the result did not pass, so
/// the file may end at an older revision. That is said, and the result is not
/// `verified`.
fn note_older_revision(data: &mut CarvedData, kept_footer: Option<u64>, failed: Option<u64>) {
    if failed <= kept_footer || failed.is_none() {
        return;
    }
    data.validation_checks.push(ValidationCheck::new(
        "later_revision",
        None,
        "a later %%EOF behind the same junction did not pass, so a later update of the document may be missing",
    ));
    if data.validity == Validity::Verified {
        data.validity = Validity::Structural;
    }
}

fn attempt_head_joins(
    ctx: &FragmentJoinCtx<'_>,
    state: &mut FragmentScanState,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> Result<Option<CarvedData>> {
    let FragmentJoinCtx {
        source,
        cand,
        fs,
        footers,
        declared,
        extents,
        opts,
        budget,
        stop,
        frag_deadline,
        gap_flags,
    } = *ctx;
    if declared.is_none() && footers.is_empty() {
        return Ok(None);
    }
    let joins = candidate_joins(
        &CandidateJoinsCtx {
            source,
            cand,
            fs,
            extents,
            opts,
            budget: budget.as_ref(),
            stop,
            frag_deadline,
            gap_flags,
            declared,
        },
        footers,
    )?;
    // D-723 (review P10): the enumeration ends at the fragment deadline
    // without saying so; when it has passed, the list may be cut short (or
    // empty, so the join loop below never asks), and the stage is timed out.
    state.time_exhausted(opts);
    // H-30: a PNG CRC hit is only an oracle, not proof. Keep every distinct
    // deep-validated `(cut, gap)` solution so two good-looking joins cannot be
    // collapsed into a silent first-success `verified` result.
    let oracle_joins = joins.iter().filter(|join| join.png_oracle).count();
    let mut attempt = JoinAttemptState::new(state.work_budget(opts));
    for join in joins {
        if attempt.limit_reached(ctx, state) {
            break;
        }
        run_join_attempt(ctx, state, warnings, internal_errors, &join, &mut attempt)?;
        if attempt.done() {
            break;
        }
    }
    if oracle_joins > 0 {
        return Ok(finish_oracle_join(attempt));
    }
    if let Some(rule) = join_profile(cand.kind).ambiguity {
        let kept_footer = attempt.first_join.map(|join| join.footer_end);
        let failed = attempt.failed_later_footer;
        let mut data = finish_ambiguous_join(rule, attempt);
        if let Some(data) = data.as_mut() {
            note_older_revision(data, kept_footer, failed);
        }
        return Ok(data);
    }
    match attempt.first_success {
        Some(mut data) => {
            data.alternatives = Some(attempt.alternatives);
            Ok(Some(data))
        }
        None => Ok(None),
    }
}

/// Choose the single H-30 report row for one PNG head. A unique deep-validated
/// `(cut, gap)` result remains `verified`; two or more are downgraded to
/// `suspect` and keep equally ranked alternatives without guessing a winner.
///
/// D-176 (M3): the evidence is that of the stitch whose bytes are emitted
/// (`first_join`), and a successful stitch is kept even when no oracle
/// stitch verified.  Emitted bytes that no oracle stitch produced make the
/// result ambiguous.
fn finish_oracle_join(attempt: JoinAttemptState) -> Option<CarvedData> {
    let JoinAttemptState {
        oracle_results: results,
        first_success,
        first_join,
        alternatives,
        checks,
        ..
    } = attempt;
    let mut data = first_success?;
    data.alternatives = Some(alternatives);
    if results.is_empty() {
        return Some(data);
    }
    // H-30 never changes a result that was not deeply decoded. In particular,
    // a structure-mode legacy join must keep its old `verified` contract.
    if data.validation != Validation::Decoded || data.validity != Validity::Verified {
        return Some(data);
    }
    let join = first_join?;
    let mut rows: Vec<JoinAlternative> = results.into_iter().map(|(_, row)| row).collect();
    if !rows.iter().any(|row| row.sha256 == data.sha256) {
        rows.insert(
            0,
            JoinAlternative {
                cut: join.cut,
                tail_start: join.tail_start,
                gap_clusters: join.gap_clusters,
                sha256: data.sha256.clone(),
                validity: data.validity,
            },
        );
    }
    let unique = rows.len() == 1;
    data.join = Some(JoinEvidence {
        method: "png_chunk_crc".to_string(),
        cut: join.cut,
        tail_start: join.tail_start,
        gap_clusters: join.gap_clusters,
        unique,
    });
    if !unique {
        let count = rows.len();
        // Ordered candidate generation is deterministic; list the rows in a
        // stable order without guessing a winner among them.
        rows.sort_by(|a, b| {
            (a.cut, a.gap_clusters, a.tail_start, &a.sha256).cmp(&(
                b.cut,
                b.gap_clusters,
                b.tail_start,
                &b.sha256,
            ))
        });
        data.join_alternatives = Some(rows);
        data.validity = Validity::Suspect;
        data.validation = Validation::Structure;
        data.validation_checks.push(ValidationCheck::new(
            "png_crc_join_ambiguous",
            Some(false),
            format!("{count} deep-validated PNG chunk-CRC joins"),
        ));
    }
    data.checks = Some(checks);
    Some(data)
}

/// D-152: the report row for a head of a type that is checked for a second
/// solution (SQLite, MP4). One solution is the result, with the evidence that
/// proved it. Two or more with different bytes cannot be told apart: the best
/// ranked is kept as `suspect` with every alternative listed, as H-30 does for
/// PNG, and no winner is guessed.
fn finish_ambiguous_join(rule: Ambiguity, attempt: JoinAttemptState) -> Option<CarvedData> {
    let JoinAttemptState {
        solutions,
        first_success,
        first_join,
        alternatives,
        checks,
        ..
    } = attempt;
    let mut data = first_success?;
    // The evidence is that of the stitch whose bytes are emitted. That stitch
    // is missing from `solutions` when its bytes had already been emitted for
    // another head when it was first found, so a worse explained stitch (or
    // one past the list's bound) became the result: it is then listed too,
    // and the result is not unique.
    let join = first_join?;
    let mut rows: Vec<JoinAlternative> = solutions.into_iter().map(|(_, row)| row).collect();
    if !rows.iter().any(|row| row.sha256 == data.sha256) {
        rows.insert(
            0,
            JoinAlternative {
                cut: join.cut,
                tail_start: join.tail_start,
                gap_clusters: join.gap_clusters,
                sha256: data.sha256.clone(),
                validity: data.validity,
            },
        );
    }
    let unique = rows.len() == 1;
    data.join = Some(JoinEvidence {
        method: rule.method.to_string(),
        cut: join.cut,
        tail_start: join.tail_start,
        gap_clusters: join.gap_clusters,
        unique,
    });
    if !unique {
        data.validation_checks.push(ValidationCheck::new(
            rule.check,
            Some(false),
            format!(
                "{} different {} stitches pass validation",
                rows.len(),
                rule.format
            ),
        ));
        data.join_alternatives = Some(rows);
        data.validity = Validity::Suspect;
        data.validation = Validation::Structure;
    }
    data.checks = Some(checks);
    data.alternatives = Some(alternatives);
    Some(data)
}

fn append_fragment_warnings(state: &FragmentScanState, warnings: &mut Vec<Warning>) {
    if let Some(&(offset, kind, examined, limit)) = state.work_limits.first() {
        warnings.push(Warning::new(
            "WORK_LIMIT",
            format!(
                "{} fragment-recovery probe(s)/join(s) exceeded --max-work-per-candidate {} bytes; first at byte {} ({}) examined {} bytes",
                state.work_limits.len(),
                limit,
                offset,
                kind.label(),
                examined
            ),
        ));
    }
    if state.candidate_limit {
        warnings.push(Warning::new(
            "FRAGMENT_CANDIDATE_LIMIT",
            "fragment recovery stopped after reaching the --fragment-max-candidates work budget",
        ));
    }
    if state.time_limit {
        warnings.push(Warning::new(
            "FRAGMENT_TIME_LIMIT",
            "fragment recovery stopped after reaching the --fragment-time-limit time limit",
        ));
    }
    if state.join_errors > 0 {
        warnings.push(Warning::new(
            "FRAGMENT_JOIN_FAILED",
            format!(
                "{} fragment join(s) failed with an error and were skipped; \
                 --verbose names each one",
                state.join_errors
            ),
        ));
    }
}

fn finalize_fragment_files(
    mut kept: Vec<CarvedData>,
    mut state: FragmentScanState,
    verified_only: bool,
) -> FragmentResult {
    let mut successes = std::mem::take(&mut state.successes);
    // D-841: a PDF carved without a join that passes the full check is a
    // whole file. A stitch from its head is a second reading of the image,
    // not a better one of the same file: it is kept beside the whole file as
    // `suspect`, and the whole file stays.
    let whole: HashMap<(u64, FileType), String> = kept
        .iter()
        .filter(|f| is_whole_pdf(f, &state))
        .map(|f| ((f.candidate.offset, f.candidate.kind), f.sha256.clone()))
        .collect();
    let mut beside: HashSet<(u64, FileType)> = HashSet::new();
    successes.retain_mut(|f| {
        let key = (f.candidate.offset, f.candidate.kind);
        // A stitch with the bytes of the whole file takes its place, as any
        // join does, and says how the pieces lie.
        if whole.get(&key).is_none_or(|hash| *hash == f.sha256) {
            return true;
        }
        mark_beside_whole_file(f);
        beside.insert(key);
        !verified_only
    });
    if verified_only {
        super::filter::drop_unverified_replacements(&kept, &mut successes, |a, b| a == b);
    }
    let replaced: HashSet<(u64, FileType)> = successes
        .iter()
        .map(|f| (f.candidate.offset, f.candidate.kind))
        .filter(|key| !beside.contains(key))
        .collect();
    kept.retain(|f| !replaced.contains(&(f.candidate.offset, f.candidate.kind)));
    kept.extend(successes);
    kept.sort_by_key(|f| (f.candidate.offset, f.candidate.kind as u8));
    FragmentResult {
        files: kept,
        nondeterministic_stop: state.time_limit || state.image_time_limit,
    }
}

/// D-841: a PDF carved in one piece whose full check passed, here or when
/// the fragment pass probed its head.
fn is_whole_pdf(file: &CarvedData, state: &FragmentScanState) -> bool {
    file.candidate.kind == FileType::Pdf
        && file.fragments.is_empty()
        && !file.repaired
        && (file.validation == Validation::Decoded
            || state
                .validated_heads
                .get(&(FileType::Pdf, file.sha256.clone()))
                .copied()
                .unwrap_or(false))
}

fn mark_beside_whole_file(file: &mut CarvedData) {
    file.validity = Validity::Suspect;
    file.validation = Validation::Structure;
    file.validation_checks.push(ValidationCheck::new(
        "pdf_join_beside_whole_file",
        Some(false),
        "the carve from the same start without a join is a whole PDF that passes the full check; \
         this join is a second reading of the image",
    ));
}

/// Shared inputs for the whole B-06 pass. The owned `kept` vector and mutable
/// diagnostics stay explicit so replacement and warning order are unchanged.
#[derive(Clone, Copy)]
pub(super) struct FragmentRecoveryCtx<'a> {
    pub(super) source: &'a dyn ImageSource,
    pub(super) candidates: &'a [Candidate],
    pub(super) extents: &'a [Extent],
    pub(super) volumes: &'a [FsInfo],
    pub(super) opts: &'a ScanOptions,
    pub(super) budget: &'a Arc<MemoryBudget>,
    pub(super) stop: &'a Stop,
    /// What is known already about the heads of carved files.
    pub(super) signs: &'a SignsByHead,
}

/// What the fragment pass knows about the image behind the current head,
/// together with its budget charge.
///
/// D-502: dropping it frees the memory first and only then returns the bytes
/// to the budget, also when the pass ends early with an error.
struct BehindHead<'a> {
    gap_flags: RefCell<GapFlagWindow>,
    footers: FooterWindow,
    budget: &'a MemoryBudget,
}

impl<'a> BehindHead<'a> {
    fn new(budget: &'a MemoryBudget, opts: &ScanOptions) -> Self {
        Self {
            gap_flags: RefCell::new(GapFlagWindow::default()),
            footers: FooterWindow::new(opts),
            budget,
        }
    }
}

impl Drop for BehindHead<'_> {
    fn drop(&mut self) {
        self.gap_flags.get_mut().clear(self.budget);
        self.footers.clear(self.budget);
    }
}

pub(super) fn recover_fragments(
    ctx: &FragmentRecoveryCtx<'_>,
    kept: Vec<CarvedData>,
    warnings: &mut Vec<Warning>,
    internal_errors: &mut Vec<InternalError>,
) -> Result<FragmentResult> {
    let FragmentRecoveryCtx {
        source,
        candidates,
        extents,
        volumes,
        opts,
        budget,
        stop,
        signs,
    } = *ctx;
    let started = Instant::now();
    if volumes.is_empty() {
        warnings.push(Warning::new(
            "FRAGMENT_RECOVERY_SKIPPED",
            "fragment recovery needs a detected volume with cluster boundaries; no fragments were joined",
        ));
        return Ok(FragmentResult {
            files: kept,
            nondeterministic_stop: false,
        });
    }
    let classification = classify_fragment_heads(
        source,
        candidates,
        (&kept, volumes, signs),
        (opts, stop, started + opts.frag_time_limit),
        (budget, warnings),
    );
    let mut state = FragmentScanState::new(started, &kept, opts, internal_errors);
    state.candidate_limit |= classification.png_crc_limit;
    let probe_ctx = FragmentProbeCtx {
        source,
        volumes,
        opts,
        budget,
        stop,
        classification: &classification,
    };
    // D-811: one head after the other in image order. The work units reach as
    // many whole heads as they can, instead of being spent on the probes of
    // heads that are then not joined, and an ordinary image without a head
    // never pays for the footer search.
    let mut behind = BehindHead::new(budget, opts);
    for cand in candidates {
        let fs = match probe_fragment_head(&probe_ctx, cand, &mut state, warnings, internal_errors)?
        {
            Probed::Head(fs) => fs,
            Probed::NoHead => continue,
            Probed::Ended => break,
        };
        let profile = join_profile(cand.kind);
        let declared = if profile.declared {
            declared_length(source, cand, opts)
        } else {
            None
        };
        let frag_deadline = state.deadline(opts);
        let footers = if profile.footer && declared.is_none() {
            let request = footer_request(cand, fs, opts, frag_deadline);
            behind.footers.search(source, budget, stop, &request)
        } else {
            &[]
        };
        let join_ctx = FragmentJoinCtx {
            source,
            cand,
            fs,
            footers,
            declared,
            extents,
            opts,
            budget,
            stop,
            frag_deadline,
            gap_flags: &behind.gap_flags,
        };
        let joined = match attempt_head_joins(&join_ctx, &mut state, warnings, internal_errors)? {
            Some(data) => Some(data),
            None => png_chain::attempt_png_chain(&join_ctx, &mut state, warnings, internal_errors)?,
        };
        if let Some(data) = joined {
            state.successful_keys.insert((cand.offset, cand.kind));
            state.successes.push(data);
        }
    }
    if let Some(reason) = behind.footers.failure() {
        warnings.push(Warning::new(
            "FRAGMENT_FOOTER_SCAN_FAILED",
            format!(
                "fragment recovery did not look for footers everywhere: {reason}; a file that \
                 ends there was not joined"
            ),
        ));
    }
    // D-502: the memory is freed before its charge goes back to the budget, so
    // image reassembly cannot reserve what is still held.
    drop(behind);
    // D-155: the JPEG and PNG heads left over, reassembled by boundary score.
    if opts.image_reassembly {
        let reassembly = super::prob_images::ReassemblyCtx {
            source,
            candidates,
            extents,
            volumes,
            opts,
            budget,
            stop,
        };
        super::prob_images::reassemble_images(
            &reassembly,
            &kept,
            &mut state,
            warnings,
            internal_errors,
        )?;
    }
    append_fragment_warnings(&state, warnings);
    Ok(finalize_fragment_files(kept, state, opts.verified_only))
}
