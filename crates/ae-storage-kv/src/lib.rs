#![forbid(unsafe_code)]

//! Pure-Rust MVCC B+ tree and durable storage engine v2.
//!
//! Spec: Aux Engine SPEC §17 (transactional MVCC store with copy-on-write overlays).
//!
//! A [`Snapshot`] reads one committed revision. A [`Transaction`] started from
//! that snapshot writes a copy-on-write overlay and records an explicit write
//! set so commits never scan untouched keys. [`DurableStore`] layers a paged
//! copy-on-write B+ tree file (`data.db`) with a bounded Clock page cache and
//! per-page CRC32C checksums, segmented write-ahead logging, external blob files
//! for values over 4 KiB, per-store locking, group commit, relaxed durability
//! by default (with a strict `sync_data` option), and incremental checkpointing.

use std::collections::BTreeMap;
use std::sync::Arc;

mod blob;
mod btree_file;
mod checksum;
mod durable;
mod pager;
mod tree;
mod wal;

pub use durable::{Durability, DurableOptions, DurableStore, SharedDurableStore, StoreStats};
pub use tree::{Bound, KeyRange};

/// One stored key with its value.
pub type Entry = (Vec<u8>, Vec<u8>);

/// One mutation captured in a [`Transaction`] write set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOp {
    /// Insert or replace the key with the given value bytes.
    Put(Vec<u8>),
    /// Delete the key.
    Delete,
}

/// Failure of a key-value operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KvError {
    /// A dirty transaction was committed after a newer revision landed.
    Conflict {
        /// Revision the transaction read.
        base: u64,
        /// Revision the store is at now.
        current: u64,
    },
    /// A length could not be represented, or the byte counter overflowed.
    LengthOverflow,
    /// A tree node or persisted image broke an internal invariant or checksum.
    Corrupt,
    /// A durable store directory or file does not exist.
    NotFound,
    /// A durable store already exists in the directory.
    AlreadyExists,
    /// Another handle or process holds the store lock.
    Locked,
    /// A durable file could not be read or written.
    Io(String),
}

impl std::fmt::Display for KvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { base, current } => {
                write!(formatter, "write conflict: base {base}, current {current}")
            }
            Self::LengthOverflow => formatter.write_str("key-value length overflow"),
            Self::Corrupt => formatter.write_str("key-value tree is corrupt"),
            Self::NotFound => formatter.write_str("durable store was not found"),
            Self::AlreadyExists => formatter.write_str("durable store already exists"),
            Self::Locked => formatter.write_str("durable store is locked"),
            Self::Io(message) => write!(formatter, "key-value durability: {message}"),
        }
    }
}

impl std::error::Error for KvError {}

/// Ordered scan over either an in-memory or paged MVCC tree.
#[must_use]
pub struct Scan {
    inner: ScanInner,
}

enum ScanInner {
    Memory(tree::Scan),
    Paged(durable::PagedScan),
    OverlayMerged {
        base: Box<Scan>,
        base_peek: Option<(Vec<u8>, Vec<u8>)>,
        overlay: std::iter::Peekable<std::collections::btree_map::IntoIter<Vec<u8>, WriteOp>>,
    },
}

impl std::fmt::Debug for Scan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Scan").finish_non_exhaustive()
    }
}

impl Scan {
    /// Returns any I/O or corruption error encountered during iteration.
    #[must_use]
    pub fn error(&self) -> Option<&KvError> {
        match &self.inner {
            ScanInner::Memory(_) => None,
            ScanInner::Paged(scan) => scan.error(),
            ScanInner::OverlayMerged { base, .. } => base.error(),
        }
    }
}

impl Iterator for Scan {
    type Item = (Vec<u8>, Vec<u8>);

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            ScanInner::Memory(scan) => scan.next(),
            ScanInner::Paged(scan) => scan.next(),
            ScanInner::OverlayMerged {
                base,
                base_peek,
                overlay,
            } => loop {
                if base_peek.is_none() {
                    *base_peek = base.next();
                }
                match (base_peek.as_ref(), overlay.peek()) {
                    (None, None) => return None,
                    (Some(_), None) => return base_peek.take(),
                    (None, Some(_)) => {
                        let (k, op) = overlay.next()?;
                        if let WriteOp::Put(v) = op {
                            return Some((k, v));
                        }
                    }
                    (Some((bk, _)), Some((ok, _))) => match bk.cmp(ok) {
                        std::cmp::Ordering::Less => return base_peek.take(),
                        std::cmp::Ordering::Greater => {
                            let (k, op) = overlay.next()?;
                            if let WriteOp::Put(v) = op {
                                return Some((k, v));
                            }
                        }
                        std::cmp::Ordering::Equal => {
                            let _ = base_peek.take();
                            let (k, op) = overlay.next()?;
                            if let WriteOp::Put(v) = op {
                                return Some((k, v));
                            }
                        }
                    },
                }
            },
        }
    }
}

/// Committed head of one in-memory store.
#[derive(Clone)]
pub struct Store {
    revision: u64,
    root: Arc<tree::Node>,
    bytes: u64,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Store")
            .field("revision", &self.revision)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl Store {
    /// Empty store at revision 0.
    #[must_use]
    pub fn new() -> Self {
        Self {
            revision: 0,
            root: tree::empty_root(),
            bytes: 0,
        }
    }

    /// Committed revision.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Sum of key and value lengths in the committed tree.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Immutable view of the committed revision.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            inner: SnapshotInner::Memory {
                revision: self.revision,
                root: Arc::clone(&self.root),
                bytes: self.bytes,
            },
        }
    }

    /// Publishes a transaction's overlay.
    ///
    /// # Errors
    /// Returns [`KvError::Conflict`] when a dirty transaction is stale or
    /// belongs to a paged store, or [`KvError::LengthOverflow`] when the next
    /// revision does not fit in `u64`.
    pub fn commit(&mut self, transaction: Transaction) -> Result<u64, KvError> {
        if !transaction.dirty {
            return Ok(self.revision);
        }
        let TxInner::Memory { root, bytes } = transaction.inner else {
            return Err(KvError::Conflict {
                base: transaction.base_revision,
                current: self.revision,
            });
        };
        if transaction.base_revision != self.revision {
            return Err(KvError::Conflict {
                base: transaction.base_revision,
                current: self.revision,
            });
        }
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or(KvError::LengthOverflow)?;
        self.root = root;
        self.bytes = bytes;
        Ok(self.revision)
    }

    /// Rebuilds a committed revision from ordered pairs.
    ///
    /// # Errors
    /// Returns [`KvError::Corrupt`] or [`KvError::LengthOverflow`].
    pub fn restore(revision: u64, pairs: Vec<(Vec<u8>, Vec<u8>)>) -> Result<Self, KvError> {
        if revision == 0 {
            if pairs.is_empty() {
                return Ok(Self::new());
            }
            return Err(KvError::Corrupt);
        }
        let mut store = Self::new();
        let mut transaction = store.snapshot().transaction();
        let mut previous: Option<Vec<u8>> = None;
        for (key, value) in pairs {
            if previous.as_ref().is_some_and(|seen| seen >= &key) {
                return Err(KvError::Corrupt);
            }
            previous = Some(key.clone());
            transaction.insert(&key, &value)?;
        }
        store.commit(transaction)?;
        store.revision = revision;
        Ok(store)
    }
}

/// Read-only view of one committed revision.
#[derive(Clone)]
pub struct Snapshot {
    inner: SnapshotInner,
}

#[derive(Clone)]
enum SnapshotInner {
    Memory {
        revision: u64,
        root: Arc<tree::Node>,
        bytes: u64,
    },
    Paged(Arc<durable::PagedView>),
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Snapshot")
            .field("revision", &self.revision())
            .field("bytes", &self.bytes())
            .finish_non_exhaustive()
    }
}

impl Snapshot {
    pub(crate) fn from_paged(view: Arc<durable::PagedView>) -> Self {
        Self {
            inner: SnapshotInner::Paged(view),
        }
    }

    /// Revision this snapshot observes.
    #[must_use]
    pub fn revision(&self) -> u64 {
        match &self.inner {
            SnapshotInner::Memory { revision, .. } => *revision,
            SnapshotInner::Paged(view) => view.revision,
        }
    }

    /// Sum of key and value lengths at this revision.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        match &self.inner {
            SnapshotInner::Memory { bytes, .. } => *bytes,
            SnapshotInner::Paged(view) => view.compute_bytes(),
        }
    }

    /// Owned copy of the value stored at `key`.
    ///
    /// Returns `None` when absent or if a backing read fails; call
    /// [`Self::try_get`] to distinguish missing keys from corruption or I/O
    /// errors.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.try_get(key).ok().flatten()
    }

    /// Owned copy of the value stored at `key`, surfacing corruption or I/O
    /// errors on paged stores.
    ///
    /// # Errors
    /// Returns [`KvError::Corrupt`] or [`KvError::Io`] when a backing page or
    /// blob cannot be read or fails checksum verification.
    pub fn try_get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        match &self.inner {
            SnapshotInner::Memory { root, .. } => Ok(tree::get(root, key).map(<[u8]>::to_vec)),
            SnapshotInner::Paged(view) => view.get(key),
        }
    }

    /// Ordered scan of the keys inside `range`.
    pub fn scan(&self, range: &KeyRange) -> Scan {
        match &self.inner {
            SnapshotInner::Memory { root, .. } => Scan {
                inner: ScanInner::Memory(tree::scan(root, range)),
            },
            SnapshotInner::Paged(view) => Scan {
                inner: ScanInner::Paged(view.scan(range)),
            },
        }
    }

    /// The greatest key inside `range` with its value, found in one descent
    /// rather than by scanning. The reverse counterpart of the first item of
    /// [`Self::scan`].
    ///
    /// # Errors
    /// Returns [`KvError::Corrupt`] or [`KvError::Io`] when a backing page or
    /// blob cannot be read or fails checksum verification.
    pub fn last(&self, range: &KeyRange) -> Result<Option<Entry>, KvError> {
        match &self.inner {
            SnapshotInner::Memory { root, .. } => Ok(tree::last(root, &range.upper)
                .filter(|(key, _)| match &range.lower {
                    Bound::Unbounded => true,
                    Bound::Included(lower) => *key >= lower.as_slice(),
                    Bound::Excluded(lower) => *key > lower.as_slice(),
                })
                .map(|(key, value)| (key.to_vec(), value.to_vec()))),
            SnapshotInner::Paged(view) => view.last(range),
        }
    }

    /// Write overlay sharing this snapshot until the first edit.
    #[must_use]
    pub fn transaction(&self) -> Transaction {
        match &self.inner {
            SnapshotInner::Memory {
                revision,
                root,
                bytes,
            } => Transaction {
                base_revision: *revision,
                dirty: false,
                write_set: Arc::new(BTreeMap::new()),
                inner: TxInner::Memory {
                    root: Arc::clone(root),
                    bytes: *bytes,
                },
            },
            SnapshotInner::Paged(view) => Transaction {
                base_revision: view.revision,
                dirty: false,
                write_set: Arc::new(BTreeMap::new()),
                inner: TxInner::Paged {
                    base: Arc::clone(view),
                    cached_bytes: view.logical_bytes,
                },
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn testing_root(&self) -> Option<&Arc<tree::Node>> {
        match &self.inner {
            SnapshotInner::Memory { root, .. } => Some(root),
            SnapshotInner::Paged(_) => None,
        }
    }
}

/// Copy-on-write overlay recording an explicit write set.
pub struct Transaction {
    base_revision: u64,
    dirty: bool,
    write_set: Arc<BTreeMap<Vec<u8>, WriteOp>>,
    inner: TxInner,
}

enum TxInner {
    Memory {
        root: Arc<tree::Node>,
        bytes: u64,
    },
    Paged {
        base: Arc<durable::PagedView>,
        cached_bytes: Option<u64>,
    },
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Transaction")
            .field("base_revision", &self.base_revision)
            .field("dirty", &self.dirty)
            .field("write_set_len", &self.write_set.len())
            .finish_non_exhaustive()
    }
}

impl Transaction {
    /// Revision the overlay was forked from.
    #[must_use]
    pub const fn base_revision(&self) -> u64 {
        self.base_revision
    }

    /// Sum of key and value lengths, including uncommitted writes.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        match &self.inner {
            TxInner::Memory { bytes, .. } => *bytes,
            TxInner::Paged { base, cached_bytes } => {
                if let Some(cached) = cached_bytes {
                    return *cached;
                }
                compute_paged_tx_bytes(base, &self.write_set)
                    .unwrap_or_else(|_| base.compute_bytes())
            }
        }
    }

    /// Whether this overlay has written.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Recorded mutations in this transaction's write set.
    #[must_use]
    pub fn write_set(&self) -> &BTreeMap<Vec<u8>, WriteOp> {
        &self.write_set
    }

    pub(crate) fn into_write_set(self) -> BTreeMap<Vec<u8>, WriteOp> {
        Arc::unwrap_or_clone(self.write_set)
    }

    /// Owned copy of the value, including this overlay's uncommitted writes.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match &self.inner {
            TxInner::Memory { root, .. } => tree::get(root, key).map(<[u8]>::to_vec),
            TxInner::Paged { base, .. } => match self.write_set.get(key) {
                Some(WriteOp::Put(val)) => Some(val.clone()),
                Some(WriteOp::Delete) => None,
                None => base.get(key).ok().flatten(),
            },
        }
    }

    /// Ordered scan, including this overlay's uncommitted writes.
    pub fn scan(&self, range: &KeyRange) -> Scan {
        match &self.inner {
            TxInner::Memory { root, .. } => Scan {
                inner: ScanInner::Memory(tree::scan(root, range)),
            },
            TxInner::Paged { base, .. } => {
                let base_scan = Scan {
                    inner: ScanInner::Paged(base.scan(range)),
                };
                if self.write_set.is_empty() {
                    return base_scan;
                }
                let mut filtered = BTreeMap::new();
                for (k, op) in self.write_set.iter() {
                    if key_in_range(k, range) {
                        filtered.insert(k.clone(), op.clone());
                    }
                }
                Scan {
                    inner: ScanInner::OverlayMerged {
                        base: Box::new(base_scan),
                        base_peek: None,
                        overlay: filtered.into_iter().peekable(),
                    },
                }
            }
        }
    }

    /// Shares every node and write-set entry with `self` in O(1) until either
    /// overlay writes.
    #[must_use]
    pub fn fork(&self) -> Self {
        let inner = match &self.inner {
            TxInner::Memory { root, bytes } => TxInner::Memory {
                root: Arc::clone(root),
                bytes: *bytes,
            },
            TxInner::Paged { base, cached_bytes } => TxInner::Paged {
                base: Arc::clone(base),
                cached_bytes: *cached_bytes,
            },
        };
        Self {
            base_revision: self.base_revision,
            dirty: self.dirty,
            write_set: Arc::clone(&self.write_set),
            inner,
        }
    }

    /// Inserts or replaces `key`.
    ///
    /// On paged stores, this records into the write set with zero disk reads.
    ///
    /// # Errors
    /// Returns [`KvError::LengthOverflow`] when the byte counter overflows, or
    /// [`KvError::Corrupt`] when a node invariant fails.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        match &mut self.inner {
            TxInner::Memory { root, bytes } => {
                let old_len = tree::value_len(root, key);
                let next_bytes = account_insert(*bytes, key, old_len, value)?;
                *root = tree::insert(root, key, value.to_vec())?;
                *bytes = next_bytes;
            }
            TxInner::Paged { cached_bytes, .. } => {
                *cached_bytes = None;
            }
        }
        Arc::make_mut(&mut self.write_set).insert(key.to_vec(), WriteOp::Put(value.to_vec()));
        self.dirty = true;
        Ok(())
    }

    /// Removes `key`. Returns whether it was present.
    ///
    /// # Errors
    /// Returns [`KvError::LengthOverflow`] or [`KvError::Corrupt`] when the
    /// byte counter or a node invariant fails. A missing key leaves the overlay
    /// unchanged.
    pub fn remove(&mut self, key: &[u8]) -> Result<bool, KvError> {
        match &mut self.inner {
            TxInner::Memory { root, bytes } => {
                let Some(old_len) = tree::value_len(root, key) else {
                    return Ok(false);
                };
                let total = len_sum(key, old_len)?;
                let next_root = tree::delete(root, key)?;
                *bytes = bytes.checked_sub(total).ok_or(KvError::Corrupt)?;
                *root = next_root;
            }
            TxInner::Paged { base, cached_bytes } => {
                let exists = match self.write_set.get(key) {
                    Some(WriteOp::Put(_)) => true,
                    Some(WriteOp::Delete) => false,
                    None => base.value_len(key)?.is_some(),
                };
                if !exists {
                    return Ok(false);
                }
                *cached_bytes = None;
            }
        }
        Arc::make_mut(&mut self.write_set).insert(key.to_vec(), WriteOp::Delete);
        self.dirty = true;
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn testing_root(&self) -> Option<&Arc<tree::Node>> {
        match &self.inner {
            TxInner::Memory { root, .. } => Some(root),
            TxInner::Paged { .. } => None,
        }
    }
}

fn compute_paged_tx_bytes(
    base: &durable::PagedView,
    write_set: &BTreeMap<Vec<u8>, WriteOp>,
) -> Result<u64, KvError> {
    let mut total = i64::try_from(base.compute_bytes()).map_err(|_| KvError::LengthOverflow)?;
    for (key, op) in write_set {
        let old = base.value_len(key)?;
        let key_len = i64::try_from(key.len()).map_err(|_| KvError::LengthOverflow)?;
        match (old, op) {
            (None, WriteOp::Delete) => {}
            (Some(old_len), WriteOp::Delete) => {
                total -= key_len + i64::try_from(old_len).map_err(|_| KvError::LengthOverflow)?;
            }
            (None, WriteOp::Put(val)) => {
                total += key_len + i64::try_from(val.len()).map_err(|_| KvError::LengthOverflow)?;
            }
            (Some(old_len), WriteOp::Put(val)) => {
                total += i64::try_from(val.len()).map_err(|_| KvError::LengthOverflow)?
                    - i64::try_from(old_len).map_err(|_| KvError::LengthOverflow)?;
            }
        }
    }
    u64::try_from(total.max(0)).map_err(|_| KvError::Corrupt)
}

fn key_in_range(key: &[u8], range: &KeyRange) -> bool {
    let lower_ok = match &range.lower {
        Bound::Unbounded => true,
        Bound::Included(lo) => key >= lo.as_slice(),
        Bound::Excluded(lo) => key > lo.as_slice(),
    };
    let upper_ok = match &range.upper {
        Bound::Unbounded => true,
        Bound::Included(hi) => key <= hi.as_slice(),
        Bound::Excluded(hi) => key < hi.as_slice(),
    };
    lower_ok && upper_ok
}

fn account_insert(
    bytes: u64,
    key: &[u8],
    old_len: Option<usize>,
    value: &[u8],
) -> Result<u64, KvError> {
    let without_old = match old_len {
        Some(len) => bytes
            .checked_sub(len_sum(key, len)?)
            .ok_or(KvError::Corrupt)?,
        None => bytes,
    };
    without_old
        .checked_add(len_sum(key, value.len())?)
        .ok_or(KvError::LengthOverflow)
}

fn len_sum(key: &[u8], value_len: usize) -> Result<u64, KvError> {
    u64::try_from(key.len())
        .ok()
        .and_then(|key_len| key_len.checked_add(u64::try_from(value_len).ok()?))
        .ok_or(KvError::LengthOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit_insert(store: &mut Store, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        let mut transaction = store.snapshot().transaction();
        transaction.insert(key, value)?;
        store.commit(transaction)?;
        Ok(())
    }

    #[test]
    fn snapshot_reads_overlay_writes_and_commit_publishes() -> Result<(), KvError> {
        let mut store = Store::new();
        let snapshot = store.snapshot();
        let mut transaction = snapshot.transaction();
        assert_eq!(transaction.get(b"a"), None);
        transaction.insert(b"a", b"one")?;
        transaction.insert(b"b", b"")?;
        transaction.insert(b"", b"empty-key")?;
        assert_eq!(transaction.write_set().len(), 3);
        assert_eq!(transaction.get(b"a").as_deref(), Some(b"one".as_slice()));
        assert_eq!(snapshot.get(b"a"), None);
        store.commit(transaction)?;
        assert_eq!(store.revision(), 1);
        assert_eq!(
            store.snapshot().get(b"a").as_deref(),
            Some(b"one".as_slice())
        );
        assert_eq!(store.snapshot().get(b"b").as_deref(), Some(b"".as_slice()));
        assert_eq!(
            store.snapshot().get(b"").as_deref(),
            Some(b"empty-key".as_slice())
        );
        assert_eq!(snapshot.get(b"a"), None);
        Ok(())
    }

    #[test]
    fn snapshots_of_one_revision_do_not_alias_mutable_bytes() -> Result<(), KvError> {
        let mut store = Store::new();
        commit_insert(&mut store, b"k", b"alpha")?;
        let first = store.snapshot();
        let second = store.snapshot();
        let first_root = first.testing_root().ok_or(KvError::Corrupt)?;
        let second_root = second.testing_root().ok_or(KvError::Corrupt)?;
        let first_leaf = tree::leaf_address(first_root, b"k");
        let second_leaf = tree::leaf_address(second_root, b"k");
        assert_eq!(first_leaf, second_leaf);

        let mut owned = first.get(b"k").ok_or(KvError::Corrupt)?;
        owned[0] = b'Z';
        assert_eq!(first.get(b"k").as_deref(), Some(b"alpha".as_slice()));
        assert_eq!(second.get(b"k").as_deref(), Some(b"alpha".as_slice()));

        let mut transaction = first.transaction();
        transaction.insert(b"k", b"beta")?;
        store.commit(transaction)?;
        assert_eq!(first.get(b"k").as_deref(), Some(b"alpha".as_slice()));
        assert_eq!(second.get(b"k").as_deref(), Some(b"alpha".as_slice()));
        assert_eq!(tree::leaf_address(first_root, b"k"), first_leaf);
        let published = store.snapshot();
        let published_root = published.testing_root().ok_or(KvError::Corrupt)?;
        assert_eq!(published.get(b"k").as_deref(), Some(b"beta".as_slice()));
        assert_ne!(tree::leaf_address(published_root, b"k"), first_leaf);
        Ok(())
    }

    #[test]
    fn fork_of_a_large_tree_does_not_copy_every_leaf() -> Result<(), KvError> {
        let mut store = Store::new();
        let mut transaction = store.snapshot().transaction();
        for index in 0..4_000_u32 {
            transaction.insert(&index.to_be_bytes(), &index.to_be_bytes())?;
        }
        store.commit(transaction)?;
        let snapshot = store.snapshot();
        let snap_root = snapshot.testing_root().ok_or(KvError::Corrupt)?;
        tree::assert_valid(snap_root).map_err(|_| KvError::Corrupt)?;
        let overlay = snapshot.transaction();
        let overlay_root = overlay.testing_root().ok_or(KvError::Corrupt)?;
        let before = tree::leaf_addresses(overlay_root);
        assert!(before.len() > 64, "tree did not grow enough leaves");
        let untouched = 2_500_u32.to_be_bytes();
        let shared_before = tree::leaf_address(overlay_root, &untouched);

        let mut fork = overlay.fork();
        let fork_before_root = fork.testing_root().ok_or(KvError::Corrupt)?;
        assert_eq!(tree::leaf_addresses(fork_before_root), before);
        fork.insert(&0_u32.to_be_bytes(), b"changed")?;
        let fork_root = fork.testing_root().ok_or(KvError::Corrupt)?;
        let after = tree::leaf_addresses(fork_root);
        let fresh = after.iter().filter(|addr| !before.contains(addr)).count();
        assert!(fresh < before.len());
        assert!(fresh <= 4, "fork copied {fresh} leaves");
        assert_eq!(tree::leaf_addresses(overlay_root), before);
        assert_eq!(tree::leaf_address(fork_root, &untouched), shared_before);
        assert_eq!(
            overlay.get(&0_u32.to_be_bytes()).as_deref(),
            Some(0_u32.to_be_bytes().as_slice())
        );
        assert_eq!(
            fork.get(&0_u32.to_be_bytes()).as_deref(),
            Some(b"changed".as_slice())
        );
        assert_eq!(fork.get(&untouched).as_deref(), Some(untouched.as_slice()));
        Ok(())
    }

    #[test]
    fn stale_dirty_commit_conflicts_and_clean_commit_does_not() -> Result<(), KvError> {
        let mut store = Store::new();
        commit_insert(&mut store, b"a", b"1")?;
        let stale = store.snapshot().transaction();
        let clean = store.snapshot().transaction();
        let mut writer = store.snapshot().transaction();
        writer.insert(b"a", b"2")?;
        assert_eq!(store.commit(writer)?, 2);
        assert_eq!(store.commit(stale.fork())?, 2);
        let mut stale_write = stale;
        stale_write.insert(b"b", b"nope")?;
        assert!(matches!(
            store.commit(stale_write),
            Err(KvError::Conflict { .. })
        ));
        assert_eq!(store.commit(clean)?, 2);
        assert_eq!(store.snapshot().get(b"a").as_deref(), Some(b"2".as_slice()));
        assert_eq!(store.snapshot().get(b"b"), None);
        Ok(())
    }

    #[test]
    fn scans_stay_ordered_across_splits_merges_and_replacement() -> Result<(), KvError> {
        let mut transaction = Store::new().snapshot().transaction();
        for index in (0..300_u32).rev() {
            transaction.insert(&index.to_be_bytes(), b"v")?;
        }
        transaction.insert(&20_u32.to_be_bytes(), b"replaced")?;
        let tx_root = transaction.testing_root().ok_or(KvError::Corrupt)?;
        tree::assert_valid(tx_root).map_err(|_| KvError::Corrupt)?;
        let forward: Vec<_> = transaction
            .scan(&KeyRange::all())
            .map(|(key, _)| key)
            .collect();
        let mut expected: Vec<_> = (0..300_u32)
            .map(|index| index.to_be_bytes().to_vec())
            .collect();
        expected.sort();
        assert_eq!(forward, expected);
        assert_eq!(
            transaction.get(&20_u32.to_be_bytes()).as_deref(),
            Some(b"replaced".as_slice())
        );

        let mut present = Vec::new();
        for index in 0..300_u32 {
            let key = index.to_be_bytes();
            if index % 3 == 0 {
                assert!(transaction.remove(&key)?);
            } else {
                present.push(key.to_vec());
            }
        }
        let tx_root = transaction.testing_root().ok_or(KvError::Corrupt)?;
        tree::assert_valid(tx_root).map_err(|_| KvError::Corrupt)?;
        let left: Vec<_> = transaction
            .scan(&KeyRange::all())
            .map(|(key, _)| key)
            .collect();
        assert_eq!(left, present);
        assert!(!transaction.remove(&0_u32.to_be_bytes())?);

        let bounded = KeyRange {
            lower: Bound::Included(10_u32.to_be_bytes().to_vec()),
            upper: Bound::Excluded(13_u32.to_be_bytes().to_vec()),
        };
        let keys: Vec<_> = transaction.scan(&bounded).map(|(key, _)| key).collect();
        assert_eq!(
            keys,
            vec![10_u32.to_be_bytes().to_vec(), 11_u32.to_be_bytes().to_vec()]
        );
        Ok(())
    }

    #[test]
    fn byte_counter_tracks_replacement_and_missing_delete_does_not_copy() -> Result<(), KvError> {
        let mut transaction = Store::new().snapshot().transaction();
        assert!(!transaction.remove(b"missing")?);
        assert!(!transaction.is_dirty());
        transaction.insert(b"key", b"0123456789")?;
        assert_eq!(transaction.bytes(), 13);
        let root = tree::leaf_address(
            transaction.testing_root().ok_or(KvError::Corrupt)?,
            b"missing",
        );
        assert!(!transaction.remove(b"missing")?);
        assert_eq!(
            tree::leaf_address(
                transaction.testing_root().ok_or(KvError::Corrupt)?,
                b"missing",
            ),
            root
        );
        assert_eq!(transaction.bytes(), 13);
        transaction.insert(b"key", b"abc")?;
        assert_eq!(transaction.bytes(), 6);
        assert!(transaction.remove(b"key")?);
        assert_eq!(transaction.bytes(), 0);
        assert_eq!(transaction.get(b"key"), None);
        Ok(())
    }
}
