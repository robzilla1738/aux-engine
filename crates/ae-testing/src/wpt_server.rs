//! Loopback `wptserve` HTTP/1.1, HTTPS, and HTTP/2 client for `wpt_dom_runner`.
//!
//! Connects exclusively to `127.0.0.1` ports owned by a local `wptserve`
//! instance while preserving real WPT hostnames (`web-platform.test`,
//! `*.web-platform.test`, `not-web-platform.test`) for TLS SNI, X.509 `WebPKI`
//! verification against the supplied WPT CA certificate, HTTP `Host` /
//! `:authority`, `Origin`, redirects, and `ae_net::cookies::CookieStore`.
//!
//! Spec: RFC 9110/9112/9113, RFC 6265bis §5, WHATWG Fetch §4.5.

use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ae_net::cookies::{Cookie, CookieRequest, CookieStore, parse_set_cookie};
use ae_net::h2::{
    CLIENT_INITIAL_CONN_WINDOW, CLIENT_INITIAL_STREAM_WINDOW, H2Connection, H2Event,
    request_headers,
};
use ae_net::headers::Headers;
use ae_net::hpack::HpackField;
use ae_net::http1::{HttpVersion, read_response, request_head, serialize_request_head};
use ae_net::tls::{ALPN_H2, ALPN_HTTP11, server_name};
use ae_url::Url;
use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// Hard cap on response bytes accepted from local `wptserve` (32 MiB).
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum HTTP redirect hops followed per fetch.
const MAX_REDIRECTS: usize = 20;
/// Per-socket read/write deadline so stalled handlers fail deterministically.
const IO_TIMEOUT: Duration = Duration::from_secs(8);

/// Local `wptserve` endpoints and trusted test CA certificate path.
#[derive(Debug, Clone)]
pub struct WptServeConfig {
    /// Primary HTTP port (maps `web-platform.test` HTTP requests).
    pub http_port: u16,
    /// Secondary HTTP port (maps cross-port alternate HTTP requests).
    pub http_alt_port: u16,
    /// Primary HTTPS port (TLS + HTTP/1.1 or ALPN H2).
    pub https_port: u16,
    /// Secondary HTTPS port.
    pub https_alt_port: u16,
    /// HTTP/2-over-TLS port.
    pub h2_port: u16,
    /// Path to `tools/certs/cacert.pem`.
    pub ca_cert_pem: PathBuf,
}

/// Outbound HTTP/HTTPS/H2 request issued by the WPT harness.
#[derive(Debug, Clone)]
pub struct WptRequest {
    /// Full request URL (may name `web-platform.test` or subdomains).
    pub url: String,
    /// HTTP method (`GET`, `POST`, `HEAD`, ...).
    pub method: String,
    /// Extra request headers.
    pub headers: Vec<(String, String)>,
    /// Optional request body.
    pub body: Vec<u8>,
    /// Whether cookies should be sent and `Set-Cookie` stored.
    pub include_credentials: bool,
    /// Whether this request is a top-level document navigation (`SameSite=Lax`).
    pub is_top_level_navigation: bool,
    /// Initiator origin URL (for `SameSite` evaluation).
    pub document_origin: Option<String>,
    /// Whether 3xx responses with `Location` should be followed automatically.
    /// Set `false` when the JS Fetch implementation performs redirect handling.
    pub follow_redirects: bool,
}

/// Response returned from `wptserve`.
#[derive(Debug, Clone)]
pub struct WptResponse {
    /// Final response URL after any followed redirects.
    pub url: String,
    /// HTTP status code.
    pub status: u16,
    /// HTTP reason phrase (empty on HTTP/2).
    pub status_text: String,
    /// Lowercased response header pairs.
    pub headers: Vec<(String, String)>,
    /// Raw response body bytes.
    pub body: Vec<u8>,
    /// Whether at least one redirect hop was followed.
    pub redirected: bool,
}

/// Stateful loopback client backed by `ae-net` TLS, HTTP/1.1, HTTP/2, and `CookieStore`.
#[derive(Debug)]
pub struct WptServeClient {
    config: WptServeConfig,
    tls_config: Arc<ClientConfig>,
    cookies: CookieStore,
}

impl WptServeClient {
    /// Creates a client trusting ONLY the CA certificate bundle at `config.ca_cert_pem`.
    ///
    /// # Errors
    /// Returns a diagnostic message when the CA bundle is unreadable or empty.
    pub fn new(config: WptServeConfig) -> Result<Self, String> {
        let pem = fs::read_to_string(&config.ca_cert_pem)
            .map_err(|err| format!("read CA {}: {err}", config.ca_cert_pem.display()))?;
        let ders = parse_pem_certificates(&pem);
        if ders.is_empty() {
            return Err(format!(
                "no CERTIFICATE blocks found in {}",
                config.ca_cert_pem.display()
            ));
        }
        let mut roots = RootCertStore::empty();
        let (added, _ignored) = roots.add_parsable_certificates(ders);
        if added == 0 {
            return Err(format!(
                "failed to load any valid CA cert from {}",
                config.ca_cert_pem.display()
            ));
        }
        let mut tls_config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls_config.alpn_protocols = vec![ALPN_H2.to_vec(), ALPN_HTTP11.to_vec()];
        Ok(Self {
            config,
            tls_config: Arc::new(tls_config),
            cookies: CookieStore::default(),
        })
    }

    /// Clears all cookies stored for this test realm.
    pub fn clear_cookies(&mut self) {
        self.cookies = CookieStore::default();
    }

    /// Serializes all matching cookies for `test_driver.get_all_cookies()` as JSON.
    #[must_use]
    pub fn all_cookies_json(&self, url_str: &str) -> String {
        let Ok(url) = Url::parse(url_str) else {
            return "[]".to_owned();
        };
        let host = url.hostname();
        let path = url.pathname();
        let secure = url.scheme() == "https";
        let req = CookieRequest {
            host: &host,
            path: &path,
            secure_scheme: secure,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: now_unix(),
        };
        let mut out = String::from("[");
        for (i, cookie) in self.cookies.cookies_for(&req).into_iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&cookie_to_json(cookie));
        }
        out.push(']');
        out
    }

    /// Serializes one matching cookie for `test_driver.get_named_cookie(name)` as JSON.
    #[must_use]
    pub fn named_cookie_json(&self, url_str: &str, name: &str) -> String {
        let Ok(url) = Url::parse(url_str) else {
            return "null".to_owned();
        };
        let host = url.hostname();
        let path = url.pathname();
        let secure = url.scheme() == "https";
        let req = CookieRequest {
            host: &host,
            path: &path,
            secure_scheme: secure,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: now_unix(),
        };
        self.cookies
            .cookies_for(&req)
            .into_iter()
            .find(|cookie| cookie.name == name)
            .map_or_else(|| "null".to_owned(), cookie_to_json)
    }

    /// Executes `request` against the local `wptserve` instance with redirect handling.
    ///
    /// # Errors
    /// Returns a diagnostic message on non-WPT hosts, transport/TLS errors, or redirect loops.
    #[allow(clippy::too_many_lines)]
    pub fn fetch(&mut self, request: &WptRequest) -> Result<WptResponse, String> {
        let mut current_url = request.url.clone();
        let mut method = request.method.to_ascii_uppercase();
        let mut body = request.body.clone();
        let mut headers = request.headers.clone();
        let mut redirected = false;
        let mut same_site_chain = true;
        let doc_origin = request
            .document_origin
            .as_deref()
            .and_then(|s| Url::parse(s).ok());

        for hop in 0..=MAX_REDIRECTS {
            let url = Url::parse(&current_url).map_err(|e| format!("invalid URL: {e}"))?;
            let scheme = url.scheme().to_owned();
            if !matches!(scheme.as_str(), "http" | "https") {
                return Err(format!("unsupported scheme '{scheme}'"));
            }
            let host = url.hostname();
            if !is_allowed_wpt_host(&host) {
                return Err(format!("refusing non-WPT host '{host}'"));
            }
            let port = url
                .port_or_known_default()
                .ok_or_else(|| format!("URL missing port: {current_url}"))?;
            let target_port = self.map_port(&scheme, port);
            let authority = format_authority(&host, port, &scheme);
            let target = request_target(&url);
            let secure = scheme == "https";
            let now = now_unix();
            let same_site = same_site_chain
                && doc_origin
                    .as_ref()
                    .is_some_and(|origin| origin.as_site_key() == url.as_site_key());

            let mut hop_headers = headers.clone();
            if request.include_credentials {
                let req_ctx = CookieRequest {
                    host: &host,
                    path: &url.pathname(),
                    secure_scheme: secure,
                    same_site_for_cookies: same_site,
                    is_top_level_navigation: request.is_top_level_navigation,
                    safe_method: matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS" | "TRACE"),
                    partition: None,
                    has_storage_access: false,
                    now_unix: now,
                };
                let matching = self.cookies.cookies_for(&req_ctx);
                if !matching.is_empty() && !has_header(&hop_headers, "cookie") {
                    hop_headers.push(("cookie".to_owned(), CookieStore::cookie_header(&matching)));
                }
            }

            let response = self.send_single_hop(&HopRequest {
                scheme: &scheme,
                host: &host,
                connect_port: target_port,
                authority: &authority,
                target: &target,
                method: &method,
                headers: &hop_headers,
                body: &body,
            })?;

            if request.include_credentials {
                let req_path = url.pathname();
                for (name, value) in &response.headers {
                    if name.eq_ignore_ascii_case("set-cookie")
                        && let Ok(cookie) = parse_set_cookie(value, &host, &req_path, secure, now)
                    {
                        self.cookies.store(cookie, None, now, secure);
                    }
                }
            }

            if request.follow_redirects
                && matches!(response.status, 301 | 302 | 303 | 307 | 308)
                && let Some(location) = response
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                    .map(|(_, v)| v.clone())
            {
                if hop == MAX_REDIRECTS {
                    return Err("redirect limit exceeded".to_owned());
                }
                let next = Url::parse_with_base(&location, Some(&url))
                    .map_err(|e| format!("invalid redirect Location '{location}': {e}"))?;
                if next.origin() != url.origin() {
                    headers.retain(|(k, _)| {
                        !k.eq_ignore_ascii_case("authorization")
                            && !k.eq_ignore_ascii_case("proxy-authorization")
                            && !k.eq_ignore_ascii_case("cookie")
                    });
                }
                same_site_chain = same_site_chain && url.as_site_key() == next.as_site_key();
                let rewrite = (response.status == 303
                    && !matches!(method.as_str(), "GET" | "HEAD"))
                    || (matches!(response.status, 301 | 302) && method == "POST");
                if rewrite {
                    "GET".clone_into(&mut method);
                    body.clear();
                    headers.retain(|(k, _)| {
                        !k.eq_ignore_ascii_case("content-length")
                            && !k.eq_ignore_ascii_case("content-type")
                            && !k.eq_ignore_ascii_case("content-encoding")
                    });
                }
                current_url = next.serialize(true);
                redirected = true;
                continue;
            }

            return Ok(WptResponse {
                url: url.serialize(true),
                status: response.status,
                status_text: response.status_text,
                headers: response.headers,
                body: response.body,
                redirected,
            });
        }
        Err("redirect loop".to_owned())
    }

    fn map_port(&self, scheme: &str, url_port: u16) -> u16 {
        if scheme == "https" {
            if url_port == self.config.h2_port
                || url_port == self.config.https_port
                || url_port == self.config.https_alt_port
            {
                return url_port;
            }
            if url_port == 443 {
                return self.config.https_port;
            }
            url_port
        } else {
            if url_port == self.config.http_port || url_port == self.config.http_alt_port {
                return url_port;
            }
            if url_port == 80 {
                return self.config.http_port;
            }
            url_port
        }
    }

    fn send_single_hop(&self, hop: &HopRequest<'_>) -> Result<WptResponse, String> {
        let addr = SocketAddr::from(([127, 0, 0, 1], hop.connect_port));
        let tcp = TcpStream::connect_timeout(&addr, IO_TIMEOUT)
            .map_err(|err| format!("connect {} ({addr}): {err}", hop.host))?;
        let _ = tcp.set_read_timeout(Some(IO_TIMEOUT));
        let _ = tcp.set_write_timeout(Some(IO_TIMEOUT));

        if hop.scheme == "https" {
            let sni = server_name(hop.host).map_err(|err| format!("SNI '{}': {err}", hop.host))?;
            let tls = ClientConnection::new(Arc::clone(&self.tls_config), sni)
                .map_err(|err| format!("TLS init '{}': {err}", hop.host))?;
            let mut stream = StreamOwned::new(tls, tcp);
            while stream.conn.is_handshaking() {
                stream
                    .conn
                    .complete_io(&mut stream.sock)
                    .map_err(|err| format!("TLS handshake '{}': {err}", hop.host))?;
            }
            if stream.conn.alpn_protocol() == Some(ALPN_H2) {
                return send_h2(&mut stream, hop);
            }
            let mut compat = WptTlsStream::new(stream);
            send_http1(&mut compat, hop)
        } else {
            let mut tcp = tcp;
            send_http1(&mut tcp, hop)
        }
    }
}

/// Loopback-only HTTP/1.1 TLS reader adapter for Python `wptserve`, which
/// writes close-delimited responses (no `Content-Length`) and closes the TCP
/// socket without sending TLS `close_notify`. Errors before `\r\n\r\n` remain
/// hard errors.
struct WptTlsStream<S> {
    inner: S,
    saw_header_end: bool,
    tail: [u8; 3],
    tail_len: usize,
}

impl<S> WptTlsStream<S> {
    const fn new(inner: S) -> Self {
        Self {
            inner,
            saw_header_end: false,
            tail: [0; 3],
            tail_len: 0,
        }
    }

    fn observe(&mut self, bytes: &[u8]) {
        if self.saw_header_end {
            return;
        }
        let mut combined = [0u8; 3 + 4096];
        let take = bytes.len().min(4096);
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            let chunk = &bytes[cursor..(cursor + take).min(bytes.len())];
            let prefix = self.tail_len;
            combined[..prefix].copy_from_slice(&self.tail[..prefix]);
            combined[prefix..prefix + chunk.len()].copy_from_slice(chunk);
            let window = &combined[..prefix + chunk.len()];
            if window.windows(4).any(|w| w == b"\r\n\r\n") {
                self.saw_header_end = true;
                return;
            }
            let keep = window.len().min(3);
            self.tail[..keep].copy_from_slice(&window[window.len() - keep..]);
            self.tail_len = keep;
            cursor += chunk.len();
        }
    }
}

impl<S: std::io::Read> std::io::Read for WptTlsStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.inner.read(buf) {
            Ok(n) => {
                self.observe(&buf[..n]);
                Ok(n)
            }
            Err(err) if self.saw_header_end && err.kind() == std::io::ErrorKind::UnexpectedEof => {
                Ok(0)
            }
            Err(err) => Err(err),
        }
    }
}

impl<S: std::io::Write> std::io::Write for WptTlsStream<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

struct HopRequest<'a> {
    scheme: &'a str,
    host: &'a str,
    connect_port: u16,
    authority: &'a str,
    target: &'a str,
    method: &'a str,
    headers: &'a [(String, String)],
    body: &'a [u8],
}

fn send_http1<S: std::io::Read + std::io::Write>(
    stream: &mut S,
    hop: &HopRequest<'_>,
) -> Result<WptResponse, String> {
    let mut headers = Headers::new();
    drop(headers.append_str("host", hop.authority));
    drop(headers.append_str("connection", "close"));
    if !has_header(hop.headers, "accept") {
        drop(headers.append_str("accept", "*/*"));
    }
    if !hop.body.is_empty() && !has_header(hop.headers, "content-length") {
        drop(headers.append_str("content-length", &hop.body.len().to_string()));
    }
    for (name, value) in hop.headers {
        let lower = name.to_ascii_lowercase();
        if matches!(lower.as_str(), "host" | "connection") {
            continue;
        }
        drop(headers.append_str(&lower, value));
    }
    let head = request_head(hop.method, hop.target, HttpVersion::Http11, headers)
        .map_err(|err| format!("build HTTP/1.1 request: {err}"))?;
    let raw = serialize_request_head(&head);
    stream
        .write_all(&raw)
        .map_err(|err| format!("write HTTP/1.1 head: {err}"))?;
    if !hop.body.is_empty() {
        stream
            .write_all(hop.body)
            .map_err(|err| format!("write HTTP/1.1 body: {err}"))?;
    }
    stream
        .flush()
        .map_err(|err| format!("flush HTTP/1.1 request: {err}"))?;

    let response = read_response(
        stream,
        hop.method,
        u64::try_from(MAX_RESPONSE_BYTES).unwrap_or(u64::MAX),
    )
    .map_err(|err| format!("read HTTP/1.1 response: {err}"))?;
    if response.body.len() > MAX_RESPONSE_BYTES {
        return Err("response exceeded 32 MiB limit".to_owned());
    }
    let resp_headers = response
        .head
        .headers
        .iter()
        .filter_map(|(k, v)| Some((k.to_string(), v.as_str()?.to_owned())))
        .collect();
    Ok(WptResponse {
        url: String::new(),
        status: response.head.status,
        status_text: response.head.reason,
        headers: resp_headers,
        body: response.body,
        redirected: false,
    })
}

fn send_h2(
    stream: &mut StreamOwned<ClientConnection, TcpStream>,
    hop: &HopRequest<'_>,
) -> Result<WptResponse, String> {
    let mut h2 =
        H2Connection::with_client_windows(CLIENT_INITIAL_STREAM_WINDOW, CLIENT_INITIAL_CONN_WINDOW);
    let mut fields = request_headers(hop.method, hop.scheme, hop.authority, hop.target, None);
    if !has_header(hop.headers, "accept") {
        fields.push(HpackField::new(b"accept".to_vec(), b"*/*".to_vec()));
    }
    for (name, value) in hop.headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-connection"
                | "transfer-encoding"
                | "upgrade"
                | "host"
        ) {
            continue;
        }
        if lower == "te" && !value.eq_ignore_ascii_case("trailers") {
            continue;
        }
        fields.push(HpackField::new(
            lower.into_bytes(),
            value.as_bytes().to_vec(),
        ));
    }
    let sid = h2
        .start_stream(fields, hop.body.is_empty())
        .map_err(|err| format!("H2 start_stream: {err}"))?;
    let mut upload_off = 0usize;
    if !hop.body.is_empty() {
        upload_off += h2
            .send_data_partial(sid, hop.body, true)
            .map_err(|err| format!("H2 send_data: {err}"))?;
    }
    let init = h2.take_output();
    if !init.is_empty() {
        stream
            .write_all(&init)
            .map_err(|err| format!("H2 write init: {err}"))?;
        stream
            .flush()
            .map_err(|err| format!("H2 flush init: {err}"))?;
    }

    let mut status: Option<u16> = None;
    let mut resp_headers = Vec::new();
    let mut resp_body = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = stream
            .read(&mut buf)
            .map_err(|err| format!("H2 read: {err}"))?;
        if n == 0 {
            break;
        }
        let events = h2
            .receive(&buf[..n])
            .map_err(|err| format!("H2 receive: {err}"))?;
        let mut done = false;
        for event in events {
            match event {
                H2Event::Headers {
                    stream_id,
                    fields,
                    end_stream,
                    trailers: _,
                } if stream_id == sid => {
                    let mut parsed_status = None;
                    let mut hop_hdrs = Vec::new();
                    for field in fields {
                        let Ok(name) = std::str::from_utf8(&field.name) else {
                            continue;
                        };
                        let val = String::from_utf8_lossy(&field.value).into_owned();
                        if name == ":status" {
                            parsed_status = val.parse::<u16>().ok();
                        } else if !name.starts_with(':') {
                            hop_hdrs.push((name.to_owned(), val));
                        }
                    }
                    if let Some(code) = parsed_status
                        && !(100..200).contains(&code)
                    {
                        status = Some(code);
                        resp_headers = hop_hdrs;
                        if end_stream {
                            done = true;
                        }
                    }
                }
                H2Event::Data {
                    stream_id,
                    data,
                    end_stream,
                    wire_len,
                } if stream_id == sid => {
                    if resp_body.len().saturating_add(data.len()) > MAX_RESPONSE_BYTES {
                        return Err("H2 response exceeded 32 MiB limit".to_owned());
                    }
                    resp_body.extend_from_slice(&data);
                    if wire_len > 0 {
                        let _ = h2.release_incoming_data(sid, wire_len);
                    }
                    if end_stream {
                        done = true;
                    }
                }
                H2Event::StreamReset {
                    stream_id,
                    error_code,
                } if stream_id == sid => {
                    return Err(format!("H2 RST_STREAM code={error_code}"));
                }
                _ => {}
            }
        }
        if upload_off < hop.body.len() {
            upload_off += h2
                .send_data_partial(sid, &hop.body[upload_off..], true)
                .map_err(|err| format!("H2 upload resume: {err}"))?;
        }
        let out = h2.take_output();
        if !out.is_empty() {
            stream
                .write_all(&out)
                .map_err(|err| format!("H2 write: {err}"))?;
            stream.flush().map_err(|err| format!("H2 flush: {err}"))?;
        }
        if done {
            break;
        }
    }
    let status = status.ok_or_else(|| "H2 response closed before :status".to_owned())?;
    Ok(WptResponse {
        url: String::new(),
        status,
        status_text: String::new(),
        headers: resp_headers,
        body: resp_body,
        redirected: false,
    })
}

fn is_allowed_wpt_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "web-platform.test"
        || lower.ends_with(".web-platform.test")
        || lower == "not-web-platform.test"
        || lower.ends_with(".not-web-platform.test")
        || lower == "127.0.0.1"
        || lower == "localhost"
}

fn has_header(headers: &[(String, String)], target: &str) -> bool {
    headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(target))
}

fn format_authority(host: &str, port: u16, scheme: &str) -> String {
    let default = if scheme == "https" { 443 } else { 80 };
    if port == default {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    }
}

fn request_target(url: &Url) -> String {
    let path = url.pathname();
    let search = url.search();
    if path.is_empty() {
        format!("/{search}")
    } else {
        format!("{path}{search}")
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn cookie_to_json(cookie: &Cookie) -> String {
    let same_site = match cookie.same_site {
        ae_net::cookies::SameSite::Strict => "\"Strict\"",
        // RFC 6265bis §5.5.7: default SameSite behaves as Lax.
        ae_net::cookies::SameSite::Lax | ae_net::cookies::SameSite::Default => "\"Lax\"",
        ae_net::cookies::SameSite::None => "\"None\"",
    };
    format!(
        "{{\"name\":{},\"value\":{},\"domain\":{},\"path\":{},\"secure\":{},\"httpOnly\":{},\"sameSite\":{}}}",
        json_str(&cookie.name),
        json_str(&cookie.value),
        json_str(&cookie.domain),
        json_str(&cookie.path),
        cookie.secure,
        cookie.http_only,
        same_site,
    )
}

fn json_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn parse_pem_certificates(pem: &str) -> Vec<CertificateDer<'static>> {
    let mut certs = Vec::new();
    let mut b64 = String::new();
    let mut in_cert = false;
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed == "-----BEGIN CERTIFICATE-----" {
            in_cert = true;
            b64.clear();
        } else if trimmed == "-----END CERTIFICATE-----" && in_cert {
            in_cert = false;
            let bytes = base64_decode(&b64);
            if !bytes.is_empty() {
                certs.push(CertificateDer::from(bytes));
            }
        } else if in_cert {
            b64.push_str(trimmed);
        }
    }
    certs
}

fn base64_decode(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        let val = match byte {
            b'A'..=b'Z' => u32::from(byte - b'A'),
            b'a'..=b'z' => u32::from(byte - b'a') + 26,
            b'0'..=b'9' => u32::from(byte - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xFF).unwrap_or(0));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_only_wpt_and_loopback_hosts() {
        assert!(is_allowed_wpt_host("web-platform.test"));
        assert!(is_allowed_wpt_host("www1.web-platform.test"));
        assert!(is_allowed_wpt_host("not-web-platform.test"));
        assert!(is_allowed_wpt_host("127.0.0.1"));
        assert!(!is_allowed_wpt_host("example.com"));
        assert!(!is_allowed_wpt_host("evilweb-platform.test"));
    }

    #[test]
    fn base64_decodes_standard_rfc4648_vectors() {
        assert_eq!(base64_decode("YWJj"), b"abc");
        assert_eq!(base64_decode("YQ=="), b"a");
        assert_eq!(base64_decode("YWI="), b"ab");
    }

    #[test]
    fn request_target_preserves_query_string() -> Result<(), String> {
        let url =
            Url::parse("https://web-platform.test:9000/xhr/resources/status.py?code=210#frag")
                .map_err(|err| err.to_string())?;
        assert_eq!(request_target(&url), "/xhr/resources/status.py?code=210");
        let root = Url::parse("http://web-platform.test:8000").map_err(|err| err.to_string())?;
        assert_eq!(request_target(&root), "/");
        Ok(())
    }

    #[test]
    fn tls_eof_compat_rejects_truncation_before_headers_end() {
        struct EofAfter(&'static [u8], bool);
        impl std::io::Read for EofAfter {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.1 {
                    self.1 = true;
                    let n = self.0.len().min(buf.len());
                    buf[..n].copy_from_slice(&self.0[..n]);
                    return Ok(n);
                }
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "missing close_notify",
                ))
            }
        }
        let mut early = WptTlsStream::new(EofAfter(b"HTTP/1.1 200 OK\r\n", false));
        let mut buf = [0u8; 64];
        assert!(early.read(&mut buf).is_ok());
        assert_eq!(
            early.read(&mut buf).err().map(|e| e.kind()),
            Some(std::io::ErrorKind::UnexpectedEof)
        );

        let mut complete = WptTlsStream::new(EofAfter(b"HTTP/1.1 200 OK\r\n\r\nbody", false));
        assert!(complete.read(&mut buf).is_ok());
        assert_eq!(complete.read(&mut buf).ok(), Some(0));
    }
}
