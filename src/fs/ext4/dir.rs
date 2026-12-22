//! Directory blocks: live entries and the deleted ones left in their slack
//! (D-379).

use super::{le16, le32};

const CSUM_TAIL_TYPE: u8 = 0xDE;

/// One name found in a directory block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    pub inode: u32,
    pub name: Vec<u8>,
    /// Found in the slack of the previous entry: the entry was removed.
    pub deleted: bool,
    pub file_type: u8,
}

fn rec_len(raw: u16, block_len: usize) -> usize {
    match raw {
        0 | 0xFFFF if block_len >= 65_536 => block_len,
        n => usize::from(n),
    }
}

/// An entry header at `at`, if it is plausible: `(inode, rec_len, name_len, type)`.
fn entry(block: &[u8], at: usize, filetype: bool) -> Option<(u32, usize, usize, u8)> {
    let head = block.get(at..at + 8)?;
    let inode = le32(head, 0);
    let len = rec_len(le16(head, 4), block.len());
    let (name_len, file_type) = if filetype {
        (usize::from(head.get(6).copied()?), head.get(7).copied()?)
    } else {
        (usize::from(le16(head, 6)), 0)
    };
    if len < 8 || !len.is_multiple_of(4) || at + len > block.len() {
        return None;
    }
    Some((inode, len, name_len, file_type))
}

fn needed(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}

/// Read every name in `block`. `None` when the block is not a directory
/// block: the chain of record lengths does not cover it exactly.
pub fn names(block: &[u8], filetype: bool, inodes_count: u64) -> Option<Vec<Name>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < block.len() {
        let (inode, len, name_len, file_type) = entry(block, at, filetype)?;
        let tail = inode == 0 && len == 12 && name_len == 0 && file_type == CSUM_TAIL_TYPE;
        if !tail {
            if inode != 0 && needed(name_len) > len {
                return None;
            }
            if inode != 0 && name_len > 0 && u64::from(inode) <= inodes_count {
                let name = block.get(at + 8..at + 8 + name_len)?.to_vec();
                out.push(Name {
                    inode,
                    name,
                    deleted: false,
                    file_type,
                });
            }
            let used = if inode == 0 { 8 } else { needed(name_len) };
            slack(block, at + used, at + len, filetype, inodes_count, &mut out);
        }
        at += len;
    }
    (at == block.len()).then_some(out)
}

/// Deleted entries inside the slack `[from, to)` of a live entry.
fn slack(block: &[u8], from: usize, to: usize, filetype: bool, count: u64, out: &mut Vec<Name>) {
    let mut at = from;
    while at + 8 <= to {
        let Some((inode, len, name_len, file_type)) = entry(block, at, filetype) else {
            at += 4;
            continue;
        };
        let fits = name_len > 0 && at + 8 + name_len <= to && needed(name_len) <= len;
        if inode != 0 && u64::from(inode) <= count && fits {
            if let Some(name) = block.get(at + 8..at + 8 + name_len) {
                if !name.contains(&0) && !name.contains(&b'/') {
                    out.push(Name {
                        inode,
                        name: name.to_vec(),
                        deleted: true,
                        file_type,
                    });
                }
            }
            at += needed(name_len);
        } else {
            at += 4;
        }
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn put(block: &mut [u8], at: usize, inode: u32, len: u16, name: &[u8]) {
        block[at..at + 4].copy_from_slice(&inode.to_le_bytes());
        block[at + 4..at + 6].copy_from_slice(&len.to_le_bytes());
        block[at + 6] = name.len() as u8;
        block[at + 7] = 1;
        block[at + 8..at + 8 + name.len()].copy_from_slice(name);
    }

    #[test]
    fn d379_slack_names_are_found_and_the_csum_tail_is_skipped() {
        let mut block = vec![0u8; 1024];
        put(&mut block, 0, 2, 12, b".");
        // ".." swallowed the deleted "photo.png" entry that followed it.
        put(&mut block, 12, 2, 1000, b"..");
        put(&mut block, 24, 14, 988, b"photo.png");
        block[1012 + 4..1012 + 6].copy_from_slice(&12u16.to_le_bytes());
        block[1012 + 7] = 0xDE;
        let names = names(&block, true, 2048).unwrap();
        assert_eq!(names.len(), 3);
        assert!(names[2].deleted);
        assert_eq!(names[2].name, b"photo.png");
        assert_eq!(names[2].inode, 14);
    }

    #[test]
    fn d379_rec_len_0_and_0xffff_mean_the_whole_block_only_in_64k_blocks() {
        // As e2fsprogs decodes it, whatever the host's page size: only a
        // 65536-byte record cannot be written in 16 bits.
        assert_eq!(rec_len(0xFFFF, 65_536), 65_536);
        assert_eq!(rec_len(0, 65_536), 65_536);
        assert_eq!(rec_len(12, 65_536), 12);
        assert_eq!(rec_len(0, 4096), 0);
        assert_eq!(rec_len(0xFFFF, 4096), 0xFFFF);
        // One entry that covers the whole 64 KiB block, both spellings.
        for raw in [0xFFFFu16, 0] {
            let mut block = vec![0u8; 65_536];
            put(&mut block, 0, 2, raw, b"keep.png");
            assert_eq!(names(&block, true, 2048).unwrap().len(), 1, "{raw:#x}");
        }
    }

    #[test]
    fn d379_a_block_that_is_not_a_directory_is_rejected() {
        let mut block = vec![0xAAu8; 1024];
        assert!(names(&block, true, 2048).is_none());
        put(&mut block, 0, 2, 12, b".");
        assert!(names(&block, true, 2048).is_none());
    }
}
