//! D-156: SQLite databases placed by their b-trees. The header gives the
//! page size and count; the schema table on page 1 gives every tree's root,
//! and each interior page the page numbers of its children with the rowid
//! range each child may hold. A b-tree page proves itself by its own
//! structure (cell pointers inside the page, records whose serial types add
//! up to their payload, child page numbers inside the database, ascending
//! rowids inside the range its parent gives). Pages are first looked for
//! where contiguity with already placed pages puts them, then anywhere in
//! free space. Pages that carry no structure of their own (overflow and
//! freelist pages) are placed by contiguity between placed pages, and the
//! junction rule of D-152 then decides whether the result is verified.

use super::space::{Run, Space};
use super::walk::{Clock, Miss, Placed};
use super::*;
use crate::signatures::sqlite::parse_header;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// Largest page count followed.
const MAX_PAGES: u32 = 4_000_000;
/// Free clusters with a b-tree header kept per in-cluster offset.
const MAX_HEADERS: usize = 1 << 20;
/// Clusters on each side looked at to rank a place.
const NEIGHBOURS: u64 = 4;
/// Deferred pages searched for per round.
const MAX_DEFERRED: usize = 64;
/// Pages kept in the placer's read cache.
const MAX_CACHED: usize = 16_384;
/// D-259: bytes kept in that cache. 16,384 pages of 64 KiB would be 1 GiB;
/// the page count is cut so the cache stays within this.
pub(super) const MAX_CACHED_BYTES: usize = 64 << 20;
/// D-720 (review P2): bytes of index records the placer keeps to bound the
/// keys of index pages. Each cell's local record is copied once its page is
/// placed, so the copies are counted against this (it is also reserved in
/// the head's window); past it a child index page is bounded by its other
/// neighbour only and the result is suspect.
pub(super) const MAX_KEY_BYTES: usize = 16 << 20;

/// Pages of `page_len` bytes a read cache of `cap` bytes may hold.
fn cache_pages(page_len: usize, cap: usize) -> usize {
    MAX_CACHED.min((cap / page_len.max(1)).max(1))
}

pub(super) struct SqlitePlan {
    page_size: u64,
    usable: u64,
    pages: u32,
    freelist_trunk: u64,
    auto_vacuum: bool,
    /// D-312: bytes the placer's page cache may hold.
    pub(super) cache_bytes: usize,
    /// D-720: bytes of index records the placer may keep.
    pub(super) key_bytes: usize,
}

fn be16(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u16::from_be_bytes(
        d.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn be32(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_be_bytes(
        d.get(at..at + 4)?.try_into().ok()?,
    )))
}

fn varint(d: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for i in 0..9 {
        let b = *d.get(at + i)?;
        if i == 8 {
            return Some(((v << 8) | u64::from(b), 9));
        }
        v = (v << 7) | u64::from(b & 0x7f);
        if b & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

fn serial_len(serial: u64) -> Option<u64> {
    Some(match serial {
        0 | 8 | 9 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 | 7 => 8,
        10 | 11 => return None,
        n => (n - 12) / 2,
    })
}

impl SqlitePlan {
    pub(super) fn new(header: &[u8]) -> Option<Self> {
        let h = parse_header(header).ok()?;
        if h.page_count > MAX_PAGES || h.page_count < 2 {
            return None;
        }
        Some(Self {
            page_size: u64::from(h.page_size),
            usable: u64::from(h.usable),
            pages: h.page_count,
            freelist_trunk: u64::from(h.freelist_trunk),
            auto_vacuum: h.largest_root > 0,
            cache_bytes: MAX_CACHED_BYTES,
            key_bytes: MAX_KEY_BYTES,
        })
    }

    pub(super) fn len(&self) -> u64 {
        self.page_size * u64::from(self.pages)
    }

    pub(super) fn head_proven(&self) -> u64 {
        self.page_size
    }

    fn child_ok(&self, page: u64) -> bool {
        (2..=u64::from(self.pages)).contains(&page)
    }

    /// Bytes of a payload stored on the page itself.
    fn local(&self, payload: u64, index: bool) -> (u64, bool) {
        let u = self.usable;
        let x = if index {
            (u - 12) * 64 / 255 - 23
        } else {
            u - 35
        };
        if payload <= x {
            return (payload, false);
        }
        let m = (u - 12) * 32 / 255 - 23;
        let k = m + (payload - m) % (u - 4);
        (if k <= x { k } else { m }, true)
    }

    /// Whether a fully local record of `payload` bytes at `at` adds up.
    fn record_ok(page: &[u8], at: usize, payload: u64) -> bool {
        let Some((hdr, n)) = varint(page, at) else {
            return false;
        };
        if hdr < n as u64 || hdr > payload {
            return false;
        }
        // D-285: crafted serial types and header sizes cannot wrap the sums.
        let Some(mut pos) = at.checked_add(n) else {
            return false;
        };
        let Some(end) = usize::try_from(hdr).ok().and_then(|h| at.checked_add(h)) else {
            return false;
        };
        let mut body = 0u64;
        while pos < end {
            let Some((serial, m)) = varint(page, pos) else {
                return false;
            };
            let Some(len) = serial_len(serial) else {
                return false;
            };
            let (Some(sum), Some(next)) = (body.checked_add(len), pos.checked_add(m)) else {
                return false;
            };
            body = sum;
            pos = next;
        }
        pos == end && hdr.checked_add(body) == Some(payload)
    }

    /// Whether `page` is a b-tree page of this database whose rowids, on a
    /// table page, lie in `(lo, hi]`.
    pub(super) fn btree_ok(&self, page: &[u8], full: bool) -> bool {
        self.btree_in(page, full, None, None)
    }

    fn btree_in(&self, page: &[u8], full: bool, lo: Option<i64>, hi: Option<i64>) -> bool {
        let usable = usize::try_from(self.usable).unwrap_or(usize::MAX);
        let Some(&kind) = page.first() else {
            return false;
        };
        let interior = match kind {
            2 | 5 => true,
            10 | 13 => false,
            _ => return false,
        };
        let hdr = if interior { 12 } else { 8 };
        let (Some(free), Some(cells), Some(content)) =
            (be16(page, 1), be16(page, 3), be16(page, 5))
        else {
            return false;
        };
        let content = if content == 0 { 65_536 } else { content };
        let ptr_end = hdr + 2 * cells as usize;
        if page.get(7).is_none_or(|f| *f > 60)
            || ptr_end > usable
            || content < ptr_end as u64
            || content > self.usable
            || (free != 0 && (free < ptr_end as u64 || free >= self.usable))
            || (interior && !be32(page, 8).is_some_and(|c| self.child_ok(c)))
            || (cells == 0 && kind != 13 && kind != 10)
        {
            return false;
        }
        let mut last_rowid: Option<u64> = None;
        if full && (kind == 5) {
            // Interior keys ascend too.
            let mut last: Option<i64> = None;
            for c in 0..cells as usize {
                let key = be16(page, hdr + 2 * c)
                    .and_then(|at| cell_key(page, at as usize, kind))
                    .map(|k| k as i64);
                match (key, last) {
                    (None, _) => return false,
                    (Some(k), Some(l)) if k <= l => return false,
                    (Some(k), _) => last = Some(k),
                }
            }
        }
        // D-720 (review P2): the cells of a page never overlap, so a page
        // whose pointers share or overlap cells (one large record listed
        // many times) is not a page of this database.
        let mut spans: Vec<u64> = Vec::new();
        if full {
            spans.reserve_exact(cells as usize);
        }
        for c in 0..cells as usize {
            let Some(at) = be16(page, hdr + 2 * c) else {
                // The window ends inside the pointer array.
                return !full;
            };
            if at < content || at >= self.usable {
                return false;
            }
            if !full {
                continue;
            }
            let at = at as usize;
            let Some(end) = self.cell_ok(page, at, kind, usable, &mut last_rowid) else {
                return false;
            };
            spans.push(((at as u64) << 32) | end as u64);
            if kind == 5 || kind == 13 {
                let key = cell_key(page, at, kind).map(|k| k as i64);
                if key.is_none_or(|k| lo.is_some_and(|lo| k <= lo) || hi.is_some_and(|hi| k > hi)) {
                    return false;
                }
            }
        }
        spans.sort_unstable();
        spans
            .windows(2)
            .all(|w| matches!(w, [a, b] if (*a & 0xffff_ffff) <= *b >> 32))
    }

    /// Whether the cell at `at` is well formed; D-720: where it ends.
    fn cell_ok(
        &self,
        page: &[u8],
        mut at: usize,
        kind: u8,
        usable: usize,
        last_rowid: &mut Option<u64>,
    ) -> Option<usize> {
        if kind == 2 || kind == 5 {
            if !be32(page, at).is_some_and(|c| self.child_ok(c)) {
                return None;
            }
            at += 4;
        }
        if kind == 5 {
            let (_, n) = varint(page, at)?;
            return (at + n <= usable).then_some(at + n);
        }
        let (payload, n) = varint(page, at)?;
        at += n;
        if kind == 13 {
            let (rowid, m) = varint(page, at)?;
            if last_rowid.is_some_and(|last| rowid as i64 <= last as i64) {
                // Rowids are ascending in cell order.
                return None;
            }
            *last_rowid = Some(rowid);
            at += m;
        }
        let (local, spills) = self.local(payload, kind == 2 || kind == 10);
        let end = at.checked_add(usize::try_from(local).ok()?)?;
        if spills {
            let ok = end + 4 <= usable && be32(page, end).is_some_and(|c| self.child_ok(c));
            return ok.then_some(end + 4);
        }
        (end <= usable && Self::record_ok(page, at, payload)).then_some(end)
    }
}

/// The rowid of a table cell (the key of an interior cell).
fn cell_key(page: &[u8], at: usize, kind: u8) -> Option<u64> {
    match kind {
        5 => varint(page, at + 4).map(|(k, _)| k),
        13 => {
            let (_, n) = varint(page, at)?;
            varint(page, at + n).map(|(k, _)| k)
        }
        _ => None,
    }
}

/// What a page is expected to be.
#[derive(Debug, Clone, Copy)]
enum Role {
    /// A b-tree page; table rowids in `(lo, hi]`; which tree it is part of.
    Btree(Option<i64>, Option<i64>, Tree),
    /// An overflow page with this many pages left in its chain.
    Overflow(u64),
    Trunk,
    PtrMap,
}

/// The kind of b-tree a page belongs to, as its parent says.
#[derive(Debug, Clone, Copy)]
enum Tree {
    /// A root named by the schema: table or index.
    Any,
    Table,
    /// An index page whose keys lie strictly between two records of its
    /// parent, by number in the placer's key list (`None`: unbounded).
    Index(Option<u32>, Option<u32>),
}

/// A cell's spilled payload: its first overflow page and the chain length.
struct Spill {
    first: u64,
    pages: u64,
}

/// What a child of an interior page is.
enum Child {
    Table,
    /// An index child before the cell holding this record (if local).
    Index(Option<Vec<u8>>),
    /// The right-most child of an index page.
    IndexRight,
}

/// The pages a b-tree page points to.
struct Links {
    /// Child page, its rowid range, and for an index page the record of
    /// the cell that bounds it from above (`None` for the right child or a
    /// record that spills).
    children: Vec<(u64, Option<i64>, Option<i64>, Child)>,
    spills: Vec<Spill>,
    /// Root pages named by schema records (page 1 only).
    roots: Vec<u64>,
}

impl SqlitePlan {
    fn page_len(&self) -> usize {
        usize::try_from(self.page_size).unwrap_or(usize::MAX)
    }

    fn check(&self, page: &[u8], role: Role, keys: &[Vec<u8>]) -> bool {
        match role {
            Role::Btree(lo, hi, tree) => {
                let kind = page.first().copied().unwrap_or(0);
                let family = match tree {
                    Tree::Any => true,
                    Tree::Table => matches!(kind, 5 | 13),
                    Tree::Index(..) => matches!(kind, 2 | 10),
                };
                family
                    && self.btree_in(page, true, lo, hi)
                    && match tree {
                        Tree::Index(lo, hi) => {
                            let key = |id: Option<u32>| {
                                id.and_then(|i| keys.get(i as usize)).map(Vec::as_slice)
                            };
                            self.index_keys_in(page, key(lo), key(hi))
                        }
                        _ => true,
                    }
            }
            Role::Overflow(left) => be32(page, 0).is_some_and(|next| {
                if left <= 1 {
                    next == 0
                } else {
                    self.child_ok(next)
                }
            }),
            Role::Trunk => {
                let (Some(next), Some(count)) = (be32(page, 0), be32(page, 4)) else {
                    return false;
                };
                (next == 0 || self.child_ok(next))
                    && count <= self.usable / 4 - 2
                    && (0..count).all(|j| {
                        be32(page, 8 + 4 * j as usize).is_some_and(|leaf| self.child_ok(leaf))
                    })
            }
            Role::PtrMap => page.as_chunks::<5>().0.iter().all(|e| {
                let kind = e.first().copied().unwrap_or(0);
                let parent = be32(e, 1).unwrap_or(0);
                (kind == 0 && parent == 0)
                    || ((1..=5).contains(&kind) && parent <= u64::from(self.pages))
            }),
        }
    }

    /// Whether the local keys of index page `page` ascend and lie strictly
    /// between `lo` and `hi` (records of its parent) in the BINARY order
    /// with ascending columns. A key that spills is not compared. An index
    /// with descending columns or another collation fails here, so its
    /// pages are not placed rather than placed by chance.
    fn index_keys_in(&self, page: &[u8], lo: Option<&[u8]>, hi: Option<&[u8]>) -> bool {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let Some(&kind) = page.first() else {
            return false;
        };
        let interior = kind == 2;
        let hdr = if interior { 12 } else { 8 };
        let Some(cells) = be16(page, 3) else {
            return false;
        };
        let mut last: Option<&[u8]> = lo;
        for c in 0..cells as usize {
            let Some(at) = be16(page, hdr + 2 * c) else {
                return false;
            };
            let mut pos = at as usize + if interior { 4 } else { 0 };
            let Some((payload, n)) = varint(page, pos) else {
                return false;
            };
            pos += n;
            let (local, spills) = self.local(payload, true);
            if spills {
                last = None;
                continue;
            }
            let Some(record) = usize::try_from(local)
                .ok()
                .and_then(|l| page.get(pos..pos.checked_add(l)?))
            else {
                return false;
            };
            if let Some(prev) = last {
                if compare_records(prev, record) != Some(Less) {
                    return false;
                }
            }
            last = Some(record);
        }
        match (last, hi) {
            (Some(last), Some(hi)) => {
                !matches!(compare_records(last, hi), Some(Greater | Equal) | None)
            }
            _ => true,
        }
    }

    /// Whether a role proves the page is in the right place (a cluster
    /// holding it can be fixed).
    fn strong(role: Role) -> bool {
        matches!(role, Role::Btree(..) | Role::Trunk | Role::PtrMap)
    }

    /// The pages a checked b-tree page `page` (number `number`) points to.
    fn links(&self, page: &[u8], number: u64, lo: Option<i64>, hi: Option<i64>) -> Links {
        let mut out = Links {
            children: Vec::new(),
            spills: Vec::new(),
            roots: Vec::new(),
        };
        let base = if number == 1 { 100 } else { 0 };
        let body = page.get(base..).unwrap_or(&[]);
        let kind = body.first().copied().unwrap_or(0);
        let interior = matches!(kind, 2 | 5);
        let hdr = if interior { 12 } else { 8 };
        let cells = be16(body, 3).unwrap_or(0) as usize;
        let mut prev = lo;
        for c in 0..cells {
            let Some(at) = be16(body, hdr + 2 * c).map(|a| a as usize) else {
                break;
            };
            // Cell pointers are relative to the page start, not to the
            // header (which follows the database header on page 1).
            let at = at.saturating_sub(base);
            let mut pos = at;
            if interior {
                let child = be32(body, pos).unwrap_or(0);
                pos += 4;
                if kind == 5 {
                    let key = varint(body, pos).map(|(k, _)| k as i64);
                    out.children.push((child, prev, key, Child::Table));
                    prev = key;
                    continue;
                }
                let record = varint(body, pos).and_then(|(payload, n)| {
                    let (local, spills) = self.local(payload, true);
                    let start = pos + n;
                    let end = start + usize::try_from(local).ok()?;
                    (!spills).then(|| body.get(start..end).map(<[u8]>::to_vec))?
                });
                out.children.push((child, None, None, Child::Index(record)));
            }
            let Some((payload, n)) = varint(body, pos) else {
                continue;
            };
            pos += n;
            if kind == 13 {
                let Some((_, m)) = varint(body, pos) else {
                    continue;
                };
                pos += m;
            }
            let (local, spills) = self.local(payload, kind == 2 || kind == 10);
            let local_end = pos + usize::try_from(local).unwrap_or(0);
            if spills {
                if let Some(first) = be32(body, local_end) {
                    let rest = payload - local;
                    out.spills.push(Spill {
                        first,
                        pages: rest.div_ceil(self.usable - 4),
                    });
                }
            }
            if number == 1 && kind == 13 {
                if let Some(root) = schema_root(body.get(pos..local_end).unwrap_or(&[])) {
                    out.roots.push(root);
                }
            }
        }
        if interior {
            let right = be32(body, 8).unwrap_or(0);
            out.children.push(if kind == 5 {
                (right, prev, hi, Child::Table)
            } else {
                (right, None, None, Child::IndexRight)
            });
        }
        out
    }

    /// Place every page of the database whose page 1 is at image byte
    /// `head`.
    ///
    /// D-721 (review N1): the placement ends at the head's deadline or the
    /// run's stop, and says which.
    pub(super) fn place(
        &self,
        space: &Space<'_>,
        head: u64,
        clock: Clock<'_>,
    ) -> Result<Placed, Miss> {
        let cs = space.cs;
        if self.page_size > cs || !cs.is_multiple_of(self.page_size) {
            return Err(Miss::NoLocator);
        }
        let mut placer = Placer::new(self, space, clock);
        placer.fix(0, head);
        placer.run()?;
        placer.layout()
    }
}

struct Placer<'p, 's, 'a> {
    db: &'p SqlitePlan,
    space: &'s Space<'a>,
    /// File cluster to image byte, for clusters holding a checked page.
    fixed: BTreeMap<u64, u64>,
    used: HashSet<u64>,
    /// Pages already placed or looked for.
    done: HashSet<u64>,
    ambiguous: Vec<String>,
    /// Pages with a role that cannot place them: page number to role.
    weak: HashMap<u64, Role>,
    /// The role of every page a placed page points to.
    expected: HashMap<u64, Role>,
    /// Per in-cluster offset, the free clusters with a b-tree header there.
    headers: HashMap<u64, Vec<u64>>,
    /// Pages read so far, by image offset (bounded by `MAX_CACHED`).
    pages: RefCell<HashMap<u64, Option<Rc<[u8]>>>>,
    /// Index records that bound index pages (`Tree::Index`).
    keys: IndexKeys,
    clock: Clock<'s>,
}

/// D-720 (review P2): the index records kept as bounds of index pages, by
/// number, and the bytes they hold.
struct IndexKeys {
    list: Vec<Vec<u8>>,
    bytes: usize,
    cap: usize,
    /// Whether a record was not kept because of `cap`.
    full: bool,
}

impl IndexKeys {
    fn new(cap: usize) -> Self {
        Self {
            list: Vec::new(),
            bytes: 0,
            cap,
            full: false,
        }
    }

    /// Keep `record` while the kept records stay within `cap` bytes (each
    /// counted with its `Vec`). A record past that is not kept (`None`): the
    /// page it would bound is checked against its other neighbour only, and
    /// the placement says so.
    fn keep(&mut self, record: Vec<u8>) -> Option<u32> {
        let cost = record.len().saturating_add(std::mem::size_of::<Vec<u8>>());
        let id = u32::try_from(self.list.len()).ok();
        if id.is_none() || cost > self.cap.saturating_sub(self.bytes) {
            self.full = true;
            return None;
        }
        self.bytes += cost;
        self.list.push(record);
        id
    }
}

impl<'p, 's, 'a> Placer<'p, 's, 'a> {
    fn new(db: &'p SqlitePlan, space: &'s Space<'a>, clock: Clock<'s>) -> Self {
        Self {
            db,
            space,
            fixed: BTreeMap::new(),
            used: HashSet::new(),
            done: HashSet::new(),
            ambiguous: Vec::new(),
            weak: HashMap::new(),
            expected: HashMap::new(),
            headers: HashMap::new(),
            pages: RefCell::new(HashMap::new()),
            keys: IndexKeys::new(db.key_bytes),
            clock,
        }
    }

    fn fix(&mut self, fc: u64, image: u64) {
        if let Some(old) = self.fixed.insert(fc, image) {
            if old != image {
                // A later page moved the cluster: the first place was wrong,
                // and what was placed from it is in doubt.
                self.used.remove(&old);
                self.ambiguous.push(format!(
                    "file cluster {fc} was placed at two places in turn"
                ));
            }
        }
        self.used.insert(image);
    }

    fn cluster_of(&self, page: u64) -> (u64, u64) {
        let byte = (page - 1) * self.db.page_size;
        (byte / self.space.cs, byte % self.space.cs)
    }

    /// Where contiguity with the nearest fixed clusters puts file cluster
    /// `fc`, below first.
    fn predictions(&self, fc: u64) -> Vec<u64> {
        if let Some(&image) = self.fixed.get(&fc) {
            return vec![image];
        }
        let cs = self.space.cs;
        let mut out = Vec::new();
        if let Some((&a, &img)) = self.fixed.range(..fc).next_back() {
            let at = img + (fc - a) * cs;
            let same = self.space.extent_of(img).is_some_and(|e| at < e.end());
            if same && !self.used.contains(&at) {
                out.push(at);
            }
        }
        if let Some((&b, &img)) = self.fixed.range(fc + 1..).next() {
            if let Some(at) = img.checked_sub((b - fc) * cs) {
                let same = self.space.extent_of(img).is_some_and(|e| at >= e.offset);
                if same && !self.used.contains(&at) && !out.contains(&at) {
                    out.push(at);
                }
            }
        }
        out
    }

    fn read_page(&self, cluster_image: u64, rel: u64) -> Option<Rc<[u8]>> {
        let at = cluster_image + rel;
        if let Some(page) = self.pages.borrow().get(&at) {
            return page.clone();
        }
        let page: Option<Rc<[u8]>> = self.space.read(at, self.db.page_len()).map(Rc::from);
        let mut cache = self.pages.borrow_mut();
        if cache.len() < cache_pages(self.db.page_len(), self.db.cache_bytes) {
            cache.insert(at, page.clone());
        }
        page
    }

    /// Page `number` where contiguity with fixed clusters puts it, when it
    /// passes `role` there.
    fn predicted(&self, number: u64, role: Role) -> Option<u64> {
        let (fc, rel) = self.cluster_of(number);
        self.predictions(fc).into_iter().find(|&at| {
            self.read_page(at, rel)
                .is_some_and(|page| self.db.check(&page, role, &self.keys.list))
        })
    }

    /// Free clusters whose page at `rel` looks like a b-tree page header.
    fn headers_at(&mut self, rel: u64) -> Result<Vec<u64>, Miss> {
        if let Some(found) = self.headers.get(&rel) {
            return Ok(found.clone());
        }
        let db = self.db;
        let hit = |window: &[u8]| db.btree_ok(window, false);
        // D-629: a sweep the deadline ended is out of time, not too many;
        // D-721: the sweep itself says which (or that the stop ended it).
        let found = self
            .space
            .sweep(rel, &|_| false, &hit, self.clock, MAX_HEADERS)?;
        self.headers.insert(rel, found.clone());
        Ok(found)
    }

    /// D-629: whether the placer's deadline has passed; D-721 (review N1):
    /// or the run's stop has come, and which.
    fn out_of_time(&self) -> Option<Miss> {
        self.clock.ended()
    }

    /// How well a cluster at `image` for file cluster `fc` agrees with the
    /// pages around it: fixed neighbours at the matching place, and pages
    /// whose role is known that check at the matching place.
    ///
    /// D-629: a cluster holds up to `cs / page_size` pages, so the count
    /// stops at the deadline (the caller then reports it).
    fn agreement(&self, fc: u64, image: u64) -> usize {
        let cs = self.space.cs;
        let Some(extent) = self.space.extent_of(image) else {
            return 0;
        };
        let per = cs / self.db.page_size;
        let mut score = 0;
        for d in -(NEIGHBOURS as i64)..=(NEIGHBOURS as i64) {
            let Some(nfc) = fc.checked_add_signed(d) else {
                continue;
            };
            let Some(at) = image.checked_add_signed(d * cs as i64) else {
                continue;
            };
            if at < extent.offset || at >= extent.end() {
                continue;
            }
            if let Some(&fixed) = self.fixed.get(&nfc) {
                if d != 0 && fixed == at {
                    score += 2;
                }
                continue;
            }
            if self.used.contains(&at) {
                continue;
            }
            if self.out_of_time().is_some() {
                break;
            }
            for j in 0..per {
                let number = nfc * per + j + 1;
                let Some(&role) = self.expected.get(&number) else {
                    continue;
                };
                if SqlitePlan::strong(role)
                    && self
                        .read_page(at, j * self.db.page_size)
                        .is_some_and(|page| self.db.check(&page, role, &self.keys.list))
                {
                    score += 1;
                }
            }
        }
        score
    }

    /// The best place in free space for page `number`, its agreement, and
    /// how many places share that agreement.
    ///
    /// D-629 (review S9): up to `MAX_HEADERS` places are read and scored, so
    /// the deadline is asked before each.
    fn search(&mut self, number: u64, role: Role) -> Result<Option<(u64, usize, usize)>, Miss> {
        let (fc, rel) = self.cluster_of(number);
        let mut best: Option<(u64, usize, usize)> = None;
        for at in self.headers_at(rel)? {
            if let Some(end) = self.out_of_time() {
                return Err(end);
            }
            if self.used.contains(&at)
                || !self
                    .read_page(at, rel)
                    .is_some_and(|page| self.db.check(&page, role, &self.keys.list))
            {
                continue;
            }
            let score = self.agreement(fc, at);
            best = match best {
                Some((_, s, _)) if s > score => best,
                Some((b, s, ties)) if s == score => Some((b, s, ties + 1)),
                _ => Some((at, score, 1)),
            };
        }
        Ok(best)
    }

    fn visit(&mut self, number: u64, role: Role, at: u64, stack: &mut Vec<(u64, Role)>) {
        let (fc, rel) = self.cluster_of(number);
        if SqlitePlan::strong(role) {
            self.fix(fc, at);
        } else {
            self.weak.insert(number, role);
        }
        let Some(page) = self.read_page(at, rel) else {
            return;
        };
        let mut push = |stack: &mut Vec<(u64, Role)>, n: u64, r: Role| {
            self.expected.entry(n).or_insert(r);
            stack.push((n, r));
        };
        match role {
            Role::Btree(lo, hi, tree) => {
                let links = self.db.links(&page, number, lo, hi);
                let (mut prev, parent_hi) = match tree {
                    Tree::Index(lo, hi) => (lo, hi),
                    _ => (None, None),
                };
                for (child, clo, chi, kind) in links.children {
                    let tree = match kind {
                        Child::Table => Tree::Table,
                        Child::Index(record) => {
                            // D-720: kept within the placer's key bytes.
                            let id = record.and_then(|r| self.keys.keep(r));
                            let tree = Tree::Index(prev, id);
                            prev = id;
                            tree
                        }
                        Child::IndexRight => Tree::Index(prev, parent_hi),
                    };
                    push(stack, child, Role::Btree(clo, chi, tree));
                }
                for root in links.roots {
                    push(stack, root, Role::Btree(None, None, Tree::Any));
                }
                for spill in links.spills {
                    push(stack, spill.first, Role::Overflow(spill.pages));
                }
            }
            Role::Overflow(left) => {
                if left > 1 {
                    if let Some(next) = be32(&page, 0) {
                        push(stack, next, Role::Overflow(left - 1));
                    }
                }
            }
            Role::Trunk => {
                if let Some(next) = be32(&page, 0).filter(|n| *n != 0) {
                    push(stack, next, Role::Trunk);
                }
            }
            Role::PtrMap => {}
        }
    }

    /// The deferred pages that new anchors now predict. D-629 (review S9):
    /// each prediction reads pages, so the deadline is asked before each.
    fn retry(&self, deferred: &BTreeMap<u64, Role>) -> Result<Vec<(u64, Role)>, Miss> {
        let mut retry = Vec::new();
        for (&number, &role) in deferred {
            if let Some(end) = self.out_of_time() {
                return Err(end);
            }
            if !self.done.contains(&number) && self.predicted(number, role).is_some() {
                retry.push((number, role));
            }
        }
        Ok(retry)
    }

    fn run(&mut self) -> Result<(), Miss> {
        let mut stack: Vec<(u64, Role)> = Vec::new();
        if self.db.freelist_trunk != 0 {
            stack.push((self.db.freelist_trunk, Role::Trunk));
        }
        if self.db.auto_vacuum {
            let per = self.db.usable / 5 + 1;
            let mut p = 2;
            while p <= u64::from(self.db.pages) {
                stack.push((p, Role::PtrMap));
                p += per;
            }
        }
        for &(n, r) in &stack {
            self.expected.insert(n, r);
        }
        self.done.insert(1);
        let head = self.fixed.get(&0).copied().ok_or(Miss::Unplaced)?;
        self.visit(1, Role::Btree(None, None, Tree::Any), head, &mut stack);
        let mut deferred: BTreeMap<u64, Role> = BTreeMap::new();
        loop {
            // Contiguity first: follow every page that sits where the
            // placed pages put it.
            while let Some((number, role)) = stack.pop() {
                if let Some(end) = self.out_of_time() {
                    return Err(end);
                }
                if number < 2 || number > u64::from(self.db.pages) || self.done.contains(&number) {
                    deferred.remove(&number);
                    continue;
                }
                if let Some(at) = self.predicted(number, role) {
                    self.done.insert(number);
                    deferred.remove(&number);
                    self.visit(number, role, at, &mut stack);
                } else if SqlitePlan::strong(role) && !matches!(role, Role::PtrMap) {
                    deferred.insert(number, role);
                } else {
                    self.done.insert(number);
                    self.weak.insert(number, role);
                }
            }
            if deferred.is_empty() {
                return Ok(());
            }
            let retry = self.retry(&deferred)?;
            if !retry.is_empty() {
                stack.extend(retry);
                continue;
            }
            // Then free space: place the deferred page whose best place
            // agrees most with its neighbours.
            let mut pick: Option<(u64, Role, u64, usize, usize)> = None;
            for (&number, &role) in deferred.iter().take(MAX_DEFERRED) {
                if let Some(end) = self.out_of_time() {
                    return Err(end);
                }
                if let Some((at, score, ties)) = self.search(number, role)? {
                    let better = pick.is_none_or(|(_, _, _, s, t)| {
                        (score, std::cmp::Reverse(ties)) > (s, std::cmp::Reverse(t))
                    });
                    if better {
                        pick = Some((number, role, at, score, ties));
                    }
                }
            }
            let Some((number, role, at, _, ties)) = pick else {
                return Err(Miss::NoPlace);
            };
            if ties > 1 {
                self.ambiguous.push(format!(
                    "page {number} matches {ties} places in free space equally well"
                ));
            }
            deferred.remove(&number);
            self.done.insert(number);
            self.visit(number, role, at, &mut stack);
        }
    }

    /// How many weak pages in file clusters `from..to` pass their check when
    /// cluster `fc` is at `image(fc)`.
    fn weak_score(&self, from: u64, to: u64, image: &dyn Fn(u64) -> u64) -> usize {
        let per = self.space.cs / self.db.page_size;
        let mut score = 0;
        for fc in from..to {
            for j in 0..per {
                let number = fc * per + j + 1;
                if let Some(&role) = self.weak.get(&number) {
                    let ok = self
                        .read_page(image(fc), j * self.db.page_size)
                        .is_some_and(|p| self.db.check(&p, role, &self.keys.list));
                    score += usize::from(ok);
                }
            }
        }
        score
    }

    /// D-177: stop a placement that runs past its deadline (D-721: or
    /// that the run's stop ends).
    fn check_deadline(&self) -> Result<(), Miss> {
        match self.out_of_time() {
            Some(end) => Err(end),
            None => Ok(()),
        }
    }

    /// Fill the clusters between fixed ones by contiguity and build runs.
    fn layout(mut self) -> Result<Placed, Miss> {
        let cs = self.space.cs;
        let total = (u64::from(self.db.pages) * self.db.page_size).div_ceil(cs);
        let anchors: Vec<(u64, u64)> = self.fixed.iter().map(|(&a, &b)| (a, b)).collect();
        let mut map: Vec<u64> = vec![u64::MAX; usize::try_from(total).map_err(|_| Miss::Unplaced)?];
        let free_unused = |at: u64, anchor: u64, used: &HashSet<u64>| {
            self.space
                .extent_of(anchor)
                .is_some_and(|e| at >= e.offset && at < e.end())
                && !used.contains(&at)
        };
        for (n, &(a, img_a)) in anchors.iter().enumerate() {
            if let Some(slot) = map.get_mut(a as usize) {
                *slot = img_a;
            }
            let next = anchors.get(n + 1).copied();
            let end = next.map_or(total, |(b, _)| b);
            if end <= a + 1 {
                continue;
            }
            // Each split s: a+1..s from a, s..end from b.  D-177 (M4): the
            // "from a" side is valid for a prefix of splits and the "from b"
            // side for a suffix, so both bounds take one pass, and each
            // split's score is a running sum over one cluster at a time
            // instead of a rescan of the whole span per split.
            let mut below_limit = a + 1;
            while below_limit < end
                && free_unused(img_a + (below_limit - a) * cs, img_a, &self.used)
            {
                self.check_deadline()?;
                below_limit += 1;
            }
            let (s_min, s_max) = match next {
                Some((b, img_b)) => {
                    let mut above_from = end;
                    while above_from > a + 1
                        && img_b
                            .checked_sub((b - (above_from - 1)) * cs)
                            .is_some_and(|at| free_unused(at, img_b, &self.used))
                    {
                        self.check_deadline()?;
                        above_from -= 1;
                    }
                    (above_from.max(a + 1), below_limit.min(end))
                }
                None => (end, if below_limit >= end { end } else { a }),
            };
            if s_min > s_max {
                return Err(Miss::Unplaced);
            }
            let from_a = |fc: u64| img_a + (fc - a) * cs;
            let mut options: Vec<(usize, u64)> = Vec::new();
            if let Some((b, img_b)) = next {
                let from_b = |fc: u64| img_b - (b - fc) * cs;
                // Score relative to s_min: clusters below s_min always come
                // from a and those at s_max or above from b, so they add the
                // same amount to every split.
                let mut score: usize = 0;
                for fc in s_min..s_max {
                    self.check_deadline()?;
                    score += self.weak_score(fc, fc + 1, &from_b);
                }
                options.push((score, s_min));
                for s in (s_min + 1)..=s_max {
                    self.check_deadline()?;
                    let fc = s - 1;
                    score = score.saturating_sub(self.weak_score(fc, fc + 1, &from_b))
                        + self.weak_score(fc, fc + 1, &from_a);
                    options.push((score, s));
                }
            } else {
                options.push((0, end));
            }
            let Some(best) = options.iter().map(|o| o.0).max() else {
                return Err(Miss::Unplaced);
            };
            let winners: Vec<u64> = options
                .iter()
                .filter(|o| o.0 == best)
                .map(|o| o.1)
                .collect();
            // A run that stays contiguous with both anchors needs no break.
            let contiguous = next.is_some_and(|(b, img_b)| img_b == img_a + (b - a) * cs);
            if winners.len() > 1 && !contiguous {
                self.ambiguous.push(format!(
                    "{} break positions fit between file clusters {a} and {end}",
                    winners.len()
                ));
            }
            let s = winners.iter().copied().max().unwrap_or(end);
            for fc in a + 1..end {
                let image = match next {
                    Some((b, img_b)) if fc >= s => img_b - (b - fc) * cs,
                    _ => img_a + (fc - a) * cs,
                };
                if let Some(slot) = map.get_mut(fc as usize) {
                    *slot = image;
                }
                self.used.insert(image);
            }
        }
        let mut runs: Vec<Run> = Vec::new();
        for (fc, &image) in map.iter().enumerate() {
            if image == u64::MAX {
                return Err(Miss::Unplaced);
            }
            match runs.last_mut() {
                Some(r) if r.vol + r.len * cs == image => r.len += 1,
                _ => runs.push(Run {
                    fc: fc as u64,
                    vol: image,
                    len: 1,
                }),
            }
        }
        let checked = self.done.len() as u64 - self.weak.len() as u64;
        if self.keys.full {
            // D-720: a page placed without one of its bounds is less proven.
            self.ambiguous.push(
                "more index records order the index pages than the reassembly keeps; \
                 some index pages were placed without one of their bounds"
                    .into(),
            );
        }
        Ok(Placed {
            runs,
            ambiguous: self.ambiguous,
            checked,
            unchecked_bytes: (u64::from(self.db.pages) - checked) * self.db.page_size,
            bridged: 0,
        })
    }
}

/// One value of a record, for ordering index keys.
#[derive(Debug, Clone, Copy)]
enum Value<'a> {
    Null,
    Int(i64),
    Real(f64),
    Text(&'a [u8]),
    Blob(&'a [u8]),
}

impl Value<'_> {
    fn class(&self) -> u8 {
        match self {
            Value::Null => 0,
            Value::Int(_) | Value::Real(_) => 1,
            Value::Text(_) => 2,
            Value::Blob(_) => 3,
        }
    }
}

/// The values of a record, or `None` if it does not parse.
fn record_values(record: &[u8]) -> Option<Vec<Value<'_>>> {
    let (hdr, n) = varint(record, 0)?;
    let hdr = usize::try_from(hdr).ok()?;
    let mut pos = n;
    let mut body = hdr;
    let mut out = Vec::new();
    while pos < hdr {
        let (serial, m) = varint(record, pos)?;
        pos += m;
        let len = usize::try_from(serial_len(serial)?).ok()?;
        let bytes = record.get(body..body.checked_add(len)?)?;
        body += len;
        let int = || {
            let mut v: i64 = if bytes.first().is_some_and(|b| *b & 0x80 != 0) {
                -1
            } else {
                0
            };
            for b in bytes {
                v = (v << 8) | i64::from(*b);
            }
            v
        };
        out.push(match serial {
            0 => Value::Null,
            1..=6 => Value::Int(int()),
            7 => Value::Real(f64::from_bits(
                bytes.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b)),
            )),
            8 => Value::Int(0),
            9 => Value::Int(1),
            s if s >= 12 && s % 2 == 0 => Value::Blob(bytes),
            s if s >= 13 => Value::Text(bytes),
            _ => return None,
        });
    }
    Some(out)
}

/// How SQLite orders two index records with the BINARY collation and
/// ascending columns; `None` when the records do not parse or a value
/// cannot be ordered (NaN).
fn compare_records(a: &[u8], b: &[u8]) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    let (a, b) = (record_values(a)?, record_values(b)?);
    for (x, y) in a.iter().zip(b.iter()) {
        let order = match (x, y) {
            (Value::Int(x), Value::Int(y)) => x.cmp(y),
            (Value::Int(x), Value::Real(y)) => (*x as f64).partial_cmp(y)?,
            (Value::Real(x), Value::Int(y)) => x.partial_cmp(&(*y as f64))?,
            (Value::Real(x), Value::Real(y)) => x.partial_cmp(y)?,
            (Value::Text(x), Value::Text(y)) | (Value::Blob(x), Value::Blob(y)) => x.cmp(y),
            _ => x.class().cmp(&y.class()),
        };
        if order != Ordering::Equal {
            return Some(order);
        }
    }
    Some(a.len().cmp(&b.len()))
}

/// The root page column of a schema table record (its fourth column).
fn schema_root(record: &[u8]) -> Option<u64> {
    let (hdr, n) = varint(record, 0)?;
    let mut pos = n;
    let mut body = usize::try_from(hdr).ok()?;
    for col in 0..4 {
        let (serial, m) = varint(record, pos)?;
        pos = pos.checked_add(m)?;
        let len = usize::try_from(serial_len(serial)?).ok()?;
        // D-256: a hostile header length or column size must not overflow
        // (release builds check overflow and would abort the scan).
        let end = body.checked_add(len)?;
        if col == 3 {
            // rootpage is an integer column: at most 8 bytes.
            if len > 8 {
                return None;
            }
            let bytes = record.get(body..end)?;
            let value = bytes.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
            return (value > 0).then_some(value);
        }
        body = end;
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::image::fuzz_support::MemSource;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CountingSource {
        data: Vec<u8>,
        reads: AtomicU64,
    }

    impl ImageSource for CountingSource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if start >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.data.len() - start);
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }
    }

    /// D-629 (review S9): the placer's per-page loops, the search over the
    /// header places and the retry of deferred pages, end at the deadline
    /// before reading a page.
    #[test]
    fn d629_sqlite_page_loops_end_at_the_deadline() {
        let file = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/d152_btree.sqlite"),
        )
        .unwrap();
        let db = SqlitePlan::new(&file[..100]).unwrap();
        let cs = 4096u64;
        let clusters = 256u64;
        let source = CountingSource {
            data: vec![0u8; (clusters * cs) as usize],
            reads: AtomicU64::new(0),
        };
        let space = Space {
            source: &source,
            cs,
            base: 0,
            extents: vec![Extent {
                offset: 0,
                len: clusters * cs,
            }],
        };
        let never = Stop::never();
        let placer = |deadline: Instant| {
            let mut placer = Placer::new(
                &db,
                &space,
                Clock {
                    deadline,
                    stop: &never,
                },
            );
            placer.fix(0, 0);
            placer
        };
        let role = Role::Btree(None, None, Tree::Any);
        let number = cs / db.page_size + 1;
        let (_, rel) = placer(Instant::now()).cluster_of(number);
        let places: Vec<u64> = (8..clusters).map(|c| c * cs).collect();
        let deferred: BTreeMap<u64, Role> = (2..200).map(|n| (n, role)).collect();
        let reads = || source.reads.load(Ordering::SeqCst);
        let later = Instant::now() + Duration::from_secs(600);

        let mut live = placer(later);
        live.headers.insert(rel, places.clone());
        live.search(number, role).unwrap();
        live.retry(&deferred).unwrap();
        assert!(reads() > 0, "both loops read pages");

        let before = reads();
        let mut ended = placer(Instant::now());
        ended.headers.insert(rel, places);
        assert!(matches!(ended.search(number, role), Err(Miss::Deadline)));
        assert!(matches!(ended.retry(&deferred), Err(Miss::Deadline)));
        assert!(matches!(ended.headers_at(rel + 1), Err(Miss::Deadline)));
        assert_eq!(reads(), before, "nothing is read past the deadline");
    }

    /// D-259: the read cache holds at most 64 MiB whatever the page size.
    #[test]
    fn d259_read_cache_is_bounded_in_bytes() {
        for page in [512usize, 1024, 4096, 65_536] {
            assert!(
                cache_pages(page, MAX_CACHED_BYTES) * page <= MAX_CACHED_BYTES,
                "{page}"
            );
            assert!(cache_pages(page, MAX_CACHED_BYTES) >= 1);
        }
        assert_eq!(cache_pages(1024, MAX_CACHED_BYTES), MAX_CACHED);
        assert_eq!(cache_pages(65_536, MAX_CACHED_BYTES), 1024);
        assert_eq!(cache_pages(4096, 1 << 20), 256);
    }

    /// D-256: a header length near `usize::MAX` is a miss, not an overflow.
    #[test]
    fn d256_schema_root_with_a_huge_header_length_is_none() {
        // varint 0xffffffffffffffff (9 bytes), then four serial types.
        let mut record = vec![0xff; 9];
        record.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
        assert_eq!(schema_root(&record), None);
        // A huge text column before rootpage.
        let mut record = vec![0x06, 0x01, 0x01];
        record.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f]);
        record.push(0x01);
        assert_eq!(schema_root(&record), None);
    }

    /// A plan for a database of `pages` 1 KiB pages, from the fixture's
    /// header with its page count changed.
    fn plan_with_pages(pages: u32) -> SqlitePlan {
        let mut header = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/d152_btree.sqlite"),
        )
        .unwrap();
        header.truncate(crate::signatures::sqlite::HEADER_LEN);
        header[28..32].copy_from_slice(&pages.to_be_bytes());
        SqlitePlan::new(&header).expect("the header parses")
    }

    /// Lay out a database whose only anchor is page 1 at byte 0 of one free
    /// extent of `clusters` 1 KiB clusters.
    fn tail_layout(clusters: u64, deadline: Instant) -> Result<Placed, Miss> {
        let source = MemSource::new(vec![0u8; 1024]);
        let space = Space {
            source: &source,
            cs: 1024,
            base: 0,
            extents: vec![Extent {
                offset: 0,
                len: clusters * 1024,
            }],
        };
        let db = plan_with_pages(u32::try_from(clusters).unwrap());
        let never = Stop::never();
        let mut placer = Placer::new(
            &db,
            &space,
            Clock {
                deadline,
                stop: &never,
            },
        );
        placer.fix(0, 0);
        placer.done.insert(1);
        placer.layout()
    }

    /// An interior index page (1 KiB) whose `cells` pointers all lead to
    /// one cell holding a 203-byte local record.
    fn shared_cell_index_page(cells: usize) -> Vec<u8> {
        let mut page = vec![0u8; 1024];
        let mut cell = 4u32.to_be_bytes().to_vec();
        cell.extend_from_slice(&[0x81, 0x4b, 3, 0x83, 0x1c]);
        cell.extend(std::iter::repeat_n(b'k', 200));
        let at = 1024 - cell.len();
        page[0] = 2;
        page[3..5].copy_from_slice(&(cells as u16).to_be_bytes());
        page[5..7].copy_from_slice(&(at as u16).to_be_bytes());
        page[8..12].copy_from_slice(&3u32.to_be_bytes());
        for c in 0..cells {
            page[12 + 2 * c..14 + 2 * c].copy_from_slice(&(at as u16).to_be_bytes());
        }
        page[at..].copy_from_slice(&cell);
        page
    }

    /// D-720 (review P2): cells of a b-tree page never overlap, so a page
    /// whose pointers all lead to one large record is not a page of the
    /// database (it was accepted before, and each pointer cost the placer a
    /// copy of the record).
    #[test]
    fn d720_a_page_whose_cells_share_one_record_is_refused() {
        let db = plan_with_pages(100);
        assert!(db.btree_in(&shared_cell_index_page(1), true, None, None));
        assert!(!db.btree_in(&shared_cell_index_page(2), true, None, None));
        assert!(!db.btree_in(&shared_cell_index_page(300), true, None, None));
    }

    /// D-720 (review P2): the index records the placer keeps to bound index
    /// pages stay within their byte cap; past it a page keeps one bound
    /// only, and the placement is marked as less proven.
    #[test]
    fn d720_index_records_kept_stay_within_their_cap() {
        let mut image = vec![0u8; 4096];
        image[1024..2048].copy_from_slice(&shared_cell_index_page(300));
        let source = MemSource::new(image);
        let space = Space {
            source: &source,
            cs: 4096,
            base: 0,
            extents: vec![Extent {
                offset: 0,
                len: 4096,
            }],
        };
        let never = Stop::never();
        let clock = Clock {
            deadline: Instant::now() + Duration::from_secs(600),
            stop: &never,
        };
        let visit = |cap: usize| {
            let mut db = plan_with_pages(100);
            db.key_bytes = cap;
            let mut placer = Placer::new(&db, &space, clock);
            let mut stack = Vec::new();
            placer.visit(2, Role::Btree(None, None, Tree::Any), 0, &mut stack);
            (placer.keys.bytes, placer.keys.list.len(), placer.keys.full)
        };
        let (bytes, kept, full) = visit(MAX_KEY_BYTES);
        assert_eq!((kept, full), (300, false));
        assert!(bytes >= 300 * 203);
        let (bytes, kept, full) = visit(1000);
        assert!(bytes <= 1000, "{bytes}");
        assert_eq!((kept, full), (4, true));
    }

    /// D-721 (review N1): the run's stop ends the placement, named as such
    /// rather than as the head's deadline.
    #[test]
    fn d721_sqlite_placement_ends_at_the_stop() {
        let file = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/d152_btree.sqlite"),
        )
        .unwrap();
        let db = SqlitePlan::new(&file[..100]).unwrap();
        let len = file.len() as u64;
        let source = MemSource::new(file);
        let space = Space {
            source: &source,
            cs: 1024,
            base: 0,
            extents: vec![Extent { offset: 0, len }],
        };
        let deadline = Instant::now() + Duration::from_secs(600);
        let never = Stop::never();
        let live = Clock {
            deadline,
            stop: &never,
        };
        assert!(db.place(&space, 0, live).is_ok());
        let interrupt = crate::scan::interrupt::Interrupt::new();
        let stop = Stop::new(Instant::now(), Duration::ZERO, Some(interrupt.clone()));
        interrupt.request();
        let stopped = Clock {
            deadline,
            stop: &stop,
        };
        assert!(matches!(db.place(&space, 0, stopped), Err(Miss::Stopped)));
    }

    #[test]
    fn d177_layout_stops_at_its_deadline() {
        let past = Instant::now();
        assert!(matches!(tail_layout(4_000, past), Err(Miss::Deadline)));
    }

    #[test]
    fn d177_long_contiguous_tail_is_linear() {
        // 200,000 clusters after one anchor: the old per-split rescan took
        // about 2e10 steps here.
        let started = Instant::now();
        let deadline = started + std::time::Duration::from_secs(60);
        let placed = tail_layout(200_000, deadline).expect("the tail is placed");
        assert_eq!(placed.runs.len(), 1);
        assert_eq!(placed.runs[0].len, 200_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }

    #[test]
    fn d156_varint_and_serials() {
        assert_eq!(varint(&[0x81, 0x00], 0), Some((128, 2)));
        assert_eq!(serial_len(13), Some(0));
        assert_eq!(serial_len(14), Some(1));
        assert_eq!(serial_len(10), None);
    }

    #[test]
    fn d156_schema_root_reads_the_fourth_column() {
        // header: len 5, serials text(1)=15, text(1)=15, text(1)=15, int8=1
        let record = [5u8, 15, 15, 15, 1, b't', b'a', b'b', 7];
        assert_eq!(schema_root(&record), Some(7));
    }

    #[test]
    fn d156_index_records_order_like_sqlite() {
        use std::cmp::Ordering::{Greater, Less};
        // (text, rowid) index records: header 3, text(1) = 15, int8 = 1.
        let rec = |t: u8, rowid: u8| vec![3u8, 15, 1, t, rowid];
        assert_eq!(compare_records(&rec(b'a', 9), &rec(b'b', 1)), Some(Less));
        assert_eq!(compare_records(&rec(b'b', 2), &rec(b'b', 1)), Some(Greater));
        // NULL sorts before a number, a number before text.
        let null = [3u8, 0, 1, 5];
        let int = [3u8, 1, 1, 200, 5];
        assert_eq!(compare_records(&null, &int), Some(Less));
        assert_eq!(compare_records(&int, &rec(b'a', 1)), Some(Less));
        // A negative one-byte integer.
        let neg = [3u8, 1, 1, 0xff, 5];
        assert_eq!(compare_records(&neg, &null), Some(Greater));
        assert_eq!(
            compare_records(&neg, &int),
            Some(Greater),
            "200 as i8 is -56"
        );
        assert_eq!(compare_records(&[], &int), None);
    }

    /// D-285: a record header whose size or serial types would wrap the
    /// sums is refused, not added up modulo 2^64.
    #[test]
    fn d285_record_sums_do_not_wrap() {
        // Header size 2, one serial type: 13 (a 0-byte text) -> payload 2.
        assert!(SqlitePlan::record_ok(&[2, 13], 0, 2));
        // A 9-byte varint header size near 2^64 with a matching payload.
        let mut page = vec![0xffu8; 9];
        page.push(0);
        assert!(!SqlitePlan::record_ok(&page, 0, u64::MAX));
        // Serial types whose lengths sum past 2^64.
        let mut page = vec![19u8];
        for _ in 0..2 {
            page.extend_from_slice(&[0xff; 8]);
            page.push(0x7f);
        }
        assert!(!SqlitePlan::record_ok(&page, 0, 19));
    }
}
