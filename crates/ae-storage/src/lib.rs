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

pub use cache::{CacheMatch, CacheRequest, CacheResponse};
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
pub use opfs::SyncHandle;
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
        Ok(Self { id, quota, store })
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
