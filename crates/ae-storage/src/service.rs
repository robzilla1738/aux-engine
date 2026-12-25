//! Partitioned storage service keyed by `(partition, top-level site, origin, bucket)`.
//!
//! Spec: Storage Standard §4 (storage buckets, `estimate()`) and §5
//! (best-effort LRU eviction, `persist()`), plus Aux Engine SPEC §17.
//!
//! Persistent profiles store a bucket registry in `profile_dir/registry` and
//! one [`DurablePartition`] per bucket under `profile_dir/buckets/<sha256>/`,
//! reusing `ae-storage-kv`'s single durable format throughout. Ephemeral
//! services keep in-memory [`Partition`] buckets with identical isolation and
//! eviction rules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ae_base::{SiteKey, StoragePartitionId};
use ae_storage_kv::{DurableOptions, DurableStore, KeyRange};

use crate::crypto::{DigestAlgorithm, digest_bytes};
use crate::error::StorageError;
use crate::idb_server::IdbServer;
use crate::idb_server::proto as idb;
use crate::quota::StorageEstimate;
use crate::{DurablePartition, Partition, StorageSnapshot, StorageTx, TxMode};

/// Default shared quota for a [`StorageService`] (1 GiB).
pub const DEFAULT_STORAGE_QUOTA: u64 = 1024 * 1024 * 1024;

/// Default storage bucket name (Storage Standard §4.2).
pub const DEFAULT_BUCKET_NAME: &str = "default";

const REGISTRY_DIR: &str = "registry";
const BUCKETS_DIR: &str = "buckets";
const REGISTRY_PREFIX: &[u8] = b"b/";

/// Four-tuple isolation key for one storage bucket.
///
/// Spec: Storage Standard §2–§4 (`(partition, top-level site, origin, bucket)`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StorageBucketKey {
    /// Embedder-assigned storage partition (e.g. profile or incognito session).
    pub partition: StoragePartitionId,
    /// Normalized schemeful top-level site (`scheme://site`).
    pub top_level_site: String,
    /// Serialized document origin.
    pub origin: String,
    /// Bucket name (`"default"` for the default storage bucket).
    pub bucket: String,
}

impl StorageBucketKey {
    /// Constructs a validated bucket key.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] when `origin` or `bucket` is empty
    /// or contains a NUL byte.
    pub fn new(
        partition: StoragePartitionId,
        top_level_site: &SiteKey,
        origin: &str,
        bucket: &str,
    ) -> Result<Self, StorageError> {
        validate_part(origin)?;
        validate_part(bucket)?;
        Ok(Self {
            partition,
            top_level_site: top_level_site.to_string(),
            origin: origin.to_owned(),
            bucket: bucket.to_owned(),
        })
    }

    /// Constructs the `"default"` bucket key for `(partition, top_level_site, origin)`.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] when `origin` is empty or contains NUL.
    pub fn default_bucket(
        partition: StoragePartitionId,
        top_level_site: &SiteKey,
        origin: &str,
    ) -> Result<Self, StorageError> {
        Self::new(partition, top_level_site, origin, DEFAULT_BUCKET_NAME)
    }

    /// Collision-resistant, filesystem-safe directory name (SHA-256 hex).
    #[must_use]
    pub fn storage_dir_name(&self) -> String {
        let mut material = Vec::new();
        material.extend_from_slice(&self.partition.raw().to_be_bytes());
        push_lp(&mut material, self.top_level_site.as_bytes());
        push_lp(&mut material, self.origin.as_bytes());
        push_lp(&mut material, self.bucket.as_bytes());
        let digest = digest_bytes(DigestAlgorithm::Sha256, &material);
        hex_encode(digest.as_bytes())
    }

    fn registry_key(&self) -> Vec<u8> {
        let name = self.storage_dir_name();
        let mut out = Vec::with_capacity(REGISTRY_PREFIX.len() + name.len());
        out.extend_from_slice(REGISTRY_PREFIX);
        out.extend_from_slice(name.as_bytes());
        out
    }
}

/// `IndexedDB` keeps its records in a store of their own beside the bucket's,
/// so the smaller Web Storage allowance does not apply to them. The control
/// character keeps the name apart from any bucket a page can create.
fn idb_bucket(key: &StorageBucketKey) -> StorageBucketKey {
    StorageBucketKey {
        bucket: format!("{}\u{1}idb", key.bucket),
        ..key.clone()
    }
}

#[derive(Debug)]
enum BucketStore {
    Memory(Partition),
    Durable(Box<DurablePartition>),
}

impl BucketStore {
    fn used(&self) -> u64 {
        match self {
            Self::Memory(p) => p.used(),
            Self::Durable(p) => p.used(),
        }
    }

    const fn revision(&self) -> u64 {
        match self {
            Self::Memory(p) => p.revision(),
            Self::Durable(p) => p.revision(),
        }
    }

    fn snapshot(&self) -> StorageSnapshot {
        match self {
            Self::Memory(p) => p.snapshot(),
            Self::Durable(p) => p.snapshot(),
        }
    }

    fn begin(&self, mode: TxMode) -> StorageTx {
        match self {
            Self::Memory(p) => p.begin(mode),
            Self::Durable(p) => p.begin(mode),
        }
    }

    fn commit(&mut self, tx: StorageTx, strict: bool) -> Result<u64, StorageError> {
        match self {
            Self::Memory(p) => p.commit(tx),
            Self::Durable(p) => p.commit_with_durability(tx, strict),
        }
    }

    fn evict(&mut self) -> Result<u64, StorageError> {
        match self {
            Self::Memory(p) => Ok(p.evict()),
            Self::Durable(p) => p.evict(),
        }
    }

    fn sync(&mut self) -> Result<(), StorageError> {
        match self {
            Self::Memory(_) => Ok(()),
            Self::Durable(p) => p.sync(),
        }
    }
}

#[derive(Debug, Clone)]
struct BucketMeta {
    dir_name: String,
    last_used: u64,
    persisted: bool,
    per_bucket_quota: u64,
    cached_usage: u64,
}

#[derive(Debug)]
struct BucketEntry {
    meta: BucketMeta,
    store: Option<BucketStore>,
}

/// Shared storage service managing isolated buckets, shared quota, LRU
/// eviction, `persist()`, and an optional on-disk profile directory.
#[derive(Debug)]
pub struct StorageService {
    total_quota: u64,
    clock: u64,
    profile_dir: Option<PathBuf>,
    registry: Option<DurableStore>,
    buckets: BTreeMap<StorageBucketKey, BucketEntry>,
    idb: IdbServer,
    /// Keys the database server had open when it was last taken out for a
    /// step; a commit made during that step still sees them as in use.
    idb_in_use: std::collections::BTreeSet<StorageBucketKey>,
    /// How many strict commits synchronized the registry.
    #[cfg(test)]
    registry_syncs: u64,
}

impl StorageService {
    /// Creates an ephemeral in-memory storage service.
    #[must_use]
    pub fn in_memory(total_quota: u64) -> Self {
        Self {
            total_quota,
            clock: 0,
            profile_dir: None,
            registry: None,
            buckets: BTreeMap::new(),
            idb: IdbServer::default(),
            idb_in_use: std::collections::BTreeSet::new(),
            #[cfg(test)]
            registry_syncs: 0,
        }
    }

    /// Creates or reopens a persistent storage service rooted at `profile_dir`.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`], [`StorageError::Busy`], or [`StorageError::Io`].
    pub fn open(profile_dir: &Path, total_quota: u64) -> Result<Self, StorageError> {
        std::fs::create_dir_all(profile_dir).map_err(|e| StorageError::Io(e.to_string()))?;
        let buckets_dir = profile_dir.join(BUCKETS_DIR);
        let registry_dir = profile_dir.join(REGISTRY_DIR);
        let registry = if registry_dir.join("data.db").exists() {
            DurableStore::open(&registry_dir)?
        } else if registry_dir.exists() {
            return Err(StorageError::Corrupt);
        } else {
            if buckets_dir.is_dir()
                && std::fs::read_dir(&buckets_dir)
                    .map_err(|e| StorageError::Io(e.to_string()))?
                    .next()
                    .is_some()
            {
                return Err(StorageError::Corrupt);
            }
            DurableStore::create_with_options(&registry_dir, DurableOptions::default())?
        };
        std::fs::create_dir_all(&buckets_dir).map_err(|e| StorageError::Io(e.to_string()))?;

        let mut service = Self {
            total_quota,
            clock: 0,
            profile_dir: Some(profile_dir.to_path_buf()),
            registry: Some(registry),
            buckets: BTreeMap::new(),
            idb: IdbServer::default(),
            idb_in_use: std::collections::BTreeSet::new(),
            #[cfg(test)]
            registry_syncs: 0,
        };
        service.load_registry()?;
        Ok(service)
    }

    /// Shared quota across all buckets in bytes.
    #[must_use]
    pub const fn total_quota(&self) -> u64 {
        self.total_quota
    }

    /// Optional on-disk profile directory.
    #[must_use]
    pub fn profile_dir(&self) -> Option<&Path> {
        self.profile_dir.as_deref()
    }

    /// Total encoded bytes currently attributed across all buckets.
    #[must_use]
    pub fn total_usage(&self) -> u64 {
        self.buckets.values().fold(0u64, |sum, entry| {
            let bytes = entry
                .store
                .as_ref()
                .map_or(entry.meta.cached_usage, BucketStore::used);
            sum.saturating_add(bytes)
        })
    }

    /// Ensures `key` exists with `per_bucket_quota` (creating its durable
    /// store when backed by a profile directory).
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`], [`StorageError::Busy`], or [`StorageError::Io`].
    pub fn ensure_bucket(
        &mut self,
        key: &StorageBucketKey,
        per_bucket_quota: u64,
    ) -> Result<(), StorageError> {
        if let Some(entry) = self.buckets.get_mut(key) {
            if entry.store.is_none() {
                let opened = open_bucket_store(
                    self.profile_dir.as_deref(),
                    key,
                    &entry.meta.dir_name,
                    entry.meta.per_bucket_quota,
                    false,
                )?;
                entry.meta.cached_usage = opened.used();
                entry.store = Some(opened);
            }
            return Ok(());
        }
        let dir_name = key.storage_dir_name();
        if let Some(root) = self.profile_dir.as_deref()
            && root.join(BUCKETS_DIR).join(&dir_name).exists()
        {
            return Err(StorageError::Corrupt);
        }
        let store = open_bucket_store(
            self.profile_dir.as_deref(),
            key,
            &dir_name,
            per_bucket_quota,
            true,
        )?;
        let clock = self.next_clock();
        let meta = BucketMeta {
            dir_name,
            last_used: clock,
            persisted: false,
            per_bucket_quota,
            cached_usage: store.used(),
        };
        self.save_bucket_meta(key, &meta)?;
        self.buckets.insert(
            key.clone(),
            BucketEntry {
                meta,
                store: Some(store),
            },
        );
        Ok(())
    }

    /// Reports whether `key` is already registered in this service.
    #[must_use]
    pub fn contains(&self, key: &StorageBucketKey) -> bool {
        self.buckets.contains_key(key)
    }

    /// Returns a read-only snapshot of `key` if it is already registered,
    /// without creating a new bucket directory on disk.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`], [`StorageError::Busy`], or [`StorageError::Io`].
    pub fn try_snapshot(
        &mut self,
        key: &StorageBucketKey,
    ) -> Result<Option<StorageSnapshot>, StorageError> {
        let Some(entry) = self.buckets.get_mut(key) else {
            // A store directory that the registry does not know is damage, not
            // an empty bucket; never let a fresh database open over it.
            if let Some(root) = self.profile_dir.as_deref()
                && root.join(BUCKETS_DIR).join(key.storage_dir_name()).exists()
            {
                return Err(StorageError::Corrupt);
            }
            return Ok(None);
        };
        if entry.store.is_none() {
            let opened = open_bucket_store(
                self.profile_dir.as_deref(),
                key,
                &entry.meta.dir_name,
                entry.meta.per_bucket_quota,
                false,
            )?;
            entry.meta.cached_usage = opened.used();
            entry.store = Some(opened);
        }
        let store = entry.store.as_ref().ok_or(StorageError::Corrupt)?;
        Ok(Some(store.snapshot()))
    }

    /// Starts a transaction against `key`, creating the bucket if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`], [`StorageError::Busy`], or [`StorageError::Io`].
    pub fn begin(
        &mut self,
        key: &StorageBucketKey,
        mode: TxMode,
        per_bucket_quota: u64,
    ) -> Result<StorageTx, StorageError> {
        self.ensure_bucket(key, per_bucket_quota)?;
        let clock = self.next_clock();
        let (meta_snapshot, tx) = {
            let entry = self
                .buckets
                .get_mut(key)
                .ok_or(StorageError::UnknownOrigin)?;
            entry.meta.last_used = clock;
            let store = entry.store.as_ref().ok_or(StorageError::Corrupt)?;
            (entry.meta.clone(), store.begin(mode))
        };
        if matches!(mode, TxMode::ReadOnly) {
            self.save_bucket_meta(key, &meta_snapshot)?;
        }
        Ok(tx)
    }

    /// Returns a read-only snapshot of `key`, creating the bucket if absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`], [`StorageError::Busy`], or [`StorageError::Io`].
    pub fn snapshot(
        &mut self,
        key: &StorageBucketKey,
        per_bucket_quota: u64,
    ) -> Result<StorageSnapshot, StorageError> {
        self.ensure_bucket(key, per_bucket_quota)?;
        let entry = self.buckets.get(key).ok_or(StorageError::UnknownOrigin)?;
        let store = entry.store.as_ref().ok_or(StorageError::Corrupt)?;
        Ok(store.snapshot())
    }

    /// Commits `tx` into `key`, enforcing the shared quota via deterministic
    /// LRU eviction over non-persisted buckets other than `key`.
    ///
    /// Stale revision conflicts return [`StorageError::Conflict`] before any
    /// bucket is evicted.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`], [`StorageError::Conflict`],
    /// [`StorageError::QuotaExceeded`], or persistence errors.
    pub fn commit(&mut self, key: &StorageBucketKey, tx: StorageTx) -> Result<u64, StorageError> {
        self.commit_with_durability(key, tx, false)
    }

    fn commit_with_durability(
        &mut self,
        key: &StorageBucketKey,
        tx: StorageTx,
        strict: bool,
    ) -> Result<u64, StorageError> {
        let clock = self.next_clock();
        let Some(target) = self.buckets.get(key) else {
            return Err(StorageError::UnknownOrigin);
        };
        let target_store = target.store.as_ref().ok_or(StorageError::Corrupt)?;
        let current_rev = target_store.revision();
        if tx.is_dirty() {
            if tx.base_revision() != current_rev {
                return Err(StorageError::Conflict {
                    base: tx.base_revision(),
                    current: current_rev,
                });
            }
            if current_rev == u64::MAX {
                return Err(StorageError::TooLarge);
            }
        }

        let current_target = target_store.used();
        let other_usage = self.total_usage().saturating_sub(current_target);
        let projected = other_usage.saturating_add(tx.used());
        if projected > self.total_quota {
            let evictable = self
                .buckets
                .iter()
                .filter(|(k, entry)| *k != key && !entry.meta.persisted && !self.bucket_in_use(k))
                .fold(0u64, |acc, (_, entry)| {
                    acc.saturating_add(
                        entry
                            .store
                            .as_ref()
                            .map_or(entry.meta.cached_usage, BucketStore::used),
                    )
                });
            if tx.used() > self.total_quota
                || other_usage
                    .saturating_sub(evictable)
                    .saturating_add(tx.used())
                    > self.total_quota
            {
                return Err(StorageError::QuotaExceeded {
                    used: projected.saturating_sub(evictable),
                    quota: self.total_quota,
                });
            }
            let shortfall = projected - self.total_quota;
            let freed = self.evict_lru_except(key, shortfall)?;
            if other_usage.saturating_sub(freed).saturating_add(tx.used()) > self.total_quota {
                return Err(StorageError::QuotaExceeded {
                    used: projected.saturating_sub(freed),
                    quota: self.total_quota,
                });
            }
        }

        let entry = self
            .buckets
            .get_mut(key)
            .ok_or(StorageError::UnknownOrigin)?;
        let store = entry.store.as_mut().ok_or(StorageError::Corrupt)?;
        let rev = store.commit(tx, strict)?;
        entry.meta.last_used = clock;
        entry.meta.cached_usage = store.used();
        let meta_snapshot = entry.meta.clone();
        self.save_bucket_meta(key, &meta_snapshot)?;
        if strict && let Some(registry) = self.registry.as_mut() {
            registry.sync()?;
            #[cfg(test)]
            {
                self.registry_syncs = self.registry_syncs.saturating_add(1);
            }
        }
        Ok(rev)
    }

    /// Runs `IndexedDB` commands from one page against the databases of `key`
    /// and returns the events waiting for that page. The caller fixes `key`;
    /// nothing in a command can name another.
    pub fn idb(
        &mut self,
        key: &StorageBucketKey,
        client: u64,
        commands: Vec<idb::Command>,
    ) -> Vec<idb::Event> {
        let (mut events, mut more) = self.idb_step(key, client, commands);
        while more {
            let (next, again) = self.idb_step(key, client, Vec::new());
            events.extend(next);
            more = again;
        }
        events
    }

    /// [`Self::idb`] taking no more results at once than the server holds for a
    /// page. The flag says that more are waiting.
    pub fn idb_step(
        &mut self,
        key: &StorageBucketKey,
        client: u64,
        commands: Vec<idb::Command>,
    ) -> (Vec<idb::Event>, bool) {
        self.idb_in_use = self.idb.in_use_keys();
        let mut server = std::mem::take(&mut self.idb);
        server.submit(self, key, client, commands);
        let events = server.take(client);
        server.resume(self, client);
        let more = server.has_events(client);
        self.idb = server;
        self.idb_in_use.clear();
        (events, more)
    }

    /// Whether events wait for `client`.
    #[must_use]
    pub fn idb_has_events(&self, client: u64) -> bool {
        self.idb.has_events(client)
    }

    /// [`Self::idb`] leaving the events queued for a later call.
    pub fn idb_submit(&mut self, key: &StorageBucketKey, client: u64, commands: Vec<idb::Command>) {
        self.idb_in_use = self.idb.in_use_keys();
        let mut server = std::mem::take(&mut self.idb);
        server.submit(self, key, client, commands);
        self.idb = server;
        self.idb_in_use.clear();
    }

    /// Bounds what one renderer process's pages can make the server hold.
    pub fn set_idb_limits(&mut self, limits: crate::IdbLimits) {
        self.idb.set_limits(limits);
    }

    /// Committed `IndexedDB` data of `key`; empty if nothing was ever written.
    pub(crate) fn idb_snapshot(
        &mut self,
        key: &StorageBucketKey,
    ) -> Result<ae_storage_kv::Snapshot, StorageError> {
        Ok(match self.try_snapshot(&idb_bucket(key))? {
            Some(snapshot) => snapshot.into_kv(),
            None => ae_storage_kv::Store::new().snapshot(),
        })
    }

    /// Writes one `IndexedDB` transaction's changes in a single commit.
    pub(crate) fn idb_commit(
        &mut self,
        key: &StorageBucketKey,
        writes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
        strict: bool,
    ) -> Result<(), StorageError> {
        let bucket = idb_bucket(key);
        let mut tx = self.begin(&bucket, TxMode::ReadWrite, self.total_quota)?;
        tx.apply(writes)?;
        self.commit_with_durability(&bucket, tx, strict)?;
        self.protect_databases(key)
    }

    /// Flushes and reclaims a persistent database bucket's unused disk.
    pub(crate) fn idb_compact(&mut self, key: &StorageBucketKey) -> Result<(), StorageError> {
        let bucket = idb_bucket(key);
        let Some(entry) = self.buckets.get_mut(&bucket) else {
            return Ok(());
        };
        if let Some(BucketStore::Durable(partition)) = entry.store.as_mut() {
            partition.compact()?;
        }
        Ok(())
    }

    /// A persisted bucket's databases are persisted with it.
    fn protect_databases(&mut self, key: &StorageBucketKey) -> Result<(), StorageError> {
        if !self
            .buckets
            .get(key)
            .is_some_and(|entry| entry.meta.persisted)
        {
            return Ok(());
        }
        let databases = idb_bucket(key);
        let Some(entry) = self.buckets.get_mut(&databases) else {
            return Ok(());
        };
        if entry.meta.persisted {
            return Ok(());
        }
        entry.meta.persisted = true;
        let meta = entry.meta.clone();
        self.save_bucket_meta(&databases, &meta)
    }

    /// Returns usage and shared quota for `key` (`navigator.storage.estimate()`).
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] when `key` has not been created.
    pub fn estimate(&self, key: &StorageBucketKey) -> Result<StorageEstimate, StorageError> {
        let entry = self.buckets.get(key).ok_or(StorageError::UnknownOrigin)?;
        let used = |entry: &BucketEntry| {
            entry
                .store
                .as_ref()
                .map_or(entry.meta.cached_usage, BucketStore::used)
        };
        let databases = self.buckets.get(&idb_bucket(key)).map_or(0, used);
        let usage = used(entry).saturating_add(databases);
        Ok(StorageEstimate {
            usage,
            quota: self.total_quota,
        })
    }

    /// Marks `key` as persisted, exempting it from automatic LRU eviction.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] or persistence errors.
    pub fn persist(&mut self, key: &StorageBucketKey) -> Result<bool, StorageError> {
        let entry = self
            .buckets
            .get_mut(key)
            .ok_or(StorageError::UnknownOrigin)?;
        entry.meta.persisted = true;
        let meta_snapshot = entry.meta.clone();
        self.save_bucket_meta(key, &meta_snapshot)?;
        self.protect_databases(key)?;
        Ok(true)
    }

    /// Reports whether `key` is marked persisted.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] when `key` is unregistered.
    pub fn is_persisted(&self, key: &StorageBucketKey) -> Result<bool, StorageError> {
        self.buckets
            .get(key)
            .map(|entry| entry.meta.persisted)
            .ok_or(StorageError::UnknownOrigin)
    }

    /// Explicitly clears `key` even when persisted. Returns bytes removed.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] or persistence errors.
    pub fn clear_bucket(&mut self, key: &StorageBucketKey) -> Result<u64, StorageError> {
        let profile_dir = self.profile_dir.clone();
        let entry = self
            .buckets
            .get_mut(key)
            .ok_or(StorageError::UnknownOrigin)?;
        if entry.store.is_none() {
            let opened = open_bucket_store(
                profile_dir.as_deref(),
                key,
                &entry.meta.dir_name,
                entry.meta.per_bucket_quota,
                false,
            )?;
            entry.store = Some(opened);
        }
        let store = entry.store.as_mut().ok_or(StorageError::Corrupt)?;
        let removed = store.evict()?;
        entry.meta.cached_usage = 0;
        let meta_snapshot = entry.meta.clone();
        self.save_bucket_meta(key, &meta_snapshot)?;
        let databases = idb_bucket(key);
        if self.buckets.contains_key(&databases) {
            return Ok(removed.saturating_add(self.clear_bucket(&databases)?));
        }
        Ok(removed)
    }

    /// Clears every bucket belonging to `partition`. Returns bytes removed.
    ///
    /// # Errors
    /// Returns persistence errors.
    pub fn clear_partition(&mut self, partition: StoragePartitionId) -> Result<u64, StorageError> {
        let keys: Vec<StorageBucketKey> = self
            .buckets
            .keys()
            .filter(|k| k.partition == partition)
            .cloned()
            .collect();
        let mut removed = 0u64;
        for key in keys {
            removed = removed.saturating_add(self.clear_bucket(&key)?);
        }
        Ok(removed)
    }

    /// Clears every bucket matching `origin` across partitions/sites.
    ///
    /// # Errors
    /// Returns persistence errors.
    pub fn clear_origin(&mut self, origin: &str) -> Result<u64, StorageError> {
        let keys: Vec<StorageBucketKey> = self
            .buckets
            .keys()
            .filter(|k| k.origin == origin)
            .cloned()
            .collect();
        let mut removed = 0u64;
        for key in keys {
            removed = removed.saturating_add(self.clear_bucket(&key)?);
        }
        Ok(removed)
    }

    /// Flushes all open durable buckets and the profile registry to disk.
    ///
    /// # Errors
    /// Returns [`StorageError::Io`].
    pub fn sync_all(&mut self) -> Result<(), StorageError> {
        for entry in self.buckets.values_mut() {
            if let Some(store) = entry.store.as_mut() {
                store.sync()?;
            }
        }
        if let Some(registry) = self.registry.as_mut() {
            registry.sync()?;
        }
        Ok(())
    }

    /// Whether a bucket is held by an open connection or live transaction.
    /// A bucket's `IndexedDB` data is held by the same origin's server place.
    fn bucket_in_use(&self, key: &StorageBucketKey) -> bool {
        if self.idb_in_use.contains(key) || self.idb.in_use(key) {
            return true;
        }
        key.bucket.strip_suffix("\u{1}idb").is_some_and(|bucket| {
            let base = StorageBucketKey {
                bucket: bucket.to_owned(),
                ..key.clone()
            };
            self.idb_in_use.contains(&base) || self.idb.in_use(&base)
        })
    }

    fn evict_lru_except(
        &mut self,
        target: &StorageBucketKey,
        shortfall: u64,
    ) -> Result<u64, StorageError> {
        let mut candidates: Vec<(u64, StorageBucketKey)> = self
            .buckets
            .iter()
            .filter(|(k, entry)| *k != target && !entry.meta.persisted && !self.bucket_in_use(k))
            .map(|(k, entry)| (entry.meta.last_used, k.clone()))
            .collect();
        candidates.sort();
        let mut freed = 0u64;
        for (_, key) in candidates {
            if freed >= shortfall {
                break;
            }
            freed = freed.saturating_add(self.clear_bucket(&key)?);
        }
        Ok(freed)
    }

    fn load_registry(&mut self) -> Result<(), StorageError> {
        let Some(registry) = self.registry.as_ref() else {
            return Ok(());
        };
        let snap = registry.snapshot();
        for (raw_key, raw_val) in snap.scan(&KeyRange::all()) {
            if !raw_key.starts_with(REGISTRY_PREFIX) {
                continue;
            }
            let (bucket_key, meta) = decode_registry_entry(&raw_val)?;
            if meta.last_used > self.clock {
                self.clock = meta.last_used;
            }
            self.buckets
                .insert(bucket_key, BucketEntry { meta, store: None });
        }
        Ok(())
    }

    fn save_bucket_meta(
        &mut self,
        key: &StorageBucketKey,
        meta: &BucketMeta,
    ) -> Result<(), StorageError> {
        let Some(registry) = self.registry.as_mut() else {
            return Ok(());
        };
        let encoded = encode_registry_entry(key, meta)?;
        let mut tx = registry.transaction();
        tx.insert(&key.registry_key(), &encoded)?;
        registry.commit(tx)?;
        Ok(())
    }

    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1);
        self.clock
    }
}

fn open_bucket_store(
    profile_dir: Option<&Path>,
    key: &StorageBucketKey,
    dir_name: &str,
    per_bucket_quota: u64,
    create: bool,
) -> Result<BucketStore, StorageError> {
    let Some(root) = profile_dir else {
        return Ok(BucketStore::Memory(Partition::new(
            key.partition,
            per_bucket_quota,
        )));
    };
    let dir = root.join(BUCKETS_DIR).join(dir_name);
    let partition = if dir.join("data.db").exists() {
        DurablePartition::open(&dir)?
    } else if dir.exists() || !create {
        return Err(StorageError::Corrupt);
    } else {
        DurablePartition::create(&dir, key.partition, per_bucket_quota)?
    };
    Ok(BucketStore::Durable(Box::new(partition)))
}

fn encode_registry_entry(
    key: &StorageBucketKey,
    meta: &BucketMeta,
) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::new();
    out.extend_from_slice(&key.partition.raw().to_le_bytes());
    out.extend_from_slice(&meta.last_used.to_le_bytes());
    out.extend_from_slice(&meta.per_bucket_quota.to_le_bytes());
    out.extend_from_slice(&meta.cached_usage.to_le_bytes());
    out.push(u8::from(meta.persisted));
    push_str(&mut out, &meta.dir_name)?;
    push_str(&mut out, &key.top_level_site)?;
    push_str(&mut out, &key.origin)?;
    push_str(&mut out, &key.bucket)?;
    Ok(out)
}

fn decode_registry_entry(bytes: &[u8]) -> Result<(StorageBucketKey, BucketMeta), StorageError> {
    let partition = StoragePartitionId::new(read_u64(bytes, 0)?);
    let last_used = read_u64(bytes, 8)?;
    let per_bucket_quota = read_u64(bytes, 16)?;
    let cached_usage = read_u64(bytes, 24)?;
    let persisted = match bytes.get(32).copied().ok_or(StorageError::Corrupt)? {
        0 => false,
        1 => true,
        _ => return Err(StorageError::Corrupt),
    };
    let rest = bytes.get(33..).ok_or(StorageError::Corrupt)?;
    let (dir_name, rest) = read_str(rest)?;
    if !is_sha256_hex(&dir_name) {
        return Err(StorageError::Corrupt);
    }
    let (top_level_site, rest) = read_str(rest)?;
    let (origin, rest) = read_str(rest)?;
    let (bucket, rest) = read_str(rest)?;
    if !rest.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok((
        StorageBucketKey {
            partition,
            top_level_site,
            origin,
            bucket,
        },
        BucketMeta {
            dir_name,
            last_used,
            persisted,
            per_bucket_quota,
            cached_usage,
        },
    ))
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn validate_part(s: &str) -> Result<(), StorageError> {
    if s.is_empty() || s.as_bytes().contains(&0) {
        return Err(StorageError::InvalidName);
    }
    Ok(())
}

fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

fn push_str(out: &mut Vec<u8>, s: &str) -> Result<(), StorageError> {
    let len = u32::try_from(s.len()).map_err(|_| StorageError::TooLarge)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn read_u64(bytes: &[u8], off: usize) -> Result<u64, StorageError> {
    let end = off.checked_add(8).ok_or(StorageError::Corrupt)?;
    let slice = bytes.get(off..end).ok_or(StorageError::Corrupt)?;
    Ok(u64::from_le_bytes(
        slice.try_into().map_err(|_| StorageError::Corrupt)?,
    ))
}

fn read_str(bytes: &[u8]) -> Result<(String, &[u8]), StorageError> {
    let len_bytes: [u8; 4] = bytes
        .get(0..4)
        .ok_or(StorageError::Corrupt)?
        .try_into()
        .map_err(|_| StorageError::Corrupt)?;
    let len = usize::try_from(u32::from_le_bytes(len_bytes)).map_err(|_| StorageError::Corrupt)?;
    let rest = bytes.get(4..).ok_or(StorageError::Corrupt)?;
    let (data, tail) = rest.split_at_checked(len).ok_or(StorageError::Corrupt)?;
    let s = std::str::from_utf8(data).map_err(|_| StorageError::Corrupt)?;
    Ok((s.to_owned(), tail))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::WebStorageArea;

    static NEXT: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let ticks = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            Self(std::env::temp_dir().join(format!(
                "ae-storage-service-{label}-{}-{}-{ticks}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn key(
        partition: u64,
        site: &str,
        origin: &str,
        bucket: &str,
    ) -> Result<StorageBucketKey, StorageError> {
        let site_key = SiteKey::new("https", site).map_err(|_| StorageError::InvalidName)?;
        StorageBucketKey::new(
            StoragePartitionId::new(partition),
            &site_key,
            origin,
            bucket,
        )
    }

    #[test]
    fn isolates_partition_top_level_site_origin_and_bucket() -> Result<(), StorageError> {
        let dir = TempDir::new("iso");
        let mut svc = StorageService::open(&dir.0, 1024 * 1024)?;
        let area = WebStorageArea::local(b"default".to_vec())?;

        // Same third-party origin embedded in two different top-level sites.
        let k_site_a = key(1, "site-a.example", "https://tracker.example", "default")?;
        let k_site_b = key(1, "site-b.example", "https://tracker.example", "default")?;
        let k_part_2 = key(2, "site-a.example", "https://tracker.example", "default")?;
        let k_bucket_2 = key(1, "site-a.example", "https://tracker.example", "cache-v2")?;

        for (bucket, value) in [
            (&k_site_a, "from-a"),
            (&k_site_b, "from-b"),
            (&k_part_2, "from-p2"),
            (&k_bucket_2, "from-b2"),
        ] {
            let mut tx = svc.begin(bucket, TxMode::ReadWrite, 64 * 1024)?;
            let val: Vec<u16> = value.encode_utf16().collect();
            let k_u16: Vec<u16> = "token".encode_utf16().collect();
            tx.web_storage_set_with_quota(&area, &k_u16, &val, 64 * 1024)?;
            svc.commit(bucket, tx)?;
        }
        svc.sync_all()?;
        drop(svc);

        let mut reopened = StorageService::open(&dir.0, 1024 * 1024)?;
        let k_u16: Vec<u16> = "token".encode_utf16().collect();
        for (bucket, expected) in [
            (&k_site_a, "from-a"),
            (&k_site_b, "from-b"),
            (&k_part_2, "from-p2"),
            (&k_bucket_2, "from-b2"),
        ] {
            let snap = reopened.snapshot(bucket, 64 * 1024)?;
            let got = snap.web_storage_get(&area, &k_u16)?;
            assert_eq!(got, Some(expected.encode_utf16().collect()));
        }
        Ok(())
    }

    #[test]
    fn persists_metadata_evicts_lru_best_effort_and_protects_persisted() -> Result<(), StorageError>
    {
        let dir = TempDir::new("evict");
        let mut svc = StorageService::open(&dir.0, 2_000)?;
        let area = WebStorageArea::local(b"default".to_vec())?;
        let ka = key(1, "a.example", "https://a.example", "default")?;
        let kb = key(1, "b.example", "https://b.example", "default")?;
        let kc = key(1, "c.example", "https://c.example", "default")?;
        let kd = key(1, "d.example", "https://d.example", "default")?;

        let write_str = |svc: &mut StorageService,
                         k: &StorageBucketKey,
                         val: &str|
         -> Result<u64, StorageError> {
            let mut tx = svc.begin(k, TxMode::ReadWrite, 10_000)?;
            tx.web_storage_set_with_quota(
                &area,
                &"v".encode_utf16().collect::<Vec<_>>(),
                &val.encode_utf16().collect::<Vec<_>>(),
                10_000,
            )?;
            svc.commit(k, tx)
        };

        write_str(&mut svc, &ka, &"a".repeat(250))?;
        write_str(&mut svc, &kb, &"b".repeat(250))?;
        write_str(&mut svc, &kc, &"c".repeat(250))?;
        svc.persist(&kc)?;
        // Read-touch ka so kb becomes LRU across restart even when a fourth bucket writes.
        let _ = svc.begin(&ka, TxMode::ReadOnly, 10_000)?;
        svc.sync_all()?;
        drop(svc);

        let mut reopened = StorageService::open(&dir.0, 2_000)?;
        assert!(reopened.is_persisted(&kc)?);
        assert!(!reopened.is_persisted(&kb)?);

        // Write to fourth bucket kd forcing eviction of best-effort kb while keeping
        // read-touched ka and persisted kc intact.
        write_str(&mut reopened, &kd, &"x".repeat(250))?;
        assert_eq!(reopened.estimate(&kb)?.usage, 0);
        assert!(reopened.estimate(&ka)?.usage > 0);
        assert!(reopened.estimate(&kc)?.usage > 0);
        assert!(reopened.estimate(&kd)?.usage > 0);
        assert_eq!(reopened.estimate(&kd)?.quota, 2_000);
        Ok(())
    }

    #[test]
    fn unsatisfiable_commit_returns_quota_exceeded_without_evicting_other_buckets()
    -> Result<(), StorageError> {
        let dir = TempDir::new("atomic-quota");
        let mut svc = StorageService::open(&dir.0, 2_000)?;
        let area = WebStorageArea::local(b"default".to_vec())?;
        let ka = key(1, "a.example", "https://a.example", "default")?;
        let kb = key(1, "b.example", "https://b.example", "default")?;
        let kc = key(1, "c.example", "https://c.example", "default")?;
        let kd = key(1, "d.example", "https://d.example", "default")?;

        let write_str = |svc: &mut StorageService,
                         k: &StorageBucketKey,
                         val: &str|
         -> Result<u64, StorageError> {
            let mut tx = svc.begin(k, TxMode::ReadWrite, 10_000)?;
            tx.web_storage_set_with_quota(
                &area,
                &"v".encode_utf16().collect::<Vec<_>>(),
                &val.encode_utf16().collect::<Vec<_>>(),
                10_000,
            )?;
            svc.commit(k, tx)
        };

        write_str(&mut svc, &ka, &"a".repeat(200))?;
        write_str(&mut svc, &kb, &"b".repeat(200))?;
        let a_before = svc.estimate(&ka)?.usage;
        let b_before = svc.estimate(&kb)?.usage;

        // Case 1: single transaction alone exceeds total_quota.
        let err = write_str(&mut svc, &kc, &"z".repeat(1_200));
        assert!(matches!(err, Err(StorageError::QuotaExceeded { .. })));
        assert_eq!(svc.estimate(&ka)?.usage, a_before);
        assert_eq!(svc.estimate(&kb)?.usage, b_before);

        // Case 2: transaction fits under total_quota alone, but persisted buckets leave
        // insufficient headroom even after counting all evictable best-effort bytes.
        svc.persist(&ka)?;
        let err = write_str(&mut svc, &kd, &"p".repeat(800));
        assert!(matches!(err, Err(StorageError::QuotaExceeded { .. })));
        assert_eq!(svc.estimate(&ka)?.usage, a_before);
        assert_eq!(svc.estimate(&kb)?.usage, b_before);
        Ok(())
    }
    #[test]
    fn missing_profile_files_are_reported_as_corrupt() -> Result<(), StorageError> {
        let write_one = |svc: &mut StorageService| -> Result<(), StorageError> {
            let area = WebStorageArea::local(b"default".to_vec())?;
            let k = key(1, "a.example", "https://a.example", "default")?;
            let mut tx = svc.begin(&k, TxMode::ReadWrite, 64 * 1024)?;
            tx.web_storage_set_with_quota(
                &area,
                &"v".encode_utf16().collect::<Vec<_>>(),
                &"value".encode_utf16().collect::<Vec<_>>(),
                64 * 1024,
            )?;
            svc.commit(&k, tx)?;
            svc.sync_all()
        };

        // A registry directory without its data file is damage.
        let dir_a = TempDir::new("missing-registry-data");
        let mut svc = StorageService::open(&dir_a.0, 1024 * 1024)?;
        write_one(&mut svc)?;
        drop(svc);
        fs::remove_file(dir_a.0.join(REGISTRY_DIR).join("data.db"))
            .map_err(|e| StorageError::Io(e.to_string()))?;
        assert!(matches!(
            StorageService::open(&dir_a.0, 1024 * 1024),
            Err(StorageError::Corrupt)
        ));

        // A missing registry next to existing buckets is damage.
        let dir_b = TempDir::new("missing-registry");
        let mut svc = StorageService::open(&dir_b.0, 1024 * 1024)?;
        write_one(&mut svc)?;
        drop(svc);
        fs::remove_dir_all(dir_b.0.join(REGISTRY_DIR))
            .map_err(|e| StorageError::Io(e.to_string()))?;
        assert!(matches!(
            StorageService::open(&dir_b.0, 1024 * 1024),
            Err(StorageError::Corrupt)
        ));

        // A bucket directory whose data file disappeared reports corrupt when
        // opened, instead of becoming an empty bucket.
        let dir_c = TempDir::new("missing-bucket-data");
        let mut svc = StorageService::open(&dir_c.0, 1024 * 1024)?;
        write_one(&mut svc)?;
        drop(svc);
        let bucket = key(1, "a.example", "https://a.example", "default")?;
        let bucket_dir = dir_c.0.join(BUCKETS_DIR).join(bucket.storage_dir_name());
        fs::remove_file(bucket_dir.join("data.db")).map_err(|e| StorageError::Io(e.to_string()))?;
        let mut reopened = StorageService::open(&dir_c.0, 1024 * 1024)?;
        assert!(matches!(
            reopened.try_snapshot(&bucket),
            Err(StorageError::Corrupt)
        ));
        Ok(())
    }
    #[test]
    fn a_strict_database_transaction_syncs_the_registry() -> Result<(), StorageError> {
        use crate::idb::{Command, Durability, Mode, Op};

        let dir = TempDir::new("strict-db");
        let mut svc = StorageService::open(&dir.0, 1024 * 1024)?;
        let key = key(1, "a.example", "https://a.example", "default")?;
        let db_name: Vec<u16> = "db".encode_utf16().collect();
        let store_name: Vec<u16> = "s".encode_utf16().collect();
        let (events, _) = svc.idb_step(
            &key,
            1,
            vec![Command::Open {
                request: 1,
                connection: 2,
                upgrade: 3,
                name: db_name,
                version: Some(1),
            }],
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, crate::idb::Event::UpgradeNeeded { .. }))
        );
        let (events, _) = svc.idb_step(
            &key,
            1,
            vec![
                Command::Request {
                    txn: 3,
                    request: 0,
                    op: Op::CreateStore {
                        name: store_name.clone(),
                        key_path: None,
                        auto_increment: false,
                    },
                },
                Command::Commit { txn: 3 },
            ],
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, crate::idb::Event::Opened { .. }))
        );
        let before = svc.registry_syncs;
        let (events, _) = svc.idb_step(
            &key,
            1,
            vec![
                Command::Begin {
                    txn: 4,
                    connection: 2,
                    scope: vec![store_name.clone()],
                    mode: Mode::ReadWrite,
                    durability: Durability::Strict,
                },
                Command::Request {
                    txn: 4,
                    request: 5,
                    op: Op::Put {
                        store: store_name,
                        value: Vec::new(),
                        key: Some(crate::IdbKey::number(1.0)?.encode()?),
                        overwrite: true,
                    },
                },
                Command::Commit { txn: 4 },
            ],
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, crate::idb::Event::Committed { txn: 4 }))
        );
        assert!(svc.registry_syncs > before);
        Ok(())
    }
    #[test]
    fn clear_bucket_keeps_a_blob_for_a_pinned_snapshot() -> Result<(), StorageError> {
        let dir = TempDir::new("clear-pinned");
        let mut svc = StorageService::open(&dir.0, 1024 * 1024)?;
        let key = key(1, "a.example", "https://a.example", "default")?;
        let area = WebStorageArea::local(b"default".to_vec())?;
        let name: Vec<u16> = "k".encode_utf16().collect();
        let value: Vec<u16> = "v".repeat(20_000).encode_utf16().collect();
        let mut tx = svc.begin(&key, TxMode::ReadWrite, 64 * 1024)?;
        tx.web_storage_set_with_quota(&area, &name, &value, 64 * 1024)?;
        svc.commit(&key, tx)?;
        let snapshot = svc.try_snapshot(&key)?.ok_or(StorageError::Corrupt)?;
        svc.clear_bucket(&key)?;
        assert_eq!(snapshot.web_storage_get(&area, &name)?, Some(value));
        Ok(())
    }

    #[test]
    fn a_missing_bucket_directory_is_reported_as_corrupt() -> Result<(), StorageError> {
        let dir = TempDir::new("missing-bucket-dir");
        let mut svc = StorageService::open(&dir.0, 1024 * 1024)?;
        let key = key(1, "a.example", "https://a.example", "default")?;
        let area = WebStorageArea::local(b"default".to_vec())?;
        let mut tx = svc.begin(&key, TxMode::ReadWrite, 64 * 1024)?;
        tx.web_storage_set_with_quota(
            &area,
            &"k".encode_utf16().collect::<Vec<_>>(),
            &"value".encode_utf16().collect::<Vec<_>>(),
            64 * 1024,
        )?;
        svc.commit(&key, tx)?;
        svc.sync_all()?;
        drop(svc);
        let bucket_dir = dir.0.join(BUCKETS_DIR).join(key.storage_dir_name());
        fs::remove_dir_all(&bucket_dir).map_err(|e| StorageError::Io(e.to_string()))?;
        let mut reopened = StorageService::open(&dir.0, 1024 * 1024)?;
        assert!(matches!(
            reopened.try_snapshot(&key),
            Err(StorageError::Corrupt)
        ));
        Ok(())
    }
}
