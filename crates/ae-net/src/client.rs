//! Blocking HTTP client integration: partitioned connection pool, protocol
//! selection (HTTP/1.1 and clean-room HTTP/2), TLS termination, HSTS upgrades,
//! cookie/cache integration, reputation hook, redirect handling, and per-stage
//! wall-clock budgets ([`Timeouts`]) so no fetch can block indefinitely.
//!
//! This is the embedder-facing network API for Tier 0. It deliberately uses
//! blocking I/O because the workspace has no async runtime yet; the connection
//! pool and protocol state machines are runtime-agnostic and will be driven by
//! the runtime lane when it lands. H2 multiplexing is therefore serialized per
//! connection here (correct, if not parallel); the pool reuses connections
//! across requests per SPEC §6 keying.
//!
//! Spec: RFC 9110/9112/9113, Fetch §4.1 (request termination), SPEC.md §6
//! (partitioned networking).

// The client traces protocol selection, TLS, and every per-stage budget to
// stderr while the network lane is under construction; `print_stderr` is denied
// workspace-wide, so the trace calls are allowed here rather than removed.
#![allow(clippy::print_stderr)]

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ae_base::SiteKey;
use ae_base::phase_trace::{self, Phase};
use ae_url::{Origin, Url};
use rustls::{ClientConnection, StreamOwned};

use crate::cache::{
    CacheDecision, CacheEntry, CachedResponse, HttpCache, PartialCacheView, freshness_lifetime,
    is_partial_storable, is_storable, is_storable_with_validators, now_unix,
    partial_response_store_allowed,
};
use crate::cookies::CookieStore;
use crate::h2::{
    CLIENT_INITIAL_CONN_WINDOW, CLIENT_INITIAL_STREAM_WINDOW, H2Connection, H2Event,
    request_headers,
};
use crate::headers::{HeaderName, Headers};
use crate::hpack::HpackField;
use crate::partition::{ConnectionKey, NetworkPartitionKey};
use crate::range::{
    ByteRange, ByteRangePart, ByteRangeResolution, RangeRequest, format_content_range,
    format_unsatisfied_range, parse_multipart_byteranges, parse_range_header, resolve_byte_ranges,
    serialize_multipart_byteranges,
};
use crate::reputation::{ReputationVerdict, UrlReputationDelegate};
use crate::security::{ClearSiteData, HstsStore, is_potentially_trustworthy_host};
use crate::tls::{self, ALPN_H2, ALPN_HTTP11};
use crate::ua::UserAgent;

/// Default `Accept` header for document-like retrievals, sourced directly from
/// `ae-codec` so Aux advertises only image formats it can actually decode.
///
/// Spec: RFC 9110 §12.5.1 (`Accept`).
use ae_codec::DOCUMENT_ACCEPT;

/// `Accept-Language` value sent with document-like requests. It is the
/// Chromium default and the only language preference this client currently
/// expresses.
///
/// Spec: RFC 9110 §12.5.4 (`Accept-Language`).
const DOCUMENT_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

/// `Accept-Encoding` value advertising the RFC 9110 content codings decoded
/// transparently by [`ae_codec`].
const DEFAULT_ACCEPT_ENCODING: &str = "gzip, deflate, br";

/// Hard cap on decompressed HTTP response payload bytes (256 MiB).
const MAX_DECODED_BODY_BYTES: usize = 256 * 1024 * 1024;

/// Whether `method` names a document-like retrieval (`GET` or `HEAD`).
///
/// These are the methods the shell uses to load documents and their
/// subresources, so they receive the browser navigation `Accept` range list.
fn is_document_like(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD")
}

/// Content-negotiation defaults not already chosen by the caller.
///
/// An explicit [`FetchRequest::headers`] entry always wins: the default for a
/// field is withheld when the request already carries it, so exactly one value
/// reaches the wire.
pub(crate) fn negotiation_defaults(
    method: &str,
    headers: &Headers,
) -> Vec<(&'static str, &'static str)> {
    let document_like = is_document_like(method);
    let mut defaults = Vec::new();
    if !headers.contains("accept") {
        let accept = if document_like {
            DOCUMENT_ACCEPT
        } else {
            "*/*"
        };
        defaults.push(("accept", accept));
    }
    if document_like && !headers.contains("accept-language") {
        defaults.push(("accept-language", DOCUMENT_ACCEPT_LANGUAGE));
    }
    if !headers.contains("accept-encoding") {
        // Byte ranges are defined over the selected representation data,
        // including any content coding (RFC 9110 §14.1.2). When the caller
        // asks for a byte range, advertise identity by default so the offsets
        // refer to the bytes this client decodes and stores; an explicit
        // Accept-Encoding from the caller still wins.
        let accept_encoding = if method.eq_ignore_ascii_case("GET") && headers.contains("range") {
            "identity"
        } else {
            DEFAULT_ACCEPT_ENCODING
        };
        defaults.push(("accept-encoding", accept_encoding));
    }
    defaults
}

pub(crate) fn content_codings(headers: &Headers) -> Vec<String> {
    headers
        .get_all("content-encoding")
        .into_iter()
        .filter_map(crate::headers::HeaderValue::as_str)
        .flat_map(|v| v.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty() && token != "identity")
        .collect()
}

pub(crate) fn decode_body_codings(
    codings: &[String],
    mut decoded: Vec<u8>,
) -> Result<Vec<u8>, ClientError> {
    for coding in codings.iter().rev() {
        decoded = match coding.as_str() {
            "gzip" | "x-gzip" => ae_codec::inflate_gzip(&decoded, MAX_DECODED_BODY_BYTES)
                .map_err(|e| ClientError::ContentDecoding(format!("gzip decode: {e}")))?,
            "deflate" => ae_codec::inflate_http_deflate(&decoded, MAX_DECODED_BODY_BYTES)
                .map_err(|e| ClientError::ContentDecoding(format!("deflate decode: {e}")))?,
            "br" => ae_codec::decompress_brotli(&decoded, MAX_DECODED_BODY_BYTES)
                .map_err(|e| ClientError::ContentDecoding(format!("brotli decode: {e}")))?,
            other => {
                return Err(ClientError::ContentDecoding(format!(
                    "unsupported content-encoding {other}"
                )));
            }
        };
    }
    Ok(decoded)
}

fn decode_content_encoding(method: &str, response: &mut FetchResponse) -> Result<(), ClientError> {
    let codings = content_codings(&response.headers);
    if codings.is_empty() {
        return Ok(());
    }
    if !method.eq_ignore_ascii_case("HEAD") && !response.body.is_empty() {
        let raw = std::mem::take(&mut response.body);
        response.body = decode_body_codings(&codings, raw)?;
    }
    if let Ok(ce) = crate::headers::HeaderName::new("content-encoding") {
        response.headers.remove(&ce);
    }
    if let Ok(cl) = crate::headers::HeaderName::new("content-length") {
        response.headers.remove(&cl);
    }
    Ok(())
}

/// Builds a response served from a stored cache entry, generating the `Age`
/// header required by RFC 9111 §4 (replacing any stored value).
fn cached_response(url: &str, entry: &CachedResponse, now_unix: u64) -> FetchResponse {
    let mut headers = entry.headers.clone();
    let age = entry.current_age(now_unix).to_string();
    drop(headers.set_str("age", &age));
    FetchResponse {
        url: url.to_owned(),
        status: entry.status,
        status_text: String::new(),
        headers,
        body: entry.body.to_vec(),
        protocol: NegotiatedProtocol::Http11,
        from_cache: true,
        redirected: false,
        redirect_chain: Vec::new(),
    }
}

/// Parsed `Range` header from the caller's request.
///
/// RFC 9110 §14.2: GET is the only method for which range handling is defined;
/// a malformed field or one with an unsupported range unit is ignored by a
/// server/cache (serving the full representation), while a valid `bytes` range
/// set is resolved against the representation.
#[derive(Debug, Clone)]
enum RequestedRange {
    None,
    Ignore,
    Bytes(RangeRequest),
}

fn parse_request_range(request: &FetchRequest) -> RequestedRange {
    if !request.method.eq_ignore_ascii_case("GET") {
        return RequestedRange::None;
    }
    let values: Vec<&str> = request
        .headers
        .get_all("range")
        .into_iter()
        .filter_map(crate::headers::HeaderValue::as_str)
        .collect();
    if values.is_empty() {
        return RequestedRange::None;
    }
    if values.len() > 1 {
        return RequestedRange::Ignore;
    }
    match parse_range_header(values[0]) {
        Ok(parsed) if parsed.unit == "bytes" => RequestedRange::Bytes(parsed),
        _ => RequestedRange::Ignore,
    }
}

fn set_wire_header(headers: &mut Headers, name: &str, value: &str) {
    if let Ok(field) = HeaderName::new(name) {
        drop(headers.set_str(field.as_str(), value));
    }
}

fn remove_wire_header(headers: &mut Headers, name: &str) {
    if let Ok(field) = HeaderName::new(name) {
        headers.remove(&field);
    }
}

fn has_non_identity_content_encoding(headers: &Headers) -> bool {
    headers
        .get_all("content-encoding")
        .into_iter()
        .filter_map(crate::headers::HeaderValue::as_str)
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|token| !token.is_empty() && !token.eq_ignore_ascii_case("identity"))
}

fn slice_bytes(body: &[u8], range: ByteRange) -> Option<Vec<u8>> {
    let start = usize::try_from(range.first).ok()?;
    let len = usize::try_from(range.len()).ok()?;
    let end = start.checked_add(len)?;
    body.get(start..end).map(<[u8]>::to_vec)
}

fn choose_multipart_boundary(parts: &[Vec<u8>]) -> String {
    let mut suffix = 0u32;
    loop {
        let boundary = if suffix == 0 {
            "aux_byteranges_boundary".to_owned()
        } else {
            format!("aux_byteranges_boundary_{suffix}")
        };
        let needle = boundary.as_bytes();
        if !parts
            .iter()
            .any(|part| part.windows(needle.len()).any(|window| window == needle))
        {
            return boundary;
        }
        suffix = suffix.wrapping_add(1);
    }
}

fn range_base_headers(source: &Headers) -> Headers {
    let mut headers = source.clone();
    for name in [
        "content-length",
        "content-range",
        "content-encoding",
        "transfer-encoding",
    ] {
        remove_wire_header(&mut headers, name);
    }
    headers
}

/// Builds a 206 response from stored representation metadata and already
/// resolved byte ranges/parts.
///
/// Spec: RFC 9110 §14.4 (Content-Range), §14.6 and §15.3.7.2
/// (multipart/byteranges), §15.3.7.1 (single part).
fn build_range_response(
    url: &str,
    source_headers: &Headers,
    complete_length: u64,
    ranges: &[ByteRange],
    parts: Vec<Vec<u8>>,
    age_secs: Option<u64>,
    from_cache: bool,
) -> FetchResponse {
    let mut headers = range_base_headers(source_headers);
    if let Some(age) = age_secs {
        set_wire_header(&mut headers, "age", &age.to_string());
    }
    let body = if ranges.len() == 1 {
        let range = ranges
            .first()
            .copied()
            .unwrap_or(ByteRange { first: 0, last: 0 });
        let part = parts.into_iter().next().unwrap_or_default();
        set_wire_header(
            &mut headers,
            "content-range",
            &format_content_range(range, complete_length),
        );
        set_wire_header(&mut headers, "content-length", &part.len().to_string());
        part
    } else {
        let content_type = source_headers
            .get("content-type")
            .and_then(crate::headers::HeaderValue::as_str)
            .map(str::to_owned);
        let boundary = choose_multipart_boundary(&parts);
        set_wire_header(
            &mut headers,
            "content-type",
            &format!("multipart/byteranges; boundary={boundary}"),
        );
        let body_parts: Vec<ByteRangePart<'_>> = ranges
            .iter()
            .zip(parts.iter())
            .map(|(range, body)| ByteRangePart {
                range: *range,
                content_type: content_type.as_deref(),
                body: body.as_slice(),
            })
            .collect();
        let body = serialize_multipart_byteranges(&boundary, complete_length, &body_parts);
        set_wire_header(&mut headers, "content-length", &body.len().to_string());
        body
    };
    FetchResponse {
        url: url.to_owned(),
        status: 206,
        status_text: String::new(),
        headers,
        body,
        protocol: NegotiatedProtocol::Http11,
        from_cache,
        redirected: false,
        redirect_chain: Vec::new(),
    }
}

/// Builds a 416 Range Not Satisfiable response for a known complete length.
///
/// Spec: RFC 9110 §15.5.17 — SHOULD send `Content-Range: bytes */complete-length`.
fn range_not_satisfiable_response(
    url: &str,
    source_headers: &Headers,
    complete_length: u64,
    age_secs: Option<u64>,
    from_cache: bool,
) -> FetchResponse {
    let mut headers = source_headers.clone();
    for name in [
        "content-length",
        "content-type",
        "content-range",
        "content-encoding",
        "transfer-encoding",
    ] {
        remove_wire_header(&mut headers, name);
    }
    set_wire_header(
        &mut headers,
        "content-range",
        &format_unsatisfied_range(complete_length),
    );
    set_wire_header(&mut headers, "content-length", "0");
    if let Some(age) = age_secs {
        set_wire_header(&mut headers, "age", &age.to_string());
    }
    FetchResponse {
        url: url.to_owned(),
        status: 416,
        status_text: String::new(),
        headers,
        body: Vec::new(),
        protocol: NegotiatedProtocol::Http11,
        from_cache,
        redirected: false,
        redirect_chain: Vec::new(),
    }
}

/// Applies a caller Range request to a stored complete response, or returns the
/// unchanged cached response when the Range field is absent/ignored.
///
/// Spec: RFC 9111 §4 (constructing responses from caches) and RFC 9110 §14
/// (serving byte ranges from a complete selected representation).
fn cached_entry_response(
    url: &str,
    entry: &CachedResponse,
    requested: &RequestedRange,
    now_unix: u64,
    from_cache: bool,
) -> FetchResponse {
    if entry.status == 200
        && let RequestedRange::Bytes(range_request) = requested
        && let Ok(complete_length) = u64::try_from(entry.body.len())
    {
        match resolve_byte_ranges(range_request, complete_length) {
            ByteRangeResolution::Satisfiable(ranges) => {
                let parts: Option<Vec<Vec<u8>>> = ranges
                    .iter()
                    .map(|range| slice_bytes(&entry.body, *range))
                    .collect();
                if let Some(parts) = parts {
                    return build_range_response(
                        url,
                        &entry.headers,
                        complete_length,
                        &ranges,
                        parts,
                        Some(entry.current_age(now_unix)),
                        from_cache,
                    );
                }
            }
            ByteRangeResolution::Unsatisfiable => {
                return range_not_satisfiable_response(
                    url,
                    &entry.headers,
                    complete_length,
                    Some(entry.current_age(now_unix)),
                    from_cache,
                );
            }
            ByteRangeResolution::UnsupportedUnit => {}
        }
    }
    let mut response = cached_response(url, entry, now_unix);
    response.from_cache = from_cache;
    response
}

/// Serves a caller Range request wholly within stored incomplete (206)
/// content.
///
/// Spec: RFC 9111 §3.3 — a cache MUST NOT use an incomplete response to answer
/// requests unless the request is partial and specifies a range wholly within
/// the incomplete response; the response MUST be marked 206.
fn cached_partial_range_response(
    url: &str,
    view: &PartialCacheView,
    requested: &RequestedRange,
    now_unix: u64,
) -> Option<FetchResponse> {
    let RequestedRange::Bytes(range_request) = requested else {
        return None;
    };
    let complete_length = view.complete_length;
    let age = Some(view.meta.current_age(now_unix));
    match resolve_byte_ranges(range_request, complete_length) {
        ByteRangeResolution::Unsatisfiable => Some(range_not_satisfiable_response(
            url,
            &view.meta.headers,
            complete_length,
            age,
            true,
        )),
        ByteRangeResolution::Satisfiable(ranges) => {
            let mut parts = Vec::with_capacity(ranges.len());
            for range in &ranges {
                parts.push(view.slice(*range)?);
            }
            Some(build_range_response(
                url,
                &view.meta.headers,
                complete_length,
                &ranges,
                parts,
                age,
                true,
            ))
        }
        ByteRangeResolution::UnsupportedUnit => None,
    }
}

fn combined_request_cache_control(headers: &Headers) -> Option<String> {
    let values: Vec<&str> = headers
        .get_all("cache-control")
        .into_iter()
        .filter_map(crate::headers::HeaderValue::as_str)
        .collect();
    if values.is_empty() {
        None
    } else {
        Some(values.join(", "))
    }
}

fn is_multipart_byteranges(headers: &Headers) -> bool {
    headers
        .get("content-type")
        .and_then(crate::headers::HeaderValue::as_str)
        .and_then(crate::mime::MimeType::parse)
        .is_some_and(|mime| {
            mime.type_name == "multipart"
                && matches!(mime.subtype.as_str(), "byteranges" | "x-byteranges")
        })
}

/// Fields HTTP/2 forbids on the wire because they are connection-specific.
///
/// A caller-supplied field that is legal in HTTP/1.1 must not be forwarded
/// verbatim when the connection negotiates HTTP/2.
///
/// Spec: RFC 9113 §8.2.2 (connection-specific header fields).
fn is_h2_forbidden_field(name: &str) -> bool {
    matches!(
        name,
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
    )
}

/// Errors surfaced by the client API.
#[derive(Debug)]
pub enum ClientError {
    /// URL parse or same-origin policy error.
    InvalidUrl(String),
    /// Non-HTTP(S) URL scheme (either initial target or redirect target).
    UnsupportedScheme(String),
    /// TCP/connectivity failure.
    Transport(String),
    /// HTTP/1.1 protocol error.
    Http1(crate::http1::Http1Error),
    /// HTTP/2 protocol error.
    Http2(crate::h2::H2Error),
    /// Response `Content-Encoding` decoding failed or was unsupported (RFC 9110 §8.4).
    ContentDecoding(String),
    /// Reputation delegate blocked the URL.
    BlockedByReputation,
    /// The target is in a less public address space than the request may
    /// reach (WICG Private Network Access). Names the target's space.
    AddressSpaceBlocked(crate::address::AddressSpace),
    /// Too many redirects (WHATWG Fetch §4.4).
    RedirectLimit,
    /// Redirect refused because `RedirectMode::Error` was requested (WHATWG Fetch §4.4).
    RedirectBlocked,
    /// A [`Timeouts`] budget expired.
    Timeout(TimeoutStage),
    /// TLS-specific failure.
    Tls(crate::tls::AuxTlsError),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(m) => write!(f, "invalid URL: {m}"),
            Self::UnsupportedScheme(scheme) => write!(f, "unsupported scheme: {scheme}"),
            Self::Transport(m) => write!(f, "transport error: {m}"),
            Self::Http1(e) => write!(f, "HTTP/1.1 error: {e}"),
            Self::Http2(e) => write!(f, "HTTP/2 error: {e}"),
            Self::ContentDecoding(m) => write!(f, "content decoding error: {m}"),
            Self::BlockedByReputation => f.write_str("blocked by URL reputation verdict"),
            Self::AddressSpaceBlocked(space) => {
                write!(f, "blocked from the {space:?} address space")
            }
            Self::RedirectLimit => f.write_str("redirect limit exceeded"),
            Self::RedirectBlocked => f.write_str("redirect blocked by redirect mode 'error'"),
            Self::Timeout(stage) => write!(f, "network timeout during {stage}"),
            Self::Tls(e) => write!(f, "TLS error: {e}"),
        }
    }
}
impl std::error::Error for ClientError {}

/// Which [`Timeouts`] budget expired.
///
/// Spec: Fetch §4.1 and §7.2 (`consume body` abort steps) — a fetch is
/// terminated when its connect, read, write, or overall budget expires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutStage {
    /// TCP connect or TLS handshake did not complete in time.
    Connect,
    /// The peer stopped sending before the message completed.
    Read,
    /// The peer stopped accepting request bytes.
    Write,
    /// The whole fetch (including redirects) exceeded its budget.
    Total,
}

impl fmt::Display for TimeoutStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "connect",
            Self::Read => "read",
            Self::Write => "write",
            Self::Total => "total budget",
        })
    }
}

/// Wall-clock budgets applied to every fetch.
///
/// A fetch is a sequence of blocking operations, so each stage needs its own
/// bound. `total` bounds the whole sequence, including every redirect hop: it
/// is re-checked before each hop, before each connect, and on every response
/// read, so a trickling body cannot outlive it. The one documented overshoot is
/// a single request-body write, which is bounded per syscall by `write`.
///
/// Spec: Fetch §4.1 (request termination) and RFC 9110 §9.1 (idempotent
/// retry safety — an expired deadline must never be retried implicitly).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// TCP connect plus TLS handshake budget.
    pub connect: Duration,
    /// Per-read budget while waiting for response bytes.
    pub read: Duration,
    /// Per-write budget while sending request bytes.
    pub write: Duration,
    /// Whole-fetch budget across redirects; `None` disables the total bound.
    pub total: Option<Duration>,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(30),
            read: Duration::from_secs(30),
            write: Duration::from_secs(30),
            total: Some(Duration::from_secs(120)),
        }
    }
}

impl Timeouts {
    /// Budgets that never expire: blocks until the peer or OS gives up.
    ///
    /// This is intended for embedder-controlled loopback transports and for
    /// reproducing legacy blocking behaviour; it is never a safe default.
    #[must_use]
    pub const fn unbounded() -> Self {
        Self {
            connect: Duration::from_hours(24),
            read: Duration::from_hours(24),
            write: Duration::from_hours(24),
            total: None,
        }
    }
}

/// Whether an I/O error is a socket deadline rather than a transport failure.
fn io_expired(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Which protocol served the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NegotiatedProtocol {
    /// HTTP/1.1 over cleartext or TLS.
    Http11,
    /// HTTP/2 over TLS or cleartext (h2c not implemented).
    Http2,
}

/// WHATWG Fetch §2.2.5 redirect handling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RedirectMode {
    /// Follow HTTP redirects up to `max_redirects` (default).
    #[default]
    Follow,
    /// Treat any HTTP redirect response as a network error.
    Error,
    /// Return the raw redirect response without following `Location`.
    Manual,
}

/// A client request.
#[derive(Debug, Clone)]
pub struct FetchRequest {
    /// Absolute http(s) URL.
    pub url: String,
    /// Method token (default GET).
    pub method: String,
    /// Additional request headers.
    pub headers: Headers,
    /// Request body bytes.
    pub body: Vec<u8>,
    /// SPEC §6 partition key.
    pub partition: NetworkPartitionKey,
    /// Whether to include credentials (cookies) cross-site.
    pub include_credentials: bool,
    /// Top-level-navigation flag for SameSite=Lax.
    pub is_top_level_navigation: bool,
    /// Initiating client origin used to compute cookie same-site state.
    /// Defaults to `None` (treated as cross-site).
    ///
    /// Spec: RFC 6265bis §5.2.
    pub client_origin: Option<Origin>,
    /// Schemeful sites of ancestor frames between the top-level document and
    /// the requesting frame.
    ///
    /// Spec: RFC 6265bis §5.2.1.
    pub ancestor_frame_sites: Vec<SiteKey>,
    /// Redirect mode (`Follow`, `Error`, `Manual`).
    pub redirect_mode: RedirectMode,
}

impl FetchRequest {
    /// Minimal GET constructor.
    #[must_use]
    pub fn get(url: &str, partition: NetworkPartitionKey) -> Self {
        Self {
            url: url.to_owned(),
            method: "GET".to_owned(),
            headers: Headers::new(),
            body: Vec::new(),
            partition,
            include_credentials: true,
            is_top_level_navigation: false,
            client_origin: None,
            ancestor_frame_sites: Vec::new(),
            redirect_mode: RedirectMode::Follow,
        }
    }
}

/// Computes RFC 6265bis §5.2 same-site state via the single `NetworkService`
/// cookie implementation.
fn is_same_site_for_cookies(request: &FetchRequest, target: &Url) -> bool {
    crate::service::is_same_site_for_cookies(
        &request.partition,
        request.client_origin.as_ref(),
        &request.ancestor_frame_sites,
        target,
    )
}

/// A client response.
#[derive(Debug, Clone)]
pub struct FetchResponse {
    /// Final URL after redirects.
    pub url: String,
    /// Status code.
    pub status: u16,
    /// HTTP reason phrase (empty on HTTP/2).
    pub status_text: String,
    /// Response headers.
    pub headers: Headers,
    /// Decoded body.
    pub body: Vec<u8>,
    /// Protocol that served the response.
    pub protocol: NegotiatedProtocol,
    /// Whether the response came from the partitioned cache.
    pub from_cache: bool,
    /// Whether one or more redirects were followed.
    pub redirected: bool,
    /// Sequence of redirect target URLs followed in order (empty when not redirected).
    pub redirect_chain: Vec<String>,
}

/// One pooled transport: plaintext or TLS stream over TCP.
#[derive(Debug)]
enum Transport {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Transport {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.write_all(buf),
            Self::Tls(s) => s.write_all(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
    /// Applies socket deadlines to the underlying TCP socket.
    ///
    /// TLS records are buffered by `rustls`, so a deadline that expires
    /// mid-record surfaces as `WouldBlock` on the next read; the half-read
    /// record stays inside the connection state and the connection is dropped
    /// by the caller, never re-pooled.
    fn set_timeouts(&self, read: Duration, write: Duration) {
        let socket = match self {
            Self::Plain(s) => s,
            Self::Tls(s) => &s.sock,
        };
        drop(socket.set_read_timeout(Some(read)));
        drop(socket.set_write_timeout(Some(write)));
    }
}

/// Pooled connection state (opaque; internals are crate-private).
#[derive(Debug)]
pub struct PooledConnection(PooledConnectionInner);

#[derive(Debug)]
enum PooledConnectionInner {
    /// HTTP/1.1 connection — serial request/response, one at a time.
    H1 { transport: Transport },
    /// HTTP/2 connection — multiplexed state machine + transport.
    H2 {
        transport: Transport,
        connection: Box<H2Connection>,
    },
}

/// Partitioned connection pool. Connections are keyed per SPEC §6 and never
/// cross partitions, sites, or proxy identities.
#[derive(Debug, Default)]
pub struct ConnectionPool {
    connections: HashMap<ConnectionKey, Vec<PooledConnection>>,
}

impl ConnectionPool {
    /// Returns mutable access to a pooled connection of any protocol for `key`,
    /// or `None` when the pool is empty for the key.
    pub fn take(&mut self, key: &ConnectionKey) -> Option<PooledConnection> {
        self.connections.get_mut(key).and_then(Vec::pop)
    }

    /// Returns a connection to the pool for reuse.
    pub fn put(&mut self, key: ConnectionKey, connection: PooledConnection) {
        self.connections.entry(key).or_default().push(connection);
    }

    /// Number of idle pooled connections.
    #[must_use]
    pub fn idle_len(&self) -> usize {
        self.connections.values().map(Vec::len).sum()
    }

    /// Drops all connections for a partition (e.g., when storage is cleared).
    pub fn clear_partition(&mut self, partition: &NetworkPartitionKey) {
        self.connections
            .retain(|key, _| key.partition != *partition);
    }
}

/// Result written by a background stale-while-revalidate worker.
#[derive(Debug)]
enum BackgroundResult {
    Fetched(BackgroundOutcome),
    Failed,
}

/// Response material produced by a background revalidation fetch, before it is
/// applied to the owning client's cache and cookie jar on the caller thread.
#[derive(Debug)]
struct BackgroundOutcome {
    final_url: String,
    redirected: bool,
    status: u16,
    headers: Headers,
    body: Vec<u8>,
}

/// One in-flight asynchronous stale-while-revalidate refresh.
#[derive(Debug)]
struct BackgroundRefresh {
    /// Cache key coalescing duplicate refreshes for the same target.
    key: (NetworkPartitionKey, String, String),
    /// Secondary key snapshot of the stale entry that triggered the refresh.
    vary_key: Vec<(String, String)>,
    expected_etag: Option<String>,
    expected_last_modified: Option<String>,
    /// Original caller request (for Vary recomputation and cookie policy).
    request: FetchRequest,
    /// Slot filled exactly once by the worker thread.
    slot: Arc<Mutex<Option<BackgroundResult>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// The embedder-facing blocking HTTP client.
#[derive(Debug)]
pub struct HttpClient {
    /// Partitioned connection pool.
    pub pool: ConnectionPool,
    /// Partitioned cookie jar (CHIPS-aware).
    pub cookies: CookieStore,
    /// Partitioned HTTP cache.
    pub cache: HttpCache,
    /// HSTS host cache.
    pub hsts: HstsStore,
    /// Optional off-by-default reputation hook.
    pub reputation: Option<Arc<dyn UrlReputationDelegate>>,
    /// TLS configuration shared across connections.
    tls_config: Arc<rustls::ClientConfig>,
    /// User-Agent metadata attached to requests.
    user_agent: UserAgent,
    /// Maximum redirects followed (Fetch uses 20).
    pub max_redirects: u8,
    /// Wall-clock budgets applied to every fetch.
    pub timeouts: Timeouts,
    /// When true (default), a stale-while-revalidate hit serves the stale
    /// response immediately and refreshes on a background worker thread.
    /// Set false to perform the conditional request synchronously.
    ///
    /// Spec: RFC 5861 §3.
    pub background_revalidate: bool,
    /// Optional persistent HSTS file path (`<dir>/hsts.bin`).
    hsts_path: Option<PathBuf>,
    /// In-flight background revalidations, polled non-blockingly at the start
    /// of each fetch.
    pending_refreshes: Vec<BackgroundRefresh>,
}

/// Process-wide platform-verified TLS configuration for h2 + http/1.1.
///
/// Building the platform verifier reads the OS trust store and can be costly
/// on macOS; every `HttpClient` shares the immutable config via `Arc` instead
/// of reloading trust roots for each document/worker client.
static SHARED_TLS_CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();

pub(crate) fn shared_tls_config() -> Result<Arc<rustls::ClientConfig>, ClientError> {
    if let Some(config) = SHARED_TLS_CONFIG.get() {
        return Ok(Arc::clone(config));
    }
    let created = Arc::new(tls::client_config(&[ALPN_H2, ALPN_HTTP11]).map_err(ClientError::Tls)?);
    match SHARED_TLS_CONFIG.set(Arc::clone(&created)) {
        Ok(()) => Ok(created),
        Err(_) => Ok(SHARED_TLS_CONFIG.get().map_or(created, Arc::clone)),
    }
}

impl HttpClient {
    /// Builds a client with platform-verified TLS advertising h2 + http/1.1.
    ///
    /// # Errors
    /// Returns TLS configuration errors.
    pub fn new(user_agent: UserAgent) -> Result<Self, ClientError> {
        Ok(Self::with_tls_config(user_agent, shared_tls_config()?))
    }

    /// Builds a client with a caller-supplied TLS configuration (testing/pinning).
    #[must_use]
    pub fn with_tls_config(user_agent: UserAgent, tls_config: Arc<rustls::ClientConfig>) -> Self {
        Self {
            pool: ConnectionPool::default(),
            cookies: CookieStore::default(),
            cache: HttpCache::default(),
            hsts: HstsStore::default(),
            reputation: None,
            tls_config,
            user_agent,
            max_redirects: 20,
            timeouts: Timeouts::default(),
            background_revalidate: true,
            hsts_path: None,
            pending_refreshes: Vec::new(),
        }
    }

    /// Builds a client backed by a persistent disk HTTP cache and HSTS store under `dir`.
    ///
    /// # Errors
    /// Returns an I/O error if `dir` cannot be initialized.
    pub fn with_disk_cache(
        user_agent: UserAgent,
        tls_config: Arc<rustls::ClientConfig>,
        dir: PathBuf,
        max_memory_bytes: usize,
        max_disk_bytes: usize,
    ) -> io::Result<Self> {
        let cache = HttpCache::with_disk(dir.join("cache"), max_memory_bytes, max_disk_bytes)?;
        let hsts_path = dir.join("hsts.bin");
        let hsts = HstsStore::load_from_path(&hsts_path, now_unix()).unwrap_or_default();
        Ok(Self {
            pool: ConnectionPool::default(),
            cookies: CookieStore::default(),
            cache,
            hsts,
            reputation: None,
            tls_config,
            user_agent,
            max_redirects: 20,
            timeouts: Timeouts::default(),
            background_revalidate: true,
            hsts_path: Some(hsts_path),
            pending_refreshes: Vec::new(),
        })
    }

    /// Performs a fetch end-to-end with the SPEC §6 pipeline:
    /// reputation → HSTS upgrade → cache → cookies → pool → protocol dispatch
    /// → response processing (set-cookie, HSTS, cache store) → redirects.
    ///
    /// Every blocking stage is bounded by [`HttpClient::timeouts`]; an expired
    /// budget returns [`ClientError::Timeout`] and the connection is discarded
    /// (a timed-out transport is never re-pooled or implicitly retried).
    ///
    /// # Errors
    /// Returns transport, protocol, or policy errors.
    pub fn fetch(&mut self, request: &FetchRequest) -> Result<FetchResponse, ClientError> {
        self.fetch_with_origin(request, None)
    }

    /// Fetch §4.1, same-origin mode. Check every hop before any network or cache access.
    ///
    /// # Errors
    /// Returns a policy error on an origin change or embedded credentials, or a fetch error.
    pub fn fetch_same_origin(
        &mut self,
        request: &FetchRequest,
        document: &Url,
    ) -> Result<FetchResponse, ClientError> {
        self.fetch_with_origin(request, Some(document))
    }

    fn fetch_with_origin(
        &mut self,
        request: &FetchRequest,
        document: Option<&Url>,
    ) -> Result<FetchResponse, ClientError> {
        let _fetch_span = phase_trace::span(Phase::Fetch);
        let mut current = request.clone();
        let mut redirects = 0u8;
        let mut redirect_chain = Vec::new();
        let mut redirect_chain_same_site = true;
        let deadline = self.timeouts.total.map(|total| Instant::now() + total);
        loop {
            let mut response =
                self.fetch_once(&current, deadline, document, redirect_chain_same_site)?;
            response.redirected = redirects > 0;
            response.redirect_chain.clone_from(&redirect_chain);
            if is_redirect(response.status) {
                // Fetch §2.2.6 `location URL`: no `Location` field means the
                // redirect response is returned to the caller unchanged.
                let Some(location) = response
                    .headers
                    .get("location")
                    .and_then(crate::headers::HeaderValue::as_str)
                else {
                    return Ok(response);
                };
                match current.redirect_mode {
                    RedirectMode::Manual => return Ok(response),
                    RedirectMode::Error => {
                        return Err(ClientError::RedirectBlocked);
                    }
                    RedirectMode::Follow => {}
                }
                if redirects >= self.max_redirects {
                    return Err(ClientError::RedirectLimit);
                }
                let base =
                    Url::parse(&current.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
                let next = Url::parse_with_base(location, Some(&base))
                    .map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
                // Fetch §4.5: a non-HTTP(S) target can never be followed.
                if !matches!(next.scheme(), "http" | "https") {
                    return Err(ClientError::UnsupportedScheme(next.scheme().to_owned()));
                }
                // Fetch §4.5: cross-origin redirects must strip sensitive
                // credential headers.
                if base.origin() != next.origin() {
                    if let Ok(name) = crate::headers::HeaderName::new("authorization") {
                        current.headers.remove(&name);
                    }
                    if let Ok(name) = crate::headers::HeaderName::new("proxy-authorization") {
                        current.headers.remove(&name);
                    }
                    if let Ok(name) = crate::headers::HeaderName::new("cookie") {
                        current.headers.remove(&name);
                    }
                }
                redirect_chain_same_site = redirect_chain_same_site
                    && is_same_site_for_cookies(&current, &base)
                    && is_same_site_for_cookies(&current, &next);
                redirects += 1;
                let next_url = next.serialize(true);
                redirect_chain.push(next_url.clone());
                current.url = next_url;
                // Fetch §4.5: only 301/302 on POST and 303 on anything except
                // GET or HEAD rewrite the method. 303 on HEAD keeps HEAD.
                let rewrite = (response.status == 303
                    && !matches!(current.method.as_str(), "GET" | "HEAD"))
                    || (matches!(response.status, 301 | 302) && current.method == "POST");
                if rewrite {
                    "GET".clone_into(&mut current.method);
                    current.body = Vec::new();
                    // Fetch §4.5: deleting the request-body-header names keeps
                    // the redirected request consistent with its now-empty body.
                    for name in [
                        "content-encoding",
                        "content-language",
                        "content-location",
                        "content-type",
                    ] {
                        if let Ok(name) = crate::headers::HeaderName::new(name) {
                            current.headers.remove(&name);
                        }
                    }
                    // A caller-supplied `Content-Length` would otherwise describe
                    // bytes this request no longer carries (RFC 9112 §6.3).
                    if let Ok(name) = crate::headers::HeaderName::new("content-length") {
                        current.headers.remove(&name);
                    }
                }
                continue;
            }
            return Ok(response);
        }
    }

    fn fetch_once(
        &mut self,
        request: &FetchRequest,
        deadline: Option<Instant>,
        document: Option<&Url>,
        redirect_chain_same_site: bool,
    ) -> Result<FetchResponse, ClientError> {
        // 0. Total budget: checked before every hop so a redirect chain cannot
        // stretch a fetch past its overall deadline. Completed background
        // stale-while-revalidate refreshes are applied without blocking.
        check_deadline(deadline)?;
        self.poll_background_refreshes();
        // 1. Reputation hook (off by default).
        if let Some(delegate) = &self.reputation
            && delegate.check_url(&request.url) == ReputationVerdict::Block
        {
            return Err(ClientError::BlockedByReputation);
        }
        // 2. Parse + HSTS upgrade.
        let mut url =
            Url::parse(&request.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
        if url.scheme() == "http"
            && let Some(upgraded) = self.hsts.upgrade_url(&request.url, now_unix())
        {
            url = Url::parse(&upgraded).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
        }
        if let Some(base) = document
            && (url.origin() != base.origin()
                || !url.username().is_empty()
                || !url.password().is_empty())
        {
            return Err(ClientError::InvalidUrl(
                "same-origin fetch policy".to_owned(),
            ));
        }
        let scheme = url.scheme().to_owned();
        if scheme != "http" && scheme != "https" {
            return Err(ClientError::UnsupportedScheme(scheme));
        }
        let host = url.hostname();
        let authority = url.host();
        let port = url
            .port_or_known_default()
            .ok_or_else(|| ClientError::InvalidUrl("no port".to_owned()))?;
        let mut target = url.serialize_path();
        if target.is_empty() {
            "/".clone_into(&mut target);
        }
        if let Some(query) = url.query() {
            target.push('?');
            target.push_str(query);
        }

        // 3. Cache lookup (GET/HEAD only), including stored partial content for
        // Range requests (RFC 9111 §3.3/§4).
        let now = now_unix();
        let uri = url.serialize(true);
        let requested_range = parse_request_range(request);
        let mut cached_for_revalidation: Option<CachedResponse> = None;
        if matches!(request.method.as_str(), "GET" | "HEAD") {
            let (decision, entry_snapshot) = self.cache.lookup_arc(
                &request.partition,
                &request.method,
                &uri,
                &request.headers,
                now,
            );
            match decision {
                CacheDecision::Fresh => {
                    if let Some(entry) = entry_snapshot {
                        return Ok(cached_entry_response(
                            &uri,
                            &entry,
                            &requested_range,
                            now,
                            true,
                        ));
                    }
                }
                CacheDecision::StaleWhileRevalidate => {
                    if let Some(entry) = entry_snapshot {
                        if self.background_revalidate
                            && self.schedule_background_refresh(request, &uri, &entry)
                        {
                            // RFC 5861 §3: serve the still-stale response
                            // immediately; the worker refreshes it in the
                            // background without blocking this fetch.
                            return Ok(cached_entry_response(
                                &uri,
                                &entry,
                                &requested_range,
                                now,
                                true,
                            ));
                        }
                        cached_for_revalidation = Some(entry);
                    }
                }
                CacheDecision::Revalidate => {
                    cached_for_revalidation = entry_snapshot;
                }
                CacheDecision::Miss | CacheDecision::Uncacheable => {}
            }
            // RFC 9111 §3.3: incomplete (206) content may answer only a partial
            // request whose range lies wholly inside the stored ranges.
            if cached_for_revalidation.is_none() && request.method == "GET" {
                let (pdecision, partial) = self.cache.partial_lookup(
                    &request.partition,
                    "GET",
                    &uri,
                    &request.headers,
                    now,
                );
                if pdecision == CacheDecision::Fresh
                    && let Some(view) = partial
                    && let Some(response) =
                        cached_partial_range_response(&uri, &view, &requested_range, now)
                {
                    return Ok(response);
                }
            }
        }

        // 4. Attach cookies + UA. RFC 9111 §4.3.1: add stored validators to
        // the conditional request (preserving caller-supplied conditionals).
        let secure = scheme == "https";
        let same_site_for_cookies =
            redirect_chain_same_site && is_same_site_for_cookies(request, &url);
        let cookie_headers =
            self.attach_cookies(request, &host, &target, secure, same_site_for_cookies);
        let mut network_request = request.clone();
        let mut suppressed_range_for_revalidation = false;
        if let Some(entry) = &cached_for_revalidation {
            if matches!(&requested_range, RequestedRange::Bytes(_)) {
                // Revalidate the complete stored representation without
                // forwarding the subrange; a 304 then serves the range from
                // the freshened stored body (RFC 9111 §4.3.1/§4.3.4).
                remove_wire_header(&mut network_request.headers, "range");
                remove_wire_header(&mut network_request.headers, "if-range");
                suppressed_range_for_revalidation = true;
            }
            for (name, value) in entry.revalidation_headers() {
                if suppressed_range_for_revalidation && name == "if-modified-since" {
                    // RFC 9111 §4.3.1: SHOULD NOT send If-Modified-Since when
                    // validating a subrange request.
                    continue;
                }
                if network_request.headers.contains(&name) {
                    continue;
                }
                if let (Ok(field), Ok(header_value)) = (
                    crate::headers::HeaderName::new(&name),
                    crate::headers::HeaderValue::from_str_value(&value),
                ) {
                    network_request.headers.append(field, header_value);
                }
            }
        }

        // 5. Acquire connection and dispatch.
        let key = ConnectionKey::new(request.partition.clone(), &scheme, &host, port, None);
        let (mut response, protocol, pooled) = self.round_trip(
            &key,
            &host,
            &authority,
            port,
            secure,
            &network_request,
            &target,
            cookie_headers,
            deadline,
        )?;
        let response_had_content_encoding = has_non_identity_content_encoding(&response.headers);
        decode_content_encoding(&request.method, &mut response)?;

        // 6. Response processing: cookies, Clear-Site-Data, HSTS, cache.
        self.process_response_cookies(request, &host, &target, secure, &response.headers);
        let clear = ClearSiteData::parse(&response.headers);
        if clear.any() && is_potentially_trustworthy_host(secure, &host) {
            if clear.cache {
                self.cache.clear_origin(
                    request.partition.storage_partition,
                    &scheme,
                    &host,
                    Some(port),
                );
            }
            if clear.cookies {
                self.cookies.clear_origin(&host);
            }
        }
        if secure
            && let Some(hsts_value) = response
                .headers
                .get("strict-transport-security")
                .and_then(|v| v.as_str())
            && self.hsts.process_header(&host, hsts_value, now).is_ok()
            && let Some(path) = self.hsts_path.as_deref()
        {
            let _ = self.hsts.save_to_path(path, now);
        }
        // RFC 9111 §4.3.3/§4.3.4: a 304 validates the stored response; merge
        // its header fields in place (preserving Arc body and code-cache entries)
        // and serve the stored body.
        if response.status == 304
            && let Some(mut stored) = cached_for_revalidation.take()
        {
            let expected_etag = stored
                .headers
                .get("etag")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let expected_lm = stored
                .headers
                .get("last-modified")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let updated = self
                .cache
                .freshen_validated(
                    &request.partition,
                    &stored.method,
                    &stored.uri,
                    &stored.vary_key,
                    expected_etag.as_deref(),
                    expected_lm.as_deref(),
                    &response.headers,
                    &request.headers,
                    now,
                )
                .unwrap_or_else(|| {
                    stored.apply_validation_response(&response.headers, now);
                    stored.vary_key =
                        crate::cache::HttpCache::vary_key_for(&stored.headers, &request.headers);
                    self.cache.store_arc(&request.partition, stored.clone());
                    stored
                });
            if let Some(conn) = pooled {
                self.pool.put(key, conn);
            }
            return Ok(cached_entry_response(
                &uri,
                &updated,
                &requested_range,
                now,
                true,
            ));
        }
        // RFC 5861 §4: an error (500/502/503/504) may be answered with a stale
        // stored response while within the stale-if-error window.
        if matches!(response.status, 500 | 502 | 503 | 504)
            && let Some(stored) = cached_for_revalidation.as_ref()
            && stored.allows_stale_if_error(&request.headers, now)
        {
            if let Some(conn) = pooled {
                self.pool.put(key, conn);
            }
            return Ok(cached_entry_response(
                &uri,
                stored,
                &requested_range,
                now,
                true,
            ));
        }
        self.store_response_if_cacheable(
            request,
            &uri,
            &response,
            now,
            response_had_content_encoding,
        );
        // RFC 9111 §4.4: a non-error response to an unsafe method invalidates the
        // target URI (and Location/Content-Location when same-origin — simplified
        // here to the target, which is the mandatory half).
        if !matches!(
            request.method.as_str(),
            "GET" | "HEAD" | "OPTIONS" | "TRACE"
        ) && response.status < 400
        {
            self.cache.invalidate(&request.partition, &uri);
        }
        if suppressed_range_for_revalidation
            && response.status == 200
            && let RequestedRange::Bytes(range_request) = &requested_range
            && let Ok(complete_length) = u64::try_from(response.body.len())
        {
            // We suppressed Range to revalidate a stale complete entry and the
            // origin sent a new full representation; satisfy the caller's Range
            // from it (RFC 9111 §4 / RFC 9110 §14).
            match resolve_byte_ranges(range_request, complete_length) {
                ByteRangeResolution::Satisfiable(ranges) => {
                    let parts: Option<Vec<Vec<u8>>> = ranges
                        .iter()
                        .map(|range| slice_bytes(&response.body, *range))
                        .collect();
                    if let Some(parts) = parts {
                        if let Some(conn) = pooled {
                            self.pool.put(key, conn);
                        }
                        return Ok(build_range_response(
                            &uri,
                            &response.headers,
                            complete_length,
                            &ranges,
                            parts,
                            None,
                            false,
                        ));
                    }
                }
                ByteRangeResolution::Unsatisfiable => {
                    if let Some(conn) = pooled {
                        self.pool.put(key, conn);
                    }
                    return Ok(range_not_satisfiable_response(
                        &uri,
                        &response.headers,
                        complete_length,
                        None,
                        false,
                    ));
                }
                ByteRangeResolution::UnsupportedUnit => {}
            }
        }
        response.url = uri;
        response.protocol = protocol;
        response.from_cache = false;
        if let Some(conn) = pooled {
            self.pool.put(key, conn);
        }
        Ok(response)
    }

    /// Number of in-flight background stale-while-revalidate refreshes.
    #[must_use]
    pub fn pending_background_refreshes(&self) -> usize {
        self.pending_refreshes.len()
    }

    /// Starts an asynchronous stale-while-revalidate refresh for a stale cache
    /// entry without blocking the caller.
    ///
    /// A dedicated worker thread revalidates the complete stored response
    /// using the stored validators; completion is collected on the owning
    /// thread by [`HttpClient::poll_background_refreshes`] or
    /// [`HttpClient::wait_for_background_refreshes`]. Duplicate refreshes for
    /// the same partition/method/URI are coalesced.
    ///
    /// Spec: RFC 5861 §3, RFC 9111 §4.3.1/§4.3.4.
    fn schedule_background_refresh(
        &mut self,
        request: &FetchRequest,
        uri: &str,
        entry: &CachedResponse,
    ) -> bool {
        let key = (
            request.partition.clone(),
            request.method.clone(),
            uri.to_owned(),
        );
        if self
            .pending_refreshes
            .iter()
            .any(|refresh| refresh.key == key)
        {
            return true;
        }
        let mut worker =
            HttpClient::with_tls_config(self.user_agent.clone(), Arc::clone(&self.tls_config));
        worker.timeouts = self.timeouts;
        worker.max_redirects = self.max_redirects;
        worker.cookies = self.cookies.clone();
        worker.hsts = self.hsts.clone();
        worker.background_revalidate = false;
        let mut worker_request = request.clone();
        remove_wire_header(&mut worker_request.headers, "range");
        remove_wire_header(&mut worker_request.headers, "if-range");
        for (name, value) in entry.revalidation_headers() {
            if worker_request.headers.contains(&name) {
                continue;
            }
            if let (Ok(field), Ok(header_value)) = (
                HeaderName::new(&name),
                crate::headers::HeaderValue::from_str_value(&value),
            ) {
                worker_request.headers.append(field, header_value);
            }
        }
        let slot: Arc<Mutex<Option<BackgroundResult>>> = Arc::new(Mutex::new(None));
        let thread_slot = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("ae-net-swr".to_owned())
            .spawn(move || {
                let result = match worker.fetch(&worker_request) {
                    Ok(response) => BackgroundResult::Fetched(BackgroundOutcome {
                        final_url: response.url,
                        redirected: response.redirected,
                        status: response.status,
                        headers: response.headers,
                        body: response.body,
                    }),
                    Err(_) => BackgroundResult::Failed,
                };
                if let Ok(mut guard) = thread_slot.lock() {
                    *guard = Some(result);
                }
            });
        let Ok(handle) = spawned else {
            return false;
        };
        self.pending_refreshes.push(BackgroundRefresh {
            key,
            vary_key: entry.vary_key.clone(),
            expected_etag: entry
                .headers
                .get("etag")
                .and_then(crate::headers::HeaderValue::as_str)
                .map(str::to_owned),
            expected_last_modified: entry
                .headers
                .get("last-modified")
                .and_then(crate::headers::HeaderValue::as_str)
                .map(str::to_owned),
            request: request.clone(),
            slot,
            handle: Some(handle),
        });
        true
    }

    /// Collects every completed background stale-while-revalidate refresh,
    /// joins its worker, and applies its result to the cache and cookie jar.
    /// Never waits for still-running workers. Returns the number applied.
    pub fn poll_background_refreshes(&mut self) -> usize {
        let mut applied = 0;
        let mut index = 0;
        while index < self.pending_refreshes.len() {
            let ready = self.pending_refreshes[index]
                .slot
                .try_lock()
                .ok()
                .and_then(|mut guard| guard.take());
            if let Some(result) = ready {
                let mut refresh = self.pending_refreshes.swap_remove(index);
                if let Some(handle) = refresh.handle.take() {
                    drop(handle.join());
                }
                self.apply_background_refresh(&refresh, result);
                applied += 1;
            } else {
                index += 1;
            }
        }
        applied
    }

    /// Waits for all in-flight background refreshes to finish and applies
    /// their results. Intended for orderly shutdown and deterministic tests;
    /// normal rendering/fetch paths should use non-blocking
    /// [`HttpClient::poll_background_refreshes`] instead. Returns the number
    /// applied.
    pub fn wait_for_background_refreshes(&mut self) -> usize {
        let pending = std::mem::take(&mut self.pending_refreshes);
        let mut applied = 0;
        for mut refresh in pending {
            if let Some(handle) = refresh.handle.take() {
                drop(handle.join());
            }
            let result = refresh.slot.lock().ok().and_then(|mut guard| guard.take());
            if let Some(result) = result {
                self.apply_background_refresh(&refresh, result);
                applied += 1;
            }
        }
        applied
    }

    fn apply_background_refresh(&mut self, refresh: &BackgroundRefresh, result: BackgroundResult) {
        let BackgroundResult::Fetched(outcome) = result else {
            return;
        };
        let (partition, method, uri) = &refresh.key;
        if outcome.redirected || outcome.final_url != *uri {
            return;
        }
        // Background worker used a cookie jar clone; persist Set-Cookie and
        // other response side effects on the owning client.
        if let Ok(url) = Url::parse(uri) {
            let host = url.hostname();
            let mut target = url.serialize_path();
            if target.is_empty() {
                "/".clone_into(&mut target);
            }
            if let Some(query) = url.query() {
                target.push('?');
                target.push_str(query);
            }
            let secure = url.scheme() == "https";
            self.process_response_cookies(
                &refresh.request,
                &host,
                &target,
                secure,
                &outcome.headers,
            );
        }
        let now = now_unix();
        if outcome.status == 304 {
            let _ = self.cache.apply_background_revalidation(
                partition,
                method,
                uri,
                &refresh.vary_key,
                refresh.expected_etag.as_deref(),
                refresh.expected_last_modified.as_deref(),
                &outcome.headers,
                &refresh.request.headers,
                now,
            );
            return;
        }
        let request_cc = combined_request_cache_control(&refresh.request.headers);
        if !is_storable(
            method,
            outcome.status,
            request_cc.as_deref(),
            &outcome.headers,
        ) {
            return;
        }
        let lifetime = freshness_lifetime(&outcome.headers, outcome.status, now);
        if lifetime == 0 {
            return;
        }
        let vary_key =
            crate::cache::HttpCache::vary_key_for(&outcome.headers, &refresh.request.headers);
        self.cache.store(
            partition,
            CacheEntry {
                status: outcome.status,
                headers: outcome.headers.clone(),
                body: outcome.body,
                stored_at_unix: now,
                freshness_lifetime_secs: lifetime,
                method: method.clone(),
                uri: uri.clone(),
                vary_key,
                date_unix: outcome
                    .headers
                    .get("date")
                    .and_then(|value| value.as_str())
                    .and_then(crate::cache::parse_http_date),
                age_secs: crate::cache::age_value(&outcome.headers),
            },
        );
    }

    /// Stores a received response into the partitioned cache when RFC 9111
    /// storage rules allow it. 206 responses go through partial storage and
    /// combining; complete responses use the ordinary complete-entry path.
    fn store_response_if_cacheable(
        &mut self,
        request: &FetchRequest,
        uri: &str,
        response: &FetchResponse,
        received_at: u64,
        response_had_content_encoding: bool,
    ) {
        let request_cc = combined_request_cache_control(&request.headers);
        let vary_key = crate::cache::HttpCache::vary_key_for(&response.headers, &request.headers);
        if response.status == 206 {
            if response_had_content_encoding
                || !partial_response_store_allowed(
                    &request.method,
                    206,
                    request_cc.as_deref(),
                    &response.headers,
                )
            {
                return;
            }
            if is_multipart_byteranges(&response.headers) {
                let Some(content_type) = response
                    .headers
                    .get("content-type")
                    .and_then(crate::headers::HeaderValue::as_str)
                else {
                    return;
                };
                let Some(parts) = parse_multipart_byteranges(content_type, &response.body) else {
                    return;
                };
                let Some(first) = parts.first() else {
                    return;
                };
                let Some(complete_length) = first.complete_length else {
                    return;
                };
                if parts
                    .iter()
                    .any(|part| part.complete_length != Some(complete_length))
                {
                    return;
                }
                let top_headers = &response.headers;
                for part in parts {
                    if part.complete_length.is_none()
                        || complete_length <= part.range.last
                        || u64::try_from(part.body.len()).ok() != Some(part.range.len())
                    {
                        return;
                    }
                    let mut headers = top_headers.clone();
                    remove_wire_header(&mut headers, "content-range");
                    remove_wire_header(&mut headers, "content-length");
                    remove_wire_header(&mut headers, "content-type");
                    if let Some(part_type) = &part.content_type {
                        set_wire_header(&mut headers, "content-type", part_type);
                    }
                    set_wire_header(
                        &mut headers,
                        "content-range",
                        &format_content_range(part.range, complete_length),
                    );
                    let lifetime = freshness_lifetime(&headers, 206, received_at);
                    let entry = CacheEntry {
                        status: 206,
                        headers,
                        body: part.body,
                        stored_at_unix: received_at,
                        freshness_lifetime_secs: lifetime,
                        method: "GET".to_owned(),
                        uri: uri.to_owned(),
                        vary_key: vary_key.clone(),
                        date_unix: response
                            .headers
                            .get("date")
                            .and_then(|v| v.as_str())
                            .and_then(crate::cache::parse_http_date),
                        age_secs: crate::cache::age_value(&response.headers),
                    };
                    let _ = self.cache.store_partial(&request.partition, entry);
                }
                return;
            }
            if !is_partial_storable(
                &request.method,
                206,
                request_cc.as_deref(),
                &response.headers,
            ) {
                return;
            }
            let lifetime = freshness_lifetime(&response.headers, 206, received_at);
            let entry = CacheEntry {
                status: 206,
                headers: response.headers.clone(),
                body: response.body.clone(),
                stored_at_unix: received_at,
                freshness_lifetime_secs: lifetime,
                method: "GET".to_owned(),
                uri: uri.to_owned(),
                vary_key,
                date_unix: response
                    .headers
                    .get("date")
                    .and_then(|v| v.as_str())
                    .and_then(crate::cache::parse_http_date),
                age_secs: crate::cache::age_value(&response.headers),
            };
            let _ = self.cache.store_partial(&request.partition, entry);
            return;
        }
        let lifetime = freshness_lifetime(&response.headers, response.status, received_at);
        if !is_storable_with_validators(
            &request.method,
            response.status,
            request_cc.as_deref(),
            &response.headers,
            lifetime,
        ) {
            return;
        }
        // RFC 9111 §4.1: the secondary cache key is the request's values for the
        // response's Vary-named headers — never an empty stub, or variants
        // collapse onto each other and the wrong representation is served.
        let date_unix = response
            .headers
            .get("date")
            .and_then(|v| v.as_str())
            .and_then(crate::cache::parse_http_date);
        let age_secs = crate::cache::age_value(&response.headers);
        let no_vary_search = crate::cache::NoVarySearch::from_headers(&response.headers);
        self.cache.store_arc(
            &request.partition,
            CachedResponse {
                status: response.status,
                headers: response.headers.clone(),
                body: Arc::from(response.body.as_slice()),
                stored_at_unix: received_at,
                freshness_lifetime_secs: lifetime,
                method: request.method.clone(),
                uri: uri.to_owned(),
                vary_key,
                date_unix,
                age_secs,
                no_vary_search,
                address_space: None,
            },
        );
    }

    fn attach_cookies(
        &mut self,
        request: &FetchRequest,
        host: &str,
        target: &str,
        secure: bool,
        same_site_for_cookies: bool,
    ) -> Option<String> {
        crate::service::select_cookie_header(
            &self.cookies,
            &request.partition,
            &crate::service::CookieSelection {
                include_credentials: request.include_credentials,
                is_top_level_navigation: request.is_top_level_navigation,
                method: &request.method,
                host,
                target,
                secure,
                same_site_for_cookies,
                now_unix: now_unix(),
            },
        )
    }

    fn process_response_cookies(
        &mut self,
        request: &FetchRequest,
        host: &str,
        target: &str,
        secure: bool,
        headers: &Headers,
    ) {
        crate::service::store_response_cookies(
            &mut self.cookies,
            &request.partition,
            request.include_credentials,
            host,
            target,
            secure,
            headers,
            now_unix(),
        );
    }

    /// Performs one round trip, pooling-aware. Returns (response, protocol, connection-to-repool).
    fn round_trip(
        &mut self,
        key: &ConnectionKey,
        host: &str,
        authority: &str,
        port: u16,
        secure: bool,
        request: &FetchRequest,
        target: &str,
        cookie_header: Option<String>,
        deadline: Option<Instant>,
    ) -> Result<(FetchResponse, NegotiatedProtocol, Option<PooledConnection>), ClientError> {
        let pooled = self.pool.take(key).map(|conn| conn.0);
        if let Some(conn) = pooled {
            let attempt = match conn {
                PooledConnectionInner::H2 {
                    transport,
                    connection,
                } => self
                    .h2_round_trip(
                        transport,
                        connection,
                        authority,
                        target,
                        request,
                        cookie_header.as_deref(),
                        deadline,
                    )
                    .map(|(response, reusable)| {
                        (
                            response,
                            NegotiatedProtocol::Http2,
                            reusable.map(|(transport, connection)| {
                                PooledConnection(PooledConnectionInner::H2 {
                                    transport,
                                    connection,
                                })
                            }),
                        )
                    }),
                PooledConnectionInner::H1 { transport } => self
                    .h1_round_trip(
                        transport,
                        authority,
                        target,
                        request,
                        cookie_header.as_deref(),
                        deadline,
                    )
                    .map(|(response, transport)| {
                        (
                            response,
                            NegotiatedProtocol::Http11,
                            transport.map(|transport| {
                                PooledConnection(PooledConnectionInner::H1 { transport })
                            }),
                        )
                    }),
            };
            match attempt {
                Ok(ok) => return Ok(ok),
                // RFC 9112 §6.3.1: retry idempotent requests once on a fresh
                // connection if the peer closed an idle pooled socket.
                Err(err)
                    if is_idempotent_method(&request.method)
                        && is_stale_pooled_error(&err)
                        && check_deadline(deadline).is_ok() => {}
                Err(err) => return Err(err),
            }
        }
        // Spec: RFC 9113 §6.8 / §8.7, RFC 9110 §9.2.2, and RFC 8305 — on a
        // fresh connection, retry once (rotating resolved IPv6/IPv4 candidates)
        // when the peer rejects the stream before processing (GOAWAY with
        // stream_id > last_stream_id or RST_STREAM REFUSED_STREAM) or drops an
        // idempotent request with a premature EOF / unnotified TLS close.
        const MAX_FRESH_ATTEMPTS: usize = 2;
        for attempt in 0..MAX_FRESH_ATTEMPTS {
            let (transport, protocol) =
                self.dial(key, host, authority, port, secure, attempt, deadline)?;
            if std::env::var_os("AE_NET_TRACE").is_some() {
                eprintln!("[net] attempt {attempt} protocol {protocol:?}");
            }
            let outcome = match protocol {
                NegotiatedProtocol::Http2 => {
                    let connection = Box::new(H2Connection::with_client_windows(
                        CLIENT_INITIAL_STREAM_WINDOW,
                        CLIENT_INITIAL_CONN_WINDOW,
                    ));
                    self.h2_round_trip_checked(
                        transport,
                        connection,
                        authority,
                        target,
                        request,
                        cookie_header.as_deref(),
                        deadline,
                    )
                    .map(|(response, reusable)| {
                        (
                            response,
                            NegotiatedProtocol::Http2,
                            reusable.map(|(transport, connection)| {
                                PooledConnection(PooledConnectionInner::H2 {
                                    transport,
                                    connection,
                                })
                            }),
                        )
                    })
                }
                NegotiatedProtocol::Http11 => self
                    .h1_round_trip_checked(
                        transport,
                        authority,
                        target,
                        request,
                        cookie_header.as_deref(),
                        deadline,
                    )
                    .map(|(response, transport)| {
                        (
                            response,
                            NegotiatedProtocol::Http11,
                            transport.map(|transport| {
                                PooledConnection(PooledConnectionInner::H1 { transport })
                            }),
                        )
                    }),
            };
            match outcome {
                Ok(ok) => return Ok(ok),
                Err((err, eligibility)) => {
                    let can_retry = attempt + 1 < MAX_FRESH_ATTEMPTS
                        && check_deadline(deadline).is_ok()
                        && match eligibility {
                            RetryEligibility::Unprocessed => true,
                            RetryEligibility::IdempotentOnly => {
                                is_idempotent_method(&request.method)
                            }
                            RetryEligibility::None => false,
                        };
                    if !can_retry {
                        return Err(err);
                    }
                }
            }
        }
        Err(ClientError::Transport(format!(
            "connect {authority}: exhausted retry attempts"
        )))
    }

    /// Dials TCP and optionally wraps TLS with ALPN negotiation.
    ///
    /// The connect budget is capped by whatever remains of the total budget, so
    /// a chain of redirects cannot start a new connection it cannot afford.
    #[allow(clippy::too_many_arguments)]
    fn dial(
        &self,
        _key: &ConnectionKey,
        host: &str,
        authority: &str,
        port: u16,
        secure: bool,
        addr_offset: usize,
        deadline: Option<Instant>,
    ) -> Result<(Transport, NegotiatedProtocol), ClientError> {
        let stream = self.connect(host, authority, port, addr_offset, deadline)?;
        stream.set_nodelay(true).ok();
        if !secure {
            return Ok((Transport::Plain(stream), NegotiatedProtocol::Http11));
        }
        // The TLS handshake completes before any HTTP bytes are exchanged, so it
        // is charged to the connect budget rather than the read budget. It is
        // additionally capped at the same 3 s a single non-final TCP candidate
        // gets (RFC 8305 §4-§5): an address family that accepts the connection
        // and then black-holes the handshake must not eat the whole budget, it
        // has to fail over to the next rotated candidate.
        let _tls_span = phase_trace::span(Phase::Tls);
        let handshake_budget =
            stage_budget(self.timeouts.connect, deadline)?.min(Duration::from_secs(3));
        drop(stream.set_read_timeout(Some(handshake_budget)));
        drop(stream.set_write_timeout(Some(handshake_budget)));
        let name = tls::server_name(host).map_err(ClientError::Tls)?;
        let conn = ClientConnection::new(Arc::clone(&self.tls_config), name)
            .map_err(|e| ClientError::Tls(tls::AuxTlsError::Rustls(e)))?;
        let mut tls_stream = StreamOwned::new(conn, stream);
        // rustls handshakes lazily; ALPN is meaningless until the handshake completes,
        // so drive it explicitly before protocol selection. `StreamOwned` exposes its
        // connection and socket fields for exactly this kind of integration. The
        // socket carries the connect budget, so a silent peer fails the handshake
        // with a timeout instead of hanging.
        while tls_stream.conn.is_handshaking() {
            tls_stream
                .conn
                .complete_io(&mut tls_stream.sock)
                .map_err(|e| {
                    if io_expired(&e) {
                        ClientError::Timeout(TimeoutStage::Connect)
                    } else {
                        let msg = e.to_string();
                        if let Some(rustls_err) = e
                            .into_inner()
                            .and_then(|inner| inner.downcast::<rustls::Error>().ok())
                        {
                            ClientError::Tls(tls::AuxTlsError::Rustls(*rustls_err))
                        } else {
                            ClientError::Tls(tls::AuxTlsError::Handshake(msg))
                        }
                    }
                })?;
        }
        let alpn = tls_stream.conn.alpn_protocol().map(<[u8]>::to_vec);
        let protocol = if alpn.as_deref() == Some(ALPN_H2) {
            NegotiatedProtocol::Http2
        } else {
            NegotiatedProtocol::Http11
        };
        if std::env::var_os("AE_NET_TRACE").is_some() {
            eprintln!("[net] tls established");
        }
        Ok((Transport::Tls(Box::new(tls_stream)), protocol))
    }

    /// Resolves and connects, trying every address with the remaining connect
    /// budget (RFC 8305 §3.1 shape without the parallel-delay machinery: the
    /// workspace resolver is blocking, so fallback is sequential).
    ///
    /// Setting `AE_NET_TRACE` prints resolved candidates, per-candidate budgets
    /// and the accepted candidate to stderr: the connect path is the first thing
    /// to look at when a fetch stalls, and the trace is cheap enough to leave on.
    fn connect(
        &self,
        host: &str,
        authority: &str,
        port: u16,
        addr_offset: usize,
        deadline: Option<Instant>,
    ) -> Result<TcpStream, ClientError> {
        let address = format!("{host}:{port}");
        if std::env::var_os("AE_NET_TRACE").is_some() {
            eprintln!("[net] resolve {address}");
        }
        let resolved: Vec<std::net::SocketAddr> = {
            let _dns_span = phase_trace::span(Phase::Dns);
            address
                .to_socket_addrs()
                .map_err(|e| ClientError::Transport(format!("resolve {address}: {e}")))?
                .collect()
        };
        if resolved.is_empty() {
            return Err(ClientError::Transport(format!(
                "resolve {address}: no address"
            )));
        }
        let mut resolved = interleave_socket_addrs(resolved);
        if addr_offset > 0 && resolved.len() > 1 {
            let shift = addr_offset % resolved.len();
            resolved.rotate_left(shift);
        }
        let count = resolved.len();
        let mut last_error = None;
        for (idx, candidate) in resolved.into_iter().enumerate() {
            let remaining = count.saturating_sub(idx);
            let mut budget = stage_budget(self.timeouts.connect, deadline)?;
            if remaining > 1 {
                // Spec: RFC 8305 §4–§5 — bound each non-final address-family
                // attempt so an unreachable IPv6/IPv4 address fails over promptly.
                let per_addr = budget / u32::try_from(remaining).unwrap_or(1);
                budget = per_addr.min(Duration::from_secs(3));
            }
            if std::env::var_os("AE_NET_TRACE").is_some() {
                eprintln!("[net] connect {candidate} budget {budget:?}");
            }
            let _connect_span = phase_trace::span(Phase::Connect);
            match TcpStream::connect_timeout(&candidate, budget) {
                Ok(stream) => {
                    if std::env::var_os("AE_NET_TRACE").is_some() {
                        eprintln!("[net] connected via {candidate}");
                    }
                    return Ok(stream);
                }
                Err(error) => {
                    if io_expired(&error) && (remaining == 1 || check_deadline(deadline).is_err()) {
                        return Err(ClientError::Timeout(TimeoutStage::Connect));
                    }
                    last_error = Some(error);
                }
            }
        }
        Err(ClientError::Transport(format!(
            "connect {authority}: {}",
            last_error.map_or_else(|| "no reachable address".to_owned(), |e| e.to_string())
        )))
    }

    fn h1_round_trip(
        &self,
        transport: Transport,
        authority: &str,
        target: &str,
        request: &FetchRequest,
        cookie_header: Option<&str>,
        deadline: Option<Instant>,
    ) -> Result<(FetchResponse, Option<Transport>), ClientError> {
        self.h1_round_trip_checked(
            transport,
            authority,
            target,
            request,
            cookie_header,
            deadline,
        )
        .map_err(|(err, _)| err)
    }

    fn h1_round_trip_checked(
        &self,
        mut transport: Transport,
        authority: &str,
        target: &str,
        request: &FetchRequest,
        cookie_header: Option<&str>,
        deadline: Option<Instant>,
    ) -> Result<(FetchResponse, Option<Transport>), (ClientError, RetryEligibility)> {
        let mut headers = Headers::new();
        // RFC 9110 §7.2: the Host field is the URL host serialization, which
        // includes a non-default port.
        drop(headers.append_str("host", authority));
        drop(headers.append_str("user-agent", &self.user_agent.ua_string));
        for (name, value) in negotiation_defaults(&request.method, &request.headers) {
            drop(headers.append_str(name, value));
        }
        drop(headers.append_str("connection", "keep-alive"));
        if let Some(cookie) = cookie_header {
            drop(headers.append_str("cookie", cookie));
        }
        if !request.body.is_empty() {
            drop(headers.append_str("content-length", &request.body.len().to_string()));
        }
        for (name, value) in request.headers.iter() {
            // Fetch credentials flag unset: Cookie is generated only by the jar.
            // A caller-supplied Cookie header must not be forwarded either.
            if !request.include_credentials && name.as_str() == "cookie" {
                continue;
            }
            if let Some(v) = value.as_str() {
                drop(headers.append_str(&name.to_string(), v));
            }
        }
        let head = crate::http1::request_head(
            &request.method,
            target,
            crate::http1::HttpVersion::Http11,
            headers,
        )
        .map_err(|e| (ClientError::Http1(e), RetryEligibility::None))?;
        let mut wire = crate::http1::serialize_request_head(&head);
        wire.extend_from_slice(&request.body);
        let (read_budget, write_budget) =
            stage_budgets(self.timeouts, deadline).map_err(|e| (e, RetryEligibility::None))?;
        transport.set_timeouts(read_budget, write_budget);
        transport.write_all(&wire).map_err(|e| {
            (
                io_to_client(&e, TimeoutStage::Write, deadline),
                io_retry_eligibility(&e),
            )
        })?;
        transport.flush().map_err(|e| {
            (
                io_to_client(&e, TimeoutStage::Write, deadline),
                io_retry_eligibility(&e),
            )
        })?;

        let mut transport_read = TransportReadAdapter {
            transport,
            timeouts: self.timeouts,
            deadline,
        };
        let response =
            crate::http1::read_response(&mut transport_read, &request.method, 64 * 1024 * 1024)
                .map_err(|e| {
                    let eligibility = http1_retry_eligibility(&e);
                    (http1_to_client(e, deadline), eligibility)
                })?;
        let transport = transport_read.transport;
        // RFC 9112 §9.3: do NOT re-pool a connection after `Connection: close`,
        // HTTP/1.0 without `Connection: keep-alive`, or close-delimited body.
        let framing = if request.method.eq_ignore_ascii_case("head") {
            crate::http1::BodyFraming::None
        } else {
            crate::http1::response_body_framing(&response.head)
                .unwrap_or(crate::http1::BodyFraming::CloseDelimited)
        };
        let keep_alive = framing != crate::http1::BodyFraming::CloseDelimited
            && match response.head.version {
                crate::http1::HttpVersion::Http11 => {
                    !response.head.headers.contains_token("connection", "close")
                }
                crate::http1::HttpVersion::Http10 => response
                    .head
                    .headers
                    .contains_token("connection", "keep-alive"),
            };
        Ok((
            FetchResponse {
                url: String::new(),
                status: response.head.status,
                status_text: response.head.reason,
                headers: response.head.headers,
                body: response.body,
                protocol: NegotiatedProtocol::Http11,
                from_cache: false,
                redirected: false,
                redirect_chain: Vec::new(),
            },
            if keep_alive { Some(transport) } else { None },
        ))
    }

    /// Pumps one H2 request/response over the connection state machine.
    /// Processes one batch of H2 events for `stream_id`, folding status, headers, and
    /// body into the accumulators.
    fn process_h2_response_events(
        events: &[H2Event],
        stream_id: u32,
        status: &mut u16,
        headers: &mut Headers,
        body: &mut Vec<u8>,
        goaway: &mut bool,
    ) -> Result<bool, ClientError> {
        let mut done = false;
        for event in events {
            match event {
                H2Event::Headers {
                    stream_id: id,
                    fields,
                    end_stream,
                    ..
                } if *id == stream_id => {
                    let mut block_status = 0u16;
                    let mut block_headers = Headers::new();
                    for field in fields {
                        if field.name == b":status" {
                            block_status = std::str::from_utf8(&field.value)
                                .unwrap_or("0")
                                .parse()
                                .unwrap_or(0);
                        } else if field.name.first() != Some(&b':') {
                            drop(block_headers.append_str(
                                std::str::from_utf8(&field.name).unwrap_or_default(),
                                std::str::from_utf8(&field.value).unwrap_or_default(),
                            ));
                        }
                    }
                    // RFC 9113 §8.1: skip informational 1xx blocks so they do
                    // not overwrite final response headers or complete the stream.
                    if (100..200).contains(&block_status) {
                        continue;
                    }
                    if block_status != 0 {
                        *status = block_status;
                    }
                    for (name, value) in block_headers.iter() {
                        if let Some(v) = value.as_str() {
                            drop(headers.append_str(name.as_str(), v));
                        }
                    }
                    if *end_stream {
                        done = true;
                    }
                }
                H2Event::Data {
                    stream_id: id,
                    data,
                    end_stream,
                    ..
                } if *id == stream_id => {
                    if body.len().saturating_add(data.len()) > MAX_DECODED_BODY_BYTES {
                        return Err(ClientError::Transport(
                            "h2 response body exceeds limit".to_owned(),
                        ));
                    }
                    body.extend_from_slice(data);
                    if *end_stream {
                        done = true;
                    }
                }
                H2Event::StreamReset {
                    stream_id: id,
                    error_code,
                } if *id == stream_id => {
                    return Err(ClientError::Transport(format!(
                        "h2 stream {id} reset ({error_code})"
                    )));
                }
                H2Event::GoAway {
                    last_stream_id,
                    error_code,
                    ..
                } => {
                    *goaway = true;
                    // Spec: RFC 9113 §6.8 — streams with identifiers greater than
                    // `last_stream_id` were not processed by the peer and will
                    // never receive a response on this connection.
                    if !done && stream_id > *last_stream_id {
                        return Err(ClientError::Transport(format!(
                            "h2 stream {stream_id} rejected by goaway (last_stream_id={last_stream_id}, error={error_code})"
                        )));
                    }
                }
                _ => {}
            }
        }
        Ok(done)
    }

    #[allow(clippy::type_complexity)]
    fn h2_round_trip(
        &self,
        transport: Transport,
        connection: Box<H2Connection>,
        authority: &str,
        target: &str,
        request: &FetchRequest,
        cookie_header: Option<&str>,
        deadline: Option<Instant>,
    ) -> Result<(FetchResponse, Option<(Transport, Box<H2Connection>)>), ClientError> {
        self.h2_round_trip_checked(
            transport,
            connection,
            authority,
            target,
            request,
            cookie_header,
            deadline,
        )
        .map_err(|(err, _)| err)
    }

    #[allow(clippy::type_complexity)]
    fn h2_round_trip_checked(
        &self,
        mut transport: Transport,
        mut connection: Box<H2Connection>,
        authority: &str,
        target: &str,
        request: &FetchRequest,
        cookie_header: Option<&str>,
        deadline: Option<Instant>,
    ) -> Result<
        (FetchResponse, Option<(Transport, Box<H2Connection>)>),
        (ClientError, RetryEligibility),
    > {
        let scheme = if matches!(transport, Transport::Tls(_)) {
            "https"
        } else {
            "http"
        };
        let mut fields = request_headers(&request.method, scheme, authority, target, None);
        fields.push(HpackField::new(
            b"user-agent".to_vec(),
            self.user_agent.ua_string.as_bytes().to_vec(),
        ));
        for (name, value) in negotiation_defaults(&request.method, &request.headers) {
            fields.push(HpackField::new(
                name.as_bytes().to_vec(),
                value.as_bytes().to_vec(),
            ));
        }
        if let Some(cookie) = cookie_header {
            fields.push(HpackField::new(
                b"cookie".to_vec(),
                cookie.as_bytes().to_vec(),
            ));
        }
        for (name, value) in request.headers.iter() {
            // Caller fields override the defaults above, mirroring the HTTP/1.1
            // path. Fetch credentials flag unset: Cookie is generated only by
            // the jar, so a caller-supplied Cookie header is not forwarded
            // either.
            if !request.include_credentials && name.as_str() == "cookie" {
                continue;
            }
            // RFC 9113 §8.2.2: connection-specific HTTP/1.1 fields are illegal
            // in HTTP/2.
            if is_h2_forbidden_field(name.as_str()) {
                continue;
            }
            if let Some(value) = value.as_str() {
                fields.push(HpackField::new(
                    name.as_str().as_bytes().to_vec(),
                    value.as_bytes().to_vec(),
                ));
            }
        }
        let mut upload_offset = 0usize;
        let mut upload_done = request.body.is_empty();
        let stream_id = connection
            .start_stream(fields, upload_done)
            .map_err(|e| (ClientError::Http2(e), RetryEligibility::None))?;
        if !upload_done {
            let sent = connection
                .send_data_partial(stream_id, &request.body[upload_offset..], true)
                .map_err(|e| (ClientError::Http2(e), RetryEligibility::None))?;
            upload_offset += sent;
            upload_done = upload_offset >= request.body.len();
        }
        let pending = connection.take_output();
        let (read_budget, write_budget) =
            stage_budgets(self.timeouts, deadline).map_err(|e| (e, RetryEligibility::None))?;
        transport.set_timeouts(read_budget, write_budget);
        transport.write_all(&pending).map_err(|e| {
            (
                io_to_client(&e, TimeoutStage::Write, deadline),
                io_retry_eligibility(&e),
            )
        })?;
        transport.flush().map_err(|e| {
            (
                io_to_client(&e, TimeoutStage::Write, deadline),
                io_retry_eligibility(&e),
            )
        })?;

        let mut status = 0u16;
        let mut headers = Headers::new();
        let mut body = Vec::new();
        let mut goaway = false;
        let mut unacked_consumed = 0u32;
        let mut buf = vec![0u8; 65_536];
        loop {
            let (read_budget, write_budget) =
                stage_budgets(self.timeouts, deadline).map_err(|e| (e, RetryEligibility::None))?;
            transport.set_timeouts(read_budget, write_budget);
            let n = match transport.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err((
                        io_to_client(&e, TimeoutStage::Read, deadline),
                        io_retry_eligibility(&e),
                    ));
                }
            };
            if n == 0 {
                return Err((
                    ClientError::Transport("unexpected EOF in h2 response".to_owned()),
                    RetryEligibility::IdempotentOnly,
                ));
            }
            let events = connection
                .receive(&buf[..n])
                .map_err(|e| (ClientError::Http2(e), RetryEligibility::None))?;
            let consumed: u32 = events
                .iter()
                .map(|event| match event {
                    H2Event::Data { wire_len, .. } => *wire_len,
                    _ => 0,
                })
                .sum();
            unacked_consumed = unacked_consumed.saturating_add(consumed);
            let done = match Self::process_h2_response_events(
                &events,
                stream_id,
                &mut status,
                &mut headers,
                &mut body,
                &mut goaway,
            ) {
                Ok(done) => done,
                Err(err) => {
                    let eligibility = h2_events_retry_eligibility(&events, stream_id);
                    return Err((err, eligibility));
                }
            };
            // Honestly release flow-control credit for consumed bytes (RFC 9113
            // §6.9), batching WINDOW_UPDATE frames to roughly a quarter window
            // (and always flushing on completion so pooled connections never leak).
            let release_threshold = u32::try_from(
                (connection
                    .local_stream_window_target(stream_id)
                    .unwrap_or(65_535)
                    / 4)
                .clamp(16_384, 4 * 1024 * 1024),
            )
            .unwrap_or(16_384);
            if unacked_consumed > 0 && ((done && !goaway) || unacked_consumed >= release_threshold)
            {
                connection
                    .release_incoming_data(stream_id, unacked_consumed)
                    .map_err(|e| (ClientError::Http2(e), RetryEligibility::None))?;
                unacked_consumed = 0;
            }
            // Wait for peer WINDOW_UPDATE / SETTINGS_INITIAL_WINDOW_SIZE frames
            // before sending the next slice of an upload body.
            if !upload_done && !done {
                let sent = connection
                    .send_data_partial(stream_id, &request.body[upload_offset..], true)
                    .map_err(|e| (ClientError::Http2(e), RetryEligibility::None))?;
                upload_offset += sent;
                upload_done = upload_offset >= request.body.len();
            }
            let out = connection.take_output();
            if !out.is_empty() && (!done || !goaway) {
                if !upload_done || !done {
                    transport.write_all(&out).map_err(|e| {
                        (
                            io_to_client(&e, TimeoutStage::Write, deadline),
                            io_retry_eligibility(&e),
                        )
                    })?;
                    transport.flush().map_err(|e| {
                        (
                            io_to_client(&e, TimeoutStage::Write, deadline),
                            io_retry_eligibility(&e),
                        )
                    })?;
                } else {
                    let _ = transport.write_all(&out);
                    let _ = transport.flush();
                }
            }
            if done {
                let reusable = if goaway {
                    None
                } else {
                    Some((transport, connection))
                };
                return Ok((
                    FetchResponse {
                        url: String::new(),
                        status,
                        status_text: String::new(),
                        headers,
                        body,
                        protocol: NegotiatedProtocol::Http2,
                        from_cache: false,
                        redirected: false,
                        redirect_chain: Vec::new(),
                    },
                    reusable,
                ));
            }
        }
    }
}

/// Adapter exposing [`Transport`] as [`Read`] for the http1 reader helpers.
///
/// Socket deadlines are refreshed before every read, so the absolute fetch
/// deadline bounds a whole body read rather than each individual `read` call.
struct TransportReadAdapter {
    transport: Transport,
    timeouts: Timeouts,
    deadline: Option<Instant>,
}

impl Read for TransportReadAdapter {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let (read_budget, write_budget) = stage_budgets(self.timeouts, self.deadline)
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "fetch deadline expired"))?;
        self.transport.set_timeouts(read_budget, write_budget);
        self.transport.read(buf)
    }
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn is_idempotent_method(method: &str) -> bool {
    matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE" | "TRACE"
    )
}

fn is_stale_pooled_error(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Transport(_) | ClientError::Http1(crate::http1::Http1Error::UnexpectedEof)
    )
}

/// Whether a failed fresh-connection attempt is eligible for one automatic
/// retry on a new connection (with rotated address candidates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryEligibility {
    /// Never retry (timeouts, TLS verification failures, malformed framing).
    None,
    /// Premature peer close / reset; retryable only for idempotent methods
    /// (RFC 9110 §9.2.2).
    IdempotentOnly,
    /// Peer explicitly signaled that the stream was never processed
    /// (RFC 9113 §6.8 GOAWAY with `stream_id > last_stream_id`, or RFC 9113
    /// §8.7 `RST_STREAM(REFUSED_STREAM)`).
    Unprocessed,
}

/// Classifies a socket I/O failure for fresh-connection retry eligibility.
/// Timeouts (`TimedOut` / `WouldBlock`) are never retried.
fn io_retry_eligibility(error: &io::Error) -> RetryEligibility {
    if matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    ) {
        RetryEligibility::IdempotentOnly
    } else {
        RetryEligibility::None
    }
}

fn http1_retry_eligibility(error: &crate::http1::Http1Error) -> RetryEligibility {
    match error {
        crate::http1::Http1Error::UnexpectedEof => RetryEligibility::IdempotentOnly,
        crate::http1::Http1Error::Io(io) => io_retry_eligibility(io),
        _ => RetryEligibility::None,
    }
}

/// RFC 9113 §6.8 / §8.7: `GOAWAY` with `stream_id > last_stream_id` and
/// `RST_STREAM` with `REFUSED_STREAM` (0x7) guarantee zero server processing.
fn h2_events_retry_eligibility(events: &[H2Event], stream_id: u32) -> RetryEligibility {
    const H2_ERROR_REFUSED_STREAM: u32 = 0x7;
    for event in events {
        match event {
            H2Event::GoAway { last_stream_id, .. } if stream_id > *last_stream_id => {
                return RetryEligibility::Unprocessed;
            }
            H2Event::StreamReset {
                stream_id: id,
                error_code,
            } if *id == stream_id && *error_code == H2_ERROR_REFUSED_STREAM => {
                return RetryEligibility::Unprocessed;
            }
            _ => {}
        }
    }
    RetryEligibility::None
}

/// Fails when the whole-fetch budget has already expired.
fn check_deadline(deadline: Option<Instant>) -> Result<(), ClientError> {
    match deadline {
        Some(deadline) if Instant::now() >= deadline => {
            Err(ClientError::Timeout(TimeoutStage::Total))
        }
        _ => Ok(()),
    }
}

/// Returns the budget for one stage: the configured value, capped by whatever
/// remains of the total budget.
pub(crate) fn stage_budget(
    base: Duration,
    deadline: Option<Instant>,
) -> Result<Duration, ClientError> {
    // `set_read_timeout(Some(ZERO))` is invalid on every supported platform, so
    // a zero configured value is clamped to the smallest usable deadline.
    let base = base.max(Duration::from_millis(1));
    match deadline {
        None => Ok(base),
        Some(deadline) => {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                Err(ClientError::Timeout(TimeoutStage::Total))
            } else {
                Ok(base.min(remaining))
            }
        }
    }
}

/// Read/write budgets for the next blocking stage.
fn stage_budgets(
    timeouts: Timeouts,
    deadline: Option<Instant>,
) -> Result<(Duration, Duration), ClientError> {
    Ok((
        stage_budget(timeouts.read, deadline)?,
        stage_budget(timeouts.write, deadline)?,
    ))
}

/// Maps a socket I/O failure, distinguishing an expired deadline from a real
/// transport failure. When the total budget is what expired, that stage is
/// reported instead of the per-operation one.
fn io_to_client(error: &io::Error, stage: TimeoutStage, deadline: Option<Instant>) -> ClientError {
    if io_expired(error) {
        ClientError::Timeout(expired_stage(stage, deadline))
    } else {
        ClientError::Transport(error.to_string())
    }
}

/// Maps an HTTP/1.1 codec failure, surfacing read deadlines as timeouts.
fn http1_to_client(error: crate::http1::Http1Error, deadline: Option<Instant>) -> ClientError {
    match &error {
        crate::http1::Http1Error::Io(io) if io_expired(io) => {
            ClientError::Timeout(expired_stage(TimeoutStage::Read, deadline))
        }
        crate::http1::Http1Error::Io(io) => ClientError::Transport(io.to_string()),
        _ => ClientError::Http1(error),
    }
}

/// Which stage to blame when an operation's socket deadline fired.
fn expired_stage(stage: TimeoutStage, deadline: Option<Instant>) -> TimeoutStage {
    match deadline {
        Some(deadline) if Instant::now() >= deadline => TimeoutStage::Total,
        _ => stage,
    }
}

/// Sets read/write timeouts — applied to pooled plaintext test sockets.
pub fn apply_test_timeouts(stream: &TcpStream, timeout: Duration) {
    drop(stream.set_read_timeout(Some(timeout)));
    drop(stream.set_write_timeout(Some(timeout)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::partition::NetworkPartitionKey;
    use ae_base::{SiteKey, StoragePartitionId};
    use ae_url::{Host, Origin};
    use std::net::TcpListener;
    use std::thread;

    type TestResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

    fn partition() -> TestResult<NetworkPartitionKey> {
        Ok(NetworkPartitionKey::new(
            StoragePartitionId::new(1),
            SiteKey::new("http", "localhost")?,
            SiteKey::new("http", "localhost")?,
            Origin::new_tuple("http", Host::parse("localhost", false)?, None),
        ))
    }

    fn client() -> TestResult<HttpClient> {
        Ok(HttpClient::new(UserAgent::chromium_compatible(
            crate::ua::Platform::Linux,
            131,
        ))?)
    }

    #[test]
    fn end_to_end_h1_fetch_with_cookies_and_cache() -> TestResult<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || -> TestResult<usize> {
            let mut served = 0usize;
            for _ in 0..2 {
                let (mut socket, _) = listener.accept()?;
                let mut reader = crate::http1::Http1Reader::new(socket.try_clone()?);
                let head = reader.read_request_head()?;
                let body = b"hello-client".to_vec();
                let mut headers = Headers::new();
                drop(headers.append_str("content-length", &body.len().to_string()));
                drop(headers.append_str("cache-control", "max-age=300"));
                if served == 0 {
                    drop(headers.append_str("set-cookie", "sid=xyz; Path=/"));
                }
                if head.headers.get("cookie").is_some() {
                    drop(headers.append_str("x-saw-cookie", "yes"));
                }
                let mut wire = crate::http1::serialize_response_head(&crate::http1::ResponseHead {
                    version: crate::http1::HttpVersion::Http11,
                    status: 200,
                    reason: "OK".to_owned(),
                    headers,
                });
                wire.extend_from_slice(&body);
                socket.write_all(&wire)?;
                socket.flush()?;
                served += 1;
            }
            Ok(served)
        });

        let mut client = client()?;
        let url = format!("http://{addr}/resource");
        let first = client.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(first.status, 200);
        assert_eq!(first.body, b"hello-client");
        assert!(!first.from_cache);

        // Second fetch must be served from cache — no new connection needed.
        let second = client.fetch(&FetchRequest::get(&url, partition()?))?;
        assert!(second.from_cache);
        assert_eq!(second.body, b"hello-client");

        // Cache expiry is keyed per partition; cookie jar stored sid=xyz.
        assert!(!client.cookies.is_empty());
        drop(server);
        Ok(())
    }

    #[test]
    fn include_credentials_false_never_sends_or_stores_cookies() -> TestResult<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || -> TestResult<bool> {
            let (mut sock, _) = listener.accept()?;
            let mut reader = crate::http1::Http1Reader::new(sock.try_clone()?);
            let _ = reader.read_request_head()?;
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nSet-Cookie: secret=1; Path=/\r\nContent-Length: 2\r\n\r\nok",
            )?;
            sock.flush()?;

            let head2 = reader.read_request_head()?;
            let saw_cookie = head2.headers.get("cookie").is_some();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")?;
            sock.flush()?;
            Ok(saw_cookie)
        });

        let mut client = client()?;
        let url = format!("http://{addr}/");
        let p = partition()?;
        let mut req1 = FetchRequest::get(&url, p.clone());
        req1.include_credentials = false;
        let _ = client.fetch(&req1)?;
        assert!(
            client.cookies.is_empty(),
            "Set-Cookie must not be stored when include_credentials is false"
        );

        // Even if a cookie already exists in the jar, include_credentials=false must not send it.
        let pre = crate::cookies::parse_set_cookie(
            "pre=yes; Path=/",
            "127.0.0.1",
            "/",
            false,
            now_unix(),
        )?;
        client.cookies.store(pre, None, now_unix(), false);
        let mut req2 = FetchRequest::get(&url, p);
        req2.include_credentials = false;
        req2.headers.append_str("cookie", "explicit=1")?;
        let _ = client.fetch(&req2)?;
        let saw_cookie = server
            .join()
            .map_err(|_| std::io::Error::other("server panicked"))??;
        assert!(
            !saw_cookie,
            "Cookie header must not be sent when include_credentials is false"
        );
        Ok(())
    }

    #[test]
    fn connection_close_is_not_repooled() -> TestResult<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || -> TestResult<()> {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept()?;
                let mut reader = crate::http1::Http1Reader::new(sock.try_clone()?);
                let _ = reader.read_request_head()?;
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                )?;
                sock.flush()?;
            }
            Ok(())
        });

        let mut client = client()?;
        let url = format!("http://{addr}/close");
        let p = partition()?;
        let r1 = client.fetch(&FetchRequest::get(&url, p.clone()))?;
        assert_eq!(r1.status, 200);
        assert_eq!(client.pool.idle_len(), 0);
        let r2 = client.fetch(&FetchRequest::get(&url, p))?;
        assert_eq!(r2.status, 200);
        server
            .join()
            .map_err(|_| std::io::Error::other("server panicked"))??;
        Ok(())
    }

    #[test]
    fn cross_origin_redirect_strips_credentials_and_enforces_limit() -> TestResult<()> {
        let l1 = TcpListener::bind("127.0.0.1:0")?;
        let a1 = l1.local_addr()?;
        let l2 = TcpListener::bind("127.0.0.1:0")?;
        let a2 = l2.local_addr()?;

        let s1 = thread::spawn(move || -> TestResult<()> {
            let (mut sock, _) = l1.accept()?;
            let mut reader = crate::http1::Http1Reader::new(sock.try_clone()?);
            let _ = reader.read_request_head()?;
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{a2}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(resp.as_bytes())?;
            sock.flush()?;
            Ok(())
        });
        let s2 = thread::spawn(move || -> TestResult<(bool, bool, bool)> {
            let (mut sock, _) = l2.accept()?;
            let mut reader = crate::http1::Http1Reader::new(sock.try_clone()?);
            let head = reader.read_request_head()?;
            let saw_auth = head.headers.get("authorization").is_some();
            let saw_proxy_auth = head.headers.get("proxy-authorization").is_some();
            let saw_cookie = head.headers.get("cookie").is_some();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")?;
            sock.flush()?;
            Ok((saw_auth, saw_proxy_auth, saw_cookie))
        });

        let mut http = client()?;
        let mut req = FetchRequest::get(&format!("http://{a1}/start"), partition()?);
        req.headers
            .append_str("authorization", "Bearer top-secret")?;
        req.headers
            .append_str("proxy-authorization", "Basic c2VjcmV0")?;
        req.headers.append_str("cookie", "explicit=1")?;
        let resp = http.fetch(&req)?;
        assert_eq!(resp.status, 200);
        s1.join()
            .map_err(|_| std::io::Error::other("s1 panicked"))??;
        let (saw_auth, saw_proxy_auth, saw_cookie) = s2
            .join()
            .map_err(|_| std::io::Error::other("s2 panicked"))??;
        assert!(!saw_auth, "Authorization must be stripped cross-origin");
        assert!(
            !saw_proxy_auth,
            "Proxy-Authorization must be stripped cross-origin"
        );
        assert!(!saw_cookie, "Cookie must be stripped cross-origin");

        // Exceeding max_redirects must return Err(ClientError::RedirectLimit).
        let l3 = TcpListener::bind("127.0.0.1:0")?;
        let a3 = l3.local_addr()?;
        let s3 = thread::spawn(move || -> TestResult<()> {
            for _ in 0..2 {
                let (mut sock, _) = l3.accept()?;
                let mut reader = crate::http1::Http1Reader::new(sock.try_clone()?);
                let _ = reader.read_request_head()?;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{a3}/loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                sock.write_all(resp.as_bytes())?;
                sock.flush()?;
            }
            Ok(())
        });
        let mut limited = client()?;
        limited.max_redirects = 1;
        let res = limited.fetch(&FetchRequest::get(
            &format!("http://{a3}/loop"),
            partition()?,
        ));
        assert!(matches!(res, Err(ClientError::RedirectLimit)));
        s3.join()
            .map_err(|_| std::io::Error::other("s3 panicked"))??;
        Ok(())
    }
}

#[cfg(test)]
mod fetch_client_tests {
    //! End-to-end HTTP/1.1 fetch tests over the deterministic scripted server:
    //! methods, request fields, redirect semantics, and every timeout stage.
    //!
    //! Spec: RFC 9110 §9 (methods), §15 (status codes), RFC 9112 §9 (connection
    //! management), Fetch §4.4 (HTTP-redirect fetch), and SPEC.md §6.

    use std::time::Duration;

    use super::{
        ClientError, DOCUMENT_ACCEPT, DOCUMENT_ACCEPT_LANGUAGE, FetchRequest, HttpClient,
        TimeoutStage, Timeouts,
    };
    use crate::partition::NetworkPartitionKey;
    use crate::test_http_server::{ScriptedResponse, ScriptedServer};
    use crate::ua::{Platform, UserAgent};
    use ae_base::{SiteKey, StoragePartitionId};
    use ae_url::{Host, Origin};

    type TestResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

    fn partition() -> TestResult<NetworkPartitionKey> {
        Ok(NetworkPartitionKey::new(
            StoragePartitionId::new(1),
            SiteKey::new("http", "127.0.0.1")?,
            SiteKey::new("http", "127.0.0.1")?,
            Origin::new_tuple("http", Host::parse("127.0.0.1", false)?, None),
        ))
    }

    fn client() -> TestResult<HttpClient> {
        Ok(HttpClient::new(UserAgent::chromium_compatible(
            Platform::Linux,
            131,
        ))?)
    }

    #[test]
    fn clients_share_cached_platform_tls_config() -> TestResult<()> {
        let first = client()?;
        let second = client()?;
        assert!(std::sync::Arc::ptr_eq(
            &first.tls_config,
            &second.tls_config
        ));
        Ok(())
    }

    #[test]
    fn get_sends_authority_headers_and_returns_the_body() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"first".to_vec()).header("x-scripted", "yes"),
        ])?;
        let mut http = client()?;
        let mut request = FetchRequest::get(&server.url("/probe?a=1"), partition()?);
        request.headers.append_str("x-trace", "t-1")?;

        let response = http.fetch(&request)?;

        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"first");
        assert_eq!(
            response.headers.get("x-scripted").and_then(|v| v.as_str()),
            Some("yes")
        );
        assert_eq!(response.url, server.url("/probe?a=1"));
        assert!(!response.from_cache);

        let recorded = server.requests();
        assert_eq!(recorded.len(), 1);
        let request = recorded.first().ok_or("no recorded request")?;
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/probe?a=1");
        assert_eq!(request.version, crate::http1::HttpVersion::Http11);
        assert_eq!(request.header("x-trace"), Some("t-1"));
        // RFC 9110 §7.2: Host is the URL host serialization, non-default port included.
        let expected_host = server.url("").trim_start_matches("http://").to_owned();
        assert_eq!(request.header("host"), Some(expected_host.as_str()));
        assert!(
            request
                .header("user-agent")
                .is_some_and(|ua| ua.contains("Chrome")),
            "configured User-Agent must be sent"
        );
        assert!(!request.has_header("content-length"));
        Ok(())
    }

    #[test]
    fn get_sends_browser_document_negotiation_defaults() -> TestResult<()> {
        let server = ScriptedServer::start(vec![ScriptedResponse::ok(b"doc".to_vec())])?;
        let mut http = client()?;

        let response = http.fetch(&FetchRequest::get(&server.url("/"), partition()?))?;

        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"doc");
        let recorded = server.requests();
        let request = recorded.first().ok_or("no recorded request")?;
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/");
        // RFC 9110 §12.5.1: document-like GETs advertise the navigation range
        // list instead of a bare `*/*`, which loses server content negotiation.
        assert_eq!(request.header("accept"), Some(DOCUMENT_ACCEPT));
        // RFC 9110 §12.5.4: the browser default language range list.
        assert_eq!(
            request.header("accept-language"),
            Some(DOCUMENT_ACCEPT_LANGUAGE)
        );
        // The configured Chromium-compatible User-Agent and brand are unchanged.
        let user_agent = request.header("user-agent").ok_or("missing user-agent")?;
        assert!(user_agent.contains("Chrome/131."), "{user_agent}");
        assert!(user_agent.contains("AuxEngine/"), "{user_agent}");
        // A GET carries no body, and the default header set must not invent one.
        assert_eq!(request.body, Vec::<u8>::new());
        assert!(!request.has_header("content-length"));
        assert!(!request.has_header("transfer-encoding"));
        assert_eq!(request.header("accept-encoding"), Some("gzip, deflate, br"));
        Ok(())
    }

    #[test]
    fn explicit_negotiation_headers_override_the_defaults() -> TestResult<()> {
        let server = ScriptedServer::start(vec![ScriptedResponse::ok(b"{}".to_vec())])?;
        let mut http = client()?;
        let mut request = FetchRequest::get(&server.url("/api"), partition()?);
        request.headers.append_str("accept", "application/json")?;
        request
            .headers
            .append_str("accept-language", "fr-FR,fr;q=0.9")?;

        let _ = http.fetch(&request)?;

        let recorded = server.requests();
        let seen = recorded.first().ok_or("no recorded request")?;
        // An explicitly set field wins and is sent exactly once, not merged
        // with the default value.
        assert_eq!(seen.headers.get_all("accept").len(), 1);
        assert_eq!(seen.header("accept"), Some("application/json"));
        assert_eq!(seen.headers.get_all("accept-language").len(), 1);
        assert_eq!(seen.header("accept-language"), Some("fr-FR,fr;q=0.9"));
        Ok(())
    }

    #[test]
    fn non_document_methods_keep_the_wildcard_accept_without_language() -> TestResult<()> {
        let server = ScriptedServer::start(vec![ScriptedResponse::with_status(
            201,
            b"created".to_vec(),
        )])?;
        let mut http = client()?;
        let mut request = FetchRequest::get(&server.url("/items"), partition()?);
        "POST".clone_into(&mut request.method);
        request.body = b"payload".to_vec();

        let _ = http.fetch(&request)?;

        let recorded = server.requests();
        let seen = recorded.first().ok_or("no recorded request")?;
        assert_eq!(seen.method, "POST");
        assert_eq!(seen.header("accept"), Some("*/*"));
        assert!(!seen.has_header("accept-language"));
        assert_eq!(seen.header("content-length"), Some("7"));
        Ok(())
    }

    #[test]
    fn post_sends_body_and_content_length() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::with_status(201, b"created".to_vec()).reason("Made"),
        ])?;
        let mut http = client()?;
        let mut request = FetchRequest::get(&server.url("/items"), partition()?);
        "POST".clone_into(&mut request.method);
        request.headers.append_str("content-type", "text/plain")?;
        request.body = b"payload".to_vec();

        let response = http.fetch(&request)?;

        assert_eq!(response.status, 201);
        assert_eq!(response.body, b"created");
        let recorded = server.requests();
        let request = recorded.first().ok_or("no recorded request")?;
        assert_eq!(request.method, "POST");
        assert_eq!(request.body, b"payload");
        assert_eq!(request.header("content-length"), Some("7"));
        assert_eq!(request.header("content-type"), Some("text/plain"));
        Ok(())
    }

    #[test]
    fn same_origin_redirect_stops_before_contacting_another_port() -> TestResult<()> {
        let other = ScriptedServer::start(vec![ScriptedResponse::ok(Vec::new())])?;
        let server = ScriptedServer::start(vec![ScriptedResponse::redirect(307, &other.url("/"))])?;
        let request = FetchRequest::get(&server.url("/start"), partition()?);
        let document = ae_url::Url::parse(&server.url("/"))?;
        let result = client()?.fetch_same_origin(&request, &document);
        assert!(matches!(result, Err(ClientError::InvalidUrl(_))));
        assert_eq!(server.requests().len(), 1);
        assert!(other.requests().is_empty());
        Ok(())
    }

    #[test]
    fn redirect_chain_follows_location_and_reports_the_final_url() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::redirect(302, "/second"),
            ScriptedResponse::redirect(307, "/third"),
            ScriptedResponse::ok(b"landed".to_vec()),
        ])?;
        let mut http = client()?;

        let response = http.fetch(&FetchRequest::get(&server.url("/first"), partition()?))?;

        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"landed");
        assert_eq!(response.url, server.url("/third"));
        let targets: Vec<String> = server
            .requests()
            .into_iter()
            .map(|request| request.target)
            .collect();
        assert_eq!(targets, ["/first", "/second", "/third"]);
        Ok(())
    }

    #[test]
    fn see_other_downgrades_a_post_to_a_bodyless_get() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::redirect(303, "/done"),
            ScriptedResponse::ok(b"ok".to_vec()),
        ])?;
        let mut http = client()?;
        let mut request = FetchRequest::get(&server.url("/submit"), partition()?);
        "POST".clone_into(&mut request.method);
        request.body = b"form=1".to_vec();

        let response = http.fetch(&request)?;

        assert_eq!(response.status, 200);
        let recorded = server.requests();
        let follow_up = recorded.get(1).ok_or("missing redirect request")?;
        assert_eq!(follow_up.method, "GET");
        assert_eq!(follow_up.target, "/done");
        assert_eq!(follow_up.body, Vec::<u8>::new());
        assert!(!follow_up.has_header("content-length"));
        Ok(())
    }

    #[test]
    fn read_deadline_surfaces_as_a_read_timeout() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"late".to_vec()).delayed(Duration::from_millis(400)),
        ])?;
        let mut http = client()?;
        http.timeouts = Timeouts {
            connect: Duration::from_secs(5),
            read: Duration::from_millis(50),
            write: Duration::from_secs(5),
            total: Some(Duration::from_secs(10)),
        };

        let result = http.fetch(&FetchRequest::get(&server.url("/slow"), partition()?));

        assert!(
            matches!(result, Err(ClientError::Timeout(TimeoutStage::Read))),
            "expected a read deadline, got {result:?}"
        );
        // The timed-out connection is dropped, never returned to the pool.
        assert_eq!(http.pool.idle_len(), 0);
        Ok(())
    }

    #[test]
    fn total_budget_caps_a_generous_read_deadline() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"late".to_vec()).delayed(Duration::from_millis(400)),
        ])?;
        let mut http = client()?;
        http.timeouts = Timeouts {
            connect: Duration::from_secs(5),
            read: Duration::from_secs(30),
            write: Duration::from_secs(5),
            total: Some(Duration::from_millis(100)),
        };

        let result = http.fetch(&FetchRequest::get(&server.url("/slow"), partition()?));

        assert!(
            matches!(result, Err(ClientError::Timeout(TimeoutStage::Total))),
            "expected the total budget to be blamed, got {result:?}"
        );
        Ok(())
    }

    #[test]
    fn exhausted_total_budget_fails_before_dialing() -> TestResult<()> {
        let server = ScriptedServer::start(vec![ScriptedResponse::ok(b"never".to_vec())])?;
        let mut http = client()?;
        http.timeouts = Timeouts {
            total: Some(Duration::ZERO),
            ..http.timeouts
        };

        let result = http.fetch(&FetchRequest::get(&server.url("/never"), partition()?));

        assert!(matches!(
            result,
            Err(ClientError::Timeout(TimeoutStage::Total))
        ));
        assert_eq!(server.request_count(), 0);
        Ok(())
    }

    #[test]
    fn total_budget_bounds_a_trickling_body_not_each_read() -> TestResult<()> {
        // 20 bytes at 15 ms each = 300 ms of data, but every single read arrives
        // well inside the 200 ms read budget. Only the absolute deadline can
        // stop this fetch.
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(vec![b'x'; 20]).dripped(Duration::from_millis(15)),
        ])?;
        let mut http = client()?;
        http.timeouts = Timeouts {
            connect: Duration::from_secs(5),
            read: Duration::from_millis(200),
            write: Duration::from_secs(5),
            total: Some(Duration::from_millis(120)),
        };

        let result = http.fetch(&FetchRequest::get(&server.url("/drip"), partition()?));

        assert!(
            matches!(result, Err(ClientError::Timeout(TimeoutStage::Total))),
            "expected the absolute deadline to fire, got {result:?}"
        );
        Ok(())
    }

    #[test]
    fn retry_after_a_timeout_starts_a_fresh_connection() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"late".to_vec()).delayed(Duration::from_millis(300)),
            ScriptedResponse::ok(b"second".to_vec()),
        ])?;
        let mut http = client()?;
        http.timeouts = Timeouts {
            read: Duration::from_millis(50),
            ..http.timeouts
        };

        let first = http.fetch(&FetchRequest::get(&server.url("/one"), partition()?));
        assert!(matches!(
            first,
            Err(ClientError::Timeout(TimeoutStage::Read))
        ));
        // A later fetch must dial again rather than reuse the dead socket.
        http.timeouts = Timeouts::default();
        let second = http.fetch(&FetchRequest::get(&server.url("/two"), partition()?))?;
        assert_eq!(second.body, b"second");
        Ok(())
    }

    #[test]
    fn unbounded_and_default_budgets_are_documented_shapes() {
        let defaults = Timeouts::default();
        assert!(defaults.total.is_some_and(|total| total > defaults.read));
        let unbounded = Timeouts::unbounded();
        assert!(unbounded.total.is_none());
        assert!(unbounded.read >= Duration::from_secs(60));
        // Stage names are stable embedder-facing diagnostics.
        assert_eq!(TimeoutStage::Connect.to_string(), "connect");
        assert_eq!(TimeoutStage::Read.to_string(), "read");
        assert_eq!(TimeoutStage::Write.to_string(), "write");
        assert_eq!(TimeoutStage::Total.to_string(), "total budget");
    }

    #[test]
    fn decodes_gzip_and_deflate_responses_and_tracks_redirect_modes() -> TestResult<()> {
        let gzip_hello: Vec<u8> = vec![
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xf3, 0x48, 0xcd, 0xc9,
            0xc9, 0x07, 0x00, 0x82, 0x89, 0xd1, 0xf7, 0x05, 0x00, 0x00, 0x00,
        ];
        let deflate_hello: Vec<u8> = vec![0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00];
        let brotli_hello: Vec<u8> = vec![0x40, 0x00, 0x10, b'H', b'e', b'l', b'l', b'o', 0x03];
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(gzip_hello)
                .header("content-encoding", "gzip")
                .reason("Compressed"),
            ScriptedResponse::ok(deflate_hello).header("content-encoding", "deflate"),
            ScriptedResponse::ok(brotli_hello).header("content-encoding", "br"),
            ScriptedResponse::redirect(302, "/after"),
            ScriptedResponse::redirect(302, "/after"),
        ])?;
        let mut http = client()?;

        let r1 = http.fetch(&FetchRequest::get(&server.url("/gz"), partition()?))?;
        assert_eq!(r1.body, b"Hello");
        assert_eq!(r1.status_text, "Compressed");
        assert!(!r1.redirected);
        assert!(r1.headers.get("content-encoding").is_none());

        let r2 = http.fetch(&FetchRequest::get(&server.url("/df"), partition()?))?;
        assert_eq!(r2.body, b"Hello");

        let r_br = http.fetch(&FetchRequest::get(&server.url("/br"), partition()?))?;
        assert_eq!(r_br.body, b"Hello");
        assert!(r_br.headers.get("content-encoding").is_none());

        let mut manual_req = FetchRequest::get(&server.url("/redir-manual"), partition()?);
        manual_req.redirect_mode = super::RedirectMode::Manual;
        let r3 = http.fetch(&manual_req)?;
        assert_eq!(r3.status, 302);
        assert!(!r3.redirected);

        let mut err_req = FetchRequest::get(&server.url("/redir-err"), partition()?);
        err_req.redirect_mode = super::RedirectMode::Error;
        assert!(matches!(
            http.fetch(&err_req),
            Err(ClientError::RedirectBlocked)
        ));
        Ok(())
    }

    #[test]
    fn h2_response_events_skip_1xx_and_track_goaway_and_stream_reset() -> TestResult<()> {
        use crate::hpack::HpackField;
        use crate::{H2Event, Headers};

        let mut status = 0u16;
        let mut headers = Headers::new();
        let mut body = Vec::new();
        let mut goaway = false;

        let early_and_final = vec![
            H2Event::Headers {
                stream_id: 1,
                fields: vec![
                    HpackField::new(b":status".to_vec(), b"103".to_vec()),
                    HpackField::new(b"link".to_vec(), b"</app.css>; rel=preload".to_vec()),
                ],
                end_stream: false,
                trailers: false,
            },
            H2Event::Headers {
                stream_id: 1,
                fields: vec![
                    HpackField::new(b":status".to_vec(), b"200".to_vec()),
                    HpackField::new(b"content-type".to_vec(), b"text/html".to_vec()),
                ],
                end_stream: false,
                trailers: false,
            },
            H2Event::Data {
                stream_id: 1,
                data: b"ok".to_vec(),
                wire_len: 2,
                end_stream: true,
            },
            H2Event::GoAway {
                last_stream_id: 1,
                error_code: 0,
                debug: Vec::new(),
            },
        ];
        let done = HttpClient::process_h2_response_events(
            &early_and_final,
            1,
            &mut status,
            &mut headers,
            &mut body,
            &mut goaway,
        )?;
        assert!(done);
        assert_eq!(status, 200);
        assert_eq!(
            headers.get("content-type").and_then(|v| v.as_str()),
            Some("text/html")
        );
        assert!(
            headers.get("link").is_none(),
            "103 Early Hints headers must not pollute final response headers"
        );
        assert_eq!(body, b"ok");
        assert!(goaway);

        let reset = vec![H2Event::StreamReset {
            stream_id: 3,
            error_code: 0x8,
        }];
        let err = HttpClient::process_h2_response_events(
            &reset,
            3,
            &mut status,
            &mut headers,
            &mut body,
            &mut goaway,
        );
        assert!(matches!(err, Err(ClientError::Transport(_))));

        // RFC 9113 §6.8: GOAWAY with last_stream_id < stream_id must fail
        // immediately instead of leaving the caller waiting on an idle socket.
        let mut goaway_unprocessed = false;
        let rejected = vec![H2Event::GoAway {
            last_stream_id: 0,
            error_code: 0,
            debug: Vec::new(),
        }];
        let err = HttpClient::process_h2_response_events(
            &rejected,
            1,
            &mut status,
            &mut headers,
            &mut body,
            &mut goaway_unprocessed,
        );
        assert!(goaway_unprocessed);
        assert!(matches!(err, Err(ClientError::Transport(_))));
        assert_eq!(
            super::h2_events_retry_eligibility(&rejected, 1),
            super::RetryEligibility::Unprocessed
        );
        Ok(())
    }

    #[test]
    fn pooled_idle_eof_retries_idempotent_get_once_on_fresh_connection() -> TestResult<()> {
        use crate::Headers;
        use std::io::Write;
        use std::net::TcpListener;
        use std::thread;
        // First response keeps connection alive, then server immediately closes
        // it on the second accept without sending bytes (simulating server idle
        // close race), and serves 200 on the third accept.
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || -> TestResult<()> {
            // Connection 1: serve /one, then close after reading /two (EOF race).
            {
                let (mut socket, _) = listener.accept()?;
                let mut reader = crate::http1::Http1Reader::new(socket.try_clone()?);
                let _head = reader.read_request_head()?;
                let mut headers = Headers::new();
                drop(headers.append_str("content-length", "3"));
                let mut wire = crate::http1::serialize_response_head(&crate::http1::ResponseHead {
                    version: crate::http1::HttpVersion::Http11,
                    status: 200,
                    reason: "OK".to_owned(),
                    headers,
                });
                wire.extend_from_slice(b"one");
                socket.write_all(&wire)?;
                socket.flush()?;
                // Wait for client's second request on this pooled socket, then drop without replying.
                let _second = reader.read_request_head();
            }
            // Connection 2 (fresh dial after retry): serve /two.
            {
                let (mut socket, _) = listener.accept()?;
                let mut reader = crate::http1::Http1Reader::new(socket.try_clone()?);
                let _head = reader.read_request_head()?;
                let mut headers = Headers::new();
                drop(headers.append_str("content-length", "3"));
                let mut wire = crate::http1::serialize_response_head(&crate::http1::ResponseHead {
                    version: crate::http1::HttpVersion::Http11,
                    status: 200,
                    reason: "OK".to_owned(),
                    headers,
                });
                wire.extend_from_slice(b"two");
                socket.write_all(&wire)?;
                socket.flush()?;
            }
            Ok(())
        });

        let mut http = client()?;
        let r1 = http.fetch(&FetchRequest::get(
            &format!("http://127.0.0.1:{}/one", addr.port()),
            partition()?,
        ))?;
        assert_eq!(r1.body, b"one");
        let r2 = http.fetch(&FetchRequest::get(
            &format!("http://127.0.0.1:{}/two", addr.port()),
            partition()?,
        ))?;
        assert_eq!(r2.body, b"two");
        server
            .join()
            .map_err(|_| "server thread panicked")?
            .map_err(|e| format!("server error: {e}"))?;
        Ok(())
    }

    #[test]
    fn interleave_socket_addrs_alternates_ipv6_and_ipv4() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
        let v6a = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443);
        let v6b = SocketAddr::new(
            IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 1)),
            443,
        );
        let v4a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443);
        let v4b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 443);
        assert_eq!(
            super::interleave_socket_addrs(vec![v6a, v6b, v4a, v4b]),
            vec![v6a, v4a, v6b, v4b]
        );
        assert_eq!(
            super::interleave_socket_addrs(vec![v4a, v4b, v6a]),
            vec![v4a, v6a, v4b]
        );
    }

    #[test]
    fn typed_client_errors_preserve_decoding_scheme_redirect_and_tls_causes() -> TestResult<()> {
        use std::io::Write as _;

        // 1. Unsupported scheme returns typed `UnsupportedScheme`.
        let mut http = client()?;
        let ftp = http.fetch(&FetchRequest::get("ftp://example.com/a", partition()?));
        assert!(matches!(ftp, Err(ClientError::UnsupportedScheme(ref s)) if s == "ftp"));

        // 2. Corrupt gzip returns typed `ContentDecoding`.
        let bad_gzip = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"not-gzip".to_vec()).header("content-encoding", "gzip"),
        ])?;
        let decode_res = http.fetch(&FetchRequest::get(&bad_gzip.url("/"), partition()?));
        assert!(matches!(decode_res, Err(ClientError::ContentDecoding(_))));

        // 3. `RedirectMode::Error` returns typed `RedirectBlocked`.
        let redir = ScriptedServer::start(vec![ScriptedResponse::redirect(302, "/next")])?;
        let mut blocked_req = FetchRequest::get(&redir.url("/"), partition()?);
        blocked_req.redirect_mode = super::RedirectMode::Error;
        let blocked_res = http.fetch(&blocked_req);
        assert!(matches!(blocked_res, Err(ClientError::RedirectBlocked)));

        // 4. Followed redirect populates `redirect_chain` in order.
        let chain_srv = ScriptedServer::start(vec![
            ScriptedResponse::redirect(302, "/two"),
            ScriptedResponse::ok(b"done".to_vec()),
        ])?;
        let chain_res = http.fetch(&FetchRequest::get(&chain_srv.url("/one"), partition()?))?;
        assert!(chain_res.redirected);
        assert_eq!(chain_res.redirect_chain, vec![chain_srv.url("/two")]);

        // 5. Non-TLS server on an `https://` URL fails with typed `ClientError::Tls`
        //    (TLS validation is strictly enforced, never relaxed).
        let plain_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let tls_port = plain_listener.local_addr()?.port();
        let peer = std::thread::spawn(move || {
            if let Ok((mut s, _)) = plain_listener.accept() {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
            }
        });
        let tls_res = http.fetch(&FetchRequest::get(
            &format!("https://127.0.0.1:{tls_port}/"),
            partition()?,
        ));
        let _ = peer.join();
        assert!(
            matches!(tls_res, Err(ClientError::Tls(_))),
            "expected typed ClientError::Tls, got {tls_res:?}"
        );
        Ok(())
    }

    #[test]
    fn revalidates_stale_entry_with_304_and_merges_headers() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"cached-body".to_vec())
                .header("cache-control", "max-age=60")
                .header("etag", "\"v1\"")
                .header("age", "120")
                .header("x-version", "one"),
            ScriptedResponse::with_status(304, Vec::new())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v1\"")
                .header("x-version", "two"),
        ])?;
        let mut http = client()?;
        let url = server.url("/reval");
        let first = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(first.status, 200);
        assert_eq!(first.body, b"cached-body");
        assert!(!first.from_cache);

        let second = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert!(
            second.from_cache,
            "304 must be served from the stored entry"
        );
        assert_eq!(second.status, 200);
        assert_eq!(second.body, b"cached-body");
        assert_eq!(
            second.headers.get("x-version").and_then(|v| v.as_str()),
            Some("two")
        );
        assert_eq!(
            second.headers.get("cache-control").and_then(|v| v.as_str()),
            Some("max-age=300")
        );
        assert_eq!(
            second.headers.get("etag").and_then(|v| v.as_str()),
            Some("\"v1\"")
        );
        assert!(second.headers.contains("age"));
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests.get(1).and_then(|r| r.header("if-none-match")),
            Some("\"v1\""),
            "stored ETag must become a conditional validator"
        );

        // The merged max-age=300 makes the updated entry fresh: no third request.
        let third = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert!(third.from_cache);
        assert_eq!(third.body, b"cached-body");
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn zero_lifetime_validator_response_is_stored_and_revalidated() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"validator-body".to_vec())
                .header("cache-control", "max-age=0")
                .header("etag", "\"zero-v1\""),
            ScriptedResponse::with_status(304, Vec::new())
                .header("cache-control", "max-age=300")
                .header("etag", "\"zero-v1\""),
        ])?;
        let mut http = client()?;
        let url = server.url("/zero-life");
        let first = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(first.status, 200);
        assert_eq!(first.body, b"validator-body");
        assert!(!first.from_cache);

        let second = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert!(
            second.from_cache,
            "zero-lifetime response with ETag must be stored and revalidated with 304"
        );
        assert_eq!(second.status, 200);
        assert_eq!(second.body, b"validator-body");
        assert_eq!(
            server
                .requests()
                .get(1)
                .and_then(|r| r.header("if-none-match")),
            Some("\"zero-v1\"")
        );
        Ok(())
    }

    #[test]
    fn serves_stale_entry_on_500_within_stale_if_error() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"good-body".to_vec())
                .header("cache-control", "max-age=60, stale-if-error=600")
                .header("age", "120"),
            ScriptedResponse::with_status(500, b"boom".to_vec()),
        ])?;
        let mut http = client()?;
        let url = server.url("/stale-error");
        let first = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(first.body, b"good-body");
        let second = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(second.status, 200);
        assert_eq!(second.body, b"good-body");
        assert!(second.from_cache);
        assert!(second.headers.contains("age"));
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    fn range_request(url: &str, range: &str) -> TestResult<FetchRequest> {
        let mut request = FetchRequest::get(url, partition()?);
        request.headers.append_str("range", range)?;
        Ok(request)
    }

    #[test]
    fn serves_byte_ranges_from_cached_complete_response() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"0123456789".to_vec())
                .header("cache-control", "max-age=300")
                .header("content-type", "text/plain"),
        ])?;
        let mut http = client()?;
        let url = server.url("/range-complete");
        let first = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(first.status, 200);
        assert_eq!(first.body, b"0123456789");

        let single = http.fetch(&range_request(&url, "bytes=2-5")?)?;
        assert_eq!(single.status, 206);
        assert_eq!(single.body, b"2345");
        assert!(single.from_cache);
        assert_eq!(
            single.headers.get("content-range").and_then(|v| v.as_str()),
            Some("bytes 2-5/10")
        );
        assert_eq!(
            single
                .headers
                .get("content-length")
                .and_then(|v| v.as_str()),
            Some("4")
        );
        assert!(single.headers.contains("age"));

        let suffix = http.fetch(&range_request(&url, "bytes=-3")?)?;
        assert_eq!(suffix.status, 206);
        assert_eq!(suffix.body, b"789");
        assert_eq!(
            suffix.headers.get("content-range").and_then(|v| v.as_str()),
            Some("bytes 7-9/10")
        );

        let open = http.fetch(&range_request(&url, "bytes=8-")?)?;
        assert_eq!(open.status, 206);
        assert_eq!(open.body, b"89");
        assert_eq!(
            open.headers.get("content-range").and_then(|v| v.as_str()),
            Some("bytes 8-9/10")
        );

        let unsatisfiable = http.fetch(&range_request(&url, "bytes=50-60")?)?;
        assert_eq!(unsatisfiable.status, 416);
        assert_eq!(unsatisfiable.body, Vec::<u8>::new());
        assert!(unsatisfiable.from_cache);
        assert_eq!(
            unsatisfiable
                .headers
                .get("content-range")
                .and_then(|v| v.as_str()),
            Some("bytes */10")
        );
        assert_eq!(
            unsatisfiable
                .headers
                .get("content-length")
                .and_then(|v| v.as_str()),
            Some("0")
        );

        // Unsupported units and malformed specs are ignored, serving the cached 200.
        for ignored in ["items=0-1", "bytes=5-1", "bytes=a-b"] {
            let response = http.fetch(&range_request(&url, ignored)?)?;
            assert_eq!(response.status, 200, "{ignored}");
            assert_eq!(response.body, b"0123456789", "{ignored}");
            assert!(response.from_cache);
            assert!(response.headers.get("content-range").is_none());
        }

        let multipart = http.fetch(&range_request(&url, "bytes=0-1, 8-9")?)?;
        assert_eq!(multipart.status, 206);
        assert!(multipart.from_cache);
        assert!(multipart.headers.get("content-range").is_none());
        let content_type = multipart
            .headers
            .get("content-type")
            .and_then(|v| v.as_str())
            .ok_or("missing multipart content-type")?;
        assert!(content_type.starts_with("multipart/byteranges; boundary="));
        let parts = crate::range::parse_multipart_byteranges(content_type, &multipart.body)
            .ok_or("multipart body parses")?;
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].range.first, 0);
        assert_eq!(parts[0].range.last, 1);
        assert_eq!(parts[0].complete_length, Some(10));
        assert_eq!(parts[0].body, b"01");
        assert_eq!(parts[1].range.first, 8);
        assert_eq!(parts[1].range.last, 9);
        assert_eq!(parts[1].body, b"89");
        assert_eq!(server.request_count(), 1);
        Ok(())
    }

    #[test]
    fn combines_two_partial_range_fetches_into_complete_cache_entry() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::with_status(206, b"Hello".to_vec())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v1\"")
                .header("content-range", "bytes 0-4/10")
                .header("content-type", "text/plain"),
            ScriptedResponse::with_status(206, b"World".to_vec())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v1\"")
                .header("content-range", "bytes 5-9/10")
                .header("content-type", "text/plain"),
        ])?;
        let mut http = client()?;
        let url = server.url("/combine");
        let first = http.fetch(&range_request(&url, "bytes=0-4")?)?;
        assert_eq!(first.status, 206);
        assert_eq!(first.body, b"Hello");
        assert!(!first.from_cache);
        // A Range request defaults to identity so offsets match bytes we store.
        let recorded = server.requests();
        assert_eq!(recorded[0].header("accept-encoding"), Some("identity"));
        assert_eq!(http.cache.partial_count(), 1);
        // The incomplete response must not satisfy a full GET lookup.
        let full_headers = super::Headers::new();
        assert_eq!(
            http.cache
                .lookup(
                    &partition()?,
                    "GET",
                    &url,
                    &full_headers,
                    crate::cache::now_unix()
                )
                .0,
            super::CacheDecision::Miss
        );

        let second = http.fetch(&range_request(&url, "bytes=5-9")?)?;
        assert_eq!(second.status, 206);
        assert_eq!(second.body, b"World");
        assert_eq!(server.request_count(), 2);
        assert_eq!(http.cache.partial_count(), 0);
        let (decision, stored) = http.cache.lookup(
            &partition()?,
            "GET",
            &url,
            &full_headers,
            crate::cache::now_unix(),
        );
        assert_eq!(decision, super::CacheDecision::Fresh);
        assert_eq!(
            stored.map(|e| e.body.as_slice()),
            Some(b"HelloWorld".as_slice())
        );

        let full = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(full.status, 200);
        assert_eq!(full.body, b"HelloWorld");
        assert!(full.from_cache);
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn cached_partial_serves_covered_range_but_never_full_get() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::with_status(206, b"Hello".to_vec())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v1\"")
                .header("content-range", "bytes 0-4/10"),
            ScriptedResponse::ok(b"FullBody!!".to_vec())
                .header("cache-control", "max-age=300")
                .header("content-type", "text/plain"),
        ])?;
        let mut http = client()?;
        let url = server.url("/partial-serve");
        let first = http.fetch(&range_request(&url, "bytes=0-4")?)?;
        assert_eq!(first.status, 206);

        let covered = http.fetch(&range_request(&url, "bytes=2-4")?)?;
        assert_eq!(covered.status, 206);
        assert_eq!(covered.body, b"llo");
        assert!(covered.from_cache);
        assert_eq!(
            covered
                .headers
                .get("content-range")
                .and_then(|v| v.as_str()),
            Some("bytes 2-4/10")
        );
        assert_eq!(server.request_count(), 1);

        // A full GET must go to the network, not replay the partial as complete.
        let full = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(full.status, 200);
        assert_eq!(full.body, b"FullBody!!");
        assert!(!full.from_cache);
        assert_eq!(server.request_count(), 2);

        // The complete entry now serves ranges locally as well.
        let after = http.fetch(&range_request(&url, "bytes=3-5")?)?;
        assert_eq!(after.status, 206);
        assert_eq!(after.body, b"lBo");
        assert!(after.from_cache);
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn stores_multipart_206_parts_and_combines_them_to_complete() -> TestResult<()> {
        let body = crate::range::serialize_multipart_byteranges(
            "b",
            10,
            &[
                crate::range::ByteRangePart {
                    range: crate::range::ByteRange::new(0, 4).ok_or("range")?,
                    content_type: Some("text/plain"),
                    body: b"Hello",
                },
                crate::range::ByteRangePart {
                    range: crate::range::ByteRange::new(5, 9).ok_or("range")?,
                    content_type: Some("text/plain"),
                    body: b"World",
                },
            ],
        );
        let server = ScriptedServer::start(vec![
            ScriptedResponse::with_status(206, body)
                .header("cache-control", "max-age=300")
                .header("etag", "\"v1\"")
                .header("content-type", "multipart/byteranges; boundary=b"),
        ])?;
        let mut http = client()?;
        let url = server.url("/multipart");
        let first = http.fetch(&range_request(&url, "bytes=0-4,5-9")?)?;
        assert_eq!(first.status, 206);
        assert!(first.headers.get("content-range").is_none());
        assert_eq!(http.cache.partial_count(), 0);

        let full = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(full.status, 200);
        assert_eq!(full.body, b"HelloWorld");
        assert!(full.from_cache);
        assert_eq!(
            full.headers.get("content-type").and_then(|v| v.as_str()),
            Some("text/plain")
        );
        assert_eq!(server.request_count(), 1);
        Ok(())
    }

    #[test]
    fn revalidation_with_range_304_serves_range_from_freshened_entry() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"0123456789".to_vec())
                .header("cache-control", "max-age=60")
                .header("etag", "\"v1\"")
                .header("age", "120"),
            ScriptedResponse::with_status(304, Vec::new())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v1\""),
        ])?;
        let mut http = client()?;
        let url = server.url("/reval-range");
        let _ = http.fetch(&FetchRequest::get(&url, partition()?))?;
        let ranged = http.fetch(&range_request(&url, "bytes=2-4")?)?;
        assert_eq!(ranged.status, 206);
        assert_eq!(ranged.body, b"234");
        assert_eq!(
            ranged.headers.get("content-range").and_then(|v| v.as_str()),
            Some("bytes 2-4/10")
        );
        assert!(ranged.from_cache);
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].header("if-none-match"), Some("\"v1\""));
        assert_eq!(
            requests[1].header("range"),
            None,
            "subrange validation must not forward Range"
        );
        // The freshened entry now answers ranges without contacting origin.
        let cached = http.fetch(&range_request(&url, "bytes=0-1")?)?;
        assert_eq!(cached.status, 206);
        assert_eq!(cached.body, b"01");
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn revalidation_with_range_200_slices_the_new_representation() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"0123456789".to_vec())
                .header("cache-control", "max-age=60")
                .header("etag", "\"v1\"")
                .header("age", "120"),
            ScriptedResponse::ok(b"abcdefghij".to_vec())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v2\""),
        ])?;
        let mut http = client()?;
        let url = server.url("/reval-range-200");
        let _ = http.fetch(&FetchRequest::get(&url, partition()?))?;
        let ranged = http.fetch(&range_request(&url, "bytes=1-3")?)?;
        assert_eq!(ranged.status, 206);
        assert_eq!(ranged.body, b"bcd");
        assert!(!ranged.from_cache);
        assert_eq!(
            ranged.headers.get("content-range").and_then(|v| v.as_str()),
            Some("bytes 1-3/10")
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].header("if-none-match"), Some("\"v1\""));
        assert_eq!(requests[1].header("range"), None);

        let full = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(full.status, 200);
        assert_eq!(full.body, b"abcdefghij");
        assert!(full.from_cache);
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn partial_with_unknown_length_is_not_cached_or_replayed() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::with_status(206, b"Hello".to_vec())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v1\"")
                .header("content-range", "bytes 0-4/*"),
            ScriptedResponse::ok(b"0123456789".to_vec()).header("cache-control", "max-age=300"),
        ])?;
        let mut http = client()?;
        let url = server.url("/unknown-length");
        let first = http.fetch(&range_request(&url, "bytes=0-4")?)?;
        assert_eq!(first.status, 206);
        assert_eq!(first.body, b"Hello");
        assert!(http.cache.is_empty());
        let full = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(full.status, 200);
        assert_eq!(full.body, b"0123456789");
        assert!(!full.from_cache);
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn stale_while_revalidate_serves_stale_immediately_and_refreshes_in_background()
    -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"old".to_vec())
                .header("cache-control", "max-age=1, stale-while-revalidate=60")
                .header("etag", "\"v1\"")
                .header("age", "10"),
            ScriptedResponse::ok(b"new".to_vec())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v2\"")
                .delayed(Duration::from_millis(400)),
        ])?;
        let mut http = client()?;
        let url = server.url("/swr-async");
        let first = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(first.body, b"old");
        assert!(!first.from_cache);

        let start = std::time::Instant::now();
        let stale = http.fetch(&FetchRequest::get(&url, partition()?))?;
        let elapsed = start.elapsed();
        assert_eq!(stale.status, 200);
        assert_eq!(stale.body, b"old");
        assert!(stale.from_cache);
        assert!(
            elapsed < Duration::from_millis(300),
            "stale fetch must not wait for the delayed refresh (took {elapsed:?})"
        );
        assert_eq!(http.pending_background_refreshes(), 1);

        let applied = http.wait_for_background_refreshes();
        assert_eq!(applied, 1);
        assert_eq!(http.pending_background_refreshes(), 0);
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].header("if-none-match"), Some("\"v1\""));
        assert_eq!(requests[1].header("range"), None);

        let fresh = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(fresh.status, 200);
        assert_eq!(fresh.body, b"new");
        assert!(fresh.from_cache);
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn stale_while_revalidate_background_304_merges_headers() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"body".to_vec())
                .header("cache-control", "max-age=1, stale-while-revalidate=60")
                .header("etag", "\"v1\"")
                .header("x-version", "one")
                .header("age", "10"),
            ScriptedResponse::with_status(304, Vec::new())
                .header("cache-control", "max-age=300")
                .header("etag", "\"v1\"")
                .header("x-version", "two"),
        ])?;
        let mut http = client()?;
        let url = server.url("/swr-304");
        let _ = http.fetch(&FetchRequest::get(&url, partition()?))?;
        let stale = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(stale.body, b"body");
        assert!(stale.from_cache);
        let applied = http.wait_for_background_refreshes();
        assert_eq!(applied, 1);
        let refreshed = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(refreshed.body, b"body");
        assert!(refreshed.from_cache);
        assert_eq!(
            refreshed.headers.get("x-version").and_then(|v| v.as_str()),
            Some("two")
        );
        assert_eq!(
            refreshed
                .headers
                .get("cache-control")
                .and_then(|v| v.as_str()),
            Some("max-age=300")
        );
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn background_refresh_coalesces_duplicate_stale_hits() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"old".to_vec())
                .header("cache-control", "max-age=1, stale-while-revalidate=60")
                .header("etag", "\"v1\"")
                .header("age", "10"),
            ScriptedResponse::ok(b"new".to_vec())
                .header("cache-control", "max-age=300")
                .delayed(Duration::from_millis(200)),
        ])?;
        let mut http = client()?;
        let url = server.url("/swr-coalesce");
        let _ = http.fetch(&FetchRequest::get(&url, partition()?))?;
        let first_stale = http.fetch(&FetchRequest::get(&url, partition()?))?;
        let second_stale = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(first_stale.body, b"old");
        assert_eq!(second_stale.body, b"old");
        assert!(first_stale.from_cache && second_stale.from_cache);
        assert_eq!(http.pending_background_refreshes(), 1);
        assert_eq!(http.wait_for_background_refreshes(), 1);
        assert_eq!(server.request_count(), 2);
        let fresh = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(fresh.body, b"new");
        assert!(fresh.from_cache);
        Ok(())
    }

    #[test]
    fn synchronous_swr_fallback_remains_available() -> TestResult<()> {
        let server = ScriptedServer::start(vec![
            ScriptedResponse::ok(b"old".to_vec())
                .header("cache-control", "max-age=1, stale-while-revalidate=60")
                .header("etag", "\"v1\"")
                .header("age", "10"),
            ScriptedResponse::ok(b"new".to_vec()).header("cache-control", "max-age=300"),
        ])?;
        let mut http = client()?;
        http.background_revalidate = false;
        let url = server.url("/swr-sync");
        let _ = http.fetch(&FetchRequest::get(&url, partition()?))?;
        let second = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(second.status, 200);
        assert_eq!(second.body, b"new");
        assert!(!second.from_cache);
        assert_eq!(http.pending_background_refreshes(), 0);
        let third = http.fetch(&FetchRequest::get(&url, partition()?))?;
        assert_eq!(third.body, b"new");
        assert!(third.from_cache);
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[test]
    fn same_site_for_cookies_requires_matching_context() -> TestResult<()> {
        use ae_url::Url;
        let site_a = SiteKey::new("https", "a.co.uk")?;
        let site_b = SiteKey::new("https", "b.co.uk")?;
        let origin_a = Origin::new_tuple("https", ae_url::Host::parse("a.co.uk", false)?, None);
        let origin_a_sub =
            Origin::new_tuple("https", ae_url::Host::parse("sub.a.co.uk", false)?, None);
        let target_a = Url::parse("https://a.co.uk/resource")?;
        let target_b = Url::parse("https://b.co.uk/resource")?;

        let part_a = NetworkPartitionKey::new(
            StoragePartitionId::new(1),
            site_a.clone(),
            site_a.clone(),
            origin_a.clone(),
        );
        // Missing client origin defaults to cross-site.
        let missing_client = FetchRequest::get(target_a.href().as_str(), part_a.clone());
        assert!(!super::is_same_site_for_cookies(&missing_client, &target_a));

        // Matching top-level, frame, client, and empty ancestors is same-site.
        let mut same_site = FetchRequest::get(target_a.href().as_str(), part_a.clone());
        same_site.client_origin = Some(origin_a_sub);
        assert!(super::is_same_site_for_cookies(&same_site, &target_a));
        assert!(!super::is_same_site_for_cookies(&same_site, &target_b));

        // Cross-site ancestor frame (A -> B -> A) is cross-site.
        let mut nested = same_site.clone();
        nested.ancestor_frame_sites = vec![site_b.clone()];
        assert!(!super::is_same_site_for_cookies(&nested, &target_a));

        // Embedded frame under a different top-level site is cross-site.
        let part_cross =
            NetworkPartitionKey::new(StoragePartitionId::new(1), site_b, site_a, origin_a.clone());
        let mut embedded = FetchRequest::get(target_a.href().as_str(), part_cross);
        embedded.client_origin = Some(origin_a);
        assert!(!super::is_same_site_for_cookies(&embedded, &target_a));

        // Distinct public-suffix subdomains on github.io remain cross-site.
        let gh_a = SiteKey::new("https", "a.github.io")?;
        let gh_origin_a =
            Origin::new_tuple("https", ae_url::Host::parse("a.github.io", false)?, None);
        let gh_target_b = Url::parse("https://b.github.io/x")?;
        let gh_part = NetworkPartitionKey::new(
            StoragePartitionId::new(1),
            gh_a.clone(),
            gh_a,
            gh_origin_a.clone(),
        );
        let mut gh_req = FetchRequest::get(gh_target_b.href().as_str(), gh_part);
        gh_req.client_origin = Some(gh_origin_a);
        assert!(!super::is_same_site_for_cookies(&gh_req, &gh_target_b));
        Ok(())
    }

    #[derive(Debug)]
    struct LocalPinnedVerifier {
        expected: Vec<u8>,
        schemes: Vec<rustls::SignatureScheme>,
    }

    impl rustls::client::danger::ServerCertVerifier for LocalPinnedVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &rustls::pki_types::CertificateDer<'_>,
            _intermediates: &[rustls::pki_types::CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            if end_entity.as_ref() == self.expected.as_slice() {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::UnknownIssuer,
                ))
            }
        }
        fn verify_tls12_signature(
            &self,
            _m: &[u8],
            _c: &rustls::pki_types::CertificateDer<'_>,
            _d: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _m: &[u8],
            _c: &rustls::pki_types::CertificateDer<'_>,
            _d: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.schemes.clone()
        }
    }

    fn h2_test_configs() -> TestResult<(
        std::sync::Arc<rustls::ServerConfig>,
        std::sync::Arc<rustls::ClientConfig>,
    )> {
        use std::sync::Arc;
        let cert_bytes =
            crate::test_tls_fixture::pem_block_bytes(crate::test_tls_fixture::TEST_CERT_PEM);
        let key_bytes =
            crate::test_tls_fixture::pem_block_bytes(crate::test_tls_fixture::TEST_KEY_PEM);
        let cert = rustls::pki_types::CertificateDer::from(cert_bytes.clone());
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(key_bytes),
        );
        let mut server_cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)?;
        server_cfg.alpn_protocols = vec![crate::tls::ALPN_H2.to_vec()];
        let schemes = rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes();
        let mut client_cfg = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(LocalPinnedVerifier {
                expected: cert_bytes,
                schemes,
            }))
            .with_no_client_auth();
        client_cfg.alpn_protocols = vec![crate::tls::ALPN_H2.to_vec()];
        Ok((Arc::new(server_cfg), Arc::new(client_cfg)))
    }

    fn run_h2_upload_with_65535_window(body_len: usize) -> TestResult<()> {
        use crate::client::{NegotiatedProtocol, Timeouts};
        use crate::hpack::HpackField;
        use std::io::{Read, Write};
        let (server_cfg, client_cfg) = h2_test_configs()?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = std::thread::spawn(move || -> TestResult<usize> {
            let (stream, _) = listener.accept()?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
            let conn = rustls::ServerConnection::new(server_cfg)?;
            let mut tls = rustls::StreamOwned::new(conn, stream);
            while tls.conn.is_handshaking() {
                tls.conn.complete_io(&mut tls.sock)?;
            }
            // Enforce the RFC 9113 default 65,535-byte window strictly on both
            // connection and stream levels so the client must wait for WINDOW_UPDATE.
            let mut decoder =
                crate::h2::H2FrameDecoder::new(crate::h2::MAX_FRAME_SIZE_DEFAULT as usize);
            let mut hpack_dec = crate::hpack::HpackDecoder::default();
            let mut hpack_enc = crate::hpack::HpackEncoder::new(4096);
            // Send empty SETTINGS (leaves INITIAL_WINDOW_SIZE at 65,535).
            let settings = crate::h2::H2Frame::new(crate::h2::FRAME_SETTINGS, 0, 0, Vec::new())?;
            tls.write_all(&settings.serialize())?;
            tls.flush()?;

            let mut preface_left = crate::h2::CLIENT_PREFACE.len();
            let mut buf = vec![0u8; 65_536];
            let mut conn_win: i64 = 65_535;
            let mut stream_win: i64 = 65_535;
            let mut received = 0usize;
            let mut req_stream = 0u32;
            let mut done = false;
            while !done {
                let n = tls.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                let mut slice = &buf[..n];
                if preface_left > 0 {
                    let take = preface_left.min(slice.len());
                    preface_left -= take;
                    slice = &slice[take..];
                }
                let frames = decoder.push(slice)?;
                let mut out = Vec::new();
                for frame in frames {
                    match frame.frame_type {
                        crate::h2::FRAME_SETTINGS if frame.flags & 1 == 0 => {
                            let ack = crate::h2::H2Frame::new(
                                crate::h2::FRAME_SETTINGS,
                                1,
                                0,
                                Vec::new(),
                            )?;
                            out.extend(ack.serialize());
                        }
                        crate::h2::FRAME_HEADERS => {
                            req_stream = frame.stream_id;
                            let _ = hpack_dec.decode(&frame.payload)?;
                            if frame.flags & 1 != 0 {
                                done = true;
                            }
                        }
                        crate::h2::FRAME_DATA => {
                            let wire_len = i64::try_from(frame.payload.len())?;
                            conn_win -= wire_len;
                            stream_win -= wire_len;
                            if conn_win < 0 || stream_win < 0 {
                                return Err(std::io::Error::other(format!(
                                    "client exceeded 65535 window: conn={conn_win} stream={stream_win}"
                                ))
                                .into());
                            }
                            for &byte in &frame.payload {
                                let expected = u8::try_from((received.wrapping_mul(31)) & 0xFF)
                                    .unwrap_or_default();
                                if byte != expected {
                                    return Err(std::io::Error::other(format!(
                                        "payload mismatch at byte {received}: got {byte}, expected {expected}"
                                    ))
                                    .into());
                                }
                                received += 1;
                            }
                            if frame.flags & 1 != 0 {
                                done = true;
                            } else if wire_len > 0 {
                                let inc = u32::try_from(wire_len)?;
                                conn_win += wire_len;
                                stream_win += wire_len;
                                let wu0 = crate::h2::H2Frame::new(
                                    crate::h2::FRAME_WINDOW_UPDATE,
                                    0,
                                    0,
                                    inc.to_be_bytes().to_vec(),
                                )?;
                                let wus = crate::h2::H2Frame::new(
                                    crate::h2::FRAME_WINDOW_UPDATE,
                                    0,
                                    frame.stream_id,
                                    inc.to_be_bytes().to_vec(),
                                )?;
                                out.extend(wu0.serialize());
                                out.extend(wus.serialize());
                            }
                        }
                        _ => {}
                    }
                }
                if !out.is_empty() {
                    tls.write_all(&out)?;
                    tls.flush()?;
                }
            }
            let resp_body = received.to_string().into_bytes();
            let resp_hdrs = vec![
                HpackField::new(b":status".to_vec(), b"200".to_vec()),
                HpackField::new(
                    b"content-length".to_vec(),
                    resp_body.len().to_string().into_bytes(),
                ),
            ];
            let hdr_frame = crate::h2::H2Frame::new(
                crate::h2::FRAME_HEADERS,
                0x4,
                req_stream,
                hpack_enc.encode(&resp_hdrs),
            )?;
            let data_frame =
                crate::h2::H2Frame::new(crate::h2::FRAME_DATA, 0x1, req_stream, resp_body)?;
            tls.write_all(&hdr_frame.serialize())?;
            tls.write_all(&data_frame.serialize())?;
            tls.flush()?;
            tls.conn.send_close_notify();
            let _ = tls.flush();
            Ok(received)
        });

        let mut http = HttpClient::with_tls_config(
            UserAgent::chromium_compatible(Platform::Linux, 131),
            client_cfg,
        );
        http.timeouts = Timeouts {
            connect: Duration::from_secs(10),
            read: Duration::from_secs(30),
            write: Duration::from_secs(30),
            total: Some(Duration::from_secs(60)),
        };
        let url = format!("https://{addr}/upload");
        let payload: Vec<u8> = (0..body_len)
            .map(|i| u8::try_from((i.wrapping_mul(31)) & 0xFF).unwrap_or_default())
            .collect();
        let mut request = FetchRequest::get(&url, partition()?);
        request.method = "POST".to_owned();
        request.body = payload;
        let response = http.fetch(&request)?;
        let got = server
            .join()
            .map_err(|_| std::io::Error::other("server panicked"))??;
        assert_eq!(got, body_len);
        assert_eq!(response.protocol, NegotiatedProtocol::Http2);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, body_len.to_string().as_bytes());
        Ok(())
    }

    #[test]
    fn cross_site_redirect_bounce_withholds_same_site_cookies() -> TestResult<()> {
        use crate::cache::now_unix;
        use crate::cookies::parse_set_cookie;
        use std::io::Write as _;
        use std::net::TcpListener;
        use std::thread;
        let bounce_listener = TcpListener::bind("127.0.0.1:0")?;
        let bounce_port = bounce_listener.local_addr()?.port();
        let origin_listener = TcpListener::bind("localhost:0")?;
        let origin_port = origin_listener.local_addr()?.port();
        let origin_url = format!("http://localhost:{origin_port}");
        let bounce_url = format!("http://127.0.0.1:{bounce_port}");

        let s_origin = thread::spawn(move || -> TestResult<Option<String>> {
            let (mut s1, _) = origin_listener.accept()?;
            let mut r1 = crate::http1::Http1Reader::new(s1.try_clone()?);
            let _ = r1.read_request_head()?;
            let redir = format!(
                "HTTP/1.1 302 Found\r\nLocation: {bounce_url}/mid\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            s1.write_all(redir.as_bytes())?;
            s1.flush()?;

            let (mut s2, _) = origin_listener.accept()?;
            let mut r2 = crate::http1::Http1Reader::new(s2.try_clone()?);
            let head = r2.read_request_head()?;
            let cookie = head
                .headers
                .get("cookie")
                .and_then(crate::headers::HeaderValue::as_str)
                .map(str::to_owned);
            s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")?;
            s2.flush()?;
            Ok(cookie)
        });
        let s_bounce = thread::spawn(move || -> TestResult<()> {
            let (mut sock, _) = bounce_listener.accept()?;
            let mut reader = crate::http1::Http1Reader::new(sock.try_clone()?);
            let _ = reader.read_request_head()?;
            let redir = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://localhost:{origin_port}/end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(redir.as_bytes())?;
            sock.flush()?;
            Ok(())
        });

        let mut http = client()?;
        let now = now_unix();
        for header in [
            "s=strict; Path=/; SameSite=Strict",
            "l=lax; Path=/; SameSite=Lax",
        ] {
            let c = parse_set_cookie(header, "localhost", "/", false, now)?;
            http.cookies.store(c, None, now, false);
        }
        let site_a = SiteKey::new("http", "localhost")?;
        let origin_a = Origin::new_tuple("http", ae_url::Host::parse("localhost", false)?, None);
        let part_a = NetworkPartitionKey::new(
            StoragePartitionId::new(1),
            site_a.clone(),
            site_a,
            origin_a.clone(),
        );
        let mut req = FetchRequest::get(&format!("{origin_url}/start"), part_a);
        req.client_origin = Some(origin_a);
        let resp = http.fetch(&req)?;
        assert_eq!(resp.status, 200);
        s_bounce
            .join()
            .map_err(|_| std::io::Error::other("bounce panicked"))??;
        let final_cookie = s_origin
            .join()
            .map_err(|_| std::io::Error::other("origin panicked"))??;
        assert!(
            final_cookie.is_none(),
            "cross-site redirect bounce must withhold SameSite cookies, got {final_cookie:?}"
        );
        Ok(())
    }

    #[test]
    fn h2_upload_1_mib_waits_for_window_updates() -> TestResult<()> {
        run_h2_upload_with_65535_window(1024 * 1024)
    }

    #[test]
    fn h2_upload_100_mib_waits_for_window_updates() -> TestResult<()> {
        run_h2_upload_with_65535_window(100 * 1024 * 1024)
    }

    #[test]
    fn h2_download_100_mib_succeeds() -> TestResult<()> {
        use crate::client::{NegotiatedProtocol, Timeouts};
        use crate::h2::{H2Connection, H2Event, H2Role};
        use crate::hpack::HpackField;
        use std::io::{Read, Write};
        const TOTAL: usize = 100 * 1024 * 1024;
        let (server_cfg, client_cfg) = h2_test_configs()?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || -> TestResult<()> {
            let (stream, _) = listener.accept()?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
            let conn = rustls::ServerConnection::new(server_cfg)?;
            let mut tls = rustls::StreamOwned::new(conn, stream);
            while tls.conn.is_handshaking() {
                tls.conn.complete_io(&mut tls.sock)?;
            }
            let mut h2 = H2Connection::new(H2Role::Server);
            tls.write_all(&h2.take_output())?;
            tls.flush()?;

            let mut buf = vec![0u8; 65_536];
            let mut stream_id = None;
            let mut sent = 0usize;
            let chunk = vec![0x5Au8; 16_384];
            loop {
                if let Some(sid) = stream_id {
                    while sent < TOTAL {
                        let remaining = TOTAL - sent;
                        let piece = remaining.min(chunk.len());
                        let is_end = piece == remaining;
                        if h2.send_data(sid, &chunk[..piece], is_end).is_err() {
                            break;
                        }
                        sent += piece;
                    }
                    let out = h2.take_output();
                    if !out.is_empty() {
                        tls.write_all(&out)?;
                        tls.flush()?;
                    }
                    if sent == TOTAL {
                        break;
                    }
                }
                let n = tls.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                for event in h2.receive(&buf[..n])? {
                    if let H2Event::Headers { stream_id: sid, .. } = event {
                        stream_id = Some(sid);
                        h2.send_headers(
                            sid,
                            vec![
                                HpackField::new(b":status".to_vec(), b"200".to_vec()),
                                HpackField::new(
                                    b"content-length".to_vec(),
                                    TOTAL.to_string().into_bytes(),
                                ),
                            ],
                            false,
                            false,
                        )?;
                    }
                }
                let out = h2.take_output();
                if !out.is_empty() {
                    tls.write_all(&out)?;
                    tls.flush()?;
                }
            }
            // Wait until the client finishes reading before closing so unread
            // trailing WINDOW_UPDATE frames cannot trigger a TCP RST.
            let _ = done_rx.recv_timeout(Duration::from_secs(30));
            tls.conn.send_close_notify();
            let _ = tls.flush();
            Ok(())
        });

        let mut http = HttpClient::with_tls_config(
            UserAgent::chromium_compatible(Platform::Linux, 131),
            client_cfg,
        );
        http.timeouts = Timeouts {
            connect: Duration::from_secs(10),
            read: Duration::from_secs(30),
            write: Duration::from_secs(30),
            total: Some(Duration::from_secs(60)),
        };
        let response = http.fetch(&FetchRequest::get(
            &format!("https://{addr}/big"),
            partition()?,
        ));
        let _ = done_tx.send(());
        server
            .join()
            .map_err(|_| std::io::Error::other("server panicked"))??;
        let response = response?;
        assert_eq!(response.protocol, NegotiatedProtocol::Http2);
        assert_eq!(response.status, 200);
        assert_eq!(response.body.len(), TOTAL);
        assert!(response.body.iter().all(|&b| b == 0x5A));
        Ok(())
    }
}

/// Interleaves address families starting with the first resolved family
/// (RFC 8305 §4 — Happy Eyeballs v2) so an unreachable IPv6 or IPv4 prefix
/// does not block fallback to the alternate family.
fn interleave_socket_addrs(resolved: Vec<std::net::SocketAddr>) -> Vec<std::net::SocketAddr> {
    if resolved.len() <= 1 {
        return resolved;
    }
    let first_is_v6 = resolved[0].is_ipv6();
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    for addr in resolved {
        if addr.is_ipv6() == first_is_v6 {
            primary.push(addr);
        } else {
            secondary.push(addr);
        }
    }
    let mut out = Vec::with_capacity(primary.len() + secondary.len());
    let mut p = primary.into_iter();
    let mut s = secondary.into_iter();
    loop {
        match (p.next(), s.next()) {
            (Some(a), Some(b)) => {
                out.push(a);
                out.push(b);
            }
            (Some(a), None) => out.push(a),
            (None, Some(b)) => out.push(b),
            (None, None) => break,
        }
    }
    out
}
