//! Failures from PNG decoding and zlib inflation. These are values, not panics.

use std::fmt;

/// A PNG or zlib input that cannot be decoded safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecError {
    /// The input ended before a header, chunk, block, or checksum was complete.
    Truncated,
    /// A PNG chunk declared more bytes than [`crate::MAX_CHUNK_BYTES`].
    OversizedChunk,
    /// The image would expand past [`crate::MAX_IMAGE_BYTES`].
    OversizedImage,
    /// Inflation would write more than the caller-supplied output cap.
    OversizedOutput,
    /// A PNG chunk CRC or zlib Adler-32 did not match.
    BadChecksum,
    /// The file uses a PNG or deflate feature this decoder does not implement.
    Unsupported(&'static str),
    /// The bytes are internally inconsistent.
    Invalid(&'static str),
}

impl fmt::Display for CodecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => formatter.write_str("truncated PNG or zlib input"),
            Self::OversizedChunk => formatter.write_str("PNG chunk exceeds the size limit"),
            Self::OversizedImage => formatter.write_str("PNG image exceeds the size limit"),
            Self::OversizedOutput => formatter.write_str("zlib output exceeds the size limit"),
            Self::BadChecksum => formatter.write_str("PNG or zlib checksum mismatch"),
            Self::Unsupported(reason) => {
                write!(formatter, "unsupported PNG or zlib feature: {reason}")
            }
            Self::Invalid(reason) => write!(formatter, "invalid PNG or zlib input: {reason}"),
        }
    }
}

impl std::error::Error for CodecError {}
