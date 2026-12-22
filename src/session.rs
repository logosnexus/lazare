#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
//! Save and resume the result of header discovery (`--save-session`,
//! `--resume`).
//!
//! Finding header candidates reads the whole planned image; carving, scoring
//! and validating them reads only the candidates.  A session keeps the first
//! stage's answer so a second look at the same image (a different `--min-score`,
//! `--validate decode`, `--repair`, `--min-size`, ...) starts at the second
//! stage.
//!
//! A session file is read as untrusted input.  It is accepted only when it was
//! written by the same tool version for the same image and the same discovery
//! settings, every candidate lies inside the planned extents, and the first
//! bytes recorded for each candidate are still what the image holds there.
//! The image fingerprint and those prefixes catch the wrong image or a changed
//! one; they are a consistency check, not protection against someone who can
//! rewrite both the session and the image.

use crate::io::{read_exact_at, ImageSource};
use crate::signatures::FileType;
use crate::util::{create_private_temp, sha256_hex};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

/// `format` value of every session file.
pub const SESSION_FORMAT: &str = "lazare-session";
/// Layout version of the session file.
pub const SESSION_VERSION: u32 = 1;
/// Largest session file that is read.
const MAX_SESSION_BYTES: u64 = 512 * 1024 * 1024;
/// Bytes of a candidate's header kept to recognise the image again.
const PREFIX_LEN: usize = 8;
/// Block size and counts of the image fingerprint.
const FINGERPRINT_BLOCK: u64 = 4096;
const FINGERPRINT_EDGE_BLOCKS: u64 = 16;
const FINGERPRINT_SPREAD_BLOCKS: u64 = 64;

/// D-341: the run was stopped (Ctrl-C or `--time-budget`) while a session
/// was written or checked. The image reads of a large session take time, so
/// both loops poll the caller's stop between candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionStopped;

impl std::fmt::Display for SessionStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the run was stopped before the session was finished")
    }
}

impl std::error::Error for SessionStopped {}

/// D-341: a stop that never fires, for callers without a scan.
fn never() -> bool {
    false
}

/// What a run does with a session file.
#[derive(Debug, Clone, Default)]
pub struct SessionSpec {
    /// Write the discovery result here once discovery has completed.
    pub save: Option<std::path::PathBuf>,
    /// Skip discovery and carve the candidates saved here.
    pub resume: Option<std::path::PathBuf>,
}

/// Everything that decides which header candidates a scan finds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovery {
    /// Resolved scan mode.
    pub mode: String,
    /// Selected file types, as labels, sorted.
    pub types: Vec<String>,
    /// Alignment mode.
    pub align: String,
    /// Read chunk size; candidate quotas are assigned per chunk.
    pub chunk_size: u64,
    /// Effective candidate limit.
    pub max_candidates: u64,
    /// Planned `(offset, length)` extents.
    pub extents: Vec<(u64, u64)>,
    /// The volumes alignment refers to.
    pub volumes: Vec<VolumeKey>,
}

/// The part of a volume that decides cluster alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeKey {
    /// First byte of the volume.
    pub offset: u64,
    /// Length of the volume.
    pub length: u64,
    /// Cluster size.
    pub cluster_size: u64,
    /// First byte of cluster number zero (where cluster boundaries start).
    pub cluster_base: u64,
}

/// One header candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionCandidate {
    /// Offset of the header.
    pub offset: u64,
    /// End of the planned extent that holds it.
    pub extent_end: u64,
    /// Index of that extent in the plan.
    pub extent_id: usize,
    /// Detected type.
    pub kind: FileType,
}

/// What [`load`] hands back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// The candidates to carve, restricted to the requested types.
    pub candidates: Vec<SessionCandidate>,
    /// Whether the saved discovery had stopped at its candidate limit.
    pub candidate_limit_hit: bool,
    /// D-315: the load kept only the first candidates, because the rest did
    /// not fit in the memory [`load_within`] was given.
    pub memory_cut: bool,
}

/// `[offset, extent_end, extent_id, type, header prefix]`.
type Entry = (u64, u64, usize, String, String);

/// D-279: what a load keeps while it parses the candidate list, so a large
/// session costs memory in proportion to what this run may carve, not to
/// the file. Set only for the duration of one [`load_from_reader`] parse.
struct LoadFilter {
    types: Vec<String>,
    max_candidates: u64,
    listed: u64,
    requested: u64,
    over_limit: bool,
    unknown: Option<String>,
    /// D-315: memory the kept entries may take, what they take, and whether
    /// an entry was dropped for it.
    max_kept_bytes: u64,
    kept_bytes: u64,
    memory_cut: bool,
    /// D-315: the most extents, volumes and types a compatible session can
    /// list (this run's count plus one, so a longer list still differs).
    max_extents: usize,
    max_volumes: usize,
    max_types: usize,
}

thread_local! {
    static LOAD_FILTER: std::cell::RefCell<Option<LoadFilter>> =
        const { std::cell::RefCell::new(None) };
}

/// The candidates of a session as a load reads them: entries of the
/// requested types only, at most this run's candidate limit of them. With no
/// filter set (only in tests), every entry is kept.
struct KeptCandidates(Vec<Entry>);

impl<'de> Deserialize<'de> for KeptCandidates {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = KeptCandidates;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a list of session candidates")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut kept = Vec::new();
                while let Some(entry) = seq.next_element::<Entry>()? {
                    // The rest of the file is still read, so the checks run in
                    // their usual order, but nothing more is kept once an entry
                    // is refused.
                    let keep = LOAD_FILTER.with(|cell| {
                        let mut slot = cell.borrow_mut();
                        let Some(filter) = slot.as_mut() else {
                            return true;
                        };
                        filter.listed = filter.listed.saturating_add(1);
                        let Some(kind) = kind_from_name(&entry.3) else {
                            if filter.unknown.is_none() {
                                filter.unknown = Some(entry.3.clone());
                            }
                            return false;
                        };
                        if !filter.types.contains(&kind_name(kind)) {
                            return false;
                        }
                        filter.requested = filter.requested.saturating_add(1);
                        if filter.requested > filter.max_candidates {
                            filter.over_limit = true;
                        }
                        if filter.over_limit || filter.unknown.is_some() || filter.memory_cut {
                            return false;
                        }
                        let bytes = (std::mem::size_of::<Entry>()
                            + entry.3.capacity()
                            + entry.4.capacity()) as u64;
                        if filter.kept_bytes.saturating_add(bytes) > filter.max_kept_bytes {
                            filter.memory_cut = true;
                            return false;
                        }
                        filter.kept_bytes = filter.kept_bytes.saturating_add(bytes);
                        true
                    });
                    if keep {
                        kept.push(entry);
                    }
                }
                Ok(KeptCandidates(kept))
            }
        }
        deserializer.deserialize_seq(Visit)
    }
}

/// A session file as a load reads it (D-279).
#[derive(Deserialize)]
struct SessionIn {
    format: String,
    version: u32,
    tool_version: String,
    image_len: u64,
    fingerprint: String,
    discovery: DiscoveryIn,
    candidate_limit_hit: bool,
    candidates: KeptCandidates,
}

/// D-315: a [`Discovery`] as a load reads it, with each list kept to the
/// length a compatible session can have.
#[derive(Deserialize)]
struct DiscoveryIn {
    mode: String,
    #[serde(deserialize_with = "bounded_types")]
    types: Vec<String>,
    align: String,
    chunk_size: u64,
    max_candidates: u64,
    #[serde(deserialize_with = "bounded_extents")]
    extents: Vec<(u64, u64)>,
    #[serde(deserialize_with = "bounded_volumes")]
    volumes: Vec<VolumeKey>,
}

impl From<DiscoveryIn> for Discovery {
    fn from(d: DiscoveryIn) -> Self {
        Self {
            mode: d.mode,
            types: d.types,
            align: d.align,
            chunk_size: d.chunk_size,
            max_candidates: d.max_candidates,
            extents: d.extents,
            volumes: d.volumes,
        }
    }
}

/// D-315: read a list, keeping at most `cap(filter)` entries (every entry
/// when no filter is set). The rest are read and dropped.
fn bounded_seq<'de, D, T>(
    deserializer: D,
    cap: fn(&LoadFilter) -> usize,
) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Visit<T>(usize, std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Visit<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a list")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut kept = Vec::new();
            while let Some(item) = seq.next_element::<T>()? {
                if kept.len() < self.0 {
                    kept.push(item);
                }
            }
            Ok(kept)
        }
    }
    let max = LOAD_FILTER.with(|cell| cell.borrow().as_ref().map_or(usize::MAX, cap));
    deserializer.deserialize_seq(Visit(max, std::marker::PhantomData))
}

fn bounded_types<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    bounded_seq(d, |f| f.max_types)
}

fn bounded_extents<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<(u64, u64)>, D::Error> {
    bounded_seq(d, |f| f.max_extents)
}

fn bounded_volumes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<VolumeKey>, D::Error> {
    bounded_seq(d, |f| f.max_volumes)
}

/// Clears [`LOAD_FILTER`] however the parse ends.
struct FilterGuard;

impl Drop for FilterGuard {
    fn drop(&mut self) {
        LOAD_FILTER.with(|cell| cell.borrow_mut().take());
    }
}

#[derive(Serialize, Deserialize)]
struct Session {
    format: String,
    version: u32,
    tool_version: String,
    image_len: u64,
    fingerprint: String,
    discovery: Discovery,
    candidate_limit_hit: bool,
    candidates: Vec<Entry>,
}

/// The lowercase name a file type goes by in a session.
pub fn kind_name(kind: FileType) -> String {
    kind.label().to_ascii_lowercase()
}

fn kind_from_name(name: &str) -> Option<FileType> {
    FileType::all()
        .into_iter()
        .find(|kind| kind_name(*kind) == name)
}

fn hex_prefix(bytes: &[u8]) -> String {
    crate::util::hex(bytes)
}

/// Fingerprint of an image: its length and the content of its first and last
/// 64 KiB plus 64 blocks spread evenly in between.
pub fn fingerprint(source: &dyn ImageSource, len: u64) -> Result<String> {
    fingerprint_stoppable(source, len, &never)
}

/// [`fingerprint`] that polls `stop` before each block (D-341).
fn fingerprint_stoppable(
    source: &dyn ImageSource,
    len: u64,
    stop: &dyn Fn() -> bool,
) -> Result<String> {
    let blocks = len.div_ceil(FINGERPRINT_BLOCK);
    let mut offsets: Vec<u64> = (0..FINGERPRINT_EDGE_BLOCKS.min(blocks)).collect();
    offsets.extend(
        blocks
            .saturating_sub(FINGERPRINT_EDGE_BLOCKS)
            .max(FINGERPRINT_EDGE_BLOCKS)..blocks,
    );
    for step in 0..FINGERPRINT_SPREAD_BLOCKS {
        offsets.push(blocks.saturating_mul(step) / FINGERPRINT_SPREAD_BLOCKS);
    }
    offsets.sort_unstable();
    offsets.dedup();
    let mut material = len.to_le_bytes().to_vec();
    for block in offsets {
        if stop() {
            return Err(SessionStopped.into());
        }
        let offset = block.saturating_mul(FINGERPRINT_BLOCK);
        let want = usize::try_from(len.saturating_sub(offset).min(FINGERPRINT_BLOCK))
            .context("fingerprint block")?;
        let mut buf = vec![0u8; want];
        read_exact_at(source, &mut buf, offset).with_context(|| {
            format!("cannot read the image at offset {offset} for the session fingerprint")
        })?;
        material.extend_from_slice(&offset.to_le_bytes());
        material.extend_from_slice(&buf);
    }
    Ok(sha256_hex(&material))
}

fn read_prefix(source: &dyn ImageSource, offset: u64, image_len: u64) -> Result<String> {
    let want = usize::try_from(image_len.saturating_sub(offset))
        .unwrap_or(usize::MAX)
        .min(PREFIX_LEN);
    let mut buf = vec![0u8; want];
    read_exact_at(source, &mut buf, offset)
        .with_context(|| format!("cannot read the header at offset {offset}"))?;
    Ok(hex_prefix(&buf))
}

/// Write a session file atomically.
pub fn save(
    path: &Path,
    source: &dyn ImageSource,
    image_len: u64,
    discovery: &Discovery,
    candidates: &[SessionCandidate],
    candidate_limit_hit: bool,
) -> Result<()> {
    save_stoppable(
        path,
        source,
        image_len,
        (discovery, candidates, candidate_limit_hit),
        &never,
    )
}

/// [`save`] that ends with [`SessionStopped`], writing nothing, once `stop`
/// returns true (D-341). It is polled before each candidate's read and each
/// fingerprint block.
pub fn save_stoppable(
    path: &Path,
    source: &dyn ImageSource,
    image_len: u64,
    (discovery, candidates, candidate_limit_hit): (&Discovery, &[SessionCandidate], bool),
    stop: &dyn Fn() -> bool,
) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        // D-205: owner-only, like every other directory a run creates.
        crate::util::create_output_dir_all(parent)
            .with_context(|| format!("cannot create '{}'", parent.display()))?;
    }
    let mut entries = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if stop() {
            return Err(SessionStopped.into());
        }
        entries.push((
            candidate.offset,
            candidate.extent_end,
            candidate.extent_id,
            kind_name(candidate.kind),
            read_prefix(source, candidate.offset, image_len)?,
        ));
    }
    let session = Session {
        format: SESSION_FORMAT.to_string(),
        version: SESSION_VERSION,
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        image_len,
        fingerprint: fingerprint_stoppable(source, image_len, stop)?,
        discovery: discovery.clone(),
        candidate_limit_hit,
        candidates: entries,
    };
    let (tmp, file) = create_private_temp(path)?;
    let mut writer = BufWriter::new(file);
    let written = serde_json::to_writer(&mut writer, &session)
        .map_err(anyhow::Error::from)
        .and_then(|()| writer.flush().map_err(anyhow::Error::from))
        .and_then(|()| writer.get_ref().sync_all().map_err(anyhow::Error::from))
        .with_context(|| format!("cannot write '{}'", tmp.display()));
    drop(writer);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("cannot replace '{}'", path.display()));
    }
    // D-205: flush the directory so the new session name survives a crash.
    crate::util::sync_parent(path)
}

/// Why a saved discovery cannot serve the current one, if it cannot.
fn compatibility(saved: &Discovery, current: &Discovery, limit_hit: bool) -> Result<()> {
    ensure!(
        saved.mode == current.mode,
        "it was made in mode '{}', this run uses '{}'",
        saved.mode,
        current.mode
    );
    ensure!(
        saved.align == current.align,
        "it used alignment '{}', this run uses '{}'",
        saved.align,
        current.align
    );
    ensure!(
        saved.chunk_size == current.chunk_size,
        "it used a read chunk of {} bytes, this run uses {}",
        saved.chunk_size,
        current.chunk_size
    );
    ensure!(
        saved.extents == current.extents,
        "the scanned extents differ (a different mode, volume or partition)"
    );
    ensure!(saved.volumes == current.volumes, "the volumes differ");
    let subset = current.types.iter().all(|t| saved.types.contains(t));
    ensure!(
        subset,
        "it did not search for every requested type (it has {:?}, this run asks for {:?})",
        saved.types,
        current.types
    );
    if saved.types != current.types || saved.max_candidates != current.max_candidates {
        ensure!(
            !limit_hit,
            "it stopped at its candidate limit, so only the exact same types and limit reproduce a fresh scan"
        );
    }
    Ok(())
}

/// D-135/D-212: refuse a session holding more candidates of the requested
/// types than this run's limit. A fresh scan would stop at that limit and keep
/// a set a sorted list cannot reproduce, so the resume is refused, not cut.
fn refuse_over_limit(requested: usize, max_candidates: u64) -> std::result::Result<(), String> {
    if u64::try_from(requested).unwrap_or(u64::MAX) > max_candidates {
        return Err(format!(
            "it holds {requested} candidate(s) of the requested types, more than this run's candidate limit of {max_candidates}; \
             a fresh scan would stop at that limit, so run without --resume or raise --max-candidates"
        ));
    }
    Ok(())
}

/// Read and validate a session file for the current scan.
pub fn load(
    path: &Path,
    source: &dyn ImageSource,
    image_len: u64,
    current: &Discovery,
) -> Result<Loaded> {
    load_stoppable(path, source, image_len, current, &never)
}

/// [`load`] that ends with [`SessionStopped`] once `stop` returns true
/// (D-341), polled before the fingerprint blocks and each candidate's read.
pub fn load_stoppable(
    path: &Path,
    source: &dyn ImageSource,
    image_len: u64,
    current: &Discovery,
    stop: &dyn Fn() -> bool,
) -> Result<Loaded> {
    load_within(path, source, image_len, (current, u64::MAX), stop)
}

/// D-315: [`load_stoppable`] for a run whose `--max-memory` gives the load
/// `max_bytes`: a larger session file is refused, and the kept candidates take
/// at most `max_bytes` too (the rest are dropped and [`Loaded::memory_cut`] is
/// set).
pub fn load_within(
    path: &Path,
    source: &dyn ImageSource,
    image_len: u64,
    (current, max_bytes): (&Discovery, u64),
    stop: &dyn Fn() -> bool,
) -> Result<Loaded> {
    // D-525: the session is untrusted input. Only a regular file is read (a
    // FIFO would block the open forever and a device stream without end),
    // its size is taken from the opened handle, and no more than the smaller
    // limit is read even if it grows meanwhile.
    let file = crate::util::open_regular_file(path, true)
        .with_context(|| format!("cannot open session '{}'", path.display()))?;
    let size = file
        .metadata()
        .with_context(|| format!("cannot open session '{}'", path.display()))?
        .len();
    ensure!(
        size <= MAX_SESSION_BYTES,
        "session '{}' is {size} bytes; the limit is {MAX_SESSION_BYTES}",
        path.display()
    );
    ensure!(
        size <= max_bytes,
        "session '{}' is {size} bytes; --max-memory reads a session of at most {max_bytes} \
         bytes (raise --max-memory to resume it)",
        path.display()
    );
    load_checked(
        BufReader::new(file.take(max_bytes.min(MAX_SESSION_BYTES))),
        path,
        (source, image_len),
        (current, max_bytes),
        stop,
    )
}

/// [`load`] for a session already open as `reader`; `path` only names it in
/// messages. At most the session size limit is read. The `session_file` fuzz
/// target enters here.
pub fn load_from_reader(
    reader: impl Read,
    path: &Path,
    source: &dyn ImageSource,
    image_len: u64,
    current: &Discovery,
) -> Result<Loaded> {
    load_checked(
        reader,
        path,
        (source, image_len),
        (current, u64::MAX),
        &never,
    )
}

fn load_checked(
    reader: impl Read,
    path: &Path,
    (source, image_len): (&dyn ImageSource, u64),
    (current, max_kept_bytes): (&Discovery, u64),
    stop: &dyn Fn() -> bool,
) -> Result<Loaded> {
    let refuse = |reason: String| -> anyhow::Error {
        anyhow::anyhow!("cannot resume from '{}': {reason}", path.display())
    };
    // D-279: the candidate list is filtered and bounded while it is parsed.
    let guard = FilterGuard;
    LOAD_FILTER.with(|cell| {
        *cell.borrow_mut() = Some(LoadFilter {
            types: current.types.clone(),
            max_candidates: current.max_candidates,
            listed: 0,
            requested: 0,
            over_limit: false,
            unknown: None,
            max_kept_bytes,
            kept_bytes: 0,
            memory_cut: false,
            max_extents: current.extents.len().saturating_add(1),
            max_volumes: current.volumes.len().saturating_add(1),
            max_types: current.types.len().saturating_add(1),
        });
    });
    let parsed: std::result::Result<SessionIn, _> =
        serde_json::from_reader(reader.take(MAX_SESSION_BYTES));
    let filter = LOAD_FILTER.with(|cell| cell.borrow_mut().take());
    drop(guard);
    let (listed, requested, unknown, memory_cut) = filter.map_or((0, 0, None, false), |f| {
        (f.listed, f.requested, f.unknown, f.memory_cut)
    });
    let session =
        parsed.with_context(|| format!("'{}' is not a Lazare session", path.display()))?;
    let kept = session.candidates.0;
    if session.format != SESSION_FORMAT || session.version != SESSION_VERSION {
        return Err(refuse(format!(
            "unsupported session format '{}' version {}",
            session.format, session.version
        )));
    }
    if session.tool_version != env!("CARGO_PKG_VERSION") {
        return Err(refuse(format!(
            "it was written by Lazare {}, this is {} (discovery rules may differ)",
            session.tool_version,
            env!("CARGO_PKG_VERSION")
        )));
    }
    if session.image_len != image_len {
        return Err(refuse(format!(
            "it is for an image of {} bytes, this one has {image_len}",
            session.image_len
        )));
    }
    if session.fingerprint != fingerprint_stoppable(source, image_len, stop)? {
        return Err(refuse(
            "the image content no longer matches its fingerprint".into(),
        ));
    }
    // D-211 (Low 1): a session that lists exactly its own limit may have
    // stopped there, whatever its flag says, so it is held to the same rule.
    let saved = Discovery::from(session.discovery);
    let limit_hit = session.candidate_limit_hit || listed >= saved.max_candidates;
    compatibility(&saved, current, limit_hit).map_err(|reason| refuse(reason.to_string()))?;
    if listed > saved.max_candidates {
        return Err(refuse("it lists more candidates than its own limit".into()));
    }
    // D-212 (Low 9): check this run's limit before reading any candidate's
    // bytes, so an oversized session is refused without a read per entry.
    refuse_over_limit(
        usize::try_from(requested).unwrap_or(usize::MAX),
        current.max_candidates,
    )
    .map_err(refuse)?;
    if let Some(kind) = unknown {
        return Err(refuse(format!("unknown file type '{kind}'")));
    }
    let mut candidates = Vec::with_capacity(kept.len());
    for (offset, extent_end, extent_id, kind, prefix) in &kept {
        if stop() {
            return Err(SessionStopped.into());
        }
        let kind =
            kind_from_name(kind).ok_or_else(|| refuse(format!("unknown file type '{kind}'")))?;
        if !current.types.contains(&kind_name(kind)) {
            continue;
        }
        let extent = current.extents.get(*extent_id).ok_or_else(|| {
            refuse(format!(
                "candidate at {offset} names extent {extent_id}, which does not exist"
            ))
        })?;
        let end = extent.0.saturating_add(extent.1);
        if *offset < extent.0 || *offset >= end || *extent_end != end || *offset >= image_len {
            return Err(refuse(format!(
                "candidate at {offset} does not lie inside planned extent {extent_id}"
            )));
        }
        if read_prefix(source, *offset, image_len)? != *prefix {
            return Err(refuse(format!(
                "the bytes at {offset} are not what the session recorded"
            )));
        }
        candidates.push(SessionCandidate {
            offset: *offset,
            extent_end: *extent_end,
            extent_id: *extent_id,
            kind,
        });
    }
    if candidates.is_empty() && listed > 0 {
        bail!(
            "cannot resume from '{}': none of its candidates is of a requested type",
            path.display()
        );
    }
    Ok(Loaded {
        candidates,
        candidate_limit_hit: session.candidate_limit_hit,
        memory_cut,
    })
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    struct Mem(Vec<u8>);

    impl ImageSource for Mem {
        fn len(&self) -> u64 {
            u64::try_from(self.0.len()).unwrap()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let start = usize::try_from(offset).unwrap().min(self.0.len());
            let n = buf.len().min(self.0.len() - start);
            buf[..n].copy_from_slice(&self.0[start..start + n]);
            Ok(n)
        }
    }

    /// 4 MiB: large enough that some blocks are not part of the fingerprint.
    const LEN: usize = 4 * 1024 * 1024;
    /// A header in block 21, which no fingerprint sample covers.
    const SECOND: usize = 21 * 4096;

    fn len() -> u64 {
        u64::try_from(LEN).unwrap()
    }

    fn image() -> Mem {
        let mut data: Vec<u8> = (0..LEN).map(|i| u8::try_from(i % 251).unwrap()).collect();
        data[4096..4100].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        data[SECOND..SECOND + 4].copy_from_slice(&[0x89, b'P', b'N', b'G']);
        Mem(data)
    }

    fn discovery(types: &[&str]) -> Discovery {
        Discovery {
            mode: "raw".into(),
            types: types.iter().map(|t| (*t).to_string()).collect(),
            align: "None".into(),
            chunk_size: 65_536,
            max_candidates: 1000,
            extents: vec![(0, len())],
            volumes: Vec::new(),
        }
    }

    fn candidates() -> Vec<SessionCandidate> {
        vec![
            SessionCandidate {
                offset: 4096,
                extent_end: len(),
                extent_id: 0,
                kind: FileType::Jpeg,
            },
            SessionCandidate {
                offset: u64::try_from(SECOND).unwrap(),
                extent_end: len(),
                extent_id: 0,
                kind: FileType::Png,
            },
        ]
    }

    fn saved(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("s.json");
        save(
            &path,
            &image(),
            len(),
            &discovery(&["jpeg", "png"]),
            &candidates(),
            false,
        )
        .unwrap();
        path
    }

    #[test]
    fn a_saved_session_loads_back_identically() {
        let dir = tempfile::tempdir().unwrap();
        let path = saved(dir.path());
        let loaded = load(&path, &image(), len(), &discovery(&["jpeg", "png"])).unwrap();
        assert_eq!(loaded.candidates, candidates());
        assert!(!loaded.candidate_limit_hit);
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temporary file stays"
        );
    }

    #[test]
    fn a_subset_of_the_types_keeps_only_those() {
        let dir = tempfile::tempdir().unwrap();
        let path = saved(dir.path());
        let loaded = load(&path, &image(), len(), &discovery(&["png"])).unwrap();
        assert_eq!(loaded.candidates, candidates()[1..]);
        assert!(load(&path, &image(), len(), &discovery(&["pdf"])).is_err());
    }

    #[test]
    fn a_different_image_or_discovery_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = saved(dir.path());
        let ok = discovery(&["jpeg", "png"]);
        // Same length, different content in a sampled block.
        let mut other = image();
        other.0[0] ^= 1;
        let error = load(&path, &other, len(), &ok).unwrap_err().to_string();
        assert!(error.contains("fingerprint"), "{error}");
        // A candidate's header changed in a block the fingerprint does not
        // sample: the per-candidate prefix still notices.
        let mut moved = image();
        moved.0[SECOND + 1] = b'X';
        let error = load(&path, &moved, len(), &ok).unwrap_err().to_string();
        assert!(error.contains(&SECOND.to_string()), "{error}");
        // Other length.
        assert!(load(&path, &image(), len() - 1, &ok).is_err());
        for change in [
            Discovery {
                mode: "unallocated".into(),
                ..ok.clone()
            },
            Discovery {
                align: "Cluster".into(),
                ..ok.clone()
            },
            Discovery {
                chunk_size: 1 << 20,
                ..ok.clone()
            },
            Discovery {
                extents: vec![(0, len() / 2)],
                ..ok.clone()
            },
            Discovery {
                volumes: vec![VolumeKey {
                    offset: 0,
                    length: 4096,
                    cluster_size: 512,
                    cluster_base: 0,
                }],
                ..ok
            },
        ] {
            assert!(load(&path, &image(), len(), &change).is_err(), "{change:?}");
        }
    }

    #[test]
    fn a_session_that_hit_its_limit_only_serves_the_identical_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("limit.json");
        save(
            &path,
            &image(),
            len(),
            &discovery(&["jpeg", "png"]),
            &candidates(),
            true,
        )
        .unwrap();
        assert!(
            load(&path, &image(), len(), &discovery(&["jpeg", "png"]))
                .unwrap()
                .candidate_limit_hit
        );
        assert!(load(&path, &image(), len(), &discovery(&["png"])).is_err());
        let wider = Discovery {
            max_candidates: 5000,
            ..discovery(&["jpeg", "png"])
        };
        assert!(load(&path, &image(), len(), &wider).is_err());
    }

    /// D-211 (Low 1): a session that lists exactly its own limit is treated
    /// as having stopped there, even when its flag says it did not.
    #[test]
    fn d211_a_full_session_counts_as_limited_whatever_its_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("full.json");
        let full = Discovery {
            max_candidates: 2,
            ..discovery(&["jpeg", "png"])
        };
        save(&path, &image(), len(), &full, &candidates(), false).unwrap();
        assert!(load(&path, &image(), len(), &full).is_ok());
        let narrower = Discovery {
            types: vec!["png".to_string()],
            ..full
        };
        assert!(load(&path, &image(), len(), &narrower).is_err());
    }

    /// D-212 (Low 9): this run's limit is checked before any candidate's
    /// bytes are read.
    #[test]
    fn d212_the_run_limit_is_checked_before_the_bytes_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = saved(dir.path());
        let mut changed = image();
        changed.0[SECOND] ^= 0xFF;
        let low = Discovery {
            max_candidates: 1,
            ..discovery(&["jpeg", "png"])
        };
        let error = load(&path, &changed, len(), &low).unwrap_err().to_string();
        assert!(error.contains("candidate limit of 1"), "{error}");
    }

    #[test]
    fn tampered_files_are_refused_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let path = saved(dir.path());
        let ok = discovery(&["jpeg", "png"]);
        let text = std::fs::read_to_string(&path).unwrap();
        let edit = |from: &str, to: &str| {
            let broken = dir.path().join("broken.json");
            std::fs::write(&broken, text.replacen(from, to, 1)).unwrap();
            load(&broken, &image(), len(), &ok)
        };
        let end = len();
        let at = |offset: u64, end: u64, id: usize| format!("{offset},{end},{id}");
        assert!(
            edit(&at(4096, end, 0), &at(4096, end + 1, 0)).is_err(),
            "extent end must match the plan"
        );
        assert!(
            edit(&at(4096, end, 0), &at(4096, end, 7)).is_err(),
            "extent id out of range"
        );
        assert!(
            edit(&at(4096, end, 0), &at(99_999_999, end, 0)).is_err(),
            "offset outside the image"
        );
        assert!(edit("\"jpeg\"", "\"gif\"").is_err(), "unknown type");
        assert!(edit("\"version\":1", "\"version\":2").is_err());
        assert!(edit(env!("CARGO_PKG_VERSION"), "0.0.0").is_err());
        assert!(edit("lazare-session", "other").is_err());
        let garbage = dir.path().join("garbage.json");
        std::fs::write(&garbage, b"{\"format\": 1").unwrap();
        assert!(load(&garbage, &image(), len(), &ok).is_err());
        assert!(load(&dir.path().join("missing.json"), &image(), len(), &ok).is_err());
    }

    #[test]
    fn the_fingerprint_covers_both_ends_and_the_middle() {
        let base = fingerprint(&image(), len()).unwrap();
        // First block, a block in the first 64 KiB, the last byte, and a block
        // on the spread grid (every 16th block of 1024) all matter.
        for at in [0usize, 65_535, 16 * 4096 + 5, 32 * 4096, LEN - 1] {
            let mut changed = image();
            changed.0[at] ^= 0xFF;
            assert_ne!(base, fingerprint(&changed, len()).unwrap(), "byte {at}");
        }
        // A block that is neither at an edge nor on the grid is not sampled.
        let mut between = image();
        between.0[21 * 4096 + 100] ^= 0xFF;
        assert_eq!(base, fingerprint(&between, len()).unwrap());
        assert_ne!(base, fingerprint(&image(), len() - 1).unwrap());
    }

    /// D-279 (T2): the candidate list is filtered and bounded while it is
    /// parsed: entries of other types are counted, not kept, and nothing past
    /// this run's limit is kept.
    #[test]
    fn d279_candidates_are_bounded_while_parsed() {
        let _guard = FilterGuard;
        LOAD_FILTER.with(|cell| {
            *cell.borrow_mut() = Some(LoadFilter {
                types: vec!["jpeg".into()],
                max_candidates: 2,
                listed: 0,
                requested: 0,
                over_limit: false,
                unknown: None,
                max_kept_bytes: u64::MAX,
                kept_bytes: 0,
                memory_cut: false,
                max_extents: usize::MAX,
                max_volumes: usize::MAX,
                max_types: usize::MAX,
            });
        });
        let mut list = Vec::new();
        for i in 0..5 {
            list.push(format!("[{i},9,0,\"jpeg\",\"\"]"));
            list.push(format!("[{i},9,0,\"png\",\"\"]"));
        }
        let json = format!("[{}]", list.join(","));
        let kept: KeptCandidates = serde_json::from_str(&json).unwrap();
        let filter = LOAD_FILTER.with(|cell| cell.borrow_mut().take()).unwrap();
        assert!(kept.0.len() <= 2, "{}", kept.0.len());
        assert!(kept.0.iter().all(|e| e.3 == "jpeg"));
        assert_eq!((filter.listed, filter.requested), (10, 5));
        assert!(filter.over_limit);
    }

    /// D-341: a stop polled by save and load ends each with `SessionStopped`;
    /// a stopped save leaves no file behind.
    #[test]
    fn d341_save_and_load_end_at_a_stop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stopped.json");
        let calls = std::cell::Cell::new(0u32);
        let stop_after_one = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        let types = discovery(&["jpeg", "png"]);
        let error = save_stoppable(
            &path,
            &image(),
            len(),
            (&types, &candidates(), false),
            &stop_after_one,
        )
        .unwrap_err();
        assert!(error.is::<SessionStopped>(), "{error:#}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let path = saved(dir.path());
        let error = load_stoppable(&path, &image(), len(), &types, &|| true).unwrap_err();
        assert!(error.is::<SessionStopped>(), "{error:#}");
        assert!(load_stoppable(&path, &image(), len(), &types, &|| false).is_ok());
    }

    fn filter(max_kept_bytes: u64, max_extents: usize) -> LoadFilter {
        LoadFilter {
            types: vec!["jpeg".into()],
            max_candidates: 100,
            listed: 0,
            requested: 0,
            over_limit: false,
            unknown: None,
            max_kept_bytes,
            kept_bytes: 0,
            memory_cut: false,
            max_extents,
            max_volumes: 1,
            max_types: 2,
        }
    }

    /// D-315: the kept entries stay inside the memory the load was given;
    /// the first ones are kept and the cut is reported.
    #[test]
    fn d315_kept_candidates_stay_inside_the_memory_given() {
        let _guard = FilterGuard;
        let one = std::mem::size_of::<Entry>() as u64 + 16;
        LOAD_FILTER.with(|cell| *cell.borrow_mut() = Some(filter(3 * one, usize::MAX)));
        let list: Vec<String> = (0..10)
            .map(|i| format!("[{i},9,0,\"jpeg\",\"\"]"))
            .collect();
        let json = format!("[{}]", list.join(","));
        let kept: KeptCandidates = serde_json::from_str(&json).unwrap();
        let filter = LOAD_FILTER.with(|cell| cell.borrow_mut().take()).unwrap();
        assert!(filter.memory_cut);
        assert!((1..=3).contains(&kept.0.len()), "{}", kept.0.len());
        assert_eq!(kept.0.first().map(|e| e.0), Some(0));
        assert_eq!(filter.requested, 10);
    }

    /// D-315: a session's extent list is read no longer than this run's plus
    /// one, so a long list costs no memory and still fails as different.
    #[test]
    fn d315_discovery_lists_are_bounded_while_parsed() {
        let _guard = FilterGuard;
        LOAD_FILTER.with(|cell| *cell.borrow_mut() = Some(filter(u64::MAX, 2)));
        let extents: Vec<String> = (0..1000).map(|i| format!("[{i},1]")).collect();
        let json = format!(
            "{{\"mode\":\"raw\",\"types\":[\"jpeg\"],\"align\":\"Auto\",\"chunk_size\":1,\
             \"max_candidates\":1,\"extents\":[{}],\"volumes\":[]}}",
            extents.join(",")
        );
        let parsed: DiscoveryIn = serde_json::from_str(&json).unwrap();
        drop(LOAD_FILTER.with(|cell| cell.borrow_mut().take()));
        assert_eq!(parsed.extents.len(), 2);
        assert_eq!(parsed.types.len(), 1);
    }
}
