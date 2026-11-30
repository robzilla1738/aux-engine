//! WHATWG encoding label resolution and legacy encode/decode hooks.
//!
//! Spec: WHATWG Encoding §4.2 (Names and labels), §4.3 (Output encodings), and
//! §6.1 (Legacy hooks for standards).

use std::borrow::Cow;

use encoding_rs::{Encoding, REPLACEMENT, UTF_8, UTF_16BE, UTF_16LE};

/// Resolves a WHATWG encoding label to its canonical encoding.
///
/// Labels are leading/trailing-ASCII-whitespace trimmed and matched ASCII
/// case-insensitively. Unknown labels and prohibited non-WHATWG encodings return `None`.
///
/// Spec: WHATWG Encoding §4.2 (`get an encoding`).
#[must_use]
pub fn encoding_for_label(label: &str) -> Option<&'static Encoding> {
    Encoding::for_label(label.as_bytes())
}

/// Resolves an encoding label represented as bytes.
///
/// This is useful for HTML's byte-oriented prescan algorithm. Non-ASCII bytes cannot
/// form a valid WHATWG label and therefore resolve to `None`.
///
/// Spec: WHATWG Encoding §4.2 (`get an encoding`).
#[must_use]
pub fn encoding_for_label_bytes(label: &[u8]) -> Option<&'static Encoding> {
    Encoding::for_label(label)
}

/// Returns the output encoding used by URL parsing and HTML form submission.
///
/// `replacement`, UTF-16BE, and UTF-16LE are never valid output encodings and are
/// normalized to UTF-8.
///
/// Spec: WHATWG Encoding §4.3 (`get an output encoding`).
#[must_use]
pub fn output_encoding(encoding: &'static Encoding) -> &'static Encoding {
    if encoding == REPLACEMENT || encoding == UTF_16BE || encoding == UTF_16LE {
        UTF_8
    } else {
        encoding
    }
}

/// Sniffs a byte-order mark without consuming input.
///
/// The rows are evaluated in exactly this order: UTF-8, UTF-16BE, UTF-16LE.
///
/// Spec: WHATWG Encoding §6.1 (`BOM sniff`).
#[must_use]
pub fn bom_sniff(bytes: &[u8]) -> Option<&'static Encoding> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Some(UTF_8)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        Some(UTF_16BE)
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        Some(UTF_16LE)
    } else {
        None
    }
}

/// Result of the legacy BOM-sniffing decode hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyDecodeOutput {
    /// Decoded Unicode scalar-value string with malformed input replaced by U+FFFD.
    pub text: String,
    /// The encoding actually used after BOM sniffing.
    pub encoding: &'static Encoding,
    /// Whether one or more malformed sequences were replaced.
    pub had_errors: bool,
}

/// Decodes bytes using the legacy WHATWG hook: a BOM overrides `fallback` and is removed.
///
/// Spec: WHATWG Encoding §6.1 (`decode`).
#[must_use]
pub fn decode_with_bom_sniffing(bytes: &[u8], fallback: &'static Encoding) -> LegacyDecodeOutput {
    let (text, encoding, had_errors) = fallback.decode(bytes);
    LegacyDecodeOutput {
        text: text.into_owned(),
        encoding,
        had_errors,
    }
}

/// Decodes UTF-8 after removing a leading BOM, replacing malformed sequences.
///
/// Spec: WHATWG Encoding §6 (`UTF-8 decode`).
#[must_use]
pub fn utf8_decode(bytes: &[u8]) -> String {
    let (text, _, _) = UTF_8.decode(bytes);
    text.into_owned()
}

/// Decodes UTF-8 without BOM handling, replacing malformed sequences.
///
/// Spec: WHATWG Encoding §6 (`UTF-8 decode without BOM`).
#[must_use]
pub fn utf8_decode_without_bom(bytes: &[u8]) -> String {
    let (text, _) = UTF_8.decode_without_bom_handling(bytes);
    text.into_owned()
}

/// Decodes UTF-8 without BOM handling and fails on the first malformed sequence.
///
/// Spec: WHATWG Encoding §6 (`UTF-8 decode without BOM or fail`).
#[must_use]
pub fn utf8_decode_without_bom_or_fail(bytes: &[u8]) -> Option<String> {
    UTF_8
        .decode_without_bom_handling_and_without_replacement(bytes)
        .map(Cow::into_owned)
}

/// Encodes scalar values using an output encoding and the legacy HTML error mode
/// (unmappable scalar values become decimal numeric character references).
///
/// Spec: WHATWG Encoding §6.1 (`encode`, including the "`html`" encoder error mode).
#[must_use]
pub fn encode_html(input: &str, encoding: &'static Encoding) -> Vec<u8> {
    let (bytes, _, _) = output_encoding(encoding).encode(input);
    bytes.into_owned()
}

/// Encodes UTF-8 scalar values.
///
/// Spec: WHATWG Encoding §6 (`UTF-8 encode`).
#[must_use]
pub fn utf8_encode(input: &str) -> Vec<u8> {
    input.as_bytes().to_vec()
}
