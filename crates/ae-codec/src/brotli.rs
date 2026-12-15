//! Bounded RFC 7932 Brotli decompression for WOFF 2.0 streams and HTTP
//! `Content-Encoding: br`.
//!
//! Spec: RFC 7932 (Brotli Compressed Data Format), W3C WOFF File Format 2.0 §4,
//! RFC 9110 §8.4.
//! Tier 0: pure Rust, zero `unsafe`, hard output-size cap enforced incrementally
//! during streaming decompression so a decompression bomb cannot exhaust memory.

use std::io::Read as _;

use crate::CodecError;

/// Scratch buffer size per incremental read call.
const CHUNK_BYTES: usize = 16 * 1024;

/// Decompresses an RFC 7932 Brotli stream, stopping before output exceeds `max_out`.
///
/// # Errors
/// Returns [`CodecError::OversizedOutput`] when the stream expands past `max_out`,
/// or [`CodecError::Invalid`] when the Brotli bitstream is malformed or truncated.
pub fn decompress_brotli(input: &[u8], max_out: usize) -> Result<Vec<u8>, CodecError> {
    if input.is_empty() {
        return Err(CodecError::Truncated);
    }
    let mut reader = brotli_decompressor::Decompressor::new(input, CHUNK_BYTES);
    let mut out = Vec::new();
    let mut buf = [0u8; CHUNK_BYTES];
    loop {
        let read = reader
            .read(&mut buf)
            .map_err(|_| CodecError::Invalid("brotli stream"))?;
        if read == 0 {
            break;
        }
        let next_len = out
            .len()
            .checked_add(read)
            .ok_or(CodecError::OversizedOutput)?;
        if next_len > max_out {
            return Err(CodecError::OversizedOutput);
        }
        out.extend_from_slice(&buf[..read]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::decompress_brotli;
    use crate::CodecError;

    #[test]
    fn decompresses_valid_brotli_and_enforces_bounds() -> Result<(), CodecError> {
        // RFC 7932 empty last meta-block (WBITS=16 -> 0, ISLAST=1, ISLASTEMPTY=1).
        assert_eq!(decompress_brotli(&[0x06], 16)?, b"");

        // RFC 7932 uncompressed meta-block "Hello" + empty last meta-block.
        let hello = [0x40, 0x00, 0x10, b'H', b'e', b'l', b'l', b'o', 0x03];
        assert_eq!(decompress_brotli(&hello, 16)?, b"Hello");

        // Output cap enforcement stops decompression bombs.
        assert_eq!(
            decompress_brotli(&hello, 4),
            Err(CodecError::OversizedOutput)
        );

        // Empty or truncated streams fail cleanly without panicking.
        assert_eq!(decompress_brotli(&[], 16), Err(CodecError::Truncated));
        assert!(decompress_brotli(&hello[..5], 16).is_err());
        Ok(())
    }
}
