//! D-153: `$LogFile` page walk and record replay.

use super::*;

const PAGE: usize = 4096;
const RECORD: usize = 1024;
const CLUSTER: u64 = 4096;

fn geom() -> LogGeometry {
    LogGeometry {
        cluster_size: CLUSTER,
        record_size: RECORD as u64,
        mft_records: 1024,
    }
}

fn limits() -> LogLimits {
    LogLimits {
        max_ops: 1 << 16,
        max_op_bytes: 1 << 24,
        max_images: 1 << 12,
        max_seen: 1 << 20,
    }
}

/// Protect a page with 512-byte fixups, the USA at `usa_off`.
fn protect(page: &mut [u8], usa_off: usize) {
    let sectors = page.len() / 512;
    page[4..6].copy_from_slice(&(usa_off as u16).to_le_bytes());
    page[6..8].copy_from_slice(&((sectors + 1) as u16).to_le_bytes());
    let usn = 0x0101u16.to_le_bytes();
    page[usa_off..usa_off + 2].copy_from_slice(&usn);
    for i in 0..sectors {
        let end = (i + 1) * 512;
        let saved = [page[end - 2], page[end - 1]];
        page[usa_off + 2 + 2 * i..usa_off + 4 + 2 * i].copy_from_slice(&saved);
        page[end - 2..end].copy_from_slice(&usn);
    }
}

fn restart_page() -> Vec<u8> {
    let mut page = vec![0u8; PAGE];
    page[0..4].copy_from_slice(b"RSTR");
    page[0x14..0x18].copy_from_slice(&(PAGE as u32).to_le_bytes());
    page[0x18..0x1A].copy_from_slice(&0x30u16.to_le_bytes());
    page[0x30 + 0x26..0x30 + 0x28].copy_from_slice(&0x40u16.to_le_bytes());
    protect(&mut page, 0x1E);
    page
}

/// A minimal `$MFT` file record with the given attributes.
fn file_record(number: u32, seq: u16, in_use: bool, attrs: &[Vec<u8>]) -> Vec<u8> {
    let mut rec = vec![0u8; RECORD];
    rec[0..4].copy_from_slice(b"FILE");
    rec[0x10..0x12].copy_from_slice(&seq.to_le_bytes());
    rec[0x12..0x14].copy_from_slice(&1u16.to_le_bytes());
    rec[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
    rec[0x16..0x18].copy_from_slice(&u16::from(in_use).to_le_bytes());
    rec[0x1C..0x20].copy_from_slice(&(RECORD as u32).to_le_bytes());
    rec[0x2C..0x30].copy_from_slice(&number.to_le_bytes());
    let mut pos = 0x38;
    for attr in attrs {
        rec[pos..pos + attr.len()].copy_from_slice(attr);
        pos += attr.len();
    }
    rec[pos..pos + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    let used = (pos + 8) as u32;
    rec[0x18..0x1C].copy_from_slice(&used.to_le_bytes());
    rec
}

/// Mapping pairs for `(lcn, clusters)` runs, padded to 8 bytes.
fn mapping_pairs(runs: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev = 0i64;
    for &(lcn, len) in runs {
        let delta = lcn as i64 - prev;
        prev = lcn as i64;
        let len_n = (8 - len.leading_zeros() as usize / 8).max(1);
        let delta_bytes = delta.to_le_bytes();
        let mut off_n = 8;
        while off_n > 1 {
            let top = delta_bytes[off_n - 1];
            let below = delta_bytes[off_n - 2];
            if (top == 0 && below & 0x80 == 0) || (top == 0xFF && below & 0x80 != 0) {
                off_n -= 1;
            } else {
                break;
            }
        }
        out.push(((off_n << 4) | len_n) as u8);
        out.extend_from_slice(&len.to_le_bytes()[..len_n]);
        out.extend_from_slice(&delta_bytes[..off_n]);
    }
    out.push(0);
    while out.len() % 8 != 0 {
        out.push(0);
    }
    out
}

/// An unnamed non-resident `$DATA` attribute.
fn data_attr(runs: &[(u64, u64)], size: u64) -> Vec<u8> {
    let pairs = mapping_pairs(runs);
    let clusters: u64 = runs.iter().map(|r| r.1).sum();
    let mut attr = vec![0u8; 0x40];
    attr[0..4].copy_from_slice(&0x80u32.to_le_bytes());
    attr[8] = 1;
    attr[0x0A..0x0C].copy_from_slice(&0x40u16.to_le_bytes());
    attr[0x18..0x20].copy_from_slice(&clusters.saturating_sub(1).to_le_bytes());
    attr[0x20..0x22].copy_from_slice(&0x40u16.to_le_bytes());
    attr[0x28..0x30].copy_from_slice(&(clusters * CLUSTER).to_le_bytes());
    attr[0x30..0x38].copy_from_slice(&size.to_le_bytes());
    attr[0x38..0x40].copy_from_slice(&size.to_le_bytes());
    attr.extend_from_slice(&pairs);
    let len = attr.len() as u32;
    attr[4..8].copy_from_slice(&len.to_le_bytes());
    attr
}

struct Op {
    redo_op: u16,
    undo_op: u16,
    redo: Vec<u8>,
    undo: Vec<u8>,
    record: u64,
    record_offset: u16,
    attribute_offset: u16,
}

/// One client log record for `op_` with LSN `lsn`.
fn log_record(lsn: u64, op_: &Op) -> Vec<u8> {
    let redo_at = 0x28usize;
    let undo_at = redo_at + op_.redo.len().div_ceil(8) * 8;
    let mut client = vec![0u8; 0x28];
    client[0..2].copy_from_slice(&op_.redo_op.to_le_bytes());
    client[2..4].copy_from_slice(&op_.undo_op.to_le_bytes());
    client[4..6].copy_from_slice(&(redo_at as u16).to_le_bytes());
    client[6..8].copy_from_slice(&(op_.redo.len() as u16).to_le_bytes());
    client[8..10].copy_from_slice(&(undo_at as u16).to_le_bytes());
    client[0x0A..0x0C].copy_from_slice(&(op_.undo.len() as u16).to_le_bytes());
    client[0x0C..0x0E].copy_from_slice(&0x18u16.to_le_bytes());
    client[0x0E..0x10].copy_from_slice(&1u16.to_le_bytes());
    client[0x10..0x12].copy_from_slice(&op_.record_offset.to_le_bytes());
    client[0x12..0x14].copy_from_slice(&op_.attribute_offset.to_le_bytes());
    let byte = op_.record * RECORD as u64;
    let vcn = byte / CLUSTER;
    let index = (byte % CLUSTER) / 512;
    client[0x14..0x16].copy_from_slice(&(index as u16).to_le_bytes());
    client[0x18..0x20].copy_from_slice(&vcn.to_le_bytes());
    client[0x20..0x28].copy_from_slice(&(100 + vcn).to_le_bytes());
    client.resize(undo_at, 0);
    client[redo_at..redo_at + op_.redo.len()].copy_from_slice(&op_.redo);
    client.extend_from_slice(&op_.undo);
    while !client.len().is_multiple_of(8) {
        client.push(0);
    }
    let mut out = vec![0u8; RECORD_HEAD];
    out[0..8].copy_from_slice(&lsn.to_le_bytes());
    out[0x18..0x1C].copy_from_slice(&(client.len() as u32).to_le_bytes());
    out[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
    out[0x24..0x28].copy_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&client);
    out
}

/// A `$LogFile` holding `records` in order, packed into record pages from
/// stream position `start` (so a test can push a record across a page end).
fn build_log(records: &[(u64, Vec<u8>)], start: usize) -> Vec<u8> {
    let per_page = PAGE - 0x40;
    let mut placed: Vec<(usize, u64, usize)> = Vec::new();
    let mut pos = start;
    for (lsn, rec) in records {
        // A record header never straddles a page: move to the next page.
        if per_page - pos % per_page < 0x60 {
            pos = (pos / per_page + 1) * per_page;
        }
        placed.push((pos, *lsn, rec.len()));
        pos = (pos + rec.len()).div_ceil(8) * 8;
    }
    let pages = pos / per_page + 1;
    let mut stream = vec![0u8; pages * per_page];
    for ((at, _, _), (_, rec)) in placed.iter().zip(records) {
        stream[*at..*at + rec.len()].copy_from_slice(rec);
    }
    let mut log = restart_page();
    log.extend(restart_page());
    for page_index in 0..pages {
        let lo = page_index * per_page;
        let hi = lo + per_page;
        let mut page = vec![0u8; PAGE];
        page[0..4].copy_from_slice(b"RCRD");
        let last_lsn = placed
            .iter()
            .filter(|(at, _, len)| *at < hi && at + len > lo)
            .map(|p| p.1)
            .max()
            .unwrap_or(0);
        let last_start = placed
            .iter()
            .filter(|(at, _, _)| (lo..hi).contains(at))
            .map(|(at, _, _)| at - lo + 0x40)
            .max()
            .unwrap_or(0);
        page[8..16].copy_from_slice(&last_lsn.to_le_bytes());
        page[0x18..0x1A].copy_from_slice(&(last_start as u16).to_le_bytes());
        page[0x40..].copy_from_slice(&stream[lo..hi]);
        protect(&mut page, 0x28);
        log.extend(page);
    }
    log
}

fn init(record: u64, image: &[u8]) -> Op {
    Op {
        redo_op: op::INIT_FILE_RECORD,
        undo_op: 0,
        redo: image.to_vec(),
        undo: Vec::new(),
        record,
        record_offset: 0,
        attribute_offset: 0,
    }
}

fn dealloc(record: u64, image: &[u8]) -> Op {
    Op {
        redo_op: op::DEALLOC_FILE_RECORD,
        undo_op: op::INIT_FILE_RECORD,
        redo: Vec::new(),
        undo: image.to_vec(),
        record,
        record_offset: 0,
        attribute_offset: 0,
    }
}

fn sizes(size: u64) -> Vec<u8> {
    [size, size, size]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}

fn coverage(image: &[u8]) -> u64 {
    data_coverage(image, CLUSTER)
}

// D-153: a freed record's last image comes back from its deallocation undo.
#[test]
fn a_deallocated_record_image_is_recovered() {
    let image = file_record(40, 3, true, &[data_attr(&[(500, 2), (900, 1)], 3 * 4096)]);
    let mut log = build_log(
        &[
            (10, log_record(10, &init(40, &image))),
            (11, log_record(11, &dealloc(40, &image))),
        ],
        0,
    );
    let parsed = parse_log(&mut log, &geom(), &limits(), &MetadataStop::default());
    assert_eq!(parsed.stats.mft_ops, 2);
    assert_eq!(parsed.stats.bad_pages, 0);
    let images = replay(&parsed.ops, &geom(), &limits());
    let undo = images
        .iter()
        .find(|i| i.origin == ImageOrigin::DeallocUndo)
        .expect("dealloc image");
    assert_eq!(undo.record, 40);
    assert_eq!(coverage(&undo.image), 3 * 4096);
}

// D-153: a record that runs over the end of a page is read across pages,
// and the walk resumes after its tail.
#[test]
fn a_record_spanning_pages_is_read_whole() {
    let image = file_record(41, 5, true, &[data_attr(&[(700, 4)], 4 * 4096)]);
    let first = log_record(20, &init(41, &image));
    let second = log_record(21, &dealloc(41, &image));
    // A filler record pushes the first one to end 200 bytes into page two.
    let start = (PAGE - 0x40) - (first.len() - 200);
    let filler = Op {
        redo_op: 0,
        undo_op: 0,
        redo: vec![0x5A; start - RECORD_HEAD - 0x28],
        undo: Vec::new(),
        record: 0,
        record_offset: 0,
        attribute_offset: 0,
    };
    let mut log = build_log(
        &[(19, log_record(19, &filler)), (20, first), (21, second)],
        0,
    );
    let parsed = parse_log(&mut log, &geom(), &limits(), &MetadataStop::default());
    assert_eq!(parsed.stats.records, 3);
    assert_eq!(parsed.stats.mft_ops, 2);
    assert_eq!(parsed.ops[0].redo.len(), RECORD);
}

// D-153: a page whose fixups do not match is skipped and counted.
#[test]
fn a_torn_page_is_counted_not_parsed() {
    let image = file_record(42, 2, true, &[data_attr(&[(10, 1)], 4096)]);
    let mut log = build_log(&[(30, log_record(30, &dealloc(42, &image)))], 0);
    log[2 * PAGE + 1022] ^= 0xFF;
    let parsed = parse_log(&mut log, &geom(), &limits(), &MetadataStop::default());
    assert_eq!(parsed.stats.bad_pages, 1);
    assert!(parsed.ops.is_empty());
}

// D-153: runs a file lost before its record was freed (a truncation logs an
// UpdateMappingPairs) come back by undoing those operations.
#[test]
fn truncated_mapping_pairs_are_restored_by_undo() {
    let runs = [(500, 2), (900, 1), (300, 1)];
    let full = file_record(43, 7, true, &[data_attr(&runs, 4 * 4096)]);
    let old_pairs = mapping_pairs(&runs);
    let new_pairs = mapping_pairs(&[]);
    // The truncated record, as logged when it was freed.
    let mut truncated = full.clone();
    replace_mapping(&mut truncated, 0x38, 0x40, &new_pairs, old_pairs.len()).unwrap();
    truncated[0x38 + 0x28..0x38 + 0x40].fill(0);
    let mapping = Op {
        redo_op: op::UPDATE_MAPPING_PAIRS,
        undo_op: op::UPDATE_MAPPING_PAIRS,
        redo: new_pairs,
        undo: old_pairs,
        record: 43,
        record_offset: 0x38,
        attribute_offset: 0x40,
    };
    let shrink = Op {
        redo_op: op::SET_NEW_ATTRIBUTE_SIZES,
        undo_op: op::SET_NEW_ATTRIBUTE_SIZES,
        redo: sizes(0),
        undo: full[0x38 + 0x28..0x38 + 0x40].to_vec(),
        record: 43,
        record_offset: 0x38,
        attribute_offset: 0,
    };
    let mut log = build_log(
        &[
            (50, log_record(50, &shrink)),
            (51, log_record(51, &mapping)),
            (52, log_record(52, &dealloc(43, &truncated))),
        ],
        0,
    );
    let parsed = parse_log(&mut log, &geom(), &limits(), &MetadataStop::default());
    let images = replay(&parsed.ops, &geom(), &limits());
    let replayed = images
        .iter()
        .find(|i| i.origin == ImageOrigin::Replayed)
        .expect("replayed image");
    assert_eq!(coverage(&replayed.image), 4 * 4096);
    assert_eq!(&replayed.image[..0x200], &full[..0x200]);
}

// D-153: a forward replay keeps the version with the most `$DATA` runs.
#[test]
fn forward_replay_keeps_the_most_complete_version() {
    let small = file_record(44, 9, true, &[data_attr(&[(800, 1)], 4096)]);
    let grow = Op {
        redo_op: op::UPDATE_MAPPING_PAIRS,
        undo_op: op::UPDATE_MAPPING_PAIRS,
        redo: mapping_pairs(&[(800, 1), (1200, 2)]),
        undo: mapping_pairs(&[(800, 1)]),
        record: 44,
        record_offset: 0x38,
        attribute_offset: 0x40,
    };
    let resize = Op {
        redo_op: op::SET_NEW_ATTRIBUTE_SIZES,
        undo_op: op::SET_NEW_ATTRIBUTE_SIZES,
        redo: sizes(3 * 4096),
        undo: small[0x38 + 0x28..0x38 + 0x40].to_vec(),
        record: 44,
        record_offset: 0x38,
        attribute_offset: 0,
    };
    let mut log = build_log(
        &[
            (60, log_record(60, &init(44, &small))),
            (61, log_record(61, &grow)),
            (62, log_record(62, &resize)),
        ],
        0,
    );
    let parsed = parse_log(&mut log, &geom(), &limits(), &MetadataStop::default());
    let images = replay(&parsed.ops, &geom(), &limits());
    let best = images
        .iter()
        .filter(|i| i.record == 44)
        .map(|i| coverage(&i.image))
        .max();
    assert_eq!(best, Some(3 * 4096));
}

// D-153: a deleted `$DATA` attribute with no record image is kept alone.
#[test]
fn a_deleted_data_attribute_is_kept_on_its_own() {
    let anchor = file_record(45, 1, true, &[data_attr(&[(5, 1)], 4096)]);
    let delete = Op {
        redo_op: op::DELETE_ATTRIBUTE,
        undo_op: op::CREATE_ATTRIBUTE,
        redo: Vec::new(),
        undo: data_attr(&[(600, 3)], 3 * 4096),
        record: 46,
        record_offset: 0x38,
        attribute_offset: 0,
    };
    let mut log = build_log(
        &[
            (70, log_record(70, &dealloc(45, &anchor))),
            (71, log_record(71, &delete)),
        ],
        0,
    );
    let parsed = parse_log(&mut log, &geom(), &limits(), &MetadataStop::default());
    let images = replay(&parsed.ops, &geom(), &limits());
    let alone = images
        .iter()
        .find(|i| i.origin == ImageOrigin::AttributeOnly)
        .expect("attribute-only image");
    assert_eq!(alone.record, 46);
    assert_eq!(coverage(&alone.image), 3 * 4096);
}

// D-153: the operation budget is reported, not silently exceeded.
#[test]
fn the_operation_bound_is_reported() {
    let image = file_record(47, 1, true, &[data_attr(&[(5, 1)], 4096)]);
    let records: Vec<(u64, Vec<u8>)> = (0..4)
        .map(|i| (80 + i, log_record(80 + i, &dealloc(47, &image))))
        .collect();
    let mut log = build_log(&records, 0);
    let tight = LogLimits {
        max_ops: 2,
        ..limits()
    };
    let parsed = parse_log(&mut log, &geom(), &tight, &MetadataStop::default());
    assert_eq!(parsed.ops.len(), 2);
    assert!(parsed.stats.limited);
}

// D-153: garbage never panics and yields nothing.
#[test]
fn garbage_yields_nothing() {
    let mut log = restart_page();
    log.extend(restart_page());
    log.extend((0..3 * PAGE).map(|i| (i * 31 % 251) as u8));
    let parsed = parse_log(&mut log, &geom(), &limits(), &MetadataStop::default());
    assert!(parsed.ops.is_empty());
    assert!(replay(&parsed.ops, &geom(), &limits()).is_empty());
}

// D-491: the LSN de-duplication set is bounded like the operations, and the
// walk says it was cut short.
#[test]
fn d491_seen_set_is_bounded_and_reported() {
    let image = file_record(42, 2, true, &[data_attr(&[(10, 1)], 4096)]);
    let mut log = build_log(
        &[
            (30, log_record(30, &dealloc(42, &image))),
            (31, log_record(31, &dealloc(43, &image))),
            (32, log_record(32, &dealloc(44, &image))),
        ],
        0,
    );
    let tight = LogLimits {
        max_seen: 1,
        ..limits()
    };
    let parsed = parse_log(&mut log, &geom(), &tight, &MetadataStop::default());
    assert!(parsed.stats.limited);
    assert_eq!(parsed.stats.records, 1);
}

// D-496: a deadline already past stops the walk before its first page.
#[test]
fn d496_log_walk_polls_the_deadline() {
    let image = file_record(42, 2, true, &[data_attr(&[(10, 1)], 4096)]);
    let mut log = build_log(&[(30, log_record(30, &dealloc(42, &image)))], 0);
    let stop = MetadataStop {
        deadline: Some(std::time::Instant::now()),
        interrupt: None,
    };
    let parsed = parse_log(&mut log, &geom(), &limits(), &stop);
    assert!(parsed.stats.limited);
    assert!(parsed.ops.is_empty());
}

// D-602: a full de-duplication set stops the walk at a new LSN only; a page
// that repeats records already seen (here: a copy of the only page) does not
// end the walk or mark it cut short.
#[test]
fn d602_a_full_seen_set_skips_a_duplicate_lsn_without_stopping() {
    let image = file_record(42, 2, true, &[data_attr(&[(10, 1)], 4096)]);
    let mut log = build_log(
        &[
            (30, log_record(30, &dealloc(42, &image))),
            (31, log_record(31, &dealloc(43, &image))),
        ],
        0,
    );
    let page = log[2 * PAGE..3 * PAGE].to_vec();
    log.truncate(3 * PAGE);
    log.extend_from_slice(&page);
    let tight = LogLimits {
        max_seen: 2,
        ..limits()
    };
    let parsed = parse_log(&mut log, &geom(), &tight, &MetadataStop::default());
    assert_eq!(parsed.stats.records, 2);
    assert!(!parsed.stats.limited, "{:?}", parsed.stats);
}
