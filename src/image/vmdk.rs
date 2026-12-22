//! Read-only `VMware` virtual disk (VMDK) image source.
//!
//! The descriptor is parsed for `FLAT`, `SPARSE` and `ZERO` extents, which
//! covers monolithicFlat, splitFlat, monolithicSparse and splitSparse images.
//! ESX-managed extent types and compressed streamOptimized grains are
//! rejected explicitly instead of returning partially correct data.

// H-11: hostile container fields must be handled with checked access.
#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{le_u16, le_u32, le_u64, ContainerLimits, OpenStopped};
use crate::io::{read_vec_at, ImageSource, RawFile};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// D-200 (S6): most extents one descriptor may list.
const MAX_EXTENTS: usize = 4096;
const SECTOR: u64 = 512;
const FLAG_ZEROED_GRAIN: u32 = 0x0000_0004;
const FLAG_COMPRESSED: u32 = 0x0001_0000;
const GD_AT_END: u64 = u64::MAX;
/// Hard ceiling on entries in one grain table (256 KiB per table at 4 bytes
/// per entry).  Legitimate VMDKs use 4096 or fewer.
const MAX_GTE_PER_TABLE: usize = 65_536;
/// Hard ceiling on the number of grain-directory entries (4 MiB directory).
const MAX_GD_ENTRIES: usize = 1_048_576;
/// Ceiling on total bytes held by the shared grain-table cache.  Identical
/// table offsets share one allocation, so duplicate directory entries do not
/// multiply memory (H-12).
const MAX_TABLE_CACHE_BYTES: u64 = 64 * 1024 * 1024;
/// Number of distinct grain tables kept in the LRU cache.
const TABLE_CACHE_SLOTS: usize = 16;
/// D-143 (LZ-02): largest embedded descriptor read from a sparse extent.
/// `VMware` writes 20 sectors (10 KiB); a text file listing extents needs far
/// less than 1 MiB. D-534: a separate descriptor file is held to the same
/// limit (4096 extent lines take about 300 KiB).
const MAX_EMBEDDED_DESCRIPTOR: u64 = 1024 * 1024;
/// D-534: the start of a file searched for the descriptor's marker.
const DESCRIPTOR_PROBE: u64 = 64 * 1024;
/// Resident bytes per grain-directory entry while opening: the raw table, the
/// decoded `Vec<u32>` and the distinct-table set used to bound the cache.
const GD_BYTES_PER_ENTRY: u64 = 24;
/// D-143: grain-directory entries summed over all sparse extents when the
/// caller sets no byte budget; the E01 chunk-table ceiling (2^26).
const MAX_GD_ENTRIES_NO_BUDGET: u64 = 1 << 26;

// H-11: checked destination for zero-filled extents; a malformed range is a
// typed error rather than a panic.
fn fill_zeros(buf: &mut [u8], done: usize, count: usize) -> io::Result<()> {
    let end = done
        .checked_add(count)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "VMDK zero range"))?;
    buf.get_mut(done..end)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "VMDK read destination"))?
        .fill(0);
    Ok(())
}

enum ExtentKind {
    Flat { file: RawFile, base: u64 },
    Sparse(VmdkSparse),
    Zero,
}

struct Extent {
    start: u64,
    len: u64,
    kind: ExtentKind,
}

/// A read-only VMDK composed of one or more descriptor extents.
pub struct VmdkImage {
    extents: Vec<Extent>,
    paths: Vec<PathBuf>,
    len: u64,
}

impl VmdkImage {
    /// Open a VMDK descriptor (or sparse extent with an embedded descriptor).
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, false)
    }

    /// Open with explicit permission to follow extents outside the descriptor
    /// directory.  The default (`false`) rejects absolute paths, `..` escapes
    /// and symlink escapes (H-13).
    pub fn open_with(path: &Path, allow_external: bool) -> Result<Self> {
        Self::open_with_limits(path, allow_external, &ContainerLimits::default())
    }

    /// Open under the caller's container limits (D-143, LZ-02): the
    /// embedded descriptor and every grain directory are charged against
    /// `limits.max_bytes` before they are read.
    pub fn open_with_limits(
        path: &Path,
        allow_external: bool,
        limits: &ContainerLimits,
    ) -> Result<Self> {
        let text = read_descriptor(path, limits)?;
        let lines = parse_descriptor(&text)?;
        let parent = crate::util::parent_or_dot(path);
        // A monolithicSparse extent embeds its descriptor and names itself in
        // the extent line.  When the file is renamed that name is stale; use
        // the file that was actually opened instead of resolving the name
        // (v5:F-23).  This also closes the sibling-swap confusion.
        let self_sparse = RawFile::open(path)
            .ok()
            .and_then(|f| read_vec_at(&f, 0, 4).ok())
            .is_some_and(|h| h == b"KDMV");

        // D-200 (S6): every FLAT and SPARSE extent stays open for the whole
        // run. Refuse a descriptor that would open more files than any real
        // split image needs (2 GiB extents: 8 TiB), with a clear error
        // instead of running out of file handles part-way.
        if lines.len() > MAX_EXTENTS {
            bail!(
                "VMDK descriptor lists {} extents; at most {MAX_EXTENTS} are supported",
                lines.len()
            );
        }
        let mut extents = Vec::with_capacity(lines.len());
        let mut paths = Vec::with_capacity(lines.len());
        let mut len = 0u64;
        let mut metadata = 0u64;
        for line in lines {
            if limits.stopped() {
                return Err(OpenStopped.into());
            }
            let extent_len = line
                .sectors
                .checked_mul(SECTOR)
                .context("VMDK extent size overflow")?;
            let kind = match line.kind.as_str() {
                "ZERO" => {
                    // D-244: a ZERO extent has no file of its own; the
                    // descriptor is the backing file that is watched.
                    paths.push(path.to_path_buf());
                    ExtentKind::Zero
                }
                "FLAT" => {
                    let (resolved, file) = open_extent(parent, &line.filename, allow_external)?;
                    let base = line.offset.saturating_mul(SECTOR);
                    if base
                        .checked_add(extent_len)
                        .context("VMDK extent overflow")?
                        > file.len()
                    {
                        bail!(
                            "VMDK flat extent '{}' is shorter than declared",
                            resolved.display()
                        );
                    }
                    paths.push(resolved);
                    ExtentKind::Flat { file, base }
                }
                "SPARSE" => {
                    let (resolved, file) = if self_sparse {
                        (path.to_path_buf(), RawFile::open(path)?)
                    } else {
                        open_extent(parent, &line.filename, allow_external)?
                    };
                    let image = VmdkSparse::open(&resolved, file, limits, &mut metadata)?;
                    paths.push(resolved);
                    ExtentKind::Sparse(image)
                }
                other => bail!("unsupported VMDK extent type '{other}'"),
            };
            extents.push(Extent {
                start: len,
                len: extent_len,
                kind,
            });
            len = len.checked_add(extent_len).context("VMDK size overflow")?;
        }

        if extents.is_empty() {
            bail!("VMDK descriptor has no extents");
        }
        Ok(Self {
            extents,
            paths,
            len,
        })
    }

    /// Backing files tracked for source-change detection.
    pub(crate) fn source_paths(&self) -> Vec<PathBuf> {
        let mut paths = self.paths.clone();
        paths.sort();
        paths.dedup();
        paths
    }
}

impl ImageSource for VmdkImage {
    fn len(&self) -> u64 {
        self.len
    }

    /// D-307: grain directories, each extent's full table cache, and one
    /// table per concurrent reader loading outside the cache lock.
    fn retained_bytes(&self, readers: usize) -> u64 {
        let mut total = (self.extents.capacity() * std::mem::size_of::<Extent>()) as u64;
        let mut largest_table = 0u64;
        for extent in &self.extents {
            if let ExtentKind::Sparse(sparse) = &extent.kind {
                let table = sparse.table_bytes as u64;
                largest_table = largest_table.max(table);
                let cache = table
                    .saturating_mul(TABLE_CACHE_SLOTS as u64)
                    .min(MAX_TABLE_CACHE_BYTES);
                total = total
                    .saturating_add((sparse.directory.capacity() * 4) as u64)
                    .saturating_add(cache);
            }
        }
        total.saturating_add(largest_table.saturating_mul(readers as u64))
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            if pos >= self.len {
                break;
            }
            let extent = self
                .extents
                .iter()
                .find(|e| pos >= e.start && pos < e.start + e.len)
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "VMDK hole"))?;
            let within = pos - extent.start;
            let want = (extent.len - within).min((buf.len() - done) as u64) as usize;
            let n = match &extent.kind {
                ExtentKind::Zero => {
                    fill_zeros(buf, done, want)?;
                    want
                }
                ExtentKind::Flat { file, base } => {
                    let end = done.checked_add(want).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "VMDK flat range")
                    })?;
                    let target = buf.get_mut(done..end).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "VMDK flat destination")
                    })?;
                    file.read_at(base + within, target)?
                }
                ExtentKind::Sparse(sparse) => {
                    let end = done.checked_add(want).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "VMDK sparse range")
                    })?;
                    let target = buf.get_mut(done..end).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "VMDK sparse destination")
                    })?;
                    sparse.read_at(within, target)?
                }
            };
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(done)
    }
}

#[derive(Debug)]
struct ExtentLine {
    sectors: u64,
    kind: String,
    filename: String,
    offset: u64,
}

fn read_descriptor(path: &Path, limits: &ContainerLimits) -> Result<String> {
    let file = RawFile::open(path)?;
    let file_len = file.len();
    let head = read_vec_at(&file, 0, file_len.min(512) as usize)?;
    if head.starts_with(b"KDMV") {
        let sector = le_u64(&head, 28, "VMDK descriptor sector")?;
        let sectors = le_u64(&head, 36, "VMDK descriptor size")?;
        if sector == 0 || sectors == 0 {
            bail!("VMDK sparse extent has no embedded descriptor");
        }
        let byte_offset = sector
            .checked_mul(SECTOR)
            .context("VMDK descriptor offset overflow")?;
        let byte_len = sectors
            .checked_mul(SECTOR)
            .context("VMDK descriptor size overflow")?;
        if byte_offset
            .checked_add(byte_len)
            .context("VMDK descriptor range overflow")?
            > file_len
        {
            bail!("VMDK embedded descriptor lies past the end of the file");
        }
        // D-143 (LZ-02): the declared size is bounded by a fixed cap and the
        // caller's budget before anything is allocated; the text copy below
        // is counted too.
        if byte_len > MAX_EMBEDDED_DESCRIPTOR {
            bail!(
                "VMDK embedded descriptor declares {byte_len} bytes (limit {MAX_EMBEDDED_DESCRIPTOR})"
            );
        }
        limits.check_metadata(
            "VMDK embedded descriptor",
            byte_len.saturating_mul(2),
            2 * MAX_EMBEDDED_DESCRIPTOR,
        )?;
        let byte_len = usize::try_from(byte_len).context("VMDK descriptor size overflow")?;
        let bytes = read_vec_at(&file, byte_offset, byte_len)?;
        return Ok(match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
        });
    }

    let prefix_len = file_len.min(DESCRIPTOR_PROBE) as usize;
    let prefix = read_vec_at(&file, 0, prefix_len)?;
    if !prefix.windows(20).any(|w| w == b"# Extent description") {
        bail!("'{}' is not a VMDK descriptor", path.display());
    }
    if file_len <= DESCRIPTOR_PROBE {
        return Ok(String::from_utf8_lossy(&prefix).into_owned());
    }
    // D-534 (N-I1): a descriptor is read whole or refused, never cut: a cut
    // one would open as a shorter disk without its later extents.
    if file_len > MAX_EMBEDDED_DESCRIPTOR {
        bail!(
            "the VMDK descriptor '{}' is {file_len} bytes; at most {MAX_EMBEDDED_DESCRIPTOR} \
             bytes are read",
            path.display()
        );
    }
    limits.check_metadata(
        "VMDK descriptor",
        file_len.saturating_mul(2),
        2 * MAX_EMBEDDED_DESCRIPTOR,
    )?;
    let whole = read_vec_at(&file, 0, usize::try_from(file_len)?)?;
    Ok(String::from_utf8_lossy(&whole).into_owned())
}

fn parse_descriptor(text: &str) -> Result<Vec<ExtentLine>> {
    let mut in_extents = false;
    let mut lines = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        if line.starts_with("# Extent description") {
            in_extents = true;
            continue;
        }
        if !in_extents || line.is_empty() || line.starts_with('#') {
            continue;
        }
        // D-288: a NOACCESS extent is part of the disk's address space; ending
        // the list there would silently shorten the disk and drop every
        // extent after it.
        if line.starts_with("NOACCESS") {
            bail!("VMDK NOACCESS extents are not supported: {line}");
        }
        if !line.starts_with("RW") && !line.starts_with("RDONLY") {
            break;
        }
        let tokens = tokenize(line)?;
        if tokens.len() < 3 {
            bail!("malformed VMDK extent line: {line}");
        }
        let size_token = tokens
            .get(1)
            .with_context(|| format!("malformed VMDK extent line: {line}"))?;
        let sectors: u64 = size_token
            .parse()
            .with_context(|| format!("invalid VMDK extent size in '{line}'"))?;
        let kind = tokens
            .get(2)
            .with_context(|| format!("malformed VMDK extent line: {line}"))?
            .to_ascii_uppercase();
        if kind == "ZERO" {
            lines.push(ExtentLine {
                sectors,
                kind,
                filename: String::new(),
                offset: 0,
            });
            continue;
        }
        if tokens.len() < 4 {
            bail!("VMDK {kind} extent needs a filename: {line}");
        }
        let offset = match tokens.get(4) {
            Some(value) => value
                .parse()
                .with_context(|| format!("invalid VMDK extent offset in '{line}'"))?,
            None => 0,
        };
        lines.push(ExtentLine {
            sectors,
            filename: tokens
                .get(3)
                .with_context(|| format!("VMDK {kind} extent needs a filename: {line}"))?
                .clone(),
            kind,
            offset,
        });
    }
    Ok(lines)
}

fn tokenize(line: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if quoted {
        bail!("unterminated quote in VMDK descriptor line: {line}");
    }
    if !current.is_empty() {
        out.push(current);
    }
    Ok(out)
}

/// Open a FLAT or SPARSE extent file named by the descriptor.
///
/// D-343 (review R7): the name is resolved and checked against the
/// descriptor directory, the resolved file is opened, and then the file
/// that was actually opened is checked again, by the path of its handle
/// ([`RawFile::opened_path`]) or, where the platform cannot give one, by
/// device and inode. Checking only the name and opening it later left a
/// window in which a symlink swapped into the directory could make the open
/// reach a file outside it.
fn open_extent(parent: &Path, name: &str, allow_external: bool) -> Result<(PathBuf, RawFile)> {
    let path = Path::new(name);
    if path.is_absolute() {
        if !allow_external {
            bail!(
                "VMDK absolute extent path '{name}' is not allowed (use --allow-external-extents to permit it)"
            );
        }
        return Ok((path.to_path_buf(), RawFile::open(path)?));
    }
    let joined = parent.join(path);
    let canonical_parent = std::fs::canonicalize(parent)
        .with_context(|| format!("cannot canonicalize VMDK directory {}", parent.display()))?;
    let canonical = std::fs::canonicalize(&joined)
        .with_context(|| format!("VMDK extent '{name}' cannot be resolved"))?;
    if allow_external {
        return Ok((canonical.clone(), RawFile::open(&canonical)?));
    }
    refuse_escape(name, &canonical_parent, &canonical)?;
    let file = RawFile::open(&canonical)?;
    match file.opened_path() {
        Some(opened) => refuse_escape(name, &canonical_parent, &opened)?,
        None => refuse_swapped(name, &file, &canonical)?,
    }
    Ok((canonical, file))
}

fn refuse_escape(name: &str, canonical_parent: &Path, resolved: &Path) -> Result<()> {
    if !resolved.starts_with(canonical_parent) {
        bail!(
            "VMDK extent '{}' escapes the descriptor directory (parent {}, resolved {}); use --allow-external-extents to permit it",
            name,
            canonical_parent.display(),
            resolved.display()
        );
    }
    Ok(())
}

/// D-343: the fallback check where the opened file's path is unknown.
fn refuse_swapped(name: &str, file: &RawFile, canonical: &Path) -> Result<()> {
    #[cfg(unix)]
    if !file.is_file_at(canonical) {
        bail!("VMDK extent '{name}' changed while it was being opened; open the image again");
    }
    #[cfg(not(unix))]
    let _ = (name, file, canonical);
    Ok(())
}

/// LRU of decoded grain tables.  Duplicate grain-directory entries share a
/// single allocation, so a tiny file with thousands of identical entries
/// cannot multiply memory (H-12).
#[derive(Default)]
struct TableCache {
    order: VecDeque<u32>,
    data: HashMap<u32, Arc<Vec<u32>>>,
    bytes: u64,
}

impl TableCache {
    /// Insert a freshly loaded table, or return the one another reader
    /// inserted while this one was loading (D-143, LZ-08). The lock is not
    /// held during the read, so two readers can load the same table; only a
    /// real insert is counted and queued for eviction.
    fn insert(&mut self, sector: u32, table: Vec<u32>, table_bytes: u64) -> Arc<Vec<u32>> {
        if let Some(existing) = self.data.get(&sector) {
            return Arc::clone(existing);
        }
        while !self.order.is_empty()
            && (self.data.len() >= TABLE_CACHE_SLOTS
                || self.bytes.saturating_add(table_bytes) > MAX_TABLE_CACHE_BYTES)
        {
            if let Some(old) = self.order.pop_front() {
                if let Some(removed) = self.data.remove(&old) {
                    self.bytes = self.bytes.saturating_sub((removed.len() * 4) as u64);
                }
            }
        }
        let table = Arc::new(table);
        self.order.push_back(sector);
        self.bytes = self.bytes.saturating_add(table_bytes);
        self.data.insert(sector, Arc::clone(&table));
        table
    }
}

/// One hosted-sparse VMDK extent, addressed in sectors.
struct VmdkSparse {
    file: RawFile,
    len: u64,
    grain_bytes: u64,
    num_gte: usize,
    /// Grain directory entries (table sector numbers).  Loaded once and
    /// bounded by `MAX_GD_ENTRIES` and the file length.
    directory: Vec<u32>,
    /// Lazily loaded, shared grain tables.
    tables: Mutex<TableCache>,
    table_bytes: usize,
    file_len: u64,
    zeroed_grain: bool,
}

impl VmdkSparse {
    /// `metadata` accumulates the open-time bytes of every sparse extent of
    /// one descriptor, so a split image is charged as a whole (D-143).
    fn open(
        path: &Path,
        file: RawFile,
        limits: &ContainerLimits,
        metadata: &mut u64,
    ) -> Result<Self> {
        let file_len = file.len();
        let header = read_vec_at(&file, 0, 512)?;
        if !header.starts_with(b"KDMV") {
            bail!("'{}' is not a VMDK sparse extent", path.display());
        }
        let version = le_u32(&header, 4, "VMDK version")?;
        if !(1..=3).contains(&version) {
            bail!("unsupported VMDK sparse version {version}");
        }
        let flags = le_u32(&header, 8, "VMDK flags")?;
        if flags & FLAG_COMPRESSED != 0 {
            bail!("compressed streamOptimized VMDK extents are not supported");
        }
        let capacity = le_u64(&header, 12, "VMDK capacity")?;
        let grain_size = le_u64(&header, 20, "VMDK grain size")?;
        let num_gte = le_u32(&header, 44, "VMDK grain table entries")? as usize;
        let mut gd_offset = le_u64(&header, 56, "VMDK grain directory offset")?;
        let compression = le_u16(&header, 77, "VMDK compression method")?;
        if compression != 0 {
            bail!("VMDK grain compression is not supported");
        }
        if grain_size == 0 || !grain_size.is_power_of_two() {
            bail!("invalid VMDK grain size {grain_size}");
        }
        if num_gte == 0 || capacity == 0 {
            bail!("VMDK sparse extent has no capacity");
        }
        if num_gte > MAX_GTE_PER_TABLE {
            bail!("VMDK grain table declares {num_gte} entries (limit {MAX_GTE_PER_TABLE})");
        }
        if gd_offset == GD_AT_END {
            if file_len < 1024 {
                bail!("VMDK stream-optimized extent is truncated");
            }
            let tail = read_vec_at(&file, file_len - 1024, 512)?;
            if !tail.starts_with(b"KDMV") {
                bail!("VMDK secondary extent header is missing");
            }
            gd_offset = le_u64(&tail, 56, "VMDK grain directory offset")?;
        }
        if gd_offset == 0 {
            bail!("VMDK sparse extent has no grain directory");
        }

        let per_table = (num_gte as u64)
            .checked_mul(grain_size)
            .context("VMDK grain table coverage overflow")?;
        let gd_count_u64 = capacity.div_ceil(per_table);
        if gd_count_u64 > MAX_GD_ENTRIES as u64 {
            bail!("VMDK grain directory declares {gd_count_u64} entries (limit {MAX_GD_ENTRIES})");
        }
        *metadata = metadata.saturating_add(gd_count_u64.saturating_mul(GD_BYTES_PER_ENTRY));
        limits.check_metadata(
            "VMDK grain directories",
            *metadata,
            MAX_GD_ENTRIES_NO_BUDGET * GD_BYTES_PER_ENTRY,
        )?;
        let gd_count = gd_count_u64 as usize;
        let gd_bytes = gd_count
            .checked_mul(4)
            .context("VMDK grain directory size overflow")?;
        let gd_start = gd_offset
            .checked_mul(SECTOR)
            .context("VMDK grain directory offset overflow")?;
        if gd_start
            .checked_add(gd_bytes as u64)
            .context("VMDK grain directory range overflow")?
            > file_len
        {
            bail!("VMDK grain directory lies past the end of the file");
        }
        let raw_gd = read_vec_at(&file, gd_start, gd_bytes)?;
        let zeroed_grain = flags & FLAG_ZEROED_GRAIN != 0;
        let mut directory: Vec<u32> = Vec::new();
        directory
            .try_reserve_exact(gd_count)
            .map_err(|_| anyhow!("cannot allocate the VMDK grain directory"))?;
        // D-243: the table cache keeps at most TABLE_CACHE_SLOTS tables and
        // MAX_TABLE_CACHE_BYTES bytes, and MAX_GTE_PER_TABLE bounds one
        // table, so a large image with many distinct tables is not refused:
        // only the cache's own bound decides what is retained.
        let table_bytes = num_gte
            .checked_mul(4)
            .context("VMDK grain table size overflow")?;
        for i in 0..gd_count {
            directory.push(le_u32(&raw_gd, i * 4, "VMDK grain directory entry")?);
        }

        Ok(Self {
            file,
            len: capacity
                .checked_mul(SECTOR)
                .context("VMDK extent size overflow")?,
            grain_bytes: grain_size
                .checked_mul(SECTOR)
                .context("VMDK grain size overflow")?,
            num_gte,
            directory,
            tables: Mutex::new(TableCache::default()),
            table_bytes,
            file_len,
            zeroed_grain,
        })
    }

    /// Fetch a grain table, loading it from the file on first use.  Duplicate
    /// directory entries share one cached allocation.  D-180 (M7): a table
    /// that cannot be read is an error, not a table of unallocated grains.
    fn table(&self, sector: u32) -> io::Result<Arc<Vec<u32>>> {
        let poisoned = || io::Error::other("VMDK grain-table cache lock poisoned");
        {
            let cache = self.tables.lock().map_err(|_| poisoned())?;
            if let Some(table) = cache.data.get(&sector) {
                return Ok(Arc::clone(table));
            }
        }
        let table_end = u64::from(sector)
            .checked_mul(SECTOR)
            .and_then(|start| start.checked_add(self.table_bytes as u64));
        if table_end.is_none_or(|end| end > self.file_len) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("VMDK grain table at sector {sector} lies past the end of the extent"),
            ));
        }
        let raw = read_vec_at(&self.file, u64::from(sector) * SECTOR, self.table_bytes)
            .map_err(|e| io::Error::other(format!("VMDK grain table at sector {sector}: {e:#}")))?;
        let mut table = Vec::with_capacity(self.num_gte);
        for chunk in raw.as_chunks::<4>().0 {
            table.push(u32::from_le_bytes(*chunk));
        }
        table.resize(self.num_gte, 0);
        let mut cache = self.tables.lock().map_err(|_| poisoned())?;
        Ok(cache.insert(sector, table, self.table_bytes as u64))
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            if pos >= self.len {
                break;
            }
            let grain = pos / self.grain_bytes;
            let within = pos % self.grain_bytes;
            let gd_index = (grain / self.num_gte as u64) as usize;
            let gte_index = (grain % self.num_gte as u64) as usize;
            // Missing or out-of-range directory entries read as zeros (H-23),
            // matching qemu-img behaviour for unallocated thin-provisioned
            // grains.  Only an explicit grain sector is dereferenced.
            let table_sector = match self.directory.get(gd_index) {
                Some(s) => *s,
                None => {
                    let zeros = (self.grain_bytes - within)
                        .min((buf.len() - done) as u64)
                        .min(self.len - pos) as usize;
                    fill_zeros(buf, done, zeros)?;
                    done += zeros;
                    continue;
                }
            };
            if table_sector == 0 || (self.zeroed_grain && table_sector == 1) {
                let zeros = (self.grain_bytes - within)
                    .min((buf.len() - done) as u64)
                    .min(self.len - pos) as usize;
                fill_zeros(buf, done, zeros)?;
                done += zeros;
                continue;
            }
            let sector = self
                .table(table_sector)?
                .get(gte_index)
                .copied()
                .unwrap_or(0);
            if sector == 0 || (self.zeroed_grain && sector == 1) {
                let zeros = (self.grain_bytes - within)
                    .min((buf.len() - done) as u64)
                    .min(self.len - pos) as usize;
                fill_zeros(buf, done, zeros)?;
                done += zeros;
                continue;
            }
            let file_offset = (u64::from(sector) * SECTOR)
                .checked_add(within)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "VMDK grain offset overflow")
                })?;
            // D-222 (Low 21): clamp to the extent's length like the zero paths.
            let want = (self.grain_bytes - within)
                .min((buf.len() - done) as u64)
                .min(self.len - pos) as usize;
            let end = done
                .checked_add(want)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "VMDK grain range"))?;
            let target = buf.get_mut(done..end).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "VMDK grain destination")
            })?;
            let n = self.file.read_at(file_offset, target)?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(done)
    }
}

#[cfg(test)]
// Test fixtures use fixed slices and expect valid layouts; the production
// parser above remains subject to the deny list.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// D-143 (LZ-08): a table loaded twice by racing readers is cached and
    /// counted once, and the second loader gets the cached copy.
    #[test]
    fn d143_table_cache_counts_a_racing_insert_once() {
        let mut cache = TableCache::default();
        let first = cache.insert(7, vec![1; 512], 2048);
        let second = cache.insert(7, vec![2; 512], 2048);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.bytes, 2048);
        assert_eq!(cache.order.len(), 1);
        assert_eq!(cache.data.len(), 1);
        for sector in 100..100 + TABLE_CACHE_SLOTS as u32 {
            cache.insert(sector, vec![0; 512], 2048);
        }
        assert_eq!(cache.data.len(), TABLE_CACHE_SLOTS);
        assert_eq!(cache.order.len(), TABLE_CACHE_SLOTS);
        assert_eq!(cache.bytes, 2048 * TABLE_CACHE_SLOTS as u64);
        assert!(!cache.data.contains_key(&7));
    }

    #[test]
    fn descriptor_tokens_respect_quotes() {
        let tokens = tokenize("RW 1024 SPARSE \"my disk-s001.vmdk\" 0").unwrap();
        assert_eq!(tokens, ["RW", "1024", "SPARSE", "my disk-s001.vmdk", "0"]);
    }

    /// D-288: a NOACCESS extent line is refused instead of ending the list.
    #[test]
    fn d288_noaccess_extent_is_refused() {
        let text =
            "# Extent description\nRW 8 FLAT \"a.img\" 0\nNOACCESS 8 ZERO\nRW 8 FLAT \"b.img\" 0\n";
        let err = parse_descriptor(text).unwrap_err();
        assert!(err.to_string().contains("NOACCESS"), "{err}");
    }

    /// D-343 (review R7): the check runs on the file that was opened. The
    /// handle's own path is the link's target, so an escape through a link is
    /// caught on what was opened, and the device-and-inode fallback notices a
    /// file replaced after the open.
    #[cfg(unix)]
    #[test]
    fn d343_extent_checks_the_opened_file_not_the_name() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("vm");
        let outside = root.path().join("other");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(dir.join("inside.bin"), [1u8; 512]).unwrap();
        std::fs::write(outside.join("secret.bin"), [2u8; 512]).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.bin"), dir.join("link.bin")).unwrap();

        let (resolved, file) = open_extent(&dir, "inside.bin", false).unwrap();
        let canonical_dir = std::fs::canonicalize(&dir).unwrap();
        assert!(resolved.starts_with(&canonical_dir));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert_eq!(file.opened_path().unwrap(), resolved);
        let Err(escape) = open_extent(&dir, "link.bin", false) else {
            panic!("a link out of the directory must be refused");
        };
        assert!(escape
            .to_string()
            .contains("escapes the descriptor directory"));
        assert!(open_extent(&dir, "link.bin", true).is_ok());

        let linked = RawFile::open(&dir.join("link.bin")).unwrap();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(refuse_escape("link.bin", &canonical_dir, &linked.opened_path().unwrap()).is_err());

        // The fallback: the name now points at another file than the handle.
        std::fs::rename(dir.join("inside.bin"), dir.join("moved.bin")).unwrap();
        std::fs::write(dir.join("inside.bin"), [3u8; 512]).unwrap();
        assert!(refuse_swapped("inside.bin", &file, &resolved).is_err());
        assert!(refuse_swapped("link.bin", &linked, &outside.join("secret.bin")).is_ok());
    }
}
