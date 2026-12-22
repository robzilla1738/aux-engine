//! Partition-isolated TLS client session & KX-hint store with disk persistence.
//!
//! Live TLS 1.3 tickets and TLS 1.2 sessions are cached in-memory inside a
//! bounded store scoped strictly to a `(StoragePartitionId, TopLevelSite)`
//! partition (preventing cross-site session-ticket supercookie tracking;
//! `SPEC.md` §6).
//!
//! Note on disk persistence: `rustls 0.23.48` keeps the raw PSK `secret` and
//! ticket bytes inside `Tls13ClientSessionValue` / `Tls12ClientSessionValue`
//! private, so this store honestly persists negotiated `NamedGroup` KX hints
//! (`AETLSTCK` v1 file with SHA-256 checksum, atomic `0o600` write, and bounded
//! LRU) across restarts to avoid extra HelloRetryRequest round trips without
//! fabricating PSK ticket serialization.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex};

use rustls::NamedGroup;
use rustls::client::{
    ClientSessionStore, Resumption, Tls12ClientSessionValue, Tls13ClientSessionValue,
};
use rustls::pki_types::ServerName;

use super::der::sha256_bytes;

const TICKET_STORE_MAGIC: &[u8; 8] = b"AETLSTCK";
const TICKET_STORE_VERSION: u8 = 1;
const DEFAULT_MAX_HOSTS: usize = 256;
const DEFAULT_MAX_TLS13_TICKETS_PER_HOST: usize = 4;

/// Errors persisting or loading [`PartitionedClientSessionStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStoreError {
    Codec(String),
    Io(String),
}

impl core::fmt::Display for SessionStoreError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Codec(msg) => write!(f, "TLS session store codec error: {msg}"),
            Self::Io(msg) => write!(f, "TLS session store I/O error: {msg}"),
        }
    }
}

impl core::error::Error for SessionStoreError {}

#[derive(Debug, Default)]
struct StoreState {
    kx_hints: BTreeMap<String, NamedGroup>,
    tls12: BTreeMap<String, Tls12ClientSessionValue>,
    tls13: BTreeMap<String, VecDeque<Tls13ClientSessionValue>>,
    lru: VecDeque<String>,
    tls13_stored_total: u64,
    tls13_taken_total: u64,
}

impl StoreState {
    fn touch(&mut self, key: &str, max_hosts: usize) {
        self.lru.retain(|existing| existing != key);
        self.lru.push_back(key.to_owned());
        while self.lru.len() > max_hosts {
            if let Some(evicted) = self.lru.pop_front() {
                self.kx_hints.remove(&evicted);
                self.tls12.remove(&evicted);
                self.tls13.remove(&evicted);
            }
        }
    }
}

/// Partition-isolated `rustls::client::ClientSessionStore` with disk-persisted KX hints.
#[derive(Debug, Clone)]
pub struct PartitionedClientSessionStore {
    partition_tag: String,
    max_hosts: usize,
    inner: Arc<Mutex<StoreState>>,
}

impl PartitionedClientSessionStore {
    /// Creates an isolated session store for `partition_tag`.
    #[must_use]
    pub fn new(partition_tag: impl Into<String>) -> Self {
        Self::with_capacity(partition_tag, DEFAULT_MAX_HOSTS)
    }

    /// Creates an isolated session store capped at `max_hosts` server names.
    #[must_use]
    pub fn with_capacity(partition_tag: impl Into<String>, max_hosts: usize) -> Self {
        Self {
            partition_tag: partition_tag.into(),
            max_hosts: max_hosts.max(1),
            inner: Arc::new(Mutex::new(StoreState::default())),
        }
    }

    /// Wraps this store as a `rustls::client::Resumption` policy.
    #[must_use]
    pub fn as_resumption(&self) -> Resumption {
        Resumption::store(Arc::new(self.clone()))
    }

    /// Number of TLS 1.3 tickets handed to this store.
    #[must_use]
    pub fn tls13_tickets_stored(&self) -> u64 {
        self.inner.lock().map_or(0, |s| s.tls13_stored_total)
    }

    /// Number of TLS 1.3 tickets consumed for resumption attempts.
    #[must_use]
    pub fn tls13_tickets_taken(&self) -> u64 {
        self.inner.lock().map_or(0, |s| s.tls13_taken_total)
    }

    /// Persists the partition tag and learned `NamedGroup` KX hints with SHA-256 integrity.
    #[must_use]
    pub fn encode_kx_hints(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(TICKET_STORE_MAGIC);
        out.push(TICKET_STORE_VERSION);
        let pbytes = self.partition_tag.as_bytes();
        out.extend_from_slice(&u16::try_from(pbytes.len()).unwrap_or(0).to_be_bytes());
        out.extend_from_slice(pbytes);
        let hints: Vec<(String, u16)> = self
            .inner
            .lock()
            .ok()
            .map(|state| {
                state
                    .kx_hints
                    .iter()
                    .map(|(k, g)| (k.clone(), u16::from(*g)))
                    .collect()
            })
            .unwrap_or_default();
        out.extend_from_slice(&u32::try_from(hints.len()).unwrap_or(0).to_be_bytes());
        for (host, group_id) in hints {
            let hb = host.as_bytes();
            out.extend_from_slice(&u16::try_from(hb.len()).unwrap_or(0).to_be_bytes());
            out.extend_from_slice(hb);
            out.extend_from_slice(&group_id.to_be_bytes());
        }
        let sum = sha256_bytes(&out);
        out.extend_from_slice(&sum);
        out
    }

    /// Decodes a persisted KX-hint store, rejecting partition mismatches and corrupt files.
    pub fn decode_kx_hints(
        expected_partition_tag: &str,
        bytes: &[u8],
    ) -> Result<Self, SessionStoreError> {
        if bytes.len() < TICKET_STORE_MAGIC.len() + 1 + 2 + 4 + 32 {
            return Err(SessionStoreError::Codec("truncated file".to_owned()));
        }
        let payload_len = bytes.len() - 32;
        let payload = &bytes[..payload_len];
        if sha256_bytes(payload) != bytes[payload_len..] {
            return Err(SessionStoreError::Codec("checksum mismatch".to_owned()));
        }
        if !payload.starts_with(TICKET_STORE_MAGIC) {
            return Err(SessionStoreError::Codec("bad magic".to_owned()));
        }
        let mut cur = &payload[TICKET_STORE_MAGIC.len()..];
        let version = cur[0];
        cur = &cur[1..];
        if version != TICKET_STORE_VERSION {
            return Err(SessionStoreError::Codec("unsupported version".to_owned()));
        }
        let plen = usize::from(read_u16(&mut cur)?);
        if cur.len() < plen + 4 {
            return Err(SessionStoreError::Codec("truncated partition".to_owned()));
        }
        let ptag = core::str::from_utf8(&cur[..plen])
            .map_err(|_| SessionStoreError::Codec("invalid partition utf-8".to_owned()))?;
        cur = &cur[plen..];
        if ptag != expected_partition_tag {
            return Err(SessionStoreError::Codec("partition mismatch".to_owned()));
        }
        let count = usize::try_from(read_u32(&mut cur)?).unwrap_or(usize::MAX);
        if count > DEFAULT_MAX_HOSTS {
            return Err(SessionStoreError::Codec("entry count limit".to_owned()));
        }
        let mut state = StoreState::default();
        for _ in 0..count {
            let hlen = usize::from(read_u16(&mut cur)?);
            if cur.len() < hlen + 2 {
                return Err(SessionStoreError::Codec("truncated host".to_owned()));
            }
            let host = core::str::from_utf8(&cur[..hlen])
                .map_err(|_| SessionStoreError::Codec("invalid host utf-8".to_owned()))?
                .to_owned();
            cur = &cur[hlen..];
            let group_id = read_u16(&mut cur)?;
            state
                .kx_hints
                .insert(host.clone(), NamedGroup::from(group_id));
            state.lru.push_back(host);
        }
        if !cur.is_empty() {
            return Err(SessionStoreError::Codec("trailing bytes".to_owned()));
        }
        Ok(Self {
            partition_tag: expected_partition_tag.to_owned(),
            max_hosts: DEFAULT_MAX_HOSTS,
            inner: Arc::new(Mutex::new(state)),
        })
    }

    /// Saves learned KX hints atomically to `path` (`0o600` on Unix).
    pub fn save_to_path(&self, path: &Path) -> Result<(), SessionStoreError> {
        let bytes = self.encode_kx_hints();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| SessionStoreError::Io(e.to_string()))?;
        }
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        let mut file = open_private_file(&tmp).map_err(|e| SessionStoreError::Io(e.to_string()))?;
        file.write_all(&bytes)
            .map_err(|e| SessionStoreError::Io(e.to_string()))?;
        file.sync_all()
            .map_err(|e| SessionStoreError::Io(e.to_string()))?;
        drop(file);
        fs::rename(&tmp, path).map_err(|e| SessionStoreError::Io(e.to_string()))
    }

    /// Loads persisted KX hints from `path`, returning an empty store when missing.
    pub fn load_from_path(
        expected_partition_tag: &str,
        path: &Path,
    ) -> Result<Self, SessionStoreError> {
        match fs::read(path) {
            Ok(bytes) => Self::decode_kx_hints(expected_partition_tag, &bytes),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                Ok(Self::new(expected_partition_tag))
            }
            Err(err) => Err(SessionStoreError::Io(err.to_string())),
        }
    }
}

impl ClientSessionStore for PartitionedClientSessionStore {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: NamedGroup) {
        let key = server_name_key(&server_name);
        if let Ok(mut state) = self.inner.lock() {
            state.kx_hints.insert(key.clone(), group);
            state.touch(&key, self.max_hosts);
        }
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<NamedGroup> {
        let key = server_name_key(server_name);
        self.inner
            .lock()
            .ok()
            .and_then(|state| state.kx_hints.get(&key).copied())
    }

    fn set_tls12_session(&self, server_name: ServerName<'static>, value: Tls12ClientSessionValue) {
        let key = server_name_key(&server_name);
        if let Ok(mut state) = self.inner.lock() {
            state.tls12.insert(key.clone(), value);
            state.touch(&key, self.max_hosts);
        }
    }

    fn tls12_session(&self, server_name: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        let key = server_name_key(server_name);
        self.inner
            .lock()
            .ok()
            .and_then(|state| state.tls12.get(&key).cloned())
    }

    fn remove_tls12_session(&self, server_name: &ServerName<'static>) {
        let key = server_name_key(server_name);
        if let Ok(mut state) = self.inner.lock() {
            state.tls12.remove(&key);
        }
    }

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: Tls13ClientSessionValue,
    ) {
        let key = server_name_key(&server_name);
        if let Ok(mut state) = self.inner.lock() {
            let queue = state.tls13.entry(key.clone()).or_default();
            if queue.len() >= DEFAULT_MAX_TLS13_TICKETS_PER_HOST {
                queue.pop_front();
            }
            queue.push_back(value);
            state.tls13_stored_total = state.tls13_stored_total.saturating_add(1);
            state.touch(&key, self.max_hosts);
        }
    }

    fn take_tls13_ticket(&self, server_name: &ServerName<'_>) -> Option<Tls13ClientSessionValue> {
        let key = server_name_key(server_name);
        let mut state = self.inner.lock().ok()?;
        let ticket = state.tls13.get_mut(&key)?.pop_back();
        if ticket.is_some() {
            state.tls13_taken_total = state.tls13_taken_total.saturating_add(1);
        }
        ticket
    }
}

fn server_name_key(server_name: &ServerName<'_>) -> String {
    match server_name {
        ServerName::DnsName(dns) => dns.as_ref().to_ascii_lowercase(),
        ServerName::IpAddress(ip) => format!("ip:{}", std::net::IpAddr::from(*ip)),
        _ => String::new(),
    }
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

fn read_u16(cur: &mut &[u8]) -> Result<u16, SessionStoreError> {
    if cur.len() < 2 {
        return Err(SessionStoreError::Codec("truncated u16".to_owned()));
    }
    let v = u16::from_be_bytes([cur[0], cur[1]]);
    *cur = &cur[2..];
    Ok(v)
}

fn read_u32(cur: &mut &[u8]) -> Result<u32, SessionStoreError> {
    if cur.len() < 4 {
        return Err(SessionStoreError::Codec("truncated u32".to_owned()));
    }
    let mut b = [0u8; 4];
    b.copy_from_slice(&cur[..4]);
    *cur = &cur[4..];
    Ok(u32::from_be_bytes(b))
}
