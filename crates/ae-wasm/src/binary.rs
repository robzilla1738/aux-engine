//! LEB128 cursor over an untrusted module image.
//!
//! Spec: WebAssembly 3.0 §5.2 (Binary Format — Values). Integers that do not
//! fit the declared width, or that run past the buffer, are malformed.

use crate::error::Error;

/// Upstream's decoder guards every byte read with one end-of-input diagnostic.
const END_OF_INPUT: &str = "unexpected end of section or function";

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    base: usize,
}

impl<'a> Reader<'a> {
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            base: 0,
        }
    }

    pub(crate) const fn abs(&self) -> usize {
        self.base + self.pos
    }

    /// An independent copy at the same position. Speculative scans fork the
    /// reader so a successful scan leaves the original position untouched.
    pub(crate) const fn fork(&self) -> Self {
        Self {
            bytes: self.bytes,
            pos: self.pos,
            base: self.base,
        }
    }

    pub(crate) const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn malformed(&self, detail: &'static str) -> Error {
        Error::malformed(self.abs(), detail)
    }

    pub(crate) fn peek(&self) -> Result<u8, Error> {
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| self.malformed(END_OF_INPUT))
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Error> {
        let byte = self.peek()?;
        self.pos += 1;
        Ok(byte)
    }

    pub(crate) fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| self.malformed("length overflow"))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| self.malformed(END_OF_INPUT))?;
        self.pos = end;
        Ok(slice)
    }

    /// Little-endian IEEE-754 binary32. The bits are not canonicalized.
    pub(crate) fn f32_bits(&mut self) -> Result<u32, Error> {
        let bytes = self.take(4)?;
        let buf = <[u8; 4]>::try_from(bytes).map_err(|_| Error::broken("f32"))?;
        Ok(u32::from_le_bytes(buf))
    }

    /// Little-endian IEEE-754 binary64. The bits are not canonicalized.
    pub(crate) fn f64_bits(&mut self) -> Result<u64, Error> {
        let bytes = self.take(8)?;
        let buf = <[u8; 8]>::try_from(bytes).map_err(|_| Error::broken("f64"))?;
        Ok(u64::from_le_bytes(buf))
    }

    pub(crate) fn name(&mut self) -> Result<String, Error> {
        let start = self.abs();
        let len = self.vec_len()?;
        let bytes = self.take(len)?;
        let text =
            std::str::from_utf8(bytes).map_err(|_| Error::malformed(start, "name is not utf-8"))?;
        Ok(text.to_owned())
    }

    /// Vector length. Every element this parser reads is at least one byte,
    /// so a count past the remainder cannot be a valid vector.
    pub(crate) fn vec_len(&mut self) -> Result<usize, Error> {
        // The reference decoder compares the count against the bytes remaining
        // *before* the count itself, so the varint's own bytes are included.
        let start = self.abs();
        let before = self.remaining();
        let n = self.u32()?;
        let n = usize::try_from(n).map_err(|_| Error::malformed(start, "vector length"))?;
        if n > before {
            return Err(Error::malformed(start, "length out of bounds"));
        }
        Ok(n)
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Error> {
        let start = self.abs();
        let mut result: u32 = 0;
        let mut shift = 0u32;
        for i in 0..5 {
            let byte = self
                .u8()
                .map_err(|_| Error::malformed(start, END_OF_INPUT))?;
            let piece = u32::from(byte & 0x7F);
            if i == 4 {
                if piece > 0x0F {
                    return Err(Error::malformed(start, "integer too large"));
                }
                if byte & 0x80 != 0 {
                    return Err(Error::malformed(start, "integer representation too long"));
                }
                return Ok(result | (piece << 28));
            }
            result |= piece << shift;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(Error::malformed(start, "leb128 too long"))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, Error> {
        let start = self.abs();
        let mut result: u64 = 0;
        let mut shift = 0u32;
        for i in 0..10 {
            let byte = self
                .u8()
                .map_err(|_| Error::malformed(start, END_OF_INPUT))?;
            let piece = u64::from(byte & 0x7F);
            if i == 9 {
                if piece > 1 {
                    return Err(Error::malformed(start, "integer too large"));
                }
                if byte & 0x80 != 0 {
                    return Err(Error::malformed(start, "integer representation too long"));
                }
                return Ok(result | (piece << 63));
            }
            result |= piece << shift;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(Error::malformed(start, "leb128 too long"))
    }

    pub(crate) fn s32(&mut self) -> Result<i32, Error> {
        let bits = self.s_leb(32)?;
        let raw = u64::from_ne_bytes(bits.to_ne_bytes()) & 0xFFFF_FFFF;
        let low = u32::try_from(raw).map_err(|_| Error::broken("s32"))?;
        Ok(i32::from_ne_bytes(low.to_ne_bytes()))
    }

    pub(crate) fn s33(&mut self) -> Result<i64, Error> {
        self.s_leb(33)
    }

    pub(crate) fn s64(&mut self) -> Result<i64, Error> {
        self.s_leb(64)
    }

    /// Signed LEB128 of `bits` width. Unused high bits of the last byte must
    /// be a sign extension, matching WebAssembly 3.0 §5.2.2.
    fn s_leb(&mut self, bits: u32) -> Result<i64, Error> {
        let start = self.abs();
        let max_bytes = usize::try_from(bits.div_ceil(7))
            .map_err(|_| Error::malformed(start, "leb128 width"))?;
        let mut result: u64 = 0;
        let mut shift = 0u32;
        for i in 0..max_bytes {
            let byte = self
                .u8()
                .map_err(|_| Error::malformed(start, END_OF_INPUT))?;
            let piece = u64::from(byte & 0x7F);
            let last = i + 1 == max_bytes;
            if last {
                let used = bits - shift;
                let sign_bit = 1u64 << (used - 1);
                let payload_mask = (1u64 << used) - 1;
                let unused_mask = 0x7F ^ payload_mask;
                let sign = piece & sign_bit;
                let unused = piece & unused_mask;
                let sign_ok = if sign == 0 {
                    unused == 0
                } else {
                    unused == unused_mask
                };
                if !sign_ok {
                    return Err(Error::malformed(start, "integer too large"));
                }
                if byte & 0x80 != 0 {
                    return Err(Error::malformed(start, "integer representation too long"));
                }
                result |= (piece & payload_mask) << shift;
                if sign != 0 && bits < 64 {
                    result |= !0u64 << bits;
                }
                return Ok(i64::from_ne_bytes(result.to_ne_bytes()));
            }
            result |= piece << shift;
            shift += 7;
            if byte & 0x80 == 0 {
                if byte & 0x40 != 0 && shift < 64 {
                    result |= !0u64 << shift;
                }
                return Ok(i64::from_ne_bytes(result.to_ne_bytes()));
            }
        }
        Err(Error::malformed(start, "leb128 too long"))
    }
}

#[cfg(test)]
mod tests {
    use super::Reader;

    #[test]
    fn u32_round_trip_and_overflow() {
        let mut small = Reader::new(&[0x14]);
        assert_eq!(small.u32().ok(), Some(20));
        let mut wider = Reader::new(&[0x80, 0x01]);
        assert_eq!(wider.u32().ok(), Some(128));
        let mut overflow = Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x10]);
        assert!(overflow.u32().is_err());
    }

    #[test]
    fn s32_sign_and_minimum() {
        let mut neg = Reader::new(&[0x7F]);
        assert_eq!(neg.s32().ok(), Some(-1));
        let mut min = Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x78]);
        assert_eq!(min.s32().ok(), Some(i32::MIN));
        let mut empty = Reader::new(&[0x40]);
        assert_eq!(empty.s33().ok(), Some(-64));
    }
}
