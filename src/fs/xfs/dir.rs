//! Names from XFS directories (D-391).
//!
//! A removed entry in a directory data block becomes free space: its first
//! four bytes are overwritten by the free tag and the free length, which
//! takes the high half of the inode number, but the low half, the name and
//! the entry's own tag survive until the space is reused. The tag holds the
//! entry's offset in the block, so a leftover entry is kept only when its
//! tag points back at it or at the start of the free region it lies in. A short-form directory, kept inside its inode,
//! closes the gap when an entry goes, so only its live names are read.

use super::superblock::Superblock;
use super::{be16, be32, be64, crc_ok};

/// One name found in a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    /// The inode number; for the first removed entry of a free region only
    /// its low 32 bits.
    pub inode: u64,
    pub name: Vec<u8>,
    pub deleted: bool,
    /// Only the low 32 bits of `inode` survived (D-483).
    pub low_only: bool,
    /// The file type the entry records (2 = directory), 0 when unknown.
    pub file_type: u8,
}

const FREE_TAG: u16 = 0xFFFF;
const FT_DIR: u8 = 2;

fn usable(name: &[u8]) -> bool {
    !name.is_empty() && !name.iter().any(|&b| b == 0 || b == b'/') && name != b"." && name != b".."
}

/// Entry length for a name of `len` bytes.
fn entry_len(sb: &Superblock, len: usize) -> usize {
    (8 + 1 + len + usize::from(sb.ftype) + 2 + 7) & !7
}

/// Header length and entry-area end of a directory data block, after its
/// header checks; `None` when the block is not a data block of `owner`.
fn bounds(sb: &Superblock, block: &[u8], rel: u64, owner: u64) -> Option<(usize, usize)> {
    let magic = block.get(..4)?;
    let (is_block, header) = match (sb.v5, magic) {
        (true, b"XDB3") => (true, 64),
        (true, b"XDD3") => (false, 64),
        (false, b"XD2B") => (true, 16),
        (false, b"XD2D") => (false, 16),
        _ => return None,
    };
    if sb.v5
        && (!crc_ok(block, 4)
            || be64(block, 8) != rel / 512
            || block.get(24..40) != Some(sb.meta_uuid.as_slice())
            || be64(block, 40) != owner)
    {
        return None;
    }
    let end = if is_block {
        let count = usize::try_from(be32(block, block.len().checked_sub(8)?)).ok()?;
        block
            .len()
            .checked_sub(8)?
            .checked_sub(count.checked_mul(8)?)?
    } else {
        block.len()
    };
    (header <= end).then_some((header, end))
}

/// A whole entry at `at`, if its tag points back at it. An entry inside a
/// free region `[region, limit)` may instead hold the region's tag: each time
/// the kernel grows a free region over the next entry it writes the region's
/// tag at the new end.
fn entry_at(
    sb: &Superblock,
    block: &[u8],
    at: usize,
    region: usize,
    limit: usize,
) -> Option<(Name, usize)> {
    let len = usize::from(*block.get(at + 8)?);
    let size = entry_len(sb, len);
    if at + size > limit {
        return None;
    }
    let tag = usize::from(be16(block, at + size - 2));
    if tag != at && tag != region {
        return None;
    }
    let name = block.get(at + 9..at + 9 + len)?.to_vec();
    let file_type = if sb.ftype {
        *block.get(at + 9 + len)?
    } else {
        0
    };
    usable(&name).then(|| {
        (
            Name {
                inode: be64(block, at),
                name,
                deleted: false,
                low_only: false,
                file_type,
            },
            size,
        )
    })
}

/// Leftover entries in the free region `[at, end)`.
fn leftovers(sb: &Superblock, block: &[u8], at: usize, end: usize, out: &mut Vec<Name>) {
    // The first one lost the high half of its inode number to the free tag.
    let region = at;
    let Some((mut first, size)) = entry_at(sb, block, at, region, end) else {
        return;
    };
    first.inode = u64::from(be32(block, at + 4));
    first.deleted = true;
    first.low_only = true;
    out.push(first);
    let mut at = at + size;
    while at < end {
        let Some((mut name, size)) = entry_at(sb, block, at, region, end) else {
            return;
        };
        name.deleted = true;
        out.push(name);
        at += size;
    }
}

/// Names in one directory data block of directory `owner`, read at
/// volume byte `rel`. `None` when the block is not one.
pub fn names(sb: &Superblock, block: &[u8], rel: u64, owner: u64) -> Option<Vec<Name>> {
    let (mut at, end) = bounds(sb, block, rel, owner)?;
    let mut out = Vec::new();
    while at + 8 <= end {
        if be16(block, at) == FREE_TAG {
            let len = usize::from(be16(block, at + 2));
            if len < 8 || len % 8 != 0 || at + len > end {
                break;
            }
            leftovers(sb, block, at, at + len, &mut out);
            at += len;
            continue;
        }
        let len = usize::from(*block.get(at + 8)?);
        let size = entry_len(sb, len);
        if at + size > end {
            break;
        }
        let name = block.get(at + 9..at + 9 + len)?.to_vec();
        if usize::from(be16(block, at + size - 2)) == at && usable(&name) {
            let file_type = if sb.ftype {
                block.get(at + 9 + len).copied().unwrap_or(0)
            } else {
                0
            };
            out.push(Name {
                inode: be64(block, at),
                name,
                deleted: false,
                low_only: false,
                file_type,
            });
        }
        at += size;
    }
    Some(out)
}

/// Live names in a short-form directory held in the inode's data fork.
pub fn short_form(sb: &Superblock, fork: &[u8]) -> Vec<Name> {
    let mut out = Vec::new();
    let Some(&count) = fork.first() else {
        return out;
    };
    let wide = fork.get(1).is_some_and(|&n| n > 0);
    let ino_len = if wide { 8 } else { 4 };
    let mut at = 2 + ino_len;
    for _ in 0..count {
        let Some(&len) = fork.get(at) else {
            break;
        };
        let len = usize::from(len);
        let name_at = at + 3;
        let Some(name) = fork.get(name_at..name_at + len) else {
            break;
        };
        let mut next = name_at + len;
        let file_type = if sb.ftype {
            let ft = fork.get(next).copied().unwrap_or(0);
            next += 1;
            ft
        } else {
            0
        };
        let inode = if wide {
            be64(fork, next)
        } else {
            u64::from(be32(fork, next))
        };
        next += ino_len;
        if next > fork.len() {
            break;
        }
        if usable(name) {
            out.push(Name {
                inode,
                name: name.to_vec(),
                deleted: false,
                low_only: false,
                file_type,
            });
        }
        at = next;
    }
    out
}

impl Name {
    pub fn is_dir(&self) -> bool {
        self.file_type == FT_DIR
    }
}
