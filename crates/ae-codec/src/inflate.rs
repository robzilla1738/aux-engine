//! Zlib-wrapped DEFLATE (RFC 1950 / RFC 1951) with a hard output cap.
//!
//! Huffman codes are read most-significant bit first. Block headers and
//! length/distance extras are read least-significant bit first.

use crate::error::CodecError;

const MAX_DISTANCE: usize = 32_768;
const MAX_BITS: usize = 15;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

struct Reader<'a> {
    input: &'a [u8],
    bit_pos: usize,
}

impl Reader<'_> {
    fn read_bit(&mut self) -> Result<u8, CodecError> {
        let byte_index = self.bit_pos / 8;
        let bit_index = self.bit_pos % 8;
        let byte = *self.input.get(byte_index).ok_or(CodecError::Truncated)?;
        let bit = (byte >> bit_index) & 1;
        self.bit_pos = self
            .bit_pos
            .checked_add(1)
            .ok_or(CodecError::Invalid("bit position"))?;
        Ok(bit)
    }

    fn read_bits(&mut self, count: u8) -> Result<u32, CodecError> {
        if count > 16 {
            return Err(CodecError::Invalid("bit width"));
        }
        let mut value = 0_u32;
        for shift in 0..count {
            value |= u32::from(self.read_bit()?) << shift;
        }
        Ok(value)
    }

    fn align_byte(&mut self) -> Result<(), CodecError> {
        let rem = self.bit_pos % 8;
        if rem != 0 {
            self.bit_pos = self
                .bit_pos
                .checked_add(8 - rem)
                .ok_or(CodecError::Invalid("bit position"))?;
        }
        Ok(())
    }

    fn read_byte(&mut self) -> Result<u8, CodecError> {
        if !self.bit_pos.is_multiple_of(8) {
            return Err(CodecError::Invalid("byte alignment"));
        }
        let index = self.bit_pos / 8;
        let byte = *self.input.get(index).ok_or(CodecError::Truncated)?;
        self.bit_pos = self
            .bit_pos
            .checked_add(8)
            .ok_or(CodecError::Invalid("bit position"))?;
        Ok(byte)
    }

    fn read_u16_le(&mut self) -> Result<u16, CodecError> {
        let lo = self.read_byte()?;
        let hi = self.read_byte()?;
        Ok(u16::from_le_bytes([lo, hi]))
    }

    fn read_u32_be(&mut self) -> Result<u32, CodecError> {
        let mut bytes = [0_u8; 4];
        for slot in &mut bytes {
            *slot = self.read_byte()?;
        }
        Ok(u32::from_be_bytes(bytes))
    }
}

struct Huffman {
    max_len: u8,
    counts: [u16; 16],
    first_code: [u32; 16],
    offsets: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn decode(&self, reader: &mut Reader<'_>) -> Result<u16, CodecError> {
        if self.max_len == 0 {
            return Err(CodecError::Invalid("empty huffman tree"));
        }
        let mut code = 0_u32;
        for len in 1..=self.max_len {
            code = (code << 1) | u32::from(reader.read_bit()?);
            let len_index = usize::from(len);
            let count = u32::from(self.counts[len_index]);
            if count == 0 {
                continue;
            }
            let first = self.first_code[len_index];
            if code >= first && code - first < count {
                let index = usize::from(self.offsets[len_index])
                    + usize::try_from(code - first).map_err(|_| CodecError::Invalid("huffman"))?;
                return self
                    .symbols
                    .get(index)
                    .copied()
                    .ok_or(CodecError::Invalid("huffman"));
            }
        }
        Err(CodecError::Invalid("bad huffman code"))
    }
}

fn build_huffman(lengths: &[u8]) -> Result<Huffman, CodecError> {
    if lengths.len() > 320 {
        return Err(CodecError::Invalid("huffman alphabet"));
    }
    let mut counts = [0_u16; 16];
    for &len in lengths {
        if usize::from(len) > MAX_BITS {
            return Err(CodecError::Invalid("huffman length"));
        }
        if len == 0 {
            continue;
        }
        let slot = counts
            .get_mut(usize::from(len))
            .ok_or(CodecError::Invalid("huffman length"))?;
        *slot = slot
            .checked_add(1)
            .ok_or(CodecError::Invalid("huffman length"))?;
    }
    let mut left = 1_i32;
    for &count in counts.iter().skip(1) {
        left = left.checked_mul(2).ok_or(CodecError::Invalid("huffman"))?;
        left -= i32::from(count);
        if left < 0 {
            return Err(CodecError::Invalid("over-subscribed huffman"));
        }
    }
    let mut first_code = [0_u32; 16];
    let mut code = 0_u32;
    for len in 1..=MAX_BITS {
        let previous = u32::from(counts[len - 1]);
        code = code
            .checked_add(previous)
            .and_then(|sum| sum.checked_shl(1))
            .ok_or(CodecError::Invalid("huffman"))?;
        first_code[len] = code;
    }
    let mut offsets = [0_u16; 16];
    let mut running = 0_u16;
    for len in 1..=MAX_BITS {
        offsets[len] = running;
        running = running
            .checked_add(counts[len])
            .ok_or(CodecError::Invalid("huffman"))?;
    }
    let mut symbols = vec![0_u16; usize::from(running)];
    let mut next = offsets;
    let mut max_len = 0_u8;
    for (symbol, &len) in lengths.iter().enumerate() {
        if len == 0 {
            continue;
        }
        max_len = max_len.max(len);
        let len_index = usize::from(len);
        let slot = usize::from(next[len_index]);
        let cell = symbols
            .get_mut(slot)
            .ok_or(CodecError::Invalid("huffman"))?;
        *cell = u16::try_from(symbol).map_err(|_| CodecError::Invalid("huffman symbol"))?;
        next[len_index] = next[len_index]
            .checked_add(1)
            .ok_or(CodecError::Invalid("huffman"))?;
    }
    Ok(Huffman {
        max_len,
        counts,
        first_code,
        offsets,
        symbols,
    })
}

fn fixed_trees() -> Result<(Huffman, Huffman), CodecError> {
    let mut literal = [0_u8; 288];
    for (symbol, slot) in literal.iter_mut().enumerate() {
        *slot = match symbol {
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let distances = [5_u8; 32];
    Ok((build_huffman(&literal)?, build_huffman(&distances)?))
}

fn push_byte(out: &mut Vec<u8>, byte: u8, max_out: usize) -> Result<(), CodecError> {
    if out.len() >= max_out {
        return Err(CodecError::OversizedOutput);
    }
    out.push(byte);
    Ok(())
}

fn copy_distance(
    out: &mut Vec<u8>,
    distance: usize,
    length: usize,
    max_out: usize,
) -> Result<(), CodecError> {
    if distance == 0 || distance > out.len() || distance > MAX_DISTANCE {
        return Err(CodecError::Invalid("distance"));
    }
    let end = out
        .len()
        .checked_add(length)
        .ok_or(CodecError::OversizedOutput)?;
    if end > max_out {
        return Err(CodecError::OversizedOutput);
    }
    for _ in 0..length {
        let index = out.len() - distance;
        let byte = *out.get(index).ok_or(CodecError::Invalid("distance"))?;
        out.push(byte);
    }
    Ok(())
}

fn read_stored(
    reader: &mut Reader<'_>,
    out: &mut Vec<u8>,
    max_out: usize,
) -> Result<(), CodecError> {
    reader.align_byte()?;
    let len = reader.read_u16_le()?;
    let nlen = reader.read_u16_le()?;
    if nlen != !len {
        return Err(CodecError::Invalid("stored length"));
    }
    for _ in 0..len {
        push_byte(out, reader.read_byte()?, max_out)?;
    }
    Ok(())
}

fn read_huffman(
    reader: &mut Reader<'_>,
    literal: &Huffman,
    distance: &Huffman,
    out: &mut Vec<u8>,
    max_out: usize,
) -> Result<(), CodecError> {
    loop {
        let symbol = literal.decode(reader)?;
        match symbol {
            0..=255 => {
                let byte = u8::try_from(symbol).map_err(|_| CodecError::Invalid("literal"))?;
                push_byte(out, byte, max_out)?;
            }
            256 => return Ok(()),
            257..=285 => {
                let index = usize::from(symbol - 257);
                let base = *LEN_BASE
                    .get(index)
                    .ok_or(CodecError::Invalid("length code"))?;
                let extra = *LEN_EXTRA
                    .get(index)
                    .ok_or(CodecError::Invalid("length code"))?;
                let add = reader.read_bits(extra)?;
                let length = usize::try_from(
                    u32::from(base)
                        .checked_add(add)
                        .ok_or(CodecError::Invalid("length"))?,
                )
                .map_err(|_| CodecError::Invalid("length"))?;
                let dist_symbol = distance.decode(reader)?;
                let dist_index = usize::from(dist_symbol);
                let dist_base = *DIST_BASE
                    .get(dist_index)
                    .ok_or(CodecError::Invalid("distance code"))?;
                let dist_extra = *DIST_EXTRA
                    .get(dist_index)
                    .ok_or(CodecError::Invalid("distance code"))?;
                let dist_add = reader.read_bits(dist_extra)?;
                let dist = usize::try_from(
                    u32::from(dist_base)
                        .checked_add(dist_add)
                        .ok_or(CodecError::Invalid("distance"))?,
                )
                .map_err(|_| CodecError::Invalid("distance"))?;
                copy_distance(out, dist, length, max_out)?;
            }
            _ => return Err(CodecError::Invalid("literal code")),
        }
    }
}

fn repeat_length(
    reader: &mut Reader<'_>,
    symbol: u16,
    lengths: &[u8],
    index: usize,
) -> Result<(usize, u8), CodecError> {
    match symbol {
        16 => {
            let value = *lengths
                .get(
                    index
                        .checked_sub(1)
                        .ok_or(CodecError::Invalid("repeat length"))?,
                )
                .ok_or(CodecError::Invalid("repeat length"))?;
            let extra = usize::try_from(reader.read_bits(2)?)
                .map_err(|_| CodecError::Invalid("repeat length"))?;
            Ok((3 + extra, value))
        }
        17 => {
            let extra = usize::try_from(reader.read_bits(3)?)
                .map_err(|_| CodecError::Invalid("repeat length"))?;
            Ok((3 + extra, 0))
        }
        18 => {
            let extra = usize::try_from(reader.read_bits(7)?)
                .map_err(|_| CodecError::Invalid("repeat length"))?;
            Ok((11 + extra, 0))
        }
        _ => Err(CodecError::Invalid("code length symbol")),
    }
}

fn read_dynamic(reader: &mut Reader<'_>) -> Result<(Huffman, Huffman), CodecError> {
    let nlit = usize::try_from(reader.read_bits(5)? + 257)
        .map_err(|_| CodecError::Invalid("dynamic header"))?;
    let ndist = usize::try_from(reader.read_bits(5)? + 1)
        .map_err(|_| CodecError::Invalid("dynamic header"))?;
    let nclen = usize::try_from(reader.read_bits(4)? + 4)
        .map_err(|_| CodecError::Invalid("dynamic header"))?;
    if nlit > 286 || ndist > 32 || nclen > 19 {
        return Err(CodecError::Invalid("dynamic header"));
    }
    let mut code_lengths = [0_u8; 19];
    for slot in 0..nclen {
        let order = *CODE_LENGTH_ORDER
            .get(slot)
            .ok_or(CodecError::Invalid("dynamic header"))?;
        let len =
            u8::try_from(reader.read_bits(3)?).map_err(|_| CodecError::Invalid("code length"))?;
        let cell = code_lengths
            .get_mut(order)
            .ok_or(CodecError::Invalid("code length"))?;
        *cell = len;
    }
    let alphabet = build_huffman(&code_lengths)?;
    let total = nlit
        .checked_add(ndist)
        .ok_or(CodecError::Invalid("dynamic header"))?;
    let mut lengths = vec![0_u8; total];
    let mut index = 0_usize;
    while index < total {
        let symbol = alphabet.decode(reader)?;
        if symbol <= 15 {
            let len = u8::try_from(symbol).map_err(|_| CodecError::Invalid("code length"))?;
            let cell = lengths
                .get_mut(index)
                .ok_or(CodecError::Invalid("code length"))?;
            *cell = len;
            index += 1;
            continue;
        }
        let (run, value) = repeat_length(reader, symbol, &lengths, index)?;
        let end = index
            .checked_add(run)
            .ok_or(CodecError::Invalid("repeat length"))?;
        if end > total {
            return Err(CodecError::Invalid("repeat length"));
        }
        while index < end {
            let cell = lengths
                .get_mut(index)
                .ok_or(CodecError::Invalid("repeat length"))?;
            *cell = value;
            index += 1;
        }
    }
    if lengths.get(256).is_none_or(|len| *len == 0) {
        return Err(CodecError::Invalid("missing end of block"));
    }
    let literal = build_huffman(lengths.get(..nlit).ok_or(CodecError::Invalid("dynamic"))?)?;
    let distance = build_huffman(lengths.get(nlit..).ok_or(CodecError::Invalid("dynamic"))?)?;
    Ok((literal, distance))
}

fn inflate_blocks(reader: &mut Reader<'_>, max_out: usize) -> Result<Vec<u8>, CodecError> {
    let (fixed_lit, fixed_dist) = fixed_trees()?;
    let mut out = Vec::new();
    let block_limit = reader.input.len().saturating_add(1);
    for _ in 0..block_limit {
        let is_final = reader.read_bits(1)?;
        let kind = reader.read_bits(2)?;
        match kind {
            0 => read_stored(reader, &mut out, max_out)?,
            1 => read_huffman(reader, &fixed_lit, &fixed_dist, &mut out, max_out)?,
            2 => {
                let (literal, distance) = read_dynamic(reader)?;
                read_huffman(reader, &literal, &distance, &mut out, max_out)?;
            }
            _ => return Err(CodecError::Invalid("block type")),
        }
        if is_final == 1 {
            return Ok(out);
        }
    }
    Err(CodecError::Invalid("deflate blocks"))
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a = 1_u32;
    let mut b = 0_u32;
    for &byte in data {
        a += u32::from(byte);
        if a >= MOD {
            a -= MOD;
        }
        b += a;
        if b >= MOD {
            b -= MOD;
        }
    }
    (b << 16) | a
}

/// Inflates one zlib stream, stopping before the output grows past `max_out`.
///
/// # Errors
/// Returns [`CodecError`] for truncation, a bad header or checksum, an unknown
/// method, or an output that would exceed `max_out`. Trailing bytes are rejected.
pub fn inflate_zlib(input: &[u8], max_out: usize) -> Result<Vec<u8>, CodecError> {
    let cmf = u32::from(*input.first().ok_or(CodecError::Truncated)?);
    let flg = u32::from(*input.get(1).ok_or(CodecError::Truncated)?);
    if cmf & 0x0f != 8 {
        return Err(CodecError::Unsupported("zlib method"));
    }
    if cmf >> 4 > 7 {
        return Err(CodecError::Invalid("zlib window"));
    }
    if !(cmf * 256 + flg).is_multiple_of(31) {
        return Err(CodecError::BadChecksum);
    }
    if flg & 0x20 != 0 {
        return Err(CodecError::Unsupported("zlib dictionary"));
    }
    let mut reader = Reader { input, bit_pos: 16 };
    let out = inflate_blocks(&mut reader, max_out)?;
    reader.align_byte()?;
    let checksum = reader.read_u32_be()?;
    if checksum != adler32(&out) {
        return Err(CodecError::BadChecksum);
    }
    let end_bits = input
        .len()
        .checked_mul(8)
        .ok_or(CodecError::Invalid("trailing zlib bytes"))?;
    if reader.bit_pos != end_bits {
        return Err(CodecError::Invalid("trailing zlib bytes"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(text: &str) -> Result<Vec<u8>, CodecError> {
        if !text.len().is_multiple_of(2) {
            return Err(CodecError::Invalid("hex"));
        }
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(text.len() / 2);
        let mut index = 0;
        while index < bytes.len() {
            let hi = hex_nibble(*bytes.get(index).ok_or(CodecError::Invalid("hex"))?)?;
            let lo = hex_nibble(*bytes.get(index + 1).ok_or(CodecError::Invalid("hex"))?)?;
            out.push((hi << 4) | lo);
            index += 2;
        }
        Ok(out)
    }

    fn hex_nibble(byte: u8) -> Result<u8, CodecError> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(CodecError::Invalid("hex")),
        }
    }

    #[test]
    fn inflates_fixed_dynamic_and_stored_streams() -> Result<(), CodecError> {
        let fixed = decode_hex("789c73040000420042")?;
        assert_eq!(inflate_zlib(&fixed, 16)?, b"A");

        let dynamic = decode_hex("789cf348cdc9c90700058c01f5")?;
        assert_eq!(inflate_zlib(&dynamic, 16)?, b"Hello");

        let repeated = decode_hex("789c4b4c24150000e35c12f3")?;
        assert_eq!(inflate_zlib(&repeated, 64)?, vec![b'a'; 50]);

        let empty = decode_hex("789c030000000001")?;
        assert_eq!(inflate_zlib(&empty, 1)?, b"");

        let stored = decode_hex("7801010500faff00112233ff02140166")?;
        assert_eq!(inflate_zlib(&stored, 8)?, [0x00, 0x11, 0x22, 0x33, 0xFF]);
        Ok(())
    }

    #[test]
    fn rejects_truncated_checksum_and_oversized_output() -> Result<(), CodecError> {
        let hello = decode_hex("789cf348cdc9c90700058c01f5")?;
        assert_eq!(inflate_zlib(&hello[..4], 16), Err(CodecError::Truncated));
        assert_eq!(inflate_zlib(&hello, 2), Err(CodecError::OversizedOutput));
        let mut bad = hello.clone();
        let last = bad.len() - 1;
        if let Some(byte) = bad.get_mut(last) {
            *byte ^= 0xff;
        }
        assert_eq!(inflate_zlib(&bad, 16), Err(CodecError::BadChecksum));
        assert_eq!(
            inflate_zlib(&[0x78, 0x01, 0x01], 16),
            Err(CodecError::Truncated)
        );
        Ok(())
    }
}
