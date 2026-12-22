//! Single-threaded `mio` reactor for `NetworkService`.
//!
//! Runs all concurrent HTTP/1.1, HTTP/2, and TLS transfers on one OS thread
//! with zero per-request threads, 0.0% idle CPU when waiting in `poll.poll`,
//! microsecond wakeup for cancellation via `mio::Waker`, and credit-gated
//! backpressure.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::SocketAddr;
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
use crate::h2::{
    CLIENT_INITIAL_CONN_WINDOW, CLIENT_INITIAL_STREAM_WINDOW, ERROR_CANCEL, H2Connection, H2Event,
};
use crate::partition::NetworkPartitionKey;
use crate::tls::{self, ALPN_H2};
use crate::ua::UserAgent;

use super::loader::{
    CookieSelection, H1Decoder, RedirectDecision, ResponseBodyQueue, build_h2_request_fields,
    build_http1_request_bytes, is_redirect, is_same_site_for_cookies, parse_h2_response_headers,
    resolve_addrs, resolve_redirect, select_cookie_header, store_response_cookies,
};
use super::{
    LoadCommand, LoadError, LoadEvent, LoadId, PartitionState, RequestDescriptor, ResponseHead,
};

const WAKE_TOKEN: Token = Token(0);
const READ_BUF_BYTES: usize = 64 * 1024;
const EVENTS_CAPACITY: usize = 1024;

/// Internal messages sent to the single reactor thread.
pub(crate) enum ReactorMsg {
    Start {
        id: LoadId,
        desc: RequestDescriptor,
        event_tx: Sender<LoadEvent>,
    },
    Command(LoadCommand),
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
                    partitions: HashMap::new(),
                    slots: Vec::new(),
                    by_id: HashMap::new(),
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
    partitions: HashMap<StoragePartitionId, PartitionState>,
    slots: Vec<Option<ActiveLoad>>,
    by_id: HashMap<LoadId, usize>,
    active_loads: Arc<AtomicUsize>,
    poll_iterations: Arc<AtomicU64>,
    shutdown: bool,
}

impl Reactor {
    fn run(&mut self) {
        let mut events = Events::with_capacity(EVENTS_CAPACITY);
        let mut read_buf = vec![0u8; READ_BUF_BYTES];

        while !self.shutdown {
            self.drain_messages();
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
                let Some(slot_idx) = event.token().0.checked_sub(1) else {
                    continue;
                };
                self.drive_slot(
                    slot_idx,
                    event.is_readable(),
                    event.is_writable(),
                    &mut read_buf,
                );
            }
            if woke {
                self.drain_messages();
            }
            self.check_deadlines();
        }

        // Clean teardown: deregister and drop every remaining socket.
        for slot_idx in 0..self.slots.len() {
            if let Some(mut load) = self.slots[slot_idx].take() {
                load.deregister(&self.poll);
                let _ = load.event_tx.send(LoadEvent::Failed {
                    id: load.id,
                    error: LoadError::Cancelled,
                });
            }
        }
        self.by_id.clear();
        self.active_loads.store(0, Ordering::Release);
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                ReactorMsg::Start { id, desc, event_tx } => self.start_load(id, desc, event_tx),
                ReactorMsg::Command(cmd) => self.handle_command(cmd),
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
        load.deregister(&self.poll);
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
        let mut load = ActiveLoad {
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
            registered: false,
        };
        if let Err(err) = self.begin_hop(&mut load, 0) {
            let _ = load.event_tx.send(LoadEvent::Failed {
                id,
                error: LoadError::Client(err),
            });
            return;
        }
        let slot_idx = self.alloc_slot(load);
        if let Err(err) = self.register_slot(slot_idx) {
            self.finish_error(slot_idx, LoadError::Client(err));
        }
    }

    fn begin_hop(&mut self, load: &mut ActiveLoad, slot_hint: usize) -> Result<(), ClientError> {
        let _ = slot_hint;
        let mut url =
            Url::parse(&load.desc.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
        let now = now_unix();
        let state = self
            .partitions
            .entry(load.desc.partition.storage_partition)
            .or_default();
        if url.scheme() == "http"
            && let Some(upgraded) = state.hsts.upgrade_url(&load.desc.url, now)
        {
            url = Url::parse(&upgraded).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
            load.desc.url = upgraded;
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
        let same_site = load.redirect_chain_same_site
            && is_same_site_for_cookies(
                &load.desc.partition,
                load.desc.client_origin.as_ref(),
                &load.desc.ancestor_frame_sites,
                &url,
            );
        let cookie_header = select_cookie_header(
            &state.cookies,
            &load.desc.partition,
            &CookieSelection {
                include_credentials: load.desc.include_credentials,
                is_top_level_navigation: load.desc.is_top_level_navigation,
                method: &load.desc.method,
                host: &host,
                target: &target,
                secure,
                same_site_for_cookies: same_site,
                now_unix: now,
            },
        );
        let addrs = resolve_addrs(&host, port)?;
        let mut last_err = None;
        for (i, addr) in addrs.iter().enumerate() {
            match TcpStream::connect(*addr) {
                Ok(tcp) => {
                    load.stage = LoadStage::Connecting {
                        tcp,
                        remaining_addrs: addrs[i + 1..].to_vec(),
                        scheme,
                        host,
                        authority,
                        target,
                        secure,
                        cookie_header,
                    };
                    return Ok(());
                }
                Err(e) => last_err = Some(e),
            }
        }
        Err(ClientError::Transport(format!(
            "connect {host}:{port}: {}",
            last_err.map_or_else(|| "no address".to_owned(), |e| e.to_string())
        )))
    }

    fn register_slot(&mut self, slot_idx: usize) -> Result<(), ClientError> {
        let token = Token(slot_idx + 1);
        let Some(load) = self.slots[slot_idx].as_mut() else {
            return Ok(());
        };
        let Some(interest) = load.desired_interest() else {
            // Neither readable nor writable (e.g., paused or zero credit with
            // no outbound data): deregister so poll never busy-spins.
            load.deregister(&self.poll);
            return Ok(());
        };
        let was_registered = load.registered;
        if let Some(tcp) = load.tcp_mut() {
            let res = if was_registered {
                self.poll.registry().reregister(tcp, token, interest)
            } else {
                self.poll.registry().register(tcp, token, interest)
            };
            res.map_err(|e| ClientError::Transport(format!("poll register: {e}")))?;
            load.registered = true;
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
        let Some(mut load) = self.slots[slot_idx].take() else {
            return;
        };
        load.deregister(&self.poll);
        load.redirects_done = load.redirects_done.saturating_add(1);
        let _ = load.event_tx.send(LoadEvent::Redirect {
            id: load.id,
            status: pending.status,
            location: pending.location,
            next_url: pending.next_url,
        });
        if let Err(err) = self.begin_hop(&mut load, slot_idx) {
            self.by_id.remove(&load.id);
            self.active_loads.store(self.by_id.len(), Ordering::Release);
            let _ = load.event_tx.send(LoadEvent::Failed {
                id: load.id,
                error: LoadError::Client(err),
            });
            return;
        }
        self.slots[slot_idx] = Some(load);
        if let Err(err) = self.register_slot(slot_idx) {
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
            LoadStage::Empty => StepOutcome::Wait,
            LoadStage::Connecting {
                tcp,
                remaining_addrs,
                scheme,
                host,
                authority,
                target,
                secure,
                cookie_header,
            } => {
                if !writable && !readable {
                    load.stage = LoadStage::Connecting {
                        tcp,
                        remaining_addrs,
                        scheme,
                        host,
                        authority,
                        target,
                        secure,
                        cookie_header,
                    };
                    return StepOutcome::Wait;
                }
                match tcp.take_error() {
                    Ok(None) => {}
                    Ok(Some(err)) => {
                        return self.connect_next_or_fail(
                            slot_idx,
                            remaining_addrs,
                            scheme,
                            host,
                            authority,
                            target,
                            secure,
                            cookie_header,
                            err.to_string(),
                        );
                    }
                    Err(err) => {
                        return StepOutcome::Error(ClientError::Transport(format!(
                            "connect error check: {err}"
                        )));
                    }
                }
                if tcp.peer_addr().is_err() {
                    load.stage = LoadStage::Connecting {
                        tcp,
                        remaining_addrs,
                        scheme,
                        host,
                        authority,
                        target,
                        secure,
                        cookie_header,
                    };
                    return StepOutcome::Wait;
                }
                if secure {
                    let config = load
                        .desc
                        .tls_config
                        .clone()
                        .unwrap_or_else(|| Arc::clone(&self.default_tls));
                    let server_name = match tls::server_name(&host) {
                        Ok(n) => n,
                        Err(e) => return StepOutcome::Error(ClientError::Tls(e)),
                    };
                    let tls = match ClientConnection::new(config, server_name) {
                        Ok(c) => Box::new(c),
                        Err(e) => {
                            return StepOutcome::Error(ClientError::Tls(tls::AuxTlsError::Rustls(
                                e,
                            )));
                        }
                    };
                    load.stage = LoadStage::TlsHandshake {
                        tcp,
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
                        transport: NonBlockTransport::Plain(tcp),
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
                StepOutcome::Transition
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

    fn connect_next_or_fail(
        &mut self,
        slot_idx: usize,
        mut remaining_addrs: Vec<SocketAddr>,
        scheme: String,
        host: String,
        authority: String,
        target: String,
        secure: bool,
        cookie_header: Option<String>,
        err_msg: String,
    ) -> StepOutcome {
        let Some(load) = self.slots[slot_idx].as_mut() else {
            return StepOutcome::Wait;
        };
        while let Some(next_addr) = (!remaining_addrs.is_empty()).then(|| remaining_addrs.remove(0))
        {
            if let Ok(tcp) = TcpStream::connect(next_addr) {
                load.registered = false;
                load.stage = LoadStage::Connecting {
                    tcp,
                    remaining_addrs,
                    scheme,
                    host,
                    authority,
                    target,
                    secure,
                    cookie_header,
                };
                return StepOutcome::Transition;
            }
        }
        StepOutcome::Error(ClientError::Transport(format!("connect {host}: {err_msg}")))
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
    }

    fn next_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        self.slots
            .iter()
            .filter_map(Option::as_ref)
            .filter_map(|load| load.deadline)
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
    registered: bool,
}

impl ActiveLoad {
    fn tcp_mut(&mut self) -> Option<&mut TcpStream> {
        match &mut self.stage {
            LoadStage::Empty => None,
            LoadStage::Connecting { tcp, .. } | LoadStage::TlsHandshake { tcp, .. } => Some(tcp),
            LoadStage::Http1(st) => Some(st.transport.tcp_mut()),
            LoadStage::Http2(st) => Some(st.transport.tcp_mut()),
        }
    }

    fn deregister(&mut self, poll: &Poll) {
        if self.registered
            && let Some(tcp) = self.tcp_mut()
        {
            let _ = poll.registry().deregister(tcp);
            self.registered = false;
        }
    }

    fn desired_interest(&self) -> Option<Interest> {
        match &self.stage {
            LoadStage::Empty => None,
            LoadStage::Connecting { .. } => Some(Interest::READABLE | Interest::WRITABLE),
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
    Connecting {
        tcp: TcpStream,
        remaining_addrs: Vec<SocketAddr>,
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
