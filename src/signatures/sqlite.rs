//! SQLite 3 database files — D-137.
//!
//! The 100-byte header carries the page size and, when it is valid (written
//! by SQLite 3.7.0 or later: the change counter equals the version-valid-for
//! number), the database size in pages. The carve length is exactly
//! `page_size * page_count`; no footer is needed.
//!
//! Decode validation walks the whole file the way `PRAGMA integrity_check`
//! accounts for pages: the schema b-tree on page 1, every b-tree whose root
//! page the schema names, overflow chains, the freelist, pointer-map pages
//! and the lock-byte page. Every page must be used exactly once. Record
//! contents are not checked beyond the schema rows.
//!
//! The write-ahead log (`-wal`) and rollback journal (`-journal`) are separate
//! files and are not carved; a database in WAL mode is reported as such.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use super::{
    Analysis, Need, Validation, ValidationCheck, ValidationDetail, ValidationLimits, WorkExhausted,
    WorkMeter,
};

/// The 16-byte magic string, including its NUL terminator.
pub const MAGIC: &[u8; 16] = b"SQLite format 3\0";
/// Length of the database header, in bytes.
pub(crate) const HEADER_LEN: usize = 100;
/// Byte offset of the lock-byte ("pending byte") page.
const PENDING_BYTE: u64 = 0x4000_0000;
/// Cap on one assembled schema record (local part plus overflow).
const MAX_SCHEMA_RECORD: usize = 1024 * 1024;

fn be16(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes(<[u8; 2]>::try_from(bytes).ok()?))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(<[u8; 4]>::try_from(bytes).ok()?))
}

/// SQLite variable-length integer: `(value, length)`.
fn varint(data: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..9 {
        let byte = *data.get(at.checked_add(i)?)?;
        if i == 8 {
            return Some(((value << 8) | u64::from(byte), 9));
        }
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

/// The parsed database header.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Header {
    pub page_size: u32,
    pub usable: u32,
    pub page_count: u32,
    pub freelist_trunk: u32,
    pub freelist_count: u32,
    pub largest_root: u32,
    pub wal: bool,
    pub encoding: u32,
    pub sqlite_version: u32,
}

impl Header {
    /// File size in bytes, when it fits in memory addressing.
    pub fn size(&self) -> Option<usize> {
        usize::try_from(u64::from(self.page_size).checked_mul(u64::from(self.page_count))?).ok()
    }

    fn lock_page(&self) -> Option<u32> {
        let page = PENDING_BYTE / u64::from(self.page_size) + 1;
        u32::try_from(page).ok().filter(|p| *p <= self.page_count)
    }
}

/// Parse and check the header. `Err` is a rejection reason.
pub(crate) fn parse_header(data: &[u8]) -> Result<Header, String> {
    if !data.starts_with(MAGIC) {
        return Err("SQLite magic string missing".into());
    }
    let raw_page = be16(data, 16).ok_or("SQLite header cut")?;
    let page_size = if raw_page == 1 {
        65_536
    } else {
        u32::from(raw_page)
    };
    if !page_size.is_power_of_two() || !(512..=65_536).contains(&page_size) {
        return Err(format!("invalid SQLite page size {page_size}"));
    }
    let byte = |at: usize| data.get(at).copied().unwrap_or(0);
    let (write_version, read_version) = (byte(18), byte(19));
    if !(1..=2).contains(&write_version) || !(1..=2).contains(&read_version) {
        return Err(format!(
            "unsupported SQLite file format versions {write_version}/{read_version}"
        ));
    }
    if (byte(21), byte(22), byte(23)) != (64, 32, 32) {
        return Err("SQLite payload fractions are not 64/32/32".into());
    }
    let reserved = u32::from(byte(20));
    let usable = page_size.saturating_sub(reserved);
    if usable < 480 {
        return Err(format!("SQLite usable page size {usable} is below 480"));
    }
    if data.get(72..92).is_some_and(|r| r.iter().any(|b| *b != 0)) {
        return Err("SQLite reserved header bytes are not zero".into());
    }
    let field = |at: usize| be32(data, at).unwrap_or(0);
    let schema_format = field(44);
    if schema_format > 4 {
        return Err(format!("invalid SQLite schema format {schema_format}"));
    }
    let encoding = field(56);
    if encoding > 3 {
        return Err(format!("invalid SQLite text encoding {encoding}"));
    }
    let page_count = field(28);
    if page_count == 0 || field(24) != field(92) {
        // Before 3.7.0 the in-header size was not maintained; without it the
        // file length is unknown and a carve could not be bounded honestly.
        return Err(
            "SQLite in-header database size is not valid (pre-3.7.0 writer); length unknown".into(),
        );
    }
    let header = Header {
        page_size,
        usable,
        page_count,
        freelist_trunk: field(32),
        freelist_count: field(36),
        largest_root: field(52),
        wal: write_version == 2 || read_version == 2,
        encoding,
        sqlite_version: field(96),
    };
    if header.freelist_trunk > page_count
        || header.freelist_count >= page_count
        || header.largest_root > page_count
        || (header.freelist_trunk == 0) != (header.freelist_count == 0)
    {
        return Err("SQLite freelist or root fields exceed the page count".into());
    }
    if header.size().is_none() {
        return Err("SQLite database size does not fit in memory addressing".into());
    }
    Ok(header)
}

/// D-152: the database size in bytes that the header at the start of `data`
/// declares (page size times page count), when the header is valid and its
/// page count is trustworthy. B-06 uses it as the length of a split database.
pub(crate) fn declared_len(data: &[u8]) -> Option<u64> {
    if data.len() < HEADER_LEN {
        return None;
    }
    let header = parse_header(data).ok()?;
    u64::from(header.page_size).checked_mul(u64::from(header.page_count))
}

/// Cheap pre-filter on the bytes after the magic string.
pub(crate) fn plausible_header(buf: &[u8], rel: usize) -> bool {
    let (Some(raw_page), Some(fractions)) = (be16(buf, rel + 16), buf.get(rel + 21..rel + 24))
    else {
        return true;
    };
    let page = if raw_page == 1 {
        65_536
    } else {
        u32::from(raw_page)
    };
    page.is_power_of_two() && page >= 512 && fractions == [64, 32, 32]
}

fn describe(header: &Header) -> String {
    let encoding = match header.encoding {
        1 => "UTF-8",
        2 => "UTF-16le",
        3 => "UTF-16be",
        _ => "no encoding set",
    };
    let version = header.sqlite_version;
    format!(
        "SQLite database, {} page(s) of {} bytes, {encoding}, last written by SQLite {}.{}.{}",
        header.page_count,
        header.page_size,
        version / 1_000_000,
        version / 1000 % 1000,
        version % 1000
    )
}

const WAL_NOTE: &str =
    "database is in WAL mode; changes still in the separate -wal file are not part of this carve";

/// Structural analysis: header checks and the exact length.
pub fn analyze(data: &[u8], at_limit: bool) -> Need {
    if data.len() < HEADER_LEN {
        return if at_limit {
            Need::Reject("SQLite header cut".into())
        } else {
            Need::More
        };
    }
    let header = match parse_header(data) {
        Ok(header) => header,
        Err(reason) => return Need::Reject(reason),
    };
    match data.get(HEADER_LEN) {
        Some(0x0D | 0x05) => {}
        Some(_) => return Need::Reject("SQLite page 1 is not a table b-tree page".into()),
        None if at_limit => return Need::Reject("SQLite page 1 cut after the header".into()),
        None => return Need::More,
    }
    let Some(size) = header.size() else {
        return Need::Reject("SQLite database size overflows".into());
    };
    let mut notes = vec![describe(&header)];
    if header.wal {
        notes.push(WAL_NOTE.into());
    }
    if data.len() < size {
        if !at_limit {
            return Need::More;
        }
        let page = header.page_size as usize;
        let pages = data.len() / page;
        if pages == 0 {
            return Need::Reject("SQLite database cut inside page 1".into());
        }
        notes.insert(
            0,
            format!(
                "truncated SQLite database: {pages} of {} page(s) present; no repair",
                header.page_count
            ),
        );
        return Need::Analyzed(Analysis {
            end: pages * page,
            complete: false,
            // The header passed every check; the pages present are the
            // database's own and readable by page-level recovery tools.
            score: 60,
            width: None,
            height: None,
            notes,
            repair_suffix: &[],
            integrity_checks: Vec::new(),
            validated_prefix: 0,
        });
    }
    Need::Analyzed(Analysis {
        end: size,
        complete: true,
        score: 100,
        width: None,
        height: None,
        notes,
        repair_suffix: &[],
        integrity_checks: Vec::new(),
        validated_prefix: 0,
    })
}

/// Which b-tree family a page belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Table,
    Index,
}

/// One cell to parse (H-22: grouped instead of a long argument list).
#[derive(Clone, Copy)]
struct CellAt<'b> {
    page: u32,
    bytes: &'b [u8],
    cell: usize,
    family: Family,
    interior: bool,
    schema: bool,
}

/// Page accounting state for the decode walk.
struct Walker<'a> {
    data: &'a [u8],
    header: Header,
    used: Vec<u64>,
    /// D-152: pages whose own content was parsed: b-tree pages and freelist
    /// trunks. Overflow pages are followed by their link only, and nothing
    /// reads a freelist leaf or a pointer-map page. Empty, and never written,
    /// unless the walk is a junction check: plain validation does not pay for it.
    checked: Vec<u64>,
    /// D-156: overflow pages whose non-zero link the walk followed. Empty,
    /// and never written, unless the walk is D-156's junction check.
    linked: Vec<u64>,
    work: Option<&'a WorkMeter>,
    roots: Vec<u32>,
    btree_pages: u64,
    overflow_pages: u64,
}

type Step<T> = Result<Result<T, String>, WorkExhausted>;

impl<'a> Walker<'a> {
    fn mark(&mut self, page: u32, what: &str) -> Result<(), String> {
        if page == 0 || page > self.header.page_count {
            return Err(format!(
                "{what} page {page} is outside the database ({} pages)",
                self.header.page_count
            ));
        }
        let index = (page - 1) as usize;
        let word = self
            .used
            .get_mut(index / 64)
            .ok_or_else(|| format!("{what} page {page} out of range"))?;
        let bit = 1u64 << (index % 64);
        if *word & bit != 0 {
            return Err(format!("{what} page {page} is used twice"));
        }
        *word |= bit;
        Ok(())
    }

    /// Record that the content of `page` was parsed.
    fn mark_checked(&mut self, page: u32) {
        let index = (page as usize).saturating_sub(1);
        if let Some(word) = self.checked.get_mut(index / 64) {
            *word |= 1u64 << (index % 64);
        }
    }

    fn is_checked(&self, page: u32) -> bool {
        bit_set(&self.checked, page)
    }

    /// Record that the walk followed the non-zero link of overflow `page`.
    fn mark_linked(&mut self, page: u32) {
        let index = (page as usize).saturating_sub(1);
        if let Some(word) = self.linked.get_mut(index / 64) {
            *word |= 1u64 << (index % 64);
        }
    }

    /// The first page that nothing used, if any.
    fn first_unused(&self) -> Option<u32> {
        (1..=self.header.page_count).find(|p| {
            let index = (*p - 1) as usize;
            self.used
                .get(index / 64)
                .is_none_or(|w| w & (1u64 << (index % 64)) == 0)
        })
    }

    fn page(&self, page: u32) -> Result<&'a [u8], String> {
        let size = self.header.page_size as usize;
        let start = (page as usize).saturating_sub(1).saturating_mul(size);
        self.data
            .get(start..start.saturating_add(size))
            .ok_or_else(|| format!("page {page} is outside the carve"))
    }

    fn charge(&self) -> Result<(), WorkExhausted> {
        match self.work {
            Some(meter) => meter.charge(u64::from(self.header.page_size)),
            None => Ok(()),
        }
    }

    /// Local payload size for a cell carrying `payload` bytes.
    fn local_size(&self, payload: u64, leaf_table: bool) -> u64 {
        let u = u64::from(self.header.usable);
        let max_local = if leaf_table {
            u - 35
        } else {
            (u - 12) * 64 / 255 - 23
        };
        let min_local = (u - 12) * 32 / 255 - 23;
        if payload <= max_local {
            return payload;
        }
        let k = min_local + (payload - min_local) % (u - 4);
        if k <= max_local {
            k
        } else {
            min_local
        }
    }

    /// Follow an overflow chain; optionally append its bytes to `collect`.
    fn overflow(
        &mut self,
        first: u32,
        mut remaining: u64,
        mut collect: Option<&mut Vec<u8>>,
    ) -> Step<()> {
        let mut page = first;
        let chunk = u64::from(self.header.usable - 4);
        while remaining > 0 {
            if let Err(e) = self.mark(page, "overflow") {
                return Ok(Err(e));
            }
            self.charge()?;
            self.overflow_pages += 1;
            let bytes = match self.page(page) {
                Ok(bytes) => bytes,
                Err(e) => return Ok(Err(e)),
            };
            let take = remaining.min(chunk);
            if let Some(buf) = collect.as_deref_mut() {
                if buf.len() < MAX_SCHEMA_RECORD {
                    if let Some(part) = bytes.get(4..4 + take as usize) {
                        buf.extend_from_slice(part);
                    }
                }
            }
            remaining -= take;
            let at = page;
            page = be32(bytes, 0).unwrap_or(0);
            if remaining > 0 && page == 0 {
                return Ok(Err("overflow chain ends early".into()));
            }
            if remaining > 0 {
                self.mark_linked(at);
            }
        }
        // SQLite follows an overflow chain until a zero link, so the last
        // page must not point anywhere.
        if page != 0 {
            return Ok(Err(format!(
                "overflow chain continues to page {page} after its last page"
            )));
        }
        Ok(Ok(()))
    }

    /// Walk one b-tree from `root`. When `schema` is set, the leaf rows are
    /// parsed as `sqlite_schema` records and their root pages collected.
    fn tree(&mut self, root: u32, schema: bool) -> Step<()> {
        let mut stack = vec![(root, None::<Family>)];
        while let Some((page, expected)) = stack.pop() {
            if let Err(e) = self.mark(page, "b-tree") {
                return Ok(Err(e));
            }
            self.charge()?;
            self.btree_pages += 1;
            match self.tree_page(page, expected, schema, &mut stack)? {
                Ok(()) => {}
                Err(e) => return Ok(Err(e)),
            }
        }
        Ok(Ok(()))
    }

    fn tree_page(
        &mut self,
        page: u32,
        expected: Option<Family>,
        schema: bool,
        stack: &mut Vec<(u32, Option<Family>)>,
    ) -> Step<()> {
        let bytes = match self.page(page) {
            Ok(bytes) => bytes,
            Err(e) => return Ok(Err(e)),
        };
        let usable = self.header.usable as usize;
        let h = if page == 1 { HEADER_LEN } else { 0 };
        let kind = bytes.get(h).copied().unwrap_or(0);
        let (family, interior) = match kind {
            0x0D => (Family::Table, false),
            0x05 => (Family::Table, true),
            0x0A => (Family::Index, false),
            0x02 => (Family::Index, true),
            other => return Ok(Err(format!("page {page} has b-tree type {other:#04x}"))),
        };
        if expected.is_some_and(|f| f != family) {
            return Ok(Err(format!("page {page} mixes table and index b-trees")));
        }
        let cells = usize::from(be16(bytes, h + 3).unwrap_or(0));
        let content = match be16(bytes, h + 5).unwrap_or(0) {
            0 => 65_536,
            n => usize::from(n),
        };
        let header_len = if interior { 12 } else { 8 };
        let pointers = h + header_len;
        let pointers_end = pointers + 2 * cells;
        if pointers_end > usable || (cells > 0 && pointers_end > content) {
            return Ok(Err(format!("page {page} cell pointer array overflows")));
        }
        if interior {
            let right = be32(bytes, h + 8).unwrap_or(0);
            stack.push((right, Some(family)));
        }
        let mut last_key: Option<i64> = None;
        for i in 0..cells {
            let cell = usize::from(be16(bytes, pointers + 2 * i).unwrap_or(0));
            if cell < pointers_end || cell >= usable {
                return Ok(Err(format!("page {page} cell {i} points outside the page")));
            }
            let at = CellAt {
                page,
                bytes,
                cell,
                family,
                interior,
                schema,
            };
            let key = match self.cell(&at, stack)? {
                Ok(key) => key,
                Err(e) => return Ok(Err(e)),
            };
            // Table rowids (leaf) and keys (interior) increase within a page.
            // A rowid is a signed 64-bit integer stored as a varint.
            if let Some(key) = key.map(|k| k as i64) {
                if last_key.is_some_and(|last| key <= last) {
                    return Ok(Err(format!("page {page} rowids are out of order")));
                }
                last_key = Some(key);
            }
        }
        self.mark_checked(page);
        Ok(Ok(()))
    }

    /// Check one cell; returns the rowid or key of a table cell.
    fn cell(
        &mut self,
        cell_at: &CellAt<'_>,
        stack: &mut Vec<(u32, Option<Family>)>,
    ) -> Step<Option<u64>> {
        let CellAt {
            page,
            bytes,
            cell,
            family,
            interior,
            schema,
        } = *cell_at;
        let bad = || format!("page {page} cell at {cell} is malformed");
        let mut at = cell;
        if interior {
            let Some(child) = be32(bytes, at) else {
                return Ok(Err(bad()));
            };
            stack.push((child, Some(family)));
            at += 4;
            if family == Family::Table {
                return Ok(match varint(bytes, at) {
                    Some((key, _)) => Ok(Some(key)),
                    None => Err(bad()),
                });
            }
        }
        let Some((payload, len)) = varint(bytes, at) else {
            return Ok(Err(bad()));
        };
        at += len;
        let mut rowid = None;
        if family == Family::Table {
            let Some((id, len)) = varint(bytes, at) else {
                return Ok(Err(bad()));
            };
            rowid = Some(id);
            at += len;
        }
        let local = self.local_size(payload, family == Family::Table && !interior) as usize;
        let overflow = payload > local as u64;
        let end = at + local + if overflow { 4 } else { 0 };
        if end > self.header.usable as usize {
            return Ok(Err(format!(
                "page {page} cell at {cell} runs past the page"
            )));
        }
        if !record_fits(bytes.get(at..at + local).unwrap_or(&[]), payload) {
            return Ok(Err(format!(
                "page {page} cell at {cell} holds a record whose header does not match its size"
            )));
        }
        let collect = schema && family == Family::Table && !interior;
        let mut record = Vec::new();
        if collect {
            record.extend_from_slice(bytes.get(at..at + local).unwrap_or(&[]));
        }
        if overflow {
            let first = be32(bytes, at + local).unwrap_or(0);
            let rest = payload - local as u64;
            let result = self.overflow(first, rest, collect.then_some(&mut record))?;
            if let Err(e) = result {
                return Ok(Err(e));
            }
        }
        if collect {
            if let Some(root) = schema_root(&record) {
                self.roots.push(root);
            }
        }
        Ok(Ok(rowid))
    }

    fn freelist(&mut self) -> Step<u64> {
        let mut trunk = self.header.freelist_trunk;
        let mut total = 0u64;
        let max_leaves = (self.header.usable / 4).saturating_sub(2);
        while trunk != 0 {
            if let Err(e) = self.mark(trunk, "freelist trunk") {
                return Ok(Err(e));
            }
            self.charge()?;
            let bytes = match self.page(trunk) {
                Ok(bytes) => bytes,
                Err(e) => return Ok(Err(e)),
            };
            let next = be32(bytes, 0).unwrap_or(0);
            let leaves = be32(bytes, 4).unwrap_or(0);
            if leaves > max_leaves {
                return Ok(Err(format!("freelist trunk {trunk} lists {leaves} leaves")));
            }
            for i in 0..leaves as usize {
                let leaf = be32(bytes, 8 + 4 * i).unwrap_or(0);
                if let Err(e) = self.mark(leaf, "freelist leaf") {
                    return Ok(Err(e));
                }
            }
            self.mark_checked(trunk);
            total += 1 + u64::from(leaves);
            trunk = next;
        }
        Ok(Ok(total))
    }

    fn special_pages(&mut self) -> Result<u64, String> {
        let mut count = 0u64;
        let lock = self.header.lock_page();
        if let Some(lock) = lock {
            self.mark(lock, "lock-byte")?;
            count += 1;
        }
        if self.header.largest_root != 0 {
            // Auto-vacuum: pointer-map pages at 2, 2+N, 2+2N, ... skipping the
            // lock-byte page (SQLite's ptrmapPageno).
            let per_map = self.header.usable / 5 + 1;
            let mut index = 0u32;
            while let Some(mut page) = index.checked_mul(per_map).and_then(|p| p.checked_add(2)) {
                if Some(page) == lock {
                    page += 1;
                }
                if page > self.header.page_count {
                    break;
                }
                self.mark(page, "pointer-map")?;
                count += 1;
                index += 1;
            }
        }
        Ok(count)
    }
}

/// Whether a record's header (at the start of its local payload) parses and
/// its column sizes add up to the payload size. A header that spills into
/// the overflow chain is not checked.
fn record_fits(local: &[u8], payload: u64) -> bool {
    let Some((header_len, width)) = varint(local, 0) else {
        return false;
    };
    if header_len < width as u64 || header_len > payload {
        return false;
    }
    let Ok(header_end) = usize::try_from(header_len) else {
        return false;
    };
    if header_end > local.len() {
        return true;
    }
    let mut pos = width;
    let mut body = 0u64;
    while pos < header_end {
        let Some((serial, len)) = varint(local, pos) else {
            return false;
        };
        pos += len;
        let Some(size) = serial_len(serial) else {
            return false;
        };
        body = body.saturating_add(size as u64);
    }
    pos == header_end && header_len.saturating_add(body) == payload
}

/// Serial-type length for a record column.
fn serial_len(serial: u64) -> Option<usize> {
    Some(match serial {
        0 | 8 | 9 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 | 7 => 8,
        10 | 11 => return None,
        n => usize::try_from((n - 12) / 2).ok()?,
    })
}

fn read_int(bytes: &[u8], serial: u64) -> Option<i64> {
    let len = match serial {
        8 => return Some(0),
        9 => return Some(1),
        1..=6 => serial_len(serial)?,
        _ => return None,
    };
    let raw = bytes.get(..len)?;
    let mut value: i64 = if raw.first().is_some_and(|b| b & 0x80 != 0) {
        -1
    } else {
        0
    };
    for byte in raw {
        value = (value << 8) | i64::from(*byte);
    }
    Some(value)
}

/// Root page from one `sqlite_schema` row (type, name, `tbl_name`, rootpage,
/// sql). Views and triggers have root page 0.
fn schema_root(record: &[u8]) -> Option<u32> {
    let (header_len, mut at) = varint(record, 0)?;
    let header_len = usize::try_from(header_len).ok()?;
    let mut serials = Vec::with_capacity(5);
    while at < header_len && serials.len() < 4 {
        let (serial, len) = varint(record, at)?;
        serials.push(serial);
        at += len;
    }
    let mut body = header_len;
    for serial in serials.get(..3)? {
        body = body.checked_add(serial_len(*serial)?)?;
    }
    let root = read_int(record.get(body..)?, *serials.get(3)?)?;
    u32::try_from(root).ok().filter(|r| *r > 0)
}

/// A page walk that accounted for every page of the database.
struct Walked<'a> {
    walker: Walker<'a>,
    /// B-trees walked: the schema and every root it names.
    trees: usize,
    free: u64,
    special: u64,
}

/// The page accounting walk that validation and the junction check share.
/// `Ok(Err(reason))` when a page is missing, used twice or malformed.
/// `maps` is [`PageMaps::Used`] for validation and [`PageMaps::UsedAndChecked`]
/// for the junction check, which also records the pages whose content was parsed.
fn walk<'a>(
    data: &'a [u8],
    header: Header,
    maps: PageMaps,
    work: Option<&'a WorkMeter>,
) -> Step<Walked<'a>> {
    let words = (header.page_count as usize).div_ceil(64);
    let checked = match maps {
        PageMaps::Used => Vec::new(),
        PageMaps::UsedAndChecked | PageMaps::UsedCheckedLinked => vec![0u64; words],
    };
    let linked = match maps {
        PageMaps::UsedCheckedLinked => vec![0u64; words],
        _ => Vec::new(),
    };
    let mut walker = Walker {
        data,
        header,
        used: vec![0u64; words],
        checked,
        linked,
        work,
        roots: Vec::new(),
        btree_pages: 0,
        overflow_pages: 0,
    };
    let special = match walker.special_pages() {
        Ok(n) => n,
        Err(e) => return Ok(Err(e)),
    };
    if let Err(e) = walker.tree(1, true)? {
        return Ok(Err(format!("schema b-tree: {e}")));
    }
    let roots = std::mem::take(&mut walker.roots);
    for root in &roots {
        if let Err(e) = walker.tree(*root, false)? {
            return Ok(Err(format!("b-tree rooted at page {root}: {e}")));
        }
    }
    let free = match walker.freelist()? {
        Ok(n) => n,
        Err(e) => return Ok(Err(e)),
    };
    if free != u64::from(header.freelist_count) {
        return Ok(Err(format!(
            "freelist holds {free} page(s), header says {}",
            header.freelist_count
        )));
    }
    if let Some(page) = walker.first_unused() {
        return Ok(Err(format!("page {page} is never used")));
    }
    Ok(Ok(Walked {
        walker,
        trees: roots.len() + 1,
        free,
        special,
    }))
}

/// Which page maps a walk keeps; each is one bit a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageMaps {
    /// The map of used pages that validation needs.
    Used,
    /// D-152: also the map of pages whose content was parsed, for the
    /// junction check of a stitched database.
    UsedAndChecked,
    /// D-156: also the map of overflow pages whose non-zero link was
    /// followed, for the junctions of an index-placed database.
    UsedCheckedLinked,
}

/// Whether the page maps of a database of `header.page_count` pages fit the
/// validator's memory budget. Plain validation keeps one map, so it accepts
/// the same databases as before D-152; the junction check keeps two.
fn page_maps_fit(header: &Header, maps: PageMaps, limits: ValidationLimits) -> bool {
    let words = (header.page_count as usize).div_ceil(64) as u64;
    let per_word = match maps {
        PageMaps::Used => 8,
        PageMaps::UsedAndChecked => 16,
        PageMaps::UsedCheckedLinked => 24,
    };
    words.saturating_mul(per_word) <= limits.max_validator_memory
}

/// Decode validation: every page of the database is accounted for exactly
/// once by the b-trees, overflow chains, freelist and special pages.
pub(crate) fn validate_meter(
    data: &[u8],
    analysis: &Analysis,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<ValidationDetail, WorkExhausted> {
    let header = match parse_header(data) {
        Ok(header) => header,
        Err(reason) => return Ok(failed(reason)),
    };
    if !analysis.complete || header.size() != Some(data.len()) {
        return Ok(failed(format!(
            "truncated SQLite database: {} of {} page(s) present",
            data.len() / header.page_size as usize,
            header.page_count
        )));
    }
    if !page_maps_fit(&header, PageMaps::Used, limits) {
        return Ok(ValidationDetail {
            validation: Validation::Unverified,
            notes: vec!["page map exceeds validator budget".into()],
            checks: vec![ValidationCheck::new("sqlite_pages", None, "not checked")],
            validated_bytes: 0,
        });
    }
    let walked = match walk(data, header, PageMaps::Used, work)? {
        Ok(walked) => walked,
        Err(reason) => return Ok(failed(reason)),
    };
    let note = format!(
        "{} b-tree(s): {} b-tree, {} overflow, {} freelist and {} special page(s); \
         all {} page(s) accounted for",
        walked.trees,
        walked.walker.btree_pages,
        walked.walker.overflow_pages,
        walked.free,
        walked.special,
        header.page_count
    );
    // The WAL note is already in the analysis notes.
    Ok(ValidationDetail {
        validation: Validation::Decoded,
        notes: vec![note.clone()],
        checks: vec![ValidationCheck::new("sqlite_pages", Some(true), note)],
        validated_bytes: data.len() as u64,
    })
}

/// D-152: whether both pages next to the junction of a stitched database are
/// pages whose own content the page walk parsed: b-tree pages, whose cells
/// have to make sense, and freelist trunks. `head_len` is where the first
/// fragment ends. Overflow pages are followed by their link only, and nothing
/// reads a freelist leaf, so a stitch that meets one at the junction could
/// have lost or replaced its bytes and still pass the walk. A junction
/// inside a page needs that page and the next one, the first that is wholly
/// the second fragment's, parsed (D-766).
pub(crate) fn junction_checked(
    data: &[u8],
    head_len: u64,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<bool, WorkExhausted> {
    let Ok(header) = parse_header(data) else {
        return Ok(false);
    };
    if header.size() != Some(data.len())
        || !page_maps_fit(&header, PageMaps::UsedAndChecked, limits)
    {
        return Ok(false);
    }
    let size = u64::from(header.page_size);
    let (Some(last_head_byte), true) = (head_len.checked_sub(1), head_len < data.len() as u64)
    else {
        return Ok(false);
    };
    let (Ok(before), Ok(after)) = (
        u32::try_from(last_head_byte / size + 1),
        u32::try_from(head_len / size + 1),
    ) else {
        return Ok(false);
    };
    let Ok(walked) = walk(data, header, PageMaps::UsedAndChecked, work)? else {
        return Ok(false);
    };
    if before != after {
        return Ok(walked.walker.is_checked(before) && walked.walker.is_checked(after));
    }
    // D-766 (review N11): a seam inside one page makes `before` and `after`
    // the same page, so checking it alone only proves that the mixed page
    // parsed. Its start (the page header and what the walk reads first) is
    // the head's, but the tail's bytes in it may be bytes nothing reads, such
    // as a trunk past its leaf list. The tail side then needs the next page,
    // which is wholly the tail's, parsed as well.
    let tail_side = after
        .checked_add(1)
        .is_some_and(|p| walked.walker.is_checked(p));
    Ok(walked.walker.is_checked(before) && tail_side)
}

fn bit_set(map: &[u64], page: u32) -> bool {
    let index = (page as usize).saturating_sub(1);
    map.get(index / 64)
        .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
}

/// D-156: whether every junction of a database whose pages were placed by
/// its own index lies between clusters that are proven at their place.
/// `cuts` are where each piece after the first starts, all multiples of the
/// volume's cluster size `cluster`. A page is proven when the walk parsed
/// its content (as D-152) or when it is an overflow page whose non-zero link
/// the walk followed: the walk uses every page exactly once, so that link
/// can only be the one page the rest of the database leaves for it, and a
/// page from elsewhere passes only if it holds the same four bytes. The last
/// page of a chain (link zero) and freelist leaves prove nothing. A piece
/// can only break at a cluster boundary, so the cluster on each side of a
/// junction is proven when any page in it is. One walk serves every
/// junction; with none, the database only has to pass the walk.
pub(crate) fn index_junctions_proven(
    data: &[u8],
    cuts: &[u64],
    cluster: u64,
    limits: ValidationLimits,
    work: Option<&WorkMeter>,
) -> Result<bool, WorkExhausted> {
    let Ok(header) = parse_header(data) else {
        return Ok(false);
    };
    if header.size() != Some(data.len())
        || !page_maps_fit(&header, PageMaps::UsedCheckedLinked, limits)
    {
        return Ok(false);
    }
    let Ok(walked) = walk(data, header, PageMaps::UsedCheckedLinked, work)? else {
        return Ok(false);
    };
    let size = u64::from(header.page_size);
    let len = data.len() as u64;
    if cluster < size || !cluster.is_multiple_of(size) {
        return Ok(false);
    }
    // Pages numbered from one; `from..to` are byte offsets in the file.
    let proven = |from: u64, to: u64| {
        (from / size + 1..=to.min(len).div_ceil(size)).any(|page| {
            u32::try_from(page)
                .is_ok_and(|p| walked.walker.is_checked(p) || bit_set(&walked.walker.linked, p))
        })
    };
    Ok(cuts.iter().all(|&cut| {
        cut >= cluster
            && cut < len
            && cut.is_multiple_of(cluster)
            && proven(cut - cluster, cut)
            && proven(cut, cut + cluster)
    }))
}

fn failed(reason: String) -> ValidationDetail {
    ValidationDetail {
        validation: Validation::Partial,
        notes: vec![reason.clone()],
        checks: vec![ValidationCheck::new("sqlite_pages", Some(false), reason)],
        validated_bytes: 0,
    }
}

#[cfg(test)]
// Fixtures use fixed layouts.
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A two-page database: schema with one table whose root is page 2.
    pub(crate) fn tiny_db() -> Vec<u8> {
        let ps = 512usize;
        let mut db = vec![0u8; ps * 2];
        db[..16].copy_from_slice(MAGIC);
        db[16..18].copy_from_slice(&512u16.to_be_bytes());
        db[18] = 1;
        db[19] = 1;
        db[21] = 64;
        db[22] = 32;
        db[23] = 32;
        db[24..28].copy_from_slice(&3u32.to_be_bytes());
        db[28..32].copy_from_slice(&2u32.to_be_bytes());
        db[44..48].copy_from_slice(&4u32.to_be_bytes());
        db[56..60].copy_from_slice(&1u32.to_be_bytes());
        db[92..96].copy_from_slice(&3u32.to_be_bytes());
        db[96..100].copy_from_slice(&3_045_001u32.to_be_bytes());
        // Schema row: header length 6; serial types for "table" (23), "t"
        // (15), "t" (15), rootpage as a 1-byte integer (1) and the SQL text.
        let sql = b"CREATE TABLE t";
        let mut record = vec![6u8, 23, 15, 15, 1, (13 + 2 * sql.len()) as u8];
        record.extend_from_slice(b"table");
        record.extend_from_slice(b"t");
        record.extend_from_slice(b"t");
        record.push(2); // rootpage
        record.extend_from_slice(sql);
        let mut cell = vec![record.len() as u8, 1u8];
        cell.extend_from_slice(&record);
        let cell_at = ps - cell.len();
        db[cell_at..ps].copy_from_slice(&cell);
        db[100] = 0x0D;
        db[103..105].copy_from_slice(&1u16.to_be_bytes());
        db[105..107].copy_from_slice(&(cell_at as u16).to_be_bytes());
        db[108..110].copy_from_slice(&(cell_at as u16).to_be_bytes());
        // Page 2: empty leaf table.
        db[ps] = 0x0D;
        db[ps + 5..ps + 7].copy_from_slice(&(ps as u16).to_be_bytes());
        db
    }

    #[test]
    fn d137_tiny_db_is_complete_and_verified() {
        let mut data = tiny_db();
        let len = data.len();
        data.extend_from_slice(&[0x55; 700]);
        let Need::Analyzed(a) = analyze(&data, false) else {
            panic!("not analyzed");
        };
        assert!(a.complete);
        assert_eq!(a.end, len);
        let d = validate_meter(&data[..len], &a, ValidationLimits::default(), None).unwrap();
        assert_eq!(d.validation, Validation::Decoded, "{:?}", d.notes);
    }

    /// `tiny_db` with rows on page 2: each `(rowid, record)` becomes a cell.
    fn db_with_rows(rows: &[(u8, &[u8])]) -> Vec<u8> {
        let ps = 512usize;
        let mut db = tiny_db();
        let mut end = 2 * ps;
        for (i, (rowid, record)) in rows.iter().enumerate() {
            let mut cell = vec![record.len() as u8, *rowid];
            cell.extend_from_slice(record);
            end -= cell.len();
            db[end..end + cell.len()].copy_from_slice(&cell);
            db[ps + 8 + 2 * i..ps + 10 + 2 * i].copy_from_slice(&((end - ps) as u16).to_be_bytes());
        }
        db[ps + 3..ps + 5].copy_from_slice(&(rows.len() as u16).to_be_bytes());
        db[ps + 5..ps + 7].copy_from_slice(&((end - ps) as u16).to_be_bytes());
        db
    }

    fn decode(data: &[u8]) -> ValidationDetail {
        let Need::Analyzed(a) = analyze(data, true) else {
            panic!("not analyzed");
        };
        validate_meter(data, &a, ValidationLimits::default(), None).unwrap()
    }

    #[test]
    fn d137_rows_are_checked_for_order_and_record_size() {
        // Header length 2, one 1-byte integer column, value 7.
        let row: &[u8] = &[2, 1, 7];
        let ok = decode(&db_with_rows(&[(3, row), (5, row)]));
        assert_eq!(ok.validation, Validation::Decoded, "{:?}", ok.notes);
        let swapped = decode(&db_with_rows(&[(5, row), (3, row)]));
        assert_eq!(swapped.validation, Validation::Partial);
        assert!(
            swapped.notes[0].contains("out of order"),
            "{:?}",
            swapped.notes
        );
        // A 2-byte integer column does not fit a 3-byte record.
        let bad: &[u8] = &[2, 2, 7];
        let wrong = decode(&db_with_rows(&[(3, bad)]));
        assert_eq!(wrong.validation, Validation::Partial);
        assert!(wrong.notes[0].contains("record"), "{:?}", wrong.notes);
    }

    #[test]
    fn d137_short_buffer_asks_for_more_then_truncates() {
        let data = tiny_db();
        assert!(matches!(analyze(&data[..600], false), Need::More));
        let Need::Analyzed(a) = analyze(&data[..600], true) else {
            panic!("not analyzed");
        };
        assert!(!a.complete);
        assert_eq!(a.end, 512);
    }

    #[test]
    fn d137_unreferenced_page_is_partial() {
        let mut data = tiny_db();
        // Point the schema row at a page past the end of the database.
        let at = data[..512].iter().rposition(|b| *b == 2).unwrap();
        data[at] = 3;
        let Need::Analyzed(a) = analyze(&data, true) else {
            panic!("not analyzed");
        };
        let d = validate_meter(&data, &a, ValidationLimits::default(), None).unwrap();
        assert_eq!(d.validation, Validation::Partial);
    }

    #[test]
    fn d137_header_rejects() {
        let mut data = tiny_db();
        data[92] = 9; // version-valid-for no longer matches
        assert!(matches!(analyze(&data, true), Need::Reject(r) if r.contains("pre-3.7.0")));
        let mut data = tiny_db();
        data[16] = 3; // page size 0x0300
        assert!(matches!(analyze(&data, true), Need::Reject(_)));
        assert!(!plausible_header(&data, 0));
    }

    #[test]
    fn d137_varint() {
        assert_eq!(varint(&[0x7f], 0), Some((0x7f, 1)));
        assert_eq!(varint(&[0x81, 0x00], 0), Some((0x80, 2)));
        assert_eq!(varint(&[0xff; 9], 0), Some((u64::MAX, 9)));
        assert_eq!(varint(&[0x81], 0), None);
    }

    #[test]
    fn d137_garbage_never_panics() {
        let base = tiny_db();
        let mut noisy = base.clone();
        for i in 0..noisy.len() {
            noisy[i] = noisy[i].wrapping_mul(13).wrapping_add(i as u8);
            if let Need::Analyzed(a) = analyze(&noisy, true) {
                let _ = validate_meter(&noisy, &a, ValidationLimits::default(), None);
            }
            noisy[i] = base[i];
        }
    }

    /// `tiny_db` followed by a freelist trunk (page 3) and one freelist leaf
    /// (page 4): two b-tree pages, one page whose list of leaves the walk reads
    /// and one whose bytes nothing reads.
    fn db_with_freelist() -> Vec<u8> {
        let ps = 512usize;
        let mut db = tiny_db();
        db.resize(4 * ps, 0);
        db[28..32].copy_from_slice(&4u32.to_be_bytes());
        db[32..36].copy_from_slice(&3u32.to_be_bytes());
        db[36..40].copy_from_slice(&2u32.to_be_bytes());
        // Page 3 is the trunk: no next trunk, one leaf, page 4.
        db[2 * ps + 4..2 * ps + 8].copy_from_slice(&1u32.to_be_bytes());
        db[2 * ps + 8..2 * ps + 12].copy_from_slice(&4u32.to_be_bytes());
        db
    }

    /// `tiny_db` whose table (page 2) holds one row of 1100 payload bytes:
    /// 84 bytes on page 2, the rest in the overflow chain 3 -> 4.
    fn db_with_overflow() -> Vec<u8> {
        let ps = 512usize;
        let mut db = tiny_db();
        db.resize(4 * ps, 0);
        db[28..32].copy_from_slice(&4u32.to_be_bytes());
        // Payload 1100 (varint 0x88 0x4c), rowid 1, then the record: header
        // of 3 bytes naming a blob of 1097 bytes (serial 2206: 0x91 0x1e).
        let mut cell = vec![0x88, 0x4c, 1, 3, 0x91, 0x1e];
        cell.resize(2 + 1 + 84, 0xab);
        cell.extend_from_slice(&3u32.to_be_bytes());
        let at = 2 * ps - cell.len();
        db[at..2 * ps].copy_from_slice(&cell);
        db[ps] = 0x0d;
        db[ps + 3..ps + 5].copy_from_slice(&1u16.to_be_bytes());
        let off = (at - ps) as u16;
        db[ps + 5..ps + 7].copy_from_slice(&off.to_be_bytes());
        db[ps + 8..ps + 10].copy_from_slice(&off.to_be_bytes());
        // Page 3 links to page 4, the last page of the chain (link zero).
        db[2 * ps..2 * ps + 4].copy_from_slice(&4u32.to_be_bytes());
        db[2 * ps + 4..3 * ps].fill(0xcd);
        db[3 * ps + 4..4 * ps].fill(0xef);
        db
    }

    fn proven(db: &[u8], cuts: &[u64], cluster: u64) -> bool {
        index_junctions_proven(db, cuts, cluster, ValidationLimits::default(), None).unwrap()
    }

    #[test]
    fn d156_a_followed_overflow_link_proves_its_page() {
        let db = db_with_overflow();
        let d = decode(&db);
        assert_eq!(d.validation, Validation::Decoded, "{:?}", d.notes);
        // b-tree page 2 | overflow page 3, whose link the walk followed.
        assert!(proven(&db, &[1024], 512));
        // Overflow 3 | its last page 4: a zero link proves nothing.
        assert!(!proven(&db, &[1536], 512));
        assert!(!proven(&db, &[1024, 1536], 512));
        // With two pages a cluster, the cluster of page 4 also holds page 3.
        assert!(proven(&db, &[1024], 1024));
        // D-152's page rule does not take the link.
        assert!(!junction(&db, 1024));
    }

    #[test]
    fn d156_index_junctions_follow_clusters() {
        let db = db_with_freelist();
        assert!(proven(&db, &[], 512));
        assert!(proven(&db, &[512, 1024], 512));
        // The freelist leaf (page 4) proves nothing; its cluster partner,
        // the trunk, does.
        assert!(!proven(&db, &[1536], 512));
        assert!(proven(&db, &[1024], 1024));
        // A cut off the cluster grid, at an end, or past the file is refused.
        assert!(!proven(&db, &[700], 512));
        assert!(!proven(&db, &[0], 512));
        assert!(!proven(&db, &[2048], 512));
        assert!(!proven(&db, &[1024], 768));
        let mut broken = db;
        broken[2 * 512 + 8..2 * 512 + 12].copy_from_slice(&2u32.to_be_bytes());
        assert!(!proven(&broken, &[512], 512));
    }

    fn junction(db: &[u8], head_len: u64) -> bool {
        junction_checked(db, head_len, ValidationLimits::default(), None).unwrap()
    }

    #[test]
    fn d152_declared_len_is_page_size_times_page_count() {
        assert_eq!(declared_len(&tiny_db()), Some(1024));
        assert_eq!(declared_len(&db_with_freelist()), Some(2048));
        let mut bad = tiny_db();
        bad[16..18].copy_from_slice(&1000u16.to_be_bytes());
        assert_eq!(declared_len(&bad), None);
        assert_eq!(declared_len(&tiny_db()[..99]), None);
        assert_eq!(declared_len(&[]), None);
    }

    #[test]
    fn d152_junction_between_pages_that_were_parsed_is_checked() {
        let db = db_with_freelist();
        assert_eq!(decode(&db).validation, Validation::Decoded);
        // Inside page 1, between pages 1 and 2, inside page 2, and between the
        // b-tree page 2 and the freelist trunk 3, whose leaf list is read.
        for head_len in [300, 512, 700, 1024] {
            assert!(junction(&db, head_len), "junction at {head_len}");
        }
    }

    #[test]
    fn d152_junction_against_a_page_nothing_reads_is_not_checked() {
        let db = db_with_freelist();
        // The freelist leaf (page 4) is beside the junction, or around it.
        for head_len in [1536, 1600, 2047] {
            assert!(!junction(&db, head_len), "junction at {head_len}");
        }
        // No junction at the ends of the file, or past them.
        for head_len in [0, 2048, 2049, u64::MAX] {
            assert!(!junction(&db, head_len), "junction at {head_len}");
        }
    }

    /// D-766 (review N11): a junction inside one page leaves that page as the
    /// only one checked, and the bytes the second fragment gives it may be
    /// bytes nothing reads. Here the seam is inside the freelist trunk past
    /// its leaf list, and the first whole page of the second fragment is the
    /// leaf, which nothing reads either, so the stitch is not proven. An
    /// in-page seam needs the next page, wholly the second fragment's, parsed.
    #[test]
    fn d766_in_page_junction_needs_the_next_whole_page_parsed() {
        let db = db_with_freelist();
        // Inside the trunk (page 3), with the unread leaf (page 4) after it.
        assert!(!junction(&db, 1024 + 300));
        // Inside the last page: no whole page of the second fragment.
        assert!(!junction(&db, 1536 + 300));
        // Inside page 2, followed by the parsed trunk (page 3).
        assert!(junction(&db, 512 + 300));
        // Inside page 1, followed by the parsed b-tree page 2.
        assert!(junction(&db, 300));
    }

    #[test]
    fn d152_junction_of_a_database_that_does_not_pass_the_walk_is_not_checked() {
        let mut db = db_with_freelist();
        // The leaf is listed twice, so a page is used twice and one never.
        db[1024 + 4..1024 + 8].copy_from_slice(&2u32.to_be_bytes());
        db[1024 + 12..1024 + 16].copy_from_slice(&4u32.to_be_bytes());
        assert_ne!(decode(&db).validation, Validation::Decoded);
        assert!(!junction(&db, 512));
        // A database cut short is not the length its header declares.
        assert!(!junction(&db_with_freelist()[..1536], 512));
        // The page map does not fit the memory the validator may use.
        let one_byte = ValidationLimits::new(1);
        assert!(!junction_checked(&db_with_freelist(), 512, one_byte, None).unwrap());
    }

    /// Plain validation keeps one page map, as before D-152; only the junction
    /// check pays for the second.
    #[test]
    fn d152_plain_validation_needs_only_the_used_page_map() {
        let db = db_with_freelist();
        let Need::Analyzed(a) = analyze(&db, true) else {
            panic!("not analyzed");
        };
        // Four pages: one 8-byte word per map.
        let one_map = ValidationLimits::new(8);
        let detail = validate_meter(&db, &a, one_map, None).unwrap();
        assert_eq!(detail.validation, Validation::Decoded, "{:?}", detail.notes);
        assert!(!junction_checked(&db, 1024, one_map, None).unwrap());
        assert!(junction_checked(&db, 1024, ValidationLimits::new(16), None).unwrap());
    }

    #[test]
    fn d152_junction_check_never_panics() {
        let db = db_with_freelist();
        for cut in 0..db.len() {
            let _ = junction_checked(&db[..cut], 512, ValidationLimits::default(), None);
            let _ = declared_len(&db[..cut]);
        }
        let mut noisy = db;
        for i in 0..noisy.len() {
            noisy[i] = noisy[i].wrapping_mul(31).wrapping_add(7);
            let _ = junction_checked(&noisy, 700, ValidationLimits::default(), None);
        }
    }
}
