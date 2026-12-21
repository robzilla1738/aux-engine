//! Native messaging frames: a 4-byte little-endian length and then the payload.
//!
//! A length above [`MAX_NATIVE_MESSAGE_BYTES`] is rejected before the payload
//! is allocated. The payload is otherwise raw bytes.

use std::fmt;
use std::io::{Read, Write};

/// Largest native-messaging payload from a native host, in bytes (1 MiB).
///
/// Spec: Chrome Extensions "Native messaging protocol"
/// (<https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging>).
pub const MAX_NATIVE_MESSAGE_BYTES: usize = 1024 * 1024;

/// Largest message the browser may send to a native host, in bytes.
///
/// The Chrome native messaging host protocol allows up to 4 GB browser-to-host;
/// this codec keeps the declared 32-bit frame limit explicit.
pub const MAX_BROWSER_TO_HOST_MESSAGE_BYTES: usize = 4_294_967_295;

/// A frame was too large, incomplete, or followed by extra bytes.
#[derive(Debug)]
pub enum NativeMessageError {
    /// The declared length is above [`MAX_NATIVE_MESSAGE_BYTES`].
    TooLarge,
    /// The buffer ended before the declared payload.
    Truncated,
    /// Bytes remain after one complete frame.
    TrailingBytes,
    /// A JSON message payload is not UTF-8.
    InvalidUtf8,
    /// The underlying reader or writer failed.
    Io(std::io::Error),
}

impl fmt::Display for NativeMessageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => formatter.write_str("native message exceeds 1 MiB"),
            Self::Truncated => formatter.write_str("native message is truncated"),
            Self::TrailingBytes => formatter.write_str("native message has trailing bytes"),
            Self::InvalidUtf8 => formatter.write_str("native message is not UTF-8 JSON"),
            Self::Io(err) => write!(formatter, "native message I/O error: {err}"),
        }
    }
}

impl std::error::Error for NativeMessageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::TooLarge | Self::Truncated | Self::TrailingBytes | Self::InvalidUtf8 => None,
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

/// Encodes a UTF-8 JSON message (the native-messaging payload) as one
/// browser-to-host frame. The JSON syntax itself is validated by the host; this
/// codec enforces the 32-bit length limit and UTF-8.
///
/// Spec: Chrome Extensions "Native messaging protocol".
///
/// # Errors
/// Returns [`NativeMessageError::TooLarge`] when the payload exceeds the 32-bit
/// frame limit, or [`NativeMessageError::Truncated`] is never returned here.
pub fn encode_json_message(json: &str) -> Result<Vec<u8>, NativeMessageError> {
    if json.len() > MAX_BROWSER_TO_HOST_MESSAGE_BYTES {
        return Err(NativeMessageError::TooLarge);
    }
    let len = u32::try_from(json.len()).map_err(|_| NativeMessageError::TooLarge)?;
    let capacity = 4_usize
        .checked_add(json.len())
        .ok_or(NativeMessageError::TooLarge)?;
    let mut out = Vec::with_capacity(capacity);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(json.as_bytes());
    Ok(out)
}

/// Decodes one exact native-messaging JSON frame to a UTF-8 string.
///
/// Spec: Chrome Extensions "Native messaging protocol". Host-to-browser frames
/// are capped at 1 MiB.
///
/// # Errors
/// Returns [`NativeMessageError::TooLarge`], [`NativeMessageError::Truncated`],
/// [`NativeMessageError::TrailingBytes`], or [`NativeMessageError::InvalidUtf8`].
pub fn decode_json_message(bytes: &[u8]) -> Result<String, NativeMessageError> {
    let payload = decode_frame(bytes)?;
    let text = std::str::from_utf8(payload).map_err(|_| NativeMessageError::InvalidUtf8)?;
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{
        MAX_NATIVE_MESSAGE_BYTES, NativeMessageError, decode_frame, decode_json_message,
        encode_json_message, read_frame, write_frame,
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
    fn json_messages_validate_utf8_and_round_trip() -> Result<(), NativeMessageError> {
        let frame = encode_json_message("{\"type\":\"ping\",\"n\":1}")?;
        assert_eq!(decode_json_message(&frame)?, "{\"type\":\"ping\",\"n\":1}");
        let mut bad = 4_u32.to_le_bytes().to_vec();
        bad.extend_from_slice(&[0xff, 0xfe, 0xfd, 0xfc]);
        assert!(matches!(
            decode_json_message(&bad),
            Err(NativeMessageError::InvalidUtf8)
        ));
        // Browser-to-host frames can exceed the 1 MiB host-to-browser cap.
        let large = format!("\"{}\"", "a".repeat(MAX_NATIVE_MESSAGE_BYTES + 8));
        let frame = encode_json_message(&large)?;
        assert!(frame.len() > MAX_NATIVE_MESSAGE_BYTES);
        assert!(decode_json_message(&frame).is_err());
        Ok(())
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
