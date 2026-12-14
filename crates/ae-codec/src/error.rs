//! Failures from image decoding and zlib inflation. These are values, not panics.

use std::fmt;

/// An image or zlib input that cannot be decoded safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecError {
    /// The input ended before a header, chunk, block, or checksum was complete.
    Truncated,
    /// A PNG chunk or ICC profile declared more bytes than the size limit.
    OversizedChunk,
    /// The image would expand past [`crate::MAX_IMAGE_BYTES`].
    OversizedImage,
    /// Inflation would write more than the caller-supplied output cap.
    OversizedOutput,
    /// A PNG chunk CRC or zlib Adler-32 did not match.
    BadChecksum,
    /// The file uses a feature this decoder does not implement.
    Unsupported(&'static str),
    /// The bytes are internally inconsistent.
    Invalid(&'static str),
    /// No supported container signature matched the input.
    UnknownFormat,
    /// The container was recognized, but its decoder rejected the bytes.
    Malformed(&'static str),
}

impl fmt::Display for CodecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => formatter.write_str("truncated image or zlib input"),
            Self::OversizedChunk => formatter.write_str("image chunk exceeds the size limit"),
            Self::OversizedImage => formatter.write_str("decoded image exceeds the size limit"),
            Self::OversizedOutput => formatter.write_str("zlib output exceeds the size limit"),
            Self::BadChecksum => formatter.write_str("PNG or zlib checksum mismatch"),
            Self::Unsupported(reason) => {
                write!(formatter, "unsupported image feature: {reason}")
            }
            Self::Invalid(reason) => write!(formatter, "invalid image input: {reason}"),
            Self::UnknownFormat => formatter.write_str("unrecognized image format"),
            Self::Malformed(reason) => write!(formatter, "malformed image data: {reason}"),
        }
    }
}

impl std::error::Error for CodecError {}
