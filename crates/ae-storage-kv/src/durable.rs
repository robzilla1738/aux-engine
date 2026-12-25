//! Durable MVCC store v2 backed by a paged copy-on-write B+tree, bounded
//! Clock page cache, checksummed segmented WAL, external blob files, per-store
//! OS locking, group commit, and incremental checkpointing.
//!
//! Spec: Aux Engine SPEC §17 (pure-Rust MVCC storage with durable revisions);
//! W3C `IndexedDB` 3.0 §3.3.1 (`durability` transaction hint: `"relaxed"` is
//! the default matching Chromium; `"strict"` flushes WAL and new blobs with
//! `sync_data` before returning).

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::blob::{self, BLOB_THRESHOLD};
use crate::btree_file::{self, BatchOp, PagedCursor, StoredValue};
use crate::pager::{MAX_USER_META, Meta, PAGE_SIZE, PageAllocator, Pager};
use crate::wal::{self, WalOp, WalWriter};
use crate::{Bound, KeyRange, KvError, Snapshot, Transaction, WriteOp};

const DATA_FILE: &str = "data.db";
const LOCK_FILE: &str = "store.lock";
const DEFAULT_CACHE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_CHECKPOINT_THRESHOLD: usize = 4 * 1024 * 1024;
const DEFAULT_WAL_SEGMENT_BYTES: u64 = 4 * 1024 * 1024;

static NEXT_STORE_NONCE: AtomicU64 = AtomicU64::new(1);

/// Durability guarantee applied when committing a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Durability {
    /// Writes WAL frames to the OS page cache immediately and syncs lazily on
    /// checkpoint, [`DurableStore::sync`], or [`DurableStore::compact`].
    /// Matches Chromium's default `IndexedDB` durability and SQLite
    /// `PRAGMA synchronous=NORMAL`.
    #[default]
    Relaxed,
    /// Flushes WAL frames and newly written blobs with `sync_data()` before
    /// returning, matching SQLite `PRAGMA synchronous=FULL` and `IndexedDB`
    /// `"strict"` transactions.
    Strict,
}

/// Configuration for creating or opening a [`DurableStore`].
#[derive(Debug, Clone)]
pub struct DurableOptions {
    /// Default commit durability when the caller does not override it.
    pub durability: Durability,
    /// Maximum memory budget for the B+tree page cache, in bytes.
    pub cache_bytes: usize,
    /// WAL overlay size that triggers an automatic checkpoint flush.
    pub checkpoint_threshold_bytes: usize,
    /// Target byte size at which the active WAL segment rotates.
    pub wal_segment_bytes: u64,
    /// Optional opaque header bytes (at most 256 bytes) persisted atomically
    /// in the double-buffered meta pages on `create`.
    pub user_meta: Vec<u8>,
}

impl Default for DurableOptions {
    fn default() -> Self {
        Self {
            durability: Durability::Relaxed,
            cache_bytes: DEFAULT_CACHE_BYTES,
            checkpoint_threshold_bytes: DEFAULT_CHECKPOINT_THRESHOLD,
            wal_segment_bytes: DEFAULT_WAL_SEGMENT_BYTES,
            user_meta: Vec::new(),
        }
    }
}

impl DurableOptions {
    fn effective_cache_bytes(&self) -> usize {
        self.cache_bytes.max(PAGE_SIZE * 4)
    }

    fn effective_checkpoint_bytes(&self) -> usize {
        let half_cache = self.effective_cache_bytes() / 2;
        self.checkpoint_threshold_bytes
            .min(half_cache)
            .max(64 * 1024)
    }
}

/// Runtime accounting for a [`DurableStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreStats {
    /// Number of pages currently resident in the bounded page cache.
    pub cached_pages: usize,
    /// Maximum number of pages the cache may hold.
    pub cache_capacity: usize,
    /// Cumulative page cache hits.
    pub cache_hits: u64,
    /// Cumulative page cache misses.
    pub cache_misses: u64,
    /// Total allocated pages in `data.db` (including meta pages 0 and 1).
    pub page_count: u64,
    /// Total bytes across all active WAL segment files.
    pub wal_bytes: u64,
    /// Approximate bytes held in the in-memory uncheckpointed WAL overlay.
    pub wal_overlay_bytes: usize,
    /// Number of checkpoints completed in this handle's lifetime.
    pub checkpoints: u64,
    /// Highest revision durably flushed into `data.db`.
    pub checkpoint_rev: u64,
}

#[derive(Debug, Clone)]
pub(crate) enum OverlayValue {
    Put(StoredValue),
    Delete,
}

pub(crate) type OverlayMap = BTreeMap<Vec<u8>, OverlayValue>;
type BatchList = Vec<(Vec<u8>, BatchOp)>;
type OverlayLayers = Vec<Arc<OverlayMap>>;

/// Immutable MVCC view pinned to one committed revision of a [`DurableStore`].
pub(crate) struct PagedView {
    pub pager: Arc<Pager>,
    pub dir: PathBuf,
    pub revision: u64,
    pub root_page: u64,
    pub tx_id: u64,
    pub logical_bytes: Option<u64>,
    pub base_logical_bytes: u64,
    /// Newer-to-older overlay layers above `root_page`.
    pub layers: Vec<Arc<OverlayMap>>,
}

impl std::fmt::Debug for PagedView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagedView")
            .field("revision", &self.revision)
            .field("root_page", &self.root_page)
            .field("tx_id", &self.tx_id)
            .field("layers", &self.layers.len())
            .finish_non_exhaustive()
    }
}

impl PagedView {
    pub(crate) fn compute_bytes(&self) -> u64 {
        if let Some(known) = self.logical_bytes {
            return known;
        }
        compute_overlay_bytes(
            &self.pager,
            &self.dir,
            self.root_page,
            self.base_logical_bytes,
            &self.layers,
        )
        .unwrap_or(self.base_logical_bytes)
    }

    pub(crate) fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        for layer in &self.layers {
            if let Some(entry) = layer.get(key) {
                return match entry {
                    OverlayValue::Delete => Ok(None),
                    OverlayValue::Put(val) => val.materialize(&self.dir).map(Some),
                };
            }
        }
        btree_file::get(&self.pager, &self.dir, self.root_page, key)
    }

    pub(crate) fn value_len(&self, key: &[u8]) -> Result<Option<u64>, KvError> {
        for layer in &self.layers {
            if let Some(entry) = layer.get(key) {
                return match entry {
                    OverlayValue::Delete => Ok(None),
                    OverlayValue::Put(val) => Ok(Some(val.len_u64())),
                };
            }
        }
        btree_file::get_value_len(&self.pager, &self.dir, self.root_page, key)
    }

    pub(crate) fn scan(&self, range: &KeyRange) -> PagedScan {
        let base = PagedCursor::new(
            Arc::clone(&self.pager),
            self.dir.clone(),
            self.root_page,
            &range.lower,
            range.upper.clone(),
        );
        if self.layers.iter().all(|layer| layer.is_empty()) {
            return PagedScan::Direct(base);
        }
        PagedScan::Merged {
            dir: self.dir.clone(),
            base,
            base_peek: None,
            overlay: LayerMerge {
                layers: self.layers.clone(),
                from: range.lower.clone(),
                upper: range.upper.clone(),
            },
            base_error: None,
        }
    }

    /// The greatest key inside `range` that holds a value.
    ///
    /// Cost is one descent per layer and one in the tree, plus one step per
    /// deletion the overlay holds above the answer.
    pub(crate) fn last(&self, range: &KeyRange) -> Result<Option<crate::Entry>, KvError> {
        let mut upper = range.upper.clone();
        loop {
            let mut best = btree_file::last_key(&self.pager, &self.dir, self.root_page, &upper)?;
            for layer in &self.layers {
                let ceiling = (std::ops::Bound::Unbounded, std_bound(&upper));
                if let Some((key, _)) = layer.range::<[u8], _>(ceiling).next_back()
                    && best.as_ref().is_none_or(|found| found < key)
                {
                    best = Some(key.clone());
                }
            }
            let Some(key) = best.filter(|key| above_lower(key, &range.lower)) else {
                return Ok(None);
            };
            match self.get(&key)? {
                Some(value) => return Ok(Some((key, value))),
                None => upper = Bound::Excluded(key),
            }
        }
    }
}

/// Ordered walk of the union of the overlay layers, newest entry winning.
pub(crate) struct LayerMerge {
    /// Newest first.
    layers: Vec<Arc<OverlayMap>>,
    from: Bound,
    upper: Bound,
}

impl LayerMerge {
    fn peek(&self) -> Option<(&[u8], &OverlayValue)> {
        let mut best: Option<(&Vec<u8>, &OverlayValue)> = None;
        for layer in &self.layers {
            let floor = (std_bound(&self.from), std::ops::Bound::Unbounded);
            if let Some((key, value)) = layer.range::<[u8], _>(floor).next()
                && best.is_none_or(|(found, _)| key < found)
            {
                best = Some((key, value));
            }
        }
        best.filter(|(key, _)| below_upper(key, &self.upper))
            .map(|(key, value)| (key.as_slice(), value))
    }

    fn next(&mut self) -> Option<(Vec<u8>, OverlayValue)> {
        let (key, value) = self.peek().map(|(k, v)| (k.to_vec(), v.clone()))?;
        self.from = Bound::Excluded(key.clone());
        Some((key, value))
    }
}

fn std_bound(bound: &Bound) -> std::ops::Bound<&[u8]> {
    match bound {
        Bound::Unbounded => std::ops::Bound::Unbounded,
        Bound::Included(key) => std::ops::Bound::Included(key.as_slice()),
        Bound::Excluded(key) => std::ops::Bound::Excluded(key.as_slice()),
    }
}

impl Drop for PagedView {
    fn drop(&mut self) {
        self.pager.pinned.unpin(self.tx_id);
    }
}

pub(crate) enum PagedScan {
    Direct(PagedCursor),
    Merged {
        dir: PathBuf,
        base: PagedCursor,
        base_peek: Option<(Vec<u8>, Vec<u8>)>,
        overlay: LayerMerge,
        base_error: Option<KvError>,
    },
}

impl PagedScan {
    pub(crate) fn error(&self) -> Option<&KvError> {
        match self {
            Self::Direct(cursor) => cursor.error(),
            Self::Merged {
                base, base_error, ..
            } => base_error.as_ref().or_else(|| base.error()),
        }
    }
}

impl Iterator for PagedScan {
    type Item = (Vec<u8>, Vec<u8>);

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Direct(cursor) => cursor.next(),
            Self::Merged {
                dir,
                base,
                base_peek,
                overlay,
                base_error,
            } => loop {
                if base_peek.is_none() {
                    *base_peek = base.next();
                }
                let next_overlay = overlay.peek().map(|(key, _)| key.to_vec());
                let order = match (base_peek.as_ref(), next_overlay.as_ref()) {
                    (None, None) => return None,
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (Some((committed, _)), Some(pending)) => committed.cmp(pending),
                };
                if order == std::cmp::Ordering::Less {
                    return base_peek.take();
                }
                if order == std::cmp::Ordering::Equal {
                    let _ = base_peek.take();
                }
                let (key, value) = overlay.next()?;
                if let OverlayValue::Put(value) = value {
                    match value.materialize(dir) {
                        Ok(bytes) => return Some((key, bytes)),
                        Err(error) => {
                            *base_error = Some(error);
                            return None;
                        }
                    }
                }
            },
        }
    }
}

#[derive(Debug)]
struct IncrementalCheckpoint {
    staging_tx_id: u64,
    staging_rev: u64,
    staging_root: u64,
    alloc_page_count: u64,
    alloc_free_head: u64,
    entry_delta: i64,
    byte_delta: i64,
    freed_blobs: Vec<u64>,
    /// Blob ids written in the captured overlay layers and superseded before
    /// reaching the tree; safe to reclaim once WAL and snapshots cover them.
    superseded_blobs: Vec<u64>,
    /// Overlay layers captured when this checkpoint began (newest-to-oldest).
    /// Stay readable until `finish_checkpoint` flips `meta.root_page`.
    captured_layers: Vec<Arc<OverlayMap>>,
    remaining: Vec<(Vec<u8>, BatchOp)>,
}

/// A durable MVCC key-value store owning an exclusive lock on its directory.
#[derive(Debug)]
pub struct DurableStore {
    dir: PathBuf,
    _lock: File,
    pager: Arc<Pager>,
    meta: Meta,
    wal: WalWriter,
    options: DurableOptions,
    revision: u64,
    head_overlay: Arc<OverlayMap>,
    frozen_overlays: Vec<Arc<OverlayMap>>,
    overlay_bytes: usize,
    overlay_dirty_bytes_cache: bool,
    cached_logical_bytes: u64,
    unsynced_blobs: Vec<u64>,
    /// Blob ids written since the last checkpoint was started.
    overlay_blobs: Vec<u64>,
    dead_blobs: VecDeque<(u64, u64)>,
    /// Blobs written and superseded inside the overlay; they never reached a
    /// tree page, so only pinned snapshots can still need them.
    superseded_blobs: VecDeque<(u64, u64)>,
    checkpoints: u64,
    pending_checkpoint: Option<IncrementalCheckpoint>,
    /// True during `open_with_options` replay so checkpoints never truncate or
    /// delete segments while `wal::replay_segments` is still reading them.
    replaying: bool,
}

impl DurableStore {
    /// Creates an empty durable store in `directory` with default options
    /// (relaxed durability matching Chromium, 8 MiB bounded page cache).
    ///
    /// # Errors
    /// Returns [`KvError::AlreadyExists`], [`KvError::Locked`], or [`KvError::Io`].
    pub fn create(directory: &Path) -> Result<Self, KvError> {
        Self::create_with_options(directory, DurableOptions::default())
    }

    /// Creates an empty durable store in `directory` with explicit options.
    ///
    /// # Errors
    /// Returns [`KvError::AlreadyExists`], [`KvError::Locked`],
    /// [`KvError::LengthOverflow`], or [`KvError::Io`].
    pub fn create_with_options(directory: &Path, options: DurableOptions) -> Result<Self, KvError> {
        if options.user_meta.len() > MAX_USER_META {
            return Err(KvError::LengthOverflow);
        }
        fs::create_dir_all(directory).map_err(|error| io_error(&error))?;
        let lock = acquire_store_lock(directory)?;
        let data_path = directory.join(DATA_FILE);
        if data_path.exists() {
            return Err(KvError::AlreadyExists);
        }
        let store_id = generate_store_id();
        let meta = Meta::new(store_id, options.user_meta.clone())?;
        let pager = Arc::new(Pager::create(
            &data_path,
            &meta,
            options.effective_cache_bytes(),
        )?);
        let wal = WalWriter::open_segment(directory, store_id, 1, options.wal_segment_bytes)?;
        sync_dir(directory)?;

        let logical_bytes = meta.logical_bytes;
        Ok(Self {
            dir: directory.to_path_buf(),
            _lock: lock,
            pager,
            meta,
            wal,
            options,
            revision: 0,
            head_overlay: Arc::new(BTreeMap::new()),
            frozen_overlays: Vec::new(),
            overlay_bytes: 0,
            overlay_dirty_bytes_cache: false,
            cached_logical_bytes: logical_bytes,
            unsynced_blobs: Vec::new(),
            overlay_blobs: Vec::new(),
            dead_blobs: VecDeque::new(),
            superseded_blobs: VecDeque::new(),
            checkpoints: 0,
            pending_checkpoint: None,
            replaying: false,
        })
    }

    /// Opens an existing durable store and recovers the last valid committed
    /// prefix with default options.
    ///
    /// # Errors
    /// Returns [`KvError::NotFound`], [`KvError::Locked`], [`KvError::Corrupt`],
    /// or [`KvError::Io`].
    pub fn open(directory: &Path) -> Result<Self, KvError> {
        Self::open_with_options(directory, DurableOptions::default())
    }

    /// Opens an existing durable store with explicit options.
    ///
    /// # Errors
    /// Returns [`KvError::NotFound`], [`KvError::Locked`], [`KvError::Corrupt`],
    /// or [`KvError::Io`].
    pub fn open_with_options(directory: &Path, options: DurableOptions) -> Result<Self, KvError> {
        if !directory.exists() {
            return Err(KvError::NotFound);
        }
        let lock = acquire_store_lock(directory)?;
        let data_path = directory.join(DATA_FILE);
        if !data_path.exists() {
            return Err(KvError::NotFound);
        }
        blob::cleanup_temp_blobs(directory)?;
        let (pager, meta) = Pager::open(&data_path, options.effective_cache_bytes())?;
        let pager = Arc::new(pager);
        let store_id = meta.store_id;
        let checkpoint_rev = meta.wal_checkpoint_rev;
        let min_segment = meta.wal_min_segment;
        let logical_bytes = meta.logical_bytes;
        let ckpt_threshold = options.effective_checkpoint_bytes();

        let mut store = Self {
            dir: directory.to_path_buf(),
            _lock: lock,
            pager,
            meta,
            wal: WalWriter::open_segment(
                directory,
                store_id,
                min_segment.max(1),
                options.wal_segment_bytes,
            )?,
            options,
            revision: checkpoint_rev,
            head_overlay: Arc::new(BTreeMap::new()),
            frozen_overlays: Vec::new(),
            overlay_bytes: 0,
            overlay_dirty_bytes_cache: false,
            cached_logical_bytes: logical_bytes,
            unsynced_blobs: Vec::new(),
            overlay_blobs: Vec::new(),
            dead_blobs: VecDeque::new(),
            superseded_blobs: VecDeque::new(),
            checkpoints: 0,
            pending_checkpoint: None,
            replaying: true,
        };

        let strict = matches!(store.options.durability, Durability::Strict);
        let (active_segment, recovered_rev) = wal::replay_segments(
            directory,
            store_id,
            checkpoint_rev,
            min_segment,
            strict,
            |frame| store.apply_replayed_frame(frame, ckpt_threshold),
        )?;
        store.replaying = false;
        store.revision = recovered_rev;
        if store.overlay_bytes >= ckpt_threshold {
            store.flush_checkpoint_full()?;
        }
        store.wal = WalWriter::open_segment(
            directory,
            store_id,
            active_segment.max(1),
            store.options.wal_segment_bytes,
        )?;
        if store.meta.wal_checkpoint_rev >= store.revision && store.overlay_is_empty() {
            wal::remove_segments_before(directory, active_segment.max(1))?;
            store.wal.reset_empty()?;
            if store.meta.wal_min_segment != active_segment.max(1) {
                store.meta.wal_min_segment = active_segment.max(1);
                store.pager.write_meta(&store.meta)?;
            }
        }
        Ok(store)
    }

    /// Committed revision.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Sum of key and value lengths in the committed revision.
    ///
    /// Computes the exact delta across any uncheckpointed blind writes lazily
    /// on demand so hot blind `insert`/`commit` paths perform zero disk reads.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        if !self.overlay_dirty_bytes_cache {
            return self.cached_logical_bytes;
        }
        self.compute_exact_logical_bytes()
            .unwrap_or(self.cached_logical_bytes)
    }

    /// Opaque header bytes persisted on creation.
    #[must_use]
    pub fn user_meta(&self) -> &[u8] {
        &self.meta.user_meta
    }

    /// Active default durability setting.
    #[must_use]
    pub const fn durability(&self) -> Durability {
        self.options.durability
    }

    /// Updates the default durability setting for subsequent commits.
    pub const fn set_durability(&mut self, durability: Durability) {
        self.options.durability = durability;
    }

    /// Read-only MVCC view pinned to the current committed revision.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.pager.pinned.pin(self.meta.tx_id);
        let layers = self.current_layers();
        let view = Arc::new(PagedView {
            pager: Arc::clone(&self.pager),
            dir: self.dir.clone(),
            revision: self.revision,
            root_page: self.meta.root_page,
            tx_id: self.meta.tx_id,
            logical_bytes: if self.overlay_dirty_bytes_cache {
                None
            } else {
                Some(self.cached_logical_bytes)
            },
            base_logical_bytes: self.meta.logical_bytes,
            layers,
        });
        Snapshot::from_paged(view)
    }

    /// Write overlay based on the current committed revision.
    #[must_use]
    pub fn transaction(&self) -> Transaction {
        self.snapshot().transaction()
    }

    /// Publishes `transaction` using the store's default durability.
    ///
    /// Appends ONLY the transaction's write set to the WAL — never scans the
    /// database or previous snapshot.
    ///
    /// # Errors
    /// Returns [`KvError::Conflict`], [`KvError::LengthOverflow`], or [`KvError::Io`].
    pub fn commit(&mut self, transaction: Transaction) -> Result<u64, KvError> {
        self.commit_with_durability(transaction, self.options.durability)
    }

    /// Publishes `transaction` with an explicit durability override.
    ///
    /// # Errors
    /// Returns [`KvError::Conflict`], [`KvError::LengthOverflow`], or [`KvError::Io`].
    pub fn commit_with_durability(
        &mut self,
        transaction: Transaction,
        durability: Durability,
    ) -> Result<u64, KvError> {
        if !transaction.is_dirty() {
            return Ok(self.revision);
        }
        if transaction.base_revision() != self.revision {
            return Err(KvError::Conflict {
                base: transaction.base_revision(),
                current: self.revision,
            });
        }
        let write_set = transaction.into_write_set();
        let new_rev = self
            .revision
            .checked_add(1)
            .ok_or(KvError::LengthOverflow)?;
        let strict = matches!(durability, Durability::Strict);

        let (wal_ops, new_blob_ids) = self.stage_write_set(write_set, strict)?;
        self.wal.clear_batch();
        self.wal.reserve_batch(estimate_wal_bytes(&wal_ops));
        self.wal.encode_into_batch(new_rev, &wal_ops)?;
        if let Err(error) = self.wal.flush_batch(strict) {
            for id in new_blob_ids {
                let _ = blob::remove_blob(&self.dir, id);
            }
            return Err(error);
        }

        if strict {
            self.unsynced_blobs.clear();
        } else {
            self.unsynced_blobs.extend(new_blob_ids);
        }

        self.record_overlay_ops(wal_ops);
        self.revision = new_rev;
        self.wal.maybe_rotate(strict)?;

        if self.overlay_bytes >= self.options.effective_checkpoint_bytes()
            || self.frozen_overlays.len() >= 8
        {
            self.flush_checkpoint_full()?;
        }
        Ok(new_rev)
    }

    /// Group-commits a batch of transactions with a single WAL write and at
    /// most one `sync_data()` call.
    ///
    /// # Errors
    /// Returns [`KvError::Io`] or [`KvError::LengthOverflow`] when the WAL
    /// batch itself cannot be written; per-transaction stale conflicts are
    /// reported inside the returned vector without aborting valid siblings.
    pub fn commit_batch(
        &mut self,
        transactions: Vec<Transaction>,
        durability: Durability,
    ) -> Result<Vec<Result<u64, KvError>>, KvError> {
        let strict = matches!(durability, Durability::Strict);
        let mut results = Vec::with_capacity(transactions.len());
        let mut staged = Vec::new();
        let mut pending_rev = self.revision;
        let mut batch_blobs = Vec::new();
        self.wal.clear_batch();

        for tx in transactions {
            if !tx.is_dirty() {
                results.push(Ok(pending_rev));
                continue;
            }
            if tx.base_revision() != pending_rev {
                results.push(Err(KvError::Conflict {
                    base: tx.base_revision(),
                    current: pending_rev,
                }));
                continue;
            }
            let Some(next_rev) = pending_rev.checked_add(1) else {
                results.push(Err(KvError::LengthOverflow));
                continue;
            };
            let write_set = tx.into_write_set();
            let (wal_ops, new_blobs) = self.stage_write_set(write_set, strict)?;
            self.wal.reserve_batch(estimate_wal_bytes(&wal_ops));
            self.wal.encode_into_batch(next_rev, &wal_ops)?;
            batch_blobs.extend(new_blobs);
            staged.push(wal_ops);
            pending_rev = next_rev;
            results.push(Ok(next_rev));
        }

        if let Err(error) = self.wal.flush_batch(strict) {
            for id in batch_blobs {
                let _ = blob::remove_blob(&self.dir, id);
            }
            return Err(error);
        }

        if strict {
            self.unsynced_blobs.clear();
        } else {
            self.unsynced_blobs.extend(batch_blobs);
        }
        for wal_ops in staged {
            self.record_overlay_ops(wal_ops);
        }
        self.revision = pending_rev;
        self.wal.maybe_rotate(strict)?;
        if self.overlay_bytes >= self.options.effective_checkpoint_bytes()
            || self.frozen_overlays.len() >= 8
        {
            self.flush_checkpoint_full()?;
        }
        Ok(results)
    }

    /// Flushes any pending relaxed-durability WAL frames and blobs to disk.
    ///
    /// # Errors
    /// Returns [`KvError::Io`].
    pub fn sync(&mut self) -> Result<(), KvError> {
        if !self.unsynced_blobs.is_empty() {
            blob::sync_blob_files(&self.dir, &self.unsynced_blobs)?;
            self.unsynced_blobs.clear();
        }
        self.wal.sync()
    }

    /// Advances an incremental checkpoint by at most `max_ops` keys, returning
    /// the number of keys flushed in this step (0 when already clean).
    ///
    /// # Errors
    /// Returns [`KvError::Corrupt`], [`KvError::LengthOverflow`], or [`KvError::Io`].
    pub fn checkpoint_step(&mut self, max_ops: usize) -> Result<usize, KvError> {
        if max_ops == 0 {
            return Ok(0);
        }
        if self.pending_checkpoint.is_none() {
            if self.overlay_is_empty() {
                return Ok(0);
            }
            self.begin_checkpoint()?;
        }

        let Some(mut state) = self.pending_checkpoint.take() else {
            return Ok(0);
        };
        let take = max_ops.min(state.remaining.len());
        let chunk: Vec<(Vec<u8>, BatchOp)> = state.remaining.drain(0..take).collect();

        let mut temp_meta = self.meta.clone();
        temp_meta.page_count = state.alloc_page_count;
        temp_meta.free_list_head = state.alloc_free_head;
        let mut alloc = PageAllocator::new(&self.pager, &temp_meta, state.staging_tx_id)?;
        let res = btree_file::apply_batch(
            &self.pager,
            &self.dir,
            &mut alloc,
            state.staging_root,
            state.staging_tx_id,
            &mut self.meta.next_blob_id,
            &chunk,
        )?;
        for page_id in &res.freed_pages {
            alloc.free_later(*page_id);
        }
        let (new_page_count, new_free_head) = alloc.finish()?;
        state.staging_root = res.root_page;
        state.alloc_page_count = new_page_count;
        state.alloc_free_head = new_free_head;
        state.entry_delta += res.entry_delta;
        state.byte_delta += res.byte_delta;
        state.freed_blobs.extend(res.freed_blobs);

        if state.remaining.is_empty() {
            self.finish_checkpoint(state)?;
        } else {
            self.pending_checkpoint = Some(state);
        }
        Ok(take)
    }

    /// Checkpoints all pending WAL mutations into `data.db`, syncs metadata,
    /// truncates/removes covered WAL segments, and reclaims dead blobs.
    ///
    /// # Errors
    /// Returns [`KvError::Corrupt`], [`KvError::LengthOverflow`], or [`KvError::Io`].
    pub fn compact(&mut self) -> Result<(), KvError> {
        self.sync()?;
        self.flush_checkpoint_full()?;
        self.reclaim_dead_blobs();
        self.sweep_unreferenced_blobs()
    }

    /// Removes every external blob file the committed tree does not reference.
    /// Only called after a full checkpoint has emptied the overlay and WAL.
    fn sweep_unreferenced_blobs(&mut self) -> Result<(), KvError> {
        if !self.overlay_is_empty() || self.pending_checkpoint.is_some() {
            return Ok(());
        }
        let mut used = std::collections::BTreeSet::new();
        btree_file::collect_blob_ids(&self.pager, self.meta.root_page, &mut used)?;
        if let Some(stale) = self.pager.stale_meta(&self.meta) {
            btree_file::collect_blob_ids(&self.pager, stale.root_page, &mut used)?;
        }
        // Blobs still queued for reclamation may be referenced by pinned
        // snapshot overlays as well as older tree roots.
        used.extend(self.dead_blobs.iter().map(|(_, blob_id)| *blob_id));
        used.extend(self.superseded_blobs.iter().map(|(_, blob_id)| *blob_id));
        used.extend(self.overlay_blobs.iter().copied());
        let root = self.dir.join("blobs");
        if !root.is_dir() {
            return Ok(());
        }
        for bucket in fs::read_dir(&root).map_err(|error| io_error(&error))? {
            let bucket = bucket.map_err(|error| io_error(&error))?;
            let path = bucket.path();
            if !path.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&path).map_err(|error| io_error(&error))? {
                let entry = entry.map_err(|error| io_error(&error))?;
                let file = entry.path();
                let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                let Some(hex) = name.strip_suffix(".blob") else {
                    continue;
                };
                let Ok(id) = u64::from_str_radix(hex, 16) else {
                    continue;
                };
                if !used.contains(&id) {
                    match fs::remove_file(&file) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(io_error(&error)),
                    }
                }
            }
        }
        Ok(())
    }

    /// Bytes currently held across all active WAL segment files.
    ///
    /// # Errors
    /// Returns [`KvError::Io`].
    pub fn wal_bytes(&self) -> Result<u64, KvError> {
        wal::total_wal_bytes(&self.dir)
    }

    /// Bytes currently held in `data.db`.
    ///
    /// # Errors
    /// Returns [`KvError::Io`].
    pub fn snapshot_bytes(&self) -> Result<u64, KvError> {
        self.pager.file_len()
    }

    /// Runtime statistics for cache bounds and checkpoint state.
    ///
    /// # Errors
    /// Returns [`KvError::Io`].
    pub fn stats(&self) -> Result<StoreStats, KvError> {
        let (cached_pages, cache_capacity, cache_hits, cache_misses) = self.pager.cache_stats();
        Ok(StoreStats {
            cached_pages,
            cache_capacity,
            cache_hits,
            cache_misses,
            page_count: self.meta.page_count,
            wal_bytes: self.wal_bytes()?,
            wal_overlay_bytes: self.overlay_bytes,
            checkpoints: self.checkpoints,
            checkpoint_rev: self.meta.wal_checkpoint_rev,
        })
    }

    fn apply_replayed_frame(
        &mut self,
        frame: wal::WalFrame,
        ckpt_threshold: usize,
    ) -> Result<(), KvError> {
        for op in &frame.ops {
            if let WalOp::PutBlob(_, blob_ref) = op
                && blob_ref.id >= self.meta.next_blob_id
            {
                self.meta.next_blob_id =
                    blob_ref.id.checked_add(1).ok_or(KvError::LengthOverflow)?;
            }
        }
        self.record_overlay_ops(frame.ops);
        self.revision = frame.revision;
        if self.overlay_bytes >= ckpt_threshold && !self.overlay_has_large_key() {
            self.flush_checkpoint_full()?;
        }
        Ok(())
    }

    fn overlay_has_large_key(&self) -> bool {
        let large = |m: &OverlayMap| m.keys().any(|k| k.len() > blob::MAX_INLINE_KEY_BYTES);
        large(&self.head_overlay) || self.frozen_overlays.iter().any(|m| large(m))
    }

    fn stage_write_set(
        &mut self,
        write_set: BTreeMap<Vec<u8>, WriteOp>,
        strict: bool,
    ) -> Result<(Vec<WalOp>, Vec<u64>), KvError> {
        let mut ops = Vec::with_capacity(write_set.len());
        let mut blob_ids = Vec::new();
        for (key, op) in write_set {
            match op {
                WriteOp::Delete => ops.push(WalOp::Delete(key)),
                WriteOp::Put(value) => {
                    if value.len() > BLOB_THRESHOLD {
                        let id = self.meta.next_blob_id;
                        self.meta.next_blob_id =
                            id.checked_add(1).ok_or(KvError::LengthOverflow)?;
                        let blob_ref = blob::write_blob(&self.dir, id, &value, strict)?;
                        blob_ids.push(id);
                        ops.push(WalOp::PutBlob(key, blob_ref));
                    } else {
                        ops.push(WalOp::PutInline(key, value));
                    }
                }
            }
        }
        Ok((ops, blob_ids))
    }

    fn record_overlay_ops(&mut self, ops: Vec<WalOp>) {
        if Arc::strong_count(&self.head_overlay) > 1 {
            let previous = std::mem::take(&mut self.head_overlay);
            self.frozen_overlays.push(previous);
        }
        for op in ops {
            let old = match &op {
                WalOp::Delete(key) => self.current_value_len(key),
                // A blind put only needs the old length when the key is already
                // in an uncheckpointed overlay layer. Reading the committed
                // tree here would make every commit walk the B+tree, so leave
                // the logical byte count lazy when the key is new to the
                // overlay.
                WalOp::PutInline(key, _) | WalOp::PutBlob(key, _) => {
                    let (found, old_len) = self.overlay_value_len(key);
                    if found {
                        Ok(old_len)
                    } else {
                        self.overlay_dirty_bytes_cache = true;
                        Ok(None)
                    }
                }
            };
            let (key, value) = match op {
                WalOp::Delete(key) => (key, OverlayValue::Delete),
                WalOp::PutInline(key, value) => {
                    (key, OverlayValue::Put(StoredValue::Inline(value)))
                }
                WalOp::PutBlob(key, blob_ref) => {
                    self.overlay_blobs.push(blob_ref.id);
                    (key, OverlayValue::Put(StoredValue::Blob(blob_ref)))
                }
            };
            let old_len = old
                .as_ref()
                .ok()
                .and_then(|len| *len)
                .map_or(0, |len| usize::try_from(len).unwrap_or(usize::MAX));
            self.account_overlay_op(&key, &value, &old);
            let value_bytes = match &value {
                OverlayValue::Delete => old_len,
                OverlayValue::Put(StoredValue::Inline(bytes)) => bytes.len(),
                OverlayValue::Put(StoredValue::Blob(blob_ref)) => {
                    usize::try_from(blob_ref.len).unwrap_or(usize::MAX)
                }
            };
            self.overlay_bytes = self
                .overlay_bytes
                .saturating_add(key.len())
                .saturating_add(value_bytes)
                .saturating_add(16);
            Arc::make_mut(&mut self.head_overlay).insert(key, value);
        }
    }

    /// Keeps the logical byte count current as one entry is replaced, so reading
    /// it never walks the overlay. A failed lookup leaves the count marked
    /// stale, and [`Self::bytes`] recomputes it.
    fn account_overlay_op(
        &mut self,
        key: &[u8],
        value: &OverlayValue,
        old: &Result<Option<u64>, KvError>,
    ) {
        let Ok(old) = old else {
            self.overlay_dirty_bytes_cache = true;
            return;
        };
        let key_len = u64::try_from(key.len()).unwrap_or(u64::MAX);
        if let Some(old_len) = old {
            self.cached_logical_bytes = self
                .cached_logical_bytes
                .saturating_sub(key_len.saturating_add(*old_len));
        }
        if let OverlayValue::Put(new) = value {
            self.cached_logical_bytes = self
                .cached_logical_bytes
                .saturating_add(key_len.saturating_add(new.len_u64()));
        }
    }

    fn overlay_value_len(&self, key: &[u8]) -> (bool, Option<u64>) {
        let captured = self
            .pending_checkpoint
            .iter()
            .flat_map(|checkpoint| checkpoint.captured_layers.iter());
        let newest_first = std::iter::once(&self.head_overlay)
            .chain(self.frozen_overlays.iter().rev())
            .chain(captured);
        for layer in newest_first {
            if let Some(entry) = layer.get(key) {
                return (
                    true,
                    match entry {
                        OverlayValue::Delete => None,
                        OverlayValue::Put(value) => Some(value.len_u64()),
                    },
                );
            }
        }
        (false, None)
    }

    fn current_value_len(&self, key: &[u8]) -> Result<Option<u64>, KvError> {
        let (found, old_len) = self.overlay_value_len(key);
        if found {
            return Ok(old_len);
        }
        btree_file::get_value_len(&self.pager, &self.dir, self.meta.root_page, key)
    }

    fn overlay_is_empty(&self) -> bool {
        self.head_overlay.is_empty() && self.frozen_overlays.iter().all(|layer| layer.is_empty())
    }

    fn take_overlay_ops(&mut self, keep_captured_layers: bool) -> (BatchList, OverlayLayers) {
        let head = std::mem::take(&mut self.head_overlay);
        let frozen = std::mem::take(&mut self.frozen_overlays);
        self.overlay_bytes = 0;

        if !keep_captured_layers && frozen.is_empty() {
            let map = Arc::unwrap_or_clone(head);
            let ops = map
                .into_iter()
                .map(|(k, v)| (k, overlay_to_batch(v)))
                .collect();
            return (ops, Vec::new());
        }

        let mut merged = BTreeMap::new();
        for layer in &frozen {
            for (k, v) in layer.iter() {
                merged.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in head.iter() {
            merged.insert(k.clone(), v.clone());
        }
        let ops = merged
            .into_iter()
            .map(|(k, v)| (k, overlay_to_batch(v)))
            .collect();
        let captured = if keep_captured_layers {
            let mut layers = Vec::with_capacity(1 + frozen.len());
            layers.push(head);
            for layer in frozen.into_iter().rev() {
                layers.push(layer);
            }
            layers
        } else {
            Vec::new()
        };
        (ops, captured)
    }

    fn begin_checkpoint(&mut self) -> Result<(), KvError> {
        if !self.unsynced_blobs.is_empty() {
            blob::sync_blob_files(&self.dir, &self.unsynced_blobs)?;
            self.unsynced_blobs.clear();
        }
        let (ops, captured_layers) = self.take_overlay_ops(true);
        let next_tx = self
            .meta
            .tx_id
            .checked_add(1)
            .ok_or(KvError::LengthOverflow)?;
        let covered = std::mem::take(&mut self.overlay_blobs);
        let referenced: std::collections::HashSet<u64> = ops
            .iter()
            .filter_map(|(_, op)| match op {
                BatchOp::Put(StoredValue::Blob(blob_ref)) => Some(blob_ref.id),
                _ => None,
            })
            .collect();
        let superseded_blobs = covered
            .into_iter()
            .filter(|id| !referenced.contains(id))
            .collect();
        self.pending_checkpoint = Some(IncrementalCheckpoint {
            staging_tx_id: next_tx,
            staging_rev: self.revision,
            staging_root: self.meta.root_page,
            alloc_page_count: self.meta.page_count,
            alloc_free_head: self.meta.free_list_head,
            entry_delta: 0,
            byte_delta: 0,
            freed_blobs: Vec::new(),
            superseded_blobs,
            captured_layers,
            remaining: ops,
        });
        Ok(())
    }

    fn flush_checkpoint_full(&mut self) -> Result<(), KvError> {
        while self.pending_checkpoint.is_some() || !self.overlay_is_empty() {
            if self.pending_checkpoint.is_none() {
                self.begin_checkpoint()?;
            }
            self.checkpoint_step(usize::MAX)?;
        }
        Ok(())
    }

    fn finish_checkpoint(&mut self, state: IncrementalCheckpoint) -> Result<(), KvError> {
        self.pager.sync_data()?;
        let new_entries = apply_delta(self.meta.entry_count, state.entry_delta)?;
        let new_bytes = apply_delta(self.meta.logical_bytes, state.byte_delta)?;
        let active_seg = self.wal.segment_id();

        let mut next_meta = self.meta.clone();
        next_meta.tx_id = state.staging_tx_id;
        next_meta.root_page = state.staging_root;
        next_meta.page_count = state.alloc_page_count;
        next_meta.free_list_head = state.alloc_free_head;
        next_meta.wal_checkpoint_rev = state.staging_rev;
        if !self.replaying {
            next_meta.wal_min_segment = active_seg;
        }
        next_meta.entry_count = new_entries;
        next_meta.logical_bytes = new_bytes;

        self.pager.write_meta(&next_meta)?;
        self.meta = next_meta;
        self.checkpoints = self.checkpoints.saturating_add(1);

        for blob_id in state.freed_blobs {
            self.dead_blobs.push_back((self.meta.tx_id, blob_id));
        }
        for blob_id in state.superseded_blobs {
            self.superseded_blobs.push_back((self.meta.tx_id, blob_id));
        }

        // Only `state.captured_layers` are dropped; any writes that arrived
        // after this checkpoint began stay live in `head_overlay` /
        // `frozen_overlays` and remain in the WAL until a subsequent pass.
        if self.overlay_is_empty() {
            self.overlay_bytes = 0;
            self.overlay_dirty_bytes_cache = false;
            self.cached_logical_bytes = self.meta.logical_bytes;
        }

        if !self.replaying && state.staging_rev >= self.revision {
            wal::remove_segments_before(&self.dir, active_seg)?;
            self.wal.reset_empty()?;
        }
        self.reclaim_dead_blobs();
        Ok(())
    }

    fn reclaim_dead_blobs(&mut self) {
        // A blob removed from the tree may still be referenced by the
        // alternate meta page (meta.tx_id - 1) or a pinned snapshot; keep it
        // until both are past the checkpoint that freed it.
        let pinned = self.pager.pinned.oldest();
        let safe_tx = self.meta.tx_id.saturating_sub(1).min(pinned);
        while let Some(&(freed_at, blob_id)) = self.dead_blobs.front() {
            if freed_at > safe_tx {
                break;
            }
            self.dead_blobs.pop_front();
            let _ = blob::remove_blob(&self.dir, blob_id);
        }
        // Overlay-superseded blobs were never in a tree root; only pinned
        // snapshot overlays can reference them.
        while let Some(&(freed_at, blob_id)) = self.superseded_blobs.front() {
            if freed_at > pinned {
                break;
            }
            self.superseded_blobs.pop_front();
            let _ = blob::remove_blob(&self.dir, blob_id);
        }
    }

    fn current_layers(&self) -> Vec<Arc<OverlayMap>> {
        let extra = self
            .pending_checkpoint
            .as_ref()
            .map_or(0, |ckpt| ckpt.captured_layers.len());
        let mut layers = Vec::with_capacity(1 + self.frozen_overlays.len() + extra);
        layers.push(Arc::clone(&self.head_overlay));
        for frozen in self.frozen_overlays.iter().rev() {
            layers.push(Arc::clone(frozen));
        }
        if let Some(ckpt) = &self.pending_checkpoint {
            for layer in &ckpt.captured_layers {
                layers.push(Arc::clone(layer));
            }
        }
        layers
    }

    fn compute_exact_logical_bytes(&self) -> Result<u64, KvError> {
        let layers = self.current_layers();
        compute_overlay_bytes(
            &self.pager,
            &self.dir,
            self.meta.root_page,
            self.meta.logical_bytes,
            &layers,
        )
    }
}

fn compute_overlay_bytes(
    pager: &Pager,
    dir: &Path,
    root_page: u64,
    base_logical_bytes: u64,
    layers: &[Arc<OverlayMap>],
) -> Result<u64, KvError> {
    let mut total = i64::try_from(base_logical_bytes).map_err(|_| KvError::LengthOverflow)?;
    let mut seen = BTreeMap::new();
    for layer in layers.iter().rev() {
        for (k, v) in layer.iter() {
            seen.insert(k.as_slice(), v);
        }
    }
    for (key, val) in seen {
        let old = btree_file::get_value_len(pager, dir, root_page, key)?;
        let key_len = i64::try_from(key.len()).map_err(|_| KvError::LengthOverflow)?;
        match (old, val) {
            (None, OverlayValue::Delete) => {}
            (Some(old_len), OverlayValue::Delete) => {
                total -= key_len + i64::try_from(old_len).map_err(|_| KvError::LengthOverflow)?;
            }
            (None, OverlayValue::Put(new_val)) => {
                total += key_len
                    + i64::try_from(new_val.len_u64()).map_err(|_| KvError::LengthOverflow)?;
            }
            (Some(old_len), OverlayValue::Put(new_val)) => {
                total += i64::try_from(new_val.len_u64()).map_err(|_| KvError::LengthOverflow)?
                    - i64::try_from(old_len).map_err(|_| KvError::LengthOverflow)?;
            }
        }
    }
    u64::try_from(total.max(0)).map_err(|_| KvError::Corrupt)
}

/// Thread-safe handle sharing one [`DurableStore`] with leader-based group
/// commit across concurrent writers.
#[derive(Clone, Debug)]
pub struct SharedDurableStore {
    inner: Arc<GroupInner>,
}

struct GroupInner {
    store: Mutex<DurableStore>,
    queue: Mutex<GroupQueue>,
}

impl std::fmt::Debug for GroupInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupInner").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct GroupQueue {
    flushing: bool,
    pending: Vec<Arc<CommitTicket>>,
}

struct CommitTicket {
    tx: Mutex<Option<Transaction>>,
    durability: Durability,
    done: Mutex<Option<Result<u64, KvError>>>,
    ready: Condvar,
}

fn finish_ticket(ticket: &CommitTicket, outcome: Result<u64, KvError>) {
    if let Ok(mut done) = ticket.done.lock() {
        *done = Some(outcome);
    }
    ticket.ready.notify_one();
}

impl SharedDurableStore {
    /// Wraps a [`DurableStore`] for concurrent group-committed access.
    #[must_use]
    pub fn new(store: DurableStore) -> Self {
        Self {
            inner: Arc::new(GroupInner {
                store: Mutex::new(store),
                queue: Mutex::new(GroupQueue::default()),
            }),
        }
    }

    /// Snapshots the current committed revision.
    ///
    /// # Errors
    /// Returns [`KvError::Corrupt`] if the internal lock is unavailable.
    pub fn snapshot(&self) -> Result<Snapshot, KvError> {
        let store = self.inner.store.lock().map_err(|_| KvError::Corrupt)?;
        Ok(store.snapshot())
    }

    /// Commits `tx` through the group-commit queue, coalescing concurrent
    /// writers into a single WAL write and at most one `sync_data()`.
    ///
    /// # Errors
    /// Returns the commit result from [`DurableStore::commit_batch`].
    pub fn commit(&self, tx: Transaction, durability: Durability) -> Result<u64, KvError> {
        let ticket = Arc::new(CommitTicket {
            tx: Mutex::new(Some(tx)),
            durability,
            done: Mutex::new(None),
            ready: Condvar::new(),
        });

        let is_leader = {
            let mut queue = self.inner.queue.lock().map_err(|_| KvError::Corrupt)?;
            queue.pending.push(Arc::clone(&ticket));
            if queue.flushing {
                false
            } else {
                queue.flushing = true;
                true
            }
        };

        if is_leader {
            self.drain_queue();
        }

        let mut done = ticket.done.lock().map_err(|_| KvError::Corrupt)?;
        while done.is_none() {
            done = ticket.ready.wait(done).map_err(|_| KvError::Corrupt)?;
        }
        done.take().ok_or(KvError::Corrupt)?
    }

    fn drain_queue(&self) {
        loop {
            let batch: Vec<Arc<CommitTicket>> = {
                let Ok(mut queue) = self.inner.queue.lock() else {
                    return;
                };
                if queue.pending.is_empty() {
                    queue.flushing = false;
                    return;
                }
                std::mem::take(&mut queue.pending)
            };

            let needs_strict = batch
                .iter()
                .any(|ticket| matches!(ticket.durability, Durability::Strict));
            let mode = if needs_strict {
                Durability::Strict
            } else {
                Durability::Relaxed
            };
            let mut valid_tickets = Vec::with_capacity(batch.len());
            let mut txs = Vec::with_capacity(batch.len());
            for ticket in batch {
                let taken = ticket.tx.lock().ok().and_then(|mut slot| slot.take());
                if let Some(tx) = taken {
                    txs.push(tx);
                    valid_tickets.push(ticket);
                } else {
                    finish_ticket(&ticket, Err(KvError::Corrupt));
                }
            }

            let outcomes = match self.inner.store.lock() {
                Ok(mut store) => store.commit_batch(txs, mode),
                Err(_) => Err(KvError::Corrupt),
            };

            match outcomes {
                Ok(per_tx) => {
                    for (ticket, outcome) in valid_tickets.into_iter().zip(per_tx) {
                        finish_ticket(&ticket, outcome);
                    }
                }
                Err(err) => {
                    for ticket in valid_tickets {
                        finish_ticket(&ticket, Err(err.clone()));
                    }
                }
            }
        }
    }
}

fn acquire_store_lock(dir: &Path) -> Result<File, KvError> {
    let lock_path = dir.join(LOCK_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| io_error(&error))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(KvError::Locked),
        Err(std::fs::TryLockError::Error(error)) => Err(io_error(&error)),
    }
}

fn generate_store_id() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |duration| {
            u64::try_from(duration.as_nanos()).unwrap_or(1)
        });
    let nonce = NEXT_STORE_NONCE.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    (nanos ^ (pid << 32) ^ nonce.wrapping_mul(0x9e37_79b9_7f4a_7c15)).max(1)
}

fn overlay_to_batch(value: OverlayValue) -> BatchOp {
    match value {
        OverlayValue::Delete => BatchOp::Delete,
        OverlayValue::Put(val) => BatchOp::Put(val),
    }
}

fn estimate_wal_bytes(ops: &[WalOp]) -> usize {
    let mut total = 32usize;
    for op in ops {
        total = total.saturating_add(match op {
            WalOp::Delete(k) => 5 + k.len(),
            WalOp::PutInline(k, v) => 9 + k.len() + v.len(),
            WalOp::PutBlob(k, _) => 25 + k.len(),
        });
    }
    total
}

fn apply_delta(base: u64, delta: i64) -> Result<u64, KvError> {
    let wide = i128::from(base)
        .checked_add(i128::from(delta))
        .ok_or(KvError::Corrupt)?;
    if wide < 0 {
        return Err(KvError::Corrupt);
    }
    u64::try_from(wide).map_err(|_| KvError::LengthOverflow)
}

fn above_lower(key: &[u8], lower: &Bound) -> bool {
    match lower {
        Bound::Unbounded => true,
        Bound::Included(lo) => key >= lo.as_slice(),
        Bound::Excluded(lo) => key > lo.as_slice(),
    }
}

fn below_upper(key: &[u8], upper: &Bound) -> bool {
    match upper {
        Bound::Unbounded => true,
        Bound::Included(hi) => key <= hi.as_slice(),
        Bound::Excluded(hi) => key < hi.as_slice(),
    }
}

fn sync_dir(dir: &Path) -> Result<(), KvError> {
    let file = File::open(dir).map_err(|error| io_error(&error))?;
    file.sync_all().map_err(|error| io_error(&error))
}

fn io_error(error: &io::Error) -> KvError {
    KvError::Io(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let ticks = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let nonce = NEXT_STORE_NONCE.fetch_add(1, Ordering::Relaxed);
            Self {
                path: std::env::temp_dir().join(format!(
                    "ae-kv-v2-{label}-{}-{nonce}-{ticks}",
                    std::process::id()
                )),
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn put(store: &mut DurableStore, key: &[u8], value: &[u8]) -> Result<u64, KvError> {
        let mut tx = store.transaction();
        tx.insert(key, value)?;
        store.commit(tx)
    }

    #[test]
    fn commits_replay_in_order_and_blobs_round_trip() -> Result<(), KvError> {
        let dir = TempDir::new("replay");
        let mut store = DurableStore::create(&dir.path)?;
        assert_eq!(DurableStore::create(&dir.path).err(), Some(KvError::Locked));
        assert_eq!(put(&mut store, b"a", b"one")?, 1);
        let big = vec![0x5Au8; 16_384];
        assert_eq!(put(&mut store, b"big", &big)?, 2);

        let mut abandoned = store.transaction();
        abandoned.insert(b"c", b"never")?;
        let mut tx = store.transaction();
        tx.insert(b"a", b"updated")?;
        tx.remove(b"missing")?;
        assert_eq!(store.commit(tx)?, 3);
        drop(abandoned);
        drop(store);

        let mut reopened = DurableStore::open(&dir.path)?;
        assert_eq!(reopened.revision(), 3);
        assert_eq!(
            reopened.snapshot().get(b"a").as_deref(),
            Some(b"updated".as_slice())
        );
        assert_eq!(reopened.snapshot().get(b"big"), Some(big.clone()));
        assert_eq!(reopened.snapshot().get(b"c"), None);

        let wal_before = reopened.wal_bytes()?;
        let clean = reopened.transaction();
        assert_eq!(reopened.commit(clean)?, 3);
        assert_eq!(reopened.wal_bytes()?, wal_before);

        reopened.compact()?;
        assert_eq!(reopened.wal_bytes()?, 0);
        assert_eq!(reopened.snapshot().get(b"big"), Some(big));
        Ok(())
    }

    #[test]
    fn per_store_lock_blocks_second_open_and_allows_other_store() -> Result<(), KvError> {
        let dir_a = TempDir::new("lock-a");
        let dir_b = TempDir::new("lock-b");
        let store_a = DurableStore::create(&dir_a.path)?;
        assert_eq!(DurableStore::open(&dir_a.path).err(), Some(KvError::Locked));
        let store_b = DurableStore::create(&dir_b.path)?;
        drop(store_a);
        drop(store_b);
        let _reopened = DurableStore::open(&dir_a.path)?;
        Ok(())
    }

    #[test]
    fn torn_wal_and_corrupt_meta_behave_safely() -> Result<(), KvError> {
        let dir = TempDir::new("torn");
        let mut store = DurableStore::create(&dir.path)?;
        put(&mut store, b"a", b"one")?;
        let first_len = store.wal_bytes()?;
        put(&mut store, b"b", b"two")?;
        drop(store);

        let wal_path = wal::segment_path(&dir.path, 1);
        let mut bytes = fs::read(&wal_path).map_err(|e| io_error(&e))?;
        bytes.truncate(bytes.len() - 5);
        fs::write(&wal_path, &bytes).map_err(|e| io_error(&e))?;

        let reopened = DurableStore::open(&dir.path)?;
        assert_eq!(reopened.revision(), 1);
        assert_eq!(reopened.wal_bytes()?, first_len);
        assert_eq!(
            reopened.snapshot().get(b"a").as_deref(),
            Some(b"one".as_slice())
        );
        assert_eq!(reopened.snapshot().get(b"b"), None);
        drop(reopened);

        // Corrupting ONE meta slot falls back cleanly to the valid backup slot.
        let data_path = dir.path.join(DATA_FILE);
        let mut data = fs::read(&data_path).map_err(|e| io_error(&e))?;
        data[0] ^= 0xff;
        fs::write(&data_path, &data).map_err(|e| io_error(&e))?;
        let still_ok = DurableStore::open(&dir.path)?;
        assert_eq!(still_ok.revision(), 1);
        drop(still_ok);

        // Corrupting BOTH meta slots returns Corrupt.
        data[PAGE_SIZE] ^= 0xff;
        fs::write(&data_path, &data).map_err(|e| io_error(&e))?;
        assert_eq!(DurableStore::open(&dir.path).err(), Some(KvError::Corrupt));
        Ok(())
    }

    #[test]
    fn incremental_checkpoint_and_mvcc_snapshots_stay_isolated() -> Result<(), KvError> {
        let dir = TempDir::new("ckpt");
        let opts = DurableOptions {
            cache_bytes: 128 * 1024,
            checkpoint_threshold_bytes: 1024 * 1024,
            ..DurableOptions::default()
        };
        let mut store = DurableStore::create_with_options(&dir.path, opts)?;
        for i in 0..400u32 {
            let mut tx = store.transaction();
            tx.insert(&i.to_be_bytes(), &[u8::try_from(i & 0xff).unwrap_or(0); 80])?;
            store.commit(tx)?;
        }
        let snap_before = store.snapshot();
        assert_eq!(store.checkpoint_step(50)?, 50);
        let mut tx = store.transaction();
        tx.insert(&0u32.to_be_bytes(), b"mutated")?;
        store.commit(tx)?;
        store.compact()?;
        assert_eq!(store.wal_bytes()?, 0);
        assert_eq!(
            snap_before.get(&0u32.to_be_bytes()).as_deref(),
            Some(vec![0u8; 80].as_slice())
        );
        assert_eq!(
            store.snapshot().get(&0u32.to_be_bytes()).as_deref(),
            Some(b"mutated".as_slice())
        );
        assert_eq!(store.bytes(), 400 * 4 + 399 * 80 + 7);
        Ok(())
    }

    #[test]
    fn group_commit_coalesces_concurrent_writers() -> Result<(), KvError> {
        let dir = TempDir::new("group");
        let store = DurableStore::create(&dir.path)?;
        let shared = SharedDurableStore::new(store);

        let mut handles = Vec::new();
        for tid in 0..4u32 {
            let s = shared.clone();
            handles.push(std::thread::spawn(move || -> Result<u64, KvError> {
                let mut retries = 0u32;
                loop {
                    let mut tx = s.snapshot()?.transaction();
                    tx.insert(format!("t/{tid}").as_bytes(), b"value")?;
                    match s.commit(tx, Durability::Strict) {
                        Ok(rev) => return Ok(rev),
                        Err(KvError::Conflict { .. }) if retries < 64 => {
                            retries += 1;
                        }
                        Err(err) => return Err(err),
                    }
                }
            }));
        }
        for handle in handles {
            let _ = handle.join().map_err(|_| KvError::Corrupt)??;
        }
        let snap = shared.snapshot()?;
        for tid in 0..4u32 {
            assert_eq!(
                snap.get(format!("t/{tid}").as_bytes()).as_deref(),
                Some(b"value".as_slice())
            );
        }
        Ok(())
    }

    #[test]
    fn replay_past_checkpoint_threshold_preserves_all_commits() -> Result<(), KvError> {
        // Case 1a: single large WAL segment past default 4 MiB threshold.
        let dir_a = TempDir::new("replay-ckpt-1seg");
        let opts_a = DurableOptions {
            wal_segment_bytes: 16 * 1024 * 1024,
            checkpoint_threshold_bytes: 16 * 1024 * 1024,
            cache_bytes: 64 * 1024 * 1024,
            ..DurableOptions::default()
        };
        let mut store = DurableStore::create_with_options(&dir_a.path, opts_a)?;
        for rev in 0..4u32 {
            let mut tx = store.transaction();
            for i in 0..700u32 {
                let key = format!("r{rev}/k{i:04}");
                let val = vec![u8::try_from((rev * 31 + i) & 0xff).unwrap_or(0); 2_200];
                tx.insert(key.as_bytes(), &val)?;
            }
            store.commit(tx)?;
        }
        drop(store);

        let reopened = DurableStore::open(&dir_a.path)?;
        assert_eq!(reopened.revision(), 4);
        for rev in 0..4u32 {
            assert!(
                reopened
                    .snapshot()
                    .get(format!("r{rev}/k0699").as_bytes())
                    .is_some()
            );
        }
        drop(reopened);

        // Case 1b: multi-segment WAL replayed with small 128 KiB cache.
        let dir_b = TempDir::new("replay-ckpt-mseg");
        let opts_b = DurableOptions {
            wal_segment_bytes: 64 * 1024,
            checkpoint_threshold_bytes: 16 * 1024 * 1024,
            cache_bytes: 64 * 1024 * 1024,
            ..DurableOptions::default()
        };
        let mut store = DurableStore::create_with_options(&dir_b.path, opts_b)?;
        for rev in 0..4u32 {
            let mut tx = store.transaction();
            for i in 0..40u32 {
                let key = format!("r{rev}/k{i:04}");
                let val = vec![u8::try_from((rev + i) & 0xff).unwrap_or(0); 1_500];
                tx.insert(key.as_bytes(), &val)?;
            }
            store.commit(tx)?;
        }
        drop(store);

        let reopen_opts = DurableOptions {
            cache_bytes: 128 * 1024,
            wal_segment_bytes: 64 * 1024,
            ..DurableOptions::default()
        };
        let reopened = DurableStore::open_with_options(&dir_b.path, reopen_opts)?;
        assert_eq!(reopened.revision(), 4);
        for rev in 0..4u32 {
            assert!(
                reopened
                    .snapshot()
                    .get(format!("r{rev}/k0000").as_bytes())
                    .is_some()
            );
            assert!(
                reopened
                    .snapshot()
                    .get(format!("r{rev}/k0039").as_bytes())
                    .is_some()
            );
        }
        Ok(())
    }

    #[test]
    fn checkpoint_step_interleaved_with_value_and_key_blobs_never_collides() -> Result<(), KvError>
    {
        let dir = TempDir::new("blob-id-mono");
        let mut store = DurableStore::create(&dir.path)?;
        let v1 = vec![11u8; 6_000];
        let v2 = vec![22u8; 6_000];
        let v3 = vec![33u8; 6_000];
        let v_big = vec![44u8; 6_000];
        let big_key = vec![b'K'; 2_048];

        put(&mut store, b"k1", &v1)?;
        assert_eq!(store.checkpoint_step(1)?, 1);
        let mut tx = store.transaction();
        tx.insert(b"k2", &v2)?;
        tx.insert(&big_key, &v_big)?;
        store.commit(tx)?;
        assert_eq!(store.checkpoint_step(10)?, 2);
        put(&mut store, b"k3", &v3)?;
        store.compact()?;

        assert_eq!(store.snapshot().try_get(b"k1")?, Some(v1.clone()));
        assert_eq!(store.snapshot().try_get(b"k2")?, Some(v2.clone()));
        assert_eq!(store.snapshot().try_get(&big_key)?, Some(v_big.clone()));
        assert_eq!(store.snapshot().try_get(b"k3")?, Some(v3.clone()));
        drop(store);

        let reopened = DurableStore::open(&dir.path)?;
        assert_eq!(reopened.snapshot().try_get(b"k1")?, Some(v1));
        assert_eq!(reopened.snapshot().try_get(b"k2")?, Some(v2));
        assert_eq!(reopened.snapshot().try_get(&big_key)?, Some(v_big));
        assert_eq!(reopened.snapshot().try_get(b"k3")?, Some(v3));
        Ok(())
    }

    #[test]
    fn try_get_surfaces_corrupt_blob_while_get_stays_none() -> Result<(), KvError> {
        let dir = TempDir::new("try-get-corrupt");
        let mut store = DurableStore::create(&dir.path)?;
        let big = vec![0x77u8; 8_192];
        put(&mut store, b"blob", &big)?;
        store.compact()?;
        drop(store);

        let blob_path = blob::blob_path(&dir.path, 1);
        let mut raw = fs::read(&blob_path).map_err(|e| io_error(&e))?;
        raw[24] ^= 0xff;
        fs::write(&blob_path, &raw).map_err(|e| io_error(&e))?;

        let reopened = DurableStore::open(&dir.path)?;
        let snap = reopened.snapshot();
        assert_eq!(snap.try_get(b"blob").err(), Some(KvError::Corrupt));
        assert_eq!(snap.get(b"blob"), None);
        Ok(())
    }
    fn blob_file_count(dir: &Path) -> Result<usize, KvError> {
        let root = dir.join("blobs");
        let mut count = 0usize;
        if !root.is_dir() {
            return Ok(0);
        }
        for bucket in fs::read_dir(&root).map_err(|error| io_error(&error))? {
            let bucket = bucket.map_err(|error| io_error(&error))?;
            if !bucket.path().is_dir() {
                continue;
            }
            for entry in fs::read_dir(bucket.path()).map_err(|error| io_error(&error))? {
                let entry = entry.map_err(|error| io_error(&error))?;
                if entry.path().extension().is_some_and(|ext| ext == "blob") {
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    #[test]
    fn overwritten_and_deleted_blobs_are_reclaimed() -> Result<(), KvError> {
        let dir = TempDir::new("blob-reclaim");
        let mut store = DurableStore::create(&dir.path)?;
        let first = vec![1u8; 8_192];
        let second = vec![2u8; 8_192];
        put(&mut store, b"k", &first)?;
        put(&mut store, b"k", &second)?;
        store.compact()?;
        assert_eq!(blob_file_count(&dir.path)?, 1);
        assert_eq!(store.snapshot().try_get(b"k")?, Some(second.clone()));
        drop(store);

        let mut store = DurableStore::open(&dir.path)?;
        let mut tx = store.transaction();
        tx.remove(b"k")?;
        store.commit(tx)?;
        store.compact()?;
        // The alternate meta page still points at the tree that used the
        // blob, so one more checkpoint is needed before it can be removed.
        assert_eq!(blob_file_count(&dir.path)?, 1);
        assert_eq!(store.snapshot().try_get(b"k")?, None);
        put(&mut store, b"keep", b"inline")?;
        store.compact()?;
        assert_eq!(blob_file_count(&dir.path)?, 0);
        drop(store);
        let reopened = DurableStore::open(&dir.path)?;
        assert_eq!(reopened.snapshot().try_get(b"k")?, None);
        assert_eq!(
            reopened.snapshot().try_get(b"keep")?.as_deref(),
            Some(b"inline".as_slice())
        );
        assert_eq!(blob_file_count(&dir.path)?, 0);
        Ok(())
    }
    fn wal_segment_paths(dir: &Path) -> Result<Vec<PathBuf>, KvError> {
        let mut paths = Vec::new();
        for entry in fs::read_dir(dir).map_err(|error| io_error(&error))? {
            let entry = entry.map_err(|error| io_error(&error))?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with("wal-")
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("log"))
            {
                paths.push(path);
            }
        }
        paths.sort();
        Ok(paths)
    }

    fn seed_forty_frames(dir: &TempDir) -> Result<(), KvError> {
        let opts = DurableOptions {
            wal_segment_bytes: 4_096,
            ..DurableOptions::default()
        };
        let mut store = DurableStore::create_with_options(&dir.path, opts)?;
        for i in 0..40u32 {
            let mut value = vec![0x61u8; 320];
            value[0] = u8::try_from(i).unwrap_or(0);
            put(&mut store, &i.to_be_bytes(), &value)?;
        }
        Ok(())
    }

    #[test]
    fn a_damaged_length_in_a_non_final_segment_is_corrupt() -> Result<(), KvError> {
        let dir = TempDir::new("wal-nonfinal-len");
        seed_forty_frames(&dir)?;
        let segments = wal_segment_paths(&dir.path)?;
        assert!(segments.len() >= 2, "expected multiple WAL segments");
        assert!(
            fs::metadata(&segments[1]).map_err(|e| io_error(&e))?.len() > 0,
            "expected a later non-empty segment"
        );
        let mut raw = fs::read(&segments[0]).map_err(|e| io_error(&e))?;
        let last_frame = raw
            .windows(4)
            .enumerate()
            .filter(|(_, magic)| *magic == b"AEW2")
            .map(|(at, _)| at)
            .next_back()
            .ok_or(KvError::Corrupt)?;
        raw[last_frame + 20..last_frame + 24].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(&segments[0], &raw).map_err(|e| io_error(&e))?;
        let later_len = fs::metadata(&segments[1]).map_err(|e| io_error(&e))?.len();
        assert_eq!(DurableStore::open(&dir.path).err(), Some(KvError::Corrupt));
        assert_eq!(
            fs::metadata(&segments[1]).map_err(|e| io_error(&e))?.len(),
            later_len
        );
        Ok(())
    }

    #[test]
    fn a_clean_rotation_with_an_empty_trailing_segment_reopens() -> Result<(), KvError> {
        let dir = TempDir::new("wal-empty-tail");
        let opts = DurableOptions {
            wal_segment_bytes: 4_096,
            ..DurableOptions::default()
        };
        let mut store = DurableStore::create_with_options(&dir.path, opts)?;
        let value = vec![3u8; 3_000];
        put(&mut store, b"a", &value)?;
        put(&mut store, b"b", &value)?;
        drop(store);
        let segments = wal_segment_paths(&dir.path)?;
        assert!(segments.len() >= 2, "expected rotation to create a segment");
        let last = segments.last().ok_or(KvError::Corrupt)?;
        assert_eq!(
            fs::metadata(last).map_err(|e| io_error(&e))?.len(),
            0,
            "rotation leaves an empty active segment"
        );
        let mut reopened = DurableStore::open(&dir.path)?;
        assert_eq!(reopened.revision(), 2);
        assert_eq!(
            reopened.snapshot().try_get(b"a")?.as_deref(),
            Some(value.as_slice())
        );
        put(&mut reopened, b"c", b"inline")?;
        drop(reopened);
        let again = DurableStore::open(&dir.path)?;
        assert_eq!(again.revision(), 3);
        assert_eq!(
            again.snapshot().try_get(b"b")?.as_deref(),
            Some(value.as_slice())
        );
        assert_eq!(
            again.snapshot().try_get(b"c")?.as_deref(),
            Some(b"inline".as_slice())
        );
        Ok(())
    }

    #[test]
    fn a_torn_final_segment_before_an_empty_segment_recovers_the_prefix() -> Result<(), KvError> {
        let dir = TempDir::new("wal-torn-with-empty");
        let opts = DurableOptions {
            wal_segment_bytes: 4_096,
            ..DurableOptions::default()
        };
        let mut store = DurableStore::create_with_options(&dir.path, opts)?;
        let value = vec![4u8; 4_096];
        put(&mut store, b"a", &value)?;
        drop(store);
        let segments = wal_segment_paths(&dir.path)?;
        assert!(segments.len() >= 2, "expected an empty rotated segment");
        let first = &segments[0];
        let original = fs::read(first).map_err(|e| io_error(&e))?;
        let mut torn = original.clone();
        torn.extend_from_slice(&original[..12]);
        fs::write(first, &torn).map_err(|e| io_error(&e))?;
        let reopened = DurableStore::open(&dir.path)?;
        assert_eq!(reopened.revision(), 1);
        assert_eq!(
            reopened.snapshot().try_get(b"a")?.as_deref(),
            Some(value.as_slice())
        );
        Ok(())
    }

    #[test]
    fn deleting_a_large_blob_counts_toward_the_checkpoint_threshold() -> Result<(), KvError> {
        let dir = TempDir::new("delete-charge");
        let opts = DurableOptions {
            checkpoint_threshold_bytes: 64 * 1024,
            ..DurableOptions::default()
        };
        let mut store = DurableStore::create_with_options(&dir.path, opts)?;
        let big = vec![9u8; 50_000];
        put(&mut store, b"k", &big)?;
        assert_eq!(store.stats()?.checkpoints, 0);
        let mut tx = store.transaction();
        tx.remove(b"k")?;
        store.commit(tx)?;
        assert!(store.stats()?.checkpoints >= 1);
        Ok(())
    }

    #[test]
    fn a_missing_wal_blob_is_reported_not_silently_dropped() -> Result<(), KvError> {
        let dir = TempDir::new("missing-blob");
        let mut store = DurableStore::create(&dir.path)?;
        let big = vec![0x55u8; 8_192];
        put(&mut store, b"k", &big)?;
        drop(store);
        let blob_path = blob::blob_path(&dir.path, 1);
        fs::remove_file(&blob_path).map_err(|e| io_error(&e))?;
        assert_eq!(DurableStore::open(&dir.path).err(), Some(KvError::Corrupt));
        Ok(())
    }
    fn wal_path(dir: &Path) -> PathBuf {
        dir.join("wal-0000000000000001.log")
    }

    fn write_three_commits(dir: &TempDir) -> Result<(), KvError> {
        let mut store = DurableStore::create(&dir.path)?;
        let value = vec![7u8; 120];
        put(&mut store, b"a", &value)?;
        put(&mut store, b"b", &value)?;
        put(&mut store, b"c", &value)?;
        drop(store);
        Ok(())
    }

    #[test]
    fn compact_keeps_blobs_needed_by_a_pinned_snapshot() -> Result<(), KvError> {
        let dir = TempDir::new("compact-pinned");
        let mut store = DurableStore::create(&dir.path)?;
        let first = vec![1u8; 8_192];
        let second = vec![2u8; 8_192];
        put(&mut store, b"k", &first)?;
        store.compact()?;
        let snapshot = store.snapshot();
        put(&mut store, b"k", &second)?;
        store.compact()?;
        assert_eq!(snapshot.try_get(b"k")?, Some(first));
        assert_eq!(store.snapshot().try_get(b"k")?, Some(second));
        Ok(())
    }

    #[test]
    fn meta_fallback_keeps_blobs_freed_by_the_latest_checkpoint() -> Result<(), KvError> {
        let dir = TempDir::new("meta-fallback-blob");
        let mut store = DurableStore::create(&dir.path)?;
        let first = vec![1u8; 8_192];
        let second = vec![2u8; 8_192];
        put(&mut store, b"k", &first)?;
        store.compact()?;
        put(&mut store, b"k", &second)?;
        store.compact()?;
        let slot = usize::try_from(store.meta.tx_id % 2).map_err(|_| KvError::Corrupt)?;
        drop(store);
        let data_path = dir.path.join(DATA_FILE);
        let mut raw = fs::read(&data_path).map_err(|e| io_error(&e))?;
        raw[slot * PAGE_SIZE + 10] ^= 0xff;
        fs::write(&data_path, &raw).map_err(|e| io_error(&e))?;
        let reopened = DurableStore::open(&dir.path)?;
        assert_eq!(reopened.snapshot().try_get(b"k")?, Some(first));
        Ok(())
    }

    #[test]
    fn damaged_wal_headers_are_reported_as_corrupt() -> Result<(), KvError> {
        for (label, offset, bytes) in [
            ("magic", 0usize, [0xffu8, 0x00, 0x00, 0x00]),
            ("store id", 4usize, [0xffu8, 0, 0, 0]),
            ("length", 20usize, [0xffu8, 0xff, 0xff, 0xff]),
        ] {
            let dir = TempDir::new("wal-header");
            write_three_commits(&dir)?;
            let path = wal_path(&dir.path);
            let mut raw = fs::read(&path).map_err(|e| io_error(&e))?;
            raw.get_mut(offset..offset + bytes.len())
                .ok_or(KvError::Corrupt)?
                .copy_from_slice(&bytes);
            fs::write(&path, &raw).map_err(|e| io_error(&e))?;
            assert_eq!(
                DurableStore::open(&dir.path).err(),
                Some(KvError::Corrupt),
                "{label}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_flipped_wal_payload_byte_is_reported_as_corrupt() -> Result<(), KvError> {
        let dir = TempDir::new("wal-payload");
        write_three_commits(&dir)?;
        let path = wal_path(&dir.path);
        let mut raw = fs::read(&path).map_err(|e| io_error(&e))?;
        raw[40] ^= 0x01;
        fs::write(&path, &raw).map_err(|e| io_error(&e))?;
        assert_eq!(DurableStore::open(&dir.path).err(), Some(KvError::Corrupt));
        Ok(())
    }

    #[test]
    fn an_incomplete_trailing_frame_recovers_the_committed_prefix() -> Result<(), KvError> {
        let dir = TempDir::new("wal-torn-tail");
        write_three_commits(&dir)?;
        let path = wal_path(&dir.path);
        let raw = fs::read(&path).map_err(|e| io_error(&e))?;
        fs::write(&path, &raw[..raw.len() - 5]).map_err(|e| io_error(&e))?;
        let reopened = DurableStore::open(&dir.path)?;
        assert_eq!(reopened.revision(), 2);
        assert!(reopened.snapshot().try_get(b"a")?.is_some());
        assert!(reopened.snapshot().try_get(b"b")?.is_some());
        assert!(reopened.snapshot().try_get(b"c")?.is_none());
        Ok(())
    }
}
