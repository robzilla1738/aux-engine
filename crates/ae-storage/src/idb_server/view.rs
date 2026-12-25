//! One transaction's view of the store: its own uncommitted writes over the
//! committed revision.
//!
//! Transaction scheduling guarantees that no other transaction writes the
//! stores in scope while this one is live, so the committed revision may move
//! underneath without changing anything this view reads.

use std::collections::BTreeMap;
use std::iter::Peekable;

use ae_storage_kv::{Bound, Entry, KeyRange, Scan, Snapshot};

use crate::codec::prefix_successor;
use crate::error::StorageError;

/// Uncommitted writes; `None` marks a deletion.
pub(super) type Overlay = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

/// Every key that starts with `prefix`.
pub(super) fn under(prefix: &[u8]) -> KeyRange {
    KeyRange {
        lower: Bound::Included(prefix.to_vec()),
        upper: prefix_successor(prefix).map_or(Bound::Unbounded, Bound::Excluded),
    }
}

fn is_empty(range: &KeyRange) -> bool {
    match (&range.lower, &range.upper) {
        (Bound::Unbounded, _) | (_, Bound::Unbounded) => false,
        (Bound::Included(low), Bound::Included(high)) => low > high,
        (Bound::Included(low) | Bound::Excluded(low), Bound::Excluded(high))
        | (Bound::Excluded(low), Bound::Included(high)) => low >= high,
    }
}

fn std_bounds(range: &KeyRange) -> (std::ops::Bound<&[u8]>, std::ops::Bound<&[u8]>) {
    (std_bound(&range.lower), std_bound(&range.upper))
}

fn std_bound(bound: &Bound) -> std::ops::Bound<&[u8]> {
    match bound {
        Bound::Unbounded => std::ops::Bound::Unbounded,
        Bound::Included(key) => std::ops::Bound::Included(key),
        Bound::Excluded(key) => std::ops::Bound::Excluded(key),
    }
}

/// Committed data plus one transaction's writes.
pub(super) struct View<'a> {
    pub(super) committed: &'a Snapshot,
    pub(super) overlay: &'a mut Overlay,
}

impl View<'_> {
    pub(super) fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        match self.overlay.get(key) {
            Some(written) => Ok(written.clone()),
            None => Ok(self.committed.try_get(key)?),
        }
    }

    pub(super) fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.overlay.insert(key, Some(value));
    }

    pub(super) fn remove(&mut self, key: Vec<u8>) {
        self.overlay.insert(key, None);
    }

    /// Entries of `range` in ascending order, read one at a time.
    pub(super) fn scan(&self, range: &KeyRange) -> Merge<'_> {
        if is_empty(range) {
            return Merge {
                committed: None,
                peeked: None,
                written: None,
            };
        }
        Merge {
            committed: Some(self.committed.scan(range)),
            peeked: None,
            written: Some(self.overlay.range::<[u8], _>(std_bounds(range)).peekable()),
        }
    }

    /// The first entry of `range`.
    pub(super) fn first(&self, range: &KeyRange) -> Result<Option<Entry>, StorageError> {
        self.scan(range).next().transpose()
    }

    /// The last entry of `range`, found by seeking rather than scanning.
    pub(super) fn last(&self, range: &KeyRange) -> Result<Option<Entry>, StorageError> {
        let mut range = range.clone();
        loop {
            if is_empty(&range) {
                return Ok(None);
            }
            let committed = self.committed.last(&range)?;
            let written = self
                .overlay
                .range::<[u8], _>(std_bounds(&range))
                .next_back();
            match (committed, written) {
                (None, None) => return Ok(None),
                (Some(found), None) => return Ok(Some(found)),
                (Some(found), Some((key, _))) if found.0 > *key => return Ok(Some(found)),
                (_, Some((key, Some(value)))) => return Ok(Some((key.clone(), value.clone()))),
                (_, Some((key, None))) => range.upper = Bound::Excluded(key.clone()),
            }
        }
    }

    /// Removes every key under `prefix`.
    pub(super) fn remove_under(&mut self, prefix: &[u8]) -> Result<(), StorageError> {
        let keys = self
            .scan(&under(prefix))
            .map(|entry| entry.map(|(key, _)| key))
            .collect::<Result<Vec<_>, _>>()?;
        for key in keys {
            self.remove(key);
        }
        Ok(())
    }
}

type Written<'a> = std::collections::btree_map::Range<'a, Vec<u8>, Option<Vec<u8>>>;

/// Ascending merge of the committed scan and the overlay.
pub(super) struct Merge<'a> {
    committed: Option<Scan>,
    peeked: Option<(Vec<u8>, Vec<u8>)>,
    written: Option<Peekable<Written<'a>>>,
}

impl Merge<'_> {
    /// Fills `peeked` from the committed scan. A scan that stopped because a
    /// page could not be read is an error, not the end of the data.
    fn fill(&mut self) -> Result<(), StorageError> {
        if self.peeked.is_none()
            && let Some(scan) = self.committed.as_mut()
        {
            self.peeked = scan.next();
            if self.peeked.is_none() {
                let failed = scan.error().cloned();
                self.committed = None;
                if let Some(error) = failed {
                    return Err(error.into());
                }
            }
        }
        Ok(())
    }
}

impl Iterator for Merge<'_> {
    type Item = Result<(Vec<u8>, Vec<u8>), StorageError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Err(error) = self.fill() {
                self.written = None;
                return Some(Err(error));
            }
            let written = self.written.as_mut().and_then(Peekable::peek);
            let order = match (self.peeked.as_ref(), written) {
                (None, None) => return None,
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some((old, _)), Some((new, _))) => old.cmp(new),
            };
            if order == std::cmp::Ordering::Less {
                return self.peeked.take().map(Ok);
            }
            if order == std::cmp::Ordering::Equal {
                self.peeked = None;
            }
            let (key, value) = self.written.as_mut()?.next()?;
            if let Some(value) = value {
                return Some(Ok((key.clone(), value.clone())));
            }
        }
    }
}
