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
    CLIENT_INITIAL_CONN_WINDOW, CLIENT_INITIAL_STREAM_WINDOW, ERROR_CANCEL, ERROR_REFUSED_STREAM,
    ExtensiblePriority, H2Connection, H2Event,
};
use crate::headers::Headers;
use crate::partition::NetworkPartitionKey;
use crate::tls::{self, ALPN_H2};
use crate::ua::UserAgent;

use super::loader::{
    CookieSelection, H1Decoder, RedirectDecision, ResponseBodyQueue, build_h2_request_fields,
    build_http1_request_bytes, is_redirect, is_same_site_for_cookies, parse_h2_response_headers,
    resolve_addrs, resolve_redirect, select_cookie_header, store_response_cookies,
};
use super::pool::{
    ConnId, H2Pool, PoolKey, PoolLimits, PoolStats, PooledConn, PooledConnState, PooledH2,
    RetryKind, is_idempotent_method, pick_best_waiter,
};
use super::{
    LoadCommand, LoadError, LoadEvent, LoadId, PartitionState, RequestDescriptor, RequestPriority,
    ResponseHead,
};

const WAKE_TOKEN: Token = Token(0);
const READ_BUF_BYTES: usize = 64 * 1024;
const EVENTS_CAPACITY: usize = 1024;

fn load_token(slot_idx: usize) -> Token {
    Token(slot_idx * 2 + 1)
}

fn conn_token(conn_idx: usize) -> Token {
    Token(conn_idx * 2 + 2)
}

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
        limits: PoolLimits,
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
                    pool: H2Pool::new(limits),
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
    pool: H2Pool,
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
                let raw = event.token().0;
                if raw == WAKE_TOKEN.0 {
                    woke = true;
                    continue;
                }
                if raw % 2 == 1 {
                    let slot_idx = (raw - 1) / 2;
                    self.drive_slot(
                        slot_idx,
                        event.is_readable(),
                        event.is_writable(),
                        &mut read_buf,
                    );
                } else {
                    let conn_idx = (raw - 2) / 2;
                    self.drive_conn(
                        conn_idx,
                        event.is_readable(),
                        event.is_writable(),
                        &mut read_buf,
                    );
                }
            }
            if woke {
                self.drain_messages();
            }
            self.check_deadlines();
        }

        // Clean teardown: deregister and drop every remaining socket and pooled conn.
        for conn_idx in 0..self.pool.slots.len() {
            if let Some(mut conn) = self.pool.remove_conn(conn_idx) {
                deregister_conn(&self.poll, &mut conn);
            }
        }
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
            retries: 0,
            disallow_coalescing: false,
            deadline,
            stage: LoadStage::Empty,
            registered: false,
        };
        let slot_idx = self.alloc_slot(load);
        if let Err(err) = self.begin_hop_slot(slot_idx) {
            self.finish_error(slot_idx, LoadError::Client(err));
        }
    }

    fn begin_hop_slot(&mut self, slot_idx: usize) -> Result<(), ClientError> {
        let (id, hop) = {
            let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut) else {
                return Ok(());
            };
            let hop = prepare_hop(load, &mut self.partitions)?;
            (load.id, hop)
        };
        if !hop.secure {
            let tcp = connect_first(&hop.host, hop.port, &hop.addrs)?;
            let remaining_addrs = hop.addrs[tcp.1 + 1..].to_vec();
            if let Some(load) = self.slots[slot_idx].as_mut() {
                load.stage = LoadStage::Connecting {
                    tcp: tcp.0,
                    remaining_addrs,
                    host: hop.host,
                    authority: hop.authority,
                    target: hop.target,
                    cookie_header: hop.cookie_header,
                };
            }
            return self.register_slot(slot_idx);
        }

        let (tls_config, disallow_coalescing, pool_key) = {
            let Some(load) = self.slots[slot_idx].as_ref() else {
                return Ok(());
            };
            let cfg = load
                .desc
                .tls_config
                .clone()
                .unwrap_or_else(|| Arc::clone(&self.default_tls));
            let key = PoolKey::new(
                load.desc.partition.clone(),
                &hop.scheme,
                hop.port,
                load.desc.include_credentials,
                None,
            );
            (cfg, load.disallow_coalescing, key)
        };
        let fifo_seq = self.pool.next_fifo_seq();
        let waiter_stage = LoadStage::H2Waiter {
            conn_id: ConnId::UNASSIGNED,
            target_host: hop.host.clone(),
            authority: hop.authority,
            target: hop.target,
            scheme: hop.scheme,
            cookie_header: hop.cookie_header,
            resolved_addrs: hop.addrs.clone(),
            fifo_seq,
        };

        if let Some((conn_id, _coalesced)) = self.pool.find_established_match(
            &pool_key,
            &hop.host,
            &hop.addrs,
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
            &hop.host,
            &hop.addrs,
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
        if self.pool.count_for_host(&pool_key, &hop.host)
            >= self.pool.limits.max_connections_per_host
        {
            return Err(ClientError::Transport(format!(
                "connection pool limit reached for {}",
                hop.host
            )));
        }

        let (tcp, used_idx) = connect_first(&hop.host, hop.port, &hop.addrs)?;
        let remaining_addrs = hop.addrs[used_idx + 1..].to_vec();
        let target_ips: Vec<IpAddr> = hop.addrs.iter().map(SocketAddr::ip).collect();
        let (conn_idx, conn_id) = self.pool.alloc_conn(
            pool_key,
            hop.host,
            target_ips,
            tls_config,
            PooledConnState::Connecting {
                tcp,
                remaining_addrs,
            },
        );
        if let Some(load) = self.slots[slot_idx].as_mut() {
            load.stage = set_waiter_conn(waiter_stage, conn_id);
        }
        if let Some(conn) = self.pool.slots[conn_idx].as_mut() {
            conn.waiters.push_back(id);
        }
        if let Err(err) = self.register_conn(conn_idx) {
            self.close_conn(conn_idx, Some(ClientError::Transport(err.to_string())));
            return Err(err);
        }
        Ok(())
    }

    fn register_slot(&mut self, slot_idx: usize) -> Result<(), ClientError> {
        let token = load_token(slot_idx);
        let Some(load) = self.slots[slot_idx].as_mut() else {
            return Ok(());
        };
        let Some(interest) = load.desired_interest() else {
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

    fn register_conn(&mut self, conn_idx: usize) -> Result<(), ClientError> {
        let token = conn_token(conn_idx);
        let interest = {
            let Some(conn) = self.pool.slots.get(conn_idx).and_then(Option::as_ref) else {
                return Ok(());
            };
            desired_conn_interest(conn, &self.slots, &self.by_id)
        };
        let Some(conn) = self.pool.slots.get_mut(conn_idx).and_then(Option::as_mut) else {
            return Ok(());
        };
        let Some(interest) = interest else {
            deregister_conn(&self.poll, conn);
            return Ok(());
        };
        let was_registered = conn.registered;
        if let Some(tcp) = conn.tcp_mut() {
            let res = if was_registered {
                self.poll.registry().reregister(tcp, token, interest)
            } else {
                self.poll.registry().register(tcp, token, interest)
            };
            res.map_err(|e| ClientError::Transport(format!("poll register conn: {e}")))?;
            conn.registered = true;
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
            Some(load) => load.flush_h1_body_under_credit(),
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
        let Some(mut load) = self.slots[slot_idx].take() else {
            return;
        };
        load.deregister(&self.poll);
        load.redirects_done = load.redirects_done.saturating_add(1);
        load.retries = 0;
        load.disallow_coalescing = false;
        let _ = load.event_tx.send(LoadEvent::Redirect {
            id: load.id,
            status: pending.status,
            location: pending.location,
            next_url: pending.next_url,
        });
        load.stage = LoadStage::Empty;
        self.slots[slot_idx] = Some(load);
        if let Err(err) = self.begin_hop_slot(slot_idx) {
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
        if let Err(err) = self.begin_hop_slot(slot_idx) {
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
        if let Err(err) = self.begin_hop_slot(slot_idx) {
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
        let Some(load) = self.slots.get_mut(slot_idx).and_then(Option::as_mut) else {
            return StepOutcome::Wait;
        };
        let stage = std::mem::replace(&mut load.stage, LoadStage::Empty);
        match stage {
            LoadStage::Connecting {
                tcp,
                mut remaining_addrs,
                host,
                authority,
                target,
                cookie_header,
            } => {
                if !writable && !readable {
                    load.stage = LoadStage::Connecting {
                        tcp,
                        remaining_addrs,
                        host,
                        authority,
                        target,
                        cookie_header,
                    };
                    return StepOutcome::Wait;
                }
                match tcp.take_error() {
                    Ok(None) => {}
                    Ok(Some(err)) => {
                        while let Some(next_addr) =
                            (!remaining_addrs.is_empty()).then(|| remaining_addrs.remove(0))
                        {
                            if let Ok(next_tcp) = TcpStream::connect(next_addr) {
                                load.registered = false;
                                load.stage = LoadStage::Connecting {
                                    tcp: next_tcp,
                                    remaining_addrs,
                                    host,
                                    authority,
                                    target,
                                    cookie_header,
                                };
                                return StepOutcome::Transition;
                            }
                        }
                        return StepOutcome::Error(ClientError::Transport(format!(
                            "connect {host}: {err}"
                        )));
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
                        host,
                        authority,
                        target,
                        cookie_header,
                    };
                    return StepOutcome::Wait;
                }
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
                PooledConnState::Connecting {
                    tcp,
                    mut remaining_addrs,
                } => {
                    if !loop_writable && !loop_readable {
                        conn.state = PooledConnState::Connecting {
                            tcp,
                            remaining_addrs,
                        };
                        let _ = self.register_conn(conn_idx);
                        return;
                    }
                    match tcp.take_error() {
                        Ok(None) => {}
                        Ok(Some(err)) => {
                            if let Some((next_tcp, idx)) = connect_next_remaining(&remaining_addrs)
                            {
                                remaining_addrs = remaining_addrs[idx + 1..].to_vec();
                                conn.registered = false;
                                conn.state = PooledConnState::Connecting {
                                    tcp: next_tcp,
                                    remaining_addrs,
                                };
                                let _ = self.register_conn(conn_idx);
                                loop_readable = true;
                                loop_writable = true;
                                continue;
                            }
                            let host = conn.primary_host.clone();
                            conn.state = PooledConnState::Empty;
                            self.close_conn(
                                conn_idx,
                                Some(ClientError::Transport(format!("connect {host}: {err}"))),
                            );
                            return;
                        }
                        Err(err) => {
                            conn.state = PooledConnState::Empty;
                            self.close_conn(
                                conn_idx,
                                Some(ClientError::Transport(format!(
                                    "connect error check: {err}"
                                ))),
                            );
                            return;
                        }
                    }
                    if tcp.peer_addr().is_err() {
                        conn.state = PooledConnState::Connecting {
                            tcp,
                            remaining_addrs,
                        };
                        let _ = self.register_conn(conn_idx);
                        return;
                    }
                    let server_name = match tls::server_name(&conn.primary_host) {
                        Ok(n) => n,
                        Err(e) => {
                            conn.state = PooledConnState::Empty;
                            self.close_conn(conn_idx, Some(ClientError::Tls(e)));
                            return;
                        }
                    };
                    let tls = match ClientConnection::new(Arc::clone(&conn.tls_config), server_name)
                    {
                        Ok(c) => Box::new(c),
                        Err(e) => {
                            conn.state = PooledConnState::Empty;
                            self.close_conn(
                                conn_idx,
                                Some(ClientError::Tls(tls::AuxTlsError::Rustls(e))),
                            );
                            return;
                        }
                    };
                    conn.state = PooledConnState::TlsHandshake { tcp, tls };
                    loop_readable = true;
                    loop_writable = true;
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
                let redir = match process_head_and_redirect(
                    load,
                    &mut self.partitions,
                    &target_host,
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
                let mut body_queue = ResponseBodyQueue::new(&mut headers, &load.desc.method);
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
        tcp: TcpStream,
        tls: Box<ClientConnection>,
    ) {
        let Some(mut conn) = self.pool.remove_conn(conn_idx) else {
            return;
        };
        deregister_conn(&self.poll, &mut conn);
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
            let req_bytes = build_http1_request_bytes(
                &load.desc,
                &self.user_agent,
                &authority,
                &target,
                cookie_header.as_deref(),
            );
            load.stage = LoadStage::Http1(Http1Stage {
                transport: NonBlockTransport::Tls(tcp, tls),
                host: target_host,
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
                if let Err(err) = self.start_direct_tls_http1(slot_idx) {
                    self.finish_error(slot_idx, LoadError::Client(err));
                }
            }
        }
    }

    fn start_direct_tls_http1(&mut self, slot_idx: usize) -> Result<(), ClientError> {
        // Fallback when a peer negotiated HTTP/1.1 instead of H2: retry on a fresh
        // pool entry that negotiates TLS directly without attaching to an H2 conn.
        let (hop, tls_config) = {
            let Some(load) = self.slots[slot_idx].as_mut() else {
                return Ok(());
            };
            let hop = prepare_hop(load, &mut self.partitions)?;
            let cfg = load
                .desc
                .tls_config
                .clone()
                .unwrap_or_else(|| Arc::clone(&self.default_tls));
            (hop, cfg)
        };
        let (tcp, used_idx) = connect_first(&hop.host, hop.port, &hop.addrs)?;
        let remaining_addrs = hop.addrs[used_idx + 1..].to_vec();
        let target_ips: Vec<IpAddr> = hop.addrs.iter().map(SocketAddr::ip).collect();
        let key = {
            let Some(load) = self.slots[slot_idx].as_ref() else {
                return Ok(());
            };
            PoolKey::new(
                load.desc.partition.clone(),
                &hop.scheme,
                hop.port,
                load.desc.include_credentials,
                None,
            )
        };
        let (conn_idx, conn_id) = self.pool.alloc_conn(
            key,
            hop.host.clone(),
            target_ips,
            tls_config,
            PooledConnState::Connecting {
                tcp,
                remaining_addrs,
            },
        );
        let fifo_seq = self.pool.next_fifo_seq();
        if let Some(load) = self.slots[slot_idx].as_mut() {
            let id = load.id;
            load.stage = LoadStage::H2Waiter {
                conn_id,
                target_host: hop.host,
                authority: hop.authority,
                target: hop.target,
                scheme: hop.scheme,
                cookie_header: hop.cookie_header,
                resolved_addrs: hop.addrs,
                fifo_seq,
            };
            if let Some(conn) = self.pool.slots[conn_idx].as_mut() {
                conn.waiters.push_back(id);
            }
        }
        self.register_conn(conn_idx)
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
            let fields = build_h2_request_fields(
                &load.desc,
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
        deregister_conn(&self.poll, &mut conn);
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
            .filter_map(|load| load.deadline)
            .min();
        let pool_dl = self.pool.next_liveness_deadline();
        match (load_dl, pool_dl) {
            (Some(a), Some(b)) => Some(a.min(b).saturating_duration_since(now)),
            (Some(a), None) | (None, Some(a)) => Some(a.saturating_duration_since(now)),
            (None, None) => None,
        }
    }
}

struct PreparedHop {
    scheme: String,
    host: String,
    port: u16,
    authority: String,
    target: String,
    secure: bool,
    cookie_header: Option<String>,
    addrs: Vec<SocketAddr>,
}

fn prepare_hop(
    load: &mut ActiveLoad,
    partitions: &mut HashMap<StoragePartitionId, PartitionState>,
) -> Result<PreparedHop, ClientError> {
    let mut url = Url::parse(&load.desc.url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
    let now = now_unix();
    let state = partitions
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
    Ok(PreparedHop {
        scheme,
        host,
        port,
        authority,
        target,
        secure,
        cookie_header,
        addrs,
    })
}

fn connect_first(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
) -> Result<(TcpStream, usize), ClientError> {
    let mut last_err = None;
    for (i, addr) in addrs.iter().enumerate() {
        match TcpStream::connect(*addr) {
            Ok(tcp) => return Ok((tcp, i)),
            Err(e) => last_err = Some(e),
        }
    }
    Err(ClientError::Transport(format!(
        "connect {host}:{port}: {}",
        last_err.map_or_else(|| "no address".to_owned(), |e| e.to_string())
    )))
}

fn connect_next_remaining(remaining: &[SocketAddr]) -> Option<(TcpStream, usize)> {
    for (i, addr) in remaining.iter().enumerate() {
        if let Ok(tcp) = TcpStream::connect(*addr) {
            return Some((tcp, i));
        }
    }
    None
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

fn deregister_conn(poll: &Poll, conn: &mut PooledConn) {
    if conn.registered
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
        PooledConnState::Empty => None,
        PooledConnState::Connecting { .. } => Some(Interest::READABLE | Interest::WRITABLE),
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
    registered: bool,
}

impl ActiveLoad {
    fn tcp_mut(&mut self) -> Option<&mut TcpStream> {
        match &mut self.stage {
            LoadStage::Connecting { tcp, .. } => Some(tcp),
            LoadStage::Http1(st) => Some(st.transport.tcp_mut()),
            LoadStage::Empty | LoadStage::H2Waiter { .. } | LoadStage::H2Stream { .. } => None,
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
            LoadStage::Empty | LoadStage::H2Waiter { .. } | LoadStage::H2Stream { .. } => None,
            LoadStage::Connecting { .. } => Some(Interest::READABLE | Interest::WRITABLE),
            LoadStage::Http1(st) => {
                let want_write = st.write_off < st.write_buf.len() || st.transport.wants_write();
                let want_read = st.head.is_none() || (!self.paused && self.credit > 0);
                combine_interest(want_read, want_write)
            }
        }
    }

    fn flush_h1_body_under_credit(&mut self) -> PumpOutcome {
        let LoadStage::Http1(st) = &mut self.stage else {
            return PumpOutcome::Continue;
        };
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
    Connecting {
        tcp: TcpStream,
        remaining_addrs: Vec<SocketAddr>,
        host: String,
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
    host: &str,
    target: &str,
    secure: bool,
    status: u16,
    status_text: String,
    headers: Headers,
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

fn authority_for(host: &str, port: u16, scheme: &str) -> String {
    let default_port = if scheme == "https" { 443 } else { 80 };
    if port == default_port {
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
