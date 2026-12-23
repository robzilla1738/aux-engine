//! Single-threaded `mio` reactor for `NetworkService`.
//!
//! Runs all concurrent HTTP/1.1, multiplexed HTTP/2, and TLS transfers on one
//! OS thread with zero per-request threads, 0.0% idle CPU when waiting in
//! `poll.poll`, microsecond wakeup for cancellation via `mio::Waker`,
//! credit-gated per-stream backpressure, RFC 9113 §9.1.1 origin coalescing,
//! `GOAWAY`/`REFUSED_STREAM`/`421` retries, and `PING` liveness probes.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use ae_base::phase_trace::{Phase, RequestTrace};
use ae_base::{SiteKey, StoragePartitionId};
use ae_url::{Origin, Url};
use mio::net::TcpStream;
use mio::{Events, Interest, Poll, Token, Waker};
use rustls::ClientConnection;

use crate::address::AddressSpace;
use crate::cache::{
    CacheDecision, CachedResponse, HttpCache, NoVarySearch, age_value, freshness_lifetime,
    is_storable_with_validators, now_unix, parse_http_date,
};
use crate::client::{ClientError, NegotiatedProtocol, TimeoutStage};
use crate::cookies::Cookie;
use crate::dns::{ConnectionCandidate, ResolverConfig};
use crate::h2::{
    CLIENT_INITIAL_CONN_WINDOW, CLIENT_INITIAL_STREAM_WINDOW, ERROR_CANCEL, ERROR_REFUSED_STREAM,
    ExtensiblePriority, H2Connection, H2Event,
};
use crate::headers::{HeaderName, HeaderValue, Headers};
use crate::partition::NetworkPartitionKey;
use crate::security::{ClearSiteData, HstsStore, is_potentially_trustworthy_host};
use crate::tls::{self, ALPN_H2};
use crate::ua::UserAgent;

use super::loader::{
    CookieSelection, H1Decoder, RedirectDecision, ResponseBodyQueue, build_h2_request_fields,
    build_http1_request_bytes, is_redirect, is_same_site_for_cookies, parse_h2_response_headers,
    resolve_redirect, select_cookie_header, store_response_cookies,
};
use super::pool::{
    ConnId, H2Pool, PoolKey, PoolLimits, PoolStats, PooledConn, PooledConnState, PooledH2,
    RetryKind, is_idempotent_method, pick_best_waiter,
};
use super::resolver::{AsyncResolver, HappyEyeballsRacer, LookupDispatch, ResolverStats};
use super::{
    LoadCommand, LoadError, LoadEvent, LoadId, PartitionState, RequestDescriptor, RequestPriority,
    ResponseHead,
};

const WAKE_TOKEN: Token = Token(0);
const READ_BUF_BYTES: usize = 64 * 1024;
const EVENTS_CAPACITY: usize = 1024;
const MAX_CACHE_CAPTURE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
enum TokenOwner {
    Load(usize),
    Race { slot_idx: usize, attempt_id: usize },
    Conn(usize),
    ConnRace { conn_idx: usize, attempt_id: usize },
}

/// Internal messages sent to the single reactor thread.
pub(crate) enum ReactorMsg {
    Start {
        id: LoadId,
        desc: RequestDescriptor,
        event_tx: Sender<LoadEvent>,
        trace: Option<RequestTrace>,
    },
    Command(LoadCommand),
    ResolveOnly {
        id: LoadId,
        partition: StoragePartitionId,
        host: String,
        port: u16,
        scheme: String,
        reply: Sender<Result<Vec<ConnectionCandidate>, ClientError>>,
    },
    ResolverStats {
        reply: Sender<(ResolverStats, usize)>,
    },
    StoreCookie {
        partition: StoragePartitionId,
        cookie: Cookie,
        top_level_partition: Option<String>,
        now_unix: u64,
        from_secure_scheme: bool,
    },
    SelectCookies {
        partition: NetworkPartitionKey,
        url: String,
        client_origin: Option<Origin>,
        ancestor_frame_sites: Vec<SiteKey>,
        is_top_level_navigation: bool,
        method: String,
        now_unix: u64,
        reply: Sender<Option<String>>,
    },
    ClearPartition {
        partition: NetworkPartitionKey,
        reply: Sender<()>,
    },
    ClearStorage {
        partition: StoragePartitionId,
        cookies: bool,
        cache: bool,
        reply: Sender<()>,
    },
    PoolStats {
        reply: Sender<PoolStats>,
    },
    Shutdown,
}

/// Shared handle to the running reactor thread.
pub(crate) struct ReactorHandle {
    pub(crate) tx: Sender<ReactorMsg>,
    pub(crate) waker: Arc<Waker>,
    pub(crate) thread_id: ThreadId,
    pub(crate) active_loads: Arc<AtomicUsize>,
    pub(crate) poll_iterations: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
}

impl ReactorHandle {
    pub(crate) fn spawn(
        user_agent: UserAgent,
        tls_config: Arc<rustls::ClientConfig>,
        resolver_config: ResolverConfig,
        limits: PoolLimits,
        disk_config: Option<(PathBuf, usize, usize)>,
    ) -> Result<Self, ClientError> {
        let (cache, disk_dir) = match disk_config {
            Some((dir, max_mem, max_disk)) => {
                let cache = HttpCache::with_disk(dir.join("cache"), max_mem, max_disk)
                    .map_err(|e| ClientError::Transport(format!("open disk cache: {e}")))?;
                (cache, Some(dir))
            }
            None => (HttpCache::default(), None),
        };
        let poll =
            Poll::new().map_err(|e| ClientError::Transport(format!("create reactor poll: {e}")))?;
        let waker = Arc::new(
            Waker::new(poll.registry(), WAKE_TOKEN)
                .map_err(|e| ClientError::Transport(format!("create reactor waker: {e}")))?,
        );
        let (tx, rx) = mpsc::channel();
        let active_loads = Arc::new(AtomicUsize::new(0));
        let poll_iterations = Arc::new(AtomicU64::new(0));
        let active_clone = Arc::clone(&active_loads);
        let iters_clone = Arc::clone(&poll_iterations);
        let waker_clone = Arc::clone(&waker);
        let (ready_tx, ready_rx) = mpsc::channel();

        let join = thread::Builder::new()
            .name("ae-net-reactor".to_owned())
            .spawn(move || {
                let _ = ready_tx.send(thread::current().id());
                let mut reactor = Reactor {
                    poll,
                    rx,
                    user_agent,
                    default_tls: tls_config,
                    resolver: AsyncResolver::new(resolver_config, waker_clone),
                    resolve_waiters: HashMap::new(),
                    partitions: HashMap::new(),
                    pool: H2Pool::new(limits),
                    cache,
                    disk_dir,
                    slots: Vec::new(),
                    by_id: HashMap::new(),
                    token_owners: HashMap::new(),
                    conn_tokens: HashMap::new(),
                    next_token: 1,
                    active_loads: active_clone,
                    poll_iterations: iters_clone,
                    shutdown: false,
                };
                reactor.run();
            })
            .map_err(|e| ClientError::Transport(format!("spawn reactor thread: {e}")))?;

        let thread_id = ready_rx
            .recv()
            .map_err(|_| ClientError::Transport("reactor thread exited before start".to_owned()))?;

        Ok(Self {
            tx,
            waker,
            thread_id,
            active_loads,
            poll_iterations,
            join: Some(join),
        })
    }

    pub(crate) fn send_msg(&self, msg: ReactorMsg) -> Result<(), ClientError> {
        self.tx
            .send(msg)
            .map_err(|_| ClientError::Transport("reactor thread stopped".to_owned()))?;
        self.waker
            .wake()
            .map_err(|e| ClientError::Transport(format!("wake reactor: {e}")))
    }
}

impl Drop for ReactorHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(ReactorMsg::Shutdown);
        let _ = self.waker.wake();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct Reactor {
    poll: Poll,
    rx: Receiver<ReactorMsg>,
    user_agent: UserAgent,
    default_tls: Arc<rustls::ClientConfig>,
    resolver: AsyncResolver,
    resolve_waiters: HashMap<LoadId, Sender<Result<Vec<ConnectionCandidate>, ClientError>>>,
    partitions: HashMap<StoragePartitionId, PartitionState>,
    pool: H2Pool,
    cache: HttpCache,
    disk_dir: Option<PathBuf>,
    slots: Vec<Option<ActiveLoad>>,
    by_id: HashMap<LoadId, usize>,
    token_owners: HashMap<Token, TokenOwner>,
    conn_tokens: HashMap<usize, Token>,
    next_token: usize,
    active_loads: Arc<AtomicUsize>,
    poll_iterations: Arc<AtomicU64>,
    shutdown: bool,
}

impl Reactor {
    fn alloc_token(&mut self) -> Token {
        let mut raw = self.next_token;
        if raw == 0 {
            raw = 1;
        }
        while self.token_owners.contains_key(&Token(raw)) {
            raw = raw.wrapping_add(1).max(1);
        }
        self.next_token = raw.wrapping_add(1).max(1);
        Token(raw)
    }

    fn run(&mut self) {
        let mut events = Events::with_capacity(EVENTS_CAPACITY);
        let mut read_buf = vec![0u8; READ_BUF_BYTES];

        while !self.shutdown {
            self.drain_messages();
            self.drain_dns_completions();
            if self.shutdown {
                break;
            }
            self.check_deadlines();
            let timeout = self.next_timeout();
            self.poll_iterations.fetch_add(1, Ordering::Relaxed);
            match self.poll.poll(&mut events, timeout) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
            let mut woke = false;
            for event in &events {
                let raw = event.token().0;
                if raw == WAKE_TOKEN.0 {
                    woke = true;
                    continue;
                }
                let Some(owner) = self.token_owners.get(&event.token()).copied() else {
                    continue;
                };
                match owner {
                    TokenOwner::Load(slot_idx) => {
                        self.drive_slot(
                            slot_idx,
                            event.is_readable(),
                            event.is_writable(),
                            &mut read_buf,
                        );
                    }
                    TokenOwner::Race {
                        slot_idx,
                        attempt_id,
                    } => {
                        self.drive_race_attempt(slot_idx, attempt_id, &mut read_buf);
                    }
                    TokenOwner::Conn(conn_idx) => {
                        self.drive_conn(
                            conn_idx,
                            event.is_readable(),
                            event.is_writable(),
                            &mut read_buf,
                        );
                    }
                    TokenOwner::ConnRace {
                        conn_idx,
                        attempt_id,
                    } => {
                        self.drive_conn_race_attempt(conn_idx, attempt_id, &mut read_buf);
                    }
                }
            }
            if woke {
                self.drain_messages();
                self.drain_dns_completions();
            }
            self.check_deadlines();
        }

        // Clean teardown: deregister and drop every remaining socket and pooled conn.
        for conn_idx in 0..self.pool.slots.len() {
            if let Some(mut conn) = self.pool.remove_conn(conn_idx) {
                deregister_conn(
                    &self.poll,
                    &mut conn,
                    conn_idx,
                    &mut self.conn_tokens,
                    &mut self.token_owners,
                );
            }
        }
        for slot_idx in 0..self.slots.len() {
            if let Some(mut load) = self.slots[slot_idx].take() {
                load.deregister(&self.poll, &mut self.token_owners);
                let _ = load.event_tx.send(LoadEvent::Failed {
                    id: load.id,
                    error: LoadError::Cancelled,
                });
            }
        }
        self.token_owners.clear();
        self.by_id.clear();
        self.active_loads.store(0, Ordering::Release);
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                ReactorMsg::Start {
                    id,
                    desc,
                    event_tx,
                    trace,
                } => self.start_load(id, desc, event_tx, trace),
                ReactorMsg::Command(cmd) => self.handle_command(cmd),
                ReactorMsg::ResolveOnly {
                    id,
                    partition,
                    host,
                    port,
                    scheme,
                    reply,
                } => match self
                    .resolver
                    .lookup_or_enqueue(id, partition, &host, port, &scheme)
                {
                    Ok(LookupDispatch::Ready(candidates)) => {
                        let _ = reply.send(Ok(candidates));
                    }
                    Ok(LookupDispatch::CachedNegative) => {
                        let _ = reply.send(Err(ClientError::Transport(format!(
                            "resolve {host}: cached NXDOMAIN"
                        ))));
                    }
                    Ok(LookupDispatch::Pending) => {
                        self.resolve_waiters.insert(id, reply);
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err));
                    }
                },
                ReactorMsg::ResolverStats { reply } => {
                    let _ = reply.send((self.resolver.stats(), self.resolver.cache_len()));
                }
                ReactorMsg::StoreCookie {
                    partition,
                    cookie,
                    top_level_partition,
                    now_unix,
                    from_secure_scheme,
                } => {
                    self.partitions.entry(partition).or_default().cookies.store(
                        cookie,
                        top_level_partition,
                        now_unix,
                        from_secure_scheme,
                    );
                }
                ReactorMsg::SelectCookies {
                    partition,
                    url,
                    client_origin,
                    ancestor_frame_sites,
                    is_top_level_navigation,
                    method,
                    now_unix,
                    reply,
                } => {
                    let result = Url::parse(&url).ok().and_then(|parsed| {
                        let state = self.partitions.get(&partition.storage_partition)?;
                        let host = parsed.hostname();
                        if host.is_empty() {
                            return None;
                        }
                        let target = request_target(&parsed);
                        let secure = parsed.scheme() == "https";
                        let same_site = is_same_site_for_cookies(
                            &partition,
                            client_origin.as_ref(),
                            &ancestor_frame_sites,
                            &parsed,
                        );
                        select_cookie_header(
                            &state.cookies,
                            &partition,
                            &CookieSelection {
                                include_credentials: true,
                                is_top_level_navigation,
                                method: &method,
                                host: &host,
                                target: &target,
                                secure,
                                same_site_for_cookies: same_site,
                                now_unix,
                            },
                        )
                    });
                    let _ = reply.send(result);
                }
                ReactorMsg::ClearPartition { partition, reply } => {
                    if let Some(state) = self.partitions.get_mut(&partition.storage_partition) {
                        state.cookies.clear_partition(&partition);
                    }
                    self.cache.clear_partition(&partition);
                    let _ = reply.send(());
                }
                ReactorMsg::ClearStorage {
                    partition,
                    cookies,
                    cache,
                    reply,
                } => {
                    if cookies && let Some(state) = self.partitions.get_mut(&partition) {
                        state.cookies.clear();
                    }
                    if cache {
                        self.cache.clear_storage_partition(partition);
                    }
                    let _ = reply.send(());
                }
                ReactorMsg::PoolStats { reply } => {
                    let _ = reply.send(self.pool.snapshot_stats());
                }
                ReactorMsg::Shutdown => {
                    self.shutdown = true;
                    break;
                }
            }
        }
    }

    fn alloc_slot(&mut self, load: ActiveLoad) -> usize {
        let id = load.id;
        let idx = if let Some(free) = self.slots.iter().position(Option::is_none) {
            self.slots[free] = Some(load);
            free
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(load));
            idx
        };
        self.by_id.insert(id, idx);
        self.active_loads.store(self.by_id.len(), Ordering::Release);
        idx
    }

    fn remove_slot(&mut self, slot_idx: usize) -> Option<ActiveLoad> {
        let mut load = self.slots.get_mut(slot_idx)?.take()?;
        load.deregister(&self.poll, &mut self.token_owners);
        self.resolver.cancel_waiter(load.id);
        load.trace = None;
        self.by_id.remove(&load.id);
        self.active_loads.store(self.by_id.len(), Ordering::Release);
        Some(load)
    }

    fn finish_error(&mut self, slot_idx: usize, error: LoadError) {
        if let Some(load) = self.remove_slot(slot_idx) {
            let _ = load.event_tx.send(LoadEvent::Failed { id: load.id, error });
        }
    }

    fn finish_end(&mut self, slot_idx: usize) {
        if let Some(mut load) = self.remove_slot(slot_idx) {
            if let Some(capture) = load.cache_capture.take() {
                capture.commit(&load.desc, &mut self.cache);
            }
            let _ = load.event_tx.send(LoadEvent::End { id: load.id });
        }
    }

    fn finish_error_by_id(&mut self, id: LoadId, error: LoadError) {
        if let Some(&slot_idx) = self.by_id.get(&id) {
            self.finish_error(slot_idx, error);
        }
    }

    fn finish_end_by_id(&mut self, id: LoadId) {
        if let Some(&slot_idx) = self.by_id.get(&id) {
            self.finish_end(slot_idx);
        }
    }

    fn start_load(
        &mut self,
        id: LoadId,
        desc: RequestDescriptor,
        event_tx: Sender<LoadEvent>,
        trace: Option<RequestTrace>,
    ) {
        let credit = desc.initial_credit;
        let priority = desc.priority;
        let deadline = desc.timeouts.total.map(|d| Instant::now() + d);
        let load = ActiveLoad {
            id,
            desc,
            event_tx,
            credit,
            paused: false,
            priority,
            redirects_done: 0,
            redirect_chain_same_site: true,
            retries: 0,
            disallow_coalescing: false,
            deadline,
            stage: LoadStage::Empty,
            token: None,
            cached_for_revalidation: None,
            hop_revalidation_headers: Vec::new(),
            normalized_uri: String::new(),
            cache_capture: None,
            trace,
        };
        let slot_idx = self.alloc_slot(load);
        if let Err(err) = self.begin_hop(slot_idx) {
            self.finish_error(slot_idx, LoadError::Client(err));
        }
    }

    fn begin_hop(&mut self, slot_idx: usize) -> Result<(), ClientError> {
        self.begin_hop_inner(slot_idx, true)
    }

    fn begin_hop_inner(&mut self, slot_idx: usize, pool_opt_in: bool) -> Result<(), ClientError> {
        let (
            load_id,
            partition,
            mut url,
            include_credentials,
            is_top_level,
            method,
            req_headers,
            redirect_same_site,
            client_origin,
            ancestors,
            raw_url,
        ) = {
            let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut) else {
                return Ok(());
            };
            load.cached_for_revalidation = None;
            load.hop_revalidation_headers.clear();
            load.normalized_uri.clear();
            load.cache_capture = None;
            let parsed =
                Url::parse(&load.desc.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
            (
                load.id,
                load.desc.partition.clone(),
                parsed,
                load.desc.include_credentials,
                load.desc.is_top_level_navigation,
                load.desc.method.clone(),
                load.desc.headers.clone(),
                load.redirect_chain_same_site,
                load.desc.client_origin.clone(),
                load.desc.ancestor_frame_sites.clone(),
                load.desc.url.clone(),
            )
        };
        let now = now_unix();
        let state = partition_state_mut(
            &mut self.partitions,
            self.disk_dir.as_deref(),
            partition.storage_partition,
            now,
        );
        if url.scheme() == "http"
            && let Some(upgraded) = state.hsts.upgrade_url(&raw_url, now)
        {
            url = Url::parse(&upgraded).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
            if let Some(load) = self.slots[slot_idx].as_mut() {
                load.desc.url = upgraded;
            }
        }
        let scheme = url.scheme().to_owned();
        if !matches!(scheme.as_str(), "http" | "https") {
            return Err(ClientError::UnsupportedScheme(scheme));
        }
        let host = url.hostname();
        if host.is_empty() {
            return Err(ClientError::InvalidUrl("URL missing host".to_owned()));
        }
        let port = url
            .port_or_known_default()
            .ok_or_else(|| ClientError::InvalidUrl("URL missing port".to_owned()))?;
        let uri = url.serialize(true);
        if let Some(load) = self.slots[slot_idx].as_mut() {
            load.normalized_uri.clone_from(&uri);
        }
        if matches!(method.as_str(), "GET" | "HEAD") {
            let (mut decision, mut entry) =
                self.cache
                    .lookup_arc(&partition, &method, &uri, &req_headers, now);
            // What came from a network the request may not reach is not its to
            // have from the cache either.
            let limit = self.slots[slot_idx]
                .as_ref()
                .and_then(|load| load.desc.address_space_limit);
            if entry.as_ref().and_then(|cached| cached.address_space) > limit && limit.is_some() {
                (decision, entry) = (CacheDecision::Miss, None);
            }
            match decision {
                CacheDecision::Fresh => {
                    if let Some(cached) = entry {
                        let done = self.slots[slot_idx]
                            .as_mut()
                            .is_some_and(|load| deliver_cached_entry(load, &cached, now));
                        if done {
                            self.finish_end(slot_idx);
                        }
                        return Ok(());
                    }
                }
                CacheDecision::Revalidate | CacheDecision::StaleWhileRevalidate => {
                    if let Some(load) = self.slots[slot_idx].as_mut() {
                        load.cached_for_revalidation = entry;
                    }
                }
                CacheDecision::Miss | CacheDecision::Uncacheable => {}
            }
        }
        if let Some(load) = self.slots[slot_idx].as_mut()
            && let Some(stored) = load.cached_for_revalidation.as_ref()
        {
            for (name, value) in stored.revalidation_headers() {
                if !load.desc.headers.contains(&name) {
                    load.hop_revalidation_headers.push((name, value));
                }
            }
        }
        let state = partition_state_mut(
            &mut self.partitions,
            self.disk_dir.as_deref(),
            partition.storage_partition,
            now,
        );
        let authority = authority_for(&host, port, &scheme);
        let target = request_target(&url);
        let secure = scheme == "https";
        let same_site = redirect_same_site
            && is_same_site_for_cookies(&partition, client_origin.as_ref(), &ancestors, &url);
        let cookie_header = select_cookie_header(
            &state.cookies,
            &partition,
            &CookieSelection {
                include_credentials,
                is_top_level_navigation: is_top_level,
                method: &method,
                host: &host,
                target: &target,
                secure,
                same_site_for_cookies: same_site,
                now_unix: now,
            },
        );
        if let Some(load) = self.slots[slot_idx].as_mut() {
            load.enter_phase(Phase::Dns);
        }
        match self.resolver.lookup_or_enqueue(
            load_id,
            partition.storage_partition,
            &host,
            port,
            &scheme,
        )? {
            LookupDispatch::Ready(candidates) => self.dispatch_candidates(
                slot_idx,
                candidates,
                scheme,
                host,
                port,
                authority,
                target,
                secure,
                cookie_header,
                pool_opt_in,
            ),
            LookupDispatch::CachedNegative => Err(ClientError::Transport(format!(
                "resolve {host}:{port}: cached NXDOMAIN"
            ))),
            LookupDispatch::Pending => {
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.stage = LoadStage::Resolving {
                        scheme,
                        host,
                        port,
                        authority,
                        target,
                        secure,
                        cookie_header,
                        pool_opt_in,
                    };
                }
                Ok(())
            }
        }
    }

    fn drain_dns_completions(&mut self) {
        let completions = self.resolver.drain_completions();
        for (load_id, result) in completions {
            if let Some(reply) = self.resolve_waiters.remove(&load_id) {
                let _ = reply.send(result);
                continue;
            }
            let Some(&slot_idx) = self.by_id.get(&load_id) else {
                continue;
            };
            let pending_ctx = match self.slots.get_mut(slot_idx).and_then(Option::as_mut) {
                Some(load) => match std::mem::replace(&mut load.stage, LoadStage::Empty) {
                    LoadStage::Resolving {
                        scheme,
                        host,
                        port,
                        authority,
                        target,
                        secure,
                        cookie_header,
                        pool_opt_in,
                    } => Some((
                        scheme,
                        host,
                        port,
                        authority,
                        target,
                        secure,
                        cookie_header,
                        pool_opt_in,
                    )),
                    other => {
                        load.stage = other;
                        None
                    }
                },
                None => None,
            };
            let Some((scheme, host, port, authority, target, secure, cookie_header, pool_opt_in)) =
                pending_ctx
            else {
                continue;
            };
            match result {
                Ok(candidates) => {
                    if let Err(err) = self.dispatch_candidates(
                        slot_idx,
                        candidates,
                        scheme,
                        host,
                        port,
                        authority,
                        target,
                        secure,
                        cookie_header,
                        pool_opt_in,
                    ) {
                        self.finish_error(slot_idx, LoadError::Client(err));
                    }
                }
                Err(err) => self.finish_error(slot_idx, LoadError::Client(err)),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_candidates(
        &mut self,
        slot_idx: usize,
        candidates: Vec<ConnectionCandidate>,
        scheme: String,
        host: String,
        port: u16,
        authority: String,
        target: String,
        secure: bool,
        cookie_header: Option<String>,
        pool_opt_in: bool,
    ) -> Result<(), ClientError> {
        let limit = self.slots[slot_idx].as_mut().and_then(|load| {
            load.leave_phase();
            load.desc.address_space_limit
        });
        let candidates = within_address_space(candidates, limit)?;
        if !secure {
            return self.start_race(
                slot_idx,
                candidates,
                scheme,
                host,
                port,
                authority,
                target,
                cookie_header,
            );
        }
        let addrs: Vec<SocketAddr> = candidates.iter().map(|c| c.addr).collect();
        let (id, tls_config, disallow_coalescing, pool_key) = {
            let Some(load) = self.slots.get(slot_idx).and_then(Option::as_ref) else {
                return Ok(());
            };
            let cfg = load
                .desc
                .tls_config
                .clone()
                .unwrap_or_else(|| Arc::clone(&self.default_tls));
            let key = PoolKey::new(
                load.desc.partition.clone(),
                &scheme,
                port,
                load.desc.include_credentials,
                None,
            );
            (load.id, cfg, load.disallow_coalescing, key)
        };
        let fifo_seq = self.pool.next_fifo_seq();
        let waiter_stage = LoadStage::H2Waiter {
            conn_id: ConnId::UNASSIGNED,
            target_host: host.clone(),
            authority,
            target,
            scheme,
            cookie_header,
            resolved_addrs: addrs.clone(),
            fifo_seq,
        };
        if pool_opt_in {
            if let Some((conn_id, _coalesced)) = self.pool.find_established_match(
                &pool_key,
                &host,
                &addrs,
                &tls_config,
                disallow_coalescing,
            ) {
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.stage = set_waiter_conn(waiter_stage, conn_id);
                }
                if let Some(conn) = self.pool.get_mut(conn_id) {
                    conn.waiters.push_back(id);
                }
                self.promote_waiters(conn_id);
                if let Some(&conn_idx) = self.pool.by_id.get(&conn_id) {
                    if let Err(err) = self.flush_conn_out(conn_idx) {
                        self.close_conn(conn_idx, Some(err));
                        return Ok(());
                    }
                    let _ = self.register_conn(conn_idx);
                }
                return Ok(());
            }
            if let Some(conn_id) = self.pool.find_pending_match(
                &pool_key,
                &host,
                &addrs,
                &tls_config,
                disallow_coalescing,
            ) {
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.stage = set_waiter_conn(waiter_stage, conn_id);
                }
                if let Some(conn) = self.pool.get_mut(conn_id) {
                    conn.waiters.push_back(id);
                }
                return Ok(());
            }
            if let Some(evict_idx) = self.pool.find_lru_idle_to_evict() {
                self.close_conn(evict_idx, None);
                self.pool.stats.connections_evicted =
                    self.pool.stats.connections_evicted.saturating_add(1);
            }
            if self.pool.count_for_host(&pool_key, &host)
                >= self.pool.limits.max_connections_per_host
            {
                return Err(ClientError::Transport(format!(
                    "connection pool limit reached for {host}"
                )));
            }
        }
        let mut racer = HappyEyeballsRacer::new(candidates, self.resolver.attempt_delay());
        let first = racer.launch_next(Instant::now()).ok_or_else(|| {
            ClientError::Transport(format!(
                "connect {host}: {}",
                racer
                    .last_error
                    .as_deref()
                    .unwrap_or("no reachable candidate")
            ))
        })?;
        let target_ips: Vec<IpAddr> = addrs.iter().map(SocketAddr::ip).collect();
        let mut trace = self.slots[slot_idx]
            .as_ref()
            .and_then(|load| load.trace.as_ref())
            .map(|trace| trace.clock.share());
        if let Some(trace) = &mut trace {
            trace.enter(Phase::Connect);
        }
        let (conn_idx, conn_id) = self.pool.alloc_conn(
            pool_key,
            host,
            target_ips,
            tls_config,
            PooledConnState::Racing(racer),
            trace,
        );
        if let Some(load) = self.slots[slot_idx].as_mut() {
            load.stage = set_waiter_conn(waiter_stage, conn_id);
        }
        if let Some(conn) = self.pool.slots[conn_idx].as_mut() {
            conn.waiters.push_back(id);
        }
        if let Err(err) = self.register_conn_race_attempt(conn_idx, first) {
            self.close_conn(conn_idx, Some(ClientError::Transport(err.to_string())));
            return Err(err);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn start_race(
        &mut self,
        slot_idx: usize,
        candidates: Vec<ConnectionCandidate>,
        scheme: String,
        host: String,
        port: u16,
        authority: String,
        target: String,
        cookie_header: Option<String>,
    ) -> Result<(), ClientError> {
        let mut racer = HappyEyeballsRacer::new(candidates, self.resolver.attempt_delay());
        let first = racer.launch_next(Instant::now());
        if first.is_none() {
            return Err(ClientError::Transport(format!(
                "connect {host}: {}",
                racer
                    .last_error
                    .unwrap_or_else(|| "no reachable candidate".to_owned())
            )));
        }
        if let Some(load) = self.slots[slot_idx].as_mut() {
            load.enter_phase(Phase::Connect);
            load.stage = LoadStage::Racing {
                racer,
                scheme,
                host,
                port,
                authority,
                target,
                cookie_header,
            };
        }
        if let Some(attempt_idx) = first {
            self.register_race_attempt(slot_idx, attempt_idx)?;
        }
        Ok(())
    }

    fn register_race_attempt(
        &mut self,
        slot_idx: usize,
        attempt_idx: usize,
    ) -> Result<(), ClientError> {
        let token = self.alloc_token();
        let attempt_id = {
            let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut) else {
                return Ok(());
            };
            let LoadStage::Racing { racer, .. } = &mut load.stage else {
                return Ok(());
            };
            let Some(attempt) = racer.attempts.get_mut(attempt_idx) else {
                return Ok(());
            };
            self.poll
                .registry()
                .register(
                    &mut attempt.tcp,
                    token,
                    Interest::READABLE | Interest::WRITABLE,
                )
                .map_err(|e| ClientError::Transport(format!("poll register race: {e}")))?;
            attempt.token = Some(token);
            attempt.attempt_id
        };
        self.token_owners.insert(
            token,
            TokenOwner::Race {
                slot_idx,
                attempt_id,
            },
        );
        Ok(())
    }

    fn register_conn_race_attempt(
        &mut self,
        conn_idx: usize,
        attempt_idx: usize,
    ) -> Result<(), ClientError> {
        let token = self.alloc_token();
        let attempt_id = {
            let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut) else {
                return Ok(());
            };
            let PooledConnState::Racing(racer) = &mut conn.state else {
                return Ok(());
            };
            let Some(attempt) = racer.attempts.get_mut(attempt_idx) else {
                return Ok(());
            };
            self.poll
                .registry()
                .register(
                    &mut attempt.tcp,
                    token,
                    Interest::READABLE | Interest::WRITABLE,
                )
                .map_err(|e| ClientError::Transport(format!("poll register conn race: {e}")))?;
            attempt.token = Some(token);
            attempt.attempt_id
        };
        self.token_owners.insert(
            token,
            TokenOwner::ConnRace {
                conn_idx,
                attempt_id,
            },
        );
        Ok(())
    }

    fn drive_race_attempt(&mut self, slot_idx: usize, attempt_id: usize, read_buf: &mut [u8]) {
        enum RaceEvent {
            Wait,
            Connected,
            Failed(String),
        }
        let outcome = {
            let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut) else {
                return;
            };
            let LoadStage::Racing { racer, .. } = &mut load.stage else {
                return;
            };
            let Some(attempt) = racer
                .attempts
                .iter_mut()
                .find(|a| a.attempt_id == attempt_id)
            else {
                return;
            };
            match attempt.tcp.take_error() {
                Ok(None) => {
                    if attempt.tcp.peer_addr().is_ok() {
                        RaceEvent::Connected
                    } else {
                        RaceEvent::Wait
                    }
                }
                Ok(Some(err)) => RaceEvent::Failed(err.to_string()),
                Err(err) => RaceEvent::Failed(err.to_string()),
            }
        };

        match outcome {
            RaceEvent::Wait => {}
            RaceEvent::Failed(err_msg) => {
                let mut launch_idx = None;
                let mut exhausted_err = None;
                if let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut)
                    && let LoadStage::Racing { racer, host, .. } = &mut load.stage
                {
                    if let Some(mut failed) = racer.remove_failed(attempt_id, err_msg.clone()) {
                        if let Some(tok) = failed.token.take() {
                            self.token_owners.remove(&tok);
                        }
                        let _ = self.poll.registry().deregister(&mut failed.tcp);
                    }
                    launch_idx = racer.launch_next(Instant::now());
                    if launch_idx.is_none() && racer.is_exhausted() {
                        exhausted_err = Some(format!(
                            "connect {host}: {}",
                            racer.last_error.as_deref().unwrap_or(&err_msg)
                        ));
                    }
                }
                if let Some(idx) = launch_idx
                    && let Err(err) = self.register_race_attempt(slot_idx, idx)
                {
                    self.finish_error(slot_idx, LoadError::Client(err));
                    return;
                }
                if let Some(msg) = exhausted_err {
                    self.finish_error(slot_idx, LoadError::Client(ClientError::Transport(msg)));
                }
            }
            RaceEvent::Connected => {
                let promoted = {
                    let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut) else {
                        return;
                    };
                    let LoadStage::Racing {
                        mut racer,
                        scheme,
                        host,
                        port,
                        authority,
                        target,
                        cookie_header,
                    } = std::mem::replace(&mut load.stage, LoadStage::Empty)
                    else {
                        return;
                    };
                    let Some((mut winner, losers)) = racer.take_winner(attempt_id) else {
                        return;
                    };
                    if let Some(tok) = winner.token.take() {
                        self.token_owners.remove(&tok);
                    }
                    let _ = self.poll.registry().deregister(&mut winner.tcp);
                    for mut loser in losers {
                        if let Some(tok) = loser.token.take() {
                            self.token_owners.remove(&tok);
                        }
                        let _ = self.poll.registry().deregister(&mut loser.tcp);
                    }
                    load.leave_phase();
                    let hop_desc = hop_request_desc(&load.desc, &load.hop_revalidation_headers);
                    let req_bytes = build_http1_request_bytes(
                        &hop_desc,
                        &self.user_agent,
                        &authority,
                        &target,
                        cookie_header.as_deref(),
                    );
                    load.stage = LoadStage::Http1(Http1Stage {
                        transport: NonBlockTransport::Plain(winner.tcp),
                        scheme,
                        host,
                        port,
                        target,
                        secure: false,
                        write_buf: req_bytes,
                        write_off: 0,
                        decoder: H1Decoder::new(),
                        head: None,
                        body_queue: None,
                        eof: false,
                    });
                    true
                };
                if promoted {
                    if let Err(err) = self.register_slot(slot_idx) {
                        self.finish_error(slot_idx, LoadError::Client(err));
                        return;
                    }
                    self.drive_slot(slot_idx, true, true, read_buf);
                }
            }
        }
    }

    fn drive_conn_race_attempt(&mut self, conn_idx: usize, attempt_id: usize, read_buf: &mut [u8]) {
        enum RaceEvent {
            Wait,
            Connected,
            Failed(String),
        }
        let outcome = {
            let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut) else {
                return;
            };
            let PooledConnState::Racing(racer) = &mut conn.state else {
                return;
            };
            let Some(attempt) = racer
                .attempts
                .iter_mut()
                .find(|a| a.attempt_id == attempt_id)
            else {
                return;
            };
            match attempt.tcp.take_error() {
                Ok(None) => {
                    if attempt.tcp.peer_addr().is_ok() {
                        RaceEvent::Connected
                    } else {
                        RaceEvent::Wait
                    }
                }
                Ok(Some(err)) => RaceEvent::Failed(err.to_string()),
                Err(err) => RaceEvent::Failed(err.to_string()),
            }
        };

        match outcome {
            RaceEvent::Wait => {}
            RaceEvent::Failed(err_msg) => {
                let mut launch_idx = None;
                let mut exhausted_err = None;
                if let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut)
                    && let PooledConnState::Racing(racer) = &mut conn.state
                {
                    if let Some(mut failed) = racer.remove_failed(attempt_id, err_msg.clone()) {
                        if let Some(tok) = failed.token.take() {
                            self.token_owners.remove(&tok);
                        }
                        let _ = self.poll.registry().deregister(&mut failed.tcp);
                    }
                    launch_idx = racer.launch_next(Instant::now());
                    if launch_idx.is_none() && racer.is_exhausted() {
                        exhausted_err = Some(format!(
                            "connect {}: {}",
                            conn.primary_host,
                            racer.last_error.as_deref().unwrap_or(&err_msg)
                        ));
                    }
                }
                if let Some(idx) = launch_idx
                    && let Err(err) = self.register_conn_race_attempt(conn_idx, idx)
                {
                    self.close_conn(conn_idx, Some(err));
                    return;
                }
                if let Some(msg) = exhausted_err {
                    self.close_conn(conn_idx, Some(ClientError::Transport(msg)));
                }
            }
            RaceEvent::Connected => {
                let outcome = {
                    let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut)
                    else {
                        return;
                    };
                    let PooledConnState::Racing(mut racer) =
                        std::mem::replace(&mut conn.state, PooledConnState::Empty)
                    else {
                        return;
                    };
                    let Some((mut winner, losers)) = racer.take_winner(attempt_id) else {
                        return;
                    };
                    if let Some(tok) = winner.token.take() {
                        self.token_owners.remove(&tok);
                    }
                    let _ = self.poll.registry().deregister(&mut winner.tcp);
                    for mut loser in losers {
                        if let Some(tok) = loser.token.take() {
                            self.token_owners.remove(&tok);
                        }
                        let _ = self.poll.registry().deregister(&mut loser.tcp);
                    }
                    match tls::server_name(&conn.primary_host) {
                        Ok(server_name) => {
                            match ClientConnection::new(Arc::clone(&conn.tls_config), server_name) {
                                Ok(c) => {
                                    if let Some(trace) = &mut conn.trace {
                                        trace.enter(Phase::Tls);
                                    }
                                    conn.registered = false;
                                    conn.state = PooledConnState::TlsHandshake {
                                        tcp: winner.tcp,
                                        tls: Box::new(c),
                                    };
                                    Ok(())
                                }
                                Err(e) => Err(ClientError::Tls(tls::AuxTlsError::Rustls(e))),
                            }
                        }
                        Err(e) => Err(ClientError::Tls(e)),
                    }
                };
                if let Err(err) = outcome {
                    self.close_conn(conn_idx, Some(err));
                    return;
                }
                if let Err(err) = self.register_conn(conn_idx) {
                    self.close_conn(conn_idx, Some(err));
                    return;
                }
                self.drive_conn(conn_idx, true, true, read_buf);
            }
        }
    }

    fn register_slot(&mut self, slot_idx: usize) -> Result<(), ClientError> {
        let Some(interest) = self
            .slots
            .get(slot_idx)
            .and_then(Option::as_ref)
            .and_then(ActiveLoad::desired_interest)
        else {
            if let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut)
                && !matches!(load.stage, LoadStage::Racing { .. })
            {
                // Racing owns per-attempt mio registrations directly; only
                // deregister load.token stages here.
                load.deregister(&self.poll, &mut self.token_owners);
            }
            return Ok(());
        };
        let existing_token = self.slots[slot_idx].as_ref().and_then(|l| l.token);
        let token = match existing_token {
            Some(tok) => tok,
            None => self.alloc_token(),
        };
        let Some(load) = self.slots[slot_idx].as_mut() else {
            return Ok(());
        };
        if let Some(tcp) = load.tcp_mut() {
            let res = if existing_token.is_some() {
                self.poll.registry().reregister(tcp, token, interest)
            } else {
                self.poll.registry().register(tcp, token, interest)
            };
            res.map_err(|e| ClientError::Transport(format!("poll register: {e}")))?;
            load.token = Some(token);
            self.token_owners.insert(token, TokenOwner::Load(slot_idx));
        }
        Ok(())
    }

    fn register_conn(&mut self, conn_idx: usize) -> Result<(), ClientError> {
        let interest = {
            let Some(conn) = self.pool.slots.get(conn_idx).and_then(Option::as_ref) else {
                return Ok(());
            };
            desired_conn_interest(conn, &self.slots, &self.by_id)
        };
        let Some(interest) = interest else {
            if let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut) {
                deregister_conn(
                    &self.poll,
                    conn,
                    conn_idx,
                    &mut self.conn_tokens,
                    &mut self.token_owners,
                );
            }
            return Ok(());
        };
        let existing_token = self.conn_tokens.get(&conn_idx).copied();
        let token = match existing_token {
            Some(tok) => tok,
            None => self.alloc_token(),
        };
        let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut) else {
            return Ok(());
        };
        let was_registered = conn.registered && existing_token.is_some();
        if let Some(tcp) = conn.tcp_mut() {
            let res = if was_registered {
                self.poll.registry().reregister(tcp, token, interest)
            } else {
                self.poll.registry().register(tcp, token, interest)
            };
            res.map_err(|e| ClientError::Transport(format!("poll register conn: {e}")))?;
            conn.registered = true;
            self.conn_tokens.insert(conn_idx, token);
            self.token_owners.insert(token, TokenOwner::Conn(conn_idx));
        }
        Ok(())
    }

    fn handle_command(&mut self, cmd: LoadCommand) {
        match cmd {
            LoadCommand::Cancel(id) => self.cancel_load(id, LoadError::Cancelled),
            LoadCommand::SetPriority(id, priority) => {
                let Some(&slot_idx) = self.by_id.get(&id) else {
                    return;
                };
                let active_h2 = if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.priority = priority;
                    match &load.stage {
                        LoadStage::H2Stream {
                            conn_id, stream_id, ..
                        } => Some((*conn_id, *stream_id)),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some((conn_id, stream_id)) = active_h2
                    && let Some(&conn_idx) = self.pool.by_id.get(&conn_id)
                    && let Some(conn) = self.pool.slots[conn_idx].as_mut()
                    && let PooledConnState::Http2(h2) = &mut conn.state
                {
                    let prio = ExtensiblePriority::new(priority.urgency, priority.incremental)
                        .unwrap_or_default();
                    if h2.h2.send_priority_update(stream_id, prio).is_ok() {
                        let out = h2.h2.take_output();
                        if !out.is_empty() {
                            h2.conn_out.extend_from_slice(&out);
                        }
                        let _ = self.flush_conn_out(conn_idx);
                        let _ = self.register_conn(conn_idx);
                    }
                }
            }
            LoadCommand::Pause(id) => {
                let Some(&slot_idx) = self.by_id.get(&id) else {
                    return;
                };
                let conn_id = if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.paused = true;
                    match &load.stage {
                        LoadStage::H2Stream { conn_id, .. } => Some(*conn_id),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(conn_id) = conn_id {
                    if let Some(&conn_idx) = self.pool.by_id.get(&conn_id) {
                        let _ = self.register_conn(conn_idx);
                    }
                } else {
                    let _ = self.register_slot(slot_idx);
                }
            }
            LoadCommand::Credit(id, bytes) => {
                let Some(&slot_idx) = self.by_id.get(&id) else {
                    return;
                };
                let conn_target = if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.credit = load.credit.saturating_add(bytes);
                    if bytes > 0 {
                        load.paused = false;
                    }
                    match &load.stage {
                        LoadStage::H2Stream {
                            conn_id, stream_id, ..
                        } => Some((*conn_id, *stream_id)),
                        LoadStage::H2Waiter { conn_id, .. } => Some((*conn_id, 0)),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some((conn_id, stream_id)) = conn_target {
                    if stream_id != 0 {
                        self.flush_h2_stream_credit(slot_idx, conn_id, stream_id);
                    }
                } else {
                    let mut read_buf = vec![0u8; READ_BUF_BYTES];
                    self.flush_credit_and_pump(slot_idx, &mut read_buf);
                }
            }
        }
    }

    fn cancel_load(&mut self, id: LoadId, error: LoadError) {
        let Some(&slot_idx) = self.by_id.get(&id) else {
            return;
        };
        let stage_info = self.slots[slot_idx].as_ref().map(|load| match &load.stage {
            LoadStage::H2Waiter { conn_id, .. } => Some((*conn_id, None)),
            LoadStage::H2Stream {
                conn_id,
                stream_id,
                remote_closed,
                ..
            } => Some((*conn_id, Some((*stream_id, *remote_closed)))),
            _ => None,
        });
        if let Some(Some((conn_id, stream_opt))) = stage_info
            && let Some(&conn_idx) = self.pool.by_id.get(&conn_id)
        {
            if let Some(conn) = self.pool.slots[conn_idx].as_mut() {
                if let Some((stream_id, remote_closed)) = stream_opt {
                    if let PooledConnState::Http2(h2) = &mut conn.state {
                        h2.streams.remove(&stream_id);
                        if !remote_closed && h2.h2.reset_stream(stream_id, ERROR_CANCEL).is_ok() {
                            let rst = h2.h2.take_output();
                            h2.conn_out.extend_from_slice(&rst);
                        }
                        h2.last_activity = Instant::now();
                    }
                } else {
                    conn.waiters.retain(|&w| w != id);
                }
            }
            let _ = self.flush_conn_out(conn_idx);
            self.finish_error(slot_idx, error);
            self.after_conn_stream_freed(conn_id);
            return;
        }
        self.finish_error(slot_idx, error);
    }

    fn flush_h2_stream_credit(&mut self, slot_idx: usize, conn_id: ConnId, stream_id: u32) {
        let (released, ended) = {
            let Some(load) = self.slots[slot_idx].as_mut() else {
                return;
            };
            let LoadStage::H2Stream { body_queue, .. } = &mut load.stage else {
                return;
            };
            let Some(queue) = body_queue.as_mut() else {
                return;
            };
            let mut released = 0u32;
            if !load.paused && load.credit > 0 {
                let chunk = queue.drain_up_to(load.credit);
                if !chunk.is_empty() {
                    if let Some(capture) = load.cache_capture.as_mut() {
                        capture.push(&chunk);
                    }
                    let len = chunk.len();
                    load.credit = load.credit.saturating_sub(len);
                    let _ = load.event_tx.send(LoadEvent::Data { id: load.id, chunk });
                    released = u32::try_from(len).unwrap_or(0);
                }
            }
            (released, queue.is_completely_drained())
        };
        if let Some(&conn_idx) = self.pool.by_id.get(&conn_id) {
            if released > 0
                && let Some(conn) = self.pool.slots[conn_idx].as_mut()
                && let PooledConnState::Http2(h2) = &mut conn.state
            {
                let _ = h2.h2.release_incoming_data(stream_id, released);
                let out = h2.h2.take_output();
                if !out.is_empty() {
                    h2.conn_out.extend_from_slice(&out);
                }
                h2.last_activity = Instant::now();
            }
            let _ = self.flush_conn_out(conn_idx);
            if ended {
                if let Some(conn) = self.pool.slots[conn_idx].as_mut()
                    && let PooledConnState::Http2(h2) = &mut conn.state
                {
                    h2.streams.remove(&stream_id);
                    h2.ever_completed_stream = true;
                    h2.last_activity = Instant::now();
                }
                self.finish_end(slot_idx);
                self.after_conn_stream_freed(conn_id);
                return;
            }
            let mut read_buf = vec![0u8; READ_BUF_BYTES];
            self.drive_conn(conn_idx, true, false, &mut read_buf);
        }
    }

    fn flush_credit_and_pump(&mut self, slot_idx: usize, read_buf: &mut [u8]) {
        let outcome = match self.slots[slot_idx].as_mut() {
            Some(load) => load.flush_body_under_credit(),
            None => PumpOutcome::Continue,
        };
        match outcome {
            PumpOutcome::Continue => {
                if let Err(err) = self.register_slot(slot_idx) {
                    self.finish_error(slot_idx, LoadError::Client(err));
                    return;
                }
                self.drive_slot(slot_idx, true, false, read_buf);
            }
            PumpOutcome::Ended => self.finish_end(slot_idx),
        }
    }

    fn follow_redirect(&mut self, slot_idx: usize, pending: PendingRedirect) {
        let (id, event_tx) = {
            let Some(load) = self.slots[slot_idx].as_mut() else {
                return;
            };
            load.deregister(&self.poll, &mut self.token_owners);
            load.redirects_done = load.redirects_done.saturating_add(1);
            load.retries = 0;
            load.disallow_coalescing = false;
            load.stage = LoadStage::Empty;
            (load.id, load.event_tx.clone())
        };
        let _ = event_tx.send(LoadEvent::Redirect {
            id,
            status: pending.status,
            location: pending.location,
            next_url: pending.next_url,
        });
        if let Err(err) = self.begin_hop(slot_idx) {
            self.finish_error(slot_idx, LoadError::Client(err));
        }
    }

    fn retry_load(&mut self, id: LoadId, kind: RetryKind, disallow_coalescing: bool) {
        let Some(&slot_idx) = self.by_id.get(&id) else {
            return;
        };
        let Some(load) = self.slots[slot_idx].as_mut() else {
            return;
        };
        load.retries = load.retries.saturating_add(1);
        load.disallow_coalescing |= disallow_coalescing;
        load.stage = LoadStage::Empty;
        self.pool.record_retry(kind);
        if let Err(err) = self.begin_hop(slot_idx) {
            self.finish_error(slot_idx, LoadError::Client(err));
        }
    }

    fn redispatch_waiter(&mut self, id: LoadId) {
        let Some(&slot_idx) = self.by_id.get(&id) else {
            return;
        };
        if let Some(load) = self.slots[slot_idx].as_mut() {
            load.stage = LoadStage::Empty;
        }
        if let Err(err) = self.begin_hop(slot_idx) {
            self.finish_error(slot_idx, LoadError::Client(err));
        }
    }

    fn drive_slot(&mut self, slot_idx: usize, readable: bool, writable: bool, read_buf: &mut [u8]) {
        let outcome = self.step_slot(slot_idx, readable, writable, read_buf);
        match outcome {
            StepOutcome::Wait => {
                if let Err(err) = self.register_slot(slot_idx) {
                    self.finish_error(slot_idx, LoadError::Client(err));
                }
            }
            StepOutcome::CachedBody(body) => {
                let done = if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.deregister(&self.poll, &mut self.token_owners);
                    let offset = flush_cached_slice(load, &body, 0);
                    if offset >= body.len() {
                        true
                    } else {
                        load.stage = LoadStage::CachedBody { body, offset };
                        false
                    }
                } else {
                    false
                };
                if done {
                    self.finish_end(slot_idx);
                }
            }
            StepOutcome::Ended => {
                self.finish_end(slot_idx);
            }
            StepOutcome::Error(err) => {
                self.finish_error(slot_idx, LoadError::Client(err));
            }
            StepOutcome::Redirect(pending) => {
                self.follow_redirect(slot_idx, pending);
            }
        }
    }

    fn step_slot(
        &mut self,
        slot_idx: usize,
        readable: bool,
        writable: bool,
        read_buf: &mut [u8],
    ) -> StepOutcome {
        let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut) else {
            return StepOutcome::Wait;
        };
        let stage = std::mem::replace(&mut load.stage, LoadStage::Empty);
        match stage {
            LoadStage::Empty | LoadStage::Resolving { .. } | LoadStage::CachedBody { .. } => {
                load.stage = stage;
                StepOutcome::Wait
            }
            LoadStage::Racing { .. } => {
                load.stage = stage;
                StepOutcome::Wait
            }
            LoadStage::Http1(mut st) => {
                let outcome = drive_http1(
                    load,
                    &mut self.partitions,
                    &mut self.cache,
                    self.disk_dir.as_deref(),
                    &mut st,
                    readable,
                    writable,
                    read_buf,
                );
                load.stage = LoadStage::Http1(st);
                outcome
            }
            other => {
                load.stage = other;
                StepOutcome::Wait
            }
        }
    }

    fn drive_conn(&mut self, conn_idx: usize, readable: bool, writable: bool, read_buf: &mut [u8]) {
        let mut loop_readable = readable;
        let mut loop_writable = writable;
        loop {
            let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut) else {
                return;
            };
            let state = std::mem::replace(&mut conn.state, PooledConnState::Empty);
            match state {
                PooledConnState::Empty => return,
                PooledConnState::Racing(racer) => {
                    conn.state = PooledConnState::Racing(racer);
                    return;
                }
                PooledConnState::TlsHandshake { mut tcp, mut tls } => {
                    if let Err(err) = drive_tls_handshake(&mut tcp, &mut tls) {
                        conn.state = PooledConnState::Empty;
                        self.close_conn(conn_idx, Some(err));
                        return;
                    }
                    if tls.is_handshaking() {
                        conn.state = PooledConnState::TlsHandshake { tcp, tls };
                        if let Err(err) = self.register_conn(conn_idx) {
                            self.close_conn(conn_idx, Some(err));
                        }
                        return;
                    }
                    conn.trace = None;
                    let negotiated_h2 = tls.alpn_protocol() == Some(ALPN_H2);
                    if !negotiated_h2 {
                        conn.state = PooledConnState::Empty;
                        self.demote_conn_to_http1(conn_idx, tcp, tls);
                        return;
                    }
                    let peer_addr = match tcp.peer_addr() {
                        Ok(addr) => addr,
                        Err(err) => {
                            conn.state = PooledConnState::Empty;
                            self.close_conn(
                                conn_idx,
                                Some(ClientError::Transport(format!("peer_addr: {err}"))),
                            );
                            return;
                        }
                    };
                    let cert_der = tls
                        .peer_certificates()
                        .and_then(<[_]>::first)
                        .map(|c| c.as_ref().to_vec())
                        .unwrap_or_default();
                    let mut h2 = H2Connection::with_client_windows(
                        CLIENT_INITIAL_STREAM_WINDOW,
                        CLIENT_INITIAL_CONN_WINDOW,
                    );
                    let conn_out = h2.take_output();
                    let now = Instant::now();
                    let conn_id = conn.id;
                    conn.state = PooledConnState::Http2(Box::new(PooledH2 {
                        tcp,
                        tls,
                        h2,
                        peer_addr,
                        cert_der,
                        conn_out,
                        out_off: 0,
                        streams: HashMap::new(),
                        goaway: false,
                        ever_completed_stream: false,
                        streams_opened: 0,
                        last_activity: now,
                        pending_ping: None,
                        next_ping_at: now + self.pool.limits.idle_ping_interval,
                    }));
                    self.pool.stats.h2_connections_established =
                        self.pool.stats.h2_connections_established.saturating_add(1);
                    self.eject_uncoalesceable_waiters(conn_idx);
                    self.promote_waiters(conn_id);
                    if let Err(err) = self.flush_conn_out(conn_idx) {
                        self.close_conn(conn_idx, Some(err));
                        return;
                    }
                    if let Err(err) = self.register_conn(conn_idx) {
                        self.close_conn(conn_idx, Some(err));
                        return;
                    }
                    loop_readable = true;
                    loop_writable = true;
                }
                PooledConnState::Http2(mut h2) => {
                    let result = self.step_pooled_h2(
                        conn_idx,
                        &mut h2,
                        loop_readable,
                        loop_writable,
                        read_buf,
                    );
                    if let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut) {
                        conn.state = PooledConnState::Http2(h2);
                    }
                    let conn_id = self
                        .pool
                        .slots
                        .get(conn_idx)
                        .and_then(Option::as_ref)
                        .map(|c| c.id);
                    // Always deliver terminal stream events, retries, redirects, and
                    // waiter handoffs collected before a peer EOF/fatal error (e.g. a
                    // server that sends final DATA(END_STREAM) or GOAWAY followed
                    // immediately by TCP FIN in the same read burst).
                    for id in result.ended {
                        self.finish_end_by_id(id);
                    }
                    for (id, err) in result.failed {
                        self.finish_error_by_id(id, LoadError::Client(err));
                    }
                    for (id, kind, no_coalesce) in result.retries {
                        self.retry_load(id, kind, no_coalesce);
                    }
                    for (id, redir) in result.redirects {
                        if let Some(&slot_idx) = self.by_id.get(&id) {
                            self.follow_redirect(slot_idx, redir);
                        }
                    }
                    for id in result.requeue_waiters {
                        self.redispatch_waiter(id);
                    }
                    for (id, body) in result.cached_body {
                        if let Some(&slot_idx) = self.by_id.get(&id) {
                            let done = if let Some(load) = self.slots[slot_idx].as_mut() {
                                let offset = flush_cached_slice(load, &body, 0);
                                if offset >= body.len() {
                                    true
                                } else {
                                    load.stage = LoadStage::CachedBody { body, offset };
                                    false
                                }
                            } else {
                                false
                            };
                            if done {
                                self.finish_end(slot_idx);
                            }
                        }
                    }
                    if let Some(fatal_err) = result.fatal_error {
                        self.close_conn(conn_idx, Some(fatal_err));
                    } else if let Some(cid) = conn_id {
                        self.after_conn_stream_freed(cid);
                    }
                    return;
                }
            }
        }
    }

    fn step_pooled_h2(
        &mut self,
        conn_idx: usize,
        h2: &mut PooledH2,
        readable: bool,
        writable: bool,
        read_buf: &mut [u8],
    ) -> H2StepResult {
        let mut res = H2StepResult::default();
        let (primary_host, disallowed_hosts) = match self.pool.slots[conn_idx].as_ref() {
            Some(c) => (c.primary_host.clone(), c.disallowed_hosts.clone()),
            None => return res,
        };
        let _ = disallowed_hosts;
        self.push_h2_uploads(h2, &mut res);
        let queued = h2.h2.take_output();
        if !queued.is_empty() {
            h2.conn_out.extend_from_slice(&queued);
            h2.last_activity = Instant::now();
        }
        if (writable || h2.out_off < h2.conn_out.len() || h2.tls.wants_write())
            && let Err(err) =
                flush_tls_outbound(&mut h2.tcp, &mut h2.tls, &mut h2.conn_out, &mut h2.out_off)
        {
            res.fatal_error = Some(err);
            return res;
        }
        if readable {
            loop {
                if !conn_wants_read(h2, &self.slots, &self.by_id) {
                    break;
                }
                match read_tls_some(&mut h2.tcp, &mut h2.tls, read_buf) {
                    Ok(0) => {
                        if h2.streams.is_empty() {
                            // Clean idle close by peer.
                            res.fatal_error = Some(ClientError::Transport(
                                "HTTP/2 idle connection closed".to_owned(),
                            ));
                        } else {
                            res.fatal_error = Some(ClientError::Transport(
                                "unexpected EOF on HTTP/2 connection".to_owned(),
                            ));
                        }
                        break;
                    }
                    Ok(n) => {
                        h2.last_activity = Instant::now();
                        let events = match h2.h2.receive(&read_buf[..n]) {
                            Ok(ev) => ev,
                            Err(e) => {
                                res.fatal_error = Some(ClientError::Http2(e));
                                break;
                            }
                        };
                        let mut pad_releases: HashMap<u32, u32> = HashMap::new();
                        for event in events {
                            self.handle_h2_event(conn_idx, h2, event, &mut pad_releases, &mut res);
                        }
                        for (sid, pad) in pad_releases {
                            if pad > 0 {
                                let _ = h2.h2.release_incoming_data(sid, pad);
                            }
                        }
                        self.push_h2_uploads(h2, &mut res);
                        self.drain_h2_bodies(h2, &mut res);
                        let out = h2.h2.take_output();
                        if !out.is_empty() {
                            h2.conn_out.extend_from_slice(&out);
                        }
                        if let Err(err) = flush_tls_outbound(
                            &mut h2.tcp,
                            &mut h2.tls,
                            &mut h2.conn_out,
                            &mut h2.out_off,
                        ) {
                            res.fatal_error = Some(err);
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        res.fatal_error = Some(ClientError::Transport(format!("read: {e}")));
                        break;
                    }
                }
            }
        }
        let _ = primary_host;
        res
    }

    fn handle_h2_event(
        &mut self,
        conn_idx: usize,
        h2: &mut PooledH2,
        event: H2Event,
        pad_releases: &mut HashMap<u32, u32>,
        res: &mut H2StepResult,
    ) {
        match event {
            H2Event::SettingsReceived | H2Event::SettingsAck => {}
            H2Event::Ping(opaque, true) => {
                if h2.pending_ping.is_some_and(|(tok, _)| tok == opaque) {
                    h2.pending_ping = None;
                    h2.next_ping_at = Instant::now() + self.pool.limits.idle_ping_interval;
                }
            }
            H2Event::GoAway {
                last_stream_id,
                error_code,
                ..
            } => {
                h2.goaway = true;
                let unprocessed: Vec<(u32, LoadId)> = h2
                    .streams
                    .iter()
                    .filter(|&(&sid, _)| sid > last_stream_id)
                    .map(|(&sid, &lid)| (sid, lid))
                    .collect();
                for (sid, lid) in unprocessed {
                    h2.streams.remove(&sid);
                    let can_retry = self
                        .by_id
                        .get(&lid)
                        .and_then(|&idx| self.slots[idx].as_ref())
                        .is_some_and(|l| l.retries < self.pool.limits.max_stream_retries);
                    if can_retry {
                        res.retries.push((lid, RetryKind::GoAway, false));
                    } else {
                        res.failed.push((
                            lid,
                            ClientError::Transport(format!(
                                "HTTP/2 GOAWAY error={error_code} last_stream_id={last_stream_id}"
                            )),
                        ));
                    }
                }
                if let Some(conn) = self.pool.slots[conn_idx].as_mut() {
                    while let Some(wid) = conn.waiters.pop_front() {
                        res.requeue_waiters.push(wid);
                    }
                }
            }
            H2Event::StreamReset {
                stream_id,
                error_code,
            } => {
                let Some(lid) = h2.streams.remove(&stream_id) else {
                    return;
                };
                if error_code == ERROR_REFUSED_STREAM {
                    let can_retry = self
                        .by_id
                        .get(&lid)
                        .and_then(|&idx| self.slots[idx].as_ref())
                        .is_some_and(|l| l.retries < self.pool.limits.max_stream_retries);
                    if can_retry {
                        res.retries.push((lid, RetryKind::RefusedStream, false));
                        return;
                    }
                }
                res.failed.push((
                    lid,
                    ClientError::Transport(format!("HTTP/2 RST_STREAM code={error_code}")),
                ));
            }
            H2Event::Headers {
                stream_id,
                fields,
                end_stream,
                trailers: _,
            } => {
                let Some(&lid) = h2.streams.get(&stream_id) else {
                    return;
                };
                let (status, mut headers) = match parse_h2_response_headers(fields) {
                    Ok(pair) => pair,
                    Err(e) => {
                        h2.streams.remove(&stream_id);
                        res.failed.push((lid, ClientError::Http2(e)));
                        return;
                    }
                };
                if (100..200).contains(&status) {
                    return;
                }
                let Some(&slot_idx) = self.by_id.get(&lid) else {
                    return;
                };
                let Some(load) = self.slots[slot_idx].as_mut() else {
                    return;
                };
                let (target_host, target, coalesced) = match &load.stage {
                    LoadStage::H2Stream {
                        target_host,
                        target,
                        coalesced,
                        ..
                    } => (target_host.clone(), target.clone(), *coalesced),
                    _ => return,
                };
                if status == 421 && coalesced && load.retries < self.pool.limits.max_stream_retries
                {
                    if let Some(conn) = self.pool.slots[conn_idx].as_mut() {
                        conn.disallowed_hosts.insert(target_host);
                    }
                    h2.streams.remove(&stream_id);
                    if !end_stream {
                        let _ = h2.h2.reset_stream(stream_id, ERROR_CANCEL);
                    }
                    res.retries.push((lid, RetryKind::Misdirected, true));
                    return;
                }
                let (conn_scheme, conn_port) = self
                    .pool
                    .slots
                    .get(conn_idx)
                    .and_then(Option::as_ref)
                    .map_or_else(
                        || ("https".to_owned(), 443),
                        |c| (c.key.scheme.clone(), c.key.port),
                    );
                let redir = match process_head_and_redirect(
                    load,
                    &mut self.partitions,
                    &mut self.cache,
                    self.disk_dir.as_deref(),
                    &conn_scheme,
                    &target_host,
                    conn_port,
                    &target,
                    true,
                    status,
                    String::new(),
                    headers.clone(),
                    NegotiatedProtocol::Http2,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        h2.streams.remove(&stream_id);
                        res.failed.push((lid, e));
                        return;
                    }
                };
                if let Some(pending) = redir {
                    h2.streams.remove(&stream_id);
                    if !end_stream {
                        let _ = h2.h2.reset_stream(stream_id, ERROR_CANCEL);
                    }
                    res.redirects.push((lid, pending));
                    return;
                }
                if status == 304
                    && let Some(body) = handle_304_revalidation(
                        load,
                        &mut self.cache,
                        &headers,
                        NegotiatedProtocol::Http2,
                        Some(AddressSpace::of(h2.peer_addr.ip())),
                    )
                {
                    h2.streams.remove(&stream_id);
                    if !end_stream {
                        let _ = h2.h2.reset_stream(stream_id, ERROR_CANCEL);
                    }
                    res.cached_body.push((lid, body));
                    return;
                }
                let mut body_queue = ResponseBodyQueue::new(&mut headers, &load.desc.method);
                load.cache_capture = CacheCapture::maybe_start(
                    &load.desc,
                    &load.normalized_uri,
                    status,
                    &headers,
                    Some(AddressSpace::of(h2.peer_addr.ip())),
                    now_unix(),
                );
                if end_stream && let Err(e) = body_queue.finish() {
                    h2.streams.remove(&stream_id);
                    res.failed.push((lid, e));
                    return;
                }
                let head = ResponseHead {
                    url: load.desc.url.clone(),
                    status,
                    status_text: String::new(),
                    headers,
                    protocol: NegotiatedProtocol::Http2,
                    from_cache: false,
                    address_space: Some(AddressSpace::of(h2.peer_addr.ip())),
                    response_type: None,
                };
                if let LoadStage::H2Stream {
                    head: head_slot,
                    body_queue: q_slot,
                    remote_closed,
                    ..
                } = &mut load.stage
                {
                    *head_slot = Some(head.clone());
                    *q_slot = Some(body_queue);
                    if end_stream {
                        *remote_closed = true;
                    }
                }
                let _ = load.event_tx.send(LoadEvent::Head { id: lid, head });
            }
            H2Event::Data {
                stream_id,
                data,
                end_stream,
                wire_len,
            } => {
                let Some(&lid) = h2.streams.get(&stream_id) else {
                    return;
                };
                let payload_len = u32::try_from(data.len()).unwrap_or(0);
                let pad = wire_len.saturating_sub(payload_len);
                if pad > 0 {
                    let entry = pad_releases.entry(stream_id).or_insert(0);
                    *entry = entry.saturating_add(pad);
                }
                let Some(&slot_idx) = self.by_id.get(&lid) else {
                    return;
                };
                let Some(load) = self.slots[slot_idx].as_mut() else {
                    return;
                };
                if let LoadStage::H2Stream {
                    body_queue: Some(queue),
                    remote_closed,
                    ..
                } = &mut load.stage
                {
                    if let Err(e) = queue.push(&data) {
                        h2.streams.remove(&stream_id);
                        res.failed.push((lid, e));
                        return;
                    }
                    if end_stream {
                        if let Err(e) = queue.finish() {
                            h2.streams.remove(&stream_id);
                            res.failed.push((lid, e));
                            return;
                        }
                        *remote_closed = true;
                    }
                }
            }
            H2Event::Ping(_, false)
            | H2Event::PriorityUpdate { .. }
            | H2Event::WindowUpdate { .. } => {}
        }
    }

    fn push_h2_uploads(&mut self, h2: &mut PooledH2, res: &mut H2StepResult) {
        let mut active: Vec<(u8, LoadId, u32)> = h2
            .streams
            .iter()
            .filter_map(|(&sid, &lid)| {
                let &idx = self.by_id.get(&lid)?;
                let load = self.slots[idx].as_ref()?;
                let LoadStage::H2Stream { upload_off, .. } = &load.stage else {
                    return None;
                };
                (*upload_off < load.desc.body.len()).then_some((load.priority.urgency, lid, sid))
            })
            .collect();
        active.sort_by_key(|&(u, lid, _)| (u, lid.raw()));
        for (_, lid, sid) in active {
            let Some(&idx) = self.by_id.get(&lid) else {
                continue;
            };
            let Some(load) = self.slots[idx].as_mut() else {
                continue;
            };
            let LoadStage::H2Stream { upload_off, .. } = &mut load.stage else {
                continue;
            };
            match h2
                .h2
                .send_data_partial(sid, &load.desc.body[*upload_off..], true)
            {
                Ok(sent) => *upload_off += sent,
                Err(e) => {
                    h2.streams.remove(&sid);
                    res.failed.push((lid, ClientError::Http2(e)));
                }
            }
        }
    }

    fn drain_h2_bodies(&mut self, h2: &mut PooledH2, res: &mut H2StepResult) {
        let pairs: Vec<(u32, LoadId)> = h2.streams.iter().map(|(&s, &l)| (s, l)).collect();
        for (sid, lid) in pairs {
            let Some(&idx) = self.by_id.get(&lid) else {
                h2.streams.remove(&sid);
                continue;
            };
            let Some(load) = self.slots[idx].as_mut() else {
                h2.streams.remove(&sid);
                continue;
            };
            let LoadStage::H2Stream {
                body_queue: Some(queue),
                ..
            } = &mut load.stage
            else {
                continue;
            };
            if !load.paused && load.credit > 0 {
                let chunk = queue.drain_up_to(load.credit);
                if !chunk.is_empty() {
                    if let Some(capture) = load.cache_capture.as_mut() {
                        capture.push(&chunk);
                    }
                    let len = chunk.len();
                    load.credit = load.credit.saturating_sub(len);
                    let _ = load.event_tx.send(LoadEvent::Data { id: lid, chunk });
                    if let Ok(inc) = u32::try_from(len)
                        && inc > 0
                    {
                        let _ = h2.h2.release_incoming_data(sid, inc);
                    }
                }
            }
            if queue.is_completely_drained() {
                h2.streams.remove(&sid);
                h2.ever_completed_stream = true;
                res.ended.push(lid);
            }
        }
    }

    fn eject_uncoalesceable_waiters(&mut self, conn_idx: usize) {
        let ejected: Vec<LoadId> = {
            let Some(conn) = self.pool.slots[conn_idx].as_mut() else {
                return;
            };
            let mut keep = std::collections::VecDeque::new();
            let mut eject = Vec::new();
            while let Some(wid) = conn.waiters.pop_front() {
                let ok = self
                    .by_id
                    .get(&wid)
                    .and_then(|&idx| self.slots[idx].as_ref())
                    .is_some_and(|load| match &load.stage {
                        LoadStage::H2Waiter {
                            target_host,
                            resolved_addrs,
                            ..
                        } => conn.can_coalesce_host(
                            target_host,
                            resolved_addrs,
                            load.disallow_coalescing,
                        ),
                        _ => false,
                    });
                if ok {
                    keep.push_back(wid);
                } else {
                    eject.push(wid);
                }
            }
            conn.waiters = keep;
            eject
        };
        for wid in ejected {
            self.redispatch_waiter(wid);
        }
    }

    fn demote_conn_to_http1(
        &mut self,
        conn_idx: usize,
        mut tcp: TcpStream,
        tls: Box<ClientConnection>,
    ) {
        let Some(mut conn) = self.pool.remove_conn(conn_idx) else {
            return;
        };
        deregister_conn(
            &self.poll,
            &mut conn,
            conn_idx,
            &mut self.conn_tokens,
            &mut self.token_owners,
        );
        // The socket was moved out of the pooled state before this call, so
        // the deregistration above cannot reach it; take it out of the poll
        // here or the adopting load's registration is refused as a
        // double-register.
        let _ = self.poll.registry().deregister(&mut tcp);
        let primary_pos = conn.waiters.iter().position(|&wid| {
            self.by_id
                .get(&wid)
                .and_then(|&idx| self.slots[idx].as_ref())
                .is_some_and(|load| match &load.stage {
                    LoadStage::H2Waiter { target_host, .. } => target_host == &conn.primary_host,
                    _ => false,
                })
        });
        if let Some(pos) = primary_pos
            && let Some(wid) = conn.waiters.remove(pos)
            && let Some(&slot_idx) = self.by_id.get(&wid)
            && let Some(load) = self.slots[slot_idx].as_mut()
            && let LoadStage::H2Waiter {
                target_host,
                authority,
                target,
                cookie_header,
                ..
            } = std::mem::replace(&mut load.stage, LoadStage::Empty)
        {
            let hop_desc = hop_request_desc(&load.desc, &load.hop_revalidation_headers);
            let req_bytes = build_http1_request_bytes(
                &hop_desc,
                &self.user_agent,
                &authority,
                &target,
                cookie_header.as_deref(),
            );
            load.stage = LoadStage::Http1(Http1Stage {
                transport: NonBlockTransport::Tls(tcp, tls),
                scheme: conn.key.scheme.clone(),
                host: target_host,
                port: conn.key.port,
                target,
                secure: true,
                write_buf: req_bytes,
                write_off: 0,
                decoder: H1Decoder::new(),
                head: None,
                body_queue: None,
                eof: false,
            });
            let mut read_buf = vec![0u8; READ_BUF_BYTES];
            self.drive_slot(slot_idx, true, true, &mut read_buf);
        }
        // Remaining waiters open their own connections (disallowing reuse of non-H2 conn).
        while let Some(wid) = conn.waiters.pop_front() {
            if let Some(&slot_idx) = self.by_id.get(&wid) {
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.stage = LoadStage::Empty;
                }
                if let Err(err) = self.begin_hop_inner(slot_idx, false) {
                    self.finish_error(slot_idx, LoadError::Client(err));
                }
            }
        }
    }

    fn promote_waiters(&mut self, conn_id: ConnId) {
        let local_cap = self.pool.limits.max_streams_per_connection;
        loop {
            let Some(&conn_idx) = self.pool.by_id.get(&conn_id) else {
                return;
            };
            let picked = {
                let Some(conn) = self.pool.slots[conn_idx].as_ref() else {
                    return;
                };
                let PooledConnState::Http2(h2) = &conn.state else {
                    return;
                };
                if !h2.h2.can_open_stream(local_cap) {
                    return;
                }
                pick_best_waiter(&conn.waiters, |wid| {
                    let &idx = self.by_id.get(&wid)?;
                    let load = self.slots[idx].as_ref()?;
                    let LoadStage::H2Waiter { fifo_seq, .. } = &load.stage else {
                        return None;
                    };
                    Some((load.priority, *fifo_seq))
                })
            };
            let Some((waiter_pos, wid)) = picked else {
                return;
            };
            let Some(&slot_idx) = self.by_id.get(&wid) else {
                if let Some(conn) = self.pool.slots[conn_idx].as_mut() {
                    conn.waiters.remove(waiter_pos);
                }
                continue;
            };
            let waiter_data = {
                let Some(load) = self.slots[slot_idx].as_ref() else {
                    continue;
                };
                match &load.stage {
                    LoadStage::H2Waiter {
                        target_host,
                        authority,
                        target,
                        scheme,
                        cookie_header,
                        ..
                    } => Some((
                        target_host.clone(),
                        authority.clone(),
                        target.clone(),
                        scheme.clone(),
                        cookie_header.clone(),
                    )),
                    _ => None,
                }
            };
            if let Some(conn) = self.pool.slots[conn_idx].as_mut() {
                conn.waiters.remove(waiter_pos);
            }
            let Some((target_host, authority, target, scheme, cookie_header)) = waiter_data else {
                continue;
            };
            let Some(load) = self.slots[slot_idx].as_mut() else {
                continue;
            };
            let hop_desc = hop_request_desc(&load.desc, &load.hop_revalidation_headers);
            let fields = build_h2_request_fields(
                &hop_desc,
                &self.user_agent,
                &scheme,
                &authority,
                &target,
                cookie_header.as_deref(),
            );
            let end_stream = load.desc.body.is_empty();
            let opened = {
                let Some(conn) = self.pool.slots[conn_idx].as_mut() else {
                    return;
                };
                let coalesced = target_host != conn.primary_host;
                let PooledConnState::Http2(h2) = &mut conn.state else {
                    return;
                };
                let reused_conn = h2.ever_completed_stream;
                match h2.h2.start_stream(fields, end_stream) {
                    Ok(stream_id) => {
                        h2.streams.insert(stream_id, wid);
                        h2.streams_opened = h2.streams_opened.saturating_add(1);
                        let is_reused_stat = h2.streams_opened > 1;
                        h2.last_activity = Instant::now();
                        let out = h2.h2.take_output();
                        if !out.is_empty() {
                            h2.conn_out.extend_from_slice(&out);
                        }
                        Ok((stream_id, reused_conn, coalesced, is_reused_stat))
                    }
                    Err(e) => Err(e),
                }
            };
            match opened {
                Ok((stream_id, reused_conn, coalesced, is_reused_stat)) => {
                    self.pool.stats.streams_opened =
                        self.pool.stats.streams_opened.saturating_add(1);
                    if is_reused_stat {
                        self.pool.stats.streams_reused =
                            self.pool.stats.streams_reused.saturating_add(1);
                    }
                    if coalesced {
                        self.pool.stats.streams_coalesced =
                            self.pool.stats.streams_coalesced.saturating_add(1);
                    }
                    load.stage = LoadStage::H2Stream {
                        conn_id,
                        stream_id,
                        target_host,
                        target,
                        upload_off: 0,
                        reused_conn,
                        coalesced,
                        head: None,
                        body_queue: None,
                        remote_closed: false,
                    };
                }
                Err(e) => {
                    self.finish_error(slot_idx, LoadError::Client(ClientError::Http2(e)));
                }
            }
        }
    }

    fn after_conn_stream_freed(&mut self, conn_id: ConnId) {
        let Some(&conn_idx) = self.pool.by_id.get(&conn_id) else {
            return;
        };
        let draining = self
            .pool
            .slots
            .get(conn_idx)
            .and_then(Option::as_ref)
            .is_some_and(PooledConn::is_draining);
        if !draining {
            self.promote_waiters(conn_id);
            let _ = self.flush_conn_out(conn_idx);
        }
        let should_close = self
            .pool
            .slots
            .get(conn_idx)
            .and_then(Option::as_ref)
            .is_some_and(|conn| match &conn.state {
                PooledConnState::Http2(h2) => {
                    conn.is_draining()
                        && h2.streams.is_empty()
                        && conn.waiters.is_empty()
                        && h2.conn_out.is_empty()
                }
                _ => false,
            });
        if should_close {
            self.close_conn(conn_idx, None);
        } else {
            let _ = self.register_conn(conn_idx);
        }
    }

    fn flush_conn_out(&mut self, conn_idx: usize) -> Result<(), ClientError> {
        let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut) else {
            return Ok(());
        };
        if let PooledConnState::Http2(h2) = &mut conn.state {
            let _ =
                flush_tls_outbound(&mut h2.tcp, &mut h2.tls, &mut h2.conn_out, &mut h2.out_off)?;
        }
        Ok(())
    }

    fn close_conn(&mut self, conn_idx: usize, error: Option<ClientError>) {
        let Some(mut conn) = self.pool.remove_conn(conn_idx) else {
            return;
        };
        deregister_conn(
            &self.poll,
            &mut conn,
            conn_idx,
            &mut self.conn_tokens,
            &mut self.token_owners,
        );
        let err_msg = error.as_ref().map(ToString::to_string);
        if let PooledConnState::Http2(h2) = conn.state {
            for (_, lid) in h2.streams {
                let stale_retry = self
                    .by_id
                    .get(&lid)
                    .and_then(|&idx| self.slots[idx].as_ref())
                    .is_some_and(|load| {
                        load.retries < self.pool.limits.max_stream_retries
                            && is_idempotent_method(&load.desc.method)
                            && matches!(
                                &load.stage,
                                LoadStage::H2Stream {
                                    reused_conn: true,
                                    head: None,
                                    ..
                                }
                            )
                    });
                if stale_retry {
                    self.retry_load(lid, RetryKind::StaleReuse, false);
                } else {
                    let msg = err_msg
                        .clone()
                        .unwrap_or_else(|| "HTTP/2 connection closed".to_owned());
                    self.finish_error_by_id(lid, LoadError::Client(ClientError::Transport(msg)));
                }
            }
        }
        while let Some(wid) = conn.waiters.pop_front() {
            let is_primary = self
                .by_id
                .get(&wid)
                .and_then(|&idx| self.slots[idx].as_ref())
                .is_some_and(|load| match &load.stage {
                    LoadStage::H2Waiter { target_host, .. } => target_host == &conn.primary_host,
                    _ => false,
                });
            if !is_primary || error.is_none() {
                self.redispatch_waiter(wid);
            } else {
                let msg = err_msg
                    .clone()
                    .unwrap_or_else(|| "HTTP/2 connection failed".to_owned());
                self.finish_error_by_id(wid, LoadError::Client(ClientError::Transport(msg)));
            }
        }
    }

    fn check_deadlines(&mut self) {
        let now = Instant::now();
        let expired_loads: Vec<LoadId> = self
            .slots
            .iter()
            .filter_map(Option::as_ref)
            .filter(|load| load.deadline.is_some_and(|dl| now >= dl))
            .map(|load| load.id)
            .collect();
        for id in expired_loads {
            self.cancel_load(
                id,
                LoadError::Client(ClientError::Timeout(TimeoutStage::Total)),
            );
        }

        let due_races: Vec<usize> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let load = slot.as_ref()?;
                if let LoadStage::Racing { racer, .. } = &load.stage
                    && racer.timer_due(now)
                {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();
        for slot_idx in due_races {
            let launched = self
                .slots
                .get_mut(slot_idx)
                .and_then(Option::as_mut)
                .and_then(|load| match &mut load.stage {
                    LoadStage::Racing { racer, .. } => racer.launch_next(now),
                    _ => None,
                });
            if let Some(attempt_idx) = launched
                && let Err(err) = self.register_race_attempt(slot_idx, attempt_idx)
            {
                self.finish_error(slot_idx, LoadError::Client(err));
            }
        }

        let due_conn_races: Vec<usize> = self
            .pool
            .slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let conn = slot.as_ref()?;
                if let PooledConnState::Racing(racer) = &conn.state
                    && racer.timer_due(now)
                {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();
        for conn_idx in due_conn_races {
            let launched = self
                .pool
                .slots
                .get_mut(conn_idx)
                .and_then(Option::as_mut)
                .and_then(|conn| match &mut conn.state {
                    PooledConnState::Racing(racer) => racer.launch_next(now),
                    _ => None,
                });
            if let Some(attempt_idx) = launched
                && let Err(err) = self.register_conn_race_attempt(conn_idx, attempt_idx)
            {
                self.close_conn(conn_idx, Some(err));
            }
        }

        let ping_timeout = self.pool.limits.ping_timeout;
        let max_idle_lifetime = self.pool.limits.max_idle_lifetime;
        let mut timed_out_conns = Vec::new();
        let mut idle_evict_conns = Vec::new();
        let mut send_ping_conns = Vec::new();
        for (idx, slot) in self.pool.slots.iter().enumerate() {
            let Some(conn) = slot.as_ref() else {
                continue;
            };
            let PooledConnState::Http2(h2) = &conn.state else {
                continue;
            };
            if let Some((_, sent_at)) = h2.pending_ping {
                if now >= sent_at + ping_timeout {
                    timed_out_conns.push(idx);
                }
            } else if conn.is_idle_h2() && now >= h2.last_activity + max_idle_lifetime {
                idle_evict_conns.push(idx);
            } else if now >= h2.next_ping_at {
                send_ping_conns.push(idx);
            }
        }
        for idx in send_ping_conns {
            let opaque = self.pool.next_ping_opaque();
            if let Some(conn) = self.pool.slots.get_mut(idx).and_then(Option::as_mut)
                && let PooledConnState::Http2(h2) = &mut conn.state
            {
                h2.h2.send_ping(opaque);
                let out = h2.h2.take_output();
                if !out.is_empty() {
                    h2.conn_out.extend_from_slice(&out);
                }
                h2.pending_ping = Some((opaque, now));
                self.pool.stats.liveness_pings_sent =
                    self.pool.stats.liveness_pings_sent.saturating_add(1);
            }
            if let Err(err) = self.flush_conn_out(idx) {
                self.close_conn(idx, Some(err));
            } else {
                let _ = self.register_conn(idx);
            }
        }
        for idx in timed_out_conns {
            self.pool.stats.liveness_timeouts = self.pool.stats.liveness_timeouts.saturating_add(1);
            self.close_conn(
                idx,
                Some(ClientError::Transport(
                    "HTTP/2 PING liveness timeout".to_owned(),
                )),
            );
        }
        for idx in idle_evict_conns {
            self.pool.stats.connections_evicted =
                self.pool.stats.connections_evicted.saturating_add(1);
            self.close_conn(idx, None);
        }
    }

    fn next_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        let load_dl = self
            .slots
            .iter()
            .filter_map(Option::as_ref)
            .filter_map(|load| {
                let race_dl = match &load.stage {
                    LoadStage::Racing { racer, .. } => racer.next_attempt_at,
                    _ => None,
                };
                match (load.deadline, race_dl) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) => None,
                }
            })
            .min();
        let pool_dl = self.pool.next_liveness_deadline();
        match (load_dl, pool_dl) {
            (Some(a), Some(b)) => Some(a.min(b).saturating_duration_since(now)),
            (Some(a), None) | (None, Some(a)) => Some(a.saturating_duration_since(now)),
            (None, None) => None,
        }
    }
}

fn set_waiter_conn(stage: LoadStage, conn_id: ConnId) -> LoadStage {
    match stage {
        LoadStage::H2Waiter {
            target_host,
            authority,
            target,
            scheme,
            cookie_header,
            resolved_addrs,
            fifo_seq,
            ..
        } => LoadStage::H2Waiter {
            conn_id,
            target_host,
            authority,
            target,
            scheme,
            cookie_header,
            resolved_addrs,
            fifo_seq,
        },
        other => other,
    }
}

fn deregister_conn(
    poll: &Poll,
    conn: &mut PooledConn,
    conn_idx: usize,
    conn_tokens: &mut HashMap<usize, Token>,
    token_owners: &mut HashMap<Token, TokenOwner>,
) {
    if let PooledConnState::Racing(racer) = &mut conn.state {
        for attempt in &mut racer.attempts {
            if let Some(tok) = attempt.token.take() {
                token_owners.remove(&tok);
            }
            let _ = poll.registry().deregister(&mut attempt.tcp);
        }
        return;
    }
    if let Some(tok) = conn_tokens.remove(&conn_idx) {
        token_owners.remove(&tok);
        if conn.registered
            && let Some(tcp) = conn.tcp_mut()
        {
            let _ = poll.registry().deregister(tcp);
            conn.registered = false;
        }
    } else if conn.registered
        && let Some(tcp) = conn.tcp_mut()
    {
        let _ = poll.registry().deregister(tcp);
        conn.registered = false;
    }
}

fn conn_wants_read(
    h2: &PooledH2,
    slots: &[Option<ActiveLoad>],
    by_id: &HashMap<LoadId, usize>,
) -> bool {
    if h2.streams.is_empty() || h2.pending_ping.is_some() {
        return true;
    }
    if h2.out_off < h2.conn_out.len() || h2.tls.wants_write() {
        return true;
    }
    h2.streams.values().any(|lid| {
        let Some(&idx) = by_id.get(lid) else {
            return false;
        };
        let Some(load) = slots.get(idx).and_then(Option::as_ref) else {
            return false;
        };
        let LoadStage::H2Stream {
            head,
            upload_off,
            remote_closed,
            ..
        } = &load.stage
        else {
            return false;
        };
        !*remote_closed
            && (head.is_none()
                || (!load.paused && load.credit > 0)
                || *upload_off < load.desc.body.len())
    })
}

fn desired_conn_interest(
    conn: &PooledConn,
    slots: &[Option<ActiveLoad>],
    by_id: &HashMap<LoadId, usize>,
) -> Option<Interest> {
    match &conn.state {
        PooledConnState::Empty | PooledConnState::Racing(_) => None,
        PooledConnState::TlsHandshake { tls, .. } => {
            if tls.wants_write() {
                Some(Interest::READABLE | Interest::WRITABLE)
            } else {
                Some(Interest::READABLE)
            }
        }
        PooledConnState::Http2(h2) => {
            let has_upload = h2.streams.values().any(|lid| {
                let Some(&idx) = by_id.get(lid) else {
                    return false;
                };
                let Some(load) = slots.get(idx).and_then(Option::as_ref) else {
                    return false;
                };
                matches!(&load.stage, LoadStage::H2Stream { upload_off, .. } if *upload_off < load.desc.body.len())
            });
            let want_write = h2.out_off < h2.conn_out.len() || has_upload || h2.tls.wants_write();
            let want_read = conn_wants_read(h2, slots, by_id);
            combine_interest(want_read, want_write)
        }
    }
}

#[derive(Default)]
struct H2StepResult {
    fatal_error: Option<ClientError>,
    ended: Vec<LoadId>,
    failed: Vec<(LoadId, ClientError)>,
    retries: Vec<(LoadId, RetryKind, bool)>,
    redirects: Vec<(LoadId, PendingRedirect)>,
    requeue_waiters: Vec<LoadId>,
    cached_body: Vec<(LoadId, Arc<[u8]>)>,
}

struct ActiveLoad {
    id: LoadId,
    desc: RequestDescriptor,
    event_tx: Sender<LoadEvent>,
    credit: usize,
    paused: bool,
    priority: RequestPriority,
    redirects_done: u8,
    redirect_chain_same_site: bool,
    retries: u8,
    disallow_coalescing: bool,
    deadline: Option<Instant>,
    stage: LoadStage,
    token: Option<Token>,
    cached_for_revalidation: Option<CachedResponse>,
    hop_revalidation_headers: Vec<(String, String)>,
    normalized_uri: String,
    cache_capture: Option<CacheCapture>,
    /// Phase timings for the page that asked, dropped before the final event is sent
    /// so that the page never finishes its trace first.
    trace: Option<RequestTrace>,
}

impl ActiveLoad {
    fn enter_phase(&mut self, phase: Phase) {
        if let Some(trace) = &mut self.trace {
            trace.clock.enter(phase);
        }
    }

    fn leave_phase(&mut self) {
        if let Some(trace) = &mut self.trace {
            trace.clock.leave();
        }
    }
}

/// The candidates a request limited to `limit` may connect to.
fn within_address_space(
    mut candidates: Vec<ConnectionCandidate>,
    limit: Option<AddressSpace>,
) -> Result<Vec<ConnectionCandidate>, ClientError> {
    let Some(limit) = limit else {
        return Ok(candidates);
    };
    let space = |candidate: &ConnectionCandidate| AddressSpace::of(candidate.addr.ip());
    let refused = candidates.iter().map(space).filter(|&at| at > limit).min();
    candidates.retain(|candidate| space(candidate) <= limit);
    match refused {
        Some(refused) if candidates.is_empty() => Err(ClientError::AddressSpaceBlocked(refused)),
        _ => Ok(candidates),
    }
}

fn hop_request_desc<'a>(
    desc: &'a RequestDescriptor,
    revalidation_headers: &[(String, String)],
) -> std::borrow::Cow<'a, RequestDescriptor> {
    if revalidation_headers.is_empty() {
        return std::borrow::Cow::Borrowed(desc);
    }
    let mut cloned = desc.clone();
    for (name, value) in revalidation_headers {
        if let (Ok(field), Ok(header_value)) =
            (HeaderName::new(name), HeaderValue::from_str_value(value))
        {
            cloned.headers.append(field, header_value);
        }
    }
    std::borrow::Cow::Owned(cloned)
}

struct CacheCapture {
    status: u16,
    headers: Headers,
    uri: String,
    method: String,
    vary_key: Vec<(String, String)>,
    stored_at_unix: u64,
    lifetime_secs: u64,
    body: Vec<u8>,
    overflowed: bool,
    address_space: Option<AddressSpace>,
}

impl CacheCapture {
    fn maybe_start(
        desc: &RequestDescriptor,
        normalized_uri: &str,
        status: u16,
        headers: &Headers,
        address_space: Option<AddressSpace>,
        now: u64,
    ) -> Option<Self> {
        let request_cc = desc
            .headers
            .get_all("cache-control")
            .into_iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>();
        let request_cc = (!request_cc.is_empty()).then(|| request_cc.join(", "));
        let lifetime_secs = freshness_lifetime(headers, status, now);
        if !is_storable_with_validators(
            &desc.method,
            status,
            request_cc.as_deref(),
            headers,
            lifetime_secs,
        ) {
            return None;
        }
        Some(Self {
            status,
            headers: headers.clone(),
            uri: normalized_uri.to_owned(),
            method: desc.method.clone(),
            vary_key: HttpCache::vary_key_for(headers, &desc.headers),
            stored_at_unix: now,
            lifetime_secs,
            body: Vec::new(),
            overflowed: false,
            address_space,
        })
    }

    fn push(&mut self, chunk: &[u8]) {
        if self.overflowed {
            return;
        }
        if self.body.len().saturating_add(chunk.len()) > MAX_CACHE_CAPTURE_BYTES {
            self.overflowed = true;
            self.body.clear();
            return;
        }
        self.body.extend_from_slice(chunk);
    }

    fn commit(self, desc: &RequestDescriptor, cache: &mut HttpCache) {
        if self.overflowed {
            return;
        }
        let date_unix = self
            .headers
            .get("date")
            .and_then(|v| v.as_str())
            .and_then(parse_http_date);
        let age_secs = age_value(&self.headers);
        let no_vary_search = NoVarySearch::from_headers(&self.headers);
        cache.store_arc(
            &desc.partition,
            CachedResponse {
                status: self.status,
                headers: self.headers,
                body: Arc::from(self.body),
                stored_at_unix: self.stored_at_unix,
                freshness_lifetime_secs: self.lifetime_secs,
                method: self.method,
                uri: self.uri,
                vary_key: self.vary_key,
                date_unix,
                age_secs,
                no_vary_search,
                address_space: self.address_space,
            },
        );
    }
}

fn hsts_partition_path(disk_dir: &Path, id: StoragePartitionId) -> PathBuf {
    disk_dir.join("hsts").join(format!("{}.bin", id.raw()))
}

fn partition_state_mut<'a>(
    partitions: &'a mut HashMap<StoragePartitionId, PartitionState>,
    disk_dir: Option<&Path>,
    id: StoragePartitionId,
    now: u64,
) -> &'a mut PartitionState {
    partitions.entry(id).or_insert_with(|| {
        let hsts = disk_dir
            .and_then(|dir| HstsStore::load_from_path(&hsts_partition_path(dir, id), now).ok())
            .unwrap_or_default();
        PartitionState {
            cookies: crate::cookies::CookieStore::default(),
            hsts,
        }
    })
}

fn flush_cached_slice(load: &mut ActiveLoad, body: &Arc<[u8]>, mut offset: usize) -> usize {
    if !load.paused && load.credit > 0 && offset < body.len() {
        let take = load.credit.min(body.len() - offset);
        let chunk = body[offset..offset + take].to_vec();
        offset += take;
        load.credit = load.credit.saturating_sub(take);
        let _ = load.event_tx.send(LoadEvent::Data { id: load.id, chunk });
    }
    offset
}

fn deliver_cached_entry(load: &mut ActiveLoad, entry: &CachedResponse, now: u64) -> bool {
    let mut headers = entry.headers.clone();
    let age = entry.current_age(now).to_string();
    let _ = headers.set_str("age", &age);
    let head = ResponseHead {
        url: load.desc.url.clone(),
        status: entry.status,
        status_text: String::new(),
        headers,
        protocol: NegotiatedProtocol::Http11,
        from_cache: true,
        address_space: entry.address_space,
        response_type: None,
    };
    let _ = load.event_tx.send(LoadEvent::Head { id: load.id, head });
    let offset = flush_cached_slice(load, &entry.body, 0);
    if offset >= entry.body.len() {
        return true;
    }
    load.stage = LoadStage::CachedBody {
        body: Arc::clone(&entry.body),
        offset,
    };
    false
}

impl ActiveLoad {
    fn tcp_mut(&mut self) -> Option<&mut TcpStream> {
        match &mut self.stage {
            LoadStage::Http1(st) => Some(st.transport.tcp_mut()),
            LoadStage::Empty
            | LoadStage::CachedBody { .. }
            | LoadStage::Resolving { .. }
            | LoadStage::Racing { .. }
            | LoadStage::H2Waiter { .. }
            | LoadStage::H2Stream { .. } => None,
        }
    }

    fn deregister(&mut self, poll: &Poll, token_owners: &mut HashMap<Token, TokenOwner>) {
        if let LoadStage::Racing { racer, .. } = &mut self.stage {
            for attempt in &mut racer.attempts {
                if let Some(tok) = attempt.token.take() {
                    token_owners.remove(&tok);
                }
                let _ = poll.registry().deregister(&mut attempt.tcp);
            }
            return;
        }
        if let Some(tok) = self.token.take() {
            token_owners.remove(&tok);
            if let Some(tcp) = self.tcp_mut() {
                let _ = poll.registry().deregister(tcp);
            }
        }
    }

    fn desired_interest(&self) -> Option<Interest> {
        match &self.stage {
            LoadStage::Empty
            | LoadStage::CachedBody { .. }
            | LoadStage::Resolving { .. }
            | LoadStage::Racing { .. }
            | LoadStage::H2Waiter { .. }
            | LoadStage::H2Stream { .. } => None,
            LoadStage::Http1(st) => {
                let want_write = st.write_off < st.write_buf.len() || st.transport.wants_write();
                let want_read = st.head.is_none() || (!self.paused && self.credit > 0);
                combine_interest(want_read, want_write)
            }
        }
    }

    fn flush_body_under_credit(&mut self) -> PumpOutcome {
        match &mut self.stage {
            LoadStage::CachedBody { body, offset } => {
                if !self.paused && self.credit > 0 && *offset < body.len() {
                    let take = self.credit.min(body.len() - *offset);
                    let chunk = body[*offset..*offset + take].to_vec();
                    *offset += take;
                    self.credit = self.credit.saturating_sub(take);
                    let _ = self.event_tx.send(LoadEvent::Data { id: self.id, chunk });
                }
                if *offset >= body.len() {
                    PumpOutcome::Ended
                } else {
                    PumpOutcome::Continue
                }
            }
            LoadStage::Http1(st) => {
                let Some(queue) = st.body_queue.as_mut() else {
                    return PumpOutcome::Continue;
                };
                if !self.paused && self.credit > 0 {
                    let chunk = queue.drain_up_to(self.credit);
                    if !chunk.is_empty() {
                        if let Some(capture) = self.cache_capture.as_mut() {
                            capture.push(&chunk);
                        }
                        self.credit = self.credit.saturating_sub(chunk.len());
                        let _ = self.event_tx.send(LoadEvent::Data { id: self.id, chunk });
                    }
                }
                if queue.is_completely_drained() {
                    PumpOutcome::Ended
                } else {
                    PumpOutcome::Continue
                }
            }
            _ => PumpOutcome::Continue,
        }
    }
}

fn combine_interest(want_read: bool, want_write: bool) -> Option<Interest> {
    match (want_read, want_write) {
        (true, true) => Some(Interest::READABLE | Interest::WRITABLE),
        (true, false) => Some(Interest::READABLE),
        (false, true) => Some(Interest::WRITABLE),
        (false, false) => None,
    }
}

enum LoadStage {
    Empty,
    CachedBody {
        body: Arc<[u8]>,
        offset: usize,
    },
    Resolving {
        scheme: String,
        host: String,
        port: u16,
        authority: String,
        target: String,
        secure: bool,
        cookie_header: Option<String>,
        pool_opt_in: bool,
    },
    Racing {
        racer: HappyEyeballsRacer,
        scheme: String,
        host: String,
        port: u16,
        authority: String,
        target: String,
        cookie_header: Option<String>,
    },
    Http1(Http1Stage),
    H2Waiter {
        conn_id: ConnId,
        target_host: String,
        authority: String,
        target: String,
        scheme: String,
        cookie_header: Option<String>,
        resolved_addrs: Vec<SocketAddr>,
        fifo_seq: u64,
    },
    H2Stream {
        conn_id: ConnId,
        stream_id: u32,
        target_host: String,
        target: String,
        upload_off: usize,
        reused_conn: bool,
        coalesced: bool,
        head: Option<ResponseHead>,
        body_queue: Option<ResponseBodyQueue>,
        remote_closed: bool,
    },
}

struct Http1Stage {
    transport: NonBlockTransport,
    scheme: String,
    host: String,
    port: u16,
    target: String,
    secure: bool,
    write_buf: Vec<u8>,
    write_off: usize,
    decoder: H1Decoder,
    head: Option<ResponseHead>,
    body_queue: Option<ResponseBodyQueue>,
    eof: bool,
}

struct PendingRedirect {
    status: u16,
    location: String,
    next_url: String,
}

enum PumpOutcome {
    Continue,
    Ended,
}

enum StepOutcome {
    Wait,
    Ended,
    CachedBody(Arc<[u8]>),
    Redirect(PendingRedirect),
    Error(ClientError),
}

enum NonBlockTransport {
    Plain(TcpStream),
    Tls(TcpStream, Box<ClientConnection>),
}

impl NonBlockTransport {
    fn tcp_mut(&mut self) -> &mut TcpStream {
        match self {
            Self::Plain(tcp) | Self::Tls(tcp, _) => tcp,
        }
    }

    fn address_space(&self) -> Option<AddressSpace> {
        let (Self::Plain(tcp) | Self::Tls(tcp, _)) = self;
        tcp.peer_addr().ok().map(|peer| AddressSpace::of(peer.ip()))
    }

    fn wants_write(&self) -> bool {
        match self {
            Self::Plain(_) => false,
            Self::Tls(_, tls) => tls.wants_write(),
        }
    }

    fn write_some(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.write(buf),
            Self::Tls(tcp, tls) => write_tls_some(tcp, tls, buf),
        }
    }

    fn flush_tls(&mut self) -> io::Result<()> {
        if let Self::Tls(tcp, tls) = self {
            while tls.wants_write() {
                if tls.write_tls(tcp)? == 0 {
                    break;
                }
            }
        }
        Ok(())
    }

    fn read_some(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.read(buf),
            Self::Tls(tcp, tls) => read_tls_some(tcp, tls, buf),
        }
    }
}

fn write_tls_some(
    tcp: &mut TcpStream,
    tls: &mut ClientConnection,
    buf: &[u8],
) -> io::Result<usize> {
    let written = if buf.is_empty() {
        0
    } else {
        tls.writer().write(buf)?
    };
    while tls.wants_write() {
        match tls.write_tls(tcp) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if written > 0 {
                    return Ok(written);
                }
                return Err(e);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(written)
}

fn read_tls_some(
    tcp: &mut TcpStream,
    tls: &mut ClientConnection,
    buf: &mut [u8],
) -> io::Result<usize> {
    loop {
        match tls.reader().read(buf) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => match tls.read_tls(tcp) {
                Ok(0) => {
                    let _ = tls.process_new_packets();
                    match tls.reader().read(buf) {
                        Ok(n) => return Ok(n),
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(0),
                        Err(err) => return Err(err),
                    }
                }
                Ok(_) => {
                    tls.process_new_packets()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                }
                Err(err) => return Err(err),
            },
            Err(e) => return Err(e),
        }
    }
}

fn drive_tls_handshake(tcp: &mut TcpStream, tls: &mut ClientConnection) -> Result<(), ClientError> {
    loop {
        let mut progressed = false;
        while tls.wants_write() {
            match tls.write_tls(tcp) {
                Ok(0) => break,
                Ok(_) => progressed = true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(ClientError::Transport(format!("tls write: {e}"))),
            }
        }
        if tls.wants_read() {
            match tls.read_tls(tcp) {
                Ok(0) => {
                    return Err(ClientError::Transport(
                        "unexpected EOF during TLS handshake".to_owned(),
                    ));
                }
                Ok(_) => {
                    tls.process_new_packets()
                        .map_err(|e| ClientError::Tls(tls::AuxTlsError::Rustls(e)))?;
                    progressed = true;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(ClientError::Transport(format!("tls read: {e}"))),
            }
        }
        if !progressed || !tls.is_handshaking() {
            return Ok(());
        }
    }
}

fn flush_outbound(
    transport: &mut NonBlockTransport,
    buf: &mut Vec<u8>,
    off: &mut usize,
) -> Result<bool, ClientError> {
    while *off < buf.len() {
        match transport.write_some(&buf[*off..]) {
            Ok(0) => break,
            Ok(n) => *off += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ClientError::Transport(format!("write: {e}"))),
        }
    }
    if *off >= buf.len() {
        buf.clear();
        *off = 0;
    }
    if let Err(e) = transport.flush_tls() {
        if e.kind() == io::ErrorKind::WouldBlock {
            return Ok(false);
        }
        return Err(ClientError::Transport(format!("tls flush: {e}")));
    }
    Ok(buf.is_empty())
}

fn flush_tls_outbound(
    tcp: &mut TcpStream,
    tls: &mut ClientConnection,
    buf: &mut Vec<u8>,
    off: &mut usize,
) -> Result<bool, ClientError> {
    while *off < buf.len() {
        match write_tls_some(tcp, tls, &buf[*off..]) {
            Ok(0) => break,
            Ok(n) => *off += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ClientError::Transport(format!("write: {e}"))),
        }
    }
    if *off >= buf.len() {
        buf.clear();
        *off = 0;
    }
    while tls.wants_write() {
        match tls.write_tls(tcp) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) => return Err(ClientError::Transport(format!("tls flush: {e}"))),
        }
    }
    Ok(buf.is_empty())
}

fn process_head_and_redirect(
    load: &mut ActiveLoad,
    partitions: &mut HashMap<StoragePartitionId, PartitionState>,
    cache: &mut HttpCache,
    disk_dir: Option<&Path>,
    scheme: &str,
    host: &str,
    port: u16,
    target: &str,
    secure: bool,
    status: u16,
    status_text: String,
    headers: Headers,
    protocol: NegotiatedProtocol,
) -> Result<Option<PendingRedirect>, ClientError> {
    let now = now_unix();
    let state = partition_state_mut(
        partitions,
        disk_dir,
        load.desc.partition.storage_partition,
        now,
    );
    store_response_cookies(
        &mut state.cookies,
        &load.desc.partition,
        load.desc.include_credentials,
        host,
        target,
        secure,
        &headers,
        now,
    );
    let clear = ClearSiteData::parse(&headers);
    if clear.any() && is_potentially_trustworthy_host(secure, host) {
        if clear.cache {
            cache.clear_origin(
                load.desc.partition.storage_partition,
                scheme,
                host,
                Some(port),
            );
        }
        if clear.cookies {
            state.cookies.clear_origin(host);
        }
    }
    if secure
        && let Some(hsts) = headers
            .get("strict-transport-security")
            .and_then(|v| v.as_str())
        && state.hsts.process_header(host, hsts, now).is_ok()
        && let Some(dir) = disk_dir
    {
        let _ = state.hsts.save_to_path(
            &hsts_partition_path(dir, load.desc.partition.storage_partition),
            now,
        );
    }
    if !matches!(
        load.desc.method.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "TRACE"
    ) && status < 400
    {
        cache.invalidate(&load.desc.partition, &load.normalized_uri);
    }
    if is_redirect(status) {
        match resolve_redirect(
            &mut load.desc,
            status,
            &headers,
            load.redirects_done,
            &mut load.redirect_chain_same_site,
        )? {
            RedirectDecision::DeliverAsResponse => {}
            RedirectDecision::Follow { location, next_url } => {
                return Ok(Some(PendingRedirect {
                    status,
                    location,
                    next_url,
                }));
            }
        }
    }
    let _ = (status_text, protocol);
    Ok(None)
}

fn handle_304_revalidation(
    load: &mut ActiveLoad,
    cache: &mut HttpCache,
    response_headers: &Headers,
    protocol: NegotiatedProtocol,
    peer_space: Option<AddressSpace>,
) -> Option<Arc<[u8]>> {
    let mut stored = load.cached_for_revalidation.take()?;
    let now = now_unix();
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
    let updated = cache
        .freshen_validated(
            &load.desc.partition,
            &stored.method,
            &stored.uri,
            &stored.vary_key,
            expected_etag.as_deref(),
            expected_lm.as_deref(),
            response_headers,
            &load.desc.headers,
            now,
        )
        .unwrap_or_else(|| {
            stored.apply_validation_response(response_headers, now);
            stored.vary_key = HttpCache::vary_key_for(&stored.headers, &load.desc.headers);
            cache.store_arc(&load.desc.partition, stored.clone());
            stored
        });
    let mut headers = updated.headers.clone();
    let age = updated.current_age(now).to_string();
    let _ = headers.set_str("age", &age);
    let head = ResponseHead {
        url: load.desc.url.clone(),
        status: updated.status,
        status_text: String::new(),
        headers,
        protocol,
        from_cache: true,
        // The body is the origin server's, the headers the revalidating one's:
        // the document is as public as the more public of the two.
        address_space: updated.address_space.into_iter().chain(peer_space).min(),
        response_type: None,
    };
    let _ = load.event_tx.send(LoadEvent::Head { id: load.id, head });
    Some(updated.body)
}

fn drive_http1(
    load: &mut ActiveLoad,
    partitions: &mut HashMap<StoragePartitionId, PartitionState>,
    cache: &mut HttpCache,
    disk_dir: Option<&Path>,
    st: &mut Http1Stage,
    readable: bool,
    writable: bool,
    read_buf: &mut [u8],
) -> StepOutcome {
    if (writable || st.write_off < st.write_buf.len() || st.transport.wants_write())
        && let Err(err) = flush_outbound(&mut st.transport, &mut st.write_buf, &mut st.write_off)
    {
        return StepOutcome::Error(err);
    }
    if readable && (st.head.is_none() || (!load.paused && load.credit > 0)) {
        loop {
            let allow_read = st.head.is_none() || (!load.paused && load.credit > 0);
            if !allow_read {
                break;
            }
            match st.transport.read_some(read_buf) {
                Ok(0) => {
                    st.eof = true;
                    if let Err(err) = feed_h1(load, partitions, cache, disk_dir, st, &[], true) {
                        return err;
                    }
                    break;
                }
                Ok(n) => {
                    if let Err(err) =
                        feed_h1(load, partitions, cache, disk_dir, st, &read_buf[..n], false)
                    {
                        return err;
                    }
                    if st.head.is_some()
                        && let Some(queue) = st.body_queue.as_ref()
                        && queue.is_completely_drained()
                    {
                        return StepOutcome::Ended;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return StepOutcome::Error(ClientError::Transport(format!("read: {e}"))),
            }
        }
    }
    if let Some(queue) = st.body_queue.as_ref()
        && queue.is_completely_drained()
    {
        return StepOutcome::Ended;
    }
    StepOutcome::Wait
}

fn feed_h1(
    load: &mut ActiveLoad,
    partitions: &mut HashMap<StoragePartitionId, PartitionState>,
    cache: &mut HttpCache,
    disk_dir: Option<&Path>,
    st: &mut Http1Stage,
    bytes: &[u8],
    eof: bool,
) -> Result<(), StepOutcome> {
    let step = st
        .decoder
        .push(bytes, eof, &load.desc.method)
        .map_err(StepOutcome::Error)?;
    if let Some(mut resp_head) = step.head {
        let maybe_redir = process_head_and_redirect(
            load,
            partitions,
            cache,
            disk_dir,
            &st.scheme,
            &st.host,
            st.port,
            &st.target,
            st.secure,
            resp_head.status,
            resp_head.reason.clone(),
            resp_head.headers.clone(),
            NegotiatedProtocol::Http11,
        )
        .map_err(StepOutcome::Error)?;
        if let Some(redir) = maybe_redir {
            return Err(StepOutcome::Redirect(redir));
        }
        if resp_head.status == 304
            && let Some(body) = handle_304_revalidation(
                load,
                cache,
                &resp_head.headers,
                NegotiatedProtocol::Http11,
                st.transport.address_space(),
            )
        {
            return Err(StepOutcome::CachedBody(body));
        }
        let body_queue = ResponseBodyQueue::new(&mut resp_head.headers, &load.desc.method);
        load.cache_capture = CacheCapture::maybe_start(
            &load.desc,
            &load.normalized_uri,
            resp_head.status,
            &resp_head.headers,
            st.transport.address_space(),
            now_unix(),
        );
        let head = ResponseHead {
            url: load.desc.url.clone(),
            status: resp_head.status,
            status_text: resp_head.reason,
            headers: resp_head.headers,
            protocol: NegotiatedProtocol::Http11,
            from_cache: false,
            address_space: st.transport.address_space(),
            response_type: None,
        };
        st.head = Some(head.clone());
        st.body_queue = Some(body_queue);
        let _ = load.event_tx.send(LoadEvent::Head { id: load.id, head });
    }
    if let Some(queue) = st.body_queue.as_mut() {
        queue.push(&step.body).map_err(StepOutcome::Error)?;
        if step.done {
            queue.finish().map_err(StepOutcome::Error)?;
        }
        if !load.paused && load.credit > 0 {
            let chunk = queue.drain_up_to(load.credit);
            if !chunk.is_empty() {
                if let Some(capture) = load.cache_capture.as_mut() {
                    capture.push(&chunk);
                }
                load.credit = load.credit.saturating_sub(chunk.len());
                let _ = load.event_tx.send(LoadEvent::Data { id: load.id, chunk });
            }
        }
    }
    Ok(())
}

fn authority_for(host: &str, port: u16, scheme: &str) -> String {
    let default_port = if scheme == "https" { 443 } else { 80 };
    if port == default_port {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    }
}

fn request_target(url: &Url) -> String {
    let mut target = url.serialize_path();
    if target.is_empty() {
        target.push('/');
    }
    if let Some(query) = url.query() {
        target.push('?');
        target.push_str(query);
    }
    target
}
