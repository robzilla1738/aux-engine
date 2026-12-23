//! In-process `NetworkService` core running on one OS-polled reactor thread.
//!
//! Protocol cores remain I/O-free (`H2Connection` and `H1Decoder`), while
//! [`reactor`] drives all sockets concurrently through `mio::Poll` with zero
//! per-request threads, 0.0% idle CPU, microsecond cancellation wakeups, and
//! explicit credit-based backpressure.
//!
//! Cookie selection has a single implementation in [`loader`]
//! ([`is_same_site_for_cookies`], [`select_cookie_header`], and
//! [`store_response_cookies`]), reused by both `NetworkService` and the
//! `HttpClient` adapter in [`crate::client`].
//!
//! Spec: Aux Engine SPEC §6 (Networking, Security Policies, and Speculative
//! Loading), RFC 9110/9112/9113, RFC 9218, RFC 6265bis.

pub(crate) mod loader;
mod pool;
mod reactor;
pub mod resolver;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::ThreadId;

use ae_base::phase_trace::{self, RequestTrace};
use ae_base::{SiteKey, StoragePartitionId};
use ae_url::Origin;

use crate::address::AddressSpace;
use crate::client::{ClientError, NegotiatedProtocol, RedirectMode, Timeouts, shared_tls_config};
use crate::cookies::{Cookie, CookieStore};
use crate::dns::{ConnectionCandidate, ResolverConfig};
use crate::headers::Headers;
use crate::partition::NetworkPartitionKey;
use crate::security::HstsStore;
use crate::ua::UserAgent;

pub use loader::{
    CookieSelection, is_same_site_for_cookies, select_cookie_header, store_response_cookies,
};
pub use pool::{PoolLimits, PoolStats};
use reactor::{ReactorHandle, ReactorMsg};
pub use resolver::{InitialTransport, ResolverStats, select_initial_transport};

/// Default per-load flow-control credit (256 KiB).
pub const DEFAULT_INITIAL_CREDIT: usize = 256 * 1024;

/// Opaque unique identifier for one active or completed load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LoadId(u64);

impl LoadId {
    /// Identifier minted by a [`LoadTransport`] other than [`NetworkService`].
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw numeric identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// RFC 9218 Extensible Priority parameters for one load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestPriority {
    /// Urgency `0..=7` (`0` = highest, `3` = default, `7` = lowest).
    pub urgency: u8,
    /// Whether the response can be processed incrementally as bytes arrive.
    pub incremental: bool,
}

impl Default for RequestPriority {
    fn default() -> Self {
        Self {
            urgency: 3,
            incremental: false,
        }
    }
}

impl RequestPriority {
    /// Constructs a priority clamping `urgency` to RFC 9218 `0..=7`.
    #[must_use]
    pub const fn new(urgency: u8, incremental: bool) -> Self {
        Self {
            urgency: if urgency > 7 { 7 } else { urgency },
            incremental,
        }
    }
}

/// Fetch request mode. A transport that runs the Fetch protocol itself, such as
/// a renderer's loader endpoint, decides by it what the requester may be handed.
///
/// Spec: WHATWG Fetch §2.2.5 (request mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RequestMode {
    /// The CORS protocol.
    Cors,
    /// An opaque response for an element that may use one.
    #[default]
    NoCors,
    /// Nothing from another origin.
    SameOrigin,
    /// A document.
    Navigate,
}

/// Who asked for a request, as far as a transport that runs the Fetch protocol
/// treats them differently.
///
/// Spec: WHATWG Fetch §2.2.5 (request destination).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RequestDestination {
    /// The document loader, or an element whose kind is not said. Like the
    /// kinds below, it fails on a blocked response.
    #[default]
    Element,
    /// A classic or module script.
    Script,
    /// A style sheet.
    Style,
    /// An image.
    Image,
    /// A web font.
    Font,
    /// A frame's document.
    Frame,
    /// An `object` or `embed` resource.
    Object,
    /// A script's `fetch()`, `XMLHttpRequest` or beacon, whose destination is
    /// the empty string.
    Fetch,
}

/// Description of one request submitted to [`NetworkService::start`].
#[derive(Debug, Clone)]
pub struct RequestDescriptor {
    /// Absolute `http://` or `https://` URL.
    pub url: String,
    /// HTTP method token.
    pub method: String,
    /// Caller request headers.
    pub headers: Headers,
    /// Request body bytes.
    pub body: Vec<u8>,
    /// SPEC §6 partition key.
    pub partition: NetworkPartitionKey,
    /// Whether credentials (cookies) are included and stored.
    pub include_credentials: bool,
    /// Narrows [`Self::include_credentials`] to requests that stay on the
    /// client's origin, for a transport that runs the Fetch protocol.
    pub same_origin_credentials: bool,
    /// Fetch mode, for a transport that runs the Fetch protocol.
    pub mode: RequestMode,
    /// Who asked, for a transport that runs the Fetch protocol.
    pub destination: RequestDestination,
    /// The least public address space the request may connect to; `None` is
    /// no limit, as for a navigation the user asked for.
    pub address_space_limit: Option<AddressSpace>,
    /// Top-level-navigation flag for `SameSite=Lax`.
    pub is_top_level_navigation: bool,
    /// Initiating client origin for RFC 6265bis §5.2 same-site evaluation.
    pub client_origin: Option<Origin>,
    /// Ancestor frame sites for RFC 6265bis §5.2.1 evaluation.
    pub ancestor_frame_sites: Vec<SiteKey>,
    /// Redirect mode (`Follow`, `Error`, `Manual`).
    pub redirect_mode: RedirectMode,
    /// RFC 9218 request priority.
    pub priority: RequestPriority,
    /// Initial body credit granted to the load (`0` holds body bytes until
    /// [`LoadCommand::Credit`] arrives).
    pub initial_credit: usize,
    /// Optional per-request TLS configuration override (testing/pinning).
    pub tls_config: Option<Arc<rustls::ClientConfig>>,
    /// Maximum redirects followed (Fetch uses 20).
    pub max_redirects: u8,
    /// Per-load timeout budgets.
    pub timeouts: Timeouts,
}

impl RequestDescriptor {
    /// Minimal `GET` descriptor with default credit and priority.
    #[must_use]
    pub fn get(url: &str, partition: NetworkPartitionKey) -> Self {
        Self {
            url: url.to_owned(),
            method: "GET".to_owned(),
            headers: Headers::new(),
            body: Vec::new(),
            partition,
            include_credentials: true,
            same_origin_credentials: false,
            mode: RequestMode::NoCors,
            destination: RequestDestination::Element,
            address_space_limit: None,
            is_top_level_navigation: false,
            client_origin: None,
            ancestor_frame_sites: Vec::new(),
            redirect_mode: RedirectMode::Follow,
            priority: RequestPriority::default(),
            initial_credit: DEFAULT_INITIAL_CREDIT,
            tls_config: None,
            max_redirects: 20,
            timeouts: Timeouts::default(),
        }
    }
}

/// Response status line and headers delivered before body chunks.
#[derive(Debug, Clone)]
pub struct ResponseHead {
    /// Final URL for this response hop.
    pub url: String,
    /// HTTP status code.
    pub status: u16,
    /// Reason phrase (empty on HTTP/2).
    pub status_text: String,
    /// Response headers (with `Content-Encoding`/`Content-Length` removed when
    /// transparent decoding is active).
    pub headers: Headers,
    /// Protocol negotiated for this response.
    pub protocol: NegotiatedProtocol,
    /// Whether this response came from the partitioned HTTP cache.
    pub from_cache: bool,
    /// Address space of the peer that sent it; `None` when no connection did.
    pub address_space: Option<AddressSpace>,
    /// What a loader endpoint, which runs the Fetch protocol, handed over.
    /// The network service itself filters nothing and leaves it `None`.
    pub response_type: Option<ae_fetch::ResponseType>,
}

/// Terminal error for a load managed by [`NetworkService`].
#[derive(Debug)]
pub enum LoadError {
    /// Cancelled via [`LoadCommand::Cancel`] or service shutdown.
    Cancelled,
    /// Protocol, TLS, URL, policy, or transport error.
    Client(ClientError),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("load cancelled"),
            Self::Client(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<ClientError> for LoadError {
    fn from(err: ClientError) -> Self {
        Self::Client(err)
    }
}

/// Events streamed from the reactor for one [`LoadId`].
#[derive(Debug)]
pub enum LoadEvent {
    /// A redirect hop is being followed under the same `LoadId`.
    Redirect {
        id: LoadId,
        status: u16,
        location: String,
        next_url: String,
    },
    /// Response headers arrived.
    Head { id: LoadId, head: ResponseHead },
    /// Body bytes delivered within the caller's credit budget.
    Data { id: LoadId, chunk: Vec<u8> },
    /// Load completed cleanly.
    End { id: LoadId },
    /// Load failed or was cancelled.
    Failed { id: LoadId, error: LoadError },
}

/// Control commands sent to the reactor for an active [`LoadId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadCommand {
    /// Abort immediately, closing the socket or sending `RST_STREAM(CANCEL)`.
    Cancel(LoadId),
    /// Update the load's RFC 9218 priority.
    SetPriority(LoadId, RequestPriority),
    /// Grant `bytes` of additional delivery credit (and unpause when `bytes > 0`).
    Credit(LoadId, usize),
    /// Stop delivering body bytes and reading from the socket without discarding credit.
    Pause(LoadId),
}

/// Something that runs loads: the [`NetworkService`] itself, or a sandboxed
/// client that forwards them to the process that owns one.
///
/// A renderer has no socket. It holds a transport whose requests travel over an
/// endpoint the browser minted, so page code uses one loader everywhere.
pub trait LoadTransport: Send + Sync + fmt::Debug {
    /// Starts one request; its events arrive on the returned receiver.
    ///
    /// # Errors
    /// Returns [`ClientError`] when the request cannot be submitted.
    fn start(&self, desc: RequestDescriptor) -> Result<(LoadId, Receiver<LoadEvent>), ClientError>;

    /// Cancels `id`.
    ///
    /// # Errors
    /// Returns [`ClientError`] when the transport is gone.
    fn cancel(&self, id: LoadId) -> Result<(), ClientError>;

    /// Grants `bytes` of body delivery credit to `id`.
    ///
    /// # Errors
    /// Returns [`ClientError`] when the transport is gone.
    fn credit(&self, id: LoadId, bytes: usize) -> Result<(), ClientError>;
}

impl LoadTransport for NetworkService {
    fn start(&self, desc: RequestDescriptor) -> Result<(LoadId, Receiver<LoadEvent>), ClientError> {
        Self::start(self, desc)
    }

    fn cancel(&self, id: LoadId) -> Result<(), ClientError> {
        Self::cancel(self, id)
    }

    fn credit(&self, id: LoadId, bytes: usize) -> Result<(), ClientError> {
        Self::credit(self, id, bytes)
    }
}

/// Shared state owned by the reactor for one [`StoragePartitionId`].
///
/// The HTTP cache is held once on the reactor thread keyed by
/// [`crate::cache::CachePartitionKey`] so one global memory+disk LRU budget
/// governs all storage partitions.
#[derive(Debug, Default)]
pub struct PartitionState {
    /// Partitioned cookie jar (CHIPS-aware).
    pub cookies: CookieStore,
    /// HSTS host policy cache.
    pub hsts: HstsStore,
}

/// Single-reactor in-process networking service.
pub struct NetworkService {
    reactor: ReactorHandle,
    next_id: AtomicU64,
}

impl fmt::Debug for NetworkService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetworkService")
            .field("reactor_thread_id", &self.reactor.thread_id)
            .field("active_loads", &self.active_loads())
            .finish_non_exhaustive()
    }
}

impl NetworkService {
    /// Creates a service using the platform-verified shared TLS configuration.
    pub fn with_platform_tls(user_agent: UserAgent) -> Result<Self, ClientError> {
        Self::new(user_agent, shared_tls_config()?)
    }

    /// Creates a service using `tls_config` as the default client TLS configuration.
    pub fn new(
        user_agent: UserAgent,
        tls_config: Arc<rustls::ClientConfig>,
    ) -> Result<Self, ClientError> {
        Self::with_all_configs(
            user_agent,
            tls_config,
            ResolverConfig::system(),
            PoolLimits::default(),
            None,
        )
    }

    /// Creates a service configured with explicit DNS transports, split-horizon
    /// fallback, and Happy Eyeballs v3 pacing.
    pub fn with_resolver_config(
        user_agent: UserAgent,
        tls_config: Arc<rustls::ClientConfig>,
        resolver_config: ResolverConfig,
    ) -> Result<Self, ClientError> {
        Self::with_all_configs(
            user_agent,
            tls_config,
            resolver_config,
            PoolLimits::default(),
            None,
        )
    }

    /// Creates a service using `tls_config` and custom HTTP/2 pool limits.
    pub fn with_limits(
        user_agent: UserAgent,
        tls_config: Arc<rustls::ClientConfig>,
        limits: PoolLimits,
    ) -> Result<Self, ClientError> {
        Self::with_all_configs(
            user_agent,
            tls_config,
            ResolverConfig::system(),
            limits,
            None,
        )
    }

    /// Creates a service with explicit DNS resolver and HTTP/2 pool limits.
    pub fn with_configs(
        user_agent: UserAgent,
        tls_config: Arc<rustls::ClientConfig>,
        resolver_config: ResolverConfig,
        limits: PoolLimits,
    ) -> Result<Self, ClientError> {
        Self::with_all_configs(user_agent, tls_config, resolver_config, limits, None)
    }

    /// Creates a service backed by a persistent disk HTTP cache and HSTS store under `dir`.
    pub fn with_disk_cache(
        user_agent: UserAgent,
        tls_config: Arc<rustls::ClientConfig>,
        dir: PathBuf,
        max_memory_bytes: usize,
        max_disk_bytes: usize,
    ) -> Result<Self, ClientError> {
        Self::with_all_configs(
            user_agent,
            tls_config,
            ResolverConfig::system(),
            PoolLimits::default(),
            Some((dir, max_memory_bytes, max_disk_bytes)),
        )
    }

    /// Creates a service with explicit DNS resolver, HTTP/2 pool limits, and optional disk cache.
    pub fn with_all_configs(
        user_agent: UserAgent,
        tls_config: Arc<rustls::ClientConfig>,
        resolver_config: ResolverConfig,
        limits: PoolLimits,
        disk_config: Option<(PathBuf, usize, usize)>,
    ) -> Result<Self, ClientError> {
        let reactor =
            ReactorHandle::spawn(user_agent, tls_config, resolver_config, limits, disk_config)?;
        Ok(Self {
            reactor,
            next_id: AtomicU64::new(1),
        })
    }

    /// Resolves `(host, port, scheme)` asynchronously on the service's DNS worker
    /// without blocking the reactor thread, returning Happy Eyeballs v3 candidates.
    pub fn resolve_host(
        &self,
        partition: StoragePartitionId,
        host: &str,
        port: u16,
        scheme: &str,
    ) -> Result<Vec<ConnectionCandidate>, ClientError> {
        let id = LoadId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (reply, rx) = mpsc::channel();
        self.reactor.send_msg(ReactorMsg::ResolveOnly {
            id,
            partition,
            host: host.to_owned(),
            port,
            scheme: scheme.to_owned(),
            reply,
        })?;
        rx.recv()
            .map_err(|_| ClientError::Transport("reactor stopped before DNS reply".to_owned()))?
    }

    /// Returns a snapshot of async DNS cache and coalescing statistics.
    pub fn resolver_stats(&self) -> Result<(ResolverStats, usize), ClientError> {
        let (reply, rx) = mpsc::channel();
        self.reactor.send_msg(ReactorMsg::ResolverStats { reply })?;
        rx.recv()
            .map_err(|_| ClientError::Transport("reactor stopped before stats reply".to_owned()))
    }

    /// Starts one request on the shared reactor thread.
    pub fn start(
        &self,
        desc: RequestDescriptor,
    ) -> Result<(LoadId, Receiver<LoadEvent>), ClientError> {
        let (event_tx, event_rx) = mpsc::channel();
        Ok((self.start_into(desc, event_tx)?, event_rx))
    }

    /// [`Self::start`] sending this load's events on the caller's channel.
    ///
    /// # Errors
    /// Returns [`ClientError`] when the reactor has stopped.
    pub fn start_into(
        &self,
        desc: RequestDescriptor,
        event_tx: Sender<LoadEvent>,
    ) -> Result<LoadId, ClientError> {
        let id = LoadId(self.next_id.fetch_add(1, Ordering::Relaxed));
        self.reactor.send_msg(ReactorMsg::Start {
            id,
            desc,
            event_tx,
            trace: phase_trace::current_session().map(RequestTrace::new),
        })?;
        Ok(id)
    }

    /// Sends a control command (`Cancel`, `SetPriority`, `Credit`, `Pause`).
    pub fn send(&self, cmd: LoadCommand) -> Result<(), ClientError> {
        self.reactor.send_msg(ReactorMsg::Command(cmd))
    }

    /// Cancels `id`, closing its socket or sending HTTP/2 `RST_STREAM(CANCEL)`.
    pub fn cancel(&self, id: LoadId) -> Result<(), ClientError> {
        self.send(LoadCommand::Cancel(id))
    }

    /// Updates `id`'s RFC 9218 priority.
    pub fn set_priority(&self, id: LoadId, priority: RequestPriority) -> Result<(), ClientError> {
        self.send(LoadCommand::SetPriority(id, priority))
    }

    /// Grants `bytes` of body delivery credit to `id` (unpausing if `bytes > 0`).
    pub fn credit(&self, id: LoadId, bytes: usize) -> Result<(), ClientError> {
        self.send(LoadCommand::Credit(id, bytes))
    }

    /// Pauses body delivery and socket reads for `id` without losing banked credit.
    pub fn pause(&self, id: LoadId) -> Result<(), ClientError> {
        self.send(LoadCommand::Pause(id))
    }

    /// Inserts a cookie directly into the shared per-partition jar.
    pub fn store_cookie(
        &self,
        partition: StoragePartitionId,
        cookie: Cookie,
        top_level_partition: Option<String>,
        now_unix: u64,
        from_secure_scheme: bool,
    ) -> Result<(), ClientError> {
        self.reactor.send_msg(ReactorMsg::StoreCookie {
            partition,
            cookie,
            top_level_partition,
            now_unix,
            from_secure_scheme,
        })
    }

    /// Queries the single cookie-selection implementation inside the service.
    pub fn select_cookies(
        &self,
        partition: NetworkPartitionKey,
        url: &str,
        client_origin: Option<Origin>,
        ancestor_frame_sites: Vec<SiteKey>,
        is_top_level_navigation: bool,
        method: &str,
        now_unix: u64,
    ) -> Result<Option<String>, ClientError> {
        let (reply, rx) = mpsc::channel();
        self.reactor.send_msg(ReactorMsg::SelectCookies {
            partition,
            url: url.to_owned(),
            client_origin,
            ancestor_frame_sites,
            is_top_level_navigation,
            method: method.to_owned(),
            now_unix,
            reply,
        })?;
        rx.recv()
            .map_err(|_| ClientError::Transport("reactor stopped before cookie reply".to_owned()))
    }

    /// Clears every cookie, every cache entry, or both, of one storage
    /// partition.
    ///
    /// # Errors
    /// Returns [`ClientError`] when the reactor has stopped.
    pub fn clear_storage_partition(
        &self,
        partition: StoragePartitionId,
        cookies: bool,
        cache: bool,
    ) -> Result<(), ClientError> {
        let (reply, rx) = mpsc::channel();
        self.reactor.send_msg(ReactorMsg::ClearStorage {
            partition,
            cookies,
            cache,
            reply,
        })?;
        rx.recv()
            .map_err(|_| ClientError::Transport("reactor stopped before clearing".to_owned()))
    }

    /// Clears cookie and cache state for `partition`.
    pub fn clear_partition(&self, partition: &NetworkPartitionKey) -> Result<(), ClientError> {
        let (reply, rx) = mpsc::channel();
        self.reactor.send_msg(ReactorMsg::ClearPartition {
            partition: partition.clone(),
            reply,
        })?;
        rx.recv()
            .map_err(|_| ClientError::Transport("reactor stopped before clear reply".to_owned()))
    }

    /// Returns a snapshot of HTTP/2 pool and coalescing metrics.
    pub fn pool_stats(&self) -> Result<PoolStats, ClientError> {
        let (reply, rx) = mpsc::channel();
        self.reactor.send_msg(ReactorMsg::PoolStats { reply })?;
        rx.recv().map_err(|_| {
            ClientError::Transport("reactor stopped before pool stats reply".to_owned())
        })
    }

    /// OS thread id of the single reactor thread.
    #[must_use]
    pub const fn reactor_thread_id(&self) -> ThreadId {
        self.reactor.thread_id
    }

    /// Number of currently active loads tracked by the reactor.
    #[must_use]
    pub fn active_loads(&self) -> usize {
        self.reactor.active_loads.load(Ordering::Acquire)
    }

    /// Number of `poll.poll` iterations performed so far (used to verify idle sleep).
    #[must_use]
    pub fn poll_iterations(&self) -> u64 {
        self.reactor.poll_iterations.load(Ordering::Relaxed)
    }
}
