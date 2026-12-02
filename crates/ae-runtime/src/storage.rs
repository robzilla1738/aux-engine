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
use std::rc::Rc;

use ae_base::StoragePartitionId;
use ae_dom::{EventInit, StorageEvent as DomStorageEvent, StorageEventInit};
use ae_storage::{Partition, StorageError, TxMode, WebStorageArea, WebStorageKind, WebStorageSet};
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

struct State {
    partition: Partition,
    bottle_quota: u64,
    storage_enabled: bool,
    next_context: u64,
    next_traversable: u64,
    contexts: BTreeMap<WebStorageContextId, ContextState>,
    session_origins: BTreeMap<TraversableId, BTreeSet<String>>,
}

struct ContextState {
    url: String,
    origin: Origin,
    traversable: TraversableId,
    local_holder: bool,
    session_holder: bool,
    events: VecDeque<WebStorageEvent>,
}

impl fmt::Debug for WebStorageRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("WebStorageRuntime(..)")
    }
}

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
        Self {
            state: Rc::new(RefCell::new(State {
                partition: Partition::new(partition, partition_quota),
                bottle_quota,
                storage_enabled: true,
                next_context: 1,
                next_traversable: 1,
                contexts: BTreeMap::new(),
                session_origins: BTreeMap::new(),
            })),
        }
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
        let origins = state
            .session_origins
            .get(&source)
            .cloned()
            .unwrap_or_default();
        let mut tx = state.partition.begin(TxMode::ReadWrite);
        let mut copied = 0_usize;
        for origin in origins {
            let source_area = session_area(source, &origin)?;
            let target_area = session_area(target, &origin)?;
            copied = copied
                .checked_add(tx.web_storage_copy_area(&source_area, &target_area)?)
                .ok_or(StorageError::TooLarge)?;
        }
        state.partition.commit(tx)?;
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
        Ok(state.partition.used())
    }

    /// Encoded bytes attributed to the exact bottle backing `storage`.
    ///
    /// # Errors
    /// Returns security, corruption, context, or reentrancy errors.
    pub fn bottle_usage(&self, storage: &WebStorage) -> Result<u64, WebStorageError> {
        self.require_same_runtime(storage)?;
        let state = self
            .state
            .try_borrow()
            .map_err(|_| WebStorageError::StateBusy)?;
        let context = state
            .contexts
            .get(&storage.context)
            .ok_or(WebStorageError::UnknownContext)?;
        let area = area_for(context, storage.kind, state.storage_enabled)?;
        let snapshot = state.partition.snapshot();
        Ok(snapshot.web_storage_usage(&area)?)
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
        let (traversable, origin) = {
            let context = state
                .contexts
                .get(&context_id)
                .ok_or(WebStorageError::UnknownContext)?;
            let _area = area_for(context, kind, storage_enabled)?;
            (context.traversable, context.origin.serialize())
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
                    .session_origins
                    .entry(traversable)
                    .or_default()
                    .insert(origin);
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
        let state = self.borrow_state()?;
        let (context, area) = self.context_and_area(&state)?;
        let _ = context;
        let snapshot = state.partition.snapshot();
        Ok(snapshot.web_storage_length(&area)?)
    }

    /// The key at `index` in insertion-ordering terms (`Storage.key`).
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn key(&self, index: usize) -> Result<Option<Vec<u16>>, WebStorageError> {
        let state = self.borrow_state()?;
        let (_context, area) = self.context_and_area(&state)?;
        let snapshot = state.partition.snapshot();
        Ok(snapshot.web_storage_key(&area, index)?)
    }

    /// Exact UTF-16 value for `key`, or `None` (`Storage.getItem` null).
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn get(&self, key: &[u16]) -> Result<Option<Vec<u16>>, WebStorageError> {
        let state = self.borrow_state()?;
        let (_context, area) = self.context_and_area(&state)?;
        let snapshot = state.partition.snapshot();
        Ok(snapshot.web_storage_get(&area, key)?)
    }

    /// Ordered exact UTF-16 key/value pairs.
    ///
    /// # Errors
    /// Returns security, corruption, context, or transaction errors.
    pub fn items(&self) -> Result<Vec<ae_storage::WebStorageItem>, WebStorageError> {
        let state = self.borrow_state()?;
        let (_context, area) = self.context_and_area(&state)?;
        let snapshot = state.partition.snapshot();
        Ok(snapshot.web_storage_items(&area)?)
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
        let (_context, area) = self.context_and_area(&state)?;
        let bottle_quota = state.bottle_quota;
        let mut tx = state.partition.begin(TxMode::ReadWrite);
        let old_value = tx.web_storage_get(&area, key)?;
        let result = tx.web_storage_set_with_quota(&area, key, value, bottle_quota)?;
        state.partition.commit(tx)?;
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
        let (_context, area) = self.context_and_area(&state)?;
        let mut tx = state.partition.begin(TxMode::ReadWrite);
        let old_value = tx.web_storage_get(&area, key)?;
        let removed = tx.web_storage_remove(&area, key)?;
        state.partition.commit(tx)?;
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
        let (_context, area) = self.context_and_area(&state)?;
        let mut tx = state.partition.begin(TxMode::ReadWrite);
        let removed = tx.web_storage_clear(&area)?;
        state.partition.commit(tx)?;
        if removed > 0 {
            self.broadcast_locked(&mut state, None, None, None);
        }
        Ok(removed)
    }

    fn borrow_state(&self) -> Result<std::cell::Ref<'_, State>, WebStorageError> {
        self.runtime
            .state
            .try_borrow()
            .map_err(|_| WebStorageError::StateBusy)
    }

    fn borrow_state_mut(&self) -> Result<std::cell::RefMut<'_, State>, WebStorageError> {
        self.runtime
            .state
            .try_borrow_mut()
            .map_err(|_| WebStorageError::StateBusy)
    }

    fn context_and_area<'state>(
        &self,
        state: &'state State,
    ) -> Result<(&'state ContextState, WebStorageArea), WebStorageError> {
        let context = state
            .contexts
            .get(&self.context)
            .ok_or(WebStorageError::UnknownContext)?;
        let area = area_for(context, self.kind, state.storage_enabled)?;
        Ok((context, area))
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
        let source_traversable = source.traversable;
        let targets: Vec<WebStorageContextId> = state
            .contexts
            .iter()
            .filter_map(|(id, target)| {
                if *id == self.context || target.origin != source_origin {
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

fn area_for(
    context: &ContextState,
    kind: WebStorageKind,
    storage_enabled: bool,
) -> Result<WebStorageArea, WebStorageError> {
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
    let origin = context.origin.serialize();
    match kind {
        WebStorageKind::Local => Ok(WebStorageArea::local(origin.into_bytes())?),
        WebStorageKind::Session => Ok(session_area(context.traversable, &origin)?),
    }
}

fn session_area(traversable: TraversableId, origin: &str) -> Result<WebStorageArea, StorageError> {
    let mut id = Vec::with_capacity(8_usize.saturating_add(1).saturating_add(origin.len()));
    id.extend_from_slice(&traversable.raw().to_be_bytes());
    id.push(0);
    id.extend_from_slice(origin.as_bytes());
    WebStorageArea::session(id)
}
