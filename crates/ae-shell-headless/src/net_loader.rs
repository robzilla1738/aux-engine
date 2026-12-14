//! HTTP document and subresource loader for the headless renderer.
//!
//! References resolve against the document's final URL with [`ae_url`]. Only
//! `http` and `https` are fetched, through [`ae_net::client::HttpClient`],
//! which follows redirects. A non-success status, a rejected content type, or
//! a transport error becomes a [`ResourceFailure`]. The bytes are not replaced
//! with an empty sheet, a blank image, or a fallback font.
//!
//! CSS `url()` values use the document URL, the same single base
//! [`ae_runtime::dom::stylesheets::FileLoader`] uses for offline files.
//! Stylesheet-relative bases are not a second root.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use ae_base::StoragePartitionId;
use ae_encoding::{decode_with_bom_sniffing, determine_character_encoding};
use ae_net::client::{ClientError, FetchRequest, FetchResponse, HttpClient};
use ae_net::mime::MimeType;
use ae_net::partition::NetworkPartitionKey;
use ae_net::ua::{Platform, UserAgent};
use ae_paint::UrlResolver;
use ae_runtime::dom::stylesheets::{LinkRequest, StylesheetLoader};
use ae_url::Url;

use crate::page_loader::{PageLoader, ResourceFailure, ResourceFailureReason};

/// A document fetched for [`crate::render::render_url`] or a headed navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedDocument {
    /// Decoded HTML or XHTML source.
    pub html: String,
    /// Final URL after redirects. Subresources resolve against this URL.
    pub final_url: String,
    /// Final HTTP status.
    pub status: u16,
    /// Final `Content-Type` field value.
    pub content_type: String,
}

/// Why the main document could not be fetched or decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkError {
    /// The URL did not parse.
    InvalidUrl(String),
    /// The scheme was not `http` or `https`.
    UnsupportedScheme(String),
    /// DNS, TCP, TLS, protocol, or redirect failure.
    Transport(String),
    /// The final status was outside 200–299.
    Status {
        /// Final URL.
        url: String,
        /// HTTP status.
        status: u16,
    },
    /// The final content type was missing or not HTML.
    ContentType {
        /// Final URL.
        url: String,
        /// Raw `Content-Type`, or an empty string when the field was absent.
        content_type: String,
    },
    /// The URL has no tuple origin, so it cannot form a partition key.
    Partition(String),
}

impl std::fmt::Display for NetworkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(message) => write!(formatter, "invalid document URL: {message}"),
            Self::UnsupportedScheme(scheme) => {
                write!(formatter, "unsupported document scheme {scheme}")
            }
            Self::Transport(message) => write!(formatter, "document fetch failed: {message}"),
            Self::Status { url, status } => {
                write!(formatter, "document {url} returned HTTP {status}")
            }
            Self::ContentType { url, content_type } => {
                write!(
                    formatter,
                    "document {url} content type {content_type:?} is not HTML"
                )
            }
            Self::Partition(url) => write!(formatter, "document {url} has no network partition"),
        }
    }
}

impl std::error::Error for NetworkError {}

#[derive(Debug, Clone)]
enum Slot {
    Ready {
        content_type: Option<String>,
        body: Vec<u8>,
    },
    Failed(ResourceFailure),
}

/// HTTP sibling of the filesystem page loader.
///
/// Fetches are synchronous. After [`Self::read_text`], [`Self::read_script`],
/// or [`Self::read_bytes`] returns, that reference is no longer in flight.
#[derive(Debug)]
pub(crate) struct NetLoader {
    base: Url,
    partition: NetworkPartitionKey,
    client: RefCell<HttpClient>,
    cache: RefCell<HashMap<String, Slot>>,
    failures: RefCell<Vec<ResourceFailure>>,
}

impl NetLoader {
    /// Loader whose base is `document_url`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the URL is not an `http` or `https` URL
    /// with a tuple origin, or when the HTTP client cannot be built.
    pub(crate) fn open(document_url: &str) -> Result<Self, NetworkError> {
        let base = parse_http_url(document_url)?;
        let (client, partition) = session_for(&base)?;
        Ok(Self {
            base,
            partition,
            client: RefCell::new(client),
            cache: RefCell::new(HashMap::new()),
            failures: RefCell::new(Vec::new()),
        })
    }

    fn record(&self, failure: ResourceFailure) {
        let Ok(mut failures) = self.failures.try_borrow_mut() else {
            return;
        };
        if !failures.contains(&failure) {
            failures.push(failure);
        }
    }

    fn load(&self, href: &str) -> Result<ReadyBody, ResourceFailure> {
        let key = match resolve_reference(&self.base, href) {
            Ok(key) => key,
            Err(failure) => {
                self.record(failure.clone());
                return Err(failure);
            }
        };
        if let Some(hit) = self.cached(&key) {
            return hit;
        }
        match fetch_body(&self.client, &self.partition, &key) {
            Ok(body) => {
                self.store_ready(&key, &body);
                Ok(body)
            }
            Err(failure) => {
                self.store_failed(&key, &failure);
                self.record(failure.clone());
                Err(failure)
            }
        }
    }

    fn cached(&self, key: &str) -> Option<Result<ReadyBody, ResourceFailure>> {
        let cache = self.cache.try_borrow().ok()?;
        Some(match cache.get(key)? {
            Slot::Ready { content_type, body } => Ok(ReadyBody {
                content_type: content_type.clone(),
                body: body.clone(),
            }),
            Slot::Failed(failure) => Err(failure.clone()),
        })
    }

    fn store_ready(&self, key: &str, body: &ReadyBody) {
        let Ok(mut cache) = self.cache.try_borrow_mut() else {
            return;
        };
        cache.insert(
            key.to_owned(),
            Slot::Ready {
                content_type: body.content_type.clone(),
                body: body.body.clone(),
            },
        );
    }

    fn store_failed(&self, key: &str, failure: &ResourceFailure) {
        let Ok(mut cache) = self.cache.try_borrow_mut() else {
            return;
        };
        cache.insert(key.to_owned(), Slot::Failed(failure.clone()));
    }

    fn read_accepted(&self, href: &str, accept: fn(&MimeType) -> bool) -> Option<ReadyBody> {
        let body = self.load(href).ok()?;
        if let Err(reason) = type_decision(&body, accept) {
            self.record(ResourceFailure::new(href, self.resolve_key(href), reason));
            return None;
        }
        Some(body)
    }
}

struct ReadyBody {
    content_type: Option<String>,
    body: Vec<u8>,
}

impl StylesheetLoader for NetLoader {
    fn resolve_import(&self, parent: Option<&str>, href: &str) -> Option<String> {
        let base = match parent {
            Some(url) => Url::parse_with_base(url, Some(&self.base)).ok()?,
            None => self.base.clone(),
        };
        match resolve_reference(&base, href) {
            Ok(key) => Some(key),
            Err(failure) => {
                self.record(failure);
                None
            }
        }
    }

    fn load(&mut self, request: &LinkRequest) -> Option<String> {
        self.read_text(&request.href)
    }
}

impl PageLoader for NetLoader {
    fn read_text(&self, href: &str) -> Option<String> {
        let body = self.read_accepted(href, css_mime)?;
        Some(decode_subresource(&body.body, body.content_type.as_deref()))
    }

    fn read_script(&self, href: &str) -> Option<String> {
        let body = self.read_accepted(href, script_mime)?;
        Some(decode_subresource(&body.body, body.content_type.as_deref()))
    }

    fn read_bytes(&self, href: &str) -> Option<Vec<u8>> {
        Some(self.read_accepted(href, binary_mime)?.body)
    }

    fn read_subdocument(&self, href: &str) -> Option<crate::page_loader::SubdocumentLoad> {
        let resolved = match resolve_reference(&self.base, href) {
            Ok(url) => url,
            Err(failure) => {
                self.record(failure);
                return None;
            }
        };
        let fetched = fetch_document(&resolved).ok()?;
        Some(crate::page_loader::SubdocumentLoad {
            html: fetched.html,
            document_dir: None,
            document_url: Some(fetched.final_url),
        })
    }

    fn resolve_key(&self, href: &str) -> Option<String> {
        resolve_reference(&self.base, href).ok()
    }

    fn url_resolver(&self) -> UrlResolver {
        let base = self.base.href();
        Arc::new(move |href: &str| {
            let Ok(parsed) = Url::parse(&base) else {
                return None;
            };
            resolve_reference(&parsed, href).ok()
        })
    }

    fn failures(&self) -> Vec<ResourceFailure> {
        self.failures
            .try_borrow()
            .map(|failures| failures.clone())
            .unwrap_or_default()
    }

    fn settles_before_load(&self) -> bool {
        true
    }

    fn collect_sheets(
        &mut self,
        document: &ae_dom::Document,
    ) -> Result<ae_runtime::dom::stylesheets::CollectedStyles, ae_dom::DomError> {
        ae_runtime::dom::stylesheets::collect_stylesheets(document, self)
    }
}

/// Fetches the main resource, checks status and content type, and decodes it.
///
/// # Errors
/// Returns [`NetworkError`] when the URL is not fetchable HTML, the status is
/// not successful, or the transport fails. Redirects are followed by the client.
/// The returned [`FetchedDocument::final_url`] is the URL after those redirects.
pub fn fetch_document(url: &str) -> Result<FetchedDocument, NetworkError> {
    let parsed = parse_http_url(url)?;
    let (mut client, partition) = session_for(&parsed)?;
    let response = client
        .fetch(&FetchRequest::get(&parsed.serialize(true), partition))
        .map_err(|error| map_client(&parsed.href(), error))?;
    if !(200..300).contains(&response.status) {
        return Err(NetworkError::Status {
            url: response.url,
            status: response.status,
        });
    }
    let content_type = require_html(&response)?;
    let html = decode_document(&response.body, &content_type);
    Ok(FetchedDocument {
        html,
        final_url: response.url,
        status: response.status,
        content_type,
    })
}

/// Fetches a document with a form `POST` body.
///
/// Spec: WHATWG HTML §4.10.22.3 step 26 (`Submit as entity body`). The body
/// bytes and `Content-Type` come from the submission's encoding
/// (`application/x-www-form-urlencoded` or `text/plain`); the response is
/// required to be HTML exactly like a `GET` navigation, and redirects are
/// followed by the client.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-HTML response, or a transport failure.
pub fn fetch_document_post(
    url: &str,
    body: &[u8],
    content_type: &str,
) -> Result<FetchedDocument, NetworkError> {
    use ae_net::headers::{HeaderName, HeaderValue};
    let parsed = parse_http_url(url)?;
    let (mut client, partition) = session_for(&parsed)?;
    let mut request = FetchRequest::get(&parsed.serialize(true), partition);
    "POST".clone_into(&mut request.method);
    request.body = body.to_vec();
    let name = HeaderName::new("content-type")
        .map_err(|error| NetworkError::Transport(error.to_string()))?;
    let value = HeaderValue::from_str_value(content_type)
        .map_err(|error| NetworkError::Transport(error.to_string()))?;
    request.headers.set(name, value);
    let response = client
        .fetch(&request)
        .map_err(|error| map_client(&parsed.href(), error))?;
    if !(200..300).contains(&response.status) {
        return Err(NetworkError::Status {
            url: response.url,
            status: response.status,
        });
    }
    let response_type = require_html(&response)?;
    let html = decode_document(&response.body, &response_type);
    Ok(FetchedDocument {
        html,
        final_url: response.url,
        status: response.status,
        content_type: response_type,
    })
}

/// Fetches a classic script's source over `http` or `https`.
///
/// Spec: WHATWG HTML §4.12.1 — a response whose `Content-Type` is not a
/// JavaScript MIME type is refused rather than executed, exactly like the
/// renderer's own script loads. The body is decoded with the BOM, the
/// transport charset, then UTF-8.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-JavaScript type, or a transport failure.
pub fn fetch_script(url: &str) -> Result<String, NetworkError> {
    let parsed = parse_http_url(url)?;
    let (mut client, partition) = session_for(&parsed)?;
    let response = client
        .fetch(&FetchRequest::get(&parsed.serialize(true), partition))
        .map_err(|error| map_client(&parsed.href(), error))?;
    if !(200..300).contains(&response.status) {
        return Err(NetworkError::Status {
            url: response.url,
            status: response.status,
        });
    }
    let content_type = content_type_of(&response).unwrap_or_default();
    let javascript = MimeType::parse(&content_type).is_some_and(|mime| script_mime(&mime));
    if !javascript {
        return Err(NetworkError::ContentType {
            url: response.url,
            content_type,
        });
    }
    Ok(decode_subresource(&response.body, Some(&content_type)))
}

/// Resolves `href` against `base` to an `http` or `https` URL without a fragment.
pub(crate) fn resolve_reference(base: &Url, href: &str) -> Result<String, ResourceFailure> {
    let reference = href.trim();
    if reference.is_empty() {
        return Err(ResourceFailure::new(
            href,
            None,
            ResourceFailureReason::Empty,
        ));
    }
    let url = match Url::parse_with_base(reference, Some(base)) {
        Ok(url) => url,
        Err(error) => {
            return Err(ResourceFailure::new(
                href,
                None,
                ResourceFailureReason::Unresolvable(error.to_string()),
            ));
        }
    };
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ResourceFailure::new(
            href,
            Some(url.serialize(true)),
            ResourceFailureReason::UnsupportedScheme(url.scheme().to_owned()),
        ));
    }
    Ok(url.serialize(true))
}

fn parse_http_url(url: &str) -> Result<Url, NetworkError> {
    let parsed = Url::parse(url).map_err(|error| NetworkError::InvalidUrl(error.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(NetworkError::UnsupportedScheme(parsed.scheme().to_owned()));
    }
    Ok(parsed)
}

fn session_for(url: &Url) -> Result<(HttpClient, NetworkPartitionKey), NetworkError> {
    let partition = NetworkPartitionKey::from_urls(StoragePartitionId::new(0), url, url)
        .ok_or_else(|| NetworkError::Partition(url.href()))?;
    let client = HttpClient::new(user_agent())
        .map_err(|error| NetworkError::Transport(error.to_string()))?;
    Ok((client, partition))
}

fn user_agent() -> UserAgent {
    let platform = if cfg!(target_os = "macos") {
        Platform::MacOs
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Linux
    };
    UserAgent::chromium_compatible(platform, 131)
}

fn fetch_body(
    client: &RefCell<HttpClient>,
    partition: &NetworkPartitionKey,
    url: &str,
) -> Result<ReadyBody, ResourceFailure> {
    let mut client = client.try_borrow_mut().map_err(|_| {
        ResourceFailure::new(
            url,
            Some(url.to_owned()),
            ResourceFailureReason::Transport("loader is already fetching".to_owned()),
        )
    })?;
    let response = client
        .fetch(&FetchRequest::get(url, partition.clone()))
        .map_err(|error| transport_failure(url, error))?;
    if !(200..300).contains(&response.status) {
        return Err(ResourceFailure::new(
            url,
            Some(response.url),
            ResourceFailureReason::HttpStatus(response.status),
        ));
    }
    Ok(ReadyBody {
        content_type: content_type_of(&response),
        body: response.body,
    })
}

fn transport_failure(url: &str, error: ClientError) -> ResourceFailure {
    let reason = match error {
        ClientError::InvalidUrl(message) if message.contains("unsupported") => {
            ResourceFailureReason::UnsupportedScheme(message)
        }
        ClientError::InvalidUrl(message) => ResourceFailureReason::Unresolvable(message),
        other => ResourceFailureReason::Transport(other.to_string()),
    };
    ResourceFailure::new(url, Some(url.to_owned()), reason)
}

fn map_client(url: &str, error: ClientError) -> NetworkError {
    match error {
        ClientError::InvalidUrl(message) if message.contains("unsupported") => {
            NetworkError::UnsupportedScheme(message)
        }
        ClientError::InvalidUrl(message) => NetworkError::InvalidUrl(message),
        other => NetworkError::Transport(format!("{url}: {other}")),
    }
}

fn content_type_of(response: &FetchResponse) -> Option<String> {
    response
        .headers
        .get("content-type")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
}

fn require_html(response: &FetchResponse) -> Result<String, NetworkError> {
    let raw = content_type_of(response).unwrap_or_default();
    let html = MimeType::parse(&raw).is_some_and(|mime| is_html_document(&mime));
    if html {
        Ok(raw)
    } else {
        Err(NetworkError::ContentType {
            url: response.url.clone(),
            content_type: raw,
        })
    }
}

fn is_html_document(mime: &MimeType) -> bool {
    matches!(
        (mime.type_name.as_str(), mime.subtype.as_str()),
        ("text", "html") | ("application", "xhtml+xml")
    )
}

fn decode_document(body: &[u8], content_type: &str) -> String {
    let transport = MimeType::parse(content_type).and_then(|mime| mime.charset_encoding());
    let decision = determine_character_encoding(body, transport, None);
    decode_with_bom_sniffing(body, decision.encoding).text
}

fn decode_subresource(body: &[u8], content_type: Option<&str>) -> String {
    let transport = content_type
        .and_then(MimeType::parse)
        .and_then(|mime| mime.charset_encoding());
    let fallback = transport.unwrap_or(ae_encoding::encoding_rs::UTF_8);
    decode_with_bom_sniffing(body, fallback).text
}

fn type_decision(
    body: &ReadyBody,
    accept: fn(&MimeType) -> bool,
) -> Result<(), ResourceFailureReason> {
    let Some(raw) = body.content_type.clone() else {
        return Ok(());
    };
    let Some(mime) = MimeType::parse(&raw) else {
        return Err(ResourceFailureReason::ContentType(raw));
    };
    if accept(&mime) {
        Ok(())
    } else {
        Err(ResourceFailureReason::ContentType(raw))
    }
}

fn css_mime(mime: &MimeType) -> bool {
    mime.type_name == "text" && mime.subtype == "css"
}

/// Whether `mime` is one of the HTML spec's JavaScript MIME type essences
/// (WHATWG HTML §4.12.1). Parameters are ignored; the type and subtype are
/// compared case-insensitively through [`MimeType`]'s normalization.
fn script_mime(mime: &MimeType) -> bool {
    matches!(
        (mime.type_name.as_str(), mime.subtype.as_str()),
        (
            "application",
            "ecmascript" | "javascript" | "x-ecmascript" | "x-javascript"
        ) | (
            "text",
            "ecmascript"
                | "javascript"
                | "javascript1.0"
                | "javascript1.1"
                | "javascript1.2"
                | "javascript1.3"
                | "javascript1.4"
                | "javascript1.5"
                | "jscript"
                | "livescript"
                | "x-ecmascript"
                | "x-javascript"
        )
    )
}

fn binary_mime(mime: &MimeType) -> bool {
    !(mime.type_name == "text" && mime.subtype == "html")
}

#[cfg(test)]
mod tests {
    use super::{NetworkError, ResourceFailureReason, fetch_document, resolve_reference};
    use ae_url::Url;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn base() -> Result<Url, Box<dyn std::error::Error>> {
        Ok(Url::parse("http://127.0.0.1:9/nested/dir/index.html")?)
    }

    fn must_resolve(base: &Url, href: &str) -> Result<String, Box<dyn std::error::Error>> {
        resolve_reference(base, href).map_err(|failure| format!("{failure:?}").into())
    }

    #[test]
    fn resolves_relative_and_absolute_http_references() -> TestResult {
        let base = base()?;
        assert_eq!(
            must_resolve(&base, "style.css")?,
            "http://127.0.0.1:9/nested/dir/style.css"
        );
        assert_eq!(
            must_resolve(&base, "/pixel.png")?,
            "http://127.0.0.1:9/pixel.png"
        );
        assert_eq!(
            must_resolve(&base, "face.ttf#glyph")?,
            "http://127.0.0.1:9/nested/dir/face.ttf"
        );
        Ok(())
    }

    #[test]
    fn rejects_non_http_references() -> TestResult {
        let base = base()?;
        let Err(data) = resolve_reference(&base, "data:text/plain,hi") else {
            return Err("data URL was accepted".into());
        };
        assert!(matches!(
            data.reason,
            ResourceFailureReason::UnsupportedScheme(_)
        ));
        let Err(empty) = resolve_reference(&base, "  ") else {
            return Err("empty reference was accepted".into());
        };
        assert_eq!(empty.reason, ResourceFailureReason::Empty);
        Ok(())
    }

    #[test]
    fn document_fetch_checks_status_type_charset_and_redirect() -> TestResult {
        let server = tiny_server()?;
        let root = server.url();
        let plain = fetch_document(&format!("{root}/plain"));
        assert!(matches!(plain, Err(NetworkError::ContentType { .. })));
        let missing = fetch_document(&format!("{root}/missing"));
        assert!(matches!(
            missing,
            Err(NetworkError::Status { status: 404, .. })
        ));
        let document = fetch_document(&format!("{root}/go"))?;
        assert_eq!(document.status, 200);
        assert!(document.final_url.ends_with("/page.html"));
        assert_eq!(document.html, "<p>caf\u{e9}</p>");
        assert!(matches!(
            fetch_document("ftp://example.com/x"),
            Err(NetworkError::UnsupportedScheme(_))
        ));
        Ok(())
    }

    struct TinyServer {
        address: std::net::SocketAddr,
        shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl TinyServer {
        fn url(&self) -> String {
            format!("http://{}", self.address)
        }
    }

    impl Drop for TinyServer {
        fn drop(&mut self) {
            self.shutdown
                .store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn tiny_server() -> Result<TinyServer, Box<dyn std::error::Error>> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&shutdown);
        let handle = std::thread::spawn(move || serve_loop(listener, &flag));
        Ok(TinyServer {
            address,
            shutdown,
            handle: Some(handle),
        })
    }

    fn serve_loop(listener: std::net::TcpListener, shutdown: &std::sync::atomic::AtomicBool) {
        while !shutdown.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let _ = socket.set_nonblocking(false);
                    let _ = socket.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let target = read_target(&mut socket);
                    let (status, content_type, extra, body) = routed(&target);
                    let _ = write_response(&mut socket, status, content_type, extra, body);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
        drop(listener);
    }

    fn routed(target: &str) -> (u16, &str, &str, &[u8]) {
        match target {
            "/plain" => (200, "text/plain", "", b"hello"),
            "/go" => (302, "text/plain", "location: /page.html\r\n", b""),
            "/page.html" => (
                200,
                "text/html; charset=windows-1252",
                "",
                b"<p>caf\xe9</p>",
            ),
            _ => (404, "text/plain", "", b"missing"),
        }
    }

    fn read_target(socket: &mut std::net::TcpStream) -> String {
        let mut buffer = Vec::new();
        let mut byte = [0u8; 1];
        while buffer.len() < 8192 {
            if std::io::Read::read(socket, &mut byte).ok() != Some(1) {
                break;
            }
            buffer.push(byte[0]);
            if buffer.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let text = String::from_utf8_lossy(&buffer);
        text.split_whitespace().nth(1).unwrap_or("/").to_owned()
    }

    fn write_response(
        socket: &mut std::net::TcpStream,
        status: u16,
        content_type: &str,
        extra: &str,
        body: &[u8],
    ) -> std::io::Result<()> {
        use std::io::Write as _;
        let head = format!(
            "HTTP/1.1 {status} OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n",
            body.len()
        );
        socket.write_all(head.as_bytes())?;
        socket.write_all(body)?;
        socket.flush()
    }
}
