//! CRLF-safe HTTP field names, values, and ordered multi-map storage.
//!
//! Field-name syntax is RFC 9110 `token`; field values accept only horizontal tab,
//! visible ASCII, space, and obs-text bytes. CR, LF, NUL, and other C0 controls are
//! rejected at construction so no downstream codec can be used for request/response
//! splitting.
//!
//! Spec: RFC 9110 §5.1 (Field Names), §5.5 (Field Values), and RFC 9112 §3
//! (Message Format).

use std::error::Error;
use std::fmt;
use std::str::FromStr;

/// Validation failure for HTTP field names or values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderError {
    /// A field name was empty.
    EmptyName,
    /// A field name contained a byte outside RFC 9110 `token`.
    InvalidNameByte(u8),
    /// A field value contained CR, LF, NUL, or another forbidden control byte.
    InvalidValueByte(u8),
    /// A numeric header field did not match its grammar.
    InvalidNumericValue,
    /// Duplicate numeric fields conflicted.
    ConflictingValues,
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => f.write_str("HTTP field name is empty"),
            Self::InvalidNameByte(byte) => {
                write!(f, "invalid HTTP field-name byte 0x{byte:02X}")
            }
            Self::InvalidValueByte(byte) => {
                write!(f, "invalid HTTP field-value byte 0x{byte:02X}")
            }
            Self::InvalidNumericValue => f.write_str("invalid numeric HTTP field value"),
            Self::ConflictingValues => f.write_str("conflicting duplicate HTTP field values"),
        }
    }
}

impl Error for HeaderError {}

/// A normalized, RFC 9110-compliant HTTP field name.
///
/// Names are lowercase ASCII because field names are ASCII case-insensitive.
///
/// Spec: RFC 9110 §5.1.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HeaderName(String);

impl HeaderName {
    /// Validates and normalizes a field name.
    ///
    /// Spec: RFC 9110 §5.1 (`token = 1*tchar`).
    ///
    /// # Errors
    /// Returns [`HeaderError`] when the name is empty or contains a non-token byte.
    pub fn new(name: &str) -> Result<Self, HeaderError> {
        if name.is_empty() {
            return Err(HeaderError::EmptyName);
        }
        for byte in name.bytes() {
            if !is_tchar(byte) {
                return Err(HeaderError::InvalidNameByte(byte));
            }
        }
        Ok(Self(name.to_ascii_lowercase()))
    }

    /// Returns the normalized lowercase field name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for HeaderName {
    type Err = HeaderError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::new(input)
    }
}

impl fmt::Display for HeaderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A validated HTTP field value stored as bytes to preserve legal obs-text.
///
/// CR and LF are always rejected. Other C0 controls except HTAB are rejected even
/// though legacy implementations sometimes tolerated them; this is stricter than the
/// interoperable wire grammar and prevents response splitting without reducing any
/// standardized capability.
///
/// Spec: RFC 9110 §5.5 (`field-value`) and RFC 9112 §3.2 (Header Fields).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HeaderValue(Vec<u8>);

impl HeaderValue {
    /// Validates a byte-string field value.
    ///
    /// Leading and trailing HTTP whitespace (tab, LF, CR, space) is removed
    /// before validation, which is Fetch's `normalize potentialValue` step: a
    /// header value is a byte sequence with no leading or trailing HTTP tab or
    /// space bytes and no NUL or HTTP newline byte. Only those four bytes are
    /// stripped, so obs-text such as U+00A0 survives untouched.
    ///
    /// Spec: Fetch §2.2.2 (`normalize potentialValue` and `header value`) and
    /// RFC 9110 §5.5.
    ///
    /// # Errors
    /// Returns [`HeaderError::InvalidValueByte`] when the value contains forbidden controls.
    pub fn from_bytes(value: &[u8]) -> Result<Self, HeaderError> {
        let value = trim_http_whitespace(value);
        for &byte in value {
            if !is_field_value_byte(byte) {
                return Err(HeaderError::InvalidValueByte(byte));
            }
        }
        Ok(Self(value.to_vec()))
    }

    /// Validates a UTF-8 field value.
    ///
    /// # Errors
    /// See [`HeaderValue::from_bytes`].
    pub fn from_str_value(value: &str) -> Result<Self, HeaderError> {
        Self::from_bytes(value.as_bytes())
    }

    /// Returns the raw validated bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Returns the value as UTF-8 when possible.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    /// Returns a lossy UTF-8 view for diagnostics and typed parsing.
    #[must_use]
    pub fn as_lossy_string(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }

    /// Returns true when the value contains no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.as_str() {
            Some(value) => f.write_str(value),
            None => write!(f, "{:02X?}", self.0),
        }
    }
}

/// An ordered HTTP field multi-map preserving duplicate fields and insertion order.
///
/// This representation is intentional: many HTTP fields are list-based and their wire
/// order can matter for signatures, trailers, and diagnostic exactness. Lookup is linear
/// but bounded by strict parser header-count limits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    entries: Vec<(HeaderName, HeaderValue)>,
}

impl Headers {
    /// Creates an empty ordered field map.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Returns the number of fields, counting duplicates independently.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true if no fields are present.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Appends a field without replacing existing fields of the same name.
    pub fn append(&mut self, name: HeaderName, value: HeaderValue) {
        self.entries.push((name, value));
    }

    /// Appends a field from string inputs.
    ///
    /// # Errors
    /// Returns [`HeaderError`] if the name or value violates its grammar.
    pub fn append_str(&mut self, name: &str, value: &str) -> Result<(), HeaderError> {
        self.append(HeaderName::new(name)?, HeaderValue::from_str_value(value)?);
        Ok(())
    }

    /// Replaces all fields with `name` by one value, or appends it if absent.
    pub fn set(&mut self, name: HeaderName, value: HeaderValue) {
        self.remove(&name);
        self.entries.push((name, value));
    }

    /// Replaces or appends a field from string inputs.
    ///
    /// # Errors
    /// Returns [`HeaderError`] if the name or value violates its grammar.
    pub fn set_str(&mut self, name: &str, value: &str) -> Result<(), HeaderError> {
        self.set(HeaderName::new(name)?, HeaderValue::from_str_value(value)?);
        Ok(())
    }

    /// Removes all fields with `name`.
    pub fn remove(&mut self, name: &HeaderName) {
        self.entries.retain(|(existing, _)| existing != name);
    }

    /// Returns the first value for `name`, preserving wire order.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&HeaderValue> {
        let normalized = name.to_ascii_lowercase();
        self.entries
            .iter()
            .find(|(existing, _)| existing.as_str() == normalized)
            .map(|(_, value)| value)
    }

    /// Returns all values for `name` in wire order.
    #[must_use]
    pub fn get_all(&self, name: &str) -> Vec<&HeaderValue> {
        let normalized = name.to_ascii_lowercase();
        self.entries
            .iter()
            .filter(|(existing, _)| existing.as_str() == normalized)
            .map(|(_, value)| value)
            .collect()
    }

    /// Returns whether `name` is present.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Iterates over fields in original wire order.
    pub fn iter(&self) -> impl Iterator<Item = (&HeaderName, &HeaderValue)> {
        self.entries.iter().map(|(name, value)| (name, value))
    }

    /// Parses `Content-Length` as one non-negative decimal integer.
    ///
    /// Multiple fields and comma-separated repeated values are accepted only when every
    /// value is exactly identical, as required for valid messages. Conflicts are errors.
    ///
    /// Spec: RFC 9110 §8.6 (Content-Length).
    ///
    /// # Errors
    /// Returns [`HeaderError`] for malformed, overflowing, or conflicting values.
    pub fn content_length(&self) -> Result<Option<u64>, HeaderError> {
        let mut observed: Option<u64> = None;
        for value in self.get_all("content-length") {
            let text = value.as_str().ok_or(HeaderError::InvalidNumericValue)?;
            for item in text.split(',') {
                let trimmed = item.trim_matches(|ch| ch == ' ' || ch == '\t');
                if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(HeaderError::InvalidNumericValue);
                }
                let parsed = trimmed
                    .parse::<u64>()
                    .map_err(|_| HeaderError::InvalidNumericValue)?;
                match observed {
                    None => observed = Some(parsed),
                    Some(existing) if existing == parsed => {}
                    Some(_) => return Err(HeaderError::ConflictingValues),
                }
            }
        }
        Ok(observed)
    }

    /// Parses `Transfer-Encoding` into lowercase coding tokens in order.
    ///
    /// Parameters are represented with their coding token as raw comma-separated items;
    /// callers implementing the message grammar should reject anything other than the
    /// final `chunked` coding for HTTP/1.1 message bodies.
    ///
    /// Spec: RFC 9112 §6.1 (Transfer-Encoding).
    #[must_use]
    pub fn transfer_codings(&self) -> Vec<String> {
        comma_tokens(self.get_all("transfer-encoding").as_slice())
    }

    /// Parses `Connection` into lowercase connection tokens.
    ///
    /// Spec: RFC 9110 §7.6.1 (Connection).
    #[must_use]
    pub fn connection_tokens(&self) -> Vec<String> {
        comma_tokens(self.get_all("connection").as_slice())
    }

    /// Returns whether a case-insensitive token appears in the named list-based field.
    ///
    /// Spec: RFC 9110 §5.6.1.1 (List Rule) and §7.6.1.
    #[must_use]
    pub fn contains_token(&self, name: &str, wanted: &str) -> bool {
        comma_tokens(self.get_all(name).as_slice())
            .iter()
            .any(|token| token.eq_ignore_ascii_case(wanted))
    }

    /// Serializes fields in wire order, one CRLF-terminated line per field.
    ///
    /// No additional validation is needed here because names and values are immutable
    /// validated types.
    #[must_use]
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, value) in &self.entries {
            out.extend_from_slice(name.as_str().as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
        out
    }
}

fn comma_tokens(values: &[&HeaderValue]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        if let Some(text) = value.as_str() {
            for item in text.split(',') {
                let token = item.trim_matches(|ch| ch == ' ' || ch == '\t');
                if !token.is_empty() {
                    out.push(token.to_ascii_lowercase());
                }
            }
        }
    }
    out
}

/// Returns true when `byte` is RFC 9110 `tchar`.
///
/// Spec: RFC 9110 §5.1 and RFC 9110 §5.6.2 (Tokens).
#[must_use]
pub const fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

const fn is_field_value_byte(byte: u8) -> bool {
    byte == 0x09 || matches!(byte, 0x20..=0x7E | 0x80..=0xFF)
}

/// True for the HTTP whitespace bytes Fetch strips from a value's edges.
///
/// Spec: Fetch §2.2 (HTTP whitespace is LF, CR, tab, or space).
const fn is_http_whitespace(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\r' | b' ')
}

/// Removes leading and trailing HTTP whitespace bytes.
///
/// The scan is byte-wise on purpose: a Unicode-aware `trim` would also remove
/// U+00A0, which is legal obs-text and must survive.
fn trim_http_whitespace(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(|byte| is_http_whitespace(*byte)) {
        bytes = bytes.get(1..).unwrap_or_default();
    }
    while bytes.last().is_some_and(|byte| is_http_whitespace(*byte)) {
        bytes = bytes
            .get(..bytes.len().saturating_sub(1))
            .unwrap_or_default();
    }
    bytes
}

/// Whether a page script may set the request header `name` (lower case) to
/// `value`; the transport controls the others.
///
/// Spec: WHATWG Fetch §2.2.2 (forbidden request-header).
#[must_use]
pub fn script_header_allowed(name: &str, value: &str) -> bool {
    match name {
        "accept-charset"
        | "accept-encoding"
        | "access-control-request-headers"
        | "access-control-request-method"
        | "connection"
        | "content-length"
        | "cookie"
        | "cookie2"
        | "date"
        | "dnt"
        | "expect"
        | "host"
        | "keep-alive"
        | "referer"
        | "set-cookie"
        | "te"
        | "trailer"
        | "transfer-encoding"
        | "upgrade"
        | "via" => false,
        "x-http-method" | "x-http-method-override" | "x-method-override" => {
            !value.split(',').any(|method| {
                matches!(
                    method.trim().to_ascii_uppercase().as_str(),
                    "CONNECT" | "TRACE" | "TRACK"
                )
            })
        }
        // `origin` is allowed when synthesized by the VM's Fetch CORS layer.
        "origin" => true,
        _ => !name.starts_with("proxy-") && !name.starts_with("sec-"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names_and_rejects_crlf_values() -> Result<(), HeaderError> {
        assert_eq!(HeaderName::new("X-Test")?.as_str(), "x-test");
        assert!(HeaderName::new("bad name").is_err());
        assert!(HeaderName::new("").is_err());
        assert!(HeaderValue::from_bytes(b"ok\t value").is_ok());
        assert_eq!(
            HeaderValue::from_bytes(b"bad\r\nSet-Cookie: x"),
            Err(HeaderError::InvalidValueByte(b'\r'))
        );
        assert_eq!(
            HeaderValue::from_bytes(b"bad\0value"),
            Err(HeaderError::InvalidValueByte(0))
        );
        Ok(())
    }

    #[test]
    fn normalizes_leading_and_trailing_http_whitespace() -> Result<(), HeaderError> {
        // Fetch §2.2.2: a header value has no leading or trailing HTTP tab or
        // space bytes.
        for (input, expected) in [
            (&b" x "[..], &b"x"[..]),
            (b"\tx\t", b"x"),
            (b" ", b""),
            (b"\t", b""),
            (b" x  y ", b"x  y"),
            (b"\r\n x \r\n", b"x"),
        ] {
            assert_eq!(
                HeaderValue::from_bytes(input)?.as_bytes(),
                expected,
                "{:?}",
                String::from_utf8_lossy(input)
            );
        }
        // Only the four HTTP whitespace bytes are stripped: U+00A0 is obs-text
        // and must survive byte-for-byte.
        assert_eq!(
            HeaderValue::from_bytes(b"x\xC2\xA0")?.as_bytes(),
            b"x\xC2\xA0"
        );
        Ok(())
    }

    #[test]
    fn preserves_order_duplicates_and_case_insensitive_lookup() -> Result<(), HeaderError> {
        let mut headers = Headers::new();
        headers.append_str("X-One", "1")?;
        headers.append_str("x-one", "2")?;
        headers.append_str("Connection", "keep-alive, Upgrade")?;
        assert_eq!(headers.len(), 3);
        assert_eq!(headers.get_all("X-ONE").len(), 2);
        assert_eq!(
            headers.get("x-one").map(HeaderValue::as_str),
            Some(Some("1"))
        );
        assert!(headers.contains_token("connection", "upgrade"));
        headers.set_str("x-one", "only")?;
        assert_eq!(headers.get_all("x-one").len(), 1);
        Ok(())
    }

    #[test]
    fn parses_content_length_and_rejects_conflicts() -> Result<(), HeaderError> {
        let mut headers = Headers::new();
        headers.append_str("Content-Length", "42, 42")?;
        headers.append_str("content-length", "42")?;
        assert_eq!(headers.content_length(), Ok(Some(42)));

        let mut conflict = Headers::new();
        conflict.append_str("Content-Length", "42")?;
        conflict.append_str("Content-Length", "43")?;
        assert_eq!(
            conflict.content_length(),
            Err(HeaderError::ConflictingValues)
        );
        Ok(())
    }
}
