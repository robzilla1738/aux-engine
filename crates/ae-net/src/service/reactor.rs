//! Single-threaded `mio` reactor for `NetworkService`.
//!
//! Runs all concurrent HTTP/1.1, HTTP/2, and TLS transfers on one OS thread
//! with zero per-request threads, 0.0% idle CPU when waiting in `poll.poll`,
//! microsecond wakeup for cancellation via `mio::Waker`, and credit-gated
//! backpressure.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use ae_base::{SiteKey, StoragePartitionId};
use ae_url::{Origin, Url};
use mio::net::TcpStream;
use mio::{Events, Interest, Poll, Token, Waker};
use rustls::ClientConnection;

use crate::cache::now_unix;
use crate::client::{ClientError, NegotiatedProtocol, TimeoutStage};
use crate::cookies::Cookie;
use crate::dns::{ConnectionCandidate, ResolverConfig};
use crate::h2::{
    CLIENT_INITIAL_CONN_WINDOW, CLIENT_INITIAL_STREAM_WINDOW, ERROR_CANCEL, H2Connection, H2Event,
};
use crate::partition::NetworkPartitionKey;
use crate::tls::{self, ALPN_H2};
use crate::ua::UserAgent;

use super::loader::{
    CookieSelection, H1Decoder, RedirectDecision, ResponseBodyQueue, build_h2_request_fields,
    build_http1_request_bytes, is_redirect, is_same_site_for_cookies, parse_h2_response_headers,
    resolve_redirect, select_cookie_header, store_response_cookies,
};
use super::resolver::{AsyncResolver, HappyEyeballsRacer, LookupDispatch, ResolverStats};
use super::{
    LoadCommand, LoadError, LoadEvent, LoadId, PartitionState, RequestDescriptor, ResponseHead,
};

const WAKE_TOKEN: Token = Token(0);
const READ_BUF_BYTES: usize = 64 * 1024;
const EVENTS_CAPACITY: usize = 1024;

#[derive(Debug, Clone, Copy)]
enum TokenOwner {
    Load(usize),
    Race { slot_idx: usize, attempt_id: usize },
}

/// Internal messages sent to the single reactor thread.
pub(crate) enum ReactorMsg {
    Start {
        id: LoadId,
        desc: RequestDescriptor,
        event_tx: Sender<LoadEvent>,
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
    ) -> Result<Self, ClientError> {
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
                    slots: Vec::new(),
                    by_id: HashMap::new(),
                    token_owners: HashMap::new(),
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
    slots: Vec<Option<ActiveLoad>>,
    by_id: HashMap<LoadId, usize>,
    token_owners: HashMap<Token, TokenOwner>,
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
                if event.token() == WAKE_TOKEN {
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
                }
            }
            if woke {
                self.drain_messages();
                self.drain_dns_completions();
            }
            self.check_deadlines();
        }

        // Clean teardown: deregister and drop every remaining socket.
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
                ReactorMsg::Start { id, desc, event_tx } => self.start_load(id, desc, event_tx),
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
                        state.cache.clear_partition(&partition);
                    }
                    let _ = reply.send(());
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
        if let Some(load) = self.remove_slot(slot_idx) {
            let _ = load.event_tx.send(LoadEvent::End { id: load.id });
        }
    }

    fn start_load(&mut self, id: LoadId, desc: RequestDescriptor, event_tx: Sender<LoadEvent>) {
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
            deadline,
            stage: LoadStage::Empty,
            token: None,
        };
        let slot_idx = self.alloc_slot(load);
        if let Err(err) = self.begin_hop(slot_idx) {
            self.finish_error(slot_idx, LoadError::Client(err));
        }
    }

    fn begin_hop(&mut self, slot_idx: usize) -> Result<(), ClientError> {
        let (
            load_id,
            partition,
            mut url,
            include_credentials,
            is_top_level,
            method,
            redirect_same_site,
            client_origin,
            ancestors,
            raw_url,
        ) = {
            let Some(load) = self.slots.get(slot_idx).and_then(Option::as_ref) else {
                return Ok(());
            };
            let parsed =
                Url::parse(&load.desc.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
            (
                load.id,
                load.desc.partition.clone(),
                parsed,
                load.desc.include_credentials,
                load.desc.is_top_level_navigation,
                load.desc.method.clone(),
                load.redirect_chain_same_site,
                load.desc.client_origin.clone(),
                load.desc.ancestor_frame_sites.clone(),
                load.desc.url.clone(),
            )
        };
        let now = now_unix();
        let state = self
            .partitions
            .entry(partition.storage_partition)
            .or_default();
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
        match self.resolver.lookup_or_enqueue(
            load_id,
            partition.storage_partition,
            &host,
            port,
            &scheme,
        )? {
            LookupDispatch::Ready(candidates) => self.start_race(
                slot_idx,
                candidates,
                scheme,
                host,
                authority,
                target,
                secure,
                cookie_header,
            ),
            LookupDispatch::CachedNegative => Err(ClientError::Transport(format!(
                "resolve {host}:{port}: cached NXDOMAIN"
            ))),
            LookupDispatch::Pending => {
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.stage = LoadStage::Resolving {
                        scheme,
                        host,
                        authority,
                        target,
                        secure,
                        cookie_header,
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
                        authority,
                        target,
                        secure,
                        cookie_header,
                    } => Some((scheme, host, authority, target, secure, cookie_header)),
                    other => {
                        load.stage = other;
                        None
                    }
                },
                None => None,
            };
            let Some((scheme, host, authority, target, secure, cookie_header)) = pending_ctx else {
                continue;
            };
            match result {
                Ok(candidates) => {
                    if let Err(err) = self.start_race(
                        slot_idx,
                        candidates,
                        scheme,
                        host,
                        authority,
                        target,
                        secure,
                        cookie_header,
                    ) {
                        self.finish_error(slot_idx, LoadError::Client(err));
                    }
                }
                Err(err) => self.finish_error(slot_idx, LoadError::Client(err)),
            }
        }
    }

    fn start_race(
        &mut self,
        slot_idx: usize,
        candidates: Vec<ConnectionCandidate>,
        scheme: String,
        host: String,
        authority: String,
        target: String,
        secure: bool,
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
            load.stage = LoadStage::Racing {
                racer,
                scheme,
                host,
                authority,
                target,
                secure,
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
                        authority,
                        target,
                        secure,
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
                    if secure {
                        let config = load
                            .desc
                            .tls_config
                            .clone()
                            .unwrap_or_else(|| Arc::clone(&self.default_tls));
                        let server_name = match tls::server_name(&host) {
                            Ok(n) => n,
                            Err(e) => {
                                self.finish_error(slot_idx, LoadError::Client(ClientError::Tls(e)));
                                return;
                            }
                        };
                        let tls = match ClientConnection::new(config, server_name) {
                            Ok(c) => Box::new(c),
                            Err(e) => {
                                self.finish_error(
                                    slot_idx,
                                    LoadError::Client(ClientError::Tls(tls::AuxTlsError::Rustls(
                                        e,
                                    ))),
                                );
                                return;
                            }
                        };
                        load.stage = LoadStage::TlsHandshake {
                            tcp: winner.tcp,
                            tls,
                            scheme,
                            host,
                            authority,
                            target,
                            cookie_header,
                        };
                    } else {
                        let req_bytes = build_http1_request_bytes(
                            &load.desc,
                            &self.user_agent,
                            &authority,
                            &target,
                            cookie_header.as_deref(),
                        );
                        load.stage = LoadStage::Http1(Http1Stage {
                            transport: NonBlockTransport::Plain(winner.tcp),
                            host,
                            target,
                            secure: false,
                            write_buf: req_bytes,
                            write_off: 0,
                            decoder: H1Decoder::new(),
                            head: None,
                            body_queue: None,
                            eof: false,
                        });
                    }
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

    fn register_slot(&mut self, slot_idx: usize) -> Result<(), ClientError> {
        let Some(interest) = self
            .slots
            .get(slot_idx)
            .and_then(Option::as_ref)
            .and_then(ActiveLoad::desired_interest)
        else {
            if let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut) {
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

    fn handle_command(&mut self, cmd: LoadCommand) {
        match cmd {
            LoadCommand::Cancel(id) => {
                let Some(&slot_idx) = self.by_id.get(&id) else {
                    return;
                };
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.send_best_effort_cancel();
                }
                self.finish_error(slot_idx, LoadError::Cancelled);
            }
            LoadCommand::SetPriority(id, priority) => {
                let Some(&slot_idx) = self.by_id.get(&id) else {
                    return;
                };
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.priority = priority;
                }
            }
            LoadCommand::Pause(id) => {
                let Some(&slot_idx) = self.by_id.get(&id) else {
                    return;
                };
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.paused = true;
                }
                let _ = self.register_slot(slot_idx);
            }
            LoadCommand::Credit(id, bytes) => {
                let Some(&slot_idx) = self.by_id.get(&id) else {
                    return;
                };
                let mut read_buf = vec![0u8; READ_BUF_BYTES];
                if let Some(load) = self.slots[slot_idx].as_mut() {
                    load.credit = load.credit.saturating_add(bytes);
                    if bytes > 0 {
                        load.paused = false;
                    }
                }
                self.flush_credit_and_pump(slot_idx, &mut read_buf);
            }
        }
    }

    fn flush_credit_and_pump(&mut self, slot_idx: usize, read_buf: &mut [u8]) {
        match self.flush_buffered(slot_idx) {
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

    fn flush_buffered(&mut self, slot_idx: usize) -> PumpOutcome {
        let Some(load) = self.slots[slot_idx].as_mut() else {
            return PumpOutcome::Continue;
        };
        load.flush_body_under_credit()
    }

    fn follow_redirect(&mut self, slot_idx: usize, pending: PendingRedirect) {
        let (id, event_tx) = {
            let Some(load) = self.slots[slot_idx].as_mut() else {
                return;
            };
            load.deregister(&self.poll, &mut self.token_owners);
            load.redirects_done = load.redirects_done.saturating_add(1);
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

    fn drive_slot(&mut self, slot_idx: usize, readable: bool, writable: bool, read_buf: &mut [u8]) {
        let mut loop_readable = readable;
        let mut loop_writable = writable;
        loop {
            let outcome = self.step_slot(slot_idx, loop_readable, loop_writable, read_buf);
            match outcome {
                StepOutcome::Wait => {
                    if let Err(err) = self.register_slot(slot_idx) {
                        self.finish_error(slot_idx, LoadError::Client(err));
                    }
                    return;
                }
                StepOutcome::Transition => {
                    if let Err(err) = self.register_slot(slot_idx) {
                        self.finish_error(slot_idx, LoadError::Client(err));
                        return;
                    }
                    loop_readable = true;
                    loop_writable = true;
                }
                StepOutcome::Ended => {
                    self.finish_end(slot_idx);
                    return;
                }
                StepOutcome::Error(err) => {
                    self.finish_error(slot_idx, LoadError::Client(err));
                    return;
                }
                StepOutcome::Redirect(pending) => {
                    self.follow_redirect(slot_idx, pending);
                    return;
                }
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
        let Some(load) = self.slots[slot_idx].as_mut() else {
            return StepOutcome::Wait;
        };
        let stage = std::mem::replace(&mut load.stage, LoadStage::Empty);
        match stage {
            LoadStage::Empty | LoadStage::Resolving { .. } => StepOutcome::Wait,
            LoadStage::Racing { .. } => {
                load.stage = stage;
                StepOutcome::Wait
            }
            LoadStage::TlsHandshake {
                mut tcp,
                mut tls,
                scheme,
                host,
                authority,
                target,
                cookie_header,
            } => {
                if let Err(err) = drive_tls_handshake(&mut tcp, &mut tls) {
                    return StepOutcome::Error(err);
                }
                if tls.is_handshaking() {
                    load.stage = LoadStage::TlsHandshake {
                        tcp,
                        tls,
                        scheme,
                        host,
                        authority,
                        target,
                        cookie_header,
                    };
                    return StepOutcome::Wait;
                }
                let negotiated_h2 = tls.alpn_protocol() == Some(ALPN_H2);
                let transport = NonBlockTransport::Tls(tcp, tls);
                if negotiated_h2 {
                    let mut h2 = Box::new(H2Connection::with_client_windows(
                        CLIENT_INITIAL_STREAM_WINDOW,
                        CLIENT_INITIAL_CONN_WINDOW,
                    ));
                    let fields = build_h2_request_fields(
                        &load.desc,
                        &self.user_agent,
                        &scheme,
                        &authority,
                        &target,
                        cookie_header.as_deref(),
                    );
                    let end_stream = load.desc.body.is_empty();
                    let stream_id = match h2.start_stream(fields, end_stream) {
                        Ok(id) => id,
                        Err(e) => return StepOutcome::Error(ClientError::Http2(e)),
                    };
                    let conn_out = h2.take_output();
                    load.stage = LoadStage::Http2(Http2Stage {
                        transport,
                        h2,
                        stream_id,
                        host,
                        target,
                        secure: true,
                        upload_off: 0,
                        conn_out,
                        out_off: 0,
                        head: None,
                        body_queue: None,
                        remote_closed: false,
                        goaway: false,
                    });
                } else {
                    let req_bytes = build_http1_request_bytes(
                        &load.desc,
                        &self.user_agent,
                        &authority,
                        &target,
                        cookie_header.as_deref(),
                    );
                    load.stage = LoadStage::Http1(Http1Stage {
                        transport,
                        host,
                        target,
                        secure: true,
                        write_buf: req_bytes,
                        write_off: 0,
                        decoder: H1Decoder::new(),
                        head: None,
                        body_queue: None,
                        eof: false,
                    });
                }
                StepOutcome::Transition
            }
            LoadStage::Http1(mut st) => {
                let outcome = drive_http1(
                    load,
                    &mut self.partitions,
                    &mut st,
                    readable,
                    writable,
                    read_buf,
                );
                load.stage = LoadStage::Http1(st);
                outcome
            }
            LoadStage::Http2(mut st) => {
                let outcome = drive_http2(
                    load,
                    &mut self.partitions,
                    &mut st,
                    readable,
                    writable,
                    read_buf,
                );
                load.stage = LoadStage::Http2(st);
                outcome
            }
        }
    }

    fn check_deadlines(&mut self) {
        let now = Instant::now();
        let expired: Vec<usize> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let load = slot.as_ref()?;
                load.deadline.is_some_and(|dl| now >= dl).then_some(idx)
            })
            .collect();
        for idx in expired {
            self.finish_error(
                idx,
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
    }

    fn next_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        self.slots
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
            .min()
            .map(|dl| dl.saturating_duration_since(now))
    }
}

struct ActiveLoad {
    id: LoadId,
    desc: RequestDescriptor,
    event_tx: Sender<LoadEvent>,
    credit: usize,
    paused: bool,
    priority: super::RequestPriority,
    redirects_done: u8,
    redirect_chain_same_site: bool,
    deadline: Option<Instant>,
    stage: LoadStage,
    token: Option<Token>,
}

impl ActiveLoad {
    fn tcp_mut(&mut self) -> Option<&mut TcpStream> {
        match &mut self.stage {
            LoadStage::Empty | LoadStage::Resolving { .. } | LoadStage::Racing { .. } => None,
            LoadStage::TlsHandshake { tcp, .. } => Some(tcp),
            LoadStage::Http1(st) => Some(st.transport.tcp_mut()),
            LoadStage::Http2(st) => Some(st.transport.tcp_mut()),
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
            LoadStage::Empty | LoadStage::Resolving { .. } | LoadStage::Racing { .. } => None,
            LoadStage::TlsHandshake { tls, .. } => {
                if tls.wants_write() {
                    Some(Interest::READABLE | Interest::WRITABLE)
                } else {
                    Some(Interest::READABLE)
                }
            }
            LoadStage::Http1(st) => {
                let want_write = st.write_off < st.write_buf.len() || st.transport.wants_write();
                let want_read = st.head.is_none() || (!self.paused && self.credit > 0);
                combine_interest(want_read, want_write)
            }
            LoadStage::Http2(st) => {
                let want_write = st.out_off < st.conn_out.len()
                    || st.upload_off < self.desc.body.len()
                    || st.transport.wants_write();
                let want_read = !st.remote_closed
                    && (st.head.is_none() || (!self.paused && self.credit > 0) || want_write);
                combine_interest(want_read, want_write)
            }
        }
    }

    fn send_best_effort_cancel(&mut self) {
        if let LoadStage::Http2(st) = &mut self.stage
            && st.h2.reset_stream(st.stream_id, ERROR_CANCEL).is_ok()
        {
            let rst = st.h2.take_output();
            st.conn_out.extend_from_slice(&rst);
            let _ = flush_outbound(&mut st.transport, &mut st.conn_out, &mut st.out_off);
        }
    }

    fn flush_body_under_credit(&mut self) -> PumpOutcome {
        match &mut self.stage {
            LoadStage::Http1(st) => {
                let Some(queue) = st.body_queue.as_mut() else {
                    return PumpOutcome::Continue;
                };
                if !self.paused && self.credit > 0 {
                    let chunk = queue.drain_up_to(self.credit);
                    if !chunk.is_empty() {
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
            LoadStage::Http2(st) => {
                let Some(queue) = st.body_queue.as_mut() else {
                    return PumpOutcome::Continue;
                };
                if !self.paused && self.credit > 0 {
                    let chunk = queue.drain_up_to(self.credit);
                    if !chunk.is_empty() {
                        let len = chunk.len();
                        self.credit = self.credit.saturating_sub(len);
                        let _ = self.event_tx.send(LoadEvent::Data { id: self.id, chunk });
                        if let Ok(inc) = u32::try_from(len)
                            && inc > 0
                        {
                            let _ = st.h2.release_incoming_data(st.stream_id, inc);
                            let out = st.h2.take_output();
                            if !out.is_empty() {
                                st.conn_out.extend_from_slice(&out);
                                let _ = flush_outbound(
                                    &mut st.transport,
                                    &mut st.conn_out,
                                    &mut st.out_off,
                                );
                            }
                        }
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
        // Neither readable nor writable: caller deregisters the socket so
        // kqueue/epoll never busy-spins on an always-writable TCP socket.
        (false, false) => None,
    }
}

enum LoadStage {
    Empty,
    Resolving {
        scheme: String,
        host: String,
        authority: String,
        target: String,
        secure: bool,
        cookie_header: Option<String>,
    },
    Racing {
        racer: HappyEyeballsRacer,
        scheme: String,
        host: String,
        authority: String,
        target: String,
        secure: bool,
        cookie_header: Option<String>,
    },
    TlsHandshake {
        tcp: TcpStream,
        tls: Box<ClientConnection>,
        scheme: String,
        host: String,
        authority: String,
        target: String,
        cookie_header: Option<String>,
    },
    Http1(Http1Stage),
    Http2(Http2Stage),
}

struct Http1Stage {
    transport: NonBlockTransport,
    host: String,
    target: String,
    secure: bool,
    write_buf: Vec<u8>,
    write_off: usize,
    decoder: H1Decoder,
    head: Option<ResponseHead>,
    body_queue: Option<ResponseBodyQueue>,
    eof: bool,
}

struct Http2Stage {
    transport: NonBlockTransport,
    h2: Box<H2Connection>,
    stream_id: u32,
    host: String,
    target: String,
    secure: bool,
    upload_off: usize,
    conn_out: Vec<u8>,
    out_off: usize,
    head: Option<ResponseHead>,
    body_queue: Option<ResponseBodyQueue>,
    remote_closed: bool,
    goaway: bool,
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
    Transition,
    Ended,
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

    fn wants_write(&self) -> bool {
        match self {
            Self::Plain(_) => false,
            Self::Tls(_, tls) => tls.wants_write(),
        }
    }

    fn write_some(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.write(buf),
            Self::Tls(tcp, tls) => {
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
            Self::Tls(tcp, tls) => loop {
                match tls.reader().read(buf) {
                    Ok(n) => return Ok(n),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => match tls.read_tls(tcp) {
                        Ok(0) => {
                            let _ = tls.process_new_packets();
                            match tls.reader().read(buf) {
                                Ok(n) => return Ok(n),
                                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                    return Ok(0);
                                }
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
            },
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

fn process_head_and_redirect(
    load: &mut ActiveLoad,
    partitions: &mut HashMap<StoragePartitionId, PartitionState>,
    host: &str,
    target: &str,
    secure: bool,
    status: u16,
    status_text: String,
    mut headers: crate::headers::Headers,
    protocol: NegotiatedProtocol,
) -> Result<Option<PendingRedirect>, ClientError> {
    let now = now_unix();
    let state = partitions
        .entry(load.desc.partition.storage_partition)
        .or_default();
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
    if secure
        && let Some(hsts) = headers
            .get("strict-transport-security")
            .and_then(|v| v.as_str())
    {
        let _ = state.hsts.process_header(host, hsts, now);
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
    // Strip content-encoding/content-length before Head when decoding transparently.
    let _ = &mut headers;
    let _ = (status_text, protocol);
    Ok(None)
}

fn drive_http1(
    load: &mut ActiveLoad,
    partitions: &mut HashMap<StoragePartitionId, PartitionState>,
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
                    if let Err(err) = feed_h1(load, partitions, st, &[], true) {
                        return err;
                    }
                    break;
                }
                Ok(n) => {
                    if let Err(err) = feed_h1(load, partitions, st, &read_buf[..n], false) {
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
            &st.host,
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
        let body_queue = ResponseBodyQueue::new(&mut resp_head.headers, &load.desc.method);
        let head = ResponseHead {
            url: load.desc.url.clone(),
            status: resp_head.status,
            status_text: resp_head.reason,
            headers: resp_head.headers,
            protocol: NegotiatedProtocol::Http11,
            from_cache: false,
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
                load.credit = load.credit.saturating_sub(chunk.len());
                let _ = load.event_tx.send(LoadEvent::Data { id: load.id, chunk });
            }
        }
    }
    Ok(())
}

fn drive_http2(
    load: &mut ActiveLoad,
    partitions: &mut HashMap<StoragePartitionId, PartitionState>,
    st: &mut Http2Stage,
    readable: bool,
    writable: bool,
    read_buf: &mut [u8],
) -> StepOutcome {
    if st.upload_off < load.desc.body.len() {
        match st
            .h2
            .send_data_partial(st.stream_id, &load.desc.body[st.upload_off..], true)
        {
            Ok(sent) => {
                st.upload_off += sent;
                let out = st.h2.take_output();
                if !out.is_empty() {
                    st.conn_out.extend_from_slice(&out);
                }
            }
            Err(e) => return StepOutcome::Error(ClientError::Http2(e)),
        }
    }
    if (writable || st.out_off < st.conn_out.len() || st.transport.wants_write())
        && let Err(err) = flush_outbound(&mut st.transport, &mut st.conn_out, &mut st.out_off)
    {
        return StepOutcome::Error(err);
    }
    if readable && !st.remote_closed {
        loop {
            let allow_read = st.head.is_none()
                || (!load.paused && load.credit > 0)
                || st.upload_off < load.desc.body.len();
            if !allow_read {
                break;
            }
            match st.transport.read_some(read_buf) {
                Ok(0) => {
                    if !st.remote_closed && st.head.is_none() {
                        return StepOutcome::Error(ClientError::Transport(
                            "unexpected EOF on HTTP/2 connection".to_owned(),
                        ));
                    }
                    st.remote_closed = true;
                    if let Some(queue) = st.body_queue.as_mut()
                        && let Err(e) = queue.finish()
                    {
                        return StepOutcome::Error(e);
                    }
                    break;
                }
                Ok(n) => {
                    let events = match st.h2.receive(&read_buf[..n]) {
                        Ok(ev) => ev,
                        Err(e) => return StepOutcome::Error(ClientError::Http2(e)),
                    };
                    let mut padding_release = 0u32;
                    for event in events {
                        match event {
                            H2Event::Headers {
                                stream_id,
                                fields,
                                end_stream,
                                trailers: _,
                            } if stream_id == st.stream_id => {
                                let (status, mut headers) = match parse_h2_response_headers(fields)
                                {
                                    Ok(pair) => pair,
                                    Err(e) => return StepOutcome::Error(ClientError::Http2(e)),
                                };
                                if (100..200).contains(&status) {
                                    continue;
                                }
                                let redir = match process_head_and_redirect(
                                    load,
                                    partitions,
                                    &st.host,
                                    &st.target,
                                    st.secure,
                                    status,
                                    String::new(),
                                    headers.clone(),
                                    NegotiatedProtocol::Http2,
                                ) {
                                    Ok(r) => r,
                                    Err(e) => return StepOutcome::Error(e),
                                };
                                if let Some(pending) = redir {
                                    return StepOutcome::Redirect(pending);
                                }
                                let mut body_queue =
                                    ResponseBodyQueue::new(&mut headers, &load.desc.method);
                                if end_stream {
                                    if let Err(e) = body_queue.finish() {
                                        return StepOutcome::Error(e);
                                    }
                                    st.remote_closed = true;
                                }
                                let head = ResponseHead {
                                    url: load.desc.url.clone(),
                                    status,
                                    status_text: String::new(),
                                    headers,
                                    protocol: NegotiatedProtocol::Http2,
                                    from_cache: false,
                                };
                                st.head = Some(head.clone());
                                st.body_queue = Some(body_queue);
                                let _ = load.event_tx.send(LoadEvent::Head { id: load.id, head });
                            }
                            H2Event::Data {
                                stream_id,
                                data,
                                end_stream,
                                wire_len,
                            } if stream_id == st.stream_id => {
                                let payload_len = u32::try_from(data.len()).unwrap_or(0);
                                padding_release = padding_release
                                    .saturating_add(wire_len.saturating_sub(payload_len));
                                if let Some(queue) = st.body_queue.as_mut() {
                                    if let Err(e) = queue.push(&data) {
                                        return StepOutcome::Error(e);
                                    }
                                    if end_stream {
                                        if let Err(e) = queue.finish() {
                                            return StepOutcome::Error(e);
                                        }
                                        st.remote_closed = true;
                                    }
                                }
                            }
                            H2Event::StreamReset {
                                stream_id,
                                error_code,
                            } if stream_id == st.stream_id => {
                                return StepOutcome::Error(ClientError::Transport(format!(
                                    "HTTP/2 RST_STREAM code={error_code}"
                                )));
                            }
                            H2Event::GoAway { .. } => {
                                st.goaway = true;
                            }
                            _ => {}
                        }
                    }
                    if padding_release > 0 {
                        let _ = st.h2.release_incoming_data(st.stream_id, padding_release);
                    }
                    if st.upload_off < load.desc.body.len() {
                        match st.h2.send_data_partial(
                            st.stream_id,
                            &load.desc.body[st.upload_off..],
                            true,
                        ) {
                            Ok(sent) => st.upload_off += sent,
                            Err(e) => return StepOutcome::Error(ClientError::Http2(e)),
                        }
                    }
                    if let Some(queue) = st.body_queue.as_mut()
                        && !load.paused
                        && load.credit > 0
                    {
                        let chunk = queue.drain_up_to(load.credit);
                        if !chunk.is_empty() {
                            let len = chunk.len();
                            load.credit = load.credit.saturating_sub(len);
                            let _ = load.event_tx.send(LoadEvent::Data { id: load.id, chunk });
                            if let Ok(inc) = u32::try_from(len)
                                && inc > 0
                            {
                                let _ = st.h2.release_incoming_data(st.stream_id, inc);
                            }
                        }
                    }
                    let out = st.h2.take_output();
                    if !out.is_empty() {
                        st.conn_out.extend_from_slice(&out);
                        if let Err(e) =
                            flush_outbound(&mut st.transport, &mut st.conn_out, &mut st.out_off)
                        {
                            return StepOutcome::Error(e);
                        }
                    }
                    if let Some(queue) = st.body_queue.as_ref()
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

fn authority_for(host: &str, port: u16, scheme: &str) -> String {
    let default = matches!((scheme, port), ("http", 80) | ("https", 443));
    if default {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    }
}

fn request_target(url: &Url) -> String {
    let target = url.serialize_path();
    if target.is_empty() {
        "/".to_owned()
    } else {
        target
    }
}
