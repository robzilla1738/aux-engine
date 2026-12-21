//! HTTP byte-range parsing, resolution, and `multipart/byteranges` codec.
//!
//! Implements the `Range` request field and `Content-Range` response field
//! grammars (RFC 9110 §14.1–§14.6), byte range satisfiability and resolution
//! against a selected representation (§14.1.2), and the multipart framing used
//! by multi-range 206 responses (§14.6, §15.3.7.2). All numeric parsing is
//! overflow-safe: RFC 9110 §14.1.2 requires recipients to anticipate arbitrarily
//! large decimal numerals without conversion errors.
//!
//! Spec: RFC 9110 §14 (Range Requests), RFC 9111 §3.3/§3.4 (partial responses).

use std::error::Error;
use std::fmt;

use crate::headers::{Headers, is_tchar};
use crate::mime::MimeType;

/// One parsed `range-spec` from a `Range` header field.
///
/// Spec: RFC 9110 §14.1.1 (`range-spec = int-range / suffix-range / other-range`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeSpec {
    /// `first-pos "-" [ last-pos ]`; `last` is inclusive and absent means
    /// "through the end of the representation".
    Int {
        /// Inclusive first byte offset.
        first: u64,
        /// Inclusive last byte offset, or `None` when open-ended.
        last: Option<u64>,
    },
    /// `"-" suffix-length`: the final `length` range units.
    Suffix {
        /// Requested suffix length.
        length: u64,
    },
    /// `other-range`: an extension range specifier (never valid for `bytes`).
    Other(String),
}

/// A parsed `Range` header field value.
///
/// Spec: RFC 9110 §14.1.1 (`ranges-specifier = range-unit "=" range-set`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeRequest {
    /// ASCII-lowercased range unit token (e.g. `bytes`).
    pub unit: String,
    /// One or more range specifiers in wire order.
    pub specs: Vec<RangeSpec>,
}

/// Why a `Range` field failed to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeError {
    /// The value did not contain a `range-unit "=" range-set` split.
    MissingSeparator,
    /// The range unit was empty or not an RFC 9110 token.
    InvalidUnit,
    /// The range set contained no range specifiers.
    EmptyRangeSet,
    /// A range specifier did not match any allowed grammar for the unit.
    InvalidRangeSpec,
}

impl fmt::Display for RangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingSeparator => "Range field lacks '=' separator",
            Self::InvalidUnit => "Range field has an invalid range unit",
            Self::EmptyRangeSet => "Range field has an empty range set",
            Self::InvalidRangeSpec => "Range field has an invalid range specifier",
        })
    }
}

impl Error for RangeError {}

/// An inclusive, satisfiable byte range within a representation.
///
/// Spec: RFC 9110 §14.1.2 (byte offsets are zero-based and inclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ByteRange {
    /// Inclusive first byte offset.
    pub first: u64,
    /// Inclusive last byte offset.
    pub last: u64,
}

impl ByteRange {
    /// Builds a byte range when `first <= last`.
    #[must_use]
    pub const fn new(first: u64, last: u64) -> Option<Self> {
        if first <= last {
            Some(Self { first, last })
        } else {
            None
        }
    }

    /// Number of bytes covered by this inclusive range.
    #[must_use]
    pub fn len(self) -> u64 {
        self.last.saturating_sub(self.first).saturating_add(1)
    }

    /// Whether `other` lies entirely within this range.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.first <= other.first && other.last <= self.last
    }

    /// Whether this range is empty. A range built by [`ByteRange::new`] is
    /// never empty, but the method completes the `len`/`is_empty` pair for
    /// callers holding arbitrary field values.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.last < self.first
    }
}

/// Result of resolving a parsed `Range` request against a representation length.
///
/// Spec: RFC 9110 §14.1.1/§14.1.2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ByteRangeResolution {
    /// The range unit is not `bytes`; RFC 9110 §14.2 says the field is ignored.
    UnsupportedUnit,
    /// At least one requested byte range is satisfiable.
    Satisfiable(Vec<ByteRange>),
    /// Every requested byte range is unsatisfiable; the server SHOULD send 416.
    Unsatisfiable,
}

/// Parses a decimal numeral with saturating overflow.
///
/// Spec: RFC 9110 §14.1.2 — recipients MUST anticipate arbitrarily large
/// decimal numerals and avoid conversion errors.
fn parse_decimal(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(value.parse::<u64>().unwrap_or(u64::MAX))
}

/// Whether a token is a valid `other-range` production.
///
/// Spec: RFC 9110 §14.1.1 (`other-range = 1*( %x21-2B / %x2D-7E )`).
fn is_other_range(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| matches!(byte, 0x21..=0x2B | 0x2D..=0x7E))
}

fn parse_range_spec(token: &str) -> Result<RangeSpec, RangeError> {
    if let Some(rest) = token.strip_prefix('-') {
        if let Some(length) = parse_decimal(rest) {
            return Ok(RangeSpec::Suffix { length });
        }
        return if is_other_range(token) {
            Ok(RangeSpec::Other(token.to_owned()))
        } else {
            Err(RangeError::InvalidRangeSpec)
        };
    }
    if let Some((first, last)) = token.split_once('-')
        && let Some(first) = parse_decimal(first)
    {
        let last = if last.is_empty() {
            None
        } else {
            Some(parse_decimal(last).ok_or(RangeError::InvalidRangeSpec)?)
        };
        if last.is_some_and(|last| last < first) {
            // RFC 9110 §14.1.1: an int-range is invalid when last-pos <
            // first-pos.
            return Err(RangeError::InvalidRangeSpec);
        }
        return Ok(RangeSpec::Int { first, last });
    }
    if is_other_range(token) {
        Ok(RangeSpec::Other(token.to_owned()))
    } else {
        Err(RangeError::InvalidRangeSpec)
    }
}

/// Parses a `Range` field value.
///
/// `bytes` ranges cannot use the extension `other-range` production
/// (RFC 9110 §14.1.2), so any non-int/suffix specifier is rejected for bytes.
/// OWS around list commas is accepted per RFC 9110 §5.6.1; empty list elements
/// are ignored.
///
/// Spec: RFC 9110 §14.1.1, §14.1.2, §14.2.
///
/// # Errors
/// Returns [`RangeError`] for a malformed unit, empty set, or invalid specifier.
pub fn parse_range_header(value: &str) -> Result<RangeRequest, RangeError> {
    let value = value.trim_matches([' ', '\t']);
    let (unit, set) = value.split_once('=').ok_or(RangeError::MissingSeparator)?;
    if unit.is_empty() || !unit.bytes().all(is_tchar) {
        return Err(RangeError::InvalidUnit);
    }
    let unit = unit.to_ascii_lowercase();
    let mut specs = Vec::new();
    for raw in set.split(',') {
        let token = raw.trim_matches([' ', '\t']);
        if token.is_empty() {
            continue;
        }
        let spec = parse_range_spec(token)?;
        if unit == "bytes" && matches!(spec, RangeSpec::Other(_)) {
            // RFC 9110 §14.1.2: byte ranges do not use other-range.
            return Err(RangeError::InvalidRangeSpec);
        }
        specs.push(spec);
    }
    if specs.is_empty() {
        return Err(RangeError::EmptyRangeSet);
    }
    Ok(RangeRequest { unit, specs })
}

/// Resolves a parsed range request against a representation of `complete_length`
/// bytes.
///
/// Spec: RFC 9110 §14.1.2 (byte ranges):
/// - An `int-range` is satisfiable iff `first-pos < complete_length`; its
///   resolved last position is clamped to `complete_length - 1`.
/// - A `suffix-range` is satisfiable iff `suffix-length > 0`; its resolved
///   range is the final `min(suffix-length, complete_length)` bytes.
/// - Unsatisfiable specs are dropped; if none remain the whole ranges-specifier
///   is unsatisfiable and the server SHOULD answer 416.
///
/// A zero-length representation has no inclusive byte range to express, so
/// every spec is unsatisfiable (see the note about zero-length suffix ranges in
/// RFC 9110 §14.1.2; emitting a 206 would require an invalid Content-Range with
/// `complete-length <= last-pos` per §14.4).
#[must_use]
pub fn resolve_byte_ranges(request: &RangeRequest, complete_length: u64) -> ByteRangeResolution {
    if request.unit != "bytes" {
        return ByteRangeResolution::UnsupportedUnit;
    }
    let mut resolved = Vec::new();
    for spec in &request.specs {
        match *spec {
            RangeSpec::Int { first, last } => {
                if first < complete_length {
                    let last = last.unwrap_or(complete_length - 1).min(complete_length - 1);
                    if let Some(range) = ByteRange::new(first, last) {
                        resolved.push(range);
                    }
                }
            }
            RangeSpec::Suffix { length } => {
                if length > 0 && complete_length > 0 {
                    let take = length.min(complete_length);
                    if let Some(range) = ByteRange::new(complete_length - take, complete_length - 1)
                    {
                        resolved.push(range);
                    }
                }
            }
            RangeSpec::Other(_) => {
                // Not valid for the bytes unit; treat as an invalid specifier
                // that contributes no satisfiable range.
            }
        }
    }
    if resolved.is_empty() {
        ByteRangeResolution::Unsatisfiable
    } else {
        ByteRangeResolution::Satisfiable(resolved)
    }
}

/// A parsed `Content-Range` field value.
///
/// Spec: RFC 9110 §14.4:
/// `Content-Range = range-unit SP ( range-resp / unsatisfied-range )`,
/// `range-resp = incl-range "/" ( complete-length / "*" )`,
/// `unsatisfied-range = "*/" complete-length`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentRange {
    /// `bytes first-last/complete` (or `/*`).
    Range {
        /// Lowercased range unit token.
        unit: String,
        /// Inclusive first byte offset.
        first: u64,
        /// Inclusive last byte offset.
        last: u64,
        /// Complete representation length, or `None` when sent as `*`.
        complete_length: Option<u64>,
    },
    /// `bytes * /complete` (no spaces): unsatisfied byte range (416).
    Unsatisfied {
        /// Lowercased range unit token.
        unit: String,
        /// Complete representation length.
        complete_length: u64,
    },
}

impl ContentRange {
    /// Parses a `Content-Range` value, rejecting invalid ranges.
    ///
    /// Rejects `last < first` and a known `complete-length <= last`, as
    /// required by RFC 9110 §14.4, which mandates that a recipient must not
    /// recombine such content with a stored representation.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim_matches([' ', '\t']);
        let (unit, rest) = value.split_once(' ')?;
        if unit.is_empty() || !unit.bytes().all(is_tchar) || rest.starts_with(' ') {
            return None;
        }
        let unit = unit.to_ascii_lowercase();
        if let Some(complete) = rest.strip_prefix("*/") {
            let complete_length = parse_decimal(complete)?;
            return Some(Self::Unsatisfied {
                unit,
                complete_length,
            });
        }
        let (incl, complete) = rest.split_once('/')?;
        let (first, last) = incl.split_once('-')?;
        let first = parse_decimal(first)?;
        let last = parse_decimal(last)?;
        if last < first {
            return None;
        }
        let complete_length = if complete == "*" {
            None
        } else {
            let complete = parse_decimal(complete)?;
            // RFC 9110 §14.4: invalid when complete-length <= last-pos.
            if complete <= last {
                return None;
            }
            Some(complete)
        };
        Some(Self::Range {
            unit,
            first,
            last,
            complete_length,
        })
    }

    /// Returns the byte range and optional complete length when this is a
    /// valid `bytes` range-response value.
    #[must_use]
    pub fn byte_range(&self) -> Option<(ByteRange, Option<u64>)> {
        match self {
            Self::Range {
                unit,
                first,
                last,
                complete_length,
            } if unit == "bytes" => Some((ByteRange::new(*first, *last)?, *complete_length)),
            _ => None,
        }
    }

    /// Returns the complete representation length when this is a `bytes`
    /// unsatisfied-range value (for 416 responses).
    #[must_use]
    pub fn unsatisfied_byte_length(&self) -> Option<u64> {
        match self {
            Self::Unsatisfied {
                unit,
                complete_length,
            } if unit == "bytes" => Some(*complete_length),
            _ => None,
        }
    }
}

/// Formats a single-part 206 `Content-Range` byte value.
#[must_use]
pub fn format_content_range(range: ByteRange, complete_length: u64) -> String {
    format!("bytes {}-{}/{complete_length}", range.first, range.last)
}

/// Formats a 416 `Content-Range` byte value.
#[must_use]
pub fn format_unsatisfied_range(complete_length: u64) -> String {
    format!("bytes */{complete_length}")
}

/// One body part for a `multipart/byteranges` response.
#[derive(Debug, Clone, Copy)]
pub struct ByteRangePart<'a> {
    /// Range enclosed by this part.
    pub range: ByteRange,
    /// Representation media type copied from the 200 response, if known.
    pub content_type: Option<&'a str>,
    /// Part body bytes (must match `range.len()`).
    pub body: &'a [u8],
}

/// Serializes a `multipart/byteranges` body.
///
/// Spec: RFC 9110 §14.6 and §15.3.7.2.
#[must_use]
pub fn serialize_multipart_byteranges(
    boundary: &str,
    complete_length: u64,
    parts: &[ByteRangePart<'_>],
) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\n");
        if let Some(content_type) = part.content_type {
            out.extend_from_slice(b"Content-Type: ");
            out.extend_from_slice(content_type.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(
            format!(
                "Content-Range: bytes {}-{}/{complete_length}\r\n\r\n",
                part.range.first, part.range.last
            )
            .as_bytes(),
        );
        out.extend_from_slice(part.body);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    out
}

/// One parsed body part from a `multipart/byteranges` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartByteRange {
    /// Range enclosed by this part.
    pub range: ByteRange,
    /// Complete representation length declared by the part's Content-Range.
    pub complete_length: Option<u64>,
    /// Representation media type from the part's Content-Type header, if any.
    pub content_type: Option<String>,
    /// Bytes enclosed by this part.
    pub body: Vec<u8>,
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

/// Parses a `multipart/byteranges` response body.
///
/// Only body parts carrying a valid `bytes` `Content-Range` are returned; any
/// framing error, missing closing delimiter, or invalid range makes the whole
/// parse return `None`, so a cache never recombines unvalidated content.
///
/// Spec: RFC 9110 §14.6, §15.3.7.2.
#[must_use]
pub fn parse_multipart_byteranges(
    content_type: &str,
    body: &[u8],
) -> Option<Vec<MultipartByteRange>> {
    let mime = MimeType::parse(content_type)?;
    if mime.type_name != "multipart"
        || !matches!(mime.subtype.as_str(), "byteranges" | "x-byteranges")
    {
        return None;
    }
    let boundary = mime.parameter("boundary")?;
    if boundary.is_empty() || boundary.len() > 70 || boundary.contains(['\r', '\n']) {
        return None;
    }
    let marker = format!("--{boundary}");
    let marker_bytes = marker.as_bytes();
    let mut position = if body.starts_with(marker_bytes) {
        0
    } else {
        let delimiter = format!("\r\n{marker}");
        find_bytes(body, delimiter.as_bytes(), 0).map(|offset| offset + 2)?
    };
    let mut parts = Vec::new();
    loop {
        if !body
            .get(position..)
            .is_some_and(|rest| rest.starts_with(marker_bytes))
        {
            return None;
        }
        let after_marker = position + marker_bytes.len();
        if body
            .get(after_marker..)
            .is_some_and(|rest| rest.starts_with(b"--"))
        {
            break;
        }
        // Skip transport padding before the CRLF ending the delimiter line.
        let mut cursor = after_marker;
        while matches!(body.get(cursor), Some(b' ' | b'\t')) {
            cursor += 1;
        }
        if body.get(cursor..)?.starts_with(b"\r\n") {
            cursor += 2;
        } else {
            return None;
        }
        let header_end = find_bytes(body, b"\r\n\r\n", cursor)?;
        if header_end - cursor > 64 * 1024 {
            return None;
        }
        let header_text = std::str::from_utf8(body.get(cursor..header_end)?).ok()?;
        let mut headers = Headers::new();
        for line in header_text.split("\r\n") {
            let (name, value) = line.split_once(':')?;
            headers.append_str(name.trim(), value.trim()).ok()?;
        }
        let content_range = ContentRange::parse(headers.get("content-range")?.as_str()?)?;
        let (range, complete_length) = content_range.byte_range()?;
        let content_type = headers
            .get("content-type")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        if complete_length.is_some_and(|length| length <= range.last) {
            return None;
        }
        let data_start = header_end + 4;
        let delimiter = format!("\r\n{marker}");
        let next = find_bytes(body, delimiter.as_bytes(), data_start)?;
        let part_body = body.get(data_start..next)?.to_vec();
        if u64::try_from(part_body.len()).ok()? != range.len() {
            return None;
        }
        parts.push(MultipartByteRange {
            range,
            complete_length,
            content_type,
            body: part_body,
        });
        position = next + 2;
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn br(first: u64, last: u64) -> TestResult<ByteRange> {
        ByteRange::new(first, last).ok_or_else(|| "invalid test range".into())
    }

    #[test]
    fn parses_range_header_grammar_and_units() -> TestResult<()> {
        let parsed = parse_range_header("bytes=0-499, 500-999, -1000")?;
        assert_eq!(parsed.unit, "bytes");
        assert_eq!(
            parsed.specs,
            vec![
                RangeSpec::Int {
                    first: 0,
                    last: Some(499)
                },
                RangeSpec::Int {
                    first: 500,
                    last: Some(999)
                },
                RangeSpec::Suffix { length: 1000 },
            ]
        );
        let open = parse_range_header("BYTES=9500-")?;
        assert_eq!(open.unit, "bytes");
        assert_eq!(
            open.specs,
            vec![RangeSpec::Int {
                first: 9500,
                last: None
            }]
        );
        let other = parse_range_header("items=a-b")?;
        assert_eq!(other.unit, "items");
        assert!(matches!(other.specs.as_slice(), [RangeSpec::Other(_)]));
        // Byte ranges do not use other-range (RFC 9110 §14.1.2).
        assert_eq!(
            parse_range_header("bytes=a-b"),
            Err(RangeError::InvalidRangeSpec)
        );
        assert_eq!(
            parse_range_header("bytes=5-1"),
            Err(RangeError::InvalidRangeSpec)
        );
        assert_eq!(parse_range_header("bytes="), Err(RangeError::EmptyRangeSet));
        assert_eq!(
            parse_range_header("bytes 0-1"),
            Err(RangeError::MissingSeparator)
        );
        assert_eq!(
            parse_range_header("by tes=0-1"),
            Err(RangeError::InvalidUnit)
        );
        // Overflowing numerals saturate rather than error.
        let huge = parse_range_header("bytes=999999999999999999999999-")?;
        assert_eq!(
            huge.specs,
            vec![RangeSpec::Int {
                first: u64::MAX,
                last: None
            }]
        );
        Ok(())
    }

    #[test]
    fn resolves_byte_ranges_against_representation_length() -> TestResult<()> {
        let cases: &[(&str, u64, ByteRangeResolution)] = &[
            (
                "bytes=0-499",
                10000,
                ByteRangeResolution::Satisfiable(vec![br(0, 499)?]),
            ),
            (
                "bytes=9500-",
                10000,
                ByteRangeResolution::Satisfiable(vec![br(9500, 9999)?]),
            ),
            (
                "bytes=-500",
                10000,
                ByteRangeResolution::Satisfiable(vec![br(9500, 9999)?]),
            ),
            (
                "bytes=-50000",
                100,
                ByteRangeResolution::Satisfiable(vec![br(0, 99)?]),
            ),
            (
                "bytes=9998-99999",
                10000,
                ByteRangeResolution::Satisfiable(vec![br(9998, 9999)?]),
            ),
            ("bytes=10000-", 10000, ByteRangeResolution::Unsatisfiable),
            ("bytes=-0", 10000, ByteRangeResolution::Unsatisfiable),
            ("bytes=-5", 0, ByteRangeResolution::Unsatisfiable),
            ("items=0-1", 100, ByteRangeResolution::UnsupportedUnit),
            (
                "bytes=0-0, 20000-20001, -1",
                10000,
                ByteRangeResolution::Satisfiable(vec![br(0, 0)?, br(9999, 9999)?]),
            ),
        ];
        for (header, length, expected) in cases {
            let request = parse_range_header(header)?;
            assert_eq!(
                resolve_byte_ranges(&request, *length),
                *expected,
                "{header}"
            );
        }
        Ok(())
    }

    #[test]
    fn parses_content_range_values_and_rejects_invalid() -> TestResult<()> {
        assert_eq!(
            ContentRange::parse("bytes 42-1233/1234"),
            Some(ContentRange::Range {
                unit: "bytes".to_owned(),
                first: 42,
                last: 1233,
                complete_length: Some(1234),
            })
        );
        assert_eq!(
            ContentRange::parse("bytes 42-1233/*"),
            Some(ContentRange::Range {
                unit: "bytes".to_owned(),
                first: 42,
                last: 1233,
                complete_length: None,
            })
        );
        assert_eq!(
            ContentRange::parse("bytes */1234"),
            Some(ContentRange::Unsatisfied {
                unit: "bytes".to_owned(),
                complete_length: 1234,
            })
        );
        // last < first and complete-length <= last are invalid (§14.4).
        assert_eq!(ContentRange::parse("bytes 5-1/10"), None);
        assert_eq!(ContentRange::parse("bytes 0-10/10"), None);
        assert_eq!(
            ContentRange::parse("bytes 0-10/11"),
            Some(ContentRange::Range {
                unit: "bytes".to_owned(),
                first: 0,
                last: 10,
                complete_length: Some(11),
            })
        );
        assert_eq!(ContentRange::parse("bytes 0-1/2 extra"), None);
        assert_eq!(ContentRange::parse("bytes  0-1/2"), None);
        let other = ContentRange::parse("items 1-2/3").ok_or("generic")?;
        assert_eq!(other.byte_range(), None);
        Ok(())
    }

    #[test]
    fn multipart_byteranges_round_trip() -> TestResult<()> {
        let boundary = "sep";
        let part_a = br(500, 999)?;
        let part_b = br(7000, 7999)?;
        let body = serialize_multipart_byteranges(
            boundary,
            8000,
            &[
                ByteRangePart {
                    range: part_a,
                    content_type: Some("application/pdf"),
                    body: &[b'a'; 500],
                },
                ByteRangePart {
                    range: part_b,
                    content_type: Some("application/pdf"),
                    body: &[b'b'; 1000],
                },
            ],
        );
        assert!(!body.starts_with(b"Content-Range:"));
        let parsed = parse_multipart_byteranges("multipart/byteranges; boundary=\"sep\"", &body)
            .ok_or("parse")?;
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].range, part_a);
        assert_eq!(parsed[0].complete_length, Some(8000));
        assert_eq!(parsed[0].content_type.as_deref(), Some("application/pdf"));
        assert_eq!(parsed[0].body, vec![b'a'; 500]);
        assert_eq!(parsed[1].range, part_b);
        assert_eq!(parsed[1].body, vec![b'b'; 1000]);

        // Preamble and epilogue are ignored, invalid Content-Range rejected.
        let mut with_preamble = b"preamble\r\n".to_vec();
        with_preamble.extend_from_slice(&body);
        assert_eq!(
            parse_multipart_byteranges("multipart/byteranges; boundary=sep", &with_preamble)
                .map(|parts| parts.len()),
            Some(2)
        );
        let broken = b"--sep\r\nContent-Range: bytes 5-1/10\r\n\r\nxx\r\n--sep--\r\n";
        assert_eq!(
            parse_multipart_byteranges("multipart/byteranges; boundary=sep", broken),
            None
        );
        assert_eq!(
            parse_multipart_byteranges("multipart/byteranges", &body),
            None
        );
        assert_eq!(
            parse_multipart_byteranges("text/plain; boundary=sep", &body),
            None
        );
        Ok(())
    }
}
