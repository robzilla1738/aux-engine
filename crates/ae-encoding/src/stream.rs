//! Panic-free streaming `TextDecoder` and `TextEncoder` implementations.
//!
//! The API mirrors the state machines and error behavior of the WHATWG Encoding
//! JavaScript interfaces while using owned Rust types instead of ECMAScript exceptions.
//!
//! Spec: WHATWG Encoding §7.1–§7.4.

use std::error::Error;
use std::fmt;

use encoding_rs::{CoderResult, DecoderResult, Encoding, REPLACEMENT, UTF_8, UTF_16BE, UTF_16LE};

/// Options accepted by [`TextDecoder::new`].
///
/// Spec: WHATWG Encoding §7.2 (`TextDecoderOptions`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextDecoderOptions {
    /// Treat malformed input as a fatal error instead of replacing it with U+FFFD.
    pub fatal: bool,
    /// Retain a leading U+FEFF in decoded output instead of treating it as a BOM.
    pub ignore_bom: bool,
}

/// Options accepted by [`TextDecoder::decode`].
///
/// Spec: WHATWG Encoding §7.2 (`TextDecodeOptions`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextDecodeOptions {
    /// Preserve decoder state because more input will follow.
    pub stream: bool,
}

/// Errors produced by [`TextDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// The supplied label is unknown or names the forbidden `replacement` encoding.
    ///
    /// This corresponds to the ECMAScript `RangeError` constructor failure.
    UnknownOrReplacementLabel,
    /// A malformed byte sequence was encountered while `fatal` was true.
    ///
    /// This corresponds to the ECMAScript `TypeError` method failure. The decoder
    /// is reset by [`TextDecoder::decode`] before the error is returned.
    MalformedSequence {
        /// Length of the malformed byte sequence reported by the underlying decoder.
        malformed_len: u8,
        /// Number of bytes consumed after the malformed sequence.
        consumed_after: u8,
    },
    /// The streaming decoder could not make progress despite a large output window.
    ///
    /// This is defensive: `encoding_rs` guarantees progress for the 4096-byte window
    /// used here. The invariant is represented as an error rather than a panic.
    DecoderProgressInvariant,
    /// The decoder emitted bytes violating its own UTF-8 output invariant.
    ///
    /// This is defensive and cannot be triggered by conforming `encoding_rs` input.
    InvalidUtf8Output,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOrReplacementLabel => {
                f.write_str("unknown encoding label or forbidden replacement encoding")
            }
            Self::MalformedSequence {
                malformed_len,
                consumed_after,
            } => write!(
                f,
                "malformed byte sequence (length {malformed_len}, consumed after {consumed_after})"
            ),
            Self::DecoderProgressInvariant => f.write_str("decoder failed to make progress"),
            Self::InvalidUtf8Output => f.write_str("decoder emitted invalid UTF-8"),
        }
    }
}

impl Error for DecodeError {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DecoderFlags(u8);

impl DecoderFlags {
    const FATAL: u8 = 1;
    const IGNORE_BOM: u8 = 1 << 1;
    const BOM_SEEN: u8 = 1 << 2;
    const DO_NOT_FLUSH: u8 = 1 << 3;

    const fn contains(self, bit: u8) -> bool {
        self.0 & bit != 0
    }

    fn set(&mut self, bit: u8, enabled: bool) {
        if enabled {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
}

/// Streaming, spec-faithful WHATWG `TextDecoder` state machine.
///
/// A non-streaming decode resets the object before decoding. A fatal malformed sequence
/// resets it before returning an error, so a later invocation never resumes inside the
/// malformed sequence.
///
/// Spec: WHATWG Encoding §7.2 (`TextDecoder`).
#[derive(Debug)]
pub struct TextDecoder {
    encoding: &'static Encoding,
    decoder: encoding_rs::Decoder,
    flags: DecoderFlags,
}

impl TextDecoder {
    /// Constructs a decoder from a WHATWG label.
    ///
    /// Spec: WHATWG Encoding §7.2 (`new TextDecoder(label, options)`).
    ///
    /// # Errors
    /// Returns [`DecodeError::UnknownOrReplacementLabel`] when the label is unknown or
    /// resolves to the `replacement` encoding.
    pub fn new(label: &str, options: TextDecoderOptions) -> Result<Self, DecodeError> {
        let encoding = Encoding::for_label_no_replacement(label.as_bytes())
            .filter(|encoding| *encoding != REPLACEMENT)
            .ok_or(DecodeError::UnknownOrReplacementLabel)?;
        Self::from_encoding(encoding, options)
    }

    /// Constructs a decoder directly from a canonical encoding.
    ///
    /// `replacement` is rejected because the API constructor rejects labels for it.
    ///
    /// Spec: WHATWG Encoding §7.2 (`new TextDecoder(label, options)`).
    ///
    /// # Errors
    /// Returns [`DecodeError::UnknownOrReplacementLabel`] for the `replacement` encoding.
    pub fn from_encoding(
        encoding: &'static Encoding,
        options: TextDecoderOptions,
    ) -> Result<Self, DecodeError> {
        if encoding == REPLACEMENT {
            return Err(DecodeError::UnknownOrReplacementLabel);
        }
        Ok(Self {
            encoding,
            decoder: encoding.new_decoder_without_bom_handling(),
            flags: {
                let mut flags = DecoderFlags::default();
                flags.set(DecoderFlags::FATAL, options.fatal);
                flags.set(DecoderFlags::IGNORE_BOM, options.ignore_bom);
                flags
            },
        })
    }

    /// Returns the lowercased canonical encoding name exposed by `TextDecoderCommon.encoding`.
    ///
    /// Spec: WHATWG Encoding §7.1 (`encoding` getter).
    #[must_use]
    pub fn encoding_name(&self) -> String {
        self.encoding.name().to_ascii_lowercase()
    }

    /// Returns the canonical encoding object.
    #[must_use]
    pub const fn encoding(&self) -> &'static Encoding {
        self.encoding
    }

    /// Returns whether malformed input is fatal.
    ///
    /// Spec: WHATWG Encoding §7.1 (`fatal` getter).
    #[must_use]
    pub const fn fatal(&self) -> bool {
        self.flags.contains(DecoderFlags::FATAL)
    }

    /// Returns whether a leading U+FEFF is retained.
    ///
    /// Spec: WHATWG Encoding §7.1 (`ignoreBOM` getter).
    #[must_use]
    pub const fn ignore_bom(&self) -> bool {
        self.flags.contains(DecoderFlags::IGNORE_BOM)
    }

    /// Decodes one input chunk, optionally preserving state for subsequent chunks.
    ///
    /// This implementation never panics on untrusted bytes. Output is produced through
    /// a fixed 4096-byte window so allocation size is proportional to actual output
    /// rather than a potentially overflow-prone worst-case input calculation.
    ///
    /// Spec: WHATWG Encoding §7.2 (`decode(input, options)` method steps).
    ///
    /// # Errors
    /// Returns [`DecodeError::MalformedSequence`] in fatal mode when malformed input is
    /// encountered. Returns a defensive invariant error if the underlying decoder cannot
    /// progress or violates its UTF-8 output guarantee.
    pub fn decode(
        &mut self,
        input: &[u8],
        options: TextDecodeOptions,
    ) -> Result<String, DecodeError> {
        if !self.flags.contains(DecoderFlags::DO_NOT_FLUSH) {
            self.reset_state();
        }
        self.flags.set(DecoderFlags::DO_NOT_FLUSH, options.stream);

        match self.decode_current(input, !options.stream) {
            Ok(mut decoded) => {
                self.filter_initial_bom(&mut decoded);
                Ok(decoded)
            }
            Err(error) => {
                if matches!(error, DecodeError::MalformedSequence { .. }) {
                    self.flags.set(DecoderFlags::DO_NOT_FLUSH, false);
                }
                Err(error)
            }
        }
    }

    /// Decodes all remaining input and flushes the stream.
    ///
    /// Spec: WHATWG Encoding §7.2 (final invocation of `decode()` without `stream`).
    ///
    /// # Errors
    /// See [`TextDecoder::decode`].
    pub fn finish(&mut self) -> Result<String, DecodeError> {
        self.decode(&[], TextDecodeOptions { stream: false })
    }

    fn reset_state(&mut self) {
        self.decoder = self.encoding.new_decoder_without_bom_handling();
        self.flags.set(DecoderFlags::BOM_SEEN, false);
    }

    fn filter_initial_bom(&mut self, decoded: &mut String) {
        if self.flags.contains(DecoderFlags::BOM_SEEN) || decoded.is_empty() {
            return;
        }
        self.flags.set(DecoderFlags::BOM_SEEN, true);
        if !self.flags.contains(DecoderFlags::IGNORE_BOM)
            && matches!(self.encoding, enc if enc == UTF_8 || enc == UTF_16BE || enc == UTF_16LE)
            && decoded.starts_with('\u{FEFF}')
        {
            // `BOM` is exactly one scalar value and therefore one `char` in Rust.
            let bom_len = '\u{FEFF}'.len_utf8();
            drop(decoded.drain(..bom_len));
        }
    }

    fn decode_current(&mut self, input: &[u8], last: bool) -> Result<String, DecodeError> {
        if self.flags.contains(DecoderFlags::FATAL) {
            decode_without_replacement(&mut self.decoder, input, last)
        } else {
            decode_with_replacement(&mut self.decoder, input, last)
        }
    }
}

fn decode_with_replacement(
    decoder: &mut encoding_rs::Decoder,
    input: &[u8],
    last: bool,
) -> Result<String, DecodeError> {
    const WINDOW: usize = 4096;

    let mut output = Vec::new();
    let mut input_offset = 0usize;
    let mut buffer = [0u8; WINDOW];

    loop {
        let src = input.get(input_offset..).unwrap_or(&[]);
        let (result, read, written, _) = decoder.decode_to_utf8(src, &mut buffer, last);
        output.extend_from_slice(buffer.get(..written).unwrap_or(&[]));
        input_offset = input_offset.saturating_add(read);

        match result {
            CoderResult::InputEmpty => break,
            CoderResult::OutputFull => {
                if read == 0 && written == 0 {
                    return Err(DecodeError::DecoderProgressInvariant);
                }
            }
        }
    }

    String::from_utf8(output).map_err(|_| DecodeError::InvalidUtf8Output)
}

fn decode_without_replacement(
    decoder: &mut encoding_rs::Decoder,
    input: &[u8],
    last: bool,
) -> Result<String, DecodeError> {
    const WINDOW: usize = 4096;

    let mut output = Vec::new();
    let mut input_offset = 0usize;
    let mut buffer = [0u8; WINDOW];

    loop {
        let src = input.get(input_offset..).unwrap_or(&[]);
        let (result, read, written) =
            decoder.decode_to_utf8_without_replacement(src, &mut buffer, last);
        output.extend_from_slice(buffer.get(..written).unwrap_or(&[]));
        input_offset = input_offset.saturating_add(read);

        match result {
            DecoderResult::InputEmpty => break,
            DecoderResult::OutputFull => {
                if read == 0 && written == 0 {
                    return Err(DecodeError::DecoderProgressInvariant);
                }
            }
            DecoderResult::Malformed(malformed_len, consumed_after) => {
                return Err(DecodeError::MalformedSequence {
                    malformed_len,
                    consumed_after,
                });
            }
        }
    }

    String::from_utf8(output).map_err(|_| DecodeError::InvalidUtf8Output)
}

/// UTF-8-only WHATWG `TextEncoder`.
///
/// Rust `&str` is already guaranteed to contain Unicode scalar values, so the
/// spec's surrogate-free precondition is enforced by the type system.
///
/// Spec: WHATWG Encoding §7.4 (`TextEncoder`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TextEncoder;

impl TextEncoder {
    /// Creates a UTF-8 encoder.
    ///
    /// Spec: WHATWG Encoding §7.4 (`new TextEncoder()`).
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Returns `"utf-8"`.
    ///
    /// Spec: WHATWG Encoding §7.3 (`encoding` getter).
    #[must_use]
    pub const fn encoding_name(&self) -> &'static str {
        "utf-8"
    }

    /// Encodes a complete string as UTF-8.
    ///
    /// Spec: WHATWG Encoding §7.4 (`encode(input)`).
    #[must_use]
    pub fn encode(&self, input: &str) -> Vec<u8> {
        input.as_bytes().to_vec()
    }

    /// Encodes into an existing destination buffer without splitting a scalar value.
    ///
    /// Spec: WHATWG Encoding §7.4 (`encodeInto(source, destination)`).
    #[must_use]
    pub fn encode_into(&self, source: &str, destination: &mut [u8]) -> EncodeIntoResult {
        let mut read_units = 0usize;
        let mut written = 0usize;

        for ch in source.chars() {
            let encoded_len = ch.len_utf8();
            if destination.len().saturating_sub(written) < encoded_len {
                break;
            }
            let mut encoded = [0u8; 4];
            let encoded_bytes = ch.encode_utf8(&mut encoded).as_bytes();
            if let Some(dst) = destination.get_mut(written..written.saturating_add(encoded_len)) {
                dst.copy_from_slice(encoded_bytes);
            }
            written = written.saturating_add(encoded_len);
            read_units = read_units.saturating_add(ch.len_utf16());
        }

        EncodeIntoResult {
            read: read_units,
            written,
        }
    }
}

/// Result of [`TextEncoder::encode_into`].
///
/// Spec: WHATWG Encoding §7.4 (`TextEncoderEncodeIntoResult`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EncodeIntoResult {
    /// Number of UTF-16 code units converted from the source.
    pub read: usize,
    /// Number of UTF-8 bytes written to the destination.
    pub written: usize,
}

#[cfg(test)]
mod tests {
    use encoding_rs::{SHIFT_JIS, UTF_16LE};

    use super::*;

    #[test]
    fn resolves_labels_and_rejects_replacement_for_api() {
        assert!(TextDecoder::new("  UTF-8\t", TextDecoderOptions::default()).is_ok());
        assert!(TextDecoder::new("unicode11utf8", TextDecoderOptions::default()).is_ok());
        assert_eq!(
            TextDecoder::new("utf-7", TextDecoderOptions::default()).err(),
            Some(DecodeError::UnknownOrReplacementLabel)
        );
        assert_eq!(
            TextDecoder::new("replacement", TextDecoderOptions::default()).err(),
            Some(DecodeError::UnknownOrReplacementLabel)
        );
    }

    #[test]
    fn streaming_utf8_preserves_incomplete_sequences() -> Result<(), DecodeError> {
        let mut decoder = TextDecoder::new("utf-8", TextDecoderOptions::default())?;
        let first = decoder.decode(&[0xF0, 0x9F], TextDecodeOptions { stream: true })?;
        assert_eq!(first, "");
        let second = decoder.decode(&[0x92, 0xA9], TextDecodeOptions { stream: true })?;
        assert_eq!(second, "💩");
        assert_eq!(decoder.finish()?, "");
        Ok(())
    }

    #[test]
    fn strips_or_retains_initial_bom_according_to_ignore_bom() -> Result<(), DecodeError> {
        let bytes = [0xEF, 0xBB, 0xBF, b'a'];
        let mut normal = TextDecoder::new("utf-8", TextDecoderOptions::default())?;
        assert_eq!(normal.decode(&bytes, TextDecodeOptions::default())?, "a");

        let mut ignore = TextDecoder::new(
            "utf-8",
            TextDecoderOptions {
                fatal: false,
                ignore_bom: true,
            },
        )?;
        assert_eq!(
            ignore.decode(&bytes, TextDecodeOptions::default())?,
            "\u{FEFF}a"
        );
        Ok(())
    }

    #[test]
    fn split_utf16_bom_is_still_one_initial_scalar() -> Result<(), DecodeError> {
        let mut decoder = TextDecoder::from_encoding(UTF_16LE, TextDecoderOptions::default())?;
        assert_eq!(
            decoder.decode(&[0xFF], TextDecodeOptions { stream: true })?,
            ""
        );
        assert_eq!(
            decoder.decode(&[0xFE, b'a', 0], TextDecodeOptions { stream: true })?,
            "a"
        );
        assert_eq!(decoder.finish()?, "");
        Ok(())
    }

    #[test]
    fn malformed_sequences_are_replaced_or_fatal() -> Result<(), DecodeError> {
        let mut replacement = TextDecoder::new("utf-8", TextDecoderOptions::default())?;
        assert_eq!(
            replacement.decode(&[b'a', 0xC0, b'b'], TextDecodeOptions::default())?,
            "a\u{FFFD}b"
        );

        let mut fatal = TextDecoder::new(
            "utf-8",
            TextDecoderOptions {
                fatal: true,
                ignore_bom: false,
            },
        )?;
        assert!(matches!(
            fatal.decode(&[0xC0], TextDecodeOptions::default()),
            Err(DecodeError::MalformedSequence { .. })
        ));
        // Fatal errors reset the state machine; valid input is decoded cleanly afterward.
        assert_eq!(fatal.decode(b"ok", TextDecodeOptions::default())?, "ok");
        Ok(())
    }

    #[test]
    fn decodes_legacy_multibyte_encodings_incrementally() -> Result<(), DecodeError> {
        let mut decoder = TextDecoder::from_encoding(SHIFT_JIS, TextDecoderOptions::default())?;
        assert_eq!(
            decoder.decode(&[0x83], TextDecodeOptions { stream: true })?,
            ""
        );
        assert_eq!(
            decoder.decode(&[0x65], TextDecodeOptions { stream: true })?,
            "テ"
        );
        assert_eq!(decoder.finish()?, "");
        Ok(())
    }

    #[test]
    fn encoder_encodes_utf8_and_counts_utf16_units() {
        let encoder = TextEncoder::new();
        assert_eq!(encoder.encoding_name(), "utf-8");
        assert_eq!(encoder.encode("a💩"), vec![b'a', 0xF0, 0x9F, 0x92, 0xA9]);

        let mut destination = [0u8; 5];
        let result = encoder.encode_into("a💩z", &mut destination);
        assert_eq!(
            result,
            EncodeIntoResult {
                read: 3,
                written: 5
            }
        );
        assert_eq!(&destination, b"a\xF0\x9F\x92\xA9");

        let mut tiny = [0u8; 3];
        let partial = encoder.encode_into("a💩", &mut tiny);
        assert_eq!(
            partial,
            EncodeIntoResult {
                read: 1,
                written: 1
            }
        );
        assert_eq!(&tiny[..1], b"a");
    }
}
