//! HTTP document and subresource loader for the headless renderer.
//!
//! References resolve against the document's final URL with [`ae_url`]. Only
//! `http` and `https` are fetched, through [`ae_net::client::HttpClient`],
//! which follows redirects. A non-success status, a rejected content type, or
//! a transport error becomes a [`ResourceFailure`]. The bytes are not replaced
//! with an empty sheet, a blank image, or a fallback font.
//!
//! Independent subresources (stylesheet links, images, background images, and
//! `@font-face` sources) are fetched through a bounded worker pool before the
//! ordered read loop asks for them. Scripts, `@import` chains, and every
//! content-type decision stay ordered: the pool only fills the same
//! resolved-URL cache a synchronous read uses. ES module graphs are fetched the
//! same way, following static imports as sources arrive. Every fetch is bounded by a
//! per-resource budget and a shared per-page budget; an expired budget records
//! [`ResourceFailureReason::Deadline`] and the page still renders.
//!
//! CSS `url()` values use the document URL, the same single base
//! [`ae_runtime::dom::stylesheets::FileLoader`] uses for offline files.
//! Stylesheet-relative bases are not a second root.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_encoding::{decode_with_bom_sniffing, determine_character_encoding};
use ae_net::client::{
    ClientError, FetchRequest, FetchResponse, HttpClient, TimeoutStage, Timeouts,
};
use ae_net::mime::MimeType;
use ae_net::partition::NetworkPartitionKey;
use ae_net::ua::{Platform, UserAgent};
use ae_paint::UrlResolver;
use ae_runtime::dom::stylesheets::{LinkRequest, StylesheetLoader};
use ae_url::Url;

use super::fetch_pool::{
    Fetched, Job, MAX_MODULE_DEPTH, MAX_WAVE_MODULES, Wave, module_imports, run_wave,
};
use super::page_loader::{PageLoader, ResourceFailure, ResourceFailureReason};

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
    /// Ordered redirect hop target URLs followed before reaching `final_url`.
    pub redirect_chain: Vec<String>,
}

/// Why the main document could not be fetched or decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkError {
    /// The URL did not parse.
    InvalidUrl(String),
    /// The scheme was not `http` or `https` (initial target or redirect target).
    UnsupportedScheme(String),
    /// DNS, TCP, or connectivity failure.
    Transport(String),
    /// TLS certificate validation or handshake failure (never relaxed).
    Tls {
        /// URL whose TLS handshake failed.
        url: String,
        /// TLS error detail.
        detail: String,
    },
    /// Redirect count exceeded the WHATWG Fetch §4.4 limit (20).
    RedirectLimit {
        /// Initial URL that entered a redirect loop/chain.
        url: String,
    },
    /// Redirect refused because `RedirectMode::Error` was active.
    RedirectBlocked {
        /// URL whose redirect was blocked.
        url: String,
    },
    /// Blocked by URL reputation verdict.
    BlockedByReputation {
        /// Blocked URL.
        url: String,
    },
    /// Malformed HTTP/1.1 or HTTP/2 wire framing.
    Protocol {
        /// URL whose response violated HTTP framing.
        url: String,
        /// Protocol error detail.
        detail: String,
    },
    /// Response `Content-Encoding` (`gzip`/`deflate`/`br`/unknown) failed to decode.
    ContentDecoding {
        /// URL whose response body could not be decoded.
        url: String,
        /// Decoding error detail.
        detail: String,
    },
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
    /// The fetch exceeded its wall-clock budget.
    Timeout {
        /// URL being fetched when the budget expired.
        url: String,
        /// The last stage that ran out of budget.
        stage: TimeoutStage,
    },
}

impl NetworkError {
    /// Converts this network-layer error into a typed
    /// [`ae_embed::navigation::NavigationFailure`] without string-sniffing.
    #[must_use]
    pub fn to_navigation_failure(&self) -> ae_embed::navigation::NavigationFailure {
        use ae_embed::navigation::{
            ContentFailureKind, NavigationFailure, NetworkFailureKind, TimeoutStageKind,
        };
        match self {
            Self::InvalidUrl(detail) => NavigationFailure::Network {
                kind: NetworkFailureKind::InvalidUrl,
                url: String::new(),
                detail: detail.clone(),
            },
            Self::UnsupportedScheme(scheme) => NavigationFailure::Network {
                kind: NetworkFailureKind::UnsupportedScheme,
                url: String::new(),
                detail: format!("unsupported scheme {scheme}"),
            },
            Self::Transport(detail) => NavigationFailure::Network {
                kind: NetworkFailureKind::OfflineOrUnreachable,
                url: String::new(),
                detail: detail.clone(),
            },
            Self::Tls { url, detail } => NavigationFailure::Network {
                kind: NetworkFailureKind::Tls,
                url: url.clone(),
                detail: detail.clone(),
            },
            Self::RedirectLimit { url } => NavigationFailure::Network {
                kind: NetworkFailureKind::RedirectLoop,
                url: url.clone(),
                detail: "redirect limit exceeded".to_owned(),
            },
            Self::RedirectBlocked { url } => NavigationFailure::Network {
                kind: NetworkFailureKind::RedirectBlocked,
                url: url.clone(),
                detail: "redirect blocked".to_owned(),
            },
            Self::BlockedByReputation { url } => NavigationFailure::Network {
                kind: NetworkFailureKind::BlockedByReputation,
                url: url.clone(),
                detail: "blocked by URL reputation verdict".to_owned(),
            },
            Self::Protocol { url, detail } => NavigationFailure::Network {
                kind: NetworkFailureKind::Protocol,
                url: url.clone(),
                detail: detail.clone(),
            },
            Self::ContentDecoding { url, detail } => NavigationFailure::Content {
                kind: ContentFailureKind::ContentDecoding,
                url: url.clone(),
                detail: detail.clone(),
            },
            Self::Status { url, status } => NavigationFailure::HttpErrorStatus {
                url: url.clone(),
                status: *status,
                content_type: None,
                error_body_html: None,
            },
            Self::ContentType { url, content_type } => NavigationFailure::Content {
                kind: ContentFailureKind::UnsupportedMediaType,
                url: url.clone(),
                detail: format!("content type {content_type:?} is not HTML"),
            },
            Self::Partition(url) => NavigationFailure::Network {
                kind: NetworkFailureKind::InvalidUrl,
                url: url.clone(),
                detail: "URL has no network partition".to_owned(),
            },
            Self::Timeout { url, stage } => {
                let stage_kind = match stage {
                    TimeoutStage::Connect => TimeoutStageKind::Connect,
                    TimeoutStage::Read => TimeoutStageKind::Read,
                    TimeoutStage::Write => TimeoutStageKind::Write,
                    TimeoutStage::Total => TimeoutStageKind::Total,
                };
                NavigationFailure::Network {
                    kind: NetworkFailureKind::Timeout(stage_kind),
                    url: url.clone(),
                    detail: format!("fetch timed out during {stage}"),
                }
            }
        }
    }
}

impl std::fmt::Display for NetworkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(message) => write!(formatter, "invalid document URL: {message}"),
            Self::UnsupportedScheme(scheme) => {
                write!(formatter, "unsupported document scheme {scheme}")
            }
            Self::Transport(message) => write!(formatter, "document fetch failed: {message}"),
            Self::Tls { url, detail } => write!(formatter, "TLS error for {url}: {detail}"),
            Self::RedirectLimit { url } => write!(formatter, "too many redirects for {url}"),
            Self::RedirectBlocked { url } => write!(formatter, "redirect blocked for {url}"),
            Self::BlockedByReputation { url } => {
                write!(formatter, "navigation blocked for {url}")
            }
            Self::Protocol { url, detail } => {
                write!(formatter, "HTTP protocol error for {url}: {detail}")
            }
            Self::ContentDecoding { url, detail } => {
                write!(formatter, "content decoding failed for {url}: {detail}")
            }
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
            Self::Timeout { url, stage } => {
                write!(formatter, "document {url} fetch timed out during {stage}")
            }
        }
    }
}

impl std::error::Error for NetworkError {}

/// One cached fetch result.
#[derive(Debug, Clone)]
pub(crate) enum Slot {
    Ready {
        content_type: Option<String>,
        body: Vec<u8>,
        final_url: String,
    },
    Failed(ResourceFailure),
}

impl From<ReadyBody> for Slot {
    fn from(body: ReadyBody) -> Self {
        Self::Ready {
            content_type: body.content_type,
            body: body.body,
            final_url: body.final_url,
        }
    }
}

/// Thread-safe reusable subresource cache shared across repaints and
/// background progressive loaders.
///
/// Interactive embedders repainting the same document on scroll, input, or
/// animations can pass one instance on [`crate::render::RenderOptions::subresource_cache`]
/// so already-fetched stylesheets, scripts, images (including off-thread
/// decoded bitmaps), and fonts are served without repeating HTTP/HTTPS
/// requests.
#[derive(Clone, Default)]
pub struct SharedSubresourceCache {
    entries: Arc<std::sync::Mutex<HashMap<String, Slot>>>,
    decoded_images: Arc<std::sync::Mutex<super::images::ImageLruCache>>,
    pending_misses: Arc<std::sync::Mutex<Vec<String>>>,
}

impl std::fmt::Debug for SharedSubresourceCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedSubresourceCache")
            .field("entries", &self.len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for SharedSubresourceCache {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries)
    }
}

impl SharedSubresourceCache {
    /// Creates an empty reusable subresource cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes all cached subresources, pre-decoded images, and pending misses.
    pub fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.decoded_images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.pending_misses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Returns the number of cached subresource URLs.
    #[must_use]
    pub fn len(&self) -> usize {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.len()
    }

    /// Returns `true` when no subresources are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether `key` already has a cached entry (ready or terminal failure).
    #[must_use]
    pub fn contains(&self, key: &str) -> bool {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains_key(key)
    }

    /// Returns a cached ready subresource body without network I/O.
    ///
    /// `key` is the canonical resolved URL used by [`Self::contains`].
    #[must_use]
    pub fn cached_body(&self, key: &str) -> Option<Vec<u8>> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.get(key) {
            Some(Slot::Ready { body, .. }) => Some(body.clone()),
            Some(Slot::Failed(_)) | None => None,
        }
    }

    /// Returns a cached ready subresource body paired with its response MIME
    /// header without network I/O.
    ///
    /// `key` is the canonical resolved URL used by [`Self::contains`].
    #[must_use]
    pub fn cached_entry(&self, key: &str) -> Option<(Vec<u8>, Option<String>)> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.get(key) {
            Some(Slot::Ready {
                body, content_type, ..
            }) => Some((body.clone(), content_type.clone())),
            Some(Slot::Failed(_)) | None => None,
        }
    }

    /// Returns a pre-decoded image if a background progressive worker already
    /// decoded `key` off the window thread.
    #[must_use]
    pub fn get_decoded_image(&self, key: &str) -> Option<Arc<ae_raster::scene::Image>> {
        let mut guard = self
            .decoded_images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(key)
    }

    /// Stores a pre-decoded image produced off the window thread inside the
    /// byte-budget LRU cache.
    pub(crate) fn insert_decoded_image(&self, key: String, image: Arc<ae_raster::scene::Image>) {
        let mut guard = self
            .decoded_images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, image);
    }

    /// Total decoded RGBA8 bytes currently retained in the shared image LRU.
    #[must_use]
    pub fn decoded_image_bytes(&self) -> usize {
        self.decoded_images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .byte_len()
    }

    /// Records a resolved subresource URL that missed during a non-blocking
    /// render so an active background progressive loader can fetch it.
    pub(crate) fn record_pending_miss(&self, key: String) {
        const MAX_PENDING_MISSES: usize = 512;
        let mut guard = self
            .pending_misses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() < MAX_PENDING_MISSES && !guard.iter().any(|existing| existing == &key) {
            guard.push(key);
        }
    }

    /// Drains any resolved subresource URLs that missed during non-blocking
    /// rendering since the last drain.
    #[must_use]
    pub fn drain_pending_misses(&self) -> Vec<String> {
        let mut guard = self
            .pending_misses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }

    pub(crate) fn insert_ready(
        &self,
        key: String,
        content_type: Option<String>,
        body: Vec<u8>,
        final_url: String,
    ) {
        self.insert(
            key,
            Slot::Ready {
                content_type,
                body,
                final_url,
            },
        );
    }

    pub(crate) fn insert_failed(&self, key: String, failure: ResourceFailure) {
        let slot = Slot::Failed(failure);
        if NetLoader::cacheable_in_shared(&slot) {
            self.insert(key, slot);
        }
    }

    fn get(&self, key: &str) -> Option<Slot> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(key).cloned()
    }

    pub(crate) fn holds(&self, key: &str) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(key)
    }

    fn insert(&self, key: String, slot: Slot) {
        const MAX_SHARED_CACHE_ENTRIES: usize = 4096;
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() < MAX_SHARED_CACHE_ENTRIES || guard.contains_key(&key) {
            guard.insert(key, slot);
        }
    }
}

/// Fetch budgets and prefetch width for HTTP(S) documents and subresources.
///
/// Every HTTP fetch is bounded. The document has its own budget; subresources
/// share a per-page budget, and each one has a smaller individual budget so a
/// single stalled peer cannot consume the whole page. When either expires the
/// resource is recorded as [`ResourceFailureReason::Deadline`] and the page
/// still renders with that use site unloaded. Values above 24 hours are clamped
/// to that bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkPolicy {
    /// Whole-document fetch budget, including redirects. Default 30 s.
    pub document_timeout: Duration,
    /// One subresource fetch budget, including redirects. Default 10 s.
    pub resource_timeout: Duration,
    /// Wall-clock budget for subresource fetches in one page render, measured
    /// from when that render's loader opens (after the document has been
    /// fetched). Default 45 s.
    ///
    /// Time spent in scripts, style, or layout before a fetch consumes what
    /// remains. Once it expires, every remaining subresource is recorded as
    /// [`ResourceFailureReason::Deadline`] without opening a connection. A
    /// headed host that opens a new loader for a later snapshot gets a fresh
    /// budget; the deadline bounds one render, not the page's lifetime.
    pub page_deadline: Duration,
    /// Maximum concurrent prefetch connections. Clamped to 1–16. Default 6.
    pub prefetch_workers: usize,
}

impl NetworkPolicy {
    /// Largest worker count [`Self::prefetch_workers`] can select.
    pub const MAX_PREFETCH_WORKERS: usize = 16;

    /// The configured worker count clamped to a usable range.
    #[must_use]
    pub fn workers(self) -> usize {
        self.prefetch_workers.clamp(1, Self::MAX_PREFETCH_WORKERS)
    }
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self {
            document_timeout: Duration::from_secs(30),
            resource_timeout: Duration::from_secs(10),
            page_deadline: Duration::from_secs(45),
            prefetch_workers: 6,
        }
    }
}

/// Upper bound on any configured budget. Longer values are treated as this
/// bound, which keeps `Instant` arithmetic and socket deadlines total.
const MAX_FETCH_BUDGET: Duration = Duration::from_hours(24);

/// HTTP sibling of the filesystem page loader.
///
/// A read returns only after its reference is resolved: either the bytes are
/// cached, the fetch finished, or the typed failure was recorded. Independent
/// references can be fetched ahead of the ordered read loop through
/// [`PageLoader::prefetch`]; the cache, keys, and content-type decisions are the
/// same ones a synchronous read uses.
type ParsedSheetCacheKey = (Option<String>, u64, usize);
type ParsedSheetCacheEntry = (String, Arc<ae_css::Stylesheet>);

/// FNV-1a 64-bit hash used only to index `NetLoader::parsed_sheets` (verified
/// by exact string equality on lookup).
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[derive(Debug)]
pub(crate) struct NetLoader {
    base: Url,
    partition: NetworkPartitionKey,
    policy: NetworkPolicy,
    /// Expiry of the shared per-page subresource budget.
    deadline: std::cell::Cell<Instant>,
    client: RefCell<HttpClient>,
    /// Worker clients kept between prefetch phases so their connection pools
    /// survive; only prefetch threads ever borrow one.
    workers: RefCell<Vec<HttpClient>>,
    /// Modules whose imports a prefetch has followed or is about to.
    followed_modules: RefCell<HashSet<String>>,
    cache: RefCell<HashMap<String, Slot>>,
    parsed_sheets: RefCell<HashMap<ParsedSheetCacheKey, ParsedSheetCacheEntry>>,
    shared_cache: Option<SharedSubresourceCache>,
    failures: RefCell<Vec<ResourceFailure>>,
    /// When `true`, cache misses never perform synchronous network I/O on the
    /// render thread; instead they record pending misses for the background
    /// progressive fetcher.
    non_blocking: bool,
}

/// Fetch §2.2.2, forbidden request headers controlled by the transport.
fn script_header_allowed(name: &str, value: &str) -> bool {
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

impl NetLoader {
    /// Fetch §§4.1, 4.4 and 4.6. HTTP errors are responses, transport errors reject.
    pub(crate) fn fetch_for_script(
        &self,
        input: &ae_runtime::HostFetchRequest,
    ) -> Result<ae_runtime::HostFetchResponse, String> {
        let mut request = FetchRequest::get(&input.url, self.partition.clone());
        request.client_origin = Some(self.base.origin());
        request.method.clone_from(&input.method);
        request.body.clone_from(&input.body);
        request.include_credentials = input.credentials != "omit";
        request.redirect_mode = match input.redirect.as_str() {
            "error" => ae_net::client::RedirectMode::Error,
            "manual" => ae_net::client::RedirectMode::Manual,
            _ => ae_net::client::RedirectMode::Follow,
        };
        for (name, value) in &input.headers {
            let lower = name.to_ascii_lowercase();
            if script_header_allowed(&lower, value) {
                request
                    .headers
                    .append_str(&lower, value)
                    .map_err(|err| err.to_string())?;
            }
        }
        let mut client = self
            .client
            .try_borrow_mut()
            .map_err(|err| err.to_string())?;
        client.timeouts.total = Some(self.next_budget().ok_or("Page fetch deadline exceeded")?);
        let response = if input.mode == "same-origin" {
            client.fetch_same_origin(&request, &self.base)
        } else {
            client.fetch(&request)
        }
        .map_err(|err| err.to_string())?;
        let headers = response
            .headers
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "set-cookie" | "set-cookie2"))
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    value.as_bytes().iter().copied().map(char::from).collect(),
                )
            })
            .collect();
        Ok(ae_runtime::HostFetchResponse {
            redirected: response.redirected || response.url != input.url,
            status: response.status,
            status_text: response.status_text,
            url: response.url,
            headers,
            body: response.body,
        })
    }

    /// Loader whose base is `document_url`.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the URL is not an `http` or `https` URL
    /// with a tuple origin, or when the HTTP client cannot be built.
    #[allow(dead_code)]
    pub(crate) fn open(document_url: &str, policy: NetworkPolicy) -> Result<Self, NetworkError> {
        Self::open_with(document_url, policy, None)
    }

    /// Loader whose base is `document_url`, optionally backed by a shared
    /// cross-repaint subresource cache.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the URL is not an `http` or `https` URL
    /// with a tuple origin, or when the HTTP client cannot be built.
    pub(crate) fn open_with(
        document_url: &str,
        policy: NetworkPolicy,
        shared_cache: Option<SharedSubresourceCache>,
    ) -> Result<Self, NetworkError> {
        Self::open_with_client(document_url, policy, shared_cache, None)
    }

    /// Loader whose base is `document_url`, optionally seeded with an already-warm
    /// [`HttpClient`] from the main document fetch so subresources reuse its TLS/H2 pool.
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the URL is not an `http` or `https` URL
    /// with a tuple origin, or when the HTTP client cannot be built.
    pub(crate) fn open_with_client(
        document_url: &str,
        policy: NetworkPolicy,
        shared_cache: Option<SharedSubresourceCache>,
        initial_client: Option<HttpClient>,
    ) -> Result<Self, NetworkError> {
        let base = parse_http_url(document_url)?;
        let (client, partition) = session_for(&base, policy.resource_timeout)?;
        let mut workers = Vec::new();
        if let Some(mut warm) = initial_client {
            warm.timeouts = bounded_timeouts(policy.resource_timeout);
            workers.push(warm);
        }
        let now = Instant::now();
        // An absurd policy (`Duration::MAX`) must not overflow `Instant`; it
        // becomes effectively unbounded rather than a panic.
        let deadline = now
            .checked_add(policy.page_deadline.min(MAX_FETCH_BUDGET))
            .unwrap_or_else(|| now + MAX_FETCH_BUDGET);
        Ok(Self {
            base,
            partition,
            policy,
            deadline: std::cell::Cell::new(deadline),
            client: RefCell::new(client),
            workers: RefCell::new(workers),
            followed_modules: RefCell::new(HashSet::new()),
            cache: RefCell::new(HashMap::new()),
            parsed_sheets: RefCell::new(HashMap::new()),
            shared_cache,
            failures: RefCell::new(Vec::new()),
            non_blocking: false,
        })
    }

    /// Configures whether cache misses avoid synchronous network I/O on the
    /// render thread (used by progressive non-blocking rendering).
    pub(crate) fn set_non_blocking(&mut self, non_blocking: bool) {
        self.non_blocking = non_blocking;
    }

    fn record(&self, failure: ResourceFailure) {
        let Ok(mut failures) = self.failures.try_borrow_mut() else {
            return;
        };
        if !failures.contains(&failure) {
            failures.push(failure);
        }
    }

    /// Budget for the next fetch: the smaller of the per-resource limit and
    /// what remains of the page budget, or `None` when the page budget expired.
    fn next_budget(&self) -> Option<Duration> {
        let remaining = self
            .deadline
            .get()
            .saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        Some(self.policy.resource_timeout.min(remaining))
    }

    fn load(&self, href: &str) -> Result<ReadyBody, ResourceFailure> {
        let key = match resolve_reference(&self.base, href) {
            Ok(key) => key,
            Err(failure) => {
                self.record(failure.clone());
                return Err(failure);
            }
        };
        if key.starts_with("data:") {
            let (mime, body) =
                ae_runtime::dom::replaced::parse_data_url_bytes(&key).map_err(|msg| {
                    let failure = ResourceFailure::new(
                        href,
                        Some(key.clone()),
                        ResourceFailureReason::Unresolvable(msg.to_owned()),
                    );
                    self.record(failure.clone());
                    failure
                })?;
            return Ok(ReadyBody {
                content_type: Some(mime),
                body,
                final_url: key,
            });
        }
        if let Some(hit) = self.cached(&key) {
            // A prefetched failure is recorded when, and only when, the use
            // site asks for it, so the record keeps the authored reference.
            if let Err(failure) = &hit {
                self.record(ResourceFailure::new(
                    href,
                    Some(key.clone()),
                    failure.reason.clone(),
                ));
            }
            return hit;
        }
        if self.non_blocking {
            if let Some(shared) = &self.shared_cache {
                shared.record_pending_miss(key.clone());
            }
            return Err(ResourceFailure::new(
                href,
                Some(key),
                ResourceFailureReason::Deadline,
            ));
        }
        let Some(budget) = self.next_budget() else {
            let failure = ResourceFailure::new(href, Some(key), ResourceFailureReason::Deadline);
            self.record(failure.clone());
            return Err(failure);
        };
        let outcome = match self.client.try_borrow_mut() {
            Ok(mut client) => fetch_body(&mut client, &self.partition, href, &key, budget),
            Err(_) => Err(ResourceFailure::new(
                href,
                Some(key.clone()),
                ResourceFailureReason::Transport("loader is already fetching".to_owned()),
            )),
        };
        match outcome {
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

    /// Fetches independent references, and the graphs of `modules`, with a bounded
    /// worker pool.
    ///
    /// References that do not resolve are left for the ordered read, which
    /// records their typed resolution failure at the use site. Results and
    /// failures are merged into the same cache a synchronous read uses, so the
    /// later `read_*` calls stay ordered and decide content-type acceptance
    /// exactly as before.
    fn prefetch_parallel(&self, hrefs: &[String], modules: &[String]) {
        if hrefs.is_empty() && modules.is_empty() {
            return;
        }
        if self.non_blocking {
            if let Some(shared) = &self.shared_cache {
                for key in self.uncached_keys(hrefs.iter().chain(modules)) {
                    shared.record_pending_miss(key);
                }
            }
            return;
        }
        // A prefetch starts a fresh network window. The page budget bounds time
        // spent fetching, not script, style, or layout time: a page whose
        // scripts run for a minute must not lose its stylesheets because of it.
        self.deadline.set(
            Instant::now()
                .checked_add(self.policy.page_deadline.min(MAX_FETCH_BUDGET))
                .unwrap_or_else(|| Instant::now() + MAX_FETCH_BUDGET),
        );
        let mut jobs = self.module_jobs(modules);
        let module_keys: HashSet<String> = jobs.iter().map(|job| job.key.clone()).collect();
        jobs.extend(
            self.uncached_keys(hrefs)
                .into_iter()
                .filter(|key| !module_keys.contains(key))
                .map(|key| Job {
                    key,
                    module_depth: None,
                }),
        );
        self.run_jobs(jobs);
    }

    /// Follows the graphs of `roots` through the modules already cached and
    /// returns the ones that have to be fetched. Each module is followed once.
    fn module_jobs(&self, roots: &[String]) -> Vec<Job> {
        let Ok(mut followed) = self.followed_modules.try_borrow_mut() else {
            return Vec::new();
        };
        let mut jobs = Vec::new();
        let mut frontier: VecDeque<(String, usize)> = roots
            .iter()
            .filter_map(|href| resolve_reference(&self.base, href).ok())
            .filter(|key| !key.starts_with("data:"))
            .map(|key| (key, 0))
            .collect();
        let mut visited = 0;
        while let Some((key, depth)) = frontier.pop_front() {
            if visited == MAX_WAVE_MODULES {
                break;
            }
            if !followed.insert(key.clone()) {
                continue;
            }
            visited += 1;
            match self.cached(&key) {
                Some(Ok(body)) if depth < MAX_MODULE_DEPTH => {
                    let imports = module_imports(&key, &body);
                    frontier.extend(imports.into_iter().map(|import| (import, depth + 1)));
                }
                Some(_) => {}
                None => jobs.push(Job {
                    key,
                    module_depth: Some(depth),
                }),
            }
        }
        jobs
    }

    /// Runs one prefetch wave and merges what it fetched into the cache.
    fn run_jobs(&self, jobs: Vec<Job>) {
        if jobs.is_empty() {
            return;
        }
        let Ok(mut clients) = self.workers.try_borrow_mut() else {
            return;
        };
        let held = if jobs.iter().any(|job| job.module_depth.is_some())
            && let Ok(cache) = self.cache.try_borrow()
        {
            cache.keys().cloned().collect()
        } else {
            HashSet::new()
        };
        let wave = Wave {
            partition: &self.partition,
            policy: self.policy,
            deadline: self.deadline.get(),
            held,
            shared: self.shared_cache.as_ref(),
        };
        let fetched = {
            let _wait_span = ae_base::phase_trace::span(ae_base::phase_trace::Phase::FetchWait);
            run_wave(jobs, &mut clients, wave)
        };
        let (Ok(mut cache), Ok(mut followed)) = (
            self.cache.try_borrow_mut(),
            self.followed_modules.try_borrow_mut(),
        ) else {
            return;
        };
        for Fetched {
            key,
            slot,
            is_module,
        } in fetched
        {
            if let Some(shared) = &self.shared_cache
                && Self::cacheable_in_shared(&slot)
            {
                shared.insert(key.clone(), slot.clone());
            }
            if is_module {
                followed.insert(key.clone());
            }
            cache.entry(key).or_insert(slot);
        }
    }

    fn cacheable_in_shared(slot: &Slot) -> bool {
        match slot {
            Slot::Ready { .. } => true,
            Slot::Failed(failure) => !matches!(
                failure.reason,
                ResourceFailureReason::Deadline | ResourceFailureReason::Transport(_)
            ),
        }
    }

    /// Resolves `hrefs`, de-duplicates, and keeps only keys not already cached.
    fn uncached_keys<'a>(&self, hrefs: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        let Ok(cache) = self.cache.try_borrow() else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut keys = Vec::new();
        for href in hrefs {
            let Ok(key) = resolve_reference(&self.base, href) else {
                continue;
            };
            if key.starts_with("data:")
                || cache.contains_key(&key)
                || self
                    .shared_cache
                    .as_ref()
                    .is_some_and(|shared| shared.holds(&key))
                || !seen.insert(key.clone())
            {
                continue;
            }
            keys.push(key);
        }
        keys
    }

    fn cached(&self, key: &str) -> Option<Result<ReadyBody, ResourceFailure>> {
        if let Ok(cache) = self.cache.try_borrow()
            && let Some(slot) = cache.get(key)
        {
            return Some(match slot {
                Slot::Ready {
                    content_type,
                    body,
                    final_url,
                } => Ok(ReadyBody {
                    content_type: content_type.clone(),
                    body: body.clone(),
                    final_url: final_url.clone(),
                }),
                Slot::Failed(failure) => Err(failure.clone()),
            });
        }
        let slot = self.shared_cache.as_ref()?.get(key)?;
        if let Ok(mut cache) = self.cache.try_borrow_mut() {
            cache.insert(key.to_owned(), slot.clone());
        }
        Some(match slot {
            Slot::Ready {
                content_type,
                body,
                final_url,
            } => Ok(ReadyBody {
                content_type,
                body,
                final_url,
            }),
            Slot::Failed(failure) => Err(failure),
        })
    }

    fn store_ready(&self, key: &str, body: &ReadyBody) {
        let slot = Slot::from(body.clone());
        if let Some(shared) = &self.shared_cache {
            shared.insert(key.to_owned(), slot.clone());
        }
        let Ok(mut cache) = self.cache.try_borrow_mut() else {
            return;
        };
        cache.insert(key.to_owned(), slot);
    }

    fn store_failed(&self, key: &str, failure: &ResourceFailure) {
        let slot = Slot::Failed(failure.clone());
        if let Some(shared) = &self.shared_cache
            && Self::cacheable_in_shared(&slot)
        {
            shared.insert(key.to_owned(), slot.clone());
        }
        let Ok(mut cache) = self.cache.try_borrow_mut() else {
            return;
        };
        cache.insert(key.to_owned(), slot);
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

#[derive(Clone)]
pub(crate) struct ReadyBody {
    pub(crate) content_type: Option<String>,
    pub(crate) body: Vec<u8>,
    pub(crate) final_url: String,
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

    fn sheet_base_url(&self, href: &str) -> Option<String> {
        let key = resolve_reference(&self.base, href).ok()?;
        if let Some(Ok(body)) = self.cached(&key) {
            return Some(body.final_url);
        }
        Some(key)
    }

    fn resolve_sheet_url(&self, sheet_url: &str, href: &str) -> Option<String> {
        let trimmed = href.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        if trimmed.split_once(':').is_some_and(|(scheme, _)| {
            matches!(
                scheme.to_ascii_lowercase().as_str(),
                "data" | "blob" | "javascript" | "about"
            )
        }) {
            return None;
        }
        let base = Url::parse_with_base(sheet_url, Some(&self.base)).ok()?;
        Url::parse_with_base(trimmed, Some(&base))
            .ok()
            .map(|url| url.serialize(true))
    }

    fn load(&mut self, request: &LinkRequest) -> Option<String> {
        self.read_text(&request.href)
    }

    fn cached_parsed_stylesheet(
        &self,
        base_url: Option<&str>,
        text: &str,
    ) -> Option<Arc<ae_css::Stylesheet>> {
        let key = (
            base_url.map(str::to_owned),
            fnv1a_64(text.as_bytes()),
            text.len(),
        );
        let cache = self.parsed_sheets.try_borrow().ok()?;
        let (stored_text, sheet) = cache.get(&key)?;
        (stored_text == text).then(|| Arc::clone(sheet))
    }

    fn store_parsed_stylesheet(
        &mut self,
        base_url: Option<&str>,
        text: &str,
        sheet: &Arc<ae_css::Stylesheet>,
    ) {
        const MAX_PARSED_SHEETS: usize = 256;
        let Ok(mut cache) = self.parsed_sheets.try_borrow_mut() else {
            return;
        };
        if cache.len() >= MAX_PARSED_SHEETS {
            return;
        }
        let key = (
            base_url.map(str::to_owned),
            fnv1a_64(text.as_bytes()),
            text.len(),
        );
        cache.insert(key, (text.to_owned(), Arc::clone(sheet)));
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

    fn read_decoded_image(&self, key: &str) -> Option<Arc<ae_raster::scene::Image>> {
        self.shared_cache.as_ref()?.get_decoded_image(key)
    }

    fn read_subdocument(&self, href: &str) -> Option<super::page_loader::SubdocumentLoad> {
        let resolved = match resolve_reference(&self.base, href) {
            Ok(url) => url,
            Err(failure) => {
                self.record(failure);
                return None;
            }
        };
        if self.non_blocking {
            return None;
        }
        let Some(budget) = self.next_budget() else {
            self.record(ResourceFailure::new(
                href,
                Some(resolved),
                ResourceFailureReason::Deadline,
            ));
            return None;
        };
        let budget = self.policy.document_timeout.min(budget);
        let fetched = match fetch_document_with(&resolved, budget) {
            Ok(fetched) => fetched,
            Err(error) => {
                self.record(ResourceFailure::new(
                    href,
                    Some(resolved),
                    subdocument_reason(error),
                ));
                return None;
            }
        };
        Some(super::page_loader::SubdocumentLoad {
            html: fetched.html,
            document_dir: None,
            document_url: Some(fetched.final_url),
        })
    }

    fn prefetch_with_modules(&self, hrefs: &[String], modules: &[String]) {
        self.prefetch_parallel(hrefs, modules);
    }

    fn prefetch_module(&self, url: &str) {
        // The network window stays the one that the page's last prefetch opened:
        // a page that keeps importing must not extend it for ever.
        if !self.non_blocking {
            self.run_jobs(self.module_jobs(&[url.to_owned()]));
        }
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

    fn collect_sheets_with_overrides(
        &mut self,
        document: &ae_dom::Document,
        overrides: &std::collections::HashMap<ae_base::NodeSlot, String>,
    ) -> Result<ae_runtime::dom::stylesheets::CollectedStyles, ae_dom::DomError> {
        ae_runtime::dom::stylesheets::collect_stylesheets_with_overrides(document, self, overrides)
    }
}

/// Fetches the main resource, checks status and content type, and decodes it.
///
/// # Errors
/// Returns [`NetworkError`] when the URL is not fetchable HTML, the status is
/// not successful, or the transport fails. Redirects are followed by the client.
/// The returned [`FetchedDocument::final_url`] is the URL after those redirects.
pub fn fetch_document(url: &str) -> Result<FetchedDocument, NetworkError> {
    fetch_document_with(url, NetworkPolicy::default().document_timeout)
}

/// Fetches the main resource under an explicit overall deadline.
///
/// The budget bounds DNS, connect, TLS, redirects, response headers, and the
/// body. An expired budget is [`NetworkError::Timeout`] and is never retried.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-HTML response, a transport failure, or an expired budget.
pub fn fetch_document_with(url: &str, budget: Duration) -> Result<FetchedDocument, NetworkError> {
    fetch_document_with_client(url, budget).map(|(doc, _)| doc)
}

/// Fetches the main resource under an explicit overall deadline and returns the
/// warm [`HttpClient`] so subsequent subresource fetches can reuse its pool.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-HTML response, a transport failure, or an expired budget.
pub(crate) fn fetch_document_with_client(
    url: &str,
    budget: Duration,
) -> Result<(FetchedDocument, HttpClient), NetworkError> {
    let parsed = parse_http_url(url)?;
    let (mut client, partition) = session_for(&parsed, budget)?;
    let mut nav_request = FetchRequest::get(&parsed.serialize(true), partition);
    nav_request.is_top_level_navigation = true;
    let response = client
        .fetch(&nav_request)
        .map_err(|error| map_client(&parsed.href(), error))?;
    if !(200..300).contains(&response.status) {
        return Err(NetworkError::Status {
            url: response.url,
            status: response.status,
        });
    }
    let content_type = require_html(&response)?;
    let html = decode_document(&response.body, &content_type);
    Ok((
        FetchedDocument {
            html,
            final_url: response.url,
            status: response.status,
            content_type,
            redirect_chain: response.redirect_chain,
        },
        client,
    ))
}

/// Fetches a document for top-level navigation and returns a typed
/// [`ae_embed::navigation::NavigationFailure`] on error (including any decoded
/// HTML error page body on non-2xx HTTP statuses).
///
/// # Errors
/// Returns a typed [`ae_embed::navigation::NavigationFailure`] constructed at
/// the source (network, HTTP error status, or content decoding / MIME error).
pub fn fetch_document_navigation(
    url: &str,
    budget: Duration,
) -> Result<FetchedDocument, ae_embed::navigation::NavigationFailure> {
    let parsed = parse_http_url(url).map_err(|err| with_url(err.to_navigation_failure(), url))?;
    let (mut client, partition) =
        session_for(&parsed, budget).map_err(|err| with_url(err.to_navigation_failure(), url))?;
    let mut nav_request = FetchRequest::get(&parsed.serialize(true), partition);
    nav_request.is_top_level_navigation = true;
    let response = client.fetch(&nav_request).map_err(|error| {
        with_url(
            map_client(&parsed.href(), error).to_navigation_failure(),
            url,
        )
    })?;
    if !(200..300).contains(&response.status) {
        let content_type = content_type_of(&response);
        let error_body_html = content_type
            .as_deref()
            .and_then(MimeType::parse)
            .filter(is_html_document)
            .map(|_| decode_document(&response.body, content_type.as_deref().unwrap_or("")));
        return Err(ae_embed::navigation::NavigationFailure::HttpErrorStatus {
            url: response.url,
            status: response.status,
            content_type,
            error_body_html,
        });
    }
    let content_type = require_html(&response)
        .map_err(|err| with_url(err.to_navigation_failure(), &response.url))?;
    let html = decode_document(&response.body, &content_type);
    Ok(FetchedDocument {
        html,
        final_url: response.url,
        status: response.status,
        content_type,
        redirect_chain: response.redirect_chain,
    })
}

/// Fetches a form `POST` document and returns a typed
/// [`ae_embed::navigation::NavigationFailure`] on error.
///
/// Spec: WHATWG HTML §4.10.22.3 step 26 & RFC 9110 §9.2.2 — non-idempotent
/// `POST` requests are never retried implicitly on transport or timeout errors.
///
/// # Errors
/// Returns a typed [`ae_embed::navigation::NavigationFailure`] on transport,
/// HTTP error status, or content decoding / MIME failure.
pub fn fetch_document_post_navigation(
    url: &str,
    body: &[u8],
    content_type: &str,
    budget: Duration,
) -> Result<FetchedDocument, ae_embed::navigation::NavigationFailure> {
    use ae_net::headers::{HeaderName, HeaderValue};
    let parsed = parse_http_url(url).map_err(|err| with_url(err.to_navigation_failure(), url))?;
    let (mut client, partition) =
        session_for(&parsed, budget).map_err(|err| with_url(err.to_navigation_failure(), url))?;
    let mut request = FetchRequest::get(&parsed.serialize(true), partition);
    request.is_top_level_navigation = true;
    "POST".clone_into(&mut request.method);
    request.body = body.to_vec();
    let name = HeaderName::new("content-type").map_err(|error| {
        ae_embed::navigation::NavigationFailure::Network {
            kind: ae_embed::navigation::NetworkFailureKind::Protocol,
            url: url.to_owned(),
            detail: error.to_string(),
        }
    })?;
    let value = HeaderValue::from_str_value(content_type).map_err(|error| {
        ae_embed::navigation::NavigationFailure::Network {
            kind: ae_embed::navigation::NetworkFailureKind::Protocol,
            url: url.to_owned(),
            detail: error.to_string(),
        }
    })?;
    request.headers.set(name, value);
    let response = client.fetch(&request).map_err(|error| {
        with_url(
            map_client(&parsed.href(), error).to_navigation_failure(),
            url,
        )
    })?;
    if !(200..300).contains(&response.status) {
        let resp_ct = content_type_of(&response);
        let error_body_html = resp_ct
            .as_deref()
            .and_then(MimeType::parse)
            .filter(is_html_document)
            .map(|_| decode_document(&response.body, resp_ct.as_deref().unwrap_or("")));
        return Err(ae_embed::navigation::NavigationFailure::HttpErrorStatus {
            url: response.url,
            status: response.status,
            content_type: resp_ct,
            error_body_html,
        });
    }
    let response_type = require_html(&response)
        .map_err(|err| with_url(err.to_navigation_failure(), &response.url))?;
    let html = decode_document(&response.body, &response_type);
    Ok(FetchedDocument {
        html,
        final_url: response.url,
        status: response.status,
        content_type: response_type,
        redirect_chain: response.redirect_chain,
    })
}

fn with_url(
    mut failure: ae_embed::navigation::NavigationFailure,
    fallback_url: &str,
) -> ae_embed::navigation::NavigationFailure {
    match &mut failure {
        ae_embed::navigation::NavigationFailure::Network { url, .. }
        | ae_embed::navigation::NavigationFailure::Content { url, .. }
        | ae_embed::navigation::NavigationFailure::PageScript { url, .. }
        | ae_embed::navigation::NavigationFailure::Paint { url, .. }
        | ae_embed::navigation::NavigationFailure::RendererLoss { url, .. }
            if url.is_empty() =>
        {
            fallback_url.clone_into(url);
        }
        _ => {}
    }
    failure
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
    let (mut client, partition) = session_for(&parsed, NetworkPolicy::default().document_timeout)?;
    let mut request = FetchRequest::get(&parsed.serialize(true), partition);
    request.is_top_level_navigation = true;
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
        redirect_chain: response.redirect_chain,
    })
}

thread_local! {
    /// Warm, SPEC §6-partitioned HTTP client reused across embedder script
    /// `fetch()` and dynamic script loads on the same thread so repeated RSC /
    /// chunk requests reuse pooled TLS/HTTP/2 connections and the platform
    /// verifier instead of paying a cold handshake per request.
    static SHARED_SCRIPT_HTTP_CLIENT: RefCell<Option<HttpClient>> = const { RefCell::new(None) };
}

fn with_shared_script_client<T>(
    timeout: Duration,
    f: impl FnOnce(&mut HttpClient) -> Result<T, NetworkError>,
) -> Result<T, NetworkError> {
    SHARED_SCRIPT_HTTP_CLIENT.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_none() {
            *guard = Some(new_client(timeout)?);
        }
        let Some(client) = guard.as_mut() else {
            return Err(NetworkError::Transport(
                "script HTTP client unavailable".to_owned(),
            ));
        };
        client.timeouts = bounded_timeouts(timeout);
        f(client)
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
    let partition = NetworkPartitionKey::from_urls(StoragePartitionId::new(0), &parsed, &parsed)
        .ok_or_else(|| NetworkError::Partition(parsed.href()))?;
    let response =
        with_shared_script_client(NetworkPolicy::default().document_timeout, |client| {
            client
                .fetch(&FetchRequest::get(&parsed.serialize(true), partition))
                .map_err(|error| map_client(&parsed.href(), error))
        })?;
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

/// Executes one script-initiated `fetch()` / `XMLHttpRequest` against
/// `document_url`'s origin policy (WHATWG Fetch §§4.1, 4.4, 4.6).
///
/// Shares a SPEC §6-partitioned warm [`HttpClient`] per thread so multi-request
/// SPA navigations (such as Next.js RSC payloads and prefetches) reuse pooled
/// TLS/HTTP/2 connections while keeping identical redirect, credential,
/// header-filtering, and `Set-Cookie` stripping semantics with headless renders.
///
/// # Errors
/// Returns a string error for invalid URLs, disallowed schemes, or transport
/// failures (HTTP error statuses are returned as normal responses).
pub fn fetch_for_script_url(
    document_url: &str,
    input: &ae_runtime::HostFetchRequest,
) -> Result<ae_runtime::HostFetchResponse, String> {
    let base = parse_http_url(document_url).map_err(|err| err.to_string())?;
    let partition = NetworkPartitionKey::from_urls(StoragePartitionId::new(0), &base, &base)
        .ok_or_else(|| NetworkError::Partition(base.href()).to_string())?;
    let mut request = FetchRequest::get(&input.url, partition);
    request.client_origin = Some(base.origin());
    request.method.clone_from(&input.method);
    request.body.clone_from(&input.body);
    request.include_credentials = input.credentials != "omit";
    request.redirect_mode = match input.redirect.as_str() {
        "error" => ae_net::client::RedirectMode::Error,
        "manual" => ae_net::client::RedirectMode::Manual,
        _ => ae_net::client::RedirectMode::Follow,
    };
    for (name, value) in &input.headers {
        let lower = name.to_ascii_lowercase();
        if script_header_allowed(&lower, value) {
            request
                .headers
                .append_str(&lower, value)
                .map_err(|err| err.to_string())?;
        }
    }
    let timeout = NetworkPolicy::default().resource_timeout;
    let response = with_shared_script_client(timeout, |client| {
        let outcome = if input.mode == "same-origin" {
            client.fetch_same_origin(&request, &base)
        } else {
            client.fetch(&request)
        };
        outcome.map_err(|err| map_client(&input.url, err))
    })
    .map_err(|err| err.to_string())?;
    let headers = response
        .headers
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "set-cookie" | "set-cookie2"))
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                value.as_bytes().iter().copied().map(char::from).collect(),
            )
        })
        .collect();
    Ok(ae_runtime::HostFetchResponse {
        redirected: response.redirected || response.url != input.url,
        status: response.status,
        status_text: response.status_text,
        url: response.url,
        headers,
        body: response.body,
    })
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
    if matches!(url.scheme(), "data") {
        let serialized = url.serialize(true);
        return Ok(serialized);
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ResourceFailure::new(
            href,
            Some(url.serialize(true)),
            ResourceFailureReason::UnsupportedScheme(url.scheme().to_owned()),
        ));
    }
    Ok(url.serialize(true))
}

pub(crate) fn parse_http_url(url: &str) -> Result<Url, NetworkError> {
    let parsed = Url::parse(url).map_err(|error| NetworkError::InvalidUrl(error.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(NetworkError::UnsupportedScheme(parsed.scheme().to_owned()));
    }
    Ok(parsed)
}

pub(crate) fn session_for(
    url: &Url,
    budget: Duration,
) -> Result<(HttpClient, NetworkPartitionKey), NetworkError> {
    let partition = NetworkPartitionKey::from_urls(StoragePartitionId::new(0), url, url)
        .ok_or_else(|| NetworkError::Partition(url.href()))?;
    let client = new_client(budget)?;
    Ok((client, partition))
}

fn bounded_timeouts(budget: Duration) -> Timeouts {
    let budget = budget.min(MAX_FETCH_BUDGET);
    Timeouts {
        connect: budget,
        read: budget,
        write: budget,
        total: Some(budget),
    }
}

/// Builds a client whose stage and total budgets cannot exceed `budget`.
pub(crate) fn new_client(budget: Duration) -> Result<HttpClient, NetworkError> {
    let mut client = HttpClient::new(user_agent())
        .map_err(|error| NetworkError::Transport(error.to_string()))?;
    client.timeouts = bounded_timeouts(budget);
    Ok(client)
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

/// Fetches one subresource with `budget` bounding every stage and the total.
pub(crate) fn fetch_body(
    client: &mut HttpClient,
    partition: &NetworkPartitionKey,
    reference: &str,
    url: &str,
    budget: Duration,
) -> Result<ReadyBody, ResourceFailure> {
    client.timeouts.total = Some(budget);
    let mut request = FetchRequest::get(url, partition.clone());
    request.client_origin = Some(partition.origin.clone());
    let response = client
        .fetch(&request)
        .map_err(|error| transport_failure(reference, error))?;
    if !(200..300).contains(&response.status) {
        return Err(ResourceFailure::new(
            reference,
            Some(response.url),
            ResourceFailureReason::HttpStatus(response.status),
        ));
    }
    Ok(ReadyBody {
        content_type: content_type_of(&response),
        body: response.body,
        final_url: response.url,
    })
}

fn transport_failure(url: &str, error: ClientError) -> ResourceFailure {
    let reason = match error {
        ClientError::Timeout(_) => ResourceFailureReason::Deadline,
        ClientError::UnsupportedScheme(scheme) => ResourceFailureReason::UnsupportedScheme(scheme),
        ClientError::InvalidUrl(message) => ResourceFailureReason::Unresolvable(message),
        other => ResourceFailureReason::Transport(other.to_string()),
    };
    ResourceFailure::new(url, Some(url.to_owned()), reason)
}

/// Maps a subdocument fetch error onto the page's resource-failure record.
fn subdocument_reason(error: NetworkError) -> ResourceFailureReason {
    match error {
        NetworkError::Status { status, .. } => ResourceFailureReason::HttpStatus(status),
        NetworkError::ContentType { content_type, .. } => {
            ResourceFailureReason::ContentType(content_type)
        }
        NetworkError::UnsupportedScheme(scheme) => ResourceFailureReason::UnsupportedScheme(scheme),
        NetworkError::Timeout { .. } => ResourceFailureReason::Deadline,
        other => ResourceFailureReason::Transport(other.to_string()),
    }
}

fn map_client(url: &str, error: ClientError) -> NetworkError {
    match error {
        ClientError::Timeout(stage) => NetworkError::Timeout {
            url: url.to_owned(),
            stage,
        },
        ClientError::UnsupportedScheme(scheme) => NetworkError::UnsupportedScheme(scheme),
        ClientError::InvalidUrl(message) => NetworkError::InvalidUrl(message),
        ClientError::RedirectLimit => NetworkError::RedirectLimit {
            url: url.to_owned(),
        },
        ClientError::RedirectBlocked => NetworkError::RedirectBlocked {
            url: url.to_owned(),
        },
        ClientError::BlockedByReputation => NetworkError::BlockedByReputation {
            url: url.to_owned(),
        },
        ClientError::Tls(err) => NetworkError::Tls {
            url: url.to_owned(),
            detail: err.to_string(),
        },
        ClientError::ContentDecoding(detail) => NetworkError::ContentDecoding {
            url: url.to_owned(),
            detail,
        },
        ClientError::Http1(err) => NetworkError::Protocol {
            url: url.to_owned(),
            detail: err.to_string(),
        },
        ClientError::Http2(err) => NetworkError::Protocol {
            url: url.to_owned(),
            detail: err.to_string(),
        },
        ClientError::Transport(detail) => NetworkError::Transport(format!("{url}: {detail}")),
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

/// Decoded source of a module response, or `None` when its type says that it is
/// not a script.
pub(crate) fn module_source(body: &ReadyBody) -> Option<String> {
    type_decision(body, script_mime).ok()?;
    Some(decode_subresource(&body.body, body.content_type.as_deref()))
}

pub(crate) fn decode_subresource(body: &[u8], content_type: Option<&str>) -> String {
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
pub(crate) fn script_mime(mime: &MimeType) -> bool {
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
    use super::{
        NetworkError, NetworkPolicy, ResourceFailureReason, fetch_document, resolve_reference,
    };
    use ae_url::Url;
    use std::time::Duration;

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
        let Err(ftp) = resolve_reference(&base, "ftp://example.com/a.css") else {
            return Err("ftp URL was accepted".into());
        };
        assert!(matches!(
            ftp.reason,
            ResourceFailureReason::UnsupportedScheme(_)
        ));
        assert_eq!(
            must_resolve(&base, "data:text/plain,hi")?,
            "data:text/plain,hi"
        );
        let Err(empty) = resolve_reference(&base, "  ") else {
            return Err("empty reference was accepted".into());
        };
        assert_eq!(empty.reason, ResourceFailureReason::Empty);
        Ok(())
    }

    #[test]
    fn data_urls_decode_css_script_and_svg_without_network() -> TestResult {
        let loader = super::NetLoader::open("https://example.com/", NetworkPolicy::default())?;
        assert_eq!(
            super::PageLoader::read_text(&loader, "data:text/css,body%7Bmargin%3A0%7D").as_deref(),
            Some("body{margin:0}")
        );
        assert_eq!(
            super::PageLoader::read_script(&loader, "data:text/javascript,window.x%3D1").as_deref(),
            Some("window.x=1")
        );
        let bytes = super::PageLoader::read_bytes(
            &loader,
            "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20width='4'%20height='4'%2F%3E",
        )
        .ok_or("svg data url failed")?;
        assert!(String::from_utf8_lossy(&bytes).contains("<svg"));
        Ok(())
    }

    #[test]
    fn network_policy_defaults_and_worker_clamp() {
        let policy = NetworkPolicy::default();
        assert_eq!(policy.document_timeout, Duration::from_secs(30));
        assert_eq!(policy.resource_timeout, Duration::from_secs(10));
        assert_eq!(policy.page_deadline, Duration::from_secs(45));
        assert_eq!(policy.prefetch_workers, 6);
        assert_eq!(policy.workers(), 6);
        assert_eq!(
            NetworkPolicy {
                prefetch_workers: 0,
                ..policy
            }
            .workers(),
            1
        );
        assert_eq!(
            NetworkPolicy {
                prefetch_workers: usize::MAX,
                ..policy
            }
            .workers(),
            NetworkPolicy::MAX_PREFETCH_WORKERS
        );
    }

    #[test]
    fn prefetch_work_queue_does_not_serialize_behind_slow_resources() -> TestResult {
        use std::collections::HashMap as StdHashMap;
        use std::sync::Arc;
        use std::time::Instant;

        let delays: Arc<StdHashMap<String, Duration>> = Arc::new(
            [
                ("/zero", Duration::from_millis(250)),
                ("/one", Duration::ZERO),
                ("/two", Duration::ZERO),
                ("/three", Duration::ZERO),
                ("/four", Duration::ZERO),
                ("/five", Duration::ZERO),
                ("/six", Duration::ZERO),
                ("/zero-slow", Duration::from_millis(250)),
            ]
            .into_iter()
            .map(|(path, delay)| (path.to_owned(), delay))
            .collect(),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let delays_srv = Arc::clone(&delays);
        let handle = std::thread::spawn(move || {
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let _ = socket.set_nonblocking(false);
                        let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
                        let delays = Arc::clone(&delays_srv);
                        std::thread::spawn(move || {
                            let target = read_target(&mut socket);
                            let delay = delays.get(&target).copied().unwrap_or(Duration::ZERO);
                            if !delay.is_zero() {
                                std::thread::sleep(delay);
                            }
                            let _ = write_response(&mut socket, 200, "text/css", "", b"ok");
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        let base = format!("http://{address}");
        let policy = NetworkPolicy {
            prefetch_workers: 6,
            ..NetworkPolicy::default()
        };
        let loader = super::NetLoader::open(&base, policy)?;
        let hrefs: Vec<String> = [
            "/zero",
            "/one",
            "/two",
            "/three",
            "/four",
            "/five",
            "/zero-slow",
            "/six",
        ]
        .into_iter()
        .map(|path| format!("{base}{path}"))
        .collect();
        let started = Instant::now();
        super::PageLoader::prefetch(&loader, &hrefs);
        let elapsed = started.elapsed();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = handle.join();
        assert!(
            elapsed < Duration::from_millis(420),
            "prefetch serialized two slow keys behind one fixed bucket: {elapsed:?}"
        );
        for href in &hrefs {
            assert!(
                super::PageLoader::read_bytes(&loader, href).is_some(),
                "prefetched key missing: {href}"
            );
        }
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
