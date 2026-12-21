//! The two checksums ext4 metadata uses (D-372): CRC32C (Castagnoli) for
//! `metadata_csum` and the journal, and CRC16 for the older `gdt_csum`.
//!
//! Both follow the Linux library functions they are compared against: no
//! inversion before or after, so the caller passes the seed (`!0` for a fresh
//! sum) and the stored value is the raw result.

// Built at compile time; `index` stays below 256 by the loop bound, so the
// indexing cannot fail (and a failure would stop the build, not a scan).
#[allow(clippy::indexing_slicing)]
const fn crc32c_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

#[allow(clippy::indexing_slicing)]
const fn crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = index as u16;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

static CRC32C: [u32; 256] = crc32c_table();
static CRC16: [u16; 256] = crc16_table();

/// Linux `crc32c_le`: continue `crc` over `data`.
#[must_use]
pub fn crc32c(crc: u32, data: &[u8]) -> u32 {
    data.iter().fold(crc, |crc, byte| {
        let index = usize::from((crc as u8) ^ *byte);
        CRC32C.get(index).copied().unwrap_or(0) ^ (crc >> 8)
    })
}

/// Linux `crc16` (polynomial 0x8005, reflected): continue `crc` over `data`.
#[must_use]
pub fn crc16(crc: u16, data: &[u8]) -> u16 {
    data.iter().fold(crc, |crc, byte| {
        let index = usize::from((crc as u8) ^ *byte);
        CRC16.get(index).copied().unwrap_or(0) ^ (crc >> 8)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d372_crc32c_matches_the_standard_check_value() {
        // The standard CRC-32C of "123456789" is 0xE3069283; it is the raw
        // sum from a seed of !0, inverted.
        assert_eq!(!crc32c(!0, b"123456789"), 0xE306_9283);
        // Continuing a sum equals one pass over the joined input.
        assert_eq!(
            crc32c(crc32c(!0, b"1234"), b"56789"),
            crc32c(!0, b"123456789")
        );
    }

    #[test]
    fn d372_crc16_matches_the_arc_check_value() {
        // CRC-16/ARC of "123456789" (seed 0) is 0xBB3D.
        assert_eq!(crc16(0, b"123456789"), 0xBB3D);
    }
}
