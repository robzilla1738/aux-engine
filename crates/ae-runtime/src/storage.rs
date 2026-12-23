//! Browsing-context ownership and broadcast semantics for Web Storage.
//!
//! Spec: WHATWG HTML §12.2 (Web storage) and Storage Standard §3.2 (storage
//! bottles). `ae-storage` owns transactional bytes and ordering. This module
//! owns the web-platform decisions that primitive deliberately does not make:
//! storage-key selection, session copying scope, opaque-origin policy, quota
//! attribution, and which browsing contexts receive a `storage` event.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ae_base::{SiteKey, StoragePartitionId};
use ae_dom::{EventInit, StorageEvent as DomStorageEvent, StorageEventInit};
use ae_js_vm::IdbHost;
use ae_storage::idb;
use ae_storage::{
    DEFAULT_BUCKET_NAME, Partition, StorageBucketKey, StorageError, StorageService, TxMode,
    WebStorageArea, WebStorageItem, WebStorageSet,
};
pub use ae_storage::{DEFAULT_STORAGE_QUOTA, StorageEstimate, WebStorageKind};
use ae_url::{Origin, Url, UrlError};

/// The default quota of one Web Storage bottle, in encoded bytes.
///
/// Spec: Storage Standard §3.2 recommends roughly five mebibytes per storage
/// bottle. The encoded-byte measurement is deliberately conservative because
/// record keys and ordering metadata count toward the implementation quota.
pub const WEB_STORAGE_BOTTLE_QUOTA: u64 = 5 * 1024 * 1024;

/// Identifier of one top-level traversable session-storage shed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TraversableId(u64);

impl TraversableId {
    /// Creates an identifier from embedder-controlled storage.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw numeric identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identifier of one browsing context known to the runtime storage service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WebStorageContextId(u64);

impl WebStorageContextId {
    /// Creates an identifier from a raw value.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw numeric identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// A `storage` event whose `storageArea` is the receiving context's object.
pub type WebStorageEvent = DomStorageEvent<WebStorage>;

/// Shared user-agent Web Storage service for one storage partition.
///
/// Cloning this value clones a handle to the same central storage shed. The
/// implementation is deliberately single-threaded in this runtime tier; all
/// interior state is protected against reentrant access and reports
/// [`WebStorageError::StateBusy`] rather than panicking.
#[derive(Clone)]
pub struct WebStorageRuntime {
    state: Rc<RefCell<State>>,
}

/// One browsing context's relationship to Web Storage.
#[derive(Clone)]
pub struct StorageContext {
    runtime: WebStorageRuntime,
    id: WebStorageContextId,
}

/// One web-facing `Storage` object.
///
/// Every operation re-resolves its browsing context, origin, session scope,
/// and access policy. This prevents a held object from retaining access after
/// the user agent disables storage, and keeps quota and event broadcast
/// decisions centralized instead of caching copies in the object.
#[derive(Clone)]
pub struct WebStorage {
    runtime: WebStorageRuntime,
    context: WebStorageContextId,
    kind: WebStorageKind,
}

/// Failure of a Web Storage runtime operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebStorageError {
    /// The document URL could not be parsed.
    Url(UrlError),
    /// The transactional storage layer failed.
    Storage(StorageError),
    /// Access is forbidden for this document or by user-agent policy.
    Security(String),
    /// The browsing context no longer exists in the runtime service.
    UnknownContext,
    /// A reentrant operation attempted to borrow the storage service.
    StateBusy,
}

/// Carries a runtime's `IndexedDB` batches to a database server elsewhere, as
/// a renderer process does to reach the browser's.
pub trait DatabaseTransport {
    /// Sends commands from page `page` for the databases of `key`, without
    /// waiting for them to be carried out.
    fn send(&mut self, key: &StorageBucketKey, page: u64, commands: Vec<idb::Command>);

    /// The events waiting for page `page`, waiting up to `wait` for the reply
    /// to commands already sent when there are none.
    fn receive(&mut self, key: &StorageBucketKey, page: u64, wait: Duration) -> Vec<idb::Event>;

    /// Whether commands from `page` still await their reply.
    fn awaiting(&self, page: u64) -> bool;
}

/// Pluggable backend owning persistent `localStorage` buckets for a partition.
///
/// Embedders back persistent partitions with an out-of-process sandboxed
/// storage daemon (`ae-storage-proc` via `ae-kernel::StorageProcessClient`),
/// while unit tests and ephemeral partitions use [`StorageService`].
pub trait LocalStorageBackend {
    /// Shared quota ceiling across buckets in this partition.
    fn total_quota(&self) -> u64;

    /// Sum of committed bytes currently attributed to known buckets.
    fn total_usage(&self) -> u64;

    /// Flushes all open durable buckets and metadata to disk.
    ///
    /// # Errors
    /// Returns [`StorageError`] when syncing fails.
    fn sync_all(&mut self) -> Result<(), StorageError>;

    /// Usage and shared quota for `key` (`usage == 0` when absent).
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn estimate(&mut self, key: &StorageBucketKey) -> Result<StorageEstimate, StorageError>;

    /// Marks `key` as persisted against automatic LRU eviction.
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn persist(&mut self, key: &StorageBucketKey, bottle_quota: u64) -> Result<bool, StorageError>;

    /// Reports whether `key` is persisted (`false` when absent).
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn is_persisted(&mut self, key: &StorageBucketKey) -> Result<bool, StorageError>;

    /// Bytes attributed to `area` inside `key` (`0` when absent).
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn usage(&mut self, key: &StorageBucketKey, area: &WebStorageArea)
    -> Result<u64, StorageError>;

    /// Entry count in `area` (`0` when absent).
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn len(&mut self, key: &StorageBucketKey, area: &WebStorageArea)
    -> Result<usize, StorageError>;

    /// Key at insertion-order `index` in `area`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn key_at(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        index: usize,
    ) -> Result<Option<Vec<u16>>, StorageError>;

    /// Value stored under `entry_key` in `area`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn get(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
    ) -> Result<Option<Vec<u16>>, StorageError>;

    /// All ordered entries in `area`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn items(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
    ) -> Result<Vec<WebStorageItem>, StorageError>;

    /// Atomically sets `entry_key` to `value` in `area`, enforcing `bottle_quota`.
    /// Returns `(old_value, mutation_kind)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on quota or backing store failure.
    fn set(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
        value: &[u16],
        bottle_quota: u64,
    ) -> Result<(Option<Vec<u16>>, WebStorageSet), StorageError>;

    /// Removes `entry_key` from `area`, returning `(old_value, removed)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn remove(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
        bottle_quota: u64,
    ) -> Result<(Option<Vec<u16>>, bool), StorageError>;

    /// Clears all entries in `area`, returning the number removed.
    ///
    /// # Errors
    /// Returns [`StorageError`] on backing store failure.
    fn clear(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        bottle_quota: u64,
    ) -> Result<usize, StorageError>;

    /// Optional `(child_pid, restart_count)` when backed by a child storage process.
    fn process_info(&self) -> Option<(u32, u64)> {
        None
    }

    /// Sends `IndexedDB` commands from page `client` for the databases of
    /// `key`, without waiting for them to be carried out.
    fn idb_send(&mut self, key: &StorageBucketKey, client: u64, commands: Vec<idb::Command>);

    /// The events waiting for page `client`, waiting up to `wait` for the reply
    /// to commands already sent when there are none.
    fn idb_receive(
        &mut self,
        key: &StorageBucketKey,
        client: u64,
        wait: Duration,
    ) -> Vec<idb::Event>;

    /// Whether commands from `client` still await their reply.
    fn idb_awaiting(&self, _client: u64) -> bool {
        false
    }
}

impl LocalStorageBackend for StorageService {
    fn total_quota(&self) -> u64 {
        Self::total_quota(self)
    }

    fn total_usage(&self) -> u64 {
        Self::total_usage(self)
    }

    fn sync_all(&mut self) -> Result<(), StorageError> {
        Self::sync_all(self)
    }

    fn idb_send(&mut self, key: &StorageBucketKey, client: u64, commands: Vec<idb::Command>) {
        self.idb_submit(key, client, commands);
    }

    fn idb_receive(
        &mut self,
        key: &StorageBucketKey,
        client: u64,
        _wait: Duration,
    ) -> Vec<idb::Event> {
        self.idb(key, client, Vec::new())
    }

    fn estimate(&mut self, key: &StorageBucketKey) -> Result<StorageEstimate, StorageError> {
        if self.contains(key) {
            return Self::estimate(self, key);
        }
        Ok(StorageEstimate {
            usage: 0,
            quota: Self::total_quota(self),
        })
    }

    fn persist(&mut self, key: &StorageBucketKey, bottle_quota: u64) -> Result<bool, StorageError> {
        self.ensure_bucket(key, bottle_quota)?;
        Self::persist(self, key)
    }

    fn is_persisted(&mut self, key: &StorageBucketKey) -> Result<bool, StorageError> {
        if self.contains(key) {
            return Self::is_persisted(self, key);
        }
        Ok(false)
    }

    fn usage(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
    ) -> Result<u64, StorageError> {
        match self.try_snapshot(key)? {
            Some(snapshot) => snapshot.web_storage_usage(area),
            None => Ok(0),
        }
    }

    fn len(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
    ) -> Result<usize, StorageError> {
        match self.try_snapshot(key)? {
            Some(snapshot) => snapshot.web_storage_length(area),
            None => Ok(0),
        }
    }

    fn key_at(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        index: usize,
    ) -> Result<Option<Vec<u16>>, StorageError> {
        match self.try_snapshot(key)? {
            Some(snapshot) => snapshot.web_storage_key(area, index),
            None => Ok(None),
        }
    }

    fn get(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
    ) -> Result<Option<Vec<u16>>, StorageError> {
        match self.try_snapshot(key)? {
            Some(snapshot) => snapshot.web_storage_get(area, entry_key),
            None => Ok(None),
        }
    }

    fn items(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
    ) -> Result<Vec<WebStorageItem>, StorageError> {
        match self.try_snapshot(key)? {
            Some(snapshot) => snapshot.web_storage_items(area),
            None => Ok(Vec::new()),
        }
    }

    fn set(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
        value: &[u16],
        bottle_quota: u64,
    ) -> Result<(Option<Vec<u16>>, WebStorageSet), StorageError> {
        let mut tx = self.begin(key, TxMode::ReadWrite, bottle_quota)?;
        let old_value = tx.web_storage_get(area, entry_key)?;
        let result = tx.web_storage_set_with_quota(area, entry_key, value, bottle_quota)?;
        if result != WebStorageSet::Unchanged {
            self.commit(key, tx)?;
        }
        Ok((old_value, result))
    }

    fn remove(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
        bottle_quota: u64,
    ) -> Result<(Option<Vec<u16>>, bool), StorageError> {
        if !self.contains(key) {
            return Ok((None, false));
        }
        let mut tx = self.begin(key, TxMode::ReadWrite, bottle_quota)?;
        let old_value = tx.web_storage_get(area, entry_key)?;
        let removed = tx.web_storage_remove(area, entry_key)?;
        if removed {
            self.commit(key, tx)?;
        }
        Ok((old_value, removed))
    }

    fn clear(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        bottle_quota: u64,
    ) -> Result<usize, StorageError> {
        if !self.contains(key) {
            return Ok(0);
        }
        let mut tx = self.begin(key, TxMode::ReadWrite, bottle_quota)?;
        let removed = tx.web_storage_clear(area)?;
        if removed > 0 {
            self.commit(key, tx)?;
        }
        Ok(removed)
    }
}

struct State {
    partition_id: StoragePartitionId,
    local_backend: Box<dyn LocalStorageBackend>,
    session_partition: Partition,
    bottle_quota: u64,
    storage_enabled: bool,
    next_context: u64,
    next_traversable: u64,
    contexts: BTreeMap<WebStorageContextId, ContextState>,
    session_areas: BTreeMap<TraversableId, BTreeSet<(String, String)>>,
    /// Where `IndexedDB` goes instead of the local backend.
    databases: Option<Box<dyn DatabaseTransport>>,
}

struct ContextState {
    url: String,
    origin: Origin,
    top_level_site: Option<SiteKey>,
    traversable: TraversableId,
    local_holder: bool,
    session_holder: bool,
    events: VecDeque<WebStorageEvent>,
}

enum AreaTarget {
    Local(StorageBucketKey, WebStorageArea),
    Session(WebStorageArea),
}

impl fmt::Debug for WebStorageRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("WebStorageRuntime(..)")
    }
}

impl PartialEq for WebStorageRuntime {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.state, &other.state)
    }
}

impl Eq for WebStorageRuntime {}

impl fmt::Debug for StorageContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StorageContext")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for WebStorage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebStorage")
            .field("context", &self.context)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl PartialEq for WebStorage {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.runtime.state, &other.runtime.state)
            && self.context == other.context
            && self.kind == other.kind
    }
}

impl Eq for WebStorage {}

impl fmt::Display for WebStorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(error) => write!(formatter, "document URL error: {error}"),
            Self::Storage(error) => write!(formatter, "storage error: {error}"),
            Self::Security(message) => formatter.write_str(message),
            Self::UnknownContext => formatter.write_str("unknown browsing context"),
            Self::StateBusy => formatter.write_str("storage service is already borrowed"),
        }
    }
}

impl std::error::Error for WebStorageError {}

impl From<UrlError> for WebStorageError {
    fn from(error: UrlError) -> Self {
        Self::Url(error)
    }
}

impl From<StorageError> for WebStorageError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl WebStorageRuntime {
    /// Creates an in-memory storage service with the standard bottle quota.
    ///
    /// The partition itself is intentionally large; correctness is enforced by
    /// independent per-origin/per-session bottle quotas rather than letting one
    /// origin consume another origin's quota.
    #[must_use]
    pub fn new(partition: StoragePartitionId) -> Self {
        Self::with_quotas(partition, u64::MAX, WEB_STORAGE_BOTTLE_QUOTA)
    }

    /// Creates a service with explicit partition and per-bottle quotas.
    ///
    /// This constructor is primarily useful to tests and embedders enforcing a
    /// device-level storage budget. `bottle_quota` applies independently to
    /// every local-storage bottle and every session-storage bottle.
    #[must_use]
    pub fn with_quotas(
        partition: StoragePartitionId,
        partition_quota: u64,
        bottle_quota: u64,
    ) -> Self {
        Self::in_memory(partition, partition_quota, bottle_quota)
    }

    /// Creates an ephemeral in-memory storage runtime backed by [`StorageService`].
    #[must_use]
    pub fn in_memory(
        partition: StoragePartitionId,
        partition_quota: u64,
        bottle_quota: u64,
    ) -> Self {
        Self::from_service(
            partition,
            StorageService::in_memory(partition_quota),
            bottle_quota,
        )
    }

    /// Creates or reopens a persistent storage runtime rooted at `profile_dir`.
    ///
    /// `localStorage` buckets persist under `profile_dir`; `sessionStorage`
    /// remains traversable-scoped in memory (WHATWG HTML §12.2.2).
    ///
    /// # Errors
    /// Returns [`WebStorageError::Storage`] when the profile directory cannot be opened.
    pub fn open(
        partition: StoragePartitionId,
        profile_dir: &Path,
        partition_quota: u64,
        bottle_quota: u64,
    ) -> Result<Self, WebStorageError> {
        let service = StorageService::open(profile_dir, partition_quota)?;
        Ok(Self::from_service(partition, service, bottle_quota))
    }

    /// Sends the `IndexedDB` batches of this runtime's documents through
    /// `transport` instead of the local backend.
    pub fn route_databases(&self, transport: Box<dyn DatabaseTransport>) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.databases = Some(transport);
        }
    }

    /// Wraps an existing [`StorageService`] for `localStorage` while keeping
    /// `sessionStorage` traversable-scoped in memory.
    #[must_use]
    pub fn from_service(
        partition: StoragePartitionId,
        local_service: StorageService,
        bottle_quota: u64,
    ) -> Self {
        Self::from_backend(partition, Box::new(local_service), bottle_quota)
    }

    /// Wraps a pluggable [`LocalStorageBackend`] (for example the sandboxed
    /// `ae-storage-proc` client) for `localStorage` while keeping
    /// `sessionStorage` traversable-scoped in memory.
    #[must_use]
    pub fn from_backend(
        partition: StoragePartitionId,
        local_backend: Box<dyn LocalStorageBackend>,
        bottle_quota: u64,
    ) -> Self {
        let session_quota = local_backend.total_quota();
        Self {
            state: Rc::new(RefCell::new(State {
                partition_id: partition,
                local_backend,
                session_partition: Partition::new(partition, session_quota),
                bottle_quota,
                databases: None,
                storage_enabled: true,
                next_context: 1,
                next_traversable: 1,
                contexts: BTreeMap::new(),
                session_areas: BTreeMap::new(),
            })),
        }
    }

    /// Returns `(child_pid, restart_count)` when backed by a child storage process.
    #[must_use]
    pub fn local_process_info(&self) -> Option<(u32, u64)> {
        self.state.try_borrow().ok()?.local_backend.process_info()
    }

    /// Reports whether `other` shares the same central storage service instance.
    #[must_use]
    pub fn same_runtime(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.state, &other.state)
    }

    /// Partition identifier assigned to this storage runtime.
    ///
    /// # Errors
    /// Returns [`WebStorageError::StateBusy`] for reentrant access.
    pub fn partition_id(&self) -> Result<StoragePartitionId, WebStorageError> {
        let state = self
            .state
            .try_borrow()
            .map_err(|_| WebStorageError::StateBusy)?;
        Ok(state.partition_id)
    }

    /// Flushes all open durable `localStorage` buckets and registry metadata.
    ///
    /// # Errors
    /// Returns [`WebStorageError::Storage`] or [`WebStorageError::StateBusy`].
    pub fn sync(&self) -> Result<(), WebStorageError> {
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        state.local_backend.sync_all()?;
        Ok(())
    }

    /// Removes `context` from live broadcast tracking (e.g. on navigation or tab close).
    ///
    /// Committed `localStorage` data remains intact in [`StorageService`].
    ///
    /// # Errors
    /// Returns [`WebStorageError::Security`] if `context` belongs to another runtime,
    /// or [`WebStorageError::StateBusy`] for reentrant access.
    pub fn close_context(&self, context: &StorageContext) -> Result<(), WebStorageError> {
        self.require_same_runtime(context)?;
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        state.contexts.remove(&context.id);
        Ok(())
    }

    /// Returns usage and shared quota for `context`'s default bucket
    /// (`navigator.storage.estimate()`, Storage Standard §4.2).
    ///
    /// # Errors
    /// Returns security, context, storage, or reentrancy errors.
    pub fn estimate(&self, context: &StorageContext) -> Result<StorageEstimate, WebStorageError> {
        self.require_same_runtime(context)?;
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let ctx = state
            .contexts
            .get(&context.id)
            .ok_or(WebStorageError::UnknownContext)?;
        let key = local_bucket_key(state.partition_id, ctx, state.storage_enabled)?;
        Ok(state.local_backend.estimate(&key)?)
    }

    /// Marks `context`'s default bucket as persisted, exempting it from
    /// automatic LRU eviction (`navigator.storage.persist()`, Storage Standard §5.1).
    ///
    /// # Errors
    /// Returns security, context, storage, or reentrancy errors.
    pub fn persist(&self, context: &StorageContext) -> Result<bool, WebStorageError> {
        self.require_same_runtime(context)?;
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let ctx = state
            .contexts
            .get(&context.id)
            .ok_or(WebStorageError::UnknownContext)?;
        let key = local_bucket_key(state.partition_id, ctx, state.storage_enabled)?;
        let bottle_quota = state.bottle_quota;
        Ok(state.local_backend.persist(&key, bottle_quota)?)
    }

    /// Reports whether `context`'s default bucket is persisted.
    ///
    /// # Errors
    /// Returns security, context, storage, or reentrancy errors.
    pub fn is_persisted(&self, context: &StorageContext) -> Result<bool, WebStorageError> {
        self.require_same_runtime(context)?;
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let ctx = state
            .contexts
            .get(&context.id)
            .ok_or(WebStorageError::UnknownContext)?;
        let key = local_bucket_key(state.partition_id, ctx, state.storage_enabled)?;
        Ok(state.local_backend.is_persisted(&key)?)
    }

    /// Creates a top-level browsing context with a fresh traversable.
    ///
    /// # Errors
    /// Returns [`WebStorageError::Url`] when `url` is invalid.
    pub fn create_top_level_context(&self, url: &str) -> Result<StorageContext, WebStorageError> {
        let traversable = self.allocate_traversable()?;
        self.create_context_in_traversable(url, traversable)
    }

    /// Creates a nested browsing context inside an existing traversable.
    ///
    /// Nested same-origin contexts in one tab share `sessionStorage`, matching
    /// the traversable-owned session storage shed in WHATWG HTML §12.2.2.
    ///
    /// # Errors
    /// Returns [`WebStorageError::Url`] when `url` is invalid or
    /// [`WebStorageError::StateBusy`] for reentrant access.
    pub fn create_context_in_traversable(
        &self,
        url: &str,
        traversable: TraversableId,
    ) -> Result<StorageContext, WebStorageError> {
        let parsed = Url::parse(url)?;
        let top_level_site = parsed.origin().to_site_key();
        self.insert_context(&parsed, traversable, top_level_site)
    }

    /// Creates a browsing context with an explicit top-level site so
    /// third-party frames receive separate partitioned storage buckets.
    ///
    /// Spec: Storage Standard §2 (storage key partitioning by top-level site).
    ///
    /// # Errors
    /// Returns [`WebStorageError::Url`] when `url` is invalid or
    /// [`WebStorageError::StateBusy`] for reentrant access.
    pub fn create_context_with_site(
        &self,
        url: &str,
        traversable: TraversableId,
        top_level_site: SiteKey,
    ) -> Result<StorageContext, WebStorageError> {
        let parsed = Url::parse(url)?;
        self.insert_context(&parsed, traversable, Some(top_level_site))
    }

    fn insert_context(
        &self,
        parsed: &Url,
        traversable: TraversableId,
        top_level_site: Option<SiteKey>,
    ) -> Result<StorageContext, WebStorageError> {
        let origin = parsed.origin();
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let id = WebStorageContextId::new(state.next_context);
        state.next_context = state
            .next_context
            .checked_add(1)
            .ok_or(StorageError::TooLarge)?;
        state.contexts.insert(
            id,
            ContextState {
                url: parsed.href().clone(),
                origin,
                top_level_site,
                traversable,
                local_holder: false,
                session_holder: false,
                events: VecDeque::new(),
            },
        );
        drop(state);
        Ok(StorageContext {
            runtime: self.clone(),
            id,
        })
    }

    /// Creates an auxiliary top-level context and legacy-clones session storage.
    ///
    /// Spec: WHATWG HTML §12.2.2. When a new top-level traversable is created
    /// by opening a link or window from `opener`, its session storage shed is
    /// initialized as a copy of the opener traversable's shed. Later writes in
    /// either traversable are independent.
    ///
    /// # Errors
    /// Returns URL, quota, corruption, or transaction errors.
    pub fn create_auxiliary_context(
        &self,
        url: &str,
        opener: &StorageContext,
    ) -> Result<StorageContext, WebStorageError> {
        self.require_same_runtime(opener)?;
        let opener_traversable = opener.traversable()?;
        let traversable = self.allocate_traversable()?;
        self.copy_session_storage(opener_traversable, traversable)?;
        self.create_context_in_traversable(url, traversable)
    }

    /// Copies every known session-storage bottle between two traversables.
    ///
    /// Copying is one atomic storage transaction across all origins and returns
    /// the total number of copied key/value pairs. Copying a traversable onto
    /// itself is a no-op.
    ///
    /// # Errors
    /// Returns quota, corruption, or transaction errors.
    pub fn copy_session_storage(
        &self,
        source: TraversableId,
        target: TraversableId,
    ) -> Result<usize, WebStorageError> {
        if source == target {
            return Ok(0);
        }
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let areas = state
            .session_areas
            .get(&source)
            .cloned()
            .unwrap_or_default();
        let mut tx = state.session_partition.begin(TxMode::ReadWrite);
        let mut copied = 0_usize;
        for (site, origin) in &areas {
            let source_area = session_area(source, site, origin)?;
            let target_area = session_area(target, site, origin)?;
            copied = copied
                .checked_add(tx.web_storage_copy_area(&source_area, &target_area)?)
                .ok_or(StorageError::TooLarge)?;
        }
        state.session_partition.commit(tx)?;
        if !areas.is_empty() {
            state.session_areas.entry(target).or_default().extend(areas);
        }
        Ok(copied)
    }

    /// Enables or disables Web Storage as a user-agent policy decision.
    ///
    /// Existing `Storage` objects re-check this policy on every operation, as
    /// required for access that can be disabled while a document remains open.
    ///
    /// # Errors
    /// Returns [`WebStorageError::StateBusy`] for reentrant access.
    pub fn set_storage_enabled(&self, enabled: bool) -> Result<(), WebStorageError> {
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        state.storage_enabled = enabled;
        Ok(())
    }

    /// Whether the user-agent storage policy is currently enabled.
    ///
    /// # Errors
    /// Returns [`WebStorageError::StateBusy`] for reentrant access.
    pub fn storage_enabled(&self) -> Result<bool, WebStorageError> {
        let state = self
            .state
            .try_borrow()
            .map_err(|_| WebStorageError::StateBusy)?;
        Ok(state.storage_enabled)
    }

    /// Encoded bytes committed in the underlying partition.
    ///
    /// # Errors
    /// Returns [`WebStorageError::StateBusy`] for reentrant access.
    pub fn partition_usage(&self) -> Result<u64, WebStorageError> {
        let state = self
            .state
            .try_borrow()
            .map_err(|_| WebStorageError::StateBusy)?;
        Ok(state
            .local_backend
            .total_usage()
            .saturating_add(state.session_partition.used()))
    }

    /// Encoded bytes attributed to the exact bottle backing `storage`.
    ///
    /// # Errors
    /// Returns security, corruption, context, or reentrancy errors.
    pub fn bottle_usage(&self, storage: &WebStorage) -> Result<u64, WebStorageError> {
        self.require_same_runtime(storage)?;
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let context = state
            .contexts
            .get(&storage.context)
            .ok_or(WebStorageError::UnknownContext)?;
        let target = area_target_for(
            state.partition_id,
            context,
            storage.kind,
            state.storage_enabled,
        )?;
        match target {
            AreaTarget::Local(bucket_key, area) => {
                Ok(state.local_backend.usage(&bucket_key, &area)?)
            }
            AreaTarget::Session(area) => {
                let snapshot = state.session_partition.snapshot();
                Ok(snapshot.web_storage_usage(&area)?)
            }
        }
    }

    fn allocate_traversable(&self) -> Result<TraversableId, WebStorageError> {
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let id = TraversableId::new(state.next_traversable);
        state.next_traversable = state
            .next_traversable
            .checked_add(1)
            .ok_or(StorageError::TooLarge)?;
        Ok(id)
    }

    fn open_storage(
        &self,
        context_id: WebStorageContextId,
        kind: WebStorageKind,
    ) -> Result<WebStorage, WebStorageError> {
        let mut state = self
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let storage_enabled = state.storage_enabled;
        let partition_id = state.partition_id;
        let (traversable, site, origin) = {
            let context = state
                .contexts
                .get(&context_id)
                .ok_or(WebStorageError::UnknownContext)?;
            let _target = area_target_for(partition_id, context, kind, storage_enabled)?;
            let site = context
                .top_level_site
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default();
            (context.traversable, site, context.origin.serialize())
        };
        let context = state
            .contexts
            .get_mut(&context_id)
            .ok_or(WebStorageError::UnknownContext)?;
        match kind {
            WebStorageKind::Local => context.local_holder = true,
            WebStorageKind::Session => {
                context.session_holder = true;
                state
                    .session_areas
                    .entry(traversable)
                    .or_default()
                    .insert((site, origin));
            }
        }
        drop(state);
        Ok(WebStorage {
            runtime: self.clone(),
            context: context_id,
            kind,
        })
    }

    fn require_same_runtime(&self, storage: &impl HasRuntime) -> Result<(), WebStorageError> {
        if Rc::ptr_eq(&self.state, &storage.runtime().state) {
            Ok(())
        } else {
            Err(WebStorageError::Security(
                "Storage object belongs to a different storage partition".to_owned(),
            ))
        }
    }
}

trait HasRuntime {
    fn runtime(&self) -> &WebStorageRuntime;
}

impl HasRuntime for WebStorage {
    fn runtime(&self) -> &WebStorageRuntime {
        &self.runtime
    }
}

impl HasRuntime for StorageContext {
    fn runtime(&self) -> &WebStorageRuntime {
        &self.runtime
    }
}

impl StorageContext {
    /// Runtime-assigned browsing-context identifier.
    #[must_use]
    pub const fn id(&self) -> WebStorageContextId {
        self.id
    }

    /// The document URL serialization registered for this context.
    ///
    /// # Errors
    /// Returns [`WebStorageError::UnknownContext`] if the context was removed.
    pub fn url(&self) -> Result<String, WebStorageError> {
        let state = self
            .runtime
            .state
            .try_borrow()
            .map_err(|_| WebStorageError::StateBusy)?;
        Ok(state
            .contexts
            .get(&self.id)
            .ok_or(WebStorageError::UnknownContext)?
            .url
            .clone())
    }

    /// Traversable that owns this context's session-storage shed.
    ///
    /// # Errors
    /// Returns [`WebStorageError::UnknownContext`] if the context was removed.
    pub fn traversable(&self) -> Result<TraversableId, WebStorageError> {
        let state = self
            .runtime
            .state
            .try_borrow()
            .map_err(|_| WebStorageError::StateBusy)?;
        Ok(state
            .contexts
            .get(&self.id)
            .ok_or(WebStorageError::UnknownContext)?
            .traversable)
    }

    /// Returns this context's persistent `localStorage` object.
    ///
    /// Spec: WHATWG HTML §12.2.3. Access throws `SecurityError` when the
    /// document has an opaque origin or the user agent has disabled storage.
    /// Repeated calls return an equivalent object handle for this context.
    ///
    /// # Errors
    /// Returns security, context, or reentrancy errors.
    pub fn local_storage(&self) -> Result<WebStorage, WebStorageError> {
        self.runtime.open_storage(self.id, WebStorageKind::Local)
    }

    /// Returns this context's `sessionStorage` object.
    ///
    /// Spec: WHATWG HTML §12.2.2. The selected bottle is keyed by both this
    /// context's traversable and its origin.
    ///
    /// # Errors
    /// Returns security, context, or reentrancy errors.
    pub fn session_storage(&self) -> Result<WebStorage, WebStorageError> {
        self.runtime.open_storage(self.id, WebStorageKind::Session)
    }

    /// Drains queued `storage` events for this context.
    ///
    /// Events are queued asynchronously by mutations in other contexts. The
    /// event loop integration consumes this same queue as DOM-manipulation work.
    ///
    /// # Errors
    /// Returns context or reentrancy errors.
    pub fn take_storage_events(&self) -> Result<Vec<WebStorageEvent>, WebStorageError> {
        let mut state = self
            .runtime
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)?;
        let context = state
            .contexts
            .get_mut(&self.id)
            .ok_or(WebStorageError::UnknownContext)?;
        Ok(context.events.drain(..).collect())
    }

    /// Number of queued but undelivered `storage` events.
    ///
    /// # Errors
    /// Returns context or reentrancy errors.
    pub fn pending_storage_events(&self) -> Result<usize, WebStorageError> {
        let state = self
            .runtime
            .state
            .try_borrow()
            .map_err(|_| WebStorageError::StateBusy)?;
        Ok(state
            .contexts
            .get(&self.id)
            .ok_or(WebStorageError::UnknownContext)?
            .events
            .len())
    }
}

impl WebStorage {
    /// Browsing context that owns this object.
    #[must_use]
    pub const fn context(&self) -> WebStorageContextId {
        self.context
    }

    /// Whether this is a local or session storage object.
    #[must_use]
    pub const fn kind(&self) -> WebStorageKind {
        self.kind
    }

    /// Number of key/value pairs (`Storage.length`).
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn length(&self) -> Result<usize, WebStorageError> {
        let mut state = self.borrow_state_mut()?;
        let target = self.area_target(&state)?;
        match target {
            AreaTarget::Local(bucket_key, area) => {
                Ok(state.local_backend.len(&bucket_key, &area)?)
            }
            AreaTarget::Session(area) => Ok(state
                .session_partition
                .snapshot()
                .web_storage_length(&area)?),
        }
    }

    /// The key at `index` in insertion-ordering terms (`Storage.key`).
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn key(&self, index: usize) -> Result<Option<Vec<u16>>, WebStorageError> {
        let mut state = self.borrow_state_mut()?;
        let target = self.area_target(&state)?;
        match target {
            AreaTarget::Local(bucket_key, area) => {
                Ok(state.local_backend.key_at(&bucket_key, &area, index)?)
            }
            AreaTarget::Session(area) => Ok(state
                .session_partition
                .snapshot()
                .web_storage_key(&area, index)?),
        }
    }

    /// Exact UTF-16 value for `key`, or `None` (`Storage.getItem` null).
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn get(&self, key: &[u16]) -> Result<Option<Vec<u16>>, WebStorageError> {
        let mut state = self.borrow_state_mut()?;
        let target = self.area_target(&state)?;
        match target {
            AreaTarget::Local(bucket_key, area) => {
                Ok(state.local_backend.get(&bucket_key, &area, key)?)
            }
            AreaTarget::Session(area) => Ok(state
                .session_partition
                .snapshot()
                .web_storage_get(&area, key)?),
        }
    }

    /// Ordered exact UTF-16 key/value pairs.
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn items(&self) -> Result<Vec<ae_storage::WebStorageItem>, WebStorageError> {
        let mut state = self.borrow_state_mut()?;
        let target = self.area_target(&state)?;
        match target {
            AreaTarget::Local(bucket_key, area) => {
                Ok(state.local_backend.items(&bucket_key, &area)?)
            }
            AreaTarget::Session(area) => Ok(state
                .session_partition
                .snapshot()
                .web_storage_items(&area)?),
        }
    }

    /// Sets one exact UTF-16 pair (`Storage.setItem`).
    ///
    /// Spec: WHATWG HTML §12.2.1. Equal values are a no-op and therefore fire
    /// no event. Successful mutations commit atomically before events are
    /// broadcast to other same-area contexts. Quota failure leaves the prior
    /// value intact.
    ///
    /// # Errors
    /// Returns security, quota, corruption, context, or transaction errors.
    pub fn set(&self, key: &[u16], value: &[u16]) -> Result<WebStorageSet, WebStorageError> {
        let mut state = self.borrow_state_mut()?;
        let target = self.area_target(&state)?;
        let bottle_quota = state.bottle_quota;
        let (old_value, result) = match target {
            AreaTarget::Local(bucket_key, area) => {
                state
                    .local_backend
                    .set(&bucket_key, &area, key, value, bottle_quota)?
            }
            AreaTarget::Session(area) => {
                let mut tx = state.session_partition.begin(TxMode::ReadWrite);
                let old_value = tx.web_storage_get(&area, key)?;
                let result = tx.web_storage_set_with_quota(&area, key, value, bottle_quota)?;
                if result != WebStorageSet::Unchanged {
                    state.session_partition.commit(tx)?;
                }
                (old_value, result)
            }
        };
        if result != WebStorageSet::Unchanged {
            self.broadcast_locked(&mut state, Some(key), old_value.as_deref(), Some(value));
        }
        Ok(result)
    }

    /// Removes one exact UTF-16 key (`Storage.removeItem`).
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn remove(&self, key: &[u16]) -> Result<bool, WebStorageError> {
        let mut state = self.borrow_state_mut()?;
        let target = self.area_target(&state)?;
        let bottle_quota = state.bottle_quota;
        let (old_value, removed) = match target {
            AreaTarget::Local(bucket_key, area) => {
                state
                    .local_backend
                    .remove(&bucket_key, &area, key, bottle_quota)?
            }
            AreaTarget::Session(area) => {
                let mut tx = state.session_partition.begin(TxMode::ReadWrite);
                let old_value = tx.web_storage_get(&area, key)?;
                let removed = tx.web_storage_remove(&area, key)?;
                if removed {
                    state.session_partition.commit(tx)?;
                }
                (old_value, removed)
            }
        };
        if removed {
            self.broadcast_locked(&mut state, Some(key), old_value.as_deref(), None);
        }
        Ok(removed)
    }

    /// Clears the whole area (`Storage.clear`).
    ///
    /// No event is fired when the area was already empty.
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn clear(&self) -> Result<usize, WebStorageError> {
        let mut state = self.borrow_state_mut()?;
        let target = self.area_target(&state)?;
        let bottle_quota = state.bottle_quota;
        let removed = match target {
            AreaTarget::Local(bucket_key, area) => {
                state
                    .local_backend
                    .clear(&bucket_key, &area, bottle_quota)?
            }
            AreaTarget::Session(area) => {
                let mut tx = state.session_partition.begin(TxMode::ReadWrite);
                let removed = tx.web_storage_clear(&area)?;
                if removed > 0 {
                    state.session_partition.commit(tx)?;
                }
                removed
            }
        };
        if removed > 0 {
            self.broadcast_locked(&mut state, None, None, None);
        }
        Ok(removed)
    }

    fn borrow_state_mut(&self) -> Result<std::cell::RefMut<'_, State>, WebStorageError> {
        self.runtime
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)
    }

    fn area_target(&self, state: &State) -> Result<AreaTarget, WebStorageError> {
        let context = state
            .contexts
            .get(&self.context)
            .ok_or(WebStorageError::UnknownContext)?;
        area_target_for(
            state.partition_id,
            context,
            self.kind,
            state.storage_enabled,
        )
    }

    /// Broadcasts after commit.
    ///
    /// Spec: WHATWG HTML §12.2.1. The mutating context is excluded. Targets are
    /// only contexts that already hold an equivalent `Storage` object; creating
    /// an object later must not manufacture events from the past.
    fn broadcast_locked(
        &self,
        state: &mut State,
        key: Option<&[u16]>,
        old_value: Option<&[u16]>,
        new_value: Option<&[u16]>,
    ) {
        let Some(source) = state.contexts.get(&self.context) else {
            return;
        };
        let source_url = source.url.clone();
        let source_origin = source.origin.clone();
        let source_site = source.top_level_site.clone();
        let source_traversable = source.traversable;
        let targets: Vec<WebStorageContextId> = state
            .contexts
            .iter()
            .filter_map(|(id, target)| {
                if *id == self.context
                    || target.origin != source_origin
                    || target.top_level_site != source_site
                {
                    return None;
                }
                let holder = match self.kind {
                    WebStorageKind::Local => target.local_holder,
                    WebStorageKind::Session => {
                        target.session_holder && target.traversable == source_traversable
                    }
                };
                holder.then_some(*id)
            })
            .collect();
        for target_id in targets {
            let storage_area = WebStorage {
                runtime: self.runtime.clone(),
                context: target_id,
                kind: self.kind,
            };
            let event = DomStorageEvent::new(
                "storage",
                StorageEventInit {
                    event: EventInit {
                        bubbles: false,
                        cancelable: false,
                        composed: false,
                    },
                    key: key.map(ToOwned::to_owned),
                    old_value: old_value.map(ToOwned::to_owned),
                    new_value: new_value.map(ToOwned::to_owned),
                    url: source_url.clone(),
                    storage_area: Some(storage_area),
                },
            );
            if let Some(target) = state.contexts.get_mut(&target_id) {
                target.events.push_back(event);
            }
        }
    }
}

fn require_enabled_tuple_context(
    context: &ContextState,
    storage_enabled: bool,
) -> Result<&SiteKey, WebStorageError> {
    if !storage_enabled {
        return Err(WebStorageError::Security(
            "Access to Web Storage is disabled by user-agent policy".to_owned(),
        ));
    }
    if context.origin.is_opaque() {
        return Err(WebStorageError::Security(
            "Access is denied for this document's opaque origin".to_owned(),
        ));
    }
    context.top_level_site.as_ref().ok_or_else(|| {
        WebStorageError::Security("Access is denied for this document's opaque site".to_owned())
    })
}

/// Page numbers, unique across the runtimes that may share a storage process.
static NEXT_PAGE: AtomicU64 = AtomicU64::new(1);

impl StorageContext {
    /// The `IndexedDB` host of this context's document. The storage key is
    /// fixed here, from the context the embedder created; nothing the page
    /// sends can change it. `None` where the document may not use storage.
    #[must_use]
    pub fn indexed_db(&self) -> Option<Box<dyn IdbHost>> {
        let state = self.runtime.state.try_borrow().ok()?;
        let context = state.contexts.get(&self.id)?;
        let key = local_bucket_key(state.partition_id, context, state.storage_enabled).ok()?;
        Some(Box::new(DatabaseHost {
            runtime: self.runtime.clone(),
            key,
            page: NEXT_PAGE.fetch_add(1, Ordering::Relaxed),
        }))
    }
}

/// One document's channel to the database server of its storage key.
struct DatabaseHost {
    runtime: WebStorageRuntime,
    key: StorageBucketKey,
    page: u64,
}

impl IdbHost for DatabaseHost {
    fn storage_key(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}",
            self.key.partition.raw(),
            self.key.top_level_site,
            self.key.origin,
            self.key.bucket
        )
    }

    fn send(&mut self, commands: Vec<idb::Command>) {
        if let Ok(mut state) = self.runtime.state.try_borrow_mut() {
            let state = &mut *state;
            match state.databases.as_mut() {
                Some(transport) => transport.send(&self.key, self.page, commands),
                None => state.local_backend.idb_send(&self.key, self.page, commands),
            }
        }
    }

    fn receive(&mut self, wait: Duration) -> Vec<idb::Event> {
        let Ok(mut state) = self.runtime.state.try_borrow_mut() else {
            return Vec::new();
        };
        let state = &mut *state;
        match state.databases.as_mut() {
            Some(transport) => transport.receive(&self.key, self.page, wait),
            None => state.local_backend.idb_receive(&self.key, self.page, wait),
        }
    }

    fn awaiting_reply(&self) -> bool {
        self.runtime.state.try_borrow().is_ok_and(|state| {
            state.databases.as_ref().map_or_else(
                || state.local_backend.idb_awaiting(self.page),
                |transport| transport.awaiting(self.page),
            )
        })
    }
}

impl Drop for DatabaseHost {
    /// The document is gone: its transactions abort and connections close.
    fn drop(&mut self) {
        self.send(vec![idb::Command::Disconnect]);
    }
}

fn local_bucket_key(
    partition: StoragePartitionId,
    context: &ContextState,
    storage_enabled: bool,
) -> Result<StorageBucketKey, WebStorageError> {
    let site = require_enabled_tuple_context(context, storage_enabled)?;
    Ok(StorageBucketKey::default_bucket(
        partition,
        site,
        &context.origin.serialize(),
    )?)
}

fn area_target_for(
    partition: StoragePartitionId,
    context: &ContextState,
    kind: WebStorageKind,
    storage_enabled: bool,
) -> Result<AreaTarget, WebStorageError> {
    let site = require_enabled_tuple_context(context, storage_enabled)?;
    let origin = context.origin.serialize();
    match kind {
        WebStorageKind::Local => Ok(AreaTarget::Local(
            StorageBucketKey::default_bucket(partition, site, &origin)?,
            WebStorageArea::local(DEFAULT_BUCKET_NAME.as_bytes().to_vec())?,
        )),
        WebStorageKind::Session => Ok(AreaTarget::Session(session_area(
            context.traversable,
            &site.to_string(),
            &origin,
        )?)),
    }
}

fn session_area(
    traversable: TraversableId,
    site: &str,
    origin: &str,
) -> Result<WebStorageArea, StorageError> {
    let site_len = u32::try_from(site.len()).map_err(|_| StorageError::TooLarge)?;
    let mut id = Vec::with_capacity(
        8_usize
            .saturating_add(4)
            .saturating_add(site.len())
            .saturating_add(origin.len()),
    );
    id.extend_from_slice(&traversable.raw().to_be_bytes());
    id.extend_from_slice(&site_len.to_le_bytes());
    id.extend_from_slice(site.as_bytes());
    id.extend_from_slice(origin.as_bytes());
    WebStorageArea::session(id)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    static NEXT: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let ticks = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            Self(std::env::temp_dir().join(format!(
                "ae-runtime-storage-{label}-{}-{}-{ticks}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn u16s(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn third_party_frames_are_partitioned_by_top_level_site_for_data_and_events()
    -> Result<(), WebStorageError> {
        let runtime = WebStorageRuntime::in_memory(
            StoragePartitionId::new(1),
            DEFAULT_STORAGE_QUOTA,
            WEB_STORAGE_BOTTLE_QUOTA,
        );
        let site_a = SiteKey::new("https", "site-a.example")
            .map_err(|e| WebStorageError::Security(e.to_string()))?;
        let site_b = SiteKey::new("https", "site-b.example")
            .map_err(|e| WebStorageError::Security(e.to_string()))?;
        let tab_a1 = runtime.create_top_level_context("https://site-a.example/")?;
        let tab_a2 = runtime.create_top_level_context("https://site-a.example/other")?;
        let tab_b = runtime.create_top_level_context("https://site-b.example/")?;

        let frame_a1 = runtime.create_context_with_site(
            "https://tracker.example/embed",
            tab_a1.traversable()?,
            site_a.clone(),
        )?;
        let frame_a2 = runtime.create_context_with_site(
            "https://tracker.example/embed",
            tab_a2.traversable()?,
            site_a,
        )?;
        let frame_b = runtime.create_context_with_site(
            "https://tracker.example/embed",
            tab_b.traversable()?,
            site_b,
        )?;

        let s_a1 = frame_a1.local_storage()?;
        let s_a2 = frame_a2.local_storage()?;
        let s_b = frame_b.local_storage()?;

        s_a1.set(&u16s("id"), &u16s("a"))?;
        assert_eq!(s_a2.get(&u16s("id"))?, Some(u16s("a")));
        assert_eq!(s_b.get(&u16s("id"))?, None);
        assert_eq!(frame_a2.take_storage_events()?.len(), 1);
        assert_eq!(frame_b.take_storage_events()?.len(), 0);

        s_b.set(&u16s("id"), &u16s("b"))?;
        assert_eq!(s_a1.get(&u16s("id"))?, Some(u16s("a")));
        assert_eq!(frame_a1.take_storage_events()?.len(), 0);
        assert_eq!(frame_a2.take_storage_events()?.len(), 0);
        Ok(())
    }

    #[test]
    fn local_storage_persists_estimate_and_persist_flag_across_restart()
    -> Result<(), WebStorageError> {
        let dir = TempDir::new("persist");
        let runtime = WebStorageRuntime::open(StoragePartitionId::new(7), &dir.0, 2_500, 2_000)?;
        let ctx_a = runtime.create_top_level_context("https://a.example/")?;
        let ctx_b = runtime.create_top_level_context("https://b.example/")?;
        let ctx_c = runtime.create_top_level_context("https://c.example/")?;
        assert_eq!(runtime.estimate(&ctx_a)?.usage, 0);
        assert!(!runtime.is_persisted(&ctx_a)?);

        ctx_a
            .local_storage()?
            .set(&u16s("v"), &u16s(&"a".repeat(250)))?;
        ctx_b
            .local_storage()?
            .set(&u16s("v"), &u16s(&"b".repeat(250)))?;
        ctx_c
            .local_storage()?
            .set(&u16s("v"), &u16s(&"c".repeat(250)))?;
        ctx_a
            .session_storage()?
            .set(&u16s("s"), &u16s("ephemeral"))?;
        assert!(runtime.persist(&ctx_c)?);
        assert!(runtime.is_persisted(&ctx_c)?);
        // Write again to a so b is least recently used (persisted to registry).
        ctx_a.local_storage()?.set(&u16s("touch"), &u16s("1"))?;
        ctx_a
            .local_storage()?
            .set(&u16s("v"), &u16s(&"x".repeat(700)))?;
        runtime.sync()?;
        drop(ctx_a);
        drop(ctx_b);
        drop(ctx_c);
        drop(runtime);

        let reopened = WebStorageRuntime::open(StoragePartitionId::new(7), &dir.0, 2_500, 2_000)?;
        let ra = reopened.create_top_level_context("https://a.example/next")?;
        let rb = reopened.create_top_level_context("https://b.example/")?;
        let rc = reopened.create_top_level_context("https://c.example/")?;
        assert_eq!(
            ra.local_storage()?.get(&u16s("v"))?,
            Some(u16s(&"x".repeat(700)))
        );
        assert_eq!(rb.local_storage()?.get(&u16s("v"))?, None);
        assert_eq!(
            rc.local_storage()?.get(&u16s("v"))?,
            Some(u16s(&"c".repeat(250)))
        );
        assert!(reopened.is_persisted(&rc)?);
        assert_eq!(ra.session_storage()?.get(&u16s("s"))?, None);
        assert!(reopened.estimate(&ra)?.usage > 0);
        Ok(())
    }
}
