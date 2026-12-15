//! HTTP/1.1 message model, incremental wire codec, chunked coding, and partitioned pooling.
//!
//! The parser rejects ambiguous whitespace, obsolete line folding, malformed chunk framing,
//! conflicting lengths, and control-byte injection. It is incremental and bounded rather
//! than relying on `read_to_end` for structured message components.
//!
//! Spec: RFC 9112 (HTTP/1.1) §2–§7 and RFC 9110 §8.6, §9.3, §7.6.1.

use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;

use crate::headers::{HeaderError, HeaderName, HeaderValue, Headers, is_tchar};
use crate::partition::ConnectionKey;

/// Default maximum bytes accepted for one HTTP/1.1 header section.
///
/// This is a parser-memory bound, not a web-platform capability reduction. Embedders can
/// configure parser instances with a different explicit bound.
pub const DEFAULT_MAX_HEADER_BYTES: usize = 64 * 1024;

/// Default maximum number of fields accepted in one header or trailer section.
pub const DEFAULT_MAX_HEADER_FIELDS: usize = 128;

/// Default maximum buffered body bytes for the synchronous helper APIs.
pub const DEFAULT_MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// HTTP versions supported by the HTTP/1.x codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpVersion {
    /// HTTP/1.0.
    Http10,
    /// HTTP/1.1.
    Http11,
}

impl HttpVersion {
    /// Wire serialization (`HTTP/1.0` or `HTTP/1.1`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http10 => "HTTP/1.0",
            Self::Http11 => "HTTP/1.1",
        }
    }

    fn parse(input: &[u8]) -> Option<Self> {
        match input {
            b"HTTP/1.0" => Some(Self::Http10),
            b"HTTP/1.1" => Some(Self::Http11),
            _ => None,
        }
    }
}

/// Parsed HTTP request head.
///
/// Spec: RFC 9112 §3 (request-line and header fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    /// Case-sensitive method token.
    pub method: String,
    /// Raw request-target exactly as serialized (origin, absolute, authority, or asterisk form).
    pub target: String,
    /// HTTP version.
    pub version: HttpVersion,
    /// Ordered request fields.
    pub headers: Headers,
}

/// Parsed HTTP response head.
///
/// Spec: RFC 9112 §3 (status-line and header fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHead {
    /// HTTP version.
    pub version: HttpVersion,
    /// Three-digit status code.
    pub status: u16,
    /// Optional reason phrase, preserved for diagnostics.
    pub reason: String,
    /// Ordered response fields.
    pub headers: Headers,
}

/// A complete response returned by the synchronous helper codec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Final non-1xx response head (or 101 switching protocols).
    pub head: ResponseHead,
    /// Informational responses received before the final response, in order.
    pub informational: Vec<ResponseHead>,
    /// Decoded message body.
    pub body: Vec<u8>,
    /// Trailer fields when the body used chunked coding.
    pub trailers: Option<Headers>,
}

/// HTTP/1.1 wire and I/O errors.
#[derive(Debug)]
pub enum Http1Error {
    /// Underlying stream I/O failed.
    Io(io::Error),
    /// Header section exceeded the configured byte bound.
    HeaderTooLarge,
    /// Header or trailer section exceeded the configured field-count bound.
    TooManyFields,
    /// A start line did not match its grammar.
    InvalidStartLine,
    /// A header line did not match RFC 9112 field syntax.
    InvalidHeaderLine,
    /// Header construction rejected a name or value.
    Header(HeaderError),
    /// Method or target contains forbidden bytes.
    InvalidRequestToken,
    /// Chunk-size line is malformed or overflows.
    InvalidChunkSize,
    /// Chunk data is not followed by exact CRLF.
    InvalidChunkTerminator,
    /// Stream ended before the complete message.
    UnexpectedEof,
    /// Body exceeded the configured memory bound.
    BodyTooLarge,
    /// Transfer coding is unsupported or invalid at this position.
    InvalidTransferCoding,
    /// Message length metadata conflicts.
    ConflictingLength,
    /// Internal decoder progress invariant was violated.
    ProgressInvariant,
}

impl fmt::Display for Http1Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "HTTP/1.1 I/O error: {err}"),
            Self::HeaderTooLarge => f.write_str("HTTP/1.1 header section too large"),
            Self::TooManyFields => f.write_str("HTTP/1.1 too many header fields"),
            Self::InvalidStartLine => f.write_str("invalid HTTP/1.1 start line"),
            Self::InvalidHeaderLine => f.write_str("invalid HTTP/1.1 header line"),
            Self::Header(err) => write!(f, "invalid HTTP field: {err}"),
            Self::InvalidRequestToken => f.write_str("invalid HTTP method or request target"),
            Self::InvalidChunkSize => f.write_str("invalid HTTP chunk size"),
            Self::InvalidChunkTerminator => f.write_str("invalid HTTP chunk terminator"),
            Self::UnexpectedEof => f.write_str("unexpected end of HTTP/1.1 message"),
            Self::BodyTooLarge => f.write_str("HTTP/1.1 body too large"),
            Self::InvalidTransferCoding => f.write_str("invalid HTTP transfer coding"),
            Self::ConflictingLength => f.write_str("conflicting HTTP message length metadata"),
            Self::ProgressInvariant => f.write_str("HTTP/1.1 parser progress invariant violated"),
        }
    }
}

impl Error for Http1Error {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Header(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for Http1Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<HeaderError> for Http1Error {
    fn from(error: HeaderError) -> Self {
        Self::Header(error)
    }
}

/// Validates a request method token.
///
/// Spec: RFC 9110 §9.1 (Methods) and §5.6.2 (Tokens).
#[must_use]
pub fn is_valid_method(method: &str) -> bool {
    !method.is_empty() && method.bytes().all(is_tchar)
}

/// Validates a request-target against the control/space invariants shared by all forms.
///
/// Form-specific validation belongs to the caller because origin-form, absolute-form,
/// authority-form, and asterisk-form differ.
///
/// Spec: RFC 9112 §3.3 (Request Target).
#[must_use]
pub fn is_valid_request_target(target: &str) -> bool {
    !target.is_empty()
        && target
            .bytes()
            .all(|byte| matches!(byte, 0x21..=0x7E | 0x80..=0xFF) && byte != b' ')
}

/// Validates and constructs a request head.
///
/// # Errors
/// Returns [`Http1Error::InvalidRequestToken`] for invalid method/target syntax.
pub fn request_head(
    method: &str,
    target: &str,
    version: HttpVersion,
    headers: Headers,
) -> Result<RequestHead, Http1Error> {
    if !is_valid_method(method) || !is_valid_request_target(target) {
        return Err(Http1Error::InvalidRequestToken);
    }
    Ok(RequestHead {
        method: method.to_owned(),
        target: target.to_owned(),
        version,
        headers,
    })
}

/// Serializes a request head with exact CRLF line endings.
///
/// Spec: RFC 9112 §3.
#[must_use]
pub fn serialize_request_head(head: &RequestHead) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(head.method.as_bytes());
    out.push(b' ');
    out.extend_from_slice(head.target.as_bytes());
    out.push(b' ');
    out.extend_from_slice(head.version.as_str().as_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&head.headers.serialize());
    out.extend_from_slice(b"\r\n");
    out
}

/// Serializes a response head with exact CRLF line endings.
///
/// Spec: RFC 9112 §3.
#[must_use]
pub fn serialize_response_head(head: &ResponseHead) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(head.version.as_str().as_bytes());
    out.push(b' ');
    out.extend_from_slice(head.status.to_string().as_bytes());
    out.push(b' ');
    out.extend_from_slice(head.reason.as_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&head.headers.serialize());
    out.extend_from_slice(b"\r\n");
    out
}

/// Parses a request head if a complete header section is present.
///
/// Returns `Ok(None)` when more bytes are needed. The returned byte count includes the
/// final CRLFCRLF delimiter.
///
/// Spec: RFC 9112 §3.
///
/// # Errors
/// Returns a structured error for malformed, overlarge, or ambiguous input.
pub fn parse_request_head(input: &[u8]) -> Result<Option<(RequestHead, usize)>, Http1Error> {
    parse_request_head_limited(input, DEFAULT_MAX_HEADER_BYTES, DEFAULT_MAX_HEADER_FIELDS)
}

/// Bounded variant of [`parse_request_head`].
///
/// # Errors
/// See [`parse_request_head`].
pub fn parse_request_head_limited(
    input: &[u8],
    max_header_bytes: usize,
    max_fields: usize,
) -> Result<Option<(RequestHead, usize)>, Http1Error> {
    let Some((section, consumed)) = header_section(input, max_header_bytes)? else {
        return Ok(None);
    };
    let mut lines = split_crlf_strict(section)?.into_iter();
    let Some(request_line) = lines.next() else {
        return Err(Http1Error::InvalidStartLine);
    };

    let parts: Vec<&[u8]> = request_line.split(|byte| *byte == b' ').collect();
    if parts.len() != 3 {
        return Err(Http1Error::InvalidStartLine);
    }
    let method = bytes_to_utf8(parts.first().copied().unwrap_or_default())?;
    let target = bytes_to_utf8(parts.get(1).copied().unwrap_or_default())?;
    let version = HttpVersion::parse(parts.get(2).copied().unwrap_or_default())
        .ok_or(Http1Error::InvalidStartLine)?;
    if !is_valid_method(&method) || !is_valid_request_target(&target) {
        return Err(Http1Error::InvalidRequestToken);
    }

    let headers = parse_header_lines(lines, max_header_bytes, max_fields)?;
    Ok(Some((
        RequestHead {
            method,
            target,
            version,
            headers,
        },
        consumed,
    )))
}

/// Parses a response head if a complete header section is present.
///
/// Spec: RFC 9112 §3.
///
/// # Errors
/// Returns a structured error for malformed, overlarge, or ambiguous input.
pub fn parse_response_head(input: &[u8]) -> Result<Option<(ResponseHead, usize)>, Http1Error> {
    parse_response_head_limited(input, DEFAULT_MAX_HEADER_BYTES, DEFAULT_MAX_HEADER_FIELDS)
}

/// Bounded variant of [`parse_response_head`].
///
/// # Errors
/// See [`parse_response_head`].
pub fn parse_response_head_limited(
    input: &[u8],
    max_header_bytes: usize,
    max_fields: usize,
) -> Result<Option<(ResponseHead, usize)>, Http1Error> {
    let Some((section, consumed)) = header_section(input, max_header_bytes)? else {
        return Ok(None);
    };
    let mut lines = split_crlf_strict(section)?.into_iter();
    let Some(status_line) = lines.next() else {
        return Err(Http1Error::InvalidStartLine);
    };

    let first_space = status_line
        .iter()
        .position(|byte| *byte == b' ')
        .ok_or(Http1Error::InvalidStartLine)?;
    let version_bytes = status_line
        .get(..first_space)
        .ok_or(Http1Error::InvalidStartLine)?;
    let version = HttpVersion::parse(version_bytes).ok_or(Http1Error::InvalidStartLine)?;
    let rest = status_line
        .get(first_space.saturating_add(1)..)
        .ok_or(Http1Error::InvalidStartLine)?;
    if rest.len() < 4 {
        return Err(Http1Error::InvalidStartLine);
    }
    let status_bytes = rest.get(..3).ok_or(Http1Error::InvalidStartLine)?;
    if !status_bytes.iter().all(u8::is_ascii_digit) || rest.get(3) != Some(&b' ') {
        return Err(Http1Error::InvalidStartLine);
    }
    let status_text = bytes_to_utf8(status_bytes)?;
    let status = status_text
        .parse::<u16>()
        .map_err(|_| Http1Error::InvalidStartLine)?;
    let reason_bytes = rest.get(4..).ok_or(Http1Error::InvalidStartLine)?;
    if reason_bytes
        .iter()
        .any(|byte| matches!(*byte, 0x00..=0x08 | 0x0A..=0x1F | 0x7F))
    {
        return Err(Http1Error::InvalidStartLine);
    }
    let reason = bytes_to_utf8(reason_bytes)?;

    let headers = parse_header_lines(lines, max_header_bytes, max_fields)?;
    Ok(Some((
        ResponseHead {
            version,
            status,
            reason,
            headers,
        },
        consumed,
    )))
}

/// Splits a header section into field lines with strict CRLF validation.
/// RFC 9112 §3/§5: lines terminate in CRLF — never a bare CR. Splitting on
/// `\r` means every fragment after the first MUST begin with `\n`; anything
/// else is a bare-CR smuggling primitive (the previous implementation silently
/// treated bare CR as a line boundary). Returns clean lines without CR/LF.
///
/// # Errors
/// Returns [`Http1Error::InvalidHeaderLine`] on any bare CR.
fn split_crlf_strict(section: &[u8]) -> Result<Vec<&[u8]>, Http1Error> {
    let mut out = Vec::new();
    for (index, fragment) in section.split(|byte| *byte == b'\r').enumerate() {
        if index == 0 {
            out.push(fragment);
            continue;
        }
        let stripped = fragment
            .strip_prefix(b"\n")
            .ok_or(Http1Error::InvalidHeaderLine)?;
        if stripped.is_empty() {
            // `\r\r\n` yields an empty continuation — another bare-CR shape.
            return Err(Http1Error::InvalidHeaderLine);
        }
        out.push(stripped);
    }
    Ok(out)
}

fn header_section(
    input: &[u8],
    max_header_bytes: usize,
) -> Result<Option<(&[u8], usize)>, Http1Error> {
    let delimiter = input.windows(4).position(|window| window == b"\r\n\r\n");
    if let Some(position) = delimiter {
        if position.saturating_add(4) > max_header_bytes {
            return Err(Http1Error::HeaderTooLarge);
        }
        return Ok(input
            .get(..position)
            .map(|section| (section, position.saturating_add(4))));
    }
    if input.len() > max_header_bytes {
        return Err(Http1Error::HeaderTooLarge);
    }
    Ok(None)
}

fn bytes_to_utf8(bytes: &[u8]) -> Result<String, Http1Error> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| Http1Error::InvalidStartLine)
}

fn parse_header_lines<'a, I>(
    lines: I,
    max_header_bytes: usize,
    max_fields: usize,
) -> Result<Headers, Http1Error>
where
    I: Iterator<Item = &'a [u8]>,
{
    let mut headers = Headers::new();
    for raw in lines {
        if raw.is_empty() {
            continue;
        }
        if raw.len() > max_header_bytes {
            return Err(Http1Error::HeaderTooLarge);
        }
        if raw
            .first()
            .is_some_and(|byte| matches!(*byte, b' ' | b'\t'))
        {
            // Obs-fold is obsolete and must not be reinterpreted as a continuation.
            return Err(Http1Error::InvalidHeaderLine);
        }
        let colon = raw
            .iter()
            .position(|byte| *byte == b':')
            .ok_or(Http1Error::InvalidHeaderLine)?;
        if colon == 0 {
            return Err(Http1Error::InvalidHeaderLine);
        }
        let name_bytes = raw.get(..colon).ok_or(Http1Error::InvalidHeaderLine)?;
        if name_bytes
            .iter()
            .any(|byte| matches!(*byte, b' ' | b'\t') || !is_tchar(*byte))
        {
            return Err(Http1Error::InvalidHeaderLine);
        }
        let name_text =
            std::str::from_utf8(name_bytes).map_err(|_| Http1Error::InvalidHeaderLine)?;
        let value_bytes = raw
            .get(colon.saturating_add(1)..)
            .ok_or(Http1Error::InvalidHeaderLine)?;
        let name = HeaderName::new(name_text)?;
        // `HeaderValue` normalizes leading and trailing HTTP whitespace
        // (Fetch §2.2.2), which is also the RFC 9110 §5.5 field-value padding
        // the wire grammar allows.
        let value = HeaderValue::from_bytes(value_bytes)?;
        headers.append(name, value);
        if headers.len() > max_fields {
            return Err(Http1Error::TooManyFields);
        }
    }
    Ok(headers)
}

/// Incremental chunked transfer-coding decoder.
///
/// The decoder retains partial size lines, chunk data, CRLF terminators, and trailers
/// across arbitrary input boundaries. It enforces a configurable total decoded-body
/// bound and never indexes attacker-controlled bytes without checked bounds.
///
/// Spec: RFC 9112 §7.1 (Chunked Transfer Coding).
#[derive(Debug, Clone)]
pub struct ChunkedDecoder {
    buffer: Vec<u8>,
    state: ChunkedState,
    max_body_bytes: u64,
    decoded_bytes: u64,
    trailers: Headers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkedState {
    Size,
    Data { remaining: u64 },
    DataCr,
    DataLf,
    Trailers,
    Finished,
}

/// Output produced by one [`ChunkedDecoder::push`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkedOutput {
    /// Decoded chunk-data bytes.
    pub data: Vec<u8>,
    /// Trailer fields when the terminating empty trailer line was reached.
    pub trailers: Option<Headers>,
    /// Whether the complete chunked body has finished.
    pub finished: bool,
}

impl Default for ChunkedDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkedDecoder {
    /// Creates a decoder with the standard body bound.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buffer: Vec::new(),
            state: ChunkedState::Size,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            decoded_bytes: 0,
            trailers: Headers::new(),
        }
    }

    /// Creates a decoder with an explicit decoded-body bound.
    #[must_use]
    pub const fn with_limit(max_body_bytes: u64) -> Self {
        Self {
            buffer: Vec::new(),
            state: ChunkedState::Size,
            max_body_bytes,
            decoded_bytes: 0,
            trailers: Headers::new(),
        }
    }

    /// Pushes wire bytes and returns all decoded data made available by them.
    ///
    /// `eof` must be true when the underlying stream closes. It is an error for EOF to
    /// occur before the terminal trailer CRLF. If termination occurs in the middle of
    /// `input`, trailing bytes remain buffered and can be recovered with
    /// [`ChunkedDecoder::take_trailing_bytes`].
    ///
    /// Spec: RFC 9112 §7.1.
    ///
    /// # Errors
    /// Returns structured errors for malformed framing, overlarge bodies, or premature EOF.
    pub fn push(&mut self, input: &[u8], eof: bool) -> Result<ChunkedOutput, Http1Error> {
        if self.state == ChunkedState::Finished && !input.is_empty() {
            return Err(Http1Error::InvalidChunkTerminator);
        }
        self.buffer.extend_from_slice(input);
        let mut output = ChunkedOutput {
            data: Vec::new(),
            trailers: None,
            finished: false,
        };

        while self.process_step(&mut output)? {}

        if self.buffer.len() > DEFAULT_MAX_HEADER_BYTES
            && !matches!(self.state, ChunkedState::Data { .. })
        {
            return Err(Http1Error::HeaderTooLarge);
        }
        if eof && self.state != ChunkedState::Finished {
            return Err(Http1Error::UnexpectedEof);
        }
        if self.state == ChunkedState::Finished {
            output.finished = true;
            output.trailers = Some(self.trailers.clone());
        }
        Ok(output)
    }

    /// Takes bytes that followed the terminal chunk in the same input batch.
    ///
    /// This is essential for correct keep-alive framing: callers can push these bytes
    /// back into the connection-level buffered reader instead of dropping them.
    #[must_use]
    pub fn take_trailing_bytes(&mut self) -> Vec<u8> {
        if self.state == ChunkedState::Finished {
            std::mem::take(&mut self.buffer)
        } else {
            Vec::new()
        }
    }

    fn process_step(&mut self, output: &mut ChunkedOutput) -> Result<bool, Http1Error> {
        match self.state {
            ChunkedState::Size => {
                let Some(line) = take_crlf_line(&mut self.buffer) else {
                    return Ok(false);
                };
                let size = parse_chunk_size(&line)?;
                self.state = if size == 0 {
                    ChunkedState::Trailers
                } else {
                    ChunkedState::Data { remaining: size }
                };
                Ok(true)
            }
            ChunkedState::Data { remaining } => {
                if remaining == 0 {
                    self.state = ChunkedState::DataCr;
                    return Ok(true);
                }
                if self.buffer.is_empty() {
                    return Ok(false);
                }
                let available = u64::try_from(self.buffer.len()).unwrap_or(u64::MAX);
                let take_u64 = remaining.min(available);
                let take = usize::try_from(take_u64).map_err(|_| Http1Error::BodyTooLarge)?;
                let consumed: Vec<u8> = self.buffer.drain(..take).collect();
                let consumed_len = u64::try_from(consumed.len()).unwrap_or(u64::MAX);
                self.decoded_bytes = self
                    .decoded_bytes
                    .checked_add(consumed_len)
                    .ok_or(Http1Error::BodyTooLarge)?;
                if self.decoded_bytes > self.max_body_bytes {
                    return Err(Http1Error::BodyTooLarge);
                }
                output.data.extend_from_slice(&consumed);
                let left = remaining
                    .checked_sub(consumed_len)
                    .ok_or(Http1Error::ProgressInvariant)?;
                self.state = if left == 0 {
                    ChunkedState::DataCr
                } else {
                    ChunkedState::Data { remaining: left }
                };
                Ok(true)
            }
            ChunkedState::DataCr => {
                if self.buffer.is_empty() {
                    return Ok(false);
                }
                if self.buffer.first() != Some(&b'\r') {
                    return Err(Http1Error::InvalidChunkTerminator);
                }
                drop(self.buffer.drain(..1));
                self.state = ChunkedState::DataLf;
                Ok(true)
            }
            ChunkedState::DataLf => {
                if self.buffer.is_empty() {
                    return Ok(false);
                }
                if self.buffer.first() != Some(&b'\n') {
                    return Err(Http1Error::InvalidChunkTerminator);
                }
                drop(self.buffer.drain(..1));
                self.state = ChunkedState::Size;
                Ok(true)
            }
            ChunkedState::Trailers => {
                let Some(line) = take_crlf_line(&mut self.buffer) else {
                    return Ok(false);
                };
                if line.is_empty() {
                    self.state = ChunkedState::Finished;
                    output.finished = true;
                    output.trailers = Some(self.trailers.clone());
                    return Ok(true);
                }
                let mut trailer_lines = vec![line.as_slice()];
                let parsed = parse_header_lines(
                    trailer_lines.drain(..),
                    DEFAULT_MAX_HEADER_BYTES,
                    DEFAULT_MAX_HEADER_FIELDS,
                )?;
                if let Some((name, value)) = parsed.iter().next() {
                    if is_prohibited_trailer_field(name.as_str())
                        || self.trailers.len() >= DEFAULT_MAX_HEADER_FIELDS
                    {
                        return Err(Http1Error::InvalidHeaderLine);
                    }
                    self.trailers.append(name.clone(), value.clone());
                } else {
                    return Err(Http1Error::InvalidHeaderLine);
                }
                Ok(true)
            }
            ChunkedState::Finished => {
                output.finished = true;
                Ok(false)
            }
        }
    }
}

fn is_prohibited_trailer_field(name: &str) -> bool {
    matches!(
        name,
        "transfer-encoding"
            | "content-length"
            | "host"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "upgrade"
    )
}

fn take_crlf_line(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    let end = buffer.windows(2).position(|window| window == b"\r\n")?;
    let line: Vec<u8> = buffer.drain(..end).collect();
    drop(buffer.drain(..2));
    Some(line)
}

fn parse_chunk_size(line: &[u8]) -> Result<u64, Http1Error> {
    if line.len() > 8192 {
        return Err(Http1Error::InvalidChunkSize);
    }
    // RFC 9112 §7.1.1: reject bare CR, LF, NUL, or other forbidden control
    // bytes anywhere in the chunk-size line (including chunk extensions).
    if line
        .iter()
        .any(|&b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7F)
    {
        return Err(Http1Error::InvalidChunkSize);
    }
    let size_end = line
        .iter()
        .position(|byte| *byte == b';')
        .unwrap_or(line.len());
    let digits = line.get(..size_end).ok_or(Http1Error::InvalidChunkSize)?;
    if digits.is_empty() || digits.len() > 16 {
        return Err(Http1Error::InvalidChunkSize);
    }
    let mut value = 0u64;
    for &byte in digits {
        let digit = match byte {
            b'0'..=b'9' => u64::from(byte - b'0'),
            b'a'..=b'f' => u64::from(byte - b'a' + 10),
            b'A'..=b'F' => u64::from(byte - b'A' + 10),
            _ => return Err(Http1Error::InvalidChunkSize),
        };
        value = value
            .checked_mul(16)
            .and_then(|current| current.checked_add(digit))
            .ok_or(Http1Error::InvalidChunkSize)?;
    }
    Ok(value)
}

/// Message body framing determined from response headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFraming {
    /// No message body is permitted.
    None,
    /// Exactly this many bytes follow the header.
    Fixed(u64),
    /// Chunked transfer coding.
    Chunked,
    /// Body is delimited by connection close.
    CloseDelimited,
}

/// Determines response body framing.
///
/// Spec: RFC 9112 §6.3 (Message Body Length).
///
/// # Errors
/// Returns errors for invalid transfer coding or conflicting length metadata.
pub fn response_body_framing(head: &ResponseHead) -> Result<BodyFraming, Http1Error> {
    if matches!(head.status, 100..=199 | 204 | 304) {
        return Ok(BodyFraming::None);
    }
    let has_te = head.headers.contains("transfer-encoding");
    let has_cl = head.headers.contains("content-length");
    // RFC 9112 §6.3: a message containing both Transfer-Encoding and
    // Content-Length is a request/response smuggling vector — reject it.
    if has_te && has_cl {
        return Err(Http1Error::ConflictingLength);
    }
    let codings = head.headers.transfer_codings();
    if !codings.is_empty() {
        if codings.last().is_some_and(|coding| coding == "chunked") {
            if codings.len() == 1 {
                return Ok(BodyFraming::Chunked);
            }
            return Err(Http1Error::InvalidTransferCoding);
        }
        return Err(Http1Error::InvalidTransferCoding);
    }
    if has_te {
        return Err(Http1Error::InvalidTransferCoding);
    }
    if let Some(length) = head.headers.content_length()? {
        return Ok(BodyFraming::Fixed(length));
    }
    if head.headers.contains_token("connection", "close") {
        return Ok(BodyFraming::CloseDelimited);
    }
    // RFC 9112 makes responses without length close-delimited unless another rule applies.
    Ok(BodyFraming::CloseDelimited)
}

/// Buffered HTTP/1.1 reader preserving bytes that arrive ahead of the next message.
///
/// TCP does not respect HTTP message boundaries. This type is therefore the canonical
/// blocking-reader abstraction for keep-alive connections: bytes read beyond a header
/// remain pending for the body or the next response instead of being discarded.
///
/// Spec: RFC 9112 §6.1 (Connection Management).
#[derive(Debug)]
pub struct Http1Reader<R> {
    inner: R,
    pending: Vec<u8>,
}

impl<R: Read> Http1Reader<R> {
    /// Creates a buffered reader around `inner`.
    #[must_use]
    pub const fn new(inner: R) -> Self {
        Self {
            inner,
            pending: Vec::new(),
        }
    }

    /// Returns the wrapped stream. Any unread pending bytes are intentionally dropped;
    /// callers needing them should drain with [`Http1Reader::pending_bytes`].
    #[must_use]
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// Returns currently buffered bytes without consuming them.
    #[must_use]
    pub fn pending_bytes(&self) -> &[u8] {
        &self.pending
    }

    /// Reads more bytes into the pending buffer. Returns zero on EOF.
    ///
    /// # Errors
    /// Returns underlying I/O errors.
    pub fn fill_some(&mut self) -> Result<usize, Http1Error> {
        let mut buf = [0u8; 8192];
        let read = self.inner.read(&mut buf)?;
        self.pending
            .extend_from_slice(buf.get(..read).unwrap_or_default());
        Ok(read)
    }

    /// Reads bytes, first consuming data already pending from header parsing.
    ///
    /// # Errors
    /// Returns underlying I/O errors.
    pub fn read_some(&mut self, output: &mut [u8]) -> Result<usize, Http1Error> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.pending.is_empty() {
            return Ok(self.inner.read(output)?);
        }
        let count = self.pending.len().min(output.len());
        let drained: Vec<u8> = self.pending.drain(..count).collect();
        for (slot, byte) in output.iter_mut().take(count).zip(drained) {
            *slot = byte;
        }
        Ok(count)
    }

    /// Reads exactly `output.len()` bytes or returns premature EOF.
    ///
    /// # Errors
    /// Returns premature EOF or underlying I/O errors.
    pub fn read_exact(&mut self, output: &mut [u8]) -> Result<(), Http1Error> {
        let mut filled = 0usize;
        while filled < output.len() {
            let Some(slot) = output.get_mut(filled..) else {
                return Err(Http1Error::ProgressInvariant);
            };
            let read = self.read_some(slot)?;
            if read == 0 {
                return Err(Http1Error::UnexpectedEof);
            }
            filled = filled.saturating_add(read);
        }
        Ok(())
    }

    /// Reads one response head while retaining any bytes after it in the pending buffer.
    ///
    /// # Errors
    /// Returns wire parse errors, premature EOF, or underlying I/O errors.
    pub fn read_response_head(&mut self) -> Result<ResponseHead, Http1Error> {
        loop {
            if let Some((head, consumed)) = parse_response_head(&self.pending)? {
                drop(self.pending.drain(..consumed));
                return Ok(head);
            }
            if self.fill_some()? == 0 {
                return Err(Http1Error::UnexpectedEof);
            }
        }
    }

    /// Reads one request head while retaining any bytes after it in the pending buffer.
    ///
    /// # Errors
    /// Returns wire parse errors, premature EOF, or underlying I/O errors.
    pub fn read_request_head(&mut self) -> Result<RequestHead, Http1Error> {
        loop {
            if let Some((head, consumed)) = parse_request_head(&self.pending)? {
                drop(self.pending.drain(..consumed));
                return Ok(head);
            }
            if self.fill_some()? == 0 {
                return Err(Http1Error::UnexpectedEof);
            }
        }
    }
}

/// Reads a complete response using blocking I/O.
///
/// Informational 1xx responses (other than 101) are consumed and preserved in receive
/// order. `request_method` is needed because HEAD responses never carry a body even when
/// they carry length metadata. For keep-alive or pipelined connections use
/// [`Http1Reader`] directly so bytes already read for the next message are preserved.
///
/// Spec: RFC 9112 §6.3 and RFC 9110 §15.2 (Informational).
///
/// # Errors
/// Returns structured wire, length, decoder, or I/O errors.
pub fn read_response<R: Read>(
    reader: &mut R,
    request_method: &str,
    max_body_bytes: u64,
) -> Result<Response, Http1Error> {
    let mut buffered = Http1Reader::new(reader);
    read_response_from(&mut buffered, request_method, max_body_bytes)
}

/// Reads a complete response from a buffered HTTP/1.1 reader.
///
/// # Errors
/// See [`read_response`].
pub fn read_response_from<R: Read>(
    reader: &mut Http1Reader<R>,
    request_method: &str,
    max_body_bytes: u64,
) -> Result<Response, Http1Error> {
    let mut informational = Vec::new();
    let head = loop {
        let candidate = reader.read_response_head()?;
        if matches!(candidate.status, 100..=199) && candidate.status != 101 {
            informational.push(candidate);
            continue;
        }
        break candidate;
    };

    let framing = if request_method.eq_ignore_ascii_case("head") {
        BodyFraming::None
    } else {
        response_body_framing(&head)?
    };

    match framing {
        BodyFraming::None => Ok(Response {
            head,
            informational,
            body: Vec::new(),
            trailers: None,
        }),
        BodyFraming::Fixed(length) => {
            if length > max_body_bytes {
                return Err(Http1Error::BodyTooLarge);
            }
            let len = usize::try_from(length).map_err(|_| Http1Error::BodyTooLarge)?;
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body)?;
            Ok(Response {
                head,
                informational,
                body,
                trailers: None,
            })
        }
        BodyFraming::Chunked => {
            let mut decoder = ChunkedDecoder::with_limit(max_body_bytes);
            let mut body = Vec::new();
            let mut trailers = None;
            let mut finished = false;
            let mut buf = [0u8; 8192];
            while !finished {
                let read = reader.read_some(&mut buf)?;
                if read == 0 {
                    return Err(Http1Error::UnexpectedEof);
                }
                let output = decoder.push(buf.get(..read).unwrap_or_default(), false)?;
                body.extend_from_slice(&output.data);
                if output.finished {
                    finished = true;
                    trailers = output.trailers;
                }
            }
            // RFC 9112 §6.1: preserve any bytes read past the terminal chunk
            // ahead of existing pending bytes for keep-alive / pipelining.
            let trailing = decoder.take_trailing_bytes();
            if !trailing.is_empty() {
                reader.pending.splice(0..0, trailing);
            }
            Ok(Response {
                head,
                informational,
                body,
                trailers,
            })
        }
        BodyFraming::CloseDelimited => {
            let mut body = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let read = reader.read_some(&mut buf)?;
                if read == 0 {
                    break;
                }
                let new_len = u64::try_from(body.len().saturating_add(read))
                    .map_err(|_| Http1Error::BodyTooLarge)?;
                if new_len > max_body_bytes {
                    return Err(Http1Error::BodyTooLarge);
                }
                body.extend_from_slice(buf.get(..read).unwrap_or_default());
            }
            Ok(Response {
                head,
                informational,
                body,
                trailers: None,
            })
        }
    }
}

/// Writes a request head and body to a blocking stream.
///
/// Spec: RFC 9112 §3 and §6.
///
/// # Errors
/// Returns I/O errors from the underlying stream.
pub fn write_request<W: Write>(
    writer: &mut W,
    head: &RequestHead,
    body: &[u8],
) -> Result<(), Http1Error> {
    writer.write_all(&serialize_request_head(head))?;
    writer.write_all(body)?;
    writer.flush()?;
    Ok(())
}

/// Encodes a body using chunked transfer coding, including the terminal zero chunk.
///
/// Spec: RFC 9112 §7.1.
#[must_use]
pub fn encode_chunked_body(body: &[u8], chunk_size: usize) -> Vec<u8> {
    let effective_size = chunk_size.max(1);
    let mut out = Vec::new();
    for chunk in body.chunks(effective_size) {
        out.extend_from_slice(format!("{:X}\r\n", chunk.len()).as_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

/// Partition-aware pool of reusable blocking HTTP/1.1 TCP connections.
///
/// The pool is intentionally conservative: only complete, non-error, non-`close`
/// response connections should be returned to it by callers. TLS and proxy wrapping are
/// represented in [`ConnectionKey`], while this concrete type owns plaintext `TcpStream`s.
#[derive(Debug, Default)]
pub struct Http1ConnectionPool {
    idle: HashMap<ConnectionKey, VecDeque<TcpStream>>,
    max_idle_per_key: usize,
}

impl Http1ConnectionPool {
    /// Creates a pool with an explicit per-key idle bound.
    #[must_use]
    pub fn new(max_idle_per_key: usize) -> Self {
        Self {
            idle: HashMap::new(),
            max_idle_per_key,
        }
    }

    /// Takes an idle connection for `key` if one exists.
    pub fn take(&mut self, key: &ConnectionKey) -> Option<TcpStream> {
        let queue = self.idle.get_mut(key)?;
        let stream = queue.pop_front();
        if queue.is_empty() {
            self.idle.remove(key);
        }
        stream
    }

    /// Returns a reusable stream to the pool. Excess streams are dropped and closed.
    pub fn insert(&mut self, key: ConnectionKey, stream: TcpStream) {
        let queue = self.idle.entry(key).or_default();
        if queue.len() < self.max_idle_per_key {
            queue.push_back(stream);
        }
    }

    /// Number of idle streams across all partitions.
    #[must_use]
    pub fn idle_len(&self) -> usize {
        self.idle.values().map(VecDeque::len).sum()
    }

    /// Removes every idle connection in one partition or globally when `key` is `None`.
    pub fn clear(&mut self, key: Option<&ConnectionKey>) {
        if let Some(key) = key {
            self.idle.remove(key);
        } else {
            self.idle.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    use super::*;

    #[test]
    fn parses_and_serializes_request_head() -> Result<(), Http1Error> {
        let mut headers = Headers::new();
        headers.append_str("Host", "example.com")?;
        headers.append_str("Accept", "*/*")?;
        let head = request_head("GET", "/x?y=1", HttpVersion::Http11, headers)?;
        let wire = serialize_request_head(&head);
        let parsed = parse_request_head(&wire)?;
        assert!(parsed.is_some());
        if let Some((parsed, consumed)) = parsed {
            assert_eq!(parsed, head);
            assert_eq!(consumed, wire.len());
        }
        assert!(parse_request_head(b"GET / HTTP/1.1\r\nHost:x\r\n folded\r\n\r\n").is_err());
        assert!(parse_request_head(b"GET / HTTP/1.1\r\nBad Name: x\r\n\r\n").is_err());
        Ok(())
    }

    #[test]
    fn parses_response_head_and_rejects_bad_status() -> Result<(), Http1Error> {
        let input = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi";
        let parsed = parse_response_head(input)?;
        assert!(parsed.is_some());
        if let Some((head, consumed)) = parsed {
            assert_eq!(head.status, 200);
            assert_eq!(head.headers.content_length(), Ok(Some(2)));
            assert_eq!(consumed, input.len() - 2);
        }
        assert!(parse_response_head(b"HTTP/1.1 20X OK\r\n\r\n").is_err());
        Ok(())
    }

    #[test]
    fn decodes_chunked_across_byte_boundaries_with_trailers() -> Result<(), Http1Error> {
        let wire = b"4;ext=x\r\nWiki\r\n5\r\npedia\r\n0\r\nX-Checksum: abc\r\n\r\n";
        let mut decoder = ChunkedDecoder::new();
        let mut data = Vec::new();
        let mut finished = false;
        let mut trailers = None;
        for byte in wire {
            let output = decoder.push(&[*byte], false)?;
            data.extend_from_slice(&output.data);
            finished |= output.finished;
            if output.trailers.is_some() {
                trailers = output.trailers;
            }
        }
        assert_eq!(data, b"Wikipedia");
        assert!(finished);
        assert!(trailers.is_some_and(|trailer| trailer.contains("x-checksum")));
        Ok(())
    }

    #[test]
    fn rejects_bad_chunk_terminator_and_size() {
        let mut decoder = ChunkedDecoder::new();
        assert!(matches!(
            decoder.push(b"1\r\naXX", true),
            Err(Http1Error::InvalidChunkTerminator | Http1Error::UnexpectedEof)
        ));

        let mut invalid = ChunkedDecoder::new();
        assert!(matches!(
            invalid.push(b"Z\r\n", false),
            Err(Http1Error::InvalidChunkSize)
        ));
    }

    #[test]
    fn encodes_chunked_body_as_valid_wire_format() -> Result<(), Http1Error> {
        let encoded = encode_chunked_body(b"Wikipedia", 4);
        let mut decoder = ChunkedDecoder::new();
        let output = decoder.push(&encoded, true)?;
        assert_eq!(output.data, b"Wikipedia");
        assert!(output.finished);
        Ok(())
    }

    #[test]
    fn live_loopback_http1_round_trip() -> Result<(), Box<dyn Error + Send + Sync>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let server = thread::spawn(move || -> Result<(), Box<dyn Error + Send + Sync>> {
            let (mut stream, _) = listener.accept()?;
            let mut received = Vec::new();
            let mut byte = [0u8; 1];
            while !received.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => received.push(byte[0]),
                    Err(err) => return Err(Box::new(err)),
                }
            }
            let body = b"aux-http1-live";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes())?;
            stream.write_all(body)?;
            stream.flush()?;
            Ok(())
        });

        let mut client = TcpStream::connect(address)?;
        let mut headers = Headers::new();
        headers.append_str("Host", "loopback")?;
        headers.append_str("Connection", "close")?;
        let head = request_head("GET", "/live", HttpVersion::Http11, headers)?;
        write_request(&mut client, &head, b"")?;
        let response = read_response(&mut client, "GET", 1024)?;
        assert_eq!(response.head.status, 200);
        assert_eq!(response.body, b"aux-http1-live");
        server
            .join()
            .map_err(|_| io::Error::other("HTTP/1.1 loopback server panicked"))??;
        Ok(())
    }

    #[test]
    fn empty_reason_phrase_is_legal_rfc9112() {
        // RFC 9112 §4: status-line = HTTP-version SP status-code SP [ reason-phrase ]
        // A completely empty reason phrase after the mandatory SP is valid.
        let parsed = parse_response_head(b"HTTP/1.1 200 \r\nContent-Length: 0\r\n\r\n");
        assert_eq!(
            parsed
                .ok()
                .flatten()
                .map(|(head, _)| (head.status, head.reason)),
            Some((200, String::new())),
            "empty reason phrase must parse"
        );
    }

    #[test]
    fn reason_phrase_still_validates_control_characters() {
        // Adversarial: a reason containing raw control bytes must remain rejected.
        assert!(parse_response_head(b"HTTP/1.1 200 bad\x01reason\r\n\r\n\r\n").is_err());
        // Missing the SP before the reason position entirely stays rejected.
        assert!(parse_response_head(b"HTTP/1.1 200\r\n\r\n\r\n").is_err());
        // Truncated digit run stays rejected.
        assert!(parse_response_head(b"HTTP/1.1 20 \r\n\r\n\r\n").is_err());
    }

    #[test]
    fn bare_cr_is_not_a_line_terminator() {
        // RFC 9112 §5 smuggling regression: `\rX-Injected:` must never split a
        // header line — bare CR is invalid data, not a boundary. The previous
        // parser treated it as one, desynchronizing intermediaries.
        let raw = b"HTTP/1.1 200 OK\rX-Injected: yes\r\nContent-Length: 0\r\n\r\n";
        assert!(parse_response_head(raw).is_err());
        // `\r\r\n` (bare CR adjacent to a real CRLF) is likewise rejected.
        let raw2 = b"HTTP/1.1 200 OK\r\nX-A: b\r\r\nContent-Length: 0\r\n\r\n";
        assert!(parse_response_head(raw2).is_err());
        // Legal CRLF-only heads still parse.
        let ok = parse_response_head(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        assert!(ok.is_ok_and(|o| o.is_some()));
    }

    #[test]
    fn te_and_cl_simultaneously_rejected_per_rfc9112() -> Result<(), HeaderError> {
        let mut headers = Headers::new();
        headers.append_str("transfer-encoding", "chunked")?;
        headers.append_str("content-length", "5")?;
        let head = ResponseHead {
            version: HttpVersion::Http11,
            status: 200,
            reason: "OK".to_owned(),
            headers,
        };
        assert!(matches!(
            response_body_framing(&head),
            Err(Http1Error::ConflictingLength)
        ));
        Ok(())
    }

    #[test]
    fn chunk_extension_bare_cr_and_nul_rejected() {
        let mut dec = ChunkedDecoder::new();
        assert!(matches!(
            dec.push(b"5;ext=\rsmug\r\nhello\r\n0\r\n\r\n", true),
            Err(Http1Error::InvalidChunkSize)
        ));
        let mut dec2 = ChunkedDecoder::new();
        assert!(matches!(
            dec2.push(b"5;ext=\0bad\r\nhello\r\n0\r\n\r\n", true),
            Err(Http1Error::InvalidChunkSize)
        ));
    }

    #[test]
    fn chunked_keep_alive_preserves_pipelined_second_response() -> Result<(), Http1Error> {
        let wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi";
        let mut reader = Http1Reader::new(io::Cursor::new(wire.as_slice()));
        let r1 = read_response_from(&mut reader, "GET", 1024)?;
        let r2 = read_response_from(&mut reader, "GET", 1024)?;
        assert_eq!(r1.body, b"hello");
        assert_eq!(r2.body, b"hi");
        Ok(())
    }

    #[test]
    fn large_single_header_within_section_limit_parses() -> Result<(), Http1Error> {
        let long_csp = "default-src 'self'; ".repeat(600); // > 8192 bytes, < 64 KiB
        let raw = format!("HTTP/1.1 200 OK\r\nContent-Security-Policy: {long_csp}\r\n\r\n");
        let parsed = parse_response_head(raw.as_bytes())?.ok_or(Http1Error::InvalidHeaderLine)?;
        assert_eq!(parsed.0.status, 200);
        assert!(parsed.0.headers.get("content-security-policy").is_some());
        Ok(())
    }
}
