//! DNS wire-format codec (RFC 1035), SVCB/HTTPS records (RFC 9460), encrypted
//! resolver transports for DoT (RFC 7858) and DoH (RFC 8484), partition-scoped
//! TTL cache, split-horizon fallback, and Happy Eyeballs v3 ordering
//! (draft-ietf-happy-happyeyeballs-v3 / RFC 8305).
//!
//! All wire parsers are clean-room, bounded, total, and reject compression
//! pointer loops and malformed SvcParams without panicking.

use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_url::Url;
use rustls::{ClientConfig, ClientConnection, StreamOwned};

use crate::headers::Headers;
use crate::http1::{
    Http1Reader, HttpVersion, read_response_from, request_head, serialize_request_head,
};
use crate::tls;

/// DNS A resource record type (RFC 1035 §3.2.2).
pub const RR_A: u16 = 1;
/// DNS AAAA resource record type (RFC 3596 §2.1).
pub const RR_AAAA: u16 = 28;
/// DNS SVCB resource record type (RFC 9460 §2).
pub const RR_SVCB: u16 = 64;
/// DNS HTTPS resource record type (RFC 9460 §9).
pub const RR_HTTPS: u16 = 65;

/// Default maximum DNS message size over TCP/DoT/DoH (RFC 1035 §4.2.2).
pub const MAX_DNS_MESSAGE_BYTES: usize = 65_535;
/// RFC 8305 §5 / Happy Eyeballs v3 resolution delay waiting for AAAA/HTTPS after A.
pub const HAPPY_EYEBALLS_RESOLUTION_DELAY: Duration = Duration::from_millis(50);
/// RFC 8305 §5 / Happy Eyeballs v3 delay before starting the next connection race.
pub const HAPPY_EYEBALLS_ATTEMPT_DELAY: Duration = Duration::from_millis(250);
/// Default maximum cached DNS entries across all partitions.
pub const MAX_CACHE_ENTRIES: usize = 1024;
/// Default negative-cache TTL for `NXDOMAIN`.
pub const DEFAULT_NEGATIVE_TTL: Duration = Duration::from_secs(30);
/// Upper clamp on cached positive TTL (24 hours).
const MAX_POSITIVE_TTL_SECS: u64 = 86_400;
/// Lower clamp on cached non-zero positive TTL (1 second).
const MIN_POSITIVE_TTL_SECS: u64 = 1;
/// Maximum compression pointer jumps allowed while decoding a single name.
const MAX_COMPRESSION_JUMPS: usize = 32;

const SVCB_KEY_MANDATORY: u16 = 0;
const SVCB_KEY_ALPN: u16 = 1;
const SVCB_KEY_NO_DEFAULT_ALPN: u16 = 2;
const SVCB_KEY_PORT: u16 = 3;
const SVCB_KEY_IPV4HINT: u16 = 4;
const SVCB_KEY_ECH: u16 = 5;
const SVCB_KEY_IPV6HINT: u16 = 6;

/// DNS errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsError {
    /// Wire message truncated or malformed.
    Malformed,
    /// Name compression loop or depth limit exceeded.
    CompressionLoop,
    /// Name or message too long.
    TooLong,
    /// Response code was not NOERROR.
    Rcode(u8),
}

impl fmt::Display for DnsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DNS error: {self:?}")
    }
}
impl std::error::Error for DnsError {}

/// Resolver transport selection.
///
/// Every variant is backed by a live implementation: plaintext UDP/TCP (RFC 1035),
/// DNS over TLS (RFC 7858), DNS over HTTPS POST (RFC 8484), or OS resolution
/// (`ToSocketAddrs`) for split-horizon / corporate VPN hostnames.
#[derive(Clone)]
pub enum ResolverTransport {
    /// Cleartext UDP 53 with TCP fallback for truncated (`TC`) responses.
    Plaintext(SocketAddr),
    /// DNS over TLS (RFC 7858): two-octet length-prefixed wire frames over TLS.
    DoT {
        /// Resolver socket address (typically port 853).
        server: SocketAddr,
        /// TLS server name used for certificate verification and SNI.
        server_name: String,
        /// Verified TLS client configuration.
        tls_config: Arc<ClientConfig>,
    },
    /// DNS over HTTPS (RFC 8484 §4.1): `POST` with `application/dns-message`.
    DoH {
        /// Resolver socket address (typically port 443).
        server: SocketAddr,
        /// Absolute `https://` DoH endpoint URL (e.g. `https://dns.example/dns-query`).
        url: String,
        /// Verified TLS client configuration.
        tls_config: Arc<ClientConfig>,
    },
    /// OS resolver fallback (`ToSocketAddrs`) for split-horizon and `/etc/hosts`.
    System,
}

impl fmt::Debug for ResolverTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plaintext(addr) => f.debug_tuple("Plaintext").field(addr).finish(),
            Self::DoT {
                server,
                server_name,
                ..
            } => f
                .debug_struct("DoT")
                .field("server", server)
                .field("server_name", server_name)
                .finish_non_exhaustive(),
            Self::DoH { server, url, .. } => f
                .debug_struct("DoH")
                .field("server", server)
                .field("url", url)
                .finish_non_exhaustive(),
            Self::System => f.write_str("System"),
        }
    }
}

/// Configuration for live resolution, split-horizon fallback, and Happy Eyeballs v3.
#[derive(Debug, Clone)]
pub struct ResolverConfig {
    /// Primary DNS transport.
    pub primary: ResolverTransport,
    /// Optional fallback transport for split-horizon names (`NXDOMAIN`,
    /// empty answers, or encrypted resolver failure).
    pub split_horizon_fallback: Option<ResolverTransport>,
    /// Per-exchange query timeout.
    pub timeout: Duration,
    /// Delay between concurrent Happy Eyeballs v3 connection attempts (`<= 250ms`
    /// keeps a black-holed address family under the 300 ms gate).
    pub attempt_delay: Duration,
}

impl Default for ResolverConfig {
    fn default() -> Self {
        Self::system()
    }
}

impl ResolverConfig {
    /// Default configuration using OS resolution with RFC 8305 / HEv3 pacing.
    #[must_use]
    pub const fn system() -> Self {
        Self {
            primary: ResolverTransport::System,
            split_horizon_fallback: None,
            timeout: Duration::from_secs(3),
            attempt_delay: HAPPY_EYEBALLS_ATTEMPT_DELAY,
        }
    }
}

/// Errors from live resolution.
#[derive(Debug)]
pub enum ResolveError {
    /// DNS wire codec error.
    Wire(DnsError),
    /// OS socket error.
    Io(std::io::Error),
    /// TLS configuration or handshake error (DoT/DoH).
    Tls(String),
    /// HTTP framing or non-200 / wrong content-type response (DoH).
    Http(String),
    /// Invalid resolver endpoint URL (DoH).
    InvalidUrl(String),
    /// Server returned a nonzero rcode.
    ServerFailure(u8),
    /// No usable answers.
    NoAddresses,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "resolution error: {self:?}")
    }
}
impl std::error::Error for ResolveError {}

/// Resolves a hostname through plaintext UDP DNS, returning Happy Eyeballs
/// ordered addresses.
///
/// # Errors
/// Returns wire, IO, or server failure errors.
pub fn resolve(
    host: &str,
    server: SocketAddr,
    timeout: Duration,
) -> Result<Vec<IpAddr>, ResolveError> {
    let response = resolve_full(host, &ResolverTransport::Plaintext(server), timeout)?;
    let mut answers = Vec::with_capacity(response.ipv4.len() + response.ipv6.len());
    answers.extend(response.ipv4.iter().copied().map(IpAddr::V4));
    answers.extend(response.ipv6.iter().copied().map(IpAddr::V6));
    if answers.is_empty() {
        return Err(ResolveError::NoAddresses);
    }
    Ok(happy_eyeballs_order(&answers))
}

/// Resolves `A`, `AAAA`, and `HTTPS` (RFC 9460) records over `transport`.
///
/// `NXDOMAIN` or transport errors on `HTTPS` queries are treated as absent
/// service bindings when `A` or `AAAA` succeeds so legacy resolvers continue
/// to work.
pub fn resolve_full(
    host: &str,
    transport: &ResolverTransport,
    timeout: Duration,
) -> Result<DnsResponse, ResolveError> {
    if matches!(transport, ResolverTransport::System) {
        return resolve_system(host);
    }
    let mut combined = DnsResponse::empty();
    let mut saw_addr_success = false;
    let mut last_err = None;
    let mut min_ttl = u32::MAX;

    for qtype in [RR_A, RR_AAAA, RR_HTTPS] {
        let id = random_id()?;
        let query = build_query(id, host, qtype).map_err(ResolveError::Wire)?;
        let raw = match exchange_transport(transport, &query, timeout) {
            Ok(bytes) => bytes,
            Err(err) => {
                if qtype != RR_HTTPS {
                    last_err = Some(err);
                }
                continue;
            }
        };
        if let Err(err) = validate_response_shape(&raw, id, host, qtype) {
            if qtype != RR_HTTPS {
                last_err = Some(ResolveError::Wire(err));
            }
            continue;
        }
        match parse_response_full(&raw, id, host) {
            Ok(parsed) => {
                if qtype != RR_HTTPS {
                    saw_addr_success = true;
                }
                if parsed.min_ttl > 0 {
                    min_ttl = min_ttl.min(parsed.min_ttl);
                }
                combined.ipv4.extend(parsed.ipv4);
                combined.ipv6.extend(parsed.ipv6);
                combined.https.extend(parsed.https);
                combined.svcb.extend(parsed.svcb);
            }
            Err(DnsError::Rcode(rcode)) => {
                if qtype != RR_HTTPS {
                    last_err = Some(ResolveError::ServerFailure(rcode));
                }
            }
            Err(err) => {
                if qtype != RR_HTTPS {
                    last_err = Some(ResolveError::Wire(err));
                }
            }
        }
    }

    combined.https.sort_by_key(|r| r.priority);
    combined.svcb.sort_by_key(|r| r.priority);
    combined.min_ttl = if min_ttl == u32::MAX { 0 } else { min_ttl };
    let has_https_hints = combined
        .https
        .iter()
        .any(|r| r.is_usable_service_mode() && (!r.ipv4hint.is_empty() || !r.ipv6hint.is_empty()));
    if combined.ipv4.is_empty() && combined.ipv6.is_empty() && !has_https_hints {
        if let Some(err) = last_err {
            return Err(err);
        }
        if !saw_addr_success {
            return Err(ResolveError::NoAddresses);
        }
        return Err(ResolveError::NoAddresses);
    }
    Ok(combined)
}

/// Resolves `host` via `config.primary`, falling back to
/// `config.split_horizon_fallback` on `NXDOMAIN`, empty answers, or resolver
/// transport errors.
pub fn resolve_with_fallback(
    host: &str,
    config: &ResolverConfig,
) -> Result<DnsResponse, ResolveError> {
    match resolve_full(host, &config.primary, config.timeout) {
        Ok(resp) => Ok(resp),
        Err(primary_err) => {
            let should_fallback = matches!(
                primary_err,
                ResolveError::ServerFailure(3)
                    | ResolveError::NoAddresses
                    | ResolveError::Io(_)
                    | ResolveError::Tls(_)
                    | ResolveError::Http(_)
            );
            if should_fallback && let Some(fallback) = &config.split_horizon_fallback {
                return resolve_full(host, fallback, config.timeout);
            }
            Err(primary_err)
        }
    }
}

fn resolve_system(host: &str) -> Result<DnsResponse, ResolveError> {
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        let mut resp = DnsResponse::empty();
        resp.min_ttl = 60;
        match ip {
            IpAddr::V4(v4) => resp.ipv4.push(v4),
            IpAddr::V6(v6) => resp.ipv6.push(v6),
        }
        return Ok(resp);
    }
    let addrs = (bare, 0u16).to_socket_addrs().map_err(ResolveError::Io)?;
    let mut resp = DnsResponse::empty();
    for sa in addrs {
        match sa.ip() {
            IpAddr::V4(v4) => {
                if !resp.ipv4.contains(&v4) {
                    resp.ipv4.push(v4);
                }
            }
            IpAddr::V6(v6) => {
                if !resp.ipv6.contains(&v6) {
                    resp.ipv6.push(v6);
                }
            }
        }
    }
    if resp.ipv4.is_empty() && resp.ipv6.is_empty() {
        return Err(ResolveError::NoAddresses);
    }
    resp.min_ttl = 30;
    Ok(resp)
}

fn exchange_transport(
    transport: &ResolverTransport,
    query: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, ResolveError> {
    match transport {
        ResolverTransport::Plaintext(server) => udp_exchange(*server, query, timeout),
        ResolverTransport::DoT {
            server,
            server_name,
            tls_config,
        } => dot_exchange(*server, server_name, Arc::clone(tls_config), query, timeout),
        ResolverTransport::DoH {
            server,
            url,
            tls_config,
        } => doh_exchange(*server, url, Arc::clone(tls_config), query, timeout),
        ResolverTransport::System => Err(ResolveError::InvalidUrl(
            "system transport does not carry wire DNS queries".to_owned(),
        )),
    }
}

/// DNS-over-TLS exchange (RFC 7858): 2-octet length-prefixed wire DNS over TLS.
pub fn dot_exchange(
    server: SocketAddr,
    server_name: &str,
    tls_config: Arc<ClientConfig>,
    query: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, ResolveError> {
    let tcp = TcpStream::connect_timeout(&server, timeout).map_err(ResolveError::Io)?;
    tcp.set_read_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    tcp.set_write_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    let sni = tls::server_name(server_name).map_err(|e| ResolveError::Tls(e.to_string()))?;
    let mut cfg = (*tls_config).clone();
    cfg.alpn_protocols = vec![b"dot".to_vec()];
    let conn =
        ClientConnection::new(Arc::new(cfg), sni).map_err(|e| ResolveError::Tls(e.to_string()))?;
    let mut tls_stream = StreamOwned::new(conn, tcp);
    let len = u16::try_from(query.len()).map_err(|_| ResolveError::Wire(DnsError::TooLong))?;
    tls_stream
        .write_all(&len.to_be_bytes())
        .map_err(ResolveError::Io)?;
    tls_stream.write_all(query).map_err(ResolveError::Io)?;
    tls_stream.flush().map_err(ResolveError::Io)?;
    let mut len_buf = [0u8; 2];
    tls_stream
        .read_exact(&mut len_buf)
        .map_err(ResolveError::Io)?;
    let response_len = usize::from(u16::from_be_bytes(len_buf));
    if response_len == 0 || response_len > MAX_DNS_MESSAGE_BYTES {
        return Err(ResolveError::Wire(DnsError::Malformed));
    }
    let mut response = vec![0u8; response_len];
    tls_stream
        .read_exact(&mut response)
        .map_err(ResolveError::Io)?;
    Ok(response)
}

/// DNS-over-HTTPS exchange (RFC 8484 §4.1): `POST` with `application/dns-message`.
pub fn doh_exchange(
    server: SocketAddr,
    url_str: &str,
    tls_config: Arc<ClientConfig>,
    query: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, ResolveError> {
    let parsed = Url::parse(url_str).map_err(|e| ResolveError::InvalidUrl(e.to_string()))?;
    if parsed.scheme() != "https" {
        return Err(ResolveError::InvalidUrl(
            "DoH endpoint must use https:// scheme".to_owned(),
        ));
    }
    let host = parsed.hostname();
    if host.is_empty() {
        return Err(ResolveError::InvalidUrl(
            "DoH endpoint missing host".to_owned(),
        ));
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    let authority = if port == 443 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let target = {
        let p = parsed.serialize_path();
        if p.is_empty() { "/".to_owned() } else { p }
    };
    let (body, content_type) = doh_request_body(query);
    let mut headers = Headers::new();
    headers
        .set_str("host", &authority)
        .map_err(|e| ResolveError::Http(e.to_string()))?;
    headers
        .set_str("content-type", content_type)
        .map_err(|e| ResolveError::Http(e.to_string()))?;
    headers
        .set_str("accept", "application/dns-message")
        .map_err(|e| ResolveError::Http(e.to_string()))?;
    headers
        .set_str("content-length", &body.len().to_string())
        .map_err(|e| ResolveError::Http(e.to_string()))?;
    headers
        .set_str("connection", "close")
        .map_err(|e| ResolveError::Http(e.to_string()))?;
    let req = request_head("POST", &target, HttpVersion::Http11, headers)
        .map_err(|e| ResolveError::Http(e.to_string()))?;
    let wire_req = serialize_request_head(&req);

    let tcp = TcpStream::connect_timeout(&server, timeout).map_err(ResolveError::Io)?;
    tcp.set_read_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    tcp.set_write_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    let sni = tls::server_name(&host).map_err(|e| ResolveError::Tls(e.to_string()))?;
    let mut cfg = (*tls_config).clone();
    cfg.alpn_protocols = vec![crate::tls::ALPN_HTTP11.to_vec()];
    let conn =
        ClientConnection::new(Arc::new(cfg), sni).map_err(|e| ResolveError::Tls(e.to_string()))?;
    let mut tls_stream = StreamOwned::new(conn, tcp);
    tls_stream.write_all(&wire_req).map_err(ResolveError::Io)?;
    tls_stream.write_all(&body).map_err(ResolveError::Io)?;
    tls_stream.flush().map_err(ResolveError::Io)?;

    let mut reader = Http1Reader::new(tls_stream);
    let resp = read_response_from(&mut reader, "POST", MAX_DNS_MESSAGE_BYTES as u64)
        .map_err(|e| ResolveError::Http(e.to_string()))?;
    if resp.head.status != 200 {
        return Err(ResolveError::Http(format!(
            "DoH returned HTTP {}",
            resp.head.status
        )));
    }
    let ct = resp
        .head
        .headers
        .get("content-type")
        .and_then(crate::headers::HeaderValue::as_str)
        .unwrap_or_default();
    let essence = ct.split(';').next().unwrap_or_default().trim();
    if !essence.eq_ignore_ascii_case("application/dns-message") {
        return Err(ResolveError::Http(format!(
            "unexpected DoH content-type: {ct}"
        )));
    }
    if resp.body.is_empty() || resp.body.len() > MAX_DNS_MESSAGE_BYTES {
        return Err(ResolveError::Wire(DnsError::Malformed));
    }
    Ok(resp.body)
}

fn random_id() -> Result<u16, ResolveError> {
    // RFC 5452 §6: query IDs must be unpredictable — a deterministic hash of
    // the query (the original implementation) lets an off-path attacker race a
    // forged answer. aws-lc-rs is already the crate's cryptographic provider,
    // so the CSPRNG comes from there rather than a new dependency. Entropy
    // failure aborts the resolution: falling back to any fixed id would
    // reintroduce the predictability this function exists to eliminate.
    let mut bytes = [0u8; 2];
    aws_lc_rs::rand::fill(&mut bytes)
        .map_err(|_| ResolveError::Io(std::io::Error::other("CSPRNG unavailable")))?;
    Ok(u16::from_be_bytes(bytes))
}

/// Validates that a UDP response packet is consistent with the query: RFC 1035
/// §4.1.1 QR bit set, matching id, and the question section echoing the asked
/// name/type/class. Off-path or mismatched traffic must never reach the answer
/// parser even when the id collides.
fn validate_response_shape(
    message: &[u8],
    expected_id: u16,
    query_name: &str,
    query_type: u16,
) -> Result<(), DnsError> {
    if message.len() < 12 {
        return Err(DnsError::Malformed);
    }
    let id = u16::from_be_bytes([message[0], message[1]]);
    if id != expected_id {
        return Err(DnsError::Malformed);
    }
    let flags = u16::from_be_bytes([message[2], message[3]]);
    // QR bit (0x8000) must be SET in a response — a reflected query is not an answer.
    if flags & 0x8000 == 0 {
        return Err(DnsError::Malformed);
    }
    // Question echo: walk the first question and compare qtype/qclass/name wire
    // form. Name comparison is byte-exact on the wire encoding of the query —
    // servers echo the question verbatim.
    let qdcount = u16::from_be_bytes([message[4], message[5]]);
    if qdcount != 1 {
        return Err(DnsError::Malformed);
    }
    let mut expected_wire = Vec::new();
    encode_name(query_name, &mut expected_wire)?;
    let qend = 12usize
        .checked_add(expected_wire.len())
        .and_then(|v| v.checked_add(4))
        .ok_or(DnsError::Malformed)?;
    let question = message.get(12..qend).ok_or(DnsError::Malformed)?;
    if question.len() != expected_wire.len().saturating_add(4)
        || !question.starts_with(&expected_wire)
        || question.get(expected_wire.len()..expected_wire.len().saturating_add(2))
            != Some(&query_type.to_be_bytes())
        || question.get(expected_wire.len().saturating_add(2)..) != Some(&1u16.to_be_bytes())
    {
        return Err(DnsError::Malformed);
    }
    Ok(())
}

fn udp_exchange(
    server: SocketAddr,
    query: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, ResolveError> {
    let bind = if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind).map_err(ResolveError::Io)?;
    socket
        .set_read_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    socket
        .set_write_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    socket.send_to(query, server).map_err(ResolveError::Io)?;
    let mut buf = [0u8; 4096];
    // RFC 5452 §6: responses from any source other than the queried server are
    // dropped, not parsed — accepting the first packet from ANY address makes
    // blind injection trivially reliable.
    let deadline = Instant::now() + timeout;
    loop {
        let (len, from) = socket.recv_from(&mut buf).map_err(ResolveError::Io)?;
        if from != server {
            if Instant::now() >= deadline {
                return Err(ResolveError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no response from the queried server",
                )));
            }
            continue;
        }
        let response = buf[..len].to_vec();
        // RFC 1035 §4.2.1/§4.2.2: a truncated (TC) UDP answer must be retried
        // over TCP — the partial answer is not usable.
        if response.len() >= 4 {
            let flags = u16::from_be_bytes([response[2], response[3]]);
            if flags & 0x0200 != 0 {
                return tcp_exchange(server, query, timeout);
            }
        }
        return Ok(response);
    }
}

/// RFC 1035 §4.2.2 TCP fallback: two-octet length-prefixed wire format.
fn tcp_exchange(
    server: SocketAddr,
    query: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, ResolveError> {
    let mut stream = TcpStream::connect_timeout(&server, timeout).map_err(ResolveError::Io)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(ResolveError::Io)?;
    let len = u16::try_from(query.len()).map_err(|_| ResolveError::Wire(DnsError::TooLong))?;
    stream
        .write_all(&len.to_be_bytes())
        .map_err(ResolveError::Io)?;
    stream.write_all(query).map_err(ResolveError::Io)?;
    let mut len_buf = [0u8; 2];
    stream.read_exact(&mut len_buf).map_err(ResolveError::Io)?;
    let response_len = usize::from(u16::from_be_bytes(len_buf));
    if response_len > 65_535 || response_len == 0 {
        return Err(ResolveError::Wire(DnsError::Malformed));
    }
    let mut response = vec![0u8; response_len];
    stream.read_exact(&mut response).map_err(ResolveError::Io)?;
    Ok(response)
}

/// A parsed DNS response's address answers (legacy A/AAAA view).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsAnswers {
    /// A records.
    pub ipv4: Vec<Ipv4Addr>,
    /// AAAA records.
    pub ipv6: Vec<Ipv6Addr>,
    /// Response TTL minimum across answers (seconds).
    pub min_ttl: u32,
}

/// Parsed SVCB or HTTPS service binding record (RFC 9460 §2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvcbRecord {
    /// SvcPriority (`0` = AliasMode, `>= 1` = ServiceMode).
    pub priority: u16,
    /// TargetName normalized against owner name when wire value is `.`.
    pub target: String,
    /// Advertised ALPN protocol tokens (`alpn`, key 1).
    pub alpn: Vec<String>,
    /// Whether `no-default-alpn` (key 2) is set.
    pub no_default_alpn: bool,
    /// Optional port override (`port`, key 3).
    pub port: Option<u16>,
    /// IPv4 address hints (`ipv4hint`, key 4).
    pub ipv4hint: Vec<Ipv4Addr>,
    /// Encrypted ClientHello config list (`ech`, key 5).
    pub ech: Option<Vec<u8>>,
    /// IPv6 address hints (`ipv6hint`, key 6).
    pub ipv6hint: Vec<Ipv6Addr>,
    /// True when `mandatory` (key 0) names a parameter this client does not support.
    pub has_unknown_mandatory: bool,
}

impl SvcbRecord {
    /// Returns `true` when this record is a usable ServiceMode binding (RFC 9460 §2.4.2, §8).
    #[must_use]
    pub const fn is_usable_service_mode(&self) -> bool {
        self.priority != 0 && !self.has_unknown_mandatory
    }

    /// Returns `true` when this record advertises HTTP/3 (`h3`).
    #[must_use]
    pub fn supports_h3(&self) -> bool {
        self.alpn.iter().any(|p| p == "h3")
    }
}

/// Full parsed DNS response including A, AAAA, HTTPS, and SVCB records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsResponse {
    /// A records.
    pub ipv4: Vec<Ipv4Addr>,
    /// AAAA records.
    pub ipv6: Vec<Ipv6Addr>,
    /// HTTPS (type 65) records sorted by ascending priority.
    pub https: Vec<SvcbRecord>,
    /// SVCB (type 64) records sorted by ascending priority.
    pub svcb: Vec<SvcbRecord>,
    /// Minimum TTL across parsed records (seconds).
    pub min_ttl: u32,
    /// Header `RCODE` (0 = `NOERROR`).
    pub rcode: u8,
    /// Whether the `TC` (truncated) header bit was set.
    pub truncated: bool,
}

impl DnsResponse {
    /// Empty `NOERROR` response.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            ipv4: Vec::new(),
            ipv6: Vec::new(),
            https: Vec::new(),
            svcb: Vec::new(),
            min_ttl: 0,
            rcode: 0,
            truncated: false,
        }
    }

    /// Returns `true` if any usable ServiceMode HTTPS record advertises `h3`.
    #[must_use]
    pub fn prefers_h3(&self) -> bool {
        self.https
            .iter()
            .any(|r| r.is_usable_service_mode() && r.supports_h3())
    }
}

/// One ordered connection target produced by Happy Eyeballs v3 + RFC 9460 HTTPS selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionCandidate {
    /// Destination socket address (incorporating any HTTPS `port` override).
    pub addr: SocketAddr,
    /// `true` when selected from an HTTPS ServiceMode record advertising `h3`.
    pub prefer_h3: bool,
    /// ALPN protocols from the matching HTTPS record, if any.
    pub alpn: Vec<String>,
    /// ECHConfigList bytes from the matching HTTPS record, if any.
    pub ech: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    partition: StoragePartitionId,
    host: String,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    expires_at: Instant,
    response: Option<DnsResponse>,
}

/// Bounded, partition-isolated TTL DNS cache (positive + negative caching).
#[derive(Debug)]
pub struct DnsCache {
    entries: HashMap<CacheKey, CacheEntry>,
    order: std::collections::VecDeque<CacheKey>,
    max_entries: usize,
    negative_ttl: Duration,
}

impl Default for DnsCache {
    fn default() -> Self {
        Self::new(MAX_CACHE_ENTRIES, DEFAULT_NEGATIVE_TTL)
    }
}

impl DnsCache {
    /// Creates a cache bounded to `max_entries`.
    #[must_use]
    pub fn new(max_entries: usize, negative_ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            order: std::collections::VecDeque::new(),
            max_entries: max_entries.max(1),
            negative_ttl,
        }
    }

    /// Looks up a cached entry for `(partition, host)` at `now`.
    /// Returns `Some(Ok(response))` on positive hit, `Some(Err(()))` on negative
    /// `NXDOMAIN` hit, or `None` on miss/expiry.
    pub fn get(
        &mut self,
        partition: StoragePartitionId,
        host: &str,
        now: Instant,
    ) -> Option<Result<DnsResponse, ()>> {
        let key = CacheKey {
            partition,
            host: host.to_ascii_lowercase(),
        };
        if let Some(entry) = self.entries.get(&key) {
            if now < entry.expires_at {
                return Some(match &entry.response {
                    Some(resp) => Ok(resp.clone()),
                    None => Err(()),
                });
            }
            self.entries.remove(&key);
            self.order.retain(|k| k != &key);
        }
        None
    }

    /// Inserts a positive DNS response honoring its clamped `min_ttl`.
    /// Zero-TTL responses are not cached.
    pub fn insert(
        &mut self,
        partition: StoragePartitionId,
        host: &str,
        response: DnsResponse,
        now: Instant,
    ) {
        if response.min_ttl == 0 {
            return;
        }
        let secs = u64::from(response.min_ttl).clamp(MIN_POSITIVE_TTL_SECS, MAX_POSITIVE_TTL_SECS);
        let entry = CacheEntry {
            expires_at: now + Duration::from_secs(secs),
            response: Some(response),
        };
        self.insert_entry(partition, host, entry, now);
    }

    /// Inserts a negative `NXDOMAIN` cache entry capped at `negative_ttl`.
    pub fn insert_negative(&mut self, partition: StoragePartitionId, host: &str, now: Instant) {
        if self.negative_ttl.is_zero() {
            return;
        }
        let entry = CacheEntry {
            expires_at: now + self.negative_ttl,
            response: None,
        };
        self.insert_entry(partition, host, entry, now);
    }

    fn insert_entry(
        &mut self,
        partition: StoragePartitionId,
        host: &str,
        entry: CacheEntry,
        now: Instant,
    ) {
        let key = CacheKey {
            partition,
            host: host.to_ascii_lowercase(),
        };
        if self.entries.contains_key(&key) {
            self.order.retain(|k| k != &key);
        } else if self.entries.len() >= self.max_entries {
            self.evict_expired(now);
            while self.entries.len() >= self.max_entries {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                } else {
                    break;
                }
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, entry);
    }

    fn evict_expired(&mut self, now: Instant) {
        self.entries.retain(|_, entry| now < entry.expires_at);
        self.order.retain(|k| self.entries.contains_key(k));
    }

    /// Current cached entry count.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache has zero entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drops all cached entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

/// Builds a wireformat query for A and/or AAAA. One query per call per RFC 1035 §4.1.
///
/// # Errors
/// Returns [`DnsError::TooLong`] for over-limit names.
pub fn build_query(id: u16, name: &str, query_type: u16) -> Result<Vec<u8>, DnsError> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1 standard query
    out.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // AN/NS/AR counts
    encode_name(name, &mut out)?;
    out.extend_from_slice(&query_type.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // IN class
    Ok(out)
}

fn encode_name(name: &str, out: &mut Vec<u8>) -> Result<(), DnsError> {
    // RFC 1035 §2.3.1 / §3.1: reject empty names and empty labels ("a..b",
    // leading ".", or multiple trailing "..") so we never emit a premature
    // 0x00 root terminator mid-name.
    if name.is_empty() {
        return Err(DnsError::Malformed);
    }
    if name == "." {
        out.push(0);
        return Ok(());
    }
    let trimmed = name.strip_suffix('.').unwrap_or(name);
    if trimmed.is_empty() {
        return Err(DnsError::Malformed);
    }
    let mut wire_len = 1usize; // terminating root label
    for label in trimmed.split('.') {
        if label.is_empty() {
            return Err(DnsError::Malformed);
        }
        if label.len() > 63 {
            return Err(DnsError::TooLong);
        }
        wire_len = wire_len.saturating_add(1 + label.len());
        if wire_len > 255 {
            return Err(DnsError::TooLong);
        }
        out.push(u8::try_from(label.len()).map_err(|_| DnsError::TooLong)?);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    if out.len() > 512 {
        return Err(DnsError::TooLong);
    }
    Ok(())
}

/// Parses a response message, extracting A/AAAA answers with compression support.
/// Spec: RFC 1035 §4.1.4 (compression) — pointer loops are rejected.
///
/// # Errors
/// Returns malformed/compression errors or nonzero RCODE failures.
pub fn parse_response(message: &[u8], expected_id: u16) -> Result<DnsAnswers, DnsError> {
    let full = parse_response_full(message, expected_id, ".")?;
    Ok(DnsAnswers {
        ipv4: full.ipv4,
        ipv6: full.ipv6,
        min_ttl: full.min_ttl,
    })
}

/// Parses a full DNS response extracting `A`, `AAAA`, `HTTPS` (65), and `SVCB`
/// (64) records. Spec: RFC 1035 §4.1.4 and RFC 9460 §2.2.
///
/// # Errors
/// Returns malformed/compression errors or nonzero RCODE failures.
pub fn parse_response_full(
    message: &[u8],
    expected_id: u16,
    owner: &str,
) -> Result<DnsResponse, DnsError> {
    if message.len() < 12 {
        return Err(DnsError::Malformed);
    }
    let id = u16::from_be_bytes([message[0], message[1]]);
    if id != expected_id {
        return Err(DnsError::Malformed);
    }
    let flags = u16::from_be_bytes([message[2], message[3]]);
    // RFC 1035 §4.1.1: QR must be set — a message without it is a QUERY, and
    // parsing reflected queries as answers is a cache-poisoning primitive.
    if flags & 0x8000 == 0 {
        return Err(DnsError::Malformed);
    }
    let truncated = flags & 0x0200 != 0;
    let rcode = u8::try_from(flags & 0x0F).unwrap_or(0);
    if rcode != 0 {
        return Err(DnsError::Rcode(rcode));
    }
    let qdcount = usize::from(u16::from_be_bytes([message[4], message[5]]));
    let ancount = usize::from(u16::from_be_bytes([message[6], message[7]]));
    let mut pos = 12usize;
    for _ in 0..qdcount {
        pos = skip_name(message, pos)?;
        pos = pos.checked_add(4).ok_or(DnsError::Malformed)?;
        if pos > message.len() {
            return Err(DnsError::Malformed);
        }
    }
    let mut resp = DnsResponse {
        ipv4: Vec::new(),
        ipv6: Vec::new(),
        https: Vec::new(),
        svcb: Vec::new(),
        min_ttl: u32::MAX,
        rcode,
        truncated,
    };
    for _ in 0..ancount {
        pos = skip_name(message, pos)?;
        let end = pos.checked_add(10).ok_or(DnsError::Malformed)?;
        if end > message.len() {
            return Err(DnsError::Malformed);
        }
        let rtype = u16::from_be_bytes([message[pos], message[pos + 1]]);
        let ttl = u32::from_be_bytes([
            message[pos + 4],
            message[pos + 5],
            message[pos + 6],
            message[pos + 7],
        ]);
        let rdlen = usize::from(u16::from_be_bytes([message[pos + 8], message[pos + 9]]));
        pos = end;
        let rend = pos.checked_add(rdlen).ok_or(DnsError::Malformed)?;
        let rdata = message.get(pos..rend).ok_or(DnsError::Malformed)?;
        resp.min_ttl = resp.min_ttl.min(ttl);
        match (rtype, rdlen) {
            (RR_A, 4) => resp
                .ipv4
                .push(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])),
            (RR_AAAA, 16) => {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(rdata.get(..16).ok_or(DnsError::Malformed)?);
                resp.ipv6.push(Ipv6Addr::from(octets));
            }
            (RR_HTTPS, _) => resp.https.push(parse_svcb_rdata(rdata, owner)?),
            (RR_SVCB, _) => resp.svcb.push(parse_svcb_rdata(rdata, owner)?),
            _ => {}
        }
        pos = rend;
    }
    resp.https.sort_by_key(|r| r.priority);
    resp.svcb.sort_by_key(|r| r.priority);
    if resp.min_ttl == u32::MAX {
        resp.min_ttl = 0;
    }
    Ok(resp)
}

/// Parses SVCB/HTTPS RDATA per RFC 9460 §2.2.
///
/// TargetName inside SVCB/HTTPS RDATA MUST NOT use compression pointers, and
/// SvcParamKeys MUST appear in strictly ascending numeric order.
pub fn parse_svcb_rdata(rdata: &[u8], owner: &str) -> Result<SvcbRecord, DnsError> {
    if rdata.len() < 3 {
        return Err(DnsError::Malformed);
    }
    let priority = u16::from_be_bytes([rdata[0], rdata[1]]);
    let (raw_target, mut pos) = decode_uncompressed_name(rdata, 2)?;
    let target = if raw_target == "." {
        owner.strip_suffix('.').unwrap_or(owner).to_owned()
    } else {
        raw_target
    };
    let mut record = SvcbRecord {
        priority,
        target,
        alpn: Vec::new(),
        no_default_alpn: false,
        port: None,
        ipv4hint: Vec::new(),
        ech: None,
        ipv6hint: Vec::new(),
        has_unknown_mandatory: false,
    };
    let mut prev_key: Option<u16> = None;
    let mut mandatory_keys = Vec::new();
    let mut seen_keys = Vec::new();
    while pos < rdata.len() {
        let hdr_end = pos.checked_add(4).ok_or(DnsError::Malformed)?;
        if hdr_end > rdata.len() {
            return Err(DnsError::Malformed);
        }
        let key = u16::from_be_bytes([rdata[pos], rdata[pos + 1]]);
        let vlen = usize::from(u16::from_be_bytes([rdata[pos + 2], rdata[pos + 3]]));
        if let Some(prev) = prev_key
            && key <= prev
        {
            // RFC 9460 §2.2: keys must be strictly increasing (no duplicates/reordering).
            return Err(DnsError::Malformed);
        }
        prev_key = Some(key);
        seen_keys.push(key);
        let val_end = hdr_end.checked_add(vlen).ok_or(DnsError::Malformed)?;
        let val = rdata.get(hdr_end..val_end).ok_or(DnsError::Malformed)?;
        parse_svcb_param(&mut record, key, val, &mut mandatory_keys)?;
        pos = val_end;
    }
    for req in mandatory_keys {
        let supported = matches!(
            req,
            SVCB_KEY_ALPN
                | SVCB_KEY_NO_DEFAULT_ALPN
                | SVCB_KEY_PORT
                | SVCB_KEY_IPV4HINT
                | SVCB_KEY_ECH
                | SVCB_KEY_IPV6HINT
        );
        if !supported || !seen_keys.contains(&req) {
            record.has_unknown_mandatory = true;
        }
    }
    Ok(record)
}

fn parse_svcb_param(
    record: &mut SvcbRecord,
    key: u16,
    val: &[u8],
    mandatory_keys: &mut Vec<u16>,
) -> Result<(), DnsError> {
    match key {
        SVCB_KEY_MANDATORY => {
            if val.is_empty() || !val.len().is_multiple_of(2) {
                return Err(DnsError::Malformed);
            }
            for chunk in val.as_chunks::<2>().0 {
                let req = u16::from_be_bytes(*chunk);
                if req == SVCB_KEY_MANDATORY {
                    return Err(DnsError::Malformed);
                }
                mandatory_keys.push(req);
            }
        }
        SVCB_KEY_ALPN => {
            if val.is_empty() {
                return Err(DnsError::Malformed);
            }
            let mut i = 0usize;
            while i < val.len() {
                let len = usize::from(val[i]);
                i += 1;
                if len == 0 {
                    return Err(DnsError::Malformed);
                }
                let end = i.checked_add(len).ok_or(DnsError::Malformed)?;
                let proto = val.get(i..end).ok_or(DnsError::Malformed)?;
                let s = std::str::from_utf8(proto).map_err(|_| DnsError::Malformed)?;
                record.alpn.push(s.to_owned());
                i = end;
            }
        }
        SVCB_KEY_NO_DEFAULT_ALPN => {
            if !val.is_empty() {
                return Err(DnsError::Malformed);
            }
            record.no_default_alpn = true;
        }
        SVCB_KEY_PORT => {
            if val.len() != 2 {
                return Err(DnsError::Malformed);
            }
            record.port = Some(u16::from_be_bytes([val[0], val[1]]));
        }
        SVCB_KEY_IPV4HINT => {
            if val.is_empty() || !val.len().is_multiple_of(4) {
                return Err(DnsError::Malformed);
            }
            for chunk in val.as_chunks::<4>().0 {
                record
                    .ipv4hint
                    .push(Ipv4Addr::new(chunk[0], chunk[1], chunk[2], chunk[3]));
            }
        }
        SVCB_KEY_ECH => {
            if val.is_empty() {
                return Err(DnsError::Malformed);
            }
            record.ech = Some(val.to_vec());
        }
        SVCB_KEY_IPV6HINT => {
            if val.is_empty() || !val.len().is_multiple_of(16) {
                return Err(DnsError::Malformed);
            }
            for chunk in val.as_chunks::<16>().0 {
                record.ipv6hint.push(Ipv6Addr::from(*chunk));
            }
        }
        _ => {}
    }
    Ok(())
}

fn decode_uncompressed_name(buf: &[u8], mut pos: usize) -> Result<(String, usize), DnsError> {
    let mut labels = Vec::new();
    let mut wire_len = 0usize;
    loop {
        let len = buf.get(pos).copied().ok_or(DnsError::Malformed)?;
        pos += 1;
        wire_len = wire_len.saturating_add(1);
        if len == 0 {
            return if labels.is_empty() {
                Ok((".".to_owned(), pos))
            } else {
                Ok((labels.join("."), pos))
            };
        }
        if len & 0xC0 != 0 || len > 63 {
            return Err(DnsError::Malformed);
        }
        let end = pos
            .checked_add(usize::from(len))
            .ok_or(DnsError::Malformed)?;
        wire_len = wire_len.saturating_add(usize::from(len));
        if wire_len > 255 {
            return Err(DnsError::TooLong);
        }
        let slice = buf.get(pos..end).ok_or(DnsError::Malformed)?;
        let label = std::str::from_utf8(slice).map_err(|_| DnsError::Malformed)?;
        labels.push(label.to_owned());
        pos = end;
    }
}

/// Decodes a wire-format DNS name with compression-pointer cycle and depth guards.
/// Spec: RFC 1035 §4.1.4.
pub fn decode_name(message: &[u8], pos: usize) -> Result<(String, usize), DnsError> {
    let mut labels = Vec::new();
    let mut seen = Vec::new();
    let mut cursor = pos;
    let mut end_offset = None;
    let mut jumps = 0usize;
    let mut wire_len = 0usize;
    loop {
        if seen.contains(&cursor) {
            return Err(DnsError::CompressionLoop);
        }
        seen.push(cursor);
        let len = message.get(cursor).copied().ok_or(DnsError::Malformed)?;
        if len == 0 {
            let next = end_offset.unwrap_or(cursor + 1);
            return if labels.is_empty() {
                Ok((".".to_owned(), next))
            } else {
                Ok((labels.join("."), next))
            };
        }
        if len & 0xC0 == 0xC0 {
            jumps += 1;
            if jumps > MAX_COMPRESSION_JUMPS {
                return Err(DnsError::CompressionLoop);
            }
            let second = message
                .get(cursor + 1)
                .copied()
                .ok_or(DnsError::Malformed)?;
            let target = (usize::from(len & 0x3F) << 8) | usize::from(second);
            if target >= message.len() {
                return Err(DnsError::Malformed);
            }
            if end_offset.is_none() {
                end_offset = Some(cursor + 2);
            }
            cursor = target;
            continue;
        }
        if len & 0xC0 != 0 || len > 63 {
            return Err(DnsError::Malformed);
        }
        let start = cursor + 1;
        let end = start
            .checked_add(usize::from(len))
            .ok_or(DnsError::Malformed)?;
        wire_len = wire_len.saturating_add(1 + usize::from(len));
        if wire_len > 255 {
            return Err(DnsError::TooLong);
        }
        let slice = message.get(start..end).ok_or(DnsError::Malformed)?;
        let label = std::str::from_utf8(slice).map_err(|_| DnsError::Malformed)?;
        labels.push(label.to_owned());
        cursor = end;
    }
}

fn skip_name(message: &[u8], pos: usize) -> Result<usize, DnsError> {
    // RFC 1035 §4.1.4: a compression pointer must refer to a prior name and
    // must not loop. Tracking label offsets rejects cycles without also
    // rejecting a long non-cyclic chain.
    let mut seen = Vec::new();
    skip_name_at(message, pos, &mut seen)
}

fn skip_name_at(message: &[u8], mut pos: usize, seen: &mut Vec<usize>) -> Result<usize, DnsError> {
    loop {
        if seen.contains(&pos) {
            return Err(DnsError::CompressionLoop);
        }
        seen.push(pos);
        let len = message.get(pos).copied().ok_or(DnsError::Malformed)?;
        if len == 0 {
            return Ok(pos + 1);
        }
        if len & 0xC0 == 0xC0 {
            // Pointer occupies two bytes; the name continues at the target.
            let second = message.get(pos + 1).copied().ok_or(DnsError::Malformed)?;
            let target = usize::from(len & 0x3F) << 8 | usize::from(second);
            if target >= message.len() {
                return Err(DnsError::Malformed);
            }
            skip_name_at(message, target, seen)?;
            return Ok(pos + 2);
        }
        if len & 0xC0 != 0 {
            return Err(DnsError::Malformed);
        }
        pos = pos
            .checked_add(usize::from(len) + 1)
            .ok_or(DnsError::Malformed)?;
        if pos >= message.len() {
            return Err(DnsError::Malformed);
        }
    }
}

/// Happy Eyeballs v2 address ordering. Spec: RFC 8305 §4 — interleave IPv6/IPv4
/// with IPv6 preferred first, preserving input order within families.
#[must_use]
pub fn happy_eyeballs_order(addresses: &[IpAddr]) -> Vec<IpAddr> {
    let v6: Vec<IpAddr> = addresses.iter().copied().filter(IpAddr::is_ipv6).collect();
    let v4: Vec<IpAddr> = addresses.iter().copied().filter(IpAddr::is_ipv4).collect();
    let mut out = Vec::with_capacity(addresses.len());
    let mut i6 = v6.iter();
    let mut i4 = v4.iter();
    loop {
        let mut progressed = false;
        if let Some(a) = i6.next() {
            out.push(*a);
            progressed = true;
        }
        if let Some(a) = i4.next() {
            out.push(*a);
            progressed = true;
        }
        if !progressed {
            break;
        }
    }
    out
}

/// Happy Eyeballs v3 candidate ordering with RFC 9460 HTTPS/SVCB preference.
///
/// For `https` origins, usable ServiceMode `HTTPS` records advertising `h3`
/// produce `prefer_h3 = true` candidates first (using any `port` override and
/// carrying `ech`), interleaved IPv6/IPv4 per RFC 8305 §4 / Happy Eyeballs v3.
/// Remaining resolved `AAAA`/`A` addresses follow as standard TCP/TLS fallback
/// candidates.
#[must_use]
pub fn happy_eyeballs_v3_candidates(
    response: &DnsResponse,
    default_port: u16,
    scheme: &str,
) -> Vec<ConnectionCandidate> {
    let mut out = Vec::new();
    let push_unique = |list: &mut Vec<ConnectionCandidate>, cand: ConnectionCandidate| {
        if !list
            .iter()
            .any(|existing| existing.addr == cand.addr && existing.prefer_h3 == cand.prefer_h3)
        {
            list.push(cand);
        }
    };

    let resolved_ips: Vec<IpAddr> = {
        let mut all = Vec::with_capacity(response.ipv4.len() + response.ipv6.len());
        all.extend(response.ipv6.iter().copied().map(IpAddr::V6));
        all.extend(response.ipv4.iter().copied().map(IpAddr::V4));
        happy_eyeballs_order(&all)
    };

    if scheme.eq_ignore_ascii_case("https") {
        for rec in &response.https {
            if !rec.is_usable_service_mode() {
                continue;
            }
            let prefer_h3 = rec.supports_h3();
            let port = rec.port.unwrap_or(default_port);
            let mut rec_ips = Vec::with_capacity(rec.ipv6hint.len() + rec.ipv4hint.len());
            rec_ips.extend(rec.ipv6hint.iter().copied().map(IpAddr::V6));
            rec_ips.extend(rec.ipv4hint.iter().copied().map(IpAddr::V4));
            let ordered_ips = if resolved_ips.is_empty() {
                happy_eyeballs_order(&rec_ips)
            } else {
                let mut merged = resolved_ips.clone();
                for ip in rec_ips {
                    if !merged.contains(&ip) {
                        merged.push(ip);
                    }
                }
                happy_eyeballs_order(&merged)
            };
            for ip in ordered_ips {
                push_unique(
                    &mut out,
                    ConnectionCandidate {
                        addr: SocketAddr::new(ip, port),
                        prefer_h3,
                        alpn: rec.alpn.clone(),
                        ech: rec.ech.clone(),
                    },
                );
            }
        }
    }

    for ip in resolved_ips {
        push_unique(
            &mut out,
            ConnectionCandidate {
                addr: SocketAddr::new(ip, default_port),
                prefer_h3: false,
                alpn: Vec::new(),
                ech: None,
            },
        );
    }
    out
}

/// Builds a DoH wireformat POST body and content type.
/// Spec: RFC 8484 §4.1 — `application/dns-message`.
#[must_use]
pub fn doh_request_body(query: &[u8]) -> (Vec<u8>, &'static str) {
    (query.to_vec(), "application/dns-message")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_response_round_trip() -> Result<(), DnsError> {
        let query = build_query(0x1234, "example.com", 1)?;
        assert_eq!(query.first(), Some(&0x12));
        // Construct a minimal response: header + question echo + one A answer.
        let mut response = query.clone();
        response[2] = 0x81;
        response[3] = 0x80; // standard response, no error
        response[7] = 0x01; // ANCOUNT=1
        response.extend_from_slice(&[0xC0, 0x0C]); // compressed name -> question
        response.extend_from_slice(&1u16.to_be_bytes()); // type A
        response.extend_from_slice(&1u16.to_be_bytes()); // class IN
        response.extend_from_slice(&300u32.to_be_bytes()); // TTL
        response.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH
        response.extend_from_slice(&[93, 184, 216, 34]);
        let answers = parse_response(&response, 0x1234)?;
        assert_eq!(answers.ipv4, vec![Ipv4Addr::new(93, 184, 216, 34)]);
        assert_eq!(answers.min_ttl, 300);
        Ok(())
    }

    #[test]
    fn rejects_rcode_and_bad_id() -> Result<(), DnsError> {
        let mut response = build_query(1, "x.example", 1)?;
        // A real NXDOMAIN response has QR set — 0x8083 = QR | rcode 3.
        response[2] = 0x80;
        response[3] = 0x83;
        assert_eq!(parse_response(&response, 1), Err(DnsError::Rcode(3)));
        assert_eq!(parse_response(&response, 2), Err(DnsError::Malformed));
        Ok(())
    }

    #[test]
    fn happy_eyeballs_interleaves() {
        let addrs = vec![
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2)),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        ];
        let ordered = happy_eyeballs_order(&addrs);
        assert!(ordered.first().is_some_and(IpAddr::is_ipv6));
        assert_eq!(ordered.len(), 4);
        assert!(ordered.get(1).is_some_and(IpAddr::is_ipv4));
    }

    #[test]
    fn response_without_qr_bit_is_rejected() {
        // RFC 1035 §4.1.1 regression: a reflected query (QR clear) must never
        // parse as an answer — the codec itself guarantees this, not just the
        // resolution path.
        let mut query = build_query(0x1234, "example.com", 1).unwrap_or_default();
        assert_ne!(query.len(), 0);
        // Zero the flags entirely: QR clear, no bits — this is what a query
        // looks like coming back off-path.
        query[2] = 0;
        query[3] = 0;
        assert!(parse_response(&query, 0x1234).is_err());
    }

    #[test]
    fn question_echo_mismatch_is_rejected() {
        // RFC 5452-adjacent regression: even a matching id must not suffice when
        // the question section echoes a different name or type.
        let query = build_query(0x1234, "example.com", 1).unwrap_or_default();
        let mut response = query.clone();
        response[2] = 0x81;
        response[3] = 0x80; // QR+RD+RA, rcode 0
        assert!(validate_response_shape(&response, 0x1234, "example.com", 1).is_ok());
        // Different question name than asked.
        assert!(validate_response_shape(&response, 0x1234, "other.com", 1).is_err());
        // Different question type than asked.
        assert!(validate_response_shape(&response, 0x1234, "example.com", 28).is_err());
        // Wrong id.
        assert!(validate_response_shape(&response, 0x9999, "example.com", 1).is_err());
    }

    #[test]
    fn query_ids_are_unpredictable() {
        // RFC 5452 §6 regression: ids must not be a deterministic function of
        // the query. Two consecutive draws differing is the minimal smoke test —
        // the deterministic hash implementation ALWAYS produced equality here.
        let first = random_id().unwrap_or(0);
        let mut same_count = 0;
        for _ in 0..100 {
            if random_id().unwrap_or(0) == first {
                same_count += 1;
            }
        }
        assert!(same_count < 100, "deterministic id generator detected");
    }

    #[test]
    fn build_query_rejects_empty_labels() {
        // RFC 1035 §3.1: empty labels would emit 0x00 root terminator mid-name.
        assert_eq!(build_query(0x1234, "", 1), Err(DnsError::Malformed));
        assert_eq!(
            build_query(0x1234, "evil.com..good.com", 1),
            Err(DnsError::Malformed)
        );
        assert_eq!(
            build_query(0x1234, ".example.com", 1),
            Err(DnsError::Malformed)
        );
        assert_eq!(
            build_query(0x1234, "example.com..", 1),
            Err(DnsError::Malformed)
        );
        // Valid FQDN with single trailing dot and root "." remain accepted.
        assert!(build_query(0x1234, "example.com.", 1).is_ok());
        assert!(build_query(0x1234, ".", 1).is_ok());
    }

    #[test]
    fn compression_pointer_loops_are_rejected() {
        // RFC 1035 §4.1.4: a pointer to its own offset, and a two-pointer cycle.
        let mut self_ptr = vec![0u8; 12];
        self_ptr[0] = 0x12;
        self_ptr[1] = 0x34;
        self_ptr[2] = 0x80;
        self_ptr[5] = 1;
        self_ptr.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        assert_eq!(
            parse_response(&self_ptr, 0x1234),
            Err(DnsError::CompressionLoop)
        );

        let mut cycle = vec![0u8; 12];
        cycle[0] = 0x12;
        cycle[1] = 0x34;
        cycle[2] = 0x80;
        cycle[5] = 1;
        // Offset 12 points at 14; offset 14 points at 12.
        cycle.extend_from_slice(&[0xC0, 0x0E, 0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        assert_eq!(
            parse_response(&cycle, 0x1234),
            Err(DnsError::CompressionLoop)
        );
    }

    fn build_a_response(query: &[u8], ip: Ipv4Addr, ttl: u32) -> Vec<u8> {
        let mut resp = query.to_vec();
        resp[2] = 0x81;
        resp[3] = 0x80;
        resp[6] = 0x00;
        resp[7] = 0x01;
        resp.extend_from_slice(&[0xC0, 0x0C]);
        resp.extend_from_slice(&RR_A.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes());
        resp.extend_from_slice(&ttl.to_be_bytes());
        resp.extend_from_slice(&4u16.to_be_bytes());
        resp.extend_from_slice(&ip.octets());
        resp
    }

    fn build_nxdomain_response(query: &[u8]) -> Vec<u8> {
        let mut resp = query.to_vec();
        resp[2] = 0x81;
        resp[3] = 0x83;
        resp
    }

    fn push_svcb_param(out: &mut Vec<u8>, key: u16, val: &[u8]) {
        out.extend_from_slice(&key.to_be_bytes());
        let len = u16::try_from(val.len()).unwrap_or(0);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(val);
    }

    #[test]
    fn svcb_https_parses_alpn_port_hints_and_ech_and_normalizes_dot() -> Result<(), DnsError> {
        let mut rdata = Vec::new();
        rdata.extend_from_slice(&1u16.to_be_bytes()); // priority = 1 (ServiceMode)
        rdata.push(0); // TargetName "." -> owner
        push_svcb_param(&mut rdata, SVCB_KEY_ALPN, &[2, b'h', b'3', 2, b'h', b'2']);
        push_svcb_param(&mut rdata, SVCB_KEY_PORT, &8443u16.to_be_bytes());
        push_svcb_param(&mut rdata, SVCB_KEY_IPV4HINT, &[192, 0, 2, 10]);
        push_svcb_param(&mut rdata, SVCB_KEY_ECH, &[0xFE, 0x0D, 0x00, 0x01]);
        let v6 = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 42);
        push_svcb_param(&mut rdata, SVCB_KEY_IPV6HINT, &v6.octets());

        let query = build_query(0x4242, "example.test", RR_HTTPS)?;
        let mut msg = query;
        msg[2] = 0x81;
        msg[3] = 0x80;
        msg[7] = 1;
        msg.extend_from_slice(&[0xC0, 0x0C]);
        msg.extend_from_slice(&RR_HTTPS.to_be_bytes());
        msg.extend_from_slice(&1u16.to_be_bytes());
        msg.extend_from_slice(&120u32.to_be_bytes());
        msg.extend_from_slice(&u16::try_from(rdata.len()).unwrap_or(0).to_be_bytes());
        msg.extend_from_slice(&rdata);

        let parsed = parse_response_full(&msg, 0x4242, "example.test")?;
        assert!(parsed.prefers_h3());
        assert_eq!(parsed.https.len(), 1);
        let rec = &parsed.https[0];
        assert_eq!(rec.target, "example.test");
        assert_eq!(rec.alpn, vec!["h3".to_owned(), "h2".to_owned()]);
        assert_eq!(rec.port, Some(8443));
        assert_eq!(rec.ipv4hint, vec![Ipv4Addr::new(192, 0, 2, 10)]);
        assert_eq!(rec.ipv6hint, vec![v6]);
        assert_eq!(rec.ech, Some(vec![0xFE, 0x0D, 0x00, 0x01]));
        assert!(!rec.has_unknown_mandatory);
        let cands = happy_eyeballs_v3_candidates(&parsed, 443, "https");
        assert!(cands[0].prefer_h3 && cands[0].addr == SocketAddr::new(IpAddr::V6(v6), 8443));
        Ok(())
    }

    #[test]
    fn svcb_rejects_out_of_order_duplicate_keys_and_compressed_target() {
        // Duplicate/out-of-order key: port(3) before alpn(1).
        let mut bad_order = vec![0, 1, 0];
        push_svcb_param(&mut bad_order, SVCB_KEY_PORT, &443u16.to_be_bytes());
        push_svcb_param(&mut bad_order, SVCB_KEY_ALPN, &[2, b'h', b'3']);
        assert_eq!(
            parse_svcb_rdata(&bad_order, "a.test"),
            Err(DnsError::Malformed)
        );

        // Compressed target name (0xC0 0x0C) violates RFC 9460 §2.2.
        let compressed = [0, 1, 0xC0, 0x0C];
        assert_eq!(
            parse_svcb_rdata(&compressed, "a.test"),
            Err(DnsError::Malformed)
        );
    }

    #[test]
    fn svcb_marks_unknown_mandatory_param_unusable() -> Result<(), DnsError> {
        let mut rdata = vec![0, 1, 0];
        push_svcb_param(&mut rdata, SVCB_KEY_MANDATORY, &99u16.to_be_bytes());
        push_svcb_param(&mut rdata, SVCB_KEY_ALPN, &[2, b'h', b'3']);
        push_svcb_param(&mut rdata, 99, &[1, 2, 3]);
        let rec = parse_svcb_rdata(&rdata, "example.test")?;
        assert!(rec.has_unknown_mandatory);
        assert!(!rec.is_usable_service_mode());
        Ok(())
    }

    #[test]
    fn dns_cache_isolates_partitions_expires_ttl_and_caches_nxdomain() {
        let p1 = StoragePartitionId::new(1);
        let p2 = StoragePartitionId::new(2);
        let now = Instant::now();
        let mut cache = DnsCache::new(2, Duration::from_secs(30));

        let mut resp = DnsResponse::empty();
        resp.ipv4.push(Ipv4Addr::new(10, 0, 0, 1));
        resp.min_ttl = 10;
        cache.insert(p1, "Example.Test", resp, now);

        assert!(cache.get(p1, "example.test", now).is_some());
        assert!(cache.get(p2, "example.test", now).is_none());
        assert!(
            cache
                .get(p1, "example.test", now + Duration::from_secs(11))
                .is_none()
        );

        cache.insert_negative(p1, "missing.test", now);
        assert_eq!(cache.get(p1, "missing.test", now), Some(Err(())));
        assert!(
            cache
                .get(p1, "missing.test", now + Duration::from_secs(31))
                .is_none()
        );
    }

    #[test]
    fn dot_exchange_round_trips_over_real_loopback_tls() -> Result<(), Box<dyn std::error::Error>> {
        let server_cfg =
            crate::tls_loopback_tests::test_server_config(&[b"dot"]).map_err(|e| e.to_string())?;
        let client_cfg = crate::tls_loopback_tests::test_client_config();
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;

        let srv = std::thread::spawn(move || -> std::io::Result<()> {
            let (tcp, _) = listener.accept()?;
            let conn = rustls::ServerConnection::new(server_cfg)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            let mut tls = rustls::StreamOwned::new(conn, tcp);
            let mut len_buf = [0u8; 2];
            tls.read_exact(&mut len_buf)?;
            let mut q = vec![0u8; usize::from(u16::from_be_bytes(len_buf))];
            tls.read_exact(&mut q)?;
            let resp = build_a_response(&q, Ipv4Addr::new(127, 0, 0, 9), 60);
            let rlen = u16::try_from(resp.len()).unwrap_or(0);
            tls.write_all(&rlen.to_be_bytes())?;
            tls.write_all(&resp)?;
            tls.flush()
        });

        let query = build_query(0x55AA, "dot.example", RR_A)?;
        let raw = dot_exchange(
            addr,
            "localhost",
            client_cfg,
            &query,
            Duration::from_secs(3),
        )?;
        validate_response_shape(&raw, 0x55AA, "dot.example", RR_A)?;
        let parsed = parse_response_full(&raw, 0x55AA, "dot.example")?;
        assert_eq!(parsed.ipv4, vec![Ipv4Addr::new(127, 0, 0, 9)]);
        srv.join().map_err(|_| "DoT server panicked")??;
        Ok(())
    }

    #[test]
    fn doh_exchange_round_trips_over_real_loopback_https() -> Result<(), Box<dyn std::error::Error>>
    {
        let server_cfg = crate::tls_loopback_tests::test_server_config(&[crate::tls::ALPN_HTTP11])
            .map_err(|e| e.to_string())?;
        let client_cfg = crate::tls_loopback_tests::test_client_config();
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;

        let srv = std::thread::spawn(move || -> std::io::Result<()> {
            let (tcp, _) = listener.accept()?;
            let conn = rustls::ServerConnection::new(server_cfg)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            let mut tls = rustls::StreamOwned::new(conn, tcp);
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            let header_end = loop {
                let n = tls.read(&mut tmp)?;
                if n == 0 {
                    return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
            assert!(head.starts_with("post /dns-query http/1.1\r\n"));
            assert!(head.contains("content-type: application/dns-message"));
            let cl = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while buf.len() < header_end + cl {
                let n = tls.read(&mut tmp)?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let q = &buf[header_end..header_end + cl];
            let body = build_a_response(q, Ipv4Addr::new(127, 0, 0, 42), 120);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/dns-message\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            tls.write_all(reply.as_bytes())?;
            tls.write_all(&body)?;
            tls.flush()
        });

        let query = build_query(0x7788, "doh.example", RR_A)?;
        let url = format!("https://localhost:{}/dns-query", addr.port());
        let raw = doh_exchange(addr, &url, client_cfg, &query, Duration::from_secs(3))?;
        validate_response_shape(&raw, 0x7788, "doh.example", RR_A)?;
        let parsed = parse_response_full(&raw, 0x7788, "doh.example")?;
        assert_eq!(parsed.ipv4, vec![Ipv4Addr::new(127, 0, 0, 42)]);
        srv.join().map_err(|_| "DoH server panicked")??;
        Ok(())
    }

    #[test]
    fn split_horizon_fallback_resolves_nxdomain_via_fallback_server()
    -> Result<(), Box<dyn std::error::Error>> {
        let primary = UdpSocket::bind("127.0.0.1:0")?;
        let primary_addr = primary.local_addr()?;
        let fallback = UdpSocket::bind("127.0.0.1:0")?;
        let fallback_addr = fallback.local_addr()?;

        let p_thr = std::thread::spawn(move || -> std::io::Result<()> {
            let mut buf = [0u8; 512];
            // Answer A, AAAA, HTTPS with NXDOMAIN.
            for _ in 0..3 {
                primary.set_read_timeout(Some(Duration::from_secs(2)))?;
                let Ok((n, from)) = primary.recv_from(&mut buf) else {
                    break;
                };
                let resp = build_nxdomain_response(&buf[..n]);
                let _ = primary.send_to(&resp, from);
            }
            Ok(())
        });

        let f_thr = std::thread::spawn(move || -> std::io::Result<()> {
            let mut buf = [0u8; 512];
            for _ in 0..3 {
                fallback.set_read_timeout(Some(Duration::from_secs(2)))?;
                let Ok((n, from)) = fallback.recv_from(&mut buf) else {
                    break;
                };
                let qtype = if n >= 4 {
                    u16::from_be_bytes([buf[n - 4], buf[n - 3]])
                } else {
                    0
                };
                let resp = if qtype == RR_A {
                    build_a_response(&buf[..n], Ipv4Addr::new(10, 20, 30, 40), 45)
                } else {
                    let mut r = buf[..n].to_vec();
                    r[2] = 0x81;
                    r[3] = 0x80;
                    r
                };
                let _ = fallback.send_to(&resp, from);
            }
            Ok(())
        });

        let cfg = ResolverConfig {
            primary: ResolverTransport::Plaintext(primary_addr),
            split_horizon_fallback: Some(ResolverTransport::Plaintext(fallback_addr)),
            timeout: Duration::from_millis(500),
            attempt_delay: HAPPY_EYEBALLS_ATTEMPT_DELAY,
        };
        let parsed = resolve_with_fallback("corp.internal", &cfg)?;
        assert_eq!(parsed.ipv4, vec![Ipv4Addr::new(10, 20, 30, 40)]);
        let _ = p_thr.join();
        let _ = f_thr.join();
        Ok(())
    }
}
