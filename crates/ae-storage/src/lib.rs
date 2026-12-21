#![forbid(unsafe_code)]

//! `IndexedDB`-shaped object stores, an OPFS-shaped file map, Web Storage areas, and a Cache API,
//! plus `WebCrypto`, a `WebAuthn` ceremony, and HTML structured clone.
//!
//! Spec: Aux Engine SPEC §17. Object stores follow the `IndexedDB` model of
//! records and secondary indexes. Transactions scope reads and writes, key
//! ranges select records and index keys, cursors walk them in either
//! direction, and a versionchange transaction creates or deletes stores and
//! indexes while it holds the database version. Files follow the
//! origin-private file system shape. Cache entries store request and response
//! bytes.
//!
//! Quota failures return [`error::StorageError::QuotaExceeded`] and do not
//! shorten a value to make it fit. This is not a WPT run and it does not claim
//! `IndexedDB` throughput against Chromium.
//!
//! `WebCrypto` covers SHA digests, HMAC, HKDF, PBKDF2, AES-GCM, AES-CBC, AES-CTR,
//! AES-KW, Ed25519, X25519, ECDSA P-256, and RSA-OAEP through `aws-lc-rs`.
//! `WebAuthn` is a ceremony state machine with a software test authenticator,
//! not a platform dialog. `FedCM` returns an identity assertion only after
//! mediation allows it. Device reads stay hidden until the embedder grants them.

use std::collections::BTreeMap;

use ae_base::StoragePartitionId;
use ae_storage_kv::{Snapshot, Store, Transaction};

pub mod crypto;
pub mod devices;
pub mod fedcm;
pub mod quota;
pub mod webauthn;

mod cache;
mod clone;
mod codec;
mod durable;
mod error;
mod idb;
mod idb_cursor;
mod idb_range;
mod idb_tx;
mod opfs;
mod web_storage;

pub use cache::{CacheKey, CacheMatch, CacheRequest, CacheResponse};
pub use clone::{
    ArrayEntry, CloneError, Graph, NodeId, TypedArrayKind, UncloneableKind, ValueNode, deserialize,
    serialize, structured_clone,
};
pub use durable::DurablePartition;
pub use error::StorageError;
pub use idb::{IndexSpec, IndexedRecord};
pub use idb_cursor::{CursorDirection, IndexCursor, IndexEntry, RecordEntry, StoreCursor};
pub use idb_range::IdbKeyRange;
pub use idb_tx::{IdbMode, IdbTransaction};
pub use opfs::{OpfsEntry, OpfsStat, SyncHandle};
pub use quota::{StorageEstimate, StorageManager};
pub use web_storage::{WebStorageArea, WebStorageItem, WebStorageKind, WebStorageSet};

/// How a [`StorageTx`] may use its overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxMode {
    /// Reads the snapshot. Writes fail.
    ReadOnly,
    /// Reads its own writes and can commit them.
    ReadWrite,
}

/// One storage partition. Its key space is not shared with any other partition.
#[derive(Debug)]
pub struct Partition {
    id: StoragePartitionId,
    quota: u64,
    store: Store,
    connections: BTreeMap<String, u32>,
}

/// Immutable view of one committed partition revision.
#[derive(Debug)]
pub struct StorageSnapshot {
    inner: Snapshot,
}

/// Copy-on-write overlay of one partition revision.
#[derive(Debug)]
pub struct StorageTx {
    inner: Transaction,
    quota: u64,
    writable: bool,
    handles: BTreeMap<u64, String>,
    next_handle: u64,
}

impl Partition {
    /// Empty partition with a hard byte cap.
    ///
    /// `quota` counts encoded keys and values. Zero rejects every write that
    /// adds bytes.
    #[must_use]
    pub fn new(id: StoragePartitionId, quota: u64) -> Self {
        Self {
            id,
            quota,
            store: Store::new(),
            connections: BTreeMap::new(),
        }
    }

    /// Partition identifier supplied by the caller.
    #[must_use]
    pub const fn id(&self) -> StoragePartitionId {
        self.id
    }

    /// Hard cap in encoded bytes.
    #[must_use]
    pub const fn quota(&self) -> u64 {
        self.quota
    }

    /// Encoded bytes in the committed revision.
    #[must_use]
    pub const fn used(&self) -> u64 {
        self.store.bytes()
    }

    /// Committed revision.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.store.revision()
    }

    /// Rebuilds a partition from a committed key set.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when `revision` is 0 and `pairs` is not
    /// empty, or [`StorageError::QuotaExceeded`] when the restored bytes exceed `quota`.
    pub fn restore(
        id: StoragePartitionId,
        quota: u64,
        revision: u64,
        pairs: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<Self, StorageError> {
        let store = Store::restore(revision, pairs)?;
        if store.bytes() > quota {
            return Err(StorageError::QuotaExceeded {
                used: store.bytes(),
                quota,
            });
        }
        Ok(Self {
            id,
            quota,
            store,
            connections: BTreeMap::new(),
        })
    }

    /// Read-only view of the committed revision.
    #[must_use]
    pub fn snapshot(&self) -> StorageSnapshot {
        StorageSnapshot {
            inner: self.store.snapshot(),
        }
    }

    /// Overlay of the committed revision.
    #[must_use]
    pub fn begin(&self, mode: TxMode) -> StorageTx {
        StorageTx {
            inner: self.store.snapshot().transaction(),
            quota: self.quota,
            writable: matches!(mode, TxMode::ReadWrite),
            handles: BTreeMap::new(),
            next_handle: 1,
        }
    }

    /// Publishes `transaction` when it is clean or still based on this revision.
    ///
    /// Open sync handles end with the transaction. They are not durable locks.
    ///
    /// # Errors
    /// Returns [`StorageError::Conflict`] when a dirty overlay is stale.
    pub fn commit(&mut self, transaction: StorageTx) -> Result<u64, StorageError> {
        self.store
            .commit(transaction.inner)
            .map_err(StorageError::from)
    }

    /// Drops every committed record and index entry, keeping the identifier
    /// and quota. Returns the number of encoded bytes removed.
    ///
    /// Spec: Storage Standard §5 (clearing an origin's storage after
    /// eviction). Open sync handles and overlays are dropped with the old
    /// revision.
    pub fn evict(&mut self) -> u64 {
        let removed = self.store.bytes();
        self.store = Store::new();
        removed
    }

    /// Registers an open `IndexedDB` connection to `database`.
    ///
    /// An open connection blocks a versionchange transaction or a delete
    /// request until [`Self::close_connection`] drops the last reference.
    /// Spec: W3C `IndexedDB` 3.0 §3.2.4 (versionchange transaction steps and
    /// the `blocked` event).
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownDatabase`] when `database` is absent or
    /// [`StorageError::TooLarge`] when the connection count overflows.
    pub fn open_connection(&mut self, database: &str) -> Result<(), StorageError> {
        let exists = {
            let probe = self.begin(TxMode::ReadOnly);
            probe.database_version(database)?.is_some()
        };
        if !exists {
            return Err(StorageError::UnknownDatabase);
        }
        let count = self.connections.get(database).copied().unwrap_or(0);
        let next = count.checked_add(1).ok_or(StorageError::TooLarge)?;
        self.connections.insert(database.to_owned(), next);
        Ok(())
    }

    /// Drops one open connection to `database`.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] when no connection is open.
    pub fn close_connection(&mut self, database: &str) -> Result<(), StorageError> {
        let Some(count) = self.connections.get(database).copied() else {
            return Err(StorageError::NotFound);
        };
        if count <= 1 {
            self.connections.remove(database);
            return Ok(());
        }
        self.connections.insert(database.to_owned(), count - 1);
        Ok(())
    }

    /// Number of open connections registered for `database`.
    #[must_use]
    pub fn connection_count(&self, database: &str) -> u32 {
        self.connections.get(database).copied().unwrap_or(0)
    }

    /// Deletes `database` when no connection is open.
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.2.4 (`deleteDatabase` request waits while
    /// connections remain open). This synchronous API reports the blocked
    /// state instead of waiting.
    ///
    /// # Errors
    /// Returns [`StorageError::UpgradeBlocked`] when connections are open,
    /// [`StorageError::UnknownDatabase`], or commit errors.
    pub fn delete_database(&mut self, database: &str) -> Result<u64, StorageError> {
        let open = self.connection_count(database);
        if open > 0 {
            return Err(StorageError::UpgradeBlocked { open });
        }
        let mut tx = self.begin(TxMode::ReadWrite);
        tx.delete_database(database)?;
        self.commit(tx)
    }
}

impl StorageSnapshot {
    /// Encoded bytes visible to this snapshot.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.inner.bytes()
    }

    pub(crate) fn read(&self) -> &Snapshot {
        &self.inner
    }

    pub(crate) fn pairs(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.inner.scan(&ae_storage_kv::KeyRange::all()).collect()
    }
}

impl StorageTx {
    /// Encoded bytes, including uncommitted writes.
    #[must_use]
    pub const fn used(&self) -> u64 {
        self.inner.bytes()
    }

    /// Whether writes are allowed.
    #[must_use]
    pub const fn is_writable(&self) -> bool {
        self.writable
    }

    pub(crate) fn read(&self) -> &Transaction {
        &self.inner
    }

    pub(crate) fn base_revision(&self) -> u64 {
        self.inner.base_revision()
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.inner.is_dirty()
    }

    /// Runs `body` on a fork. The overlay changes only when `body` succeeds and
    /// the fork still fits in the quota.
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`], [`StorageError::QuotaExceeded`], or
    /// whatever `body` returns. A quota failure drops the fork.
    pub(crate) fn mutate<T>(
        &mut self,
        body: impl FnOnce(&mut Transaction) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        if !self.writable {
            return Err(StorageError::ReadOnly);
        }
        let mut fork = self.inner.fork();
        let value = body(&mut fork)?;
        if fork.bytes() > self.quota {
            return Err(StorageError::QuotaExceeded {
                used: fork.bytes(),
                quota: self.quota,
            });
        }
        self.inner = fork;
        Ok(value)
    }
}
