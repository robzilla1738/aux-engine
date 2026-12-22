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
use std::path::Path;

use ae_base::StoragePartitionId;
use ae_storage_kv::{DurableOptions, DurableStore, Snapshot, Store, Transaction};

pub mod crypto;
pub mod devices;
pub mod fedcm;
pub mod quota;
pub mod webauthn;

mod cache;
mod clone;
mod codec;
mod error;
mod idb;
mod idb_bulk;
mod idb_cursor;
mod idb_key;
mod idb_range;
mod idb_tx;
mod opfs;
mod service;
mod web_storage;

pub use cache::{CacheKey, CacheMatch, CacheRequest, CacheResponse};
pub use clone::{
    ArrayEntry, CloneError, Graph, NodeId, TypedArrayKind, UncloneableKind, ValueNode, deserialize,
    serialize, structured_clone,
};
pub use error::StorageError;
pub use idb::{IndexOptions, IndexSpec, IndexedRecord, StoreOptions};
pub use idb_bulk::{BulkProgress, BulkRecord, IdbBulkWriter};
pub use idb_cursor::{CursorDirection, IndexCursor, IndexEntry, RecordEntry, StoreCursor};
pub use idb_key::{
    IdbKey, IdbKeyPath, MAX_KEY_DEPTH, MAX_KEY_GENERATOR_VALUE, convert_value_to_key,
    convert_value_to_multi_entry_keys,
};
pub use idb_range::IdbKeyRange;
pub use idb_tx::{DetachedIdbTx, IdbDurability, IdbMode, IdbTransaction};
pub use opfs::{OpfsEntry, OpfsStat, SyncHandle};
pub use quota::{StorageEstimate, StorageManager};
pub use service::{DEFAULT_BUCKET_NAME, DEFAULT_STORAGE_QUOTA, StorageBucketKey, StorageService};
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
    pub fn bytes(&self) -> u64 {
        self.inner.bytes()
    }

    pub(crate) fn read(&self) -> &Snapshot {
        &self.inner
    }
}

/// Partition backed directly by [`ae_storage_kv::DurableStore`].
///
/// Partition identity and quota live inside the store's double-buffered meta
/// header so there is only one on-disk durability format across `ae-storage`
/// and `ae-storage-kv`.
#[derive(Debug)]
pub struct DurablePartition {
    store: DurableStore,
    id: StoragePartitionId,
    quota: u64,
}

impl DurablePartition {
    /// Creates an empty durable partition.
    ///
    /// # Errors
    /// Returns [`StorageError::AlreadyExists`], [`StorageError::Busy`], or [`StorageError::Io`].
    pub fn create(
        directory: &Path,
        id: StoragePartitionId,
        quota: u64,
    ) -> Result<Self, StorageError> {
        let mut user_meta = Vec::with_capacity(16);
        user_meta.extend_from_slice(&id.raw().to_le_bytes());
        user_meta.extend_from_slice(&quota.to_le_bytes());
        let options = DurableOptions {
            user_meta,
            ..DurableOptions::default()
        };
        let store = DurableStore::create_with_options(directory, options)?;
        Ok(Self { store, id, quota })
    }

    /// Opens an existing durable partition and recovers the last valid
    /// committed prefix.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`], [`StorageError::Busy`],
    /// [`StorageError::Corrupt`], or [`StorageError::Io`].
    pub fn open(directory: &Path) -> Result<Self, StorageError> {
        let store = DurableStore::open(directory)?;
        let meta = store.user_meta();
        if meta.len() != 16 {
            return Err(StorageError::Corrupt);
        }
        let id = u64::from_le_bytes(
            meta.get(0..8)
                .ok_or(StorageError::Corrupt)?
                .try_into()
                .map_err(|_| StorageError::Corrupt)?,
        );
        let quota = u64::from_le_bytes(
            meta.get(8..16)
                .ok_or(StorageError::Corrupt)?
                .try_into()
                .map_err(|_| StorageError::Corrupt)?,
        );
        Ok(Self {
            store,
            id: StoragePartitionId::new(id),
            quota,
        })
    }

    /// Partition identifier stored in the store header.
    #[must_use]
    pub const fn id(&self) -> StoragePartitionId {
        self.id
    }

    /// Hard byte cap stored in the store header.
    #[must_use]
    pub const fn quota(&self) -> u64 {
        self.quota
    }

    /// Committed revision.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.store.revision()
    }

    /// Encoded bytes in the committed revision.
    #[must_use]
    pub fn used(&self) -> u64 {
        self.store.bytes()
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
            inner: self.store.transaction(),
            quota: self.quota,
            writable: matches!(mode, TxMode::ReadWrite),
            handles: BTreeMap::new(),
            next_handle: 1,
        }
    }

    /// Publishes `transaction` through the single `ae-storage-kv` durable log.
    ///
    /// # Errors
    /// Returns [`StorageError::Conflict`], [`StorageError::TooLarge`], or [`StorageError::Io`].
    pub fn commit(&mut self, transaction: StorageTx) -> Result<u64, StorageError> {
        self.store
            .commit(transaction.inner)
            .map_err(StorageError::from)
    }

    /// Flushes any pending relaxed-durability writes to disk.
    ///
    /// # Errors
    /// Returns [`StorageError::Io`].
    pub fn sync(&mut self) -> Result<(), StorageError> {
        self.store.sync().map_err(StorageError::from)
    }

    /// Removes every committed record in this durable partition in one atomic
    /// commit. Returns the encoded bytes removed.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`], [`StorageError::TooLarge`], or [`StorageError::Io`].
    pub fn evict(&mut self) -> Result<u64, StorageError> {
        let removed = self.used();
        let keys: Vec<Vec<u8>> = self
            .store
            .snapshot()
            .scan(&ae_storage_kv::KeyRange::all())
            .map(|(k, _)| k)
            .collect();
        if keys.is_empty() {
            return Ok(0);
        }
        let mut tx = self.store.transaction();
        for key in keys {
            let _ = tx.remove(&key)?;
        }
        self.store.commit(tx)?;
        Ok(removed)
    }
}

impl StorageTx {
    /// Encoded bytes, including uncommitted writes.
    #[must_use]
    pub fn used(&self) -> u64 {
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

#[cfg(test)]
mod durable_partition_tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    static NEXT: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let ticks = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let name = format!(
                "ae-storage-part-{}-{}-{ticks}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            Self(std::env::temp_dir().join(name))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn committed_records_survive_reopen_and_uncommitted_ones_do_not() -> Result<(), StorageError> {
        let dir = TempDir::new();
        let durable = DurablePartition::create(&dir.0, StoragePartitionId::new(7), 8_192)?;
        let mut tx = durable.begin(TxMode::ReadWrite);
        tx.create_database("books")?;
        tx.create_store("books", "shelf", &[])?;
        tx.put_record("books", "shelf", b"a", b"first", &[])?;
        drop(tx);
        drop(durable);

        let reopened = DurablePartition::open(&dir.0)?;
        assert_eq!(reopened.revision(), 0);
        assert_eq!(reopened.id().raw(), 7);
        drop(reopened);

        let kept = dir.0.join("kept");
        let mut durable = DurablePartition::create(&kept, StoragePartitionId::new(7), 8_192)?;
        let mut tx = durable.begin(TxMode::ReadWrite);
        tx.create_database("books")?;
        tx.create_store("books", "shelf", &[])?;
        tx.put_record("books", "shelf", b"a", b"first", &[])?;
        durable.commit(tx)?;
        let mut tx = durable.begin(TxMode::ReadWrite);
        tx.put_record("books", "shelf", b"a", b"second", &[])?;
        tx.put_record("books", "shelf", b"b", b"", &[])?;
        let revision = durable.commit(tx)?;
        durable.sync()?;
        drop(durable);

        let opened = DurablePartition::open(&kept)?;
        assert_eq!(opened.revision(), revision);
        assert_eq!(opened.quota(), 8_192);
        let ro = opened.begin(TxMode::ReadOnly);
        assert_eq!(
            ro.get_record("books", "shelf", b"a")?,
            Some(b"second".to_vec())
        );
        assert_eq!(ro.get_record("books", "shelf", b"b")?, Some(Vec::new()));
        Ok(())
    }
}
