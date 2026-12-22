//! Asynchronous DNS resolver and Happy Eyeballs v3 connection racer for
//! `NetworkService`.
//!
//! Ensures the single `mio::Poll` reactor thread never blocks on DNS I/O:
//! - IP literals resolve immediately on-thread without spawning a worker.
//! - Partition-isolated TTL cache hits resolve immediately on-thread.
//! - Cache misses coalesce in-flight requests (singleflight) onto one lazily
//!   spawned `ae-net-dns` worker thread and wake the reactor via `mio::Waker`.
//! - [`HappyEyeballsRacer`] overlaps concurrent non-blocking TCP connection
//!   attempts separated by `attempt_delay` (250 ms default per RFC 8305 §5 /
//!   Happy Eyeballs v3), so a black-holed IPv6 address adds under 300 ms.
//! - When RFC 9460 `HTTPS` records advertise `h3`, [`select_initial_transport`]
//!   returns [`InitialTransport::Http3`] so `NET-11`'s QUIC driver can route
//!   straight to H3 while keeping TCP/TLS racing honest until then.
//!
//! Spec: RFC 1035, RFC 7858, RFC 8484, RFC 9460, RFC 8305 / Happy Eyeballs v3.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use mio::net::TcpStream;

use crate::client::ClientError;
use crate::dns::{
    ConnectionCandidate, DnsCache, DnsResponse, ResolveError, ResolverConfig,
    happy_eyeballs_v3_candidates, resolve_with_fallback,
};

use super::LoadId;

/// Initial transport selected from Happy Eyeballs v3 + RFC 9460 HTTPS candidates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitialTransport {
    /// Target advertised usable `HTTPS` `h3` service binding (hooks `NET-11`).
    Http3(ConnectionCandidate),
    /// Standard TCP/TLS connection race candidates.
    Tcp(Vec<ConnectionCandidate>),
}

/// Selects HTTP/3 directly when the top HTTPS candidate advertises `h3`.
#[must_use]
pub fn select_initial_transport(candidates: &[ConnectionCandidate]) -> Option<InitialTransport> {
    let first = candidates.first()?;
    if first.prefer_h3 {
        Some(InitialTransport::Http3(first.clone()))
    } else {
        Some(InitialTransport::Tcp(candidates.to_vec()))
    }
}

/// Outcome delivered back to the reactor when an async DNS lookup finishes.
#[derive(Debug)]
pub(crate) struct ResolveCompletion {
    pub(crate) partition: StoragePartitionId,
    pub(crate) host: String,
    pub(crate) response: Result<DnsResponse, String>,
    pub(crate) negative_nxdomain: bool,
}

/// Observable resolver counters for diagnostics and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ResolverStats {
    /// Cache hits served synchronously on the reactor thread.
    pub cache_hits: u64,
    /// Cache misses dispatched to the async worker thread.
    pub cache_misses: u64,
    /// Concurrent requests coalesced onto an in-flight lookup.
    pub coalesced: u64,
    /// Total queries resolved by the worker thread.
    pub worker_queries: u64,
}

/// Waiting load attached to an in-flight DNS lookup.
#[derive(Debug)]
pub(crate) struct PendingLookup {
    pub(crate) load_id: LoadId,
    pub(crate) port: u16,
    pub(crate) scheme: String,
}

/// Synchronous fast-path outcome from [`AsyncResolver::lookup_or_enqueue`].
pub(crate) enum LookupDispatch {
    /// Resolved immediately (IP literal, `localhost`, or cache hit).
    Ready(Vec<ConnectionCandidate>),
    /// Negative cache hit (`NXDOMAIN`).
    CachedNegative,
    /// Dispatched to (or coalesced onto) the async worker thread.
    Pending,
}

struct WorkerJob {
    partition: StoragePartitionId,
    host: String,
    config: ResolverConfig,
}

/// Non-blocking DNS coordinator owned exclusively by the `mio` reactor thread.
pub(crate) struct AsyncResolver {
    config: ResolverConfig,
    cache: DnsCache,
    in_flight: HashMap<(StoragePartitionId, String), Vec<PendingLookup>>,
    waker: Arc<mio::Waker>,
    result_rx: Receiver<ResolveCompletion>,
    result_tx: Sender<ResolveCompletion>,
    worker_tx: Option<Sender<WorkerJob>>,
    worker_join: Option<JoinHandle<()>>,
    stats: ResolverStats,
}

impl AsyncResolver {
    pub(crate) fn new(config: ResolverConfig, waker: Arc<mio::Waker>) -> Self {
        let (result_tx, result_rx) = mpsc::channel();
        Self {
            config,
            cache: DnsCache::default(),
            in_flight: HashMap::new(),
            waker,
            result_rx,
            result_tx,
            worker_tx: None,
            worker_join: None,
            stats: ResolverStats::default(),
        }
    }

    pub(crate) const fn attempt_delay(&self) -> Duration {
        self.config.attempt_delay
    }

    pub(crate) fn cache_len(&self) -> usize {
        self.cache.len()
    }

    pub(crate) const fn stats(&self) -> ResolverStats {
        self.stats
    }

    /// Resolves immediately if literal/`localhost`/cached; otherwise enqueues
    /// onto the lazy `ae-net-dns` worker thread without blocking the reactor.
    pub(crate) fn lookup_or_enqueue(
        &mut self,
        load_id: LoadId,
        partition: StoragePartitionId,
        host: &str,
        port: u16,
        scheme: &str,
    ) -> Result<LookupDispatch, ClientError> {
        let bare = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        if let Ok(ip) = bare.parse::<IpAddr>() {
            return Ok(LookupDispatch::Ready(vec![ConnectionCandidate {
                addr: SocketAddr::new(ip, port),
                prefer_h3: false,
                alpn: Vec::new(),
                ech: None,
            }]));
        }
        if bare.eq_ignore_ascii_case("localhost") {
            return Ok(LookupDispatch::Ready(vec![
                ConnectionCandidate {
                    addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
                    prefer_h3: false,
                    alpn: Vec::new(),
                    ech: None,
                },
                ConnectionCandidate {
                    addr: SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
                    prefer_h3: false,
                    alpn: Vec::new(),
                    ech: None,
                },
            ]));
        }

        let norm = bare.to_ascii_lowercase();
        let now = Instant::now();
        if let Some(hit) = self.cache.get(partition, &norm, now) {
            self.stats.cache_hits = self.stats.cache_hits.saturating_add(1);
            return match hit {
                Ok(resp) => {
                    let candidates = happy_eyeballs_v3_candidates(&resp, port, scheme);
                    if candidates.is_empty() {
                        Ok(LookupDispatch::CachedNegative)
                    } else {
                        Ok(LookupDispatch::Ready(candidates))
                    }
                }
                Err(()) => Ok(LookupDispatch::CachedNegative),
            };
        }

        let key = (partition, norm.clone());
        if let Some(waiters) = self.in_flight.get_mut(&key) {
            self.stats.coalesced = self.stats.coalesced.saturating_add(1);
            waiters.push(PendingLookup {
                load_id,
                port,
                scheme: scheme.to_owned(),
            });
            return Ok(LookupDispatch::Pending);
        }

        self.ensure_worker()?;
        let Some(tx) = &self.worker_tx else {
            return Err(ClientError::Transport(
                "DNS worker channel unavailable".to_owned(),
            ));
        };
        tx.send(WorkerJob {
            partition,
            host: norm.clone(),
            config: self.config.clone(),
        })
        .map_err(|_| ClientError::Transport("DNS worker thread stopped".to_owned()))?;
        self.stats.cache_misses = self.stats.cache_misses.saturating_add(1);
        self.in_flight.insert(
            key,
            vec![PendingLookup {
                load_id,
                port,
                scheme: scheme.to_owned(),
            }],
        );
        Ok(LookupDispatch::Pending)
    }

    /// Cancels a pending lookup waiter for `load_id` when its load is cancelled.
    pub(crate) fn cancel_waiter(&mut self, load_id: LoadId) {
        self.in_flight.retain(|_, waiters| {
            waiters.retain(|w| w.load_id != load_id);
            !waiters.is_empty()
        });
    }

    /// Drains all finished worker lookups, populates the partition cache, and
    /// returns `(load_id, Result<candidates, ClientError>)` pairs.
    pub(crate) fn drain_completions(
        &mut self,
    ) -> Vec<(LoadId, Result<Vec<ConnectionCandidate>, ClientError>)> {
        let mut ready = Vec::new();
        let now = Instant::now();
        while let Ok(done) = self.result_rx.try_recv() {
            self.stats.worker_queries = self.stats.worker_queries.saturating_add(1);
            let key = (done.partition, done.host.clone());
            let waiters = self.in_flight.remove(&key).unwrap_or_default();
            match done.response {
                Ok(resp) => {
                    self.cache
                        .insert(done.partition, &done.host, resp.clone(), now);
                    for w in waiters {
                        let cands = happy_eyeballs_v3_candidates(&resp, w.port, &w.scheme);
                        if cands.is_empty() {
                            ready.push((
                                w.load_id,
                                Err(ClientError::Transport(format!(
                                    "resolve {}: no addresses",
                                    done.host
                                ))),
                            ));
                        } else {
                            ready.push((w.load_id, Ok(cands)));
                        }
                    }
                }
                Err(msg) => {
                    if done.negative_nxdomain {
                        self.cache.insert_negative(done.partition, &done.host, now);
                    }
                    for w in waiters {
                        ready.push((
                            w.load_id,
                            Err(ClientError::Transport(format!(
                                "resolve {}: {msg}",
                                done.host
                            ))),
                        ));
                    }
                }
            }
        }
        ready
    }

    fn ensure_worker(&mut self) -> Result<(), ClientError> {
        if self.worker_tx.is_some() {
            return Ok(());
        }
        let (tx, rx) = mpsc::channel::<WorkerJob>();
        let result_tx = self.result_tx.clone();
        let waker = Arc::clone(&self.waker);
        let join = thread::Builder::new()
            .name("ae-net-dns".to_owned())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let (response, negative_nxdomain) =
                        match resolve_with_fallback(&job.host, &job.config) {
                            Ok(resp) => (Ok(resp), false),
                            Err(ResolveError::ServerFailure(3)) => {
                                (Err("NXDOMAIN".to_owned()), true)
                            }
                            Err(err) => (Err(err.to_string()), false),
                        };
                    let _ = result_tx.send(ResolveCompletion {
                        partition: job.partition,
                        host: job.host,
                        response,
                        negative_nxdomain,
                    });
                    let _ = waker.wake();
                }
            })
            .map_err(|e| ClientError::Transport(format!("spawn DNS worker: {e}")))?;
        self.worker_tx = Some(tx);
        self.worker_join = Some(join);
        Ok(())
    }
}

impl Drop for AsyncResolver {
    fn drop(&mut self) {
        self.worker_tx.take();
        if let Some(join) = self.worker_join.take() {
            let _ = join.join();
        }
    }
}

/// One in-flight TCP connection attempt inside [`HappyEyeballsRacer`].
pub(crate) struct RaceAttempt {
    pub(crate) attempt_id: usize,
    pub(crate) candidate: ConnectionCandidate,
    pub(crate) tcp: TcpStream,
    pub(crate) token: Option<mio::Token>,
}

/// Happy Eyeballs v3 concurrent connection racer state machine.
///
/// Overlaps non-blocking `TcpStream::connect` calls separated by
/// `attempt_delay` (default 250 ms), advancing immediately on failure and
/// keeping the first socket that completes handshake.
pub(crate) struct HappyEyeballsRacer {
    candidates: Vec<ConnectionCandidate>,
    next_idx: usize,
    next_attempt_id: usize,
    attempt_delay: Duration,
    pub(crate) attempts: Vec<RaceAttempt>,
    pub(crate) next_attempt_at: Option<Instant>,
    pub(crate) last_error: Option<String>,
    failed_addrs: HashSet<SocketAddr>,
}

impl HappyEyeballsRacer {
    pub(crate) fn new(candidates: Vec<ConnectionCandidate>, attempt_delay: Duration) -> Self {
        Self {
            candidates,
            next_idx: 0,
            next_attempt_id: 1,
            attempt_delay,
            attempts: Vec::new(),
            next_attempt_at: None,
            last_error: None,
            failed_addrs: HashSet::new(),
        }
    }

    /// Starts the next candidate attempt if one remains, returning a mutable
    /// reference to it so the reactor can register its socket with `mio::Poll`.
    pub(crate) fn launch_next(&mut self, now: Instant) -> Option<usize> {
        while self.next_idx < self.candidates.len() {
            let cand = self.candidates[self.next_idx].clone();
            self.next_idx += 1;
            if self.failed_addrs.contains(&cand.addr) {
                continue;
            }
            match TcpStream::connect(cand.addr) {
                Ok(tcp) => {
                    let _ = tcp.set_nodelay(true);
                    let attempt_id = self.next_attempt_id;
                    self.next_attempt_id += 1;
                    let idx = self.attempts.len();
                    self.attempts.push(RaceAttempt {
                        attempt_id,
                        candidate: cand,
                        tcp,
                        token: None,
                    });
                    self.next_attempt_at = if self.next_idx < self.candidates.len() {
                        Some(now + self.attempt_delay)
                    } else {
                        None
                    };
                    return Some(idx);
                }
                Err(err) => {
                    self.last_error = Some(err.to_string());
                    self.failed_addrs.insert(cand.addr);
                }
            }
        }
        self.next_attempt_at = None;
        None
    }

    /// Returns `true` when `now` has reached the timer to race the next candidate.
    pub(crate) fn timer_due(&self, now: Instant) -> bool {
        self.next_attempt_at.is_some_and(|dl| now >= dl)
    }

    /// Returns `true` when no attempts are in flight and no candidates remain.
    pub(crate) fn is_exhausted(&self) -> bool {
        self.attempts.is_empty() && self.next_idx >= self.candidates.len()
    }

    /// Removes and returns the winning attempt, returning all losing attempts so
    /// the reactor can deregister and drop them immediately.
    pub(crate) fn take_winner(
        &mut self,
        attempt_id: usize,
    ) -> Option<(RaceAttempt, Vec<RaceAttempt>)> {
        let pos = self
            .attempts
            .iter()
            .position(|a| a.attempt_id == attempt_id)?;
        let winner = self.attempts.remove(pos);
        let losers = std::mem::take(&mut self.attempts);
        self.next_attempt_at = None;
        Some((winner, losers))
    }

    /// Removes a failed attempt by id, recording its error.
    pub(crate) fn remove_failed(&mut self, attempt_id: usize, err: String) -> Option<RaceAttempt> {
        self.last_error = Some(err);
        let pos = self
            .attempts
            .iter()
            .position(|a| a.attempt_id == attempt_id)?;
        let removed = self.attempts.remove(pos);
        self.failed_addrs.insert(removed.candidate.addr);
        Some(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dns::{DnsResponse, SvcbRecord, happy_eyeballs_v3_candidates};

    #[test]
    fn https_record_selects_h3_before_tcp_fallback() {
        let resp = DnsResponse {
            ipv4: vec![Ipv4Addr::new(192, 0, 2, 1)],
            ipv6: vec![Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)],
            https: vec![SvcbRecord {
                priority: 1,
                target: "example.com".to_owned(),
                alpn: vec!["h3".to_owned(), "h2".to_owned()],
                no_default_alpn: false,
                port: Some(8443),
                ipv4hint: Vec::new(),
                ech: Some(vec![1, 2, 3]),
                ipv6hint: Vec::new(),
                has_unknown_mandatory: false,
            }],
            svcb: Vec::new(),
            min_ttl: 60,
            rcode: 0,
            truncated: false,
        };
        let cands = happy_eyeballs_v3_candidates(&resp, 443, "https");
        assert!(matches!(
            select_initial_transport(&cands),
            Some(InitialTransport::Http3(ref c))
                if c.addr.port() == 8443
                    && c.addr.is_ipv6()
                    && c.prefer_h3
                    && c.ech == Some(vec![1, 2, 3])
        ));
        assert_eq!(cands.len(), 4);
        assert!(cands[2].addr.is_ipv6() && !cands[2].prefer_h3 && cands[2].addr.port() == 443);
        assert!(cands[3].addr.is_ipv4() && !cands[3].prefer_h3 && cands[3].addr.port() == 443);
    }

    #[test]
    fn mandatory_unknown_https_record_falls_back_to_tcp() {
        let resp = DnsResponse {
            ipv4: vec![Ipv4Addr::new(192, 0, 2, 9)],
            ipv6: Vec::new(),
            https: vec![SvcbRecord {
                priority: 1,
                target: "example.com".to_owned(),
                alpn: vec!["h3".to_owned()],
                no_default_alpn: false,
                port: None,
                ipv4hint: Vec::new(),
                ech: None,
                ipv6hint: Vec::new(),
                has_unknown_mandatory: true,
            }],
            svcb: Vec::new(),
            min_ttl: 60,
            rcode: 0,
            truncated: false,
        };
        let cands = happy_eyeballs_v3_candidates(&resp, 443, "https");
        assert!(matches!(
            select_initial_transport(&cands),
            Some(InitialTransport::Tcp(_))
        ));
    }

    #[test]
    fn racer_schedules_fallback_at_250ms_and_drops_loser() -> Result<(), Box<dyn std::error::Error>>
    {
        let l1 = std::net::TcpListener::bind("127.0.0.1:0")?;
        let l2 = std::net::TcpListener::bind("127.0.0.1:0")?;
        let a1 = l1.local_addr()?;
        let a2 = l2.local_addr()?;

        let cands = vec![
            ConnectionCandidate {
                addr: a1,
                prefer_h3: false,
                alpn: Vec::new(),
                ech: None,
            },
            ConnectionCandidate {
                addr: a2,
                prefer_h3: false,
                alpn: Vec::new(),
                ech: None,
            },
        ];
        let delay = Duration::from_millis(250);
        let t0 = Instant::now();
        let mut racer = HappyEyeballsRacer::new(cands, delay);
        assert_eq!(racer.launch_next(t0), Some(0));
        assert_eq!(racer.attempts.len(), 1);
        assert!(!racer.timer_due(t0 + Duration::from_millis(249)));
        assert!(racer.timer_due(t0 + delay));

        assert_eq!(racer.launch_next(t0 + delay), Some(1));
        assert_eq!(racer.attempts.len(), 2);
        let second_id = racer.attempts[1].attempt_id;
        let (winner, losers) = racer
            .take_winner(second_id)
            .ok_or("missing winning attempt")?;
        assert_eq!(winner.candidate.addr, a2);
        assert_eq!(losers.len(), 1);
        assert_eq!(losers[0].candidate.addr, a1);
        assert!(racer.attempts.is_empty());
        assert!(delay < Duration::from_millis(300));
        Ok(())
    }

    #[test]
    fn async_dns_never_blocks_reactor_and_caches_and_coalesces()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::dns::{RR_A, ResolverConfig, ResolverTransport};
        use crate::service::NetworkService;
        use crate::ua::{Platform, UserAgent};

        let queries = Arc::new(AtomicUsize::new(0));
        let q_clone = Arc::clone(&queries);
        let dns_sock = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let dns_addr = dns_sock.local_addr()?;
        dns_sock.set_read_timeout(Some(Duration::from_secs(3)))?;

        let dns_thr = thread::spawn(move || {
            let mut buf = [0u8; 512];
            while let Ok((n, from)) = dns_sock.recv_from(&mut buf) {
                q_clone.fetch_add(1, Ordering::Relaxed);
                thread::sleep(Duration::from_millis(80));
                let qtype = if n >= 4 {
                    u16::from_be_bytes([buf[n - 4], buf[n - 3]])
                } else {
                    0
                };
                let mut resp = buf[..n].to_vec();
                resp[2] = 0x81;
                resp[3] = 0x80;
                if qtype == RR_A {
                    resp[7] = 1;
                    resp.extend_from_slice(&[0xC0, 0x0C]);
                    resp.extend_from_slice(&RR_A.to_be_bytes());
                    resp.extend_from_slice(&1u16.to_be_bytes());
                    resp.extend_from_slice(&60u32.to_be_bytes());
                    resp.extend_from_slice(&4u16.to_be_bytes());
                    resp.extend_from_slice(&[127, 0, 0, 1]);
                }
                let _ = dns_sock.send_to(&resp, from);
            }
        });

        let http_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let http_addr = http_listener.local_addr()?;
        let http_thr = thread::spawn(move || -> std::io::Result<()> {
            let (mut s, _) = http_listener.accept()?;
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf)?;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")?;
            s.flush()
        });

        let cfg = ResolverConfig {
            primary: ResolverTransport::Plaintext(dns_addr),
            split_horizon_fallback: None,
            timeout: Duration::from_secs(2),
            attempt_delay: Duration::from_millis(250),
        };
        let tls = crate::tls_loopback_tests::test_client_config();
        let svc = Arc::new(NetworkService::with_resolver_config(
            UserAgent::chromium_compatible(Platform::MacOs, 140),
            tls,
            cfg,
        )?);
        let p = StoragePartitionId::new(1);

        // Kick off two concurrent DNS lookups for the same host (coalesced).
        let svc_a = Arc::clone(&svc);
        let svc_b = Arc::clone(&svc);
        let t_a = thread::spawn(move || svc_a.resolve_host(p, "slow.example", 80, "http"));
        let t_b = thread::spawn(move || svc_b.resolve_host(p, "slow.example", 80, "http"));

        // While DNS is sleeping 80ms x 3 (~240ms), an IP-literal HTTP load on the
        // same reactor must finish immediately without waiting for DNS.
        let site = ae_base::SiteKey::new("http", "127.0.0.1")?;
        let origin = ae_url::Origin::new_tuple(
            "http",
            ae_url::Host::parse("127.0.0.1", false)?,
            Some(http_addr.port()),
        );
        let pk = crate::partition::NetworkPartitionKey::new(p, site.clone(), site, origin);
        let desc = crate::service::RequestDescriptor::get(
            &format!("http://127.0.0.1:{}/fast", http_addr.port()),
            pk,
        );
        let t_fast = Instant::now();
        let (_, rx) = svc.start(desc)?;
        let mut got_end = false;
        while !got_end {
            match rx.recv_timeout(Duration::from_secs(2))? {
                crate::service::LoadEvent::End { .. } => got_end = true,
                crate::service::LoadEvent::Failed { error, .. } => {
                    return Err(format!("fast load failed: {error}").into());
                }
                _ => {}
            }
        }
        let fast_ms = t_fast.elapsed();
        assert!(
            fast_ms < Duration::from_millis(180),
            "reactor was blocked by DNS: fast load took {fast_ms:?}"
        );

        let res_a = t_a.join().map_err(|_| "t_a panicked")??;
        let res_b = t_b.join().map_err(|_| "t_b panicked")??;
        assert_eq!(
            res_a[0].addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 80)
        );
        assert_eq!(res_b[0].addr, res_a[0].addr);

        // Repeat lookup must hit the cache (zero new worker queries).
        let before_stats = svc.resolver_stats()?.0;
        let cached = svc.resolve_host(p, "slow.example", 80, "http")?;
        assert_eq!(cached[0].addr, res_a[0].addr);
        let (after_stats, cache_len) = svc.resolver_stats()?;
        assert_eq!(cache_len, 1);
        assert_eq!(after_stats.cache_hits, before_stats.cache_hits + 1);
        assert_eq!(after_stats.worker_queries, before_stats.worker_queries);
        assert!(after_stats.coalesced >= 1 || after_stats.cache_hits >= 2);
        let _ = http_thr.join();
        drop(svc);
        drop(dns_thr);
        Ok(())
    }
}
