//! I/O-free protocol cores, redirect policy, and the single cookie-selection
//! implementation shared by `NetworkService` and the `HttpClient` adapter.
//!
//! Spec: RFC 9110/9112/9113, RFC 6265bis §5.2–§5.6, WHATWG Fetch §4.5.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

use ae_base::SiteKey;
use ae_url::{Origin, Url};

use crate::client::{
    ClientError, RedirectMode, content_codings, decode_body_codings, negotiation_defaults,
};
use crate::cookies::{CookieRequest, CookieStore, parse_set_cookie};
use crate::h2::{ExtensiblePriority, H2Error, request_headers};
use crate::headers::{HeaderName, Headers};
use crate::hpack::HpackField;
use crate::http1::{
    BodyFraming, ChunkedDecoder, HttpVersion, ResponseHead as Http1ResponseHead,
    parse_response_head, request_head, response_body_framing, serialize_request_head,
};
use crate::partition::NetworkPartitionKey;
use crate::ua::UserAgent;

use super::RequestDescriptor;

/// Hard cap on buffered encoded/decoded response bytes (256 MiB).
pub(crate) const MAX_RESPONSE_BODY_BYTES: usize = 256 * 1024 * 1024;

/// Computes RFC 6265bis §5.2 same-site state from the request's client origin,
/// top-level site, frame site, and ancestor frame chain. Missing or opaque
/// context defaults to cross-site.
#[must_use]
pub fn is_same_site_for_cookies(
    partition: &NetworkPartitionKey,
    client_origin: Option<&Origin>,
    ancestor_frame_sites: &[SiteKey],
    target: &Url,
) -> bool {
    let Some(target_site) = target.as_site_key() else {
        return false;
    };
    let Some(client_site) = client_origin.and_then(Origin::to_site_key) else {
        return false;
    };
    target_site == partition.top_level_site
        && target_site == partition.frame_site
        && target_site == client_site
        && ancestor_frame_sites.iter().all(|site| *site == target_site)
}

/// Serializes the CHIPS top-level-site partition key string.
fn chips_partition_key(partition: &NetworkPartitionKey) -> String {
    format!(
        "{}://{}",
        partition.top_level_site.scheme(),
        partition.top_level_site.host()
    )
}

/// Inputs to the single cookie-selection implementation in `ae-net`.
#[derive(Debug, Clone, Copy)]
pub struct CookieSelection<'a> {
    /// Whether credentials (cookies) are included on this request.
    pub include_credentials: bool,
    /// Whether this request is a top-level navigation (`SameSite=Lax`).
    pub is_top_level_navigation: bool,
    /// HTTP method token.
    pub method: &'a str,
    /// Target host (without port).
    pub host: &'a str,
    /// Request target path (and optional query string).
    pub target: &'a str,
    /// Whether the target scheme is secure (`https`).
    pub secure: bool,
    /// Computed RFC 6265bis §5.2 same-site relationship (incl. redirect chain).
    pub same_site_for_cookies: bool,
    /// Current Unix timestamp in seconds.
    pub now_unix: u64,
}

/// Single cookie-selection implementation for `ae-net`.
///
/// Spec: RFC 6265bis §5.5 (retrieval) and §5.6 (CHIPS partition keying).
#[must_use]
pub fn select_cookie_header(
    store: &CookieStore,
    partition: &NetworkPartitionKey,
    query: &CookieSelection<'_>,
) -> Option<String> {
    if !query.include_credentials {
        return None;
    }
    let partition_key = chips_partition_key(partition);
    let ctx = CookieRequest {
        host: query.host,
        path: query.target.split('?').next().unwrap_or("/"),
        secure_scheme: query.secure,
        same_site_for_cookies: query.same_site_for_cookies,
        is_top_level_navigation: query.is_top_level_navigation,
        safe_method: matches!(query.method, "GET" | "HEAD" | "OPTIONS" | "TRACE"),
        partition: Some(&partition_key),
        has_storage_access: false,
        now_unix: query.now_unix,
    };
    let cookies = store.cookies_for(&ctx);
    if cookies.is_empty() {
        None
    } else {
        Some(CookieStore::cookie_header(&cookies))
    }
}

/// Single `Set-Cookie` ingestion implementation for `ae-net`.
///
/// Spec: RFC 6265bis §5.6 (storage model).
pub fn store_response_cookies(
    store: &mut CookieStore,
    partition: &NetworkPartitionKey,
    include_credentials: bool,
    host: &str,
    target: &str,
    secure: bool,
    headers: &Headers,
    now_unix: u64,
) {
    if !include_credentials {
        return;
    }
    let partition_key = chips_partition_key(partition);
    let request_path = target.split('?').next().unwrap_or("/");
    for value in headers.get_all("set-cookie") {
        if let Some(text) = value.as_str()
            && let Ok(cookie) = parse_set_cookie(text, host, request_path, secure, now_unix)
        {
            store.store(cookie, Some(partition_key.clone()), now_unix, secure);
        }
    }
}

/// Returns whether `status` is an HTTP redirect status followed by Fetch §4.5.
#[must_use]
pub(crate) const fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Resolves a host/port without blocking the reactor for IP literals and `localhost`.
///
/// Non-IP hostnames fall back to synchronous `ToSocketAddrs` until `NET-05`
/// wires the asynchronous DNS resolver in `service/resolver.rs`.
pub(crate) fn resolve_addrs(host: &str, port: u16) -> Result<Vec<SocketAddr>, ClientError> {
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    if bare.eq_ignore_ascii_case("localhost") {
        return Ok(vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ]);
    }
    let addrs: Vec<SocketAddr> = (bare, port)
        .to_socket_addrs()
        .map_err(|e| ClientError::Transport(format!("resolve {host}:{port}: {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(ClientError::Transport(format!(
            "resolve {host}:{port}: no addresses"
        )));
    }
    Ok(addrs)
}

/// RFC 9113 §8.2.2 connection-specific fields forbidden in HTTP/2 headers.
fn is_h2_forbidden_field(name: &str) -> bool {
    matches!(
        name,
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" | "host"
    )
}

/// Serializes an HTTP/1.1 request head + body using shared negotiation defaults.
pub(crate) fn build_http1_request_bytes(
    desc: &RequestDescriptor,
    user_agent: &UserAgent,
    authority: &str,
    target: &str,
    cookie_header: Option<&str>,
) -> Vec<u8> {
    let mut headers = Headers::new();
    drop(headers.append_str("host", authority));
    drop(headers.append_str("user-agent", &user_agent.ua_string));
    for (name, value) in negotiation_defaults(&desc.method, &desc.headers) {
        drop(headers.append_str(name, value));
    }
    drop(headers.append_str("connection", "close"));
    if let Some(cookie) = cookie_header {
        drop(headers.append_str("cookie", cookie));
    }
    if !desc.body.is_empty() && !desc.headers.contains("content-length") {
        drop(headers.append_str("content-length", &desc.body.len().to_string()));
    }
    for (name, value) in desc.headers.iter() {
        if !desc.include_credentials && name.as_str() == "cookie" {
            continue;
        }
        if let Some(v) = value.as_str() {
            drop(headers.append_str(&name.to_string(), v));
        }
    }
    let Ok(head) = request_head(&desc.method, target, HttpVersion::Http11, headers) else {
        return Vec::new();
    };
    let mut out = serialize_request_head(&head);
    out.extend_from_slice(&desc.body);
    out
}

/// Builds HTTP/2 HPACK request fields using shared negotiation defaults.
pub(crate) fn build_h2_request_fields(
    desc: &RequestDescriptor,
    user_agent: &UserAgent,
    scheme: &str,
    authority: &str,
    target: &str,
    cookie_header: Option<&str>,
) -> Vec<HpackField> {
    let mut fields = request_headers(&desc.method, scheme, authority, target, None);
    fields.push(HpackField::new(
        b"user-agent".to_vec(),
        user_agent.ua_string.as_bytes().to_vec(),
    ));
    for (name, value) in negotiation_defaults(&desc.method, &desc.headers) {
        fields.push(HpackField::new(
            name.as_bytes().to_vec(),
            value.as_bytes().to_vec(),
        ));
    }
    if desc.priority != super::RequestPriority::default()
        && !desc.headers.contains("priority")
        && let Some(prio) =
            ExtensiblePriority::new(desc.priority.urgency, desc.priority.incremental)
    {
        fields.push(HpackField::new(
            b"priority".to_vec(),
            prio.serialize().into_bytes(),
        ));
    }
    if let Some(cookie) = cookie_header {
        fields.push(HpackField::new(
            b"cookie".to_vec(),
            cookie.as_bytes().to_vec(),
        ));
    }
    for (name, value) in desc.headers.iter() {
        if !desc.include_credentials && name.as_str() == "cookie" {
            continue;
        }
        let lower = name.as_str();
        if is_h2_forbidden_field(lower) {
            continue;
        }
        if lower == "te"
            && !value
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case("trailers"))
        {
            continue;
        }
        fields.push(HpackField::new(
            lower.as_bytes().to_vec(),
            value.as_bytes().to_vec(),
        ));
    }
    fields
}

/// Converts decoded HTTP/2 response HPACK fields into `(status, Headers)`.
pub(crate) fn parse_h2_response_headers(
    fields: Vec<HpackField>,
) -> Result<(u16, Headers), H2Error> {
    let mut status: Option<u16> = None;
    let mut headers = Headers::new();
    for field in fields {
        let name = std::str::from_utf8(&field.name).map_err(|_| H2Error::InvalidHeaderBlock)?;
        if name == ":status" {
            let value =
                std::str::from_utf8(&field.value).map_err(|_| H2Error::InvalidHeaderBlock)?;
            status = value.parse::<u16>().ok();
            continue;
        }
        if name.starts_with(':') {
            continue;
        }
        if let Ok(header_name) = HeaderName::new(name)
            && let Ok(header_value) = crate::headers::HeaderValue::from_bytes(&field.value)
        {
            headers.append(header_name, header_value);
        }
    }
    let status = status.ok_or(H2Error::MissingPseudoHeader)?;
    Ok((status, headers))
}

/// Decision produced when a redirect status is received.
#[derive(Debug)]
pub(crate) enum RedirectDecision {
    /// Return the redirect response directly to the caller (no `Location` or `Manual`).
    DeliverAsResponse,
    /// Follow the redirect to `next_url`, mutating `desc` and `redirect_chain_same_site`.
    Follow { location: String, next_url: String },
}

/// Applies WHATWG Fetch §4.5 redirect handling to `desc`.
pub(crate) fn resolve_redirect(
    desc: &mut RequestDescriptor,
    status: u16,
    headers: &Headers,
    redirects_done: u8,
    redirect_chain_same_site: &mut bool,
) -> Result<RedirectDecision, ClientError> {
    let Some(location) = headers
        .get("location")
        .and_then(crate::headers::HeaderValue::as_str)
        .map(str::to_owned)
    else {
        return Ok(RedirectDecision::DeliverAsResponse);
    };
    match desc.redirect_mode {
        RedirectMode::Manual => return Ok(RedirectDecision::DeliverAsResponse),
        RedirectMode::Error => return Err(ClientError::RedirectBlocked),
        RedirectMode::Follow => {}
    }
    if redirects_done >= desc.max_redirects {
        return Err(ClientError::RedirectLimit);
    }
    let base = Url::parse(&desc.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
    let next = Url::parse_with_base(&location, Some(&base))
        .map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
    if !matches!(next.scheme(), "http" | "https") {
        return Err(ClientError::UnsupportedScheme(next.scheme().to_owned()));
    }
    if base.origin() != next.origin() {
        for name in ["authorization", "proxy-authorization", "cookie"] {
            if let Ok(header) = HeaderName::new(name) {
                desc.headers.remove(&header);
            }
        }
    }
    *redirect_chain_same_site = *redirect_chain_same_site
        && is_same_site_for_cookies(
            &desc.partition,
            desc.client_origin.as_ref(),
            &desc.ancestor_frame_sites,
            &base,
        )
        && is_same_site_for_cookies(
            &desc.partition,
            desc.client_origin.as_ref(),
            &desc.ancestor_frame_sites,
            &next,
        );
    let next_url = next.serialize(true);
    desc.url.clone_from(&next_url);
    let rewrite = (status == 303 && !matches!(desc.method.as_str(), "GET" | "HEAD"))
        || (matches!(status, 301 | 302) && desc.method == "POST");
    if rewrite {
        "GET".clone_into(&mut desc.method);
        desc.body.clear();
        for name in [
            "content-encoding",
            "content-language",
            "content-location",
            "content-type",
            "content-length",
        ] {
            if let Ok(header) = HeaderName::new(name) {
                desc.headers.remove(&header);
            }
        }
    }
    Ok(RedirectDecision::Follow { location, next_url })
}

/// Incremental HTTP/1.1 response head and body decoder.
#[derive(Debug)]
pub(crate) struct H1Decoder {
    raw: Vec<u8>,
    state: H1State,
}

#[derive(Debug)]
enum H1State {
    Head,
    ContentLength(u64),
    Chunked(ChunkedDecoder),
    CloseDelimited,
    Done,
}

/// Output from one incremental HTTP/1.1 feed step.
#[derive(Debug)]
pub(crate) struct H1Step {
    pub head: Option<Http1ResponseHead>,
    pub body: Vec<u8>,
    pub done: bool,
}

impl H1Decoder {
    pub(crate) const fn new() -> Self {
        Self {
            raw: Vec::new(),
            state: H1State::Head,
        }
    }

    pub(crate) fn push(
        &mut self,
        input: &[u8],
        eof: bool,
        method: &str,
    ) -> Result<H1Step, ClientError> {
        let mut head = None;
        let mut body = Vec::new();
        if matches!(self.state, H1State::Head) {
            self.raw.extend_from_slice(input);
            let parsed = parse_response_head(&self.raw).map_err(ClientError::Http1)?;
            let Some((parsed_head, consumed)) = parsed else {
                if eof {
                    return Err(ClientError::Transport(
                        "unexpected EOF before response headers".to_owned(),
                    ));
                }
                return Ok(H1Step {
                    head: None,
                    body,
                    done: false,
                });
            };
            let leftover = self.raw.split_off(consumed);
            self.raw.clear();
            let status = parsed_head.status;
            let no_body = method.eq_ignore_ascii_case("HEAD")
                || matches!(status, 204 | 304)
                || (100..200).contains(&status);
            self.state = if no_body {
                H1State::Done
            } else {
                match response_body_framing(&parsed_head).map_err(ClientError::Http1)? {
                    BodyFraming::None | BodyFraming::Fixed(0) => H1State::Done,
                    BodyFraming::Fixed(n) => H1State::ContentLength(n),
                    BodyFraming::Chunked => H1State::Chunked(ChunkedDecoder::new()),
                    BodyFraming::CloseDelimited => H1State::CloseDelimited,
                }
            };
            head = Some(parsed_head);
            if !leftover.is_empty() || eof || matches!(self.state, H1State::Done) {
                self.push_body(&leftover, eof, &mut body)?;
            }
        } else {
            self.push_body(input, eof, &mut body)?;
        }
        let done = matches!(self.state, H1State::Done);
        Ok(H1Step { head, body, done })
    }

    fn push_body(&mut self, input: &[u8], eof: bool, out: &mut Vec<u8>) -> Result<(), ClientError> {
        match &mut self.state {
            H1State::Head | H1State::Done => {}
            H1State::ContentLength(remaining) => {
                let take = usize::try_from(*remaining)
                    .unwrap_or(usize::MAX)
                    .min(input.len());
                out.extend_from_slice(&input[..take]);
                *remaining = remaining.saturating_sub(take as u64);
                if *remaining == 0 {
                    self.state = H1State::Done;
                } else if eof {
                    return Err(ClientError::Transport(
                        "unexpected EOF before Content-Length satisfied".to_owned(),
                    ));
                }
            }
            H1State::Chunked(decoder) => {
                let chunk = decoder.push(input, eof).map_err(ClientError::Http1)?;
                out.extend_from_slice(&chunk.data);
                if chunk.finished {
                    self.state = H1State::Done;
                } else if eof {
                    return Err(ClientError::Transport(
                        "unexpected EOF before chunked body terminated".to_owned(),
                    ));
                }
            }
            H1State::CloseDelimited => {
                out.extend_from_slice(input);
                if eof {
                    self.state = H1State::Done;
                }
            }
        }
        Ok(())
    }
}

/// Credit-gated response body queue supporting transparent `Content-Encoding`
/// decoding without violating backpressure.
#[derive(Debug)]
pub(crate) struct ResponseBodyQueue {
    codings: Vec<String>,
    raw_encoded: Vec<u8>,
    ready: VecDeque<u8>,
    finished: bool,
}

impl ResponseBodyQueue {
    pub(crate) fn new(headers: &mut Headers, method: &str) -> Self {
        let codings = if method.eq_ignore_ascii_case("HEAD") {
            Vec::new()
        } else {
            content_codings(headers)
        };
        if !codings.is_empty() {
            if let Ok(ce) = HeaderName::new("content-encoding") {
                headers.remove(&ce);
            }
            if let Ok(cl) = HeaderName::new("content-length") {
                headers.remove(&cl);
            }
        }
        Self {
            codings,
            raw_encoded: Vec::new(),
            ready: VecDeque::new(),
            finished: false,
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<(), ClientError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.codings.is_empty() {
            self.ready.extend(bytes);
        } else {
            let next = self.raw_encoded.len().saturating_add(bytes.len());
            if next > MAX_RESPONSE_BODY_BYTES {
                return Err(ClientError::ContentDecoding(
                    "encoded body exceeds limit".to_owned(),
                ));
            }
            self.raw_encoded.extend_from_slice(bytes);
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self) -> Result<(), ClientError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        if !self.codings.is_empty() && !self.raw_encoded.is_empty() {
            let raw = std::mem::take(&mut self.raw_encoded);
            let decoded = decode_body_codings(&self.codings, raw)?;
            self.ready.extend(decoded);
        }
        Ok(())
    }

    pub(crate) fn drain_up_to(&mut self, max_bytes: usize) -> Vec<u8> {
        let n = max_bytes.min(self.ready.len());
        if n == 0 {
            return Vec::new();
        }
        self.ready.drain(..n).collect()
    }

    pub(crate) fn is_completely_drained(&self) -> bool {
        self.finished && self.ready.is_empty()
    }
}
