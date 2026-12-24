//! HTTP document and subresource loader backed by [`ae_net::service::NetworkService`].
//!
//! One [`NetworkProfile`] wraps one OS-polled [`NetworkService`] reactor per
//! browser profile so document navigations, form `POST`s, redirects,
//! subresources, ES module graphs, `fetch()`, and iframes share one cookie jar,
//! one HSTS cache, and one TLS/HTTP/2 connection pool with zero per-navigation
//! `HttpClient` instances and zero extra prefetch worker threads.
//!
//! References resolve against the document's final URL with [`ae_url`]. Only
//! `http` and `https` are fetched. A non-success status, a rejected content
//! type, or a transport error becomes a [`ResourceFailure`]. The bytes are not
//! replaced with an empty sheet, a blank image, or a fallback font.
//!
//! Every fetch is bounded by a per-resource budget and a shared per-page
//! budget; an expired budget cancels the load on the reactor, records
//! [`ResourceFailureReason::Deadline`], and the page still renders.
//!
//! CSS `url()` values use the document URL, the same single base
//! [`ae_runtime::dom::stylesheets::FileLoader`] uses for offline files.
//! Stylesheet-relative bases are not a second root.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_encoding::{decode_with_bom_sniffing, determine_character_encoding};
use ae_net::address::AddressSpace;
use ae_net::client::{ClientError, RedirectMode, TimeoutStage, Timeouts};
use ae_net::headers::Headers;
use ae_net::mime::MimeType;
use ae_net::partition::NetworkPartitionKey;
use ae_net::service::{
    LoadError, LoadEvent, LoadId, LoadTransport, NetworkService, RequestDescriptor,
    RequestDestination, RequestMode, ResponseHead,
};
use ae_net::ua::{Platform, UserAgent};
use ae_paint::UrlResolver;
use ae_runtime::dom::stylesheets::{LinkRequest, StylesheetLoader};
use ae_url::Url;

use super::page_loader::{PageLoader, ResourceFailure, ResourceFailureReason, ResourceUse};
use ae_net::document_policy::DocumentPolicy;

/// Most modules one prefetch wave follows.
pub(crate) const MAX_WAVE_MODULES: usize = 256;

/// Longest static ES module import chain one wave follows.
pub(crate) const MAX_MODULE_DEPTH: usize = 16;

/// How long a collected load may run and how much it may bring back.
#[derive(Clone, Copy)]
struct FetchControl<'a> {
    deadline: Option<Instant>,
    /// Stops the load when set.
    cancel: Option<&'a AtomicBool>,
    max_bytes: usize,
}

/// How often a cancellable load looks at its flag.
const CANCEL_CHECK: Duration = Duration::from_millis(20);

/// Profile-scoped handle to a single shared [`NetworkService`] reactor.
///
/// Cloning is cheap (`Arc` clone) and keeps cookies, HSTS policy, HTTP cache,
/// and pooled TLS/HTTP/2 connections unified across navigations, subresources,
/// `fetch()`, and iframes.
#[derive(Clone)]
pub struct NetworkProfile {
    transport: Arc<dyn LoadTransport>,
    /// The reactor behind `transport`, when this process owns it.
    service: Option<Arc<NetworkService>>,
    storage_partition: StoragePartitionId,
}

impl std::fmt::Debug for NetworkProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkProfile")
            .field("storage_partition", &self.storage_partition)
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

/// Two profiles are equal when they share one transport.
impl PartialEq for NetworkProfile {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.transport, &other.transport)
            && self.storage_partition == other.storage_partition
    }
}

impl NetworkProfile {
    /// Wraps an existing [`NetworkService`] (used by tests injecting custom TLS
    /// configs or pool limits without adding `rustls` to `ae-page`).
    #[must_use]
    pub fn from_service(
        service: Arc<NetworkService>,
        storage_partition: StoragePartitionId,
    ) -> Self {
        Self {
            transport: Arc::clone(&service) as Arc<dyn LoadTransport>,
            service: Some(service),
            storage_partition,
        }
    }

    /// Wraps a transport whose [`NetworkService`] lives in another process.
    ///
    /// The other side binds each request to an origin and a storage partition,
    /// so the one named here never leaves this process.
    #[must_use]
    pub fn from_transport(transport: Arc<dyn LoadTransport>) -> Self {
        Self {
            transport,
            service: None,
            storage_partition: StoragePartitionId::new(0),
        }
    }

    /// Creates a fresh isolated profile backed by one platform-TLS
    /// [`NetworkService`] reactor.
    ///
    /// # Errors
    /// Returns [`NetworkError::Transport`] if the reactor or TLS config fails to start.
    pub fn new() -> Result<Self, NetworkError> {
        let service = NetworkService::with_platform_tls(user_agent())
            .map_err(|error| NetworkError::Transport(error.to_string()))?;
        Ok(Self::from_service(
            Arc::new(service),
            StoragePartitionId::new(0),
        ))
    }

    /// Process-wide default profile used by free functions that do not take an
    /// explicit [`NetworkProfile`].
    ///
    /// # Errors
    /// Returns [`NetworkError::Transport`] if the default reactor cannot be created.
    pub fn default_profile() -> Result<&'static Self, NetworkError> {
        static DEFAULT_PROFILE: OnceLock<Result<NetworkProfile, String>> = OnceLock::new();
        match DEFAULT_PROFILE.get_or_init(|| Self::new().map_err(|err| err.to_string())) {
            Ok(profile) => Ok(profile),
            Err(message) => Err(NetworkError::Transport(message.clone())),
        }
    }

    /// The [`NetworkService`] driving this profile's loads, or `None` when it
    /// lives in another process.
    #[must_use]
    pub fn service(&self) -> Option<&NetworkService> {
        self.service.as_deref()
    }

    /// Storage partition identifier associated with this profile.
    #[must_use]
    pub const fn storage_partition(&self) -> StoragePartitionId {
        self.storage_partition
    }

    /// Waits for the next event of load `id`, within `control`.
    fn next_event(
        rx: &mpsc::Receiver<LoadEvent>,
        control: FetchControl<'_>,
    ) -> Result<LoadEvent, ClientError> {
        let stopped = || {
            ClientError::Transport("network service stopped before response completed".to_owned())
        };
        loop {
            if control
                .cancel
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                return Err(ClientError::Transport("load cancelled".to_owned()));
            }
            let remaining = control
                .deadline
                .map(|limit| limit.saturating_duration_since(Instant::now()));
            if remaining.is_some_and(|left| left.is_zero()) {
                return Err(ClientError::Timeout(TimeoutStage::Total));
            }
            let slice = match (remaining, control.cancel) {
                (Some(left), Some(_)) => left.min(CANCEL_CHECK),
                (Some(left), None) => left,
                (None, Some(_)) => CANCEL_CHECK,
                (None, None) => return rx.recv().map_err(|_| stopped()),
            };
            match rx.recv_timeout(slice) {
                Ok(event) => return Ok(event),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(stopped()),
            }
        }
    }

    /// Executes one load on the shared reactor and collects its full response.
    fn execute(
        &self,
        desc: RequestDescriptor,
        same_origin_base: Option<&Url>,
        deadline: Option<Instant>,
    ) -> Result<ServiceResponse, ClientError> {
        let control = FetchControl {
            deadline,
            cancel: None,
            max_bytes: usize::MAX,
        };
        self.execute_with(desc, same_origin_base, control)
    }

    /// [`Self::execute`] that can be stopped from another thread and bounds the
    /// body it collects.
    fn execute_with(
        &self,
        desc: RequestDescriptor,
        same_origin_base: Option<&Url>,
        control: FetchControl<'_>,
    ) -> Result<ServiceResponse, ClientError> {
        if let Some(base) = same_origin_base {
            let parsed =
                Url::parse(&desc.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
            check_same_origin(base, &parsed)?;
        }
        let (id, rx) = self.transport.start(desc)?;
        let mut head: Option<ResponseHead> = None;
        let mut body = Vec::new();
        let mut redirect_chain = Vec::new();
        loop {
            let event = match Self::next_event(&rx, control) {
                Ok(event) => event,
                Err(error) => {
                    let _ = self.transport.cancel(id);
                    return Err(error);
                }
            };
            match event {
                LoadEvent::Redirect { next_url, .. } => {
                    if let Some(base) = same_origin_base {
                        let next = Url::parse(&next_url)
                            .map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
                        if let Err(err) = check_same_origin(base, &next) {
                            let _ = self.transport.cancel(id);
                            return Err(err);
                        }
                    }
                    redirect_chain.push(next_url);
                }
                LoadEvent::Head { head: h, .. } => {
                    head = Some(h);
                }
                LoadEvent::Data { chunk, .. } => {
                    if body.len().saturating_add(chunk.len()) > control.max_bytes {
                        let _ = self.transport.cancel(id);
                        return Err(ClientError::Transport(format!(
                            "the response is larger than {} bytes",
                            control.max_bytes
                        )));
                    }
                    // Return the consumed bytes as delivery credit: the
                    // reactor stops reading the socket once the initial
                    // credit window is spent, so without this grant any
                    // body over `DEFAULT_INITIAL_CREDIT` stalls until the
                    // navigation budget expires.
                    let consumed = chunk.len();
                    body.extend_from_slice(&chunk);
                    let _ = self.transport.credit(id, consumed);
                }
                LoadEvent::End { .. } => {
                    let head = head.ok_or_else(|| {
                        ClientError::Transport("response ended without headers".to_owned())
                    })?;
                    let redirected = !redirect_chain.is_empty();
                    return Ok(ServiceResponse {
                        address_space: head.address_space,
                        response_type: head.response_type,
                        url: head.url,
                        status: head.status,
                        status_text: head.status_text,
                        headers: head.headers,
                        body,
                        redirected,
                        redirect_chain,
                    });
                }
                LoadEvent::Failed { error, .. } => {
                    return Err(match error {
                        LoadError::Cancelled => ClientError::Transport("load cancelled".to_owned()),
                        LoadError::Client(err) => err,
                    });
                }
            }
        }
    }

    /// Runs a bounded batch of concurrent loads directly on the single shared
    /// [`NetworkService`] reactor (zero extra OS worker threads, zero
    /// `HttpClient` instances). `on_complete` receives each settled outcome and
    /// may return newly discovered follow-up jobs (e.g. ES module imports or
    /// CSS `@import`s).
    pub(crate) fn execute_batch<F>(
        &self,
        partition: &NetworkPartitionKey,
        jobs: Vec<BatchJob>,
        config: BatchConfig<'_>,
        mut on_complete: F,
    ) -> Vec<BatchResult>
    where
        F: FnMut(&BatchJob, &Result<ReadyBody, ResourceFailure>) -> Vec<BatchJob>,
    {
        let limit = config
            .max_in_flight
            .clamp(1, NetworkPolicy::MAX_PREFETCH_WORKERS);
        let mut waiting = VecDeque::from(jobs);
        let mut in_flight: Vec<InFlightLoad> = Vec::new();
        let mut completed = Vec::new();

        loop {
            if config
                .cancelled
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                for active in in_flight.drain(..) {
                    let _ = self.transport.cancel(active.id);
                }
                break;
            }
            self.admit_batch_jobs(
                partition,
                limit,
                &config,
                &mut waiting,
                &mut in_flight,
                &mut completed,
                &mut on_complete,
            );
            if in_flight.is_empty() {
                break;
            }

            let mut progressed = false;
            let now = Instant::now();
            let mut idx = 0;
            while idx < in_flight.len() {
                if let Some(outcome) =
                    drain_in_flight(&mut in_flight[idx], now, self.transport.as_ref())
                {
                    progressed = true;
                    let finished = in_flight.swap_remove(idx);
                    record_batch_completion(
                        finished.job,
                        outcome,
                        &mut waiting,
                        &mut completed,
                        &mut on_complete,
                    );
                } else {
                    idx += 1;
                }
            }

            if !progressed
                && !in_flight.is_empty()
                && !config
                    .cancelled
                    .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                let wait_slice = in_flight
                    .iter()
                    .map(|load| load.deadline.saturating_duration_since(Instant::now()))
                    .min()
                    .unwrap_or(Duration::from_millis(1))
                    .min(Duration::from_millis(1));
                if !wait_slice.is_zero()
                    && let Ok(event) = in_flight[0].rx.recv_timeout(wait_slice)
                    && let Some(outcome) =
                        apply_batch_event(&mut in_flight[0], event, self.transport.as_ref())
                {
                    let finished = in_flight.swap_remove(0);
                    record_batch_completion(
                        finished.job,
                        outcome,
                        &mut waiting,
                        &mut completed,
                        &mut on_complete,
                    );
                }
            }
        }
        completed
    }

    #[expect(clippy::too_many_arguments, reason = "internal batch pump helper")]
    fn admit_batch_jobs<F>(
        &self,
        partition: &NetworkPartitionKey,
        limit: usize,
        config: &BatchConfig<'_>,
        waiting: &mut VecDeque<BatchJob>,
        in_flight: &mut Vec<InFlightLoad>,
        completed: &mut Vec<BatchResult>,
        on_complete: &mut F,
    ) where
        F: FnMut(&BatchJob, &Result<ReadyBody, ResourceFailure>) -> Vec<BatchJob>,
    {
        while in_flight.len() < limit
            && let Some(job) = waiting.pop_front()
        {
            let remaining = config
                .page_deadline
                .saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let failure = ResourceFailure::new(
                    job.key.clone(),
                    Some(job.key.clone()),
                    ResourceFailureReason::Deadline,
                );
                record_batch_completion(job, Err(failure), waiting, completed, on_complete);
                continue;
            }
            let budget = config.resource_timeout.min(remaining);
            let mut desc = RequestDescriptor::get(&job.key, partition.clone());
            desc.client_origin = Some(partition.origin.clone());
            desc.timeouts = bounded_timeouts(budget);
            desc.destination = job.destination;
            if job.cors {
                require_cors(&mut desc);
            }
            match self.transport.start(desc) {
                Ok((id, rx)) => in_flight.push(InFlightLoad {
                    job,
                    id,
                    rx,
                    head: None,
                    body: Vec::new(),
                    deadline: Instant::now() + budget,
                }),
                Err(error) => {
                    let failure = transport_failure(&job.key, error);
                    record_batch_completion(job, Err(failure), waiting, completed, on_complete);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BatchConfig<'a> {
    pub(crate) max_in_flight: usize,
    pub(crate) resource_timeout: Duration,
    pub(crate) page_deadline: Instant,
    pub(crate) cancelled: Option<&'a AtomicBool>,
}

fn record_batch_completion<F>(
    job: BatchJob,
    outcome: Result<ReadyBody, ResourceFailure>,
    waiting: &mut VecDeque<BatchJob>,
    completed: &mut Vec<BatchResult>,
    on_complete: &mut F,
) where
    F: FnMut(&BatchJob, &Result<ReadyBody, ResourceFailure>) -> Vec<BatchJob>,
{
    let follow_ups = on_complete(&job, &outcome);
    waiting.extend(follow_ups);
    let slot = match outcome {
        Ok(body) => Slot::from(body),
        Err(failure) => Slot::Failed(failure),
    };
    completed.push(BatchResult {
        is_module: job.module_depth.is_some(),
        key: job.key,
        slot,
    });
}

pub(crate) struct BatchJob {
    pub(crate) key: String,
    pub(crate) module_depth: Option<usize>,
    /// Fonts and modules are fetched with CORS (WHATWG HTML §4.6.7.9 and
    /// CSS Fonts §4.9); everything else an element names is not.
    pub(crate) cors: bool,
    /// What it is fetched for, which whoever follows its redirects asks the
    /// document's policy about.
    pub(crate) destination: RequestDestination,
}

/// Marks `desc` as a CORS request with same-origin credentials, as fonts and
/// module scripts are.
fn require_cors(desc: &mut RequestDescriptor) {
    desc.mode = RequestMode::Cors;
    desc.same_origin_credentials = true;
}

pub(crate) struct BatchResult {
    pub(crate) key: String,
    pub(crate) slot: Slot,
    pub(crate) is_module: bool,
}

struct InFlightLoad {
    job: BatchJob,
    id: LoadId,
    rx: mpsc::Receiver<LoadEvent>,
    head: Option<ResponseHead>,
    body: Vec<u8>,
    deadline: Instant,
}

struct ServiceResponse {
    address_space: Option<AddressSpace>,
    response_type: Option<ae_runtime::ResponseType>,
    url: String,
    status: u16,
    status_text: String,
    headers: Headers,
    body: Vec<u8>,
    redirected: bool,
    redirect_chain: Vec<String>,
}

fn check_same_origin(base: &Url, target: &Url) -> Result<(), ClientError> {
    if target.origin() != base.origin()
        || !target.username().is_empty()
        || !target.password().is_empty()
    {
        return Err(ClientError::InvalidUrl(
            "same-origin fetch policy".to_owned(),
        ));
    }
    Ok(())
}

fn apply_load_event(
    active: &mut InFlightLoad,
    event: LoadEvent,
) -> Option<Result<ReadyBody, ResourceFailure>> {
    match event {
        LoadEvent::Redirect { .. } => None,
        LoadEvent::Head { head, .. } => {
            active.head = Some(head);
            None
        }
        LoadEvent::Data { chunk, .. } => {
            active.body.extend_from_slice(&chunk);
            None
        }
        LoadEvent::End { .. } => {
            let Some(head) = active.head.take() else {
                return Some(Err(ResourceFailure::new(
                    active.job.key.clone(),
                    Some(active.job.key.clone()),
                    ResourceFailureReason::Transport("response ended without headers".to_owned()),
                )));
            };
            if !(200..300).contains(&head.status) {
                return Some(Err(ResourceFailure::new(
                    active.job.key.clone(),
                    Some(head.url),
                    ResourceFailureReason::HttpStatus(head.status),
                )));
            }
            Some(Ok(ReadyBody {
                content_type: content_type_of_headers(&head.headers),
                body: Arc::new(std::mem::take(&mut active.body)),
                final_url: head.url,
            }))
        }
        LoadEvent::Failed { error, .. } => {
            let err = match error {
                LoadError::Cancelled => ClientError::Transport("load cancelled".to_owned()),
                LoadError::Client(err) => err,
            };
            Some(Err(transport_failure(&active.job.key, err)))
        }
    }
}

/// Applies one event to a batch load, returning the body bytes consumed to
/// the reactor as delivery credit so a body larger than the initial window
/// keeps streaming.
fn apply_batch_event(
    active: &mut InFlightLoad,
    event: LoadEvent,
    transport: &dyn LoadTransport,
) -> Option<Result<ReadyBody, ResourceFailure>> {
    if let LoadEvent::Data { chunk, .. } = &event {
        let _ = transport.credit(active.id, chunk.len());
    }
    apply_load_event(active, event)
}

fn drain_in_flight(
    active: &mut InFlightLoad,
    now: Instant,
    transport: &dyn LoadTransport,
) -> Option<Result<ReadyBody, ResourceFailure>> {
    loop {
        match active.rx.try_recv() {
            Ok(event) => {
                if let Some(outcome) = apply_batch_event(active, event, transport) {
                    return Some(outcome);
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                if now >= active.deadline {
                    let _ = transport.cancel(active.id);
                    return Some(Err(ResourceFailure::new(
                        active.job.key.clone(),
                        Some(active.job.key.clone()),
                        ResourceFailureReason::Deadline,
                    )));
                }
                return None;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                return Some(Err(ResourceFailure::new(
                    active.job.key.clone(),
                    Some(active.job.key.clone()),
                    ResourceFailureReason::Transport(
                        "network service stopped before response completed".to_owned(),
                    ),
                )));
            }
        }
    }
}

/// Cache keys of the modules that `body`, fetched as `key`, statically imports.
pub(crate) fn module_imports(key: &str, body: &ReadyBody) -> Vec<String> {
    let (Some(source), Ok(base)) = (module_source(body), Url::parse(key)) else {
        return Vec::new();
    };
    super::progressive::extract_static_module_specifiers(&source)
        .iter()
        .filter(|specifier| names_a_url(specifier))
        .filter_map(|specifier| resolve_reference(&base, specifier).ok())
        .filter(|import| !import.starts_with("data:"))
        .collect()
}

/// Whether a module specifier is a URL or a relative URL rather than a bare name
/// (WHATWG HTML §8.1.6.3, "resolve a URL-like module specifier").
pub(crate) fn names_a_url(specifier: &str) -> bool {
    ["./", "../", "/", "http://", "https://"]
        .iter()
        .any(|prefix| specifier.starts_with(prefix))
}

/// A document fetched for [`crate::render::render_url`] or a headed navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedDocument {
    /// Decoded HTML or XHTML source.
    pub html: String,
    /// Final URL after redirects. Subresources resolve against this URL.
    pub final_url: String,
    /// Address space of the server that sent the document; `None` when it came
    /// from the cache.
    pub address_space: Option<AddressSpace>,
    /// Final HTTP status.
    pub status: u16,
    /// Final `Content-Type` field value.
    pub content_type: String,
    /// Ordered redirect hop target URLs followed before reaching `final_url`.
    pub redirect_chain: Vec<String>,
    /// The response's `Content-Security-Policy` headers, joined with commas.
    pub content_security_policy: String,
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
    /// The response asks to be saved, not shown, and the engine saves nothing
    /// yet.
    Attachment {
        /// Final URL.
        url: String,
        /// File name suggested by `Content-Disposition`, if any.
        suggested_name: Option<String>,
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
    /// [`ae_net::navigation::NavigationFailure`] without string-sniffing.
    #[must_use]
    pub fn to_navigation_failure(&self) -> ae_net::navigation::NavigationFailure {
        use ae_net::navigation::{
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
                auth_realm: None,
            },
            Self::ContentType { url, content_type } => NavigationFailure::Content {
                kind: ContentFailureKind::UnsupportedMediaType,
                url: url.clone(),
                detail: format!("content type {content_type:?} is not HTML"),
            },
            Self::Attachment {
                url,
                suggested_name,
            } => NavigationFailure::Download {
                url: url.clone(),
                suggested_name: suggested_name.clone(),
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
            Self::Attachment { url, .. } => {
                write!(formatter, "{url} is a download, which is not supported yet")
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
        body: Arc<Vec<u8>>,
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
            Some(Slot::Ready { body, .. }) => Some(body.as_ref().clone()),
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
            }) => Some((body.as_ref().clone(), content_type.clone())),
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
        body: Arc<Vec<u8>>,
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
    profile: NetworkProfile,
    /// Modules whose imports a prefetch has followed or is about to.
    followed_modules: RefCell<HashSet<String>>,
    /// Per-render prefetched results dropped when this render ends. Cross-navigation
    /// caching and connection pooling live in [`NetworkService`].
    in_render: RefCell<HashMap<String, Slot>>,
    parsed_sheets: RefCell<HashMap<ParsedSheetCacheKey, ParsedSheetCacheEntry>>,
    shared_cache: Option<SharedSubresourceCache>,
    failures: RefCell<Vec<ResourceFailure>>,
    /// What the document names each URL for, ahead of a wave that fetches them.
    expected: RefCell<HashMap<String, ResourceUse>>,
    /// When `true`, cache misses never perform synchronous network I/O on the
    /// render thread; instead they record pending misses for the background
    /// progressive fetcher.
    non_blocking: bool,
    /// The document's Content Security Policy.
    document_policy: Option<Arc<DocumentPolicy>>,
}

impl NetLoader {
    /// Fetch §§4.1, 4.4 and 4.6. HTTP errors are responses, transport errors reject.
    pub(crate) fn fetch_for_script(
        &self,
        input: &ae_runtime::HostFetchRequest,
    ) -> Result<ae_runtime::HostFetchResponse, String> {
        let blocked = || "the document's Content Security Policy blocks this URL".to_owned();
        let permitted = |url: &str| {
            self.document_policy
                .as_ref()
                .is_none_or(|policy| policy.allows_url("connect-src", url))
        };
        if !permitted(&input.url) {
            return Err(blocked());
        }
        let budget = self.next_budget().ok_or("Page fetch deadline exceeded")?;
        let response =
            execute_script_fetch(&self.profile, &self.base, &self.partition, input, budget)?;
        // A redirect has to be allowed as well.
        if !permitted(&response.url) {
            return Err(blocked());
        }
        Ok(response)
    }

    /// Loader whose base is `document_url`, backed by the default profile's
    /// [`NetworkService`].
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the URL is not an `http` or `https` URL
    /// with a tuple origin, or when the network service cannot be built.
    #[allow(dead_code)]
    pub(crate) fn open(document_url: &str, policy: NetworkPolicy) -> Result<Self, NetworkError> {
        let profile = NetworkProfile::default_profile()?.clone();
        Self::open_with_profile(document_url, policy, None, profile)
    }

    /// Loader whose base is `document_url`, backed by `profile`'s shared
    /// [`NetworkService`] and optional progressive [`SharedSubresourceCache`].
    ///
    /// # Errors
    /// Returns [`NetworkError`] when the URL is not an `http` or `https` URL
    /// with a tuple origin.
    pub(crate) fn open_with_profile(
        document_url: &str,
        policy: NetworkPolicy,
        shared_cache: Option<SharedSubresourceCache>,
        profile: NetworkProfile,
    ) -> Result<Self, NetworkError> {
        let base = parse_http_url(document_url)?;
        let partition = partition_for(&profile, &base)?;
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
            profile,
            followed_modules: RefCell::new(HashSet::new()),
            in_render: RefCell::new(HashMap::new()),
            parsed_sheets: RefCell::new(HashMap::new()),
            shared_cache,
            failures: RefCell::new(Vec::new()),
            expected: RefCell::new(HashMap::new()),
            non_blocking: false,
            document_policy: None,
        })
    }

    /// Holds every fetch to the document's policy.
    pub(crate) fn set_document_policy(&mut self, policy: Option<Arc<DocumentPolicy>>) {
        self.document_policy = policy;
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
    /// Restarts the page budget, for loads that begin after the page settled.
    pub(crate) fn renew_deadline(&self) {
        self.deadline.set(
            Instant::now()
                .checked_add(self.policy.page_deadline.min(MAX_FETCH_BUDGET))
                .unwrap_or_else(|| Instant::now() + MAX_FETCH_BUDGET),
        );
    }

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

    fn load(&self, href: &str, use_as: ResourceUse) -> Result<ReadyBody, ResourceFailure> {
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
                body: Arc::new(body),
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
        let outcome = fetch_body(
            &self.profile,
            &self.partition,
            href,
            &key,
            budget,
            destination_of(use_as),
        );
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
    fn prefetch_parallel(&self, hrefs: &[String], modules: &[String], cors: bool) {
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
        self.renew_deadline();
        let mut jobs = self.module_jobs(modules);
        let module_keys: HashSet<String> = jobs.iter().map(|job| job.key.clone()).collect();
        jobs.extend(
            self.uncached_keys(hrefs)
                .into_iter()
                .filter(|key| !module_keys.contains(key))
                .map(|key| BatchJob {
                    destination: if cors {
                        RequestDestination::Font
                    } else {
                        self.expected_destination(&key)
                    },
                    key,
                    module_depth: None,
                    cors,
                }),
        );
        self.run_jobs(jobs);
    }

    fn expected_destination(&self, key: &str) -> RequestDestination {
        self.expected
            .try_borrow()
            .ok()
            .and_then(|expected| expected.get(key).copied())
            .map_or(RequestDestination::Element, destination_of)
    }

    /// Follows the graphs of `roots` through the resources already prefetched
    /// and returns the ones that have to be fetched. Each module is followed once.
    fn module_jobs(&self, roots: &[String]) -> Vec<BatchJob> {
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
                None => jobs.push(BatchJob {
                    key,
                    module_depth: Some(depth),
                    cors: true,
                    destination: RequestDestination::Script,
                }),
            }
        }
        jobs
    }

    /// Runs one prefetch wave directly on the profile's single [`NetworkService`]
    /// reactor and records settled results for this render.
    fn run_jobs(&self, jobs: Vec<BatchJob>) {
        if jobs.is_empty() {
            return;
        }
        let mut seen: HashSet<String> = if jobs.iter().any(|job| job.module_depth.is_some())
            && let Ok(in_render) = self.in_render.try_borrow()
        {
            in_render.keys().cloned().collect()
        } else {
            HashSet::new()
        };
        seen.extend(jobs.iter().map(|job| job.key.clone()));
        let mut module_count = jobs.iter().filter(|job| job.module_depth.is_some()).count();
        let shared = self.shared_cache.as_ref();
        let fetched = {
            let _wait_span = ae_base::phase_trace::span(ae_base::phase_trace::Phase::FetchWait);
            self.profile.execute_batch(
                &self.partition,
                jobs,
                BatchConfig {
                    max_in_flight: self.policy.workers(),
                    resource_timeout: self.policy.resource_timeout,
                    page_deadline: self.deadline.get(),
                    cancelled: None,
                },
                |job, outcome| {
                    let Ok(body) = outcome else {
                        return Vec::new();
                    };
                    let Some(depth) = job.module_depth.filter(|&d| d < MAX_MODULE_DEPTH) else {
                        return Vec::new();
                    };
                    let mut next = Vec::new();
                    for key in module_imports(&job.key, body) {
                        if module_count >= MAX_WAVE_MODULES {
                            break;
                        }
                        if shared.is_some_and(|s| s.holds(&key)) || !seen.insert(key.clone()) {
                            continue;
                        }
                        module_count += 1;
                        next.push(BatchJob {
                            key,
                            module_depth: Some(depth + 1),
                            cors: true,
                            destination: RequestDestination::Script,
                        });
                    }
                    next
                },
            )
        };
        let (Ok(mut in_render), Ok(mut followed)) = (
            self.in_render.try_borrow_mut(),
            self.followed_modules.try_borrow_mut(),
        ) else {
            return;
        };
        for BatchResult {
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
            in_render.entry(key).or_insert(slot);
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

    /// Resolves `hrefs`, de-duplicates, and keeps only keys not already prefetched.
    fn uncached_keys<'a>(&self, hrefs: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        let Ok(in_render) = self.in_render.try_borrow() else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut keys = Vec::new();
        for href in hrefs {
            let Ok(key) = resolve_reference(&self.base, href) else {
                continue;
            };
            if key.starts_with("data:")
                || in_render.contains_key(&key)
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
        if let Ok(in_render) = self.in_render.try_borrow()
            && let Some(slot) = in_render.get(key)
        {
            return Some(match slot {
                Slot::Ready {
                    content_type,
                    body,
                    final_url,
                } => Ok(ReadyBody {
                    content_type: content_type.clone(),
                    body: Arc::clone(body),
                    final_url: final_url.clone(),
                }),
                Slot::Failed(failure) => Err(failure.clone()),
            });
        }
        let slot = self.shared_cache.as_ref()?.get(key)?;
        if let Ok(mut in_render) = self.in_render.try_borrow_mut() {
            in_render.insert(key.to_owned(), slot.clone());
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
        let Ok(mut in_render) = self.in_render.try_borrow_mut() else {
            return;
        };
        in_render.insert(key.to_owned(), slot);
    }

    fn store_failed(&self, key: &str, failure: &ResourceFailure) {
        let slot = Slot::Failed(failure.clone());
        if let Some(shared) = &self.shared_cache
            && Self::cacheable_in_shared(&slot)
        {
            shared.insert(key.to_owned(), slot.clone());
        }
        let Ok(mut in_render) = self.in_render.try_borrow_mut() else {
            return;
        };
        in_render.insert(key.to_owned(), slot);
    }

    fn read_accepted(
        &self,
        use_as: ResourceUse,
        href: &str,
        accept: fn(&MimeType) -> bool,
    ) -> Option<ReadyBody> {
        let blocked = || {
            self.record(ResourceFailure::new(
                href,
                self.resolve_key(href),
                ResourceFailureReason::Policy,
            ));
        };
        if !self.permits(use_as, href) {
            blocked();
            return None;
        }
        let body = self.load(href, use_as).ok()?;
        // A redirect has to be allowed as well.
        if !self.permits(use_as, &body.final_url) {
            blocked();
            return None;
        }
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
    /// Shared with the subresource cache; reading never copies the body.
    pub(crate) body: Arc<Vec<u8>>,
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
        let body = self.read_accepted(ResourceUse::Style, href, css_mime)?;
        Some(decode_subresource(&body.body, body.content_type.as_deref()))
    }

    fn read_script(&self, href: &str) -> Option<String> {
        let body = self.read_accepted(ResourceUse::Script, href, script_mime)?;
        Some(decode_subresource(&body.body, body.content_type.as_deref()))
    }

    fn read_bytes(&self, href: &str) -> Option<Vec<u8>> {
        Some(
            self.read_accepted(ResourceUse::Image, href, binary_mime)?
                .body
                .as_ref()
                .clone(),
        )
    }

    fn read_font(&self, href: &str) -> Option<Vec<u8>> {
        Some(
            self.read_accepted(ResourceUse::Font, href, binary_mime)?
                .body
                .as_ref()
                .clone(),
        )
    }

    fn expect(&self, use_as: ResourceUse, href: &str) {
        if let Ok(key) = resolve_reference(&self.base, href)
            && let Ok(mut expected) = self.expected.try_borrow_mut()
        {
            expected.insert(key, use_as);
        }
    }

    fn permits_script_element(&self, src: &str, nonce: Option<&str>) -> bool {
        self.document_policy
            .as_ref()
            .is_none_or(|policy| policy.allows_script_element(src, nonce, true))
    }

    fn permits_inline_script(&self, nonce: Option<&str>, source: &str) -> bool {
        self.document_policy
            .as_ref()
            .is_none_or(|policy| policy.allows_inline_script(nonce, source))
    }

    fn permits(&self, use_as: ResourceUse, href: &str) -> bool {
        let Some(policy) = &self.document_policy else {
            return true;
        };
        policy.allows_resource(destination_of(use_as), href)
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
        let fetched = match fetch_document_with_profile(&self.profile, &resolved, budget) {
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
            policy: super::policy::document_policy(
                &fetched.content_security_policy,
                &fetched.final_url,
            ),
            html: fetched.html,
            document_dir: None,
            document_url: Some(fetched.final_url),
        })
    }

    fn prefetch_with_modules(&self, hrefs: &[String], modules: &[String]) {
        self.prefetch_parallel(hrefs, modules, false);
    }

    fn prefetch_fonts(&self, hrefs: &[String]) {
        self.prefetch_parallel(hrefs, &[], true);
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

/// Fetches the main resource under an explicit overall deadline using the
/// default profile's [`NetworkService`].
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-HTML response, a transport failure, or an expired budget.
pub fn fetch_document_with(url: &str, budget: Duration) -> Result<FetchedDocument, NetworkError> {
    fetch_document_with_profile(NetworkProfile::default_profile()?, url, budget)
}

/// Fetches the main resource under an explicit overall deadline using `profile`.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// download, a non-HTML response, a transport failure, or an expired budget.
pub fn fetch_document_with_profile(
    profile: &NetworkProfile,
    url: &str,
    budget: Duration,
) -> Result<FetchedDocument, NetworkError> {
    success_document(send_navigation(
        profile,
        &DocumentRequest::get(url, budget),
    )?)
}

/// One top-level navigation.
#[derive(Debug, Clone, Copy)]
pub struct DocumentRequest<'a> {
    /// Absolute `http` or `https` URL.
    pub url: &'a str,
    /// Request method.
    pub method: &'a str,
    /// Extra request headers.
    pub headers: &'a [(String, String)],
    /// Request body.
    pub body: &'a [u8],
    /// Time for the whole fetch.
    pub budget: Duration,
    /// Stops the fetch when set.
    pub cancel: Option<&'a AtomicBool>,
    /// Largest document accepted.
    pub max_bytes: usize,
    /// Whether an HTML response with a non-success status is a document too,
    /// as a browser shows a server's error page.
    pub show_error_pages: bool,
    /// Whether `text/plain` is a document too, shown as it is. A renderer of
    /// pages refuses it instead.
    pub show_text: bool,
}

impl<'a> DocumentRequest<'a> {
    /// A plain `GET` of `url`.
    #[must_use]
    pub const fn get(url: &'a str, budget: Duration) -> Self {
        Self {
            url,
            method: "GET",
            headers: &[],
            body: &[],
            budget,
            cancel: None,
            max_bytes: usize::MAX,
            show_error_pages: false,
            show_text: false,
        }
    }
}

/// Fetches the document a navigation asks for. Every shell and the embedding
/// runtime load documents through here, so they agree on what a response is:
/// its status, whether it is a download, its type and charset, and its policy.
///
/// Spec: WHATWG HTML §7.4.5 (populating a session history entry) and §7.5.1
/// (loading a document). RFC 9110 §9.2.2: a `POST` is never retried.
///
/// # Errors
/// Returns a typed [`ae_net::navigation::NavigationFailure`].
pub fn fetch_navigation(
    profile: &NetworkProfile,
    request: &DocumentRequest<'_>,
) -> Result<FetchedDocument, ae_net::navigation::NavigationFailure> {
    let response = send_navigation(profile, request)
        .map_err(|err| with_url(err.to_navigation_failure(), request.url))?;
    let success = (200..300).contains(&response.status);
    let content_type = content_type_of(&response);
    let html_type = content_type
        .as_deref()
        .and_then(MimeType::parse)
        .is_some_and(|mime| is_html_document(&mime));
    // Spec: RFC 9110 §15.5.2 / RFC 7617: a 401 with a challenge asks the
    // embedder before the response becomes an error page.
    if response.status == 401
        && let Some(value) = response.headers.get("www-authenticate")
    {
        let realm = value.as_str().map(parse_auth_realm).unwrap_or_default();
        let error_body_html = html_type
            .then(|| decode_document(&response.body, content_type.as_deref().unwrap_or_default()));
        return Err(ae_net::navigation::NavigationFailure::HttpErrorStatus {
            url: response.url,
            status: response.status,
            content_type,
            error_body_html,
            auth_realm: Some(realm),
        });
    }
    if !(success || request.show_error_pages && html_type) {
        let error_body_html = html_type
            .then(|| decode_document(&response.body, content_type.as_deref().unwrap_or_default()));
        return Err(ae_net::navigation::NavigationFailure::HttpErrorStatus {
            url: response.url,
            status: response.status,
            content_type,
            error_body_html,
            auth_realm: None,
        });
    }
    let url = response.url.clone();
    read_document(response, request.show_text)
        .map_err(|err| with_url(err.to_navigation_failure(), &url))
}

fn send_navigation(
    profile: &NetworkProfile,
    request: &DocumentRequest<'_>,
) -> Result<ServiceResponse, NetworkError> {
    let parsed = parse_http_url(request.url)?;
    let partition = partition_for(profile, &parsed)?;
    let mut desc = RequestDescriptor::get(&parsed.serialize(true), partition);
    desc.is_top_level_navigation = true;
    desc.timeouts = bounded_timeouts(request.budget);
    request.method.clone_into(&mut desc.method);
    desc.body = request.body.to_vec();
    for (name, value) in request.headers {
        desc.headers
            .append_str(name, value)
            .map_err(|error| NetworkError::Transport(error.to_string()))?;
    }
    let control = FetchControl {
        deadline: Some(Instant::now() + request.budget.min(MAX_FETCH_BUDGET)),
        cancel: request.cancel,
        max_bytes: request.max_bytes,
    };
    profile
        .execute_with(desc, None, control)
        .map_err(|error| map_client(&parsed.href(), error))
}

fn success_document(response: ServiceResponse) -> Result<FetchedDocument, NetworkError> {
    if !(200..300).contains(&response.status) {
        return Err(NetworkError::Status {
            url: response.url,
            status: response.status,
        });
    }
    read_document(response, false)
}

/// Turns a response into a document, or says why it cannot be one.
fn read_document(
    response: ServiceResponse,
    show_text: bool,
) -> Result<FetchedDocument, NetworkError> {
    // Spec: WHATWG HTML §7.4.5: a response to be downloaded loads no document.
    // Spec: RFC 6266 §4.1 (the `filename` disposition parameter).
    if let Some(value) = response
        .headers
        .get("content-disposition")
        .and_then(|value| value.as_str())
        && value
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
    {
        return Err(NetworkError::Attachment {
            url: response.url,
            suggested_name: disposition_filename(value),
        });
    }
    let content_type = content_type_of(&response).unwrap_or_default();
    let essence = MimeType::parse(&content_type).map(|mime| mime.essence());
    // Spec: WHATWG HTML §7.5.3 (loading a text document).
    let html = if show_text && essence.as_deref() == Some("text/plain") {
        plain_text_document(&decode_document(&response.body, &content_type))
    } else {
        require_html(&response)?;
        decode_document(&response.body, &content_type)
    };
    let content_security_policy = response
        .headers
        .iter()
        .filter(|(name, _)| name.as_str() == "content-security-policy")
        // A policy that cannot be read blocks what it may have meant to.
        .map(|(_, value)| value.as_str().unwrap_or("default-src 'none'"))
        .collect::<Vec<_>>()
        .join(",");
    Ok(FetchedDocument {
        html,
        address_space: response.address_space,
        final_url: response.url,
        status: response.status,
        content_type,
        redirect_chain: response.redirect_chain,
        content_security_policy,
    })
}

/// A page showing `text` as it is.
#[must_use]
pub fn plain_text_document(text: &str) -> String {
    let escaped = text.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        "<!doctype html><html><head></head><body>\
         <pre style=\"word-wrap:break-word;white-space:pre-wrap\">\n{escaped}</pre></body></html>"
    )
}

/// Fetches a document for top-level navigation using the default profile.
///
/// # Errors
/// Returns a typed [`ae_net::navigation::NavigationFailure`].
pub fn fetch_document_navigation(
    url: &str,
    budget: Duration,
) -> Result<FetchedDocument, ae_net::navigation::NavigationFailure> {
    let profile = NetworkProfile::default_profile()
        .map_err(|err| with_url(err.to_navigation_failure(), url))?;
    fetch_document_navigation_with_profile(profile, url, budget)
}

/// Fetches a document for top-level navigation using `profile`.
///
/// # Errors
/// Returns a typed [`ae_net::navigation::NavigationFailure`].
pub fn fetch_document_navigation_with_profile(
    profile: &NetworkProfile,
    url: &str,
    budget: Duration,
) -> Result<FetchedDocument, ae_net::navigation::NavigationFailure> {
    fetch_navigation(profile, &DocumentRequest::get(url, budget))
}

/// Fetches a form `POST` document using the default profile.
///
/// # Errors
/// Returns a typed [`ae_net::navigation::NavigationFailure`].
pub fn fetch_document_post_navigation(
    url: &str,
    body: &[u8],
    content_type: &str,
    budget: Duration,
) -> Result<FetchedDocument, ae_net::navigation::NavigationFailure> {
    let profile = NetworkProfile::default_profile()
        .map_err(|err| with_url(err.to_navigation_failure(), url))?;
    fetch_document_post_navigation_with_profile(profile, url, body, content_type, budget)
}

/// Fetches a form `POST` document using `profile`.
///
/// Spec: WHATWG HTML §4.10.22.3 step 26 & RFC 9110 §9.2.2 — non-idempotent
/// `POST` requests are never retried implicitly on transport or timeout errors.
///
/// # Errors
/// Returns a typed [`ae_net::navigation::NavigationFailure`].
pub fn fetch_document_post_navigation_with_profile(
    profile: &NetworkProfile,
    url: &str,
    body: &[u8],
    content_type: &str,
    budget: Duration,
) -> Result<FetchedDocument, ae_net::navigation::NavigationFailure> {
    let headers = [("content-type".to_owned(), content_type.to_owned())];
    let request = DocumentRequest {
        method: "POST",
        headers: &headers,
        body,
        ..DocumentRequest::get(url, budget)
    };
    fetch_navigation(profile, &request)
}

fn with_url(
    mut failure: ae_net::navigation::NavigationFailure,
    fallback_url: &str,
) -> ae_net::navigation::NavigationFailure {
    match &mut failure {
        ae_net::navigation::NavigationFailure::Network { url, .. }
        | ae_net::navigation::NavigationFailure::Download { url, .. }
        | ae_net::navigation::NavigationFailure::Content { url, .. }
        | ae_net::navigation::NavigationFailure::PageScript { url, .. }
        | ae_net::navigation::NavigationFailure::Paint { url, .. }
        | ae_net::navigation::NavigationFailure::RendererLoss { url, .. }
            if url.is_empty() =>
        {
            fallback_url.clone_into(url);
        }
        _ => {}
    }
    failure
}

/// Fetches a document with a form `POST` body using the default profile.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-HTML response, or a transport failure.
pub fn fetch_document_post(
    url: &str,
    body: &[u8],
    content_type: &str,
) -> Result<FetchedDocument, NetworkError> {
    fetch_document_post_with_profile(NetworkProfile::default_profile()?, url, body, content_type)
}

/// Fetches a document with a form `POST` body using `profile`.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-HTML response, or a transport failure.
pub fn fetch_document_post_with_profile(
    profile: &NetworkProfile,
    url: &str,
    body: &[u8],
    content_type: &str,
) -> Result<FetchedDocument, NetworkError> {
    let headers = [("content-type".to_owned(), content_type.to_owned())];
    let request = DocumentRequest {
        method: "POST",
        headers: &headers,
        body,
        ..DocumentRequest::get(url, NetworkPolicy::default().document_timeout)
    };
    success_document(send_navigation(profile, &request)?)
}

/// Fetches a classic script's source over `http` or `https` using the default profile.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-JavaScript type, or a transport failure.
pub fn fetch_script(url: &str) -> Result<String, NetworkError> {
    fetch_script_with_profile(NetworkProfile::default_profile()?, url)
}

/// Fetches a classic script's source over `http` or `https` using `profile`.
///
/// # Errors
/// Returns [`NetworkError`] for a bad URL or scheme, a non-success status, a
/// non-JavaScript type, or a transport failure.
pub fn fetch_script_with_profile(
    profile: &NetworkProfile,
    url: &str,
) -> Result<String, NetworkError> {
    let parsed = parse_http_url(url)?;
    let partition = partition_for(profile, &parsed)?;
    let budget = NetworkPolicy::default().document_timeout;
    let mut desc = RequestDescriptor::get(&parsed.serialize(true), partition);
    desc.timeouts = bounded_timeouts(budget);
    let deadline = Some(Instant::now() + budget.min(MAX_FETCH_BUDGET));
    let response = profile
        .execute(desc, None, deadline)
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

/// Prefetches multiple external scripts concurrently on `profile`'s single
/// [`NetworkService`] reactor (zero extra OS worker threads).
#[must_use]
pub fn fetch_scripts_batch(
    profile: &NetworkProfile,
    urls: &[String],
    max_in_flight: usize,
    deadline: Option<Instant>,
) -> Vec<(String, Option<String>)> {
    let Some(first) = urls.iter().find_map(|url| parse_http_url(url).ok()) else {
        return Vec::new();
    };
    let Ok(partition) = partition_for(profile, &first) else {
        return Vec::new();
    };
    let budget = NetworkPolicy::default().document_timeout;
    let page_deadline = deadline.unwrap_or_else(|| Instant::now() + budget);
    let jobs: Vec<BatchJob> = urls
        .iter()
        .map(|url| BatchJob {
            key: url.clone(),
            module_depth: None,
            cors: false,
            destination: RequestDestination::Element,
        })
        .collect();
    profile
        .execute_batch(
            &partition,
            jobs,
            BatchConfig {
                max_in_flight,
                resource_timeout: budget,
                page_deadline,
                cancelled: None,
            },
            |_, _| Vec::new(),
        )
        .into_iter()
        .map(|res| {
            let body = match res.slot {
                Slot::Ready {
                    content_type, body, ..
                } => {
                    let is_js = content_type
                        .as_deref()
                        .and_then(MimeType::parse)
                        .is_some_and(|mime| script_mime(&mime));
                    is_js.then(|| decode_subresource(&body, content_type.as_deref()))
                }
                Slot::Failed(_) => None,
            };
            (res.key, body)
        })
        .collect()
}

/// Executes one script-initiated `fetch()` / `XMLHttpRequest` using the default profile.
///
/// # Errors
/// Returns a string error for invalid URLs, disallowed schemes, or transport failures.
pub fn fetch_for_script_url(
    document_url: &str,
    input: &ae_runtime::HostFetchRequest,
) -> Result<ae_runtime::HostFetchResponse, String> {
    let profile = NetworkProfile::default_profile().map_err(|err| err.to_string())?;
    fetch_for_script_url_with_profile(profile, document_url, input)
}

/// Executes one script-initiated `fetch()` / `XMLHttpRequest` using `profile`.
///
/// # Errors
/// Returns a string error for invalid URLs, disallowed schemes, or transport failures.
pub fn fetch_for_script_url_with_profile(
    profile: &NetworkProfile,
    document_url: &str,
    input: &ae_runtime::HostFetchRequest,
) -> Result<ae_runtime::HostFetchResponse, String> {
    let base = parse_http_url(document_url).map_err(|err| err.to_string())?;
    let partition = partition_for(profile, &base).map_err(|err| err.to_string())?;
    let timeout = NetworkPolicy::default().resource_timeout;
    execute_script_fetch(profile, &base, &partition, input, timeout)
}

fn execute_script_fetch(
    profile: &NetworkProfile,
    base: &Url,
    partition: &NetworkPartitionKey,
    input: &ae_runtime::HostFetchRequest,
    budget: Duration,
) -> Result<ae_runtime::HostFetchResponse, String> {
    let mut request = RequestDescriptor::get(&input.url, partition.clone());
    request.client_origin = Some(base.origin());
    request.method.clone_from(&input.method);
    request.body.clone_from(&input.body);
    request.include_credentials = input.credentials != "omit";
    request.same_origin_credentials = input.credentials == "same-origin";
    request.destination = RequestDestination::Fetch;
    request.mode = match input.mode.as_str() {
        "cors" => RequestMode::Cors,
        "same-origin" => RequestMode::SameOrigin,
        "navigate" => RequestMode::Navigate,
        _ => RequestMode::NoCors,
    };
    request.timeouts = bounded_timeouts(budget);
    request.redirect_mode = match input.redirect.as_str() {
        "error" => RedirectMode::Error,
        "manual" => RedirectMode::Manual,
        _ => RedirectMode::Follow,
    };
    // A preflight names what it asks about in headers a script may not set.
    let preflight = input.method == "OPTIONS" && request.mode == RequestMode::Cors;
    for (name, value) in &input.headers {
        let lower = name.to_ascii_lowercase();
        if (preflight && lower.starts_with("access-control-request-"))
            || ae_net::headers::script_header_allowed(&lower, value)
        {
            request
                .headers
                .append_str(&lower, value)
                .map_err(|err| err.to_string())?;
        }
    }
    let same_origin_base = (input.mode == "same-origin").then_some(base);
    let deadline = Some(Instant::now() + budget.min(MAX_FETCH_BUDGET));
    let response = profile
        .execute(request, same_origin_base, deadline)
        .map_err(|err| map_client(&input.url, err).to_string())?;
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
        response_type: response.response_type,
    })
}

fn destination_of(use_as: ResourceUse) -> RequestDestination {
    match use_as {
        ResourceUse::Style => RequestDestination::Style,
        ResourceUse::Script => RequestDestination::Script,
        ResourceUse::Image => RequestDestination::Image,
        ResourceUse::Font => RequestDestination::Font,
        ResourceUse::Frame => RequestDestination::Frame,
        ResourceUse::Object => RequestDestination::Object,
    }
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

pub(crate) fn partition_for(
    profile: &NetworkProfile,
    url: &Url,
) -> Result<NetworkPartitionKey, NetworkError> {
    NetworkPartitionKey::from_urls(profile.storage_partition(), url, url)
        .ok_or_else(|| NetworkError::Partition(url.href()))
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

/// Fetches one subresource through `profile` with `budget` bounding the load.
pub(crate) fn fetch_body(
    profile: &NetworkProfile,
    partition: &NetworkPartitionKey,
    reference: &str,
    url: &str,
    budget: Duration,
    destination: RequestDestination,
) -> Result<ReadyBody, ResourceFailure> {
    let mut request = RequestDescriptor::get(url, partition.clone());
    request.client_origin = Some(partition.origin.clone());
    request.destination = destination;
    if destination == RequestDestination::Font {
        require_cors(&mut request);
    }
    request.timeouts = bounded_timeouts(budget);
    let deadline = Some(Instant::now() + budget.min(MAX_FETCH_BUDGET));
    let response = profile
        .execute(request, None, deadline)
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
        body: Arc::new(response.body),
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
        blocked @ ClientError::AddressSpaceBlocked(_) => {
            NetworkError::Transport(format!("{url}: {blocked}"))
        }
    }
}

/// The `filename` parameter of a `Content-Disposition` field, if any.
fn disposition_filename(value: &str) -> Option<String> {
    for parameter in value.split(';').skip(1) {
        let Some((name, raw)) = parameter.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("filename") {
            continue;
        }
        let raw = raw.trim();
        let name = if let Some(quoted) = raw.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = quoted.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => break,
                    '\\' => {
                        if let Some(next) = chars.next() {
                            out.push(next);
                        }
                    }
                    _ => out.push(ch),
                }
            }
            out
        } else {
            raw.to_owned()
        };
        let name = name.trim();
        return (!name.is_empty()).then(|| name.to_owned());
    }
    None
}

fn content_type_of_headers(headers: &Headers) -> Option<String> {
    headers
        .get("content-type")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
}

fn content_type_of(response: &ServiceResponse) -> Option<String> {
    content_type_of_headers(&response.headers)
}

/// The `realm` parameter of a `WWW-Authenticate` challenge, if it names one.
///
/// Spec: RFC 9110 §11.6.1 (`realm` auth-param).
fn parse_auth_realm(header: &str) -> String {
    let lower = header.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(offset) = lower[from..].find("realm") {
        let start = from + offset;
        let end = start + "realm".len();
        let boundary = (start == 0
            || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_'))
            && end < bytes.len()
            && !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if boundary {
            let rest = header[end..].trim_start();
            if let Some(value) = rest.strip_prefix('=') {
                let value = value.trim_start();
                if let Some(quoted) = value.strip_prefix('"') {
                    let mut out = String::new();
                    let mut chars = quoted.chars();
                    while let Some(ch) = chars.next() {
                        match ch {
                            '"' => return out.trim().to_owned(),
                            '\\' => {
                                if let Some(next) = chars.next() {
                                    out.push(next);
                                }
                            }
                            _ => out.push(ch),
                        }
                    }
                    return out.trim().to_owned();
                }
                let stop = value.find([',', ' ', '\t']).unwrap_or(value.len());
                return value[..stop].trim().to_owned();
            }
        }
        from = end;
    }
    String::new()
}

fn require_html(response: &ServiceResponse) -> Result<String, NetworkError> {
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

    #[test]
    fn cached_bodies_are_shared_without_copying() -> TestResult {
        use std::sync::Arc;

        let base = "http://127.0.0.1:9/";
        let key = "http://127.0.0.1:9/shared.css";
        let content = vec![b'x'; 64 * 1024];
        let cache = super::SharedSubresourceCache::new();
        cache.insert_ready(
            key.to_owned(),
            Some("text/css".to_owned()),
            Arc::new(content.clone()),
            key.to_owned(),
        );
        assert_eq!(cache.cached_body(key).as_deref(), Some(content.as_slice()));
        let profile = super::NetworkProfile::default_profile()?.clone();
        let loader = super::NetLoader::open_with_profile(
            base,
            NetworkPolicy::default(),
            Some(cache.clone()),
            profile,
        )?;
        let first = loader
            .cached(key)
            .ok_or("shared entry missed")?
            .map_err(|failure| format!("{failure:?}"))?;
        let second = loader
            .cached(key)
            .ok_or("shared entry missed")?
            .map_err(|failure| format!("{failure:?}"))?;
        assert_eq!(first.body.as_slice(), content.as_slice());
        assert!(
            Arc::ptr_eq(&first.body, &second.body),
            "cached reads copied the body"
        );
        let in_render = loader.in_render.borrow();
        let super::Slot::Ready { body, .. } =
            in_render.get(key).ok_or("not cached for the render")?
        else {
            return Err("shared entry failed".into());
        };
        assert!(Arc::ptr_eq(&first.body, body));
        Ok(())
    }

    #[test]
    fn prefetched_bodies_larger_than_the_delivery_window_arrive_whole() -> TestResult {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let bytes = 1024 * 1024;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/big", listener.local_addr()?);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                    line.clear();
                }
                let mut stream = reader.into_inner();
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/css\r\n\
                     content-length: {bytes}\r\nconnection: close\r\n\r\n"
                );
                if stream.write_all(head.as_bytes()).is_ok() {
                    let _ = stream.write_all(&vec![b'a'; bytes]);
                }
            }
        });
        let loader = super::NetLoader::open(&url, NetworkPolicy::default())?;
        loader.prefetch_parallel(std::slice::from_ref(&url), &[], false);
        let got = super::PageLoader::read_text(&loader, &url).map(|body| body.len());
        assert_eq!(got, Some(bytes), "{:?}", loader.failures.borrow());
        Ok(())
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
