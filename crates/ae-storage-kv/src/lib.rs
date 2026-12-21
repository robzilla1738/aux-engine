#![forbid(unsafe_code)]

//! Pure-Rust MVCC B+ tree.
//!
//! Spec: Aux Engine SPEC §17 (transactional MVCC store with copy-on-write overlays).
//!
//! A [`Snapshot`] reads one committed revision. A [`Transaction`] started from
//! that snapshot writes a copy-on-write overlay and commits only when it is
//! clean or the store is still at that revision. Committed nodes are immutable
//! `Arc` values. [`Snapshot::get`] and [`Transaction::get`] return owned bytes,
//! so two snapshots of one revision do not alias mutable bytes. [`Transaction::fork`]
//! clones the root `Arc` and does not clone untouched leaves.
//!
//! [`DurableStore`] appends a checksummed write-ahead-log frame and `fsync`s
//! before a commit returns; recovery discards a torn tail frame, and compaction
//! rewrites a checksummed snapshot before truncating the log. A failed append
//! restores the previous in-memory revision so commit stays atomic.

use std::sync::Arc;

mod durable;
mod tree;

pub use durable::DurableStore;
pub use tree::{Bound, KeyRange, Scan};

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
    /// A tree node broke an internal invariant.
    Corrupt,
    /// A durable store directory or file does not exist.
    NotFound,
    /// A durable store already exists in the directory.
    AlreadyExists,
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
            Self::Io(message) => write!(formatter, "key-value durability: {message}"),
        }
    }
}

impl std::error::Error for KvError {}

/// Committed head of one store.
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
            revision: self.revision,
            root: Arc::clone(&self.root),
            bytes: self.bytes,
        }
    }

    /// Publishes a transaction's overlay.
    ///
    /// A clean transaction does not advance the revision. A dirty transaction
    /// conflicts when the store has moved since the transaction started.
    ///
    /// # Errors
    /// Returns [`KvError::Conflict`] when a dirty transaction is stale, or
    /// [`KvError::LengthOverflow`] when the next revision does not fit in `u64`.
    pub fn commit(&mut self, transaction: Transaction) -> Result<u64, KvError> {
        if !transaction.dirty {
            return Ok(self.revision);
        }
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
        self.root = transaction.root;
        self.bytes = transaction.bytes;
        Ok(self.revision)
    }

    /// Rebuilds a committed revision from ordered pairs.
    ///
    /// `pairs` is the full key set. Revision 0 is empty. A non-empty revision 0,
    /// or a key that appears twice, is corrupt.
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
///
/// Cloning a snapshot clones the root `Arc`. It does not copy leaves, and the
/// shared nodes have no interior mutability.
#[derive(Clone)]
pub struct Snapshot {
    revision: u64,
    root: Arc<tree::Node>,
    bytes: u64,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Snapshot")
            .field("revision", &self.revision)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl Snapshot {
    /// Revision this snapshot observes.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Sum of key and value lengths at this revision.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Owned copy of the value stored at `key`.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        tree::get(&self.root, key).map(<[u8]>::to_vec)
    }

    /// Ordered scan of the keys inside `range`.
    pub fn scan(&self, range: &KeyRange) -> Scan {
        tree::scan(&self.root, range)
    }

    /// Write overlay that shares this snapshot's nodes until the first edit.
    #[must_use]
    pub fn transaction(&self) -> Transaction {
        Transaction {
            base_revision: self.revision,
            root: Arc::clone(&self.root),
            bytes: self.bytes,
            dirty: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn testing_root(&self) -> &Arc<tree::Node> {
        &self.root
    }
}

/// Copy-on-write overlay of one snapshot.
pub struct Transaction {
    base_revision: u64,
    root: Arc<tree::Node>,
    bytes: u64,
    dirty: bool,
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Transaction")
            .field("base_revision", &self.base_revision)
            .field("bytes", &self.bytes)
            .field("dirty", &self.dirty)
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
    pub const fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Whether this overlay has written.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Owned copy of the value, including this overlay's uncommitted writes.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        tree::get(&self.root, key).map(<[u8]>::to_vec)
    }

    /// Ordered scan, including this overlay's uncommitted writes.
    pub fn scan(&self, range: &KeyRange) -> Scan {
        tree::scan(&self.root, range)
    }

    /// Shares every node with `self` until either overlay writes.
    #[must_use]
    pub fn fork(&self) -> Self {
        Self {
            base_revision: self.base_revision,
            root: Arc::clone(&self.root),
            bytes: self.bytes,
            dirty: self.dirty,
        }
    }

    /// Inserts or replaces `key`.
    ///
    /// # Errors
    /// Returns [`KvError::LengthOverflow`] when the byte counter overflows, or
    /// [`KvError::Corrupt`] when a node invariant fails.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        let old_len = tree::value_len(&self.root, key);
        let bytes = account_insert(self.bytes, key, old_len, value)?;
        self.root = tree::insert(&self.root, key, value.to_vec())?;
        self.bytes = bytes;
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
        let Some(old_len) = tree::value_len(&self.root, key) else {
            return Ok(false);
        };
        let total = len_sum(key, old_len)?;
        let root = tree::delete(&self.root, key)?;
        self.bytes = self.bytes.checked_sub(total).ok_or(KvError::Corrupt)?;
        self.root = root;
        self.dirty = true;
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn testing_root(&self) -> &Arc<tree::Node> {
        &self.root
    }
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
        let first_leaf = tree::leaf_address(first.testing_root(), b"k");
        let second_leaf = tree::leaf_address(second.testing_root(), b"k");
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
        assert_eq!(tree::leaf_address(first.testing_root(), b"k"), first_leaf);
        let published = store.snapshot();
        assert_eq!(published.get(b"k").as_deref(), Some(b"beta".as_slice()));
        assert_ne!(
            tree::leaf_address(published.testing_root(), b"k"),
            first_leaf
        );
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
        tree::assert_valid(snapshot.testing_root()).map_err(|_| KvError::Corrupt)?;
        let overlay = snapshot.transaction();
        let before = tree::leaf_addresses(overlay.testing_root());
        assert!(before.len() > 64, "tree did not grow enough leaves");
        let untouched = 2_500_u32.to_be_bytes();
        let shared_before = tree::leaf_address(overlay.testing_root(), &untouched);

        let mut fork = overlay.fork();
        assert_eq!(tree::leaf_addresses(fork.testing_root()), before);
        fork.insert(&0_u32.to_be_bytes(), b"changed")?;
        let after = tree::leaf_addresses(fork.testing_root());
        let fresh = after.iter().filter(|addr| !before.contains(addr)).count();
        assert!(fresh < before.len());
        assert!(fresh <= 4, "fork copied {fresh} leaves");
        assert_eq!(tree::leaf_addresses(overlay.testing_root()), before);
        assert_eq!(
            tree::leaf_address(fork.testing_root(), &untouched),
            shared_before
        );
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
        tree::assert_valid(transaction.testing_root()).map_err(|_| KvError::Corrupt)?;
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
        tree::assert_valid(transaction.testing_root()).map_err(|_| KvError::Corrupt)?;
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
        let root = tree::leaf_address(transaction.testing_root(), b"missing");
        assert!(!transaction.remove(b"missing")?);
        assert_eq!(
            tree::leaf_address(transaction.testing_root(), b"missing"),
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
