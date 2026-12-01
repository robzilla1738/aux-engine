//! Native messaging frames: a 4-byte little-endian length and then the payload.
//!
//! A length above [`MAX_NATIVE_MESSAGE_BYTES`] is rejected before the payload
//! is allocated. The payload is otherwise raw bytes.

use std::fmt;
use std::io::{Read, Write};

/// Largest native-messaging payload, in bytes.
pub const MAX_NATIVE_MESSAGE_BYTES: usize = 1024 * 1024;

/// A frame was too large, incomplete, or followed by extra bytes.
#[derive(Debug)]
pub enum NativeMessageError {
    /// The declared length is above [`MAX_NATIVE_MESSAGE_BYTES`].
    TooLarge,
    /// The buffer ended before the declared payload.
    Truncated,
    /// Bytes remain after one complete frame.
    TrailingBytes,
    /// The underlying reader or writer failed.
    Io(std::io::Error),
}

impl fmt::Display for NativeMessageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => formatter.write_str("native message exceeds 1 MiB"),
            Self::Truncated => formatter.write_str("native message is truncated"),
            Self::TrailingBytes => formatter.write_str("native message has trailing bytes"),
            Self::Io(err) => write!(formatter, "native message I/O error: {err}"),
        }
    }
}

impl std::error::Error for NativeMessageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::TooLarge | Self::Truncated | Self::TrailingBytes => None,
        }
    }
}

impl From<std::io::Error> for NativeMessageError {
    fn from(err: std::io::Error) -> Self {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            Self::Truncated
        } else {
            Self::Io(err)
        }
    }
}

/// Writes one frame.
///
/// # Errors
/// Returns [`NativeMessageError::TooLarge`] when `payload` exceeds
/// [`MAX_NATIVE_MESSAGE_BYTES`], or [`NativeMessageError::Io`] on write failure.
pub fn write_frame(out: &mut impl Write, payload: &[u8]) -> Result<(), NativeMessageError> {
    if payload.len() > MAX_NATIVE_MESSAGE_BYTES {
        return Err(NativeMessageError::TooLarge);
    }
    let len = u32::try_from(payload.len()).map_err(|_| NativeMessageError::TooLarge)?;
    out.write_all(&len.to_le_bytes())?;
    out.write_all(payload)?;
    Ok(())
}

/// Reads one frame. A huge length is rejected before the payload allocation.
///
/// # Errors
/// Returns [`NativeMessageError::TooLarge`], [`NativeMessageError::Truncated`],
/// or [`NativeMessageError::Io`].
pub fn read_frame(input: &mut impl Read) -> Result<Vec<u8>, NativeMessageError> {
    let mut header = [0_u8; 4];
    input.read_exact(&mut header)?;
    let len =
        usize::try_from(u32::from_le_bytes(header)).map_err(|_| NativeMessageError::TooLarge)?;
    if len > MAX_NATIVE_MESSAGE_BYTES {
        return Err(NativeMessageError::TooLarge);
    }
    let mut payload = vec![0_u8; len];
    input.read_exact(&mut payload)?;
    Ok(payload)
}

/// Decodes a buffer that must contain exactly one frame.
///
/// # Errors
/// Returns [`NativeMessageError::TooLarge`], [`NativeMessageError::Truncated`],
/// or [`NativeMessageError::TrailingBytes`].
pub fn decode_frame(bytes: &[u8]) -> Result<&[u8], NativeMessageError> {
    let header = bytes.get(..4).ok_or(NativeMessageError::Truncated)?;
    let mut header_bytes = [0_u8; 4];
    header_bytes.copy_from_slice(header);
    let len = usize::try_from(u32::from_le_bytes(header_bytes))
        .map_err(|_| NativeMessageError::TooLarge)?;
    if len > MAX_NATIVE_MESSAGE_BYTES {
        return Err(NativeMessageError::TooLarge);
    }
    let end = 4_usize
        .checked_add(len)
        .ok_or(NativeMessageError::TooLarge)?;
    if end > bytes.len() {
        return Err(NativeMessageError::Truncated);
    }
    if end != bytes.len() {
        return Err(NativeMessageError::TrailingBytes);
    }
    bytes.get(4..end).ok_or(NativeMessageError::Truncated)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{
        MAX_NATIVE_MESSAGE_BYTES, NativeMessageError, decode_frame, read_frame, write_frame,
    };

    #[test]
    fn frames_round_trip_including_two_in_a_row() -> Result<(), NativeMessageError> {
        let mut buffer = Vec::new();
        write_frame(&mut buffer, b"")?;
        write_frame(&mut buffer, &[0, 255, 10, b'"', b'\\'])?;
        write_frame(&mut buffer, b"second")?;
        let mut cursor = Cursor::new(buffer.as_slice());
        assert_eq!(read_frame(&mut cursor)?, b"");
        assert_eq!(read_frame(&mut cursor)?, &[0, 255, 10, b'"', b'\\']);
        assert_eq!(read_frame(&mut cursor)?, b"second");
        assert!(matches!(
            decode_frame(&buffer),
            Err(NativeMessageError::TrailingBytes)
        ));
        let mut one = Vec::new();
        write_frame(&mut one, &[0, 255, 10, b'"', b'\\'])?;
        assert_eq!(decode_frame(&one)?, &[0, 255, 10, b'"', b'\\']);
        Ok(())
    }

    #[test]
    fn huge_lengths_are_rejected_before_allocation() {
        let mut huge = Cursor::new(u32::MAX.to_le_bytes());
        assert!(matches!(
            read_frame(&mut huge),
            Err(NativeMessageError::TooLarge)
        ));
        let over =
            u32::try_from(MAX_NATIVE_MESSAGE_BYTES).map_or(u32::MAX, |len| len.saturating_add(1));
        let mut over_cursor = Cursor::new(over.to_le_bytes());
        assert!(matches!(
            read_frame(&mut over_cursor),
            Err(NativeMessageError::TooLarge)
        ));
        assert!(matches!(
            decode_frame(&u32::MAX.to_le_bytes()),
            Err(NativeMessageError::TooLarge)
        ));
    }

    #[test]
    fn truncated_frames_fail() {
        assert!(matches!(
            read_frame(&mut Cursor::new([1_u8, 2, 3].as_slice())),
            Err(NativeMessageError::Truncated)
        ));
        let mut short = Vec::new();
        short.extend_from_slice(&5_u32.to_le_bytes());
        short.extend_from_slice(&[1, 2]);
        assert!(matches!(
            read_frame(&mut Cursor::new(short.as_slice())),
            Err(NativeMessageError::Truncated)
        ));
        assert!(matches!(
            decode_frame(&short),
            Err(NativeMessageError::Truncated)
        ));
    }
}
