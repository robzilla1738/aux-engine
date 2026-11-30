//! Percent-encoding and percent-decoding per WHATWG URL Standard §1.3 and §5.

use std::fmt::Write as _;

/// Percent-encode sets defined by the WHATWG URL Standard.
///
/// Spec: WHATWG URL §1.3 (Percent-encoded bytes) and §5.1 (`application/x-www-form-urlencoded`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PercentEncodeSet {
    /// C0 control percent-encode set (U+0000..=U+001F and > U+007E).
    C0Control,
    /// Fragment percent-encode set.
    Fragment,
    /// Query percent-encode set (non-special schemes).
    Query,
    /// Special-query percent-encode set (special schemes).
    SpecialQuery,
    /// Path percent-encode set.
    Path,
    /// Userinfo percent-encode set.
    Userinfo,
    /// Component percent-encode set.
    Component,
    /// `application/x-www-form-urlencoded` percent-encode set.
    FormUrlencoded,
}

impl PercentEncodeSet {
    /// Returns `true` if `byte` must be percent-encoded under this set.
    ///
    /// Spec: WHATWG URL §1.3 & §5.1.
    #[must_use]
    pub const fn should_encode(self, byte: u8) -> bool {
        match self {
            Self::C0Control => is_c0_or_above_tilde(byte),
            Self::Fragment => {
                is_c0_or_above_tilde(byte) || matches!(byte, b' ' | b'"' | b'<' | b'>' | b'`')
            }
            Self::Query => {
                is_c0_or_above_tilde(byte) || matches!(byte, b' ' | b'"' | b'#' | b'<' | b'>')
            }
            Self::SpecialQuery => Self::Query.should_encode(byte) || byte == b'\'',
            Self::Path => {
                Self::Query.should_encode(byte) || matches!(byte, b'?' | b'^' | b'`' | b'{' | b'}')
            }
            Self::Userinfo => {
                Self::Path.should_encode(byte)
                    || matches!(
                        byte,
                        b'/' | b':' | b';' | b'=' | b'@' | b'[' | b'\\' | b']' | b'|'
                    )
            }
            Self::Component => {
                Self::Userinfo.should_encode(byte)
                    || matches!(byte, b'$' | b'%' | b'&' | b'+' | b',')
            }
            Self::FormUrlencoded => !matches!(
                byte,
                b'*' | b'-' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z'
            ),
        }
    }
}

#[inline]
const fn is_c0_or_above_tilde(byte: u8) -> bool {
    byte <= 0x1F || byte > 0x7E
}

/// Appends a single percent-encoded byte (`%XX`, uppercase hex) to `out`.
///
/// Spec: WHATWG URL §1.3 (percent-encode).
pub fn push_percent_encoded_byte(out: &mut String, byte: u8) {
    let _ = write!(out, "%{byte:02X}");
}

/// Percent-encodes raw bytes according to `set`.
///
/// Spec: WHATWG URL §1.3 (percent-encode after encoding with UTF-8).
#[must_use]
pub fn percent_encode_bytes(bytes: &[u8], set: PercentEncodeSet) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if set.should_encode(byte) {
            push_percent_encoded_byte(&mut out, byte);
        } else {
            out.push(char::from(byte));
        }
    }
    out
}

/// UTF-8 percent-encodes `input` using `set`.
///
/// Spec: WHATWG URL §1.3 (UTF-8 percent-encode).
#[must_use]
pub fn utf8_percent_encode(input: &str, set: PercentEncodeSet) -> String {
    percent_encode_bytes(input.as_bytes(), set)
}

/// UTF-8 percent-encodes a single scalar value and appends to `out`.
///
/// Spec: WHATWG URL §1.3 (UTF-8 percent-encode a scalar value).
pub fn push_utf8_percent_encoded_char(out: &mut String, ch: char, set: PercentEncodeSet) {
    let mut buf = [0u8; 4];
    for &byte in ch.encode_utf8(&mut buf).as_bytes() {
        if set.should_encode(byte) {
            push_percent_encoded_byte(out, byte);
        } else {
            out.push(char::from(byte));
        }
    }
}

/// Percent-encodes bytes using `application/x-www-form-urlencoded` rules (spaces as `+`).
///
/// Spec: WHATWG URL §5.1 (`application/x-www-form-urlencoded` byte serializer).
#[must_use]
pub fn form_urlencoded_encode_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte == b' ' {
            out.push('+');
        } else if PercentEncodeSet::FormUrlencoded.should_encode(byte) {
            push_percent_encoded_byte(&mut out, byte);
        } else {
            out.push(char::from(byte));
        }
    }
    out
}

/// Percent-decodes a byte slice according to WHATWG URL §1.3.
///
/// Invalid `%` sequences are copied verbatim.
///
/// Spec: WHATWG URL §1.3 (percent-decode).
#[must_use]
pub fn percent_decode_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && i + 2 < input.len()
            && let (Some(hi), Some(lo)) = (hex_value(input[i + 1]), hex_value(input[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// Percent-decodes `input` as UTF-8, substituting U+FFFD for invalid UTF-8 sequences.
///
/// Spec: WHATWG URL §1.3 (string percent-decode).
#[must_use]
pub fn percent_decode_str(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(input.as_bytes())).into_owned()
}

/// Returns `true` if `bytes` begins with `%` followed by two ASCII hex digits.
#[must_use]
pub fn starts_with_two_ascii_hex(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0].is_ascii_hexdigit() && bytes[1].is_ascii_hexdigit()
}

#[inline]
pub(crate) const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
