//! Slicing-by-8 CRC32C (Castagnoli) checksum in pure safe Rust.

const POLY: u32 = 0x82F6_3B78;

const TABLES: [[u32; 256]; 8] = build_tables();

const fn build_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0u32;
    while i < 256 {
        let mut crc = i;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ POLY;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        tables[0][i as usize] = crc;
        i += 1;
    }

    let mut t = 1usize;
    while t < 8 {
        let mut j = 0usize;
        while j < 256 {
            let prev = tables[t - 1][j];
            tables[t][j] = (prev >> 8) ^ tables[0][(prev & 0xff) as usize];
            j += 1;
        }
        t += 1;
    }
    tables
}

/// Computes CRC32C over a single byte slice.
#[must_use]
pub(crate) fn crc32c(bytes: &[u8]) -> u32 {
    !crc32c_update(0xffff_ffff_u32, bytes)
}

/// Computes CRC32C over a sequence of byte slices without copying.
#[must_use]
pub(crate) fn crc32c_parts(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for part in parts {
        crc = crc32c_update(crc, part);
    }
    !crc
}

fn crc32c_update(mut crc: u32, mut bytes: &[u8]) -> u32 {
    while let Some((chunk, rest)) = bytes.split_first_chunk::<8>() {
        let low =
            (u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc).to_le_bytes();
        let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]).to_le_bytes();
        crc = TABLES[7][usize::from(low[0])]
            ^ TABLES[6][usize::from(low[1])]
            ^ TABLES[5][usize::from(low[2])]
            ^ TABLES[4][usize::from(low[3])]
            ^ TABLES[3][usize::from(high[0])]
            ^ TABLES[2][usize::from(high[1])]
            ^ TABLES[1][usize::from(high[2])]
            ^ TABLES[0][usize::from(high[3])];
        bytes = rest;
    }
    for &byte in bytes {
        let idx = usize::from((crc ^ u32::from(byte)).to_le_bytes()[0]);
        crc = (crc >> 8) ^ TABLES[0][idx];
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_matches_rfc3720_check_value() {
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
        assert_eq!(crc32c_parts(&[b"1234", b"56789"]), 0xe306_9283);
        assert_eq!(crc32c(b""), 0);
    }
}
