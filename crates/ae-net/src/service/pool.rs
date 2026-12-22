//! Partitioned HTTP/2 connection pool with RFC 9113 §9.1.1 origin coalescing,
//! RFC 9113 §6.8/§8.7 retry eligibility, PING liveness tracking, and RFC 9218
//! priority-ordered waiter scheduling.
//!
//! Spec: RFC 9113 §5.1.1, §6.5.2, §6.7, §6.8, §8.7, §9.1.1, §9.1.2; RFC 6125
//! §6.4.3; RFC 9218 §4–§7.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ae_base::phase_trace::PhaseClock;
use mio::net::TcpStream;
use rustls::ClientConnection;

use crate::h2::H2Connection;
use crate::partition::NetworkPartitionKey;

use super::resolver::HappyEyeballsRacer;
use super::{LoadId, RequestPriority};

/// Pool sizing, liveness, and retry limits for [`super::NetworkService`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolLimits {
    /// Maximum concurrent TCP/TLS connections for one `(PoolKey, host)` pair.
    pub max_connections_per_host: usize,
    /// Maximum total pooled connections across all partitions and origins.
    pub max_total_connections: usize,
    /// Client-side cap on simultaneous active HTTP/2 streams per connection.
    /// Effective cap is `min(max_streams_per_connection, peer SETTINGS_MAX_CONCURRENT_STREAMS)`.
    pub max_streams_per_connection: usize,
    /// Idle interval before sending a keep-alive `PING` frame on an established H2 connection.
    pub idle_ping_interval: Duration,
    /// Maximum time to wait for a matching `PING` ACK before treating the connection as dead.
    pub ping_timeout: Duration,
    /// Idle lifetime after which an unused H2 connection is closed and evicted.
    pub max_idle_lifetime: Duration,
    /// Maximum automatic retries per load for unprocessed rejections (`GOAWAY`,
    /// `REFUSED_STREAM`, `421 Misdirected Request`, or idempotent stale reuse).
    pub max_stream_retries: u8,
}

impl Default for PoolLimits {
    fn default() -> Self {
        Self {
            max_connections_per_host: 6,
            max_total_connections: 256,
            max_streams_per_connection: 128,
            idle_ping_interval: Duration::from_secs(30),
            ping_timeout: Duration::from_secs(10),
            max_idle_lifetime: Duration::from_secs(90),
            max_stream_retries: 2,
        }
    }
}

/// Snapshot of pool counters exposed by [`super::NetworkService::pool_stats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Number of TLS/H2 connection attempts initiated.
    pub tcp_tls_handshakes: u64,
    /// Number of connections that negotiated ALPN `h2`.
    pub h2_connections_established: u64,
    /// Number of established H2 connections currently carrying streams or waiters.
    pub h2_active_connections: usize,
    /// Number of established H2 connections currently idle.
    pub h2_idle_connections: usize,
    /// Total H2 streams opened.
    pub streams_opened: u64,
    /// H2 streams opened on an already-established connection (stream #2+).
    pub streams_reused: u64,
    /// H2 streams coalesced onto a connection opened for a different authority host.
    pub streams_coalesced: u64,
    /// Streams automatically retried after `GOAWAY(stream_id > last_stream_id)`.
    pub streams_retried_goaway: u64,
    /// Streams automatically retried after `RST_STREAM(REFUSED_STREAM)`.
    pub streams_retried_refused: u64,
    /// Coalesced streams retried uncoalesced after `421 Misdirected Request`.
    pub streams_retried_misdirected: u64,
    /// Idempotent streams retried after a reused connection closed before `HEAD`.
    pub streams_retried_stale: u64,
    /// Liveness `PING` probes transmitted.
    pub liveness_pings_sent: u64,
    /// Connections closed after a liveness `PING` timed out.
    pub liveness_timeouts: u64,
    /// Idle connections closed for LRU cap or idle lifetime.
    pub connections_evicted: u64,
}

/// Opaque handle identifying one pooled connection slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ConnId(u64);

impl ConnId {
    pub(crate) const UNASSIGNED: Self = Self(0);
}

/// Isolation key for pooling and RFC 9113 §9.1.1 coalescing.
///
/// Connections never cross storage partitions, top-level sites, frame sites,
/// requesting origins, schemes, ports, credentials modes, proxies, or TLS
/// configuration instances (`Arc::ptr_eq` checked separately to avoid raw
/// pointer casts).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PoolKey {
    pub partition: NetworkPartitionKey,
    pub scheme: String,
    pub port: u16,
    pub include_credentials: bool,
    pub proxy: Option<String>,
}

impl PoolKey {
    pub(crate) fn new(
        partition: NetworkPartitionKey,
        scheme: &str,
        port: u16,
        include_credentials: bool,
        proxy: Option<String>,
    ) -> Self {
        Self {
            partition,
            scheme: scheme.to_ascii_lowercase(),
            port,
            include_credentials,
            proxy,
        }
    }
}

/// Reason a stream is retried automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetryKind {
    GoAway,
    RefusedStream,
    Misdirected,
    StaleReuse,
}

/// Active socket state owned by one [`PooledConn`].
pub(crate) enum PooledConnState {
    Racing(HappyEyeballsRacer),
    TlsHandshake {
        tcp: TcpStream,
        tls: Box<ClientConnection>,
    },
    Http2(Box<PooledH2>),
    Empty,
}

/// Established HTTP/2 connection state.
pub(crate) struct PooledH2 {
    pub tcp: TcpStream,
    pub tls: Box<ClientConnection>,
    pub h2: H2Connection,
    pub peer_addr: SocketAddr,
    pub cert_der: Vec<u8>,
    pub conn_out: Vec<u8>,
    pub out_off: usize,
    pub streams: HashMap<u32, LoadId>,
    pub goaway: bool,
    pub ever_completed_stream: bool,
    pub streams_opened: u64,
    pub last_activity: Instant,
    pub pending_ping: Option<([u8; 8], Instant)>,
    pub next_ping_at: Instant,
}

/// One pooled TLS/H2 connection entry managed by [`H2Pool`].
pub(crate) struct PooledConn {
    pub id: ConnId,
    pub key: PoolKey,
    pub primary_host: String,
    pub target_ips: Vec<IpAddr>,
    pub tls_config: Arc<rustls::ClientConfig>,
    pub disallowed_hosts: HashSet<String>,
    pub waiters: VecDeque<LoadId>,
    pub registered: bool,
    pub state: PooledConnState,
    /// Connection phases, charged to the request that opened the connection.
    pub trace: Option<PhaseClock>,
}

impl PooledConn {
    pub(crate) fn tcp_mut(&mut self) -> Option<&mut TcpStream> {
        match &mut self.state {
            PooledConnState::TlsHandshake { tcp, .. } => Some(tcp),
            PooledConnState::Http2(h2) => Some(&mut h2.tcp),
            PooledConnState::Racing(_) | PooledConnState::Empty => None,
        }
    }

    pub(crate) fn is_draining(&self) -> bool {
        match &self.state {
            PooledConnState::Http2(h2) => h2.goaway || h2.h2.goaway_last_stream_id().is_some(),
            _ => false,
        }
    }

    pub(crate) fn is_idle_h2(&self) -> bool {
        match &self.state {
            PooledConnState::Http2(h2) => {
                h2.streams.is_empty() && self.waiters.is_empty() && h2.conn_out.is_empty()
            }
            _ => false,
        }
    }

    pub(crate) fn active_stream_count(&self) -> usize {
        match &self.state {
            PooledConnState::Http2(h2) => h2.streams.len(),
            _ => 0,
        }
    }

    pub(crate) fn can_coalesce_host(
        &self,
        host: &str,
        resolved_addrs: &[SocketAddr],
        disallow_coalescing: bool,
    ) -> bool {
        if self.primary_host == host {
            return true;
        }
        if disallow_coalescing || self.disallowed_hosts.contains(host) {
            return false;
        }
        let PooledConnState::Http2(h2) = &self.state else {
            return false;
        };
        let peer_ip = h2.peer_addr.ip();
        resolved_addrs.iter().any(|addr| addr.ip() == peer_ip)
            && cert_matches_host(&h2.cert_der, host)
    }

    pub(crate) fn matches_pending_host(
        &self,
        host: &str,
        resolved_addrs: &[SocketAddr],
        disallow_coalescing: bool,
    ) -> bool {
        if self.primary_host == host {
            return true;
        }
        if disallow_coalescing || self.disallowed_hosts.contains(host) {
            return false;
        }
        resolved_addrs
            .iter()
            .any(|addr| self.target_ips.contains(&addr.ip()))
    }
}

/// Manages all TLS/HTTP/2 pooled connections inside the reactor thread.
pub(crate) struct H2Pool {
    pub limits: PoolLimits,
    pub stats: PoolStats,
    pub slots: Vec<Option<PooledConn>>,
    pub by_id: HashMap<ConnId, usize>,
    next_conn_id: u64,
    next_ping_seq: u64,
    next_fifo_seq: u64,
}

impl H2Pool {
    pub(crate) fn new(limits: PoolLimits) -> Self {
        Self {
            limits,
            stats: PoolStats::default(),
            slots: Vec::new(),
            by_id: HashMap::new(),
            next_conn_id: 1,
            next_ping_seq: 1,
            next_fifo_seq: 1,
        }
    }

    pub(crate) fn next_fifo_seq(&mut self) -> u64 {
        let seq = self.next_fifo_seq;
        self.next_fifo_seq = self.next_fifo_seq.saturating_add(1);
        seq
    }

    pub(crate) fn next_ping_opaque(&mut self) -> [u8; 8] {
        let seq = self.next_ping_seq;
        self.next_ping_seq = self.next_ping_seq.saturating_add(1);
        seq.to_be_bytes()
    }

    pub(crate) fn alloc_conn(
        &mut self,
        key: PoolKey,
        primary_host: String,
        target_ips: Vec<IpAddr>,
        tls_config: Arc<rustls::ClientConfig>,
        state: PooledConnState,
        trace: Option<PhaseClock>,
    ) -> (usize, ConnId) {
        let id = ConnId(self.next_conn_id);
        self.next_conn_id = self.next_conn_id.saturating_add(1);
        let conn = PooledConn {
            id,
            key,
            primary_host,
            target_ips,
            tls_config,
            disallowed_hosts: HashSet::new(),
            waiters: VecDeque::new(),
            registered: false,
            state,
            trace,
        };
        let idx = if let Some(free) = self.slots.iter().position(Option::is_none) {
            self.slots[free] = Some(conn);
            free
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(conn));
            idx
        };
        self.by_id.insert(id, idx);
        self.stats.tcp_tls_handshakes = self.stats.tcp_tls_handshakes.saturating_add(1);
        (idx, id)
    }

    pub(crate) fn remove_conn(&mut self, conn_idx: usize) -> Option<PooledConn> {
        let conn = self.slots.get_mut(conn_idx)?.take()?;
        self.by_id.remove(&conn.id);
        Some(conn)
    }

    pub(crate) fn get_mut(&mut self, id: ConnId) -> Option<&mut PooledConn> {
        let &idx = self.by_id.get(&id)?;
        self.slots.get_mut(idx)?.as_mut()
    }

    pub(crate) fn count_for_host(&self, key: &PoolKey, host: &str) -> usize {
        self.slots
            .iter()
            .filter_map(Option::as_ref)
            .filter(|c| c.key == *key && c.primary_host == host)
            .count()
    }

    pub(crate) fn find_established_match(
        &self,
        key: &PoolKey,
        host: &str,
        resolved_addrs: &[SocketAddr],
        tls_config: &Arc<rustls::ClientConfig>,
        disallow_coalescing: bool,
    ) -> Option<(ConnId, bool)> {
        let mut exact_best: Option<(ConnId, usize)> = None;
        let mut coalesced_best: Option<(ConnId, usize)> = None;
        for conn in self.slots.iter().filter_map(Option::as_ref) {
            if conn.key != *key
                || !Arc::ptr_eq(&conn.tls_config, tls_config)
                || conn.is_draining()
                || !matches!(conn.state, PooledConnState::Http2(_))
            {
                continue;
            }
            if conn.primary_host == host {
                let load = conn.active_stream_count() + conn.waiters.len();
                if exact_best.is_none_or(|(_, best)| load < best) {
                    exact_best = Some((conn.id, load));
                }
            } else if conn.can_coalesce_host(host, resolved_addrs, disallow_coalescing) {
                let load = conn.active_stream_count() + conn.waiters.len();
                if coalesced_best.is_none_or(|(_, best)| load < best) {
                    coalesced_best = Some((conn.id, load));
                }
            }
        }
        if let Some((id, _)) = exact_best {
            return Some((id, false));
        }
        coalesced_best.map(|(id, _)| (id, true))
    }

    pub(crate) fn find_pending_match(
        &self,
        key: &PoolKey,
        host: &str,
        resolved_addrs: &[SocketAddr],
        tls_config: &Arc<rustls::ClientConfig>,
        disallow_coalescing: bool,
    ) -> Option<ConnId> {
        let mut exact = None;
        let mut ip_match = None;
        for conn in self.slots.iter().filter_map(Option::as_ref) {
            if conn.key != *key
                || !Arc::ptr_eq(&conn.tls_config, tls_config)
                || !matches!(
                    conn.state,
                    PooledConnState::Racing(_) | PooledConnState::TlsHandshake { .. }
                )
            {
                continue;
            }
            if conn.primary_host == host {
                exact = Some(conn.id);
                break;
            }
            if ip_match.is_none()
                && conn.matches_pending_host(host, resolved_addrs, disallow_coalescing)
            {
                ip_match = Some(conn.id);
            }
        }
        exact.or(ip_match)
    }

    /// Picks the LRU idle H2 connection index to evict when total capacity is reached.
    pub(crate) fn find_lru_idle_to_evict(&self) -> Option<usize> {
        if self.by_id.len() < self.limits.max_total_connections {
            return None;
        }
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let conn = slot.as_ref()?;
                let PooledConnState::Http2(h2) = &conn.state else {
                    return None;
                };
                conn.is_idle_h2().then_some((idx, h2.last_activity))
            })
            .min_by_key(|&(_, last)| last)
            .map(|(idx, _)| idx)
    }

    /// Earliest instant when any established H2 connection needs a liveness PING,
    /// PING timeout check, or idle-lifetime sweep.
    pub(crate) fn next_liveness_deadline(&self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |inst: Instant| {
            earliest = Some(earliest.map_or(inst, |prev| prev.min(inst)));
        };
        for conn in self.slots.iter().filter_map(Option::as_ref) {
            match &conn.state {
                PooledConnState::Racing(racer) => {
                    if let Some(at) = racer.next_attempt_at {
                        consider(at);
                    }
                }
                PooledConnState::Http2(h2) => {
                    if let Some((_, sent_at)) = h2.pending_ping {
                        consider(sent_at + self.limits.ping_timeout);
                    } else {
                        consider(h2.next_ping_at);
                    }
                    if conn.is_idle_h2() {
                        consider(h2.last_activity + self.limits.max_idle_lifetime);
                    }
                }
                PooledConnState::TlsHandshake { .. } | PooledConnState::Empty => {}
            }
        }
        earliest
    }

    pub(crate) fn snapshot_stats(&self) -> PoolStats {
        let mut stats = self.stats;
        let mut active = 0usize;
        let mut idle = 0usize;
        for conn in self.slots.iter().filter_map(Option::as_ref) {
            if let PooledConnState::Http2(h2) = &conn.state {
                if h2.streams.is_empty() && conn.waiters.is_empty() {
                    idle += 1;
                } else {
                    active += 1;
                }
            }
        }
        stats.h2_active_connections = active;
        stats.h2_idle_connections = idle;
        stats
    }

    pub(crate) fn record_retry(&mut self, kind: RetryKind) {
        match kind {
            RetryKind::GoAway => {
                self.stats.streams_retried_goaway =
                    self.stats.streams_retried_goaway.saturating_add(1);
            }
            RetryKind::RefusedStream => {
                self.stats.streams_retried_refused =
                    self.stats.streams_retried_refused.saturating_add(1);
            }
            RetryKind::Misdirected => {
                self.stats.streams_retried_misdirected =
                    self.stats.streams_retried_misdirected.saturating_add(1);
            }
            RetryKind::StaleReuse => {
                self.stats.streams_retried_stale =
                    self.stats.streams_retried_stale.saturating_add(1);
            }
        }
    }
}

/// Returns whether `method` is safe to retry once on a stale reused connection
/// that closed before returning any response headers.
#[must_use]
pub(crate) fn is_idempotent_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE")
}

/// Selects the waiter index with lowest RFC 9218 `(urgency, fifo_seq)`.
pub(crate) fn pick_best_waiter(
    waiters: &VecDeque<LoadId>,
    mut key_fn: impl FnMut(LoadId) -> Option<(RequestPriority, u64)>,
) -> Option<(usize, LoadId)> {
    let mut best: Option<(usize, LoadId, u8, u64)> = None;
    for (idx, &id) in waiters.iter().enumerate() {
        let Some((prio, seq)) = key_fn(id) else {
            continue;
        };
        let replace = match best {
            None => true,
            Some((_, _, best_u, best_seq)) => (prio.urgency, seq) < (best_u, best_seq),
        };
        if replace {
            best = Some((idx, id, prio.urgency, seq));
        }
    }
    best.map(|(idx, id, _, _)| (idx, id))
}

/// Verifies whether the leaf X.509 certificate DER's Subject Alternative Name
/// (`2.5.29.17`) covers `host` for RFC 9113 §9.1.1 connection coalescing.
///
/// Fails closed (`false`) on any malformed DER, missing SAN extension, or
/// non-matching DNS/IP entry.
#[must_use]
pub(crate) fn cert_matches_host(cert_der: &[u8], host: &str) -> bool {
    if cert_der.is_empty() || host.is_empty() {
        return false;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let host_ip = bare.parse::<IpAddr>().ok();
    let Some(san_bytes) = extract_san_extension(cert_der) else {
        return false;
    };
    let mut outer = DerReader::new(san_bytes);
    let Some((0x30, names_bytes)) = outer.read_tlv() else {
        return false;
    };
    if !outer.is_empty() {
        return false;
    }
    let mut names = DerReader::new(names_bytes);
    while let Some((tag, val)) = names.read_tlv() {
        match tag {
            // dNSName [2] IMPLICIT IA5String
            0x82 => {
                if host_ip.is_none()
                    && val.is_ascii()
                    && let Ok(pattern) = std::str::from_utf8(val)
                    && dns_name_matches(pattern, bare)
                {
                    return true;
                }
            }
            // iPAddress [7] IMPLICIT OCTET STRING
            0x87 => {
                if let Some(ip) = host_ip
                    && ip_san_matches(val, ip)
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn ip_san_matches(san_bytes: &[u8], ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => san_bytes == v4.octets(),
        IpAddr::V6(v6) => san_bytes == v6.octets(),
    }
}

/// RFC 6125 §6.4.3 DNS-ID matching with strict single-leftmost-label wildcards.
fn dns_name_matches(pattern: &str, host: &str) -> bool {
    if pattern.is_empty() || host.is_empty() || host.contains('*') {
        return false;
    }
    if pattern.eq_ignore_ascii_case(host) {
        return true;
    }
    let Some(suffix) = pattern.strip_prefix("*.") else {
        return false;
    };
    // Reject single-label wildcards (`*.com`, `*.*`, empty suffix).
    if suffix.is_empty() || !suffix.contains('.') || suffix.contains('*') {
        return false;
    }
    let dot_suffix_len = suffix.len() + 1;
    if host.len() <= dot_suffix_len {
        return false;
    }
    let split = host.len() - dot_suffix_len;
    let (prefix, tail) = host.split_at(split);
    // Prefix must be exactly one non-empty label.
    !prefix.is_empty()
        && !prefix.contains('.')
        && tail.starts_with('.')
        && tail[1..].eq_ignore_ascii_case(suffix)
}

/// OID `2.5.29.17` (`id-ce-subjectAltName`).
const OID_SUBJECT_ALT_NAME: [u8; 3] = [0x55, 0x1D, 0x11];

fn extract_san_extension(cert_der: &[u8]) -> Option<&[u8]> {
    let mut cert = DerReader::new(cert_der);
    let (0x30, cert_body) = cert.read_tlv()? else {
        return None;
    };
    let mut cert_fields = DerReader::new(cert_body);
    let (0x30, tbs_body) = cert_fields.read_tlv()? else {
        return None;
    };
    let mut tbs = DerReader::new(tbs_body);
    let (first_tag, _) = tbs.read_tlv()?;
    if first_tag == 0xA0 {
        // Explicit [0] version present; consume serialNumber next.
        let _ = tbs.read_tlv()?;
    }
    // signature, issuer, validity, subject, subjectPublicKeyInfo
    for _ in 0..5 {
        let _ = tbs.read_tlv()?;
    }
    while let Some((tag, val)) = tbs.read_tlv() {
        if tag == 0xA3 {
            let mut ext_wrap = DerReader::new(val);
            let (0x30, exts_body) = ext_wrap.read_tlv()? else {
                return None;
            };
            let mut exts = DerReader::new(exts_body);
            while let Some((ext_tag, ext_body)) = exts.read_tlv() {
                if ext_tag != 0x30 {
                    return None;
                }
                let mut ext = DerReader::new(ext_body);
                let (0x06, oid) = ext.read_tlv()? else {
                    return None;
                };
                if oid != OID_SUBJECT_ALT_NAME {
                    continue;
                }
                let (mut val_tag, mut extn_val) = ext.read_tlv()?;
                if val_tag == 0x01 {
                    // Optional `critical` boolean.
                    let (t, v) = ext.read_tlv()?;
                    val_tag = t;
                    extn_val = v;
                }
                return (val_tag == 0x04).then_some(extn_val);
            }
            return None;
        }
        // Only optional issuerUniqueID ([1]) and subjectUniqueID ([2]) precede [3].
        if !matches!(tag, 0x81 | 0x82) {
            return None;
        }
    }
    None
}

struct DerReader<'a> {
    bytes: &'a [u8],
}

impl<'a> DerReader<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn read_tlv(&mut self) -> Option<(u8, &'a [u8])> {
        let &tag = self.bytes.first()?;
        let &len_byte = self.bytes.get(1)?;
        let (header_len, value_len) = if len_byte < 0x80 {
            (2usize, usize::from(len_byte))
        } else {
            let count = usize::from(len_byte & 0x7F);
            if count == 0 || count > 4 {
                return None;
            }
            let len_slice = self.bytes.get(2..2 + count)?;
            let mut value_len = 0usize;
            for &b in len_slice {
                value_len = value_len.checked_shl(8)?.checked_add(usize::from(b))?;
            }
            (2 + count, value_len)
        };
        let end = header_len.checked_add(value_len)?;
        let value = self.bytes.get(header_len..end)?;
        self.bytes = self.bytes.get(end..)?;
        Some((tag, value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_tls_fixture::{TEST_CERT_PEM, pem_block_bytes};

    #[test]
    fn cert_san_matches_localhost_fixture_and_rejects_mismatches() {
        let der = pem_block_bytes(TEST_CERT_PEM);
        assert!(cert_matches_host(&der, "localhost"));
        assert!(cert_matches_host(&der, "LOCALHOST"));
        assert!(cert_matches_host(&der, "localhost.local"));
        assert!(cert_matches_host(&der, "127.0.0.1"));
        assert!(!cert_matches_host(&der, "sub.localhost"));
        assert!(!cert_matches_host(&der, "evil.test"));
        assert!(!cert_matches_host(&der, "::1"));
        assert!(!cert_matches_host(&der[..10], "localhost"));
        assert!(!cert_matches_host(&[], "localhost"));
    }

    #[test]
    fn dns_wildcard_matching_enforces_rfc6125_rules() {
        assert!(dns_name_matches("*.example.com", "api.example.com"));
        assert!(dns_name_matches("*.EXAMPLE.COM", "Assets.Example.Com"));
        assert!(!dns_name_matches("*.example.com", "example.com"));
        assert!(!dns_name_matches("*.example.com", "a.b.example.com"));
        assert!(!dns_name_matches("*.com", "example.com"));
        assert!(!dns_name_matches("*.example.com", "*.example.com"));
        assert!(!dns_name_matches("a.*.example.com", "a.b.example.com"));
    }

    #[test]
    fn priority_waiter_picker_orders_by_urgency_then_fifo() {
        let mut waiters = VecDeque::new();
        waiters.push_back(LoadId(1));
        waiters.push_back(LoadId(2));
        waiters.push_back(LoadId(3));
        let meta = HashMap::from([
            (LoadId(1), (RequestPriority::new(5, false), 1)),
            (LoadId(2), (RequestPriority::new(1, true), 3)),
            (LoadId(3), (RequestPriority::new(1, false), 2)),
        ]);
        let picked = pick_best_waiter(&waiters, |id| meta.get(&id).copied());
        assert_eq!(picked, Some((2, LoadId(3))));
    }

    #[test]
    fn pool_key_separates_scheme_port_credentials_and_proxy() {
        let site = ae_base::SiteKey::new("https", "example.com").ok();
        let host = ae_url::Host::parse("example.com", false).ok();
        assert!(site.is_some() && host.is_some());
        if let (Some(site), Some(host)) = (site, host) {
            let partition = NetworkPartitionKey::new(
                ae_base::StoragePartitionId::new(1),
                site.clone(),
                site,
                ae_url::Origin::new_tuple("https", host, None),
            );
            let base = PoolKey::new(partition.clone(), "https", 443, true, None);
            let uncred = PoolKey::new(partition.clone(), "https", 443, false, None);
            let alt_port = PoolKey::new(partition.clone(), "https", 8443, true, None);
            let proxied = PoolKey::new(
                partition,
                "https",
                443,
                true,
                Some("http://proxy:8080".to_owned()),
            );
            assert_ne!(base, uncred);
            assert_ne!(base, alt_port);
            assert_ne!(base, proxied);
        }
    }
}
