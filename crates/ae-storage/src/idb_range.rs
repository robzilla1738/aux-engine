//! Key ranges for `IndexedDB` reads and cursors.
//!
//! Spec: `IndexedDB` §3.1 (`IDBKeyRange`). The store keeps keys as
//! caller-encoded bytes already in `IndexedDB` type order, so a range is a pair
//! of byte bounds. Open flags are preserved: an open bound leaves the edge key
//! outside the range, and a range whose bounds cross or meet with an open edge
//! is rejected before it reaches a scan.

use std::cmp::Ordering;

use ae_storage_kv::{Bound, KeyRange};

use crate::codec;
use crate::error::StorageError;
use crate::idb_key::IdbKey;

/// A bounded or unbounded range over record keys (`IDBKeyRange`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdbKeyRange {
    inner: KeyRange,
}

impl IdbKeyRange {
    /// Every key.
    #[must_use]
    pub fn all() -> Self {
        Self {
            inner: KeyRange::all(),
        }
    }

    /// Exactly `key`, with both bounds closed (`IDBKeyRange.only`).
    #[must_use]
    pub fn only(key: impl Into<Vec<u8>>) -> Self {
        let key = key.into();
        Self {
            inner: KeyRange {
                lower: Bound::Included(key.clone()),
                upper: Bound::Included(key),
            },
        }
    }

    /// Exactly the canonical encoding of `key` (`IDBKeyRange.only`).
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] when `key` is invalid.
    pub fn only_key(key: &IdbKey) -> Result<Self, StorageError> {
        Ok(Self::only(key.encode()?))
    }

    /// Keys at or above `key`; `open` excludes `key` itself.
    #[must_use]
    pub fn lower_bound(key: impl Into<Vec<u8>>, open: bool) -> Self {
        Self {
            inner: KeyRange {
                lower: edge(key.into(), open),
                upper: Bound::Unbounded,
            },
        }
    }

    /// Keys at or above the canonical encoding of `key`.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] when `key` is invalid.
    pub fn lower_bound_key(key: &IdbKey, open: bool) -> Result<Self, StorageError> {
        Ok(Self::lower_bound(key.encode()?, open))
    }

    /// Keys at or below `key`; `open` excludes `key` itself.
    #[must_use]
    pub fn upper_bound(key: impl Into<Vec<u8>>, open: bool) -> Self {
        Self {
            inner: KeyRange {
                lower: Bound::Unbounded,
                upper: edge(key.into(), open),
            },
        }
    }

    /// Keys at or below the canonical encoding of `key`.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] when `key` is invalid.
    pub fn upper_bound_key(key: &IdbKey, open: bool) -> Result<Self, StorageError> {
        Ok(Self::upper_bound(key.encode()?, open))
    }

    /// Keys between the canonical encodings of `lower` and `upper`.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] on invalid keys, inverted bounds,
    /// or equal keys with either edge open.
    pub fn bound_keys(
        lower: &IdbKey,
        upper: &IdbKey,
        lower_open: bool,
        upper_open: bool,
    ) -> Result<Self, StorageError> {
        Self::bound(lower.encode()?, upper.encode()?, lower_open, upper_open)
    }

    /// Keys between the two bounds.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidKeyRange`] when the bounds are inverted,
    /// or when they are equal and either edge is open.
    pub fn bound(
        lower: impl Into<Vec<u8>>,
        upper: impl Into<Vec<u8>>,
        lower_open: bool,
        upper_open: bool,
    ) -> Result<Self, StorageError> {
        let lower = lower.into();
        let upper = upper.into();
        let empty = match lower.cmp(&upper) {
            Ordering::Greater => true,
            Ordering::Equal => lower_open || upper_open,
            Ordering::Less => false,
        };
        if empty {
            return Err(StorageError::InvalidKeyRange);
        }
        Ok(Self {
            inner: KeyRange {
                lower: edge(lower, lower_open),
                upper: edge(upper, upper_open),
            },
        })
    }

    /// Lower edge key, or `None` when the range is unbounded below.
    #[must_use]
    pub fn lower(&self) -> Option<&[u8]> {
        match &self.inner.lower {
            Bound::Included(key) | Bound::Excluded(key) => Some(key),
            Bound::Unbounded => None,
        }
    }

    /// Whether the lower edge key is excluded (`IDBKeyRange.lowerOpen`).
    #[must_use]
    pub fn lower_open(&self) -> bool {
        matches!(&self.inner.lower, Bound::Excluded(_))
    }

    /// Upper edge key, or `None` when the range is unbounded above.
    #[must_use]
    pub fn upper(&self) -> Option<&[u8]> {
        match &self.inner.upper {
            Bound::Included(key) | Bound::Excluded(key) => Some(key),
            Bound::Unbounded => None,
        }
    }

    /// Whether the upper edge key is excluded (`IDBKeyRange.upperOpen`).
    #[must_use]
    pub fn upper_open(&self) -> bool {
        matches!(&self.inner.upper, Bound::Excluded(_))
    }

    /// Whether `key` is inside the range.
    #[must_use]
    pub fn contains(&self, key: &[u8]) -> bool {
        let above = match &self.inner.lower {
            Bound::Unbounded => true,
            Bound::Included(bound) => key >= bound.as_slice(),
            Bound::Excluded(bound) => key > bound.as_slice(),
        };
        let below = match &self.inner.upper {
            Bound::Unbounded => true,
            Bound::Included(bound) => key <= bound.as_slice(),
            Bound::Excluded(bound) => key < bound.as_slice(),
        };
        above && below
    }

    /// Translates this range into a tightened B+ tree [`KeyRange`] under `prefix`.
    ///
    /// When `suffix_follows_key` is `true` (secondary index entries carry a
    /// trailing primary-key part after the index key), closed upper bounds and
    /// open lower bounds advance via `prefix_successor` so all duplicate index
    /// entries are included or skipped cleanly.
    pub(crate) fn to_kv_range(&self, prefix: &[u8], suffix_follows_key: bool) -> KeyRange {
        let lower = match &self.inner.lower {
            Bound::Unbounded => Bound::Included(prefix.to_vec()),
            Bound::Included(k) => Bound::Included(encoded_with_prefix(prefix, k)),
            Bound::Excluded(k) => {
                let full = encoded_with_prefix(prefix, k);
                if suffix_follows_key {
                    codec::prefix_successor(&full).map_or(Bound::Excluded(full), Bound::Included)
                } else {
                    Bound::Excluded(full)
                }
            }
        };
        let upper = match &self.inner.upper {
            Bound::Unbounded => codec::prefix_range(prefix).upper,
            Bound::Included(k) => {
                let full = encoded_with_prefix(prefix, k);
                if suffix_follows_key {
                    codec::prefix_successor(&full).map_or(Bound::Unbounded, Bound::Excluded)
                } else {
                    Bound::Included(full)
                }
            }
            Bound::Excluded(k) => Bound::Excluded(encoded_with_prefix(prefix, k)),
        };
        KeyRange { lower, upper }
    }
}

fn encoded_with_prefix(prefix: &[u8], key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix.len() + key.len() + 2);
    out.extend_from_slice(prefix);
    codec::push_part(&mut out, key);
    out
}

fn edge(key: Vec<u8>, open: bool) -> Bound {
    if open {
        Bound::Excluded(key)
    } else {
        Bound::Included(key)
    }
}

#[cfg(test)]
mod tests {
    use super::IdbKeyRange;
    use crate::StorageError;

    #[test]
    fn only_and_single_sided_bounds_report_their_edges() {
        let only = IdbKeyRange::only(b"m");
        assert_eq!(only.lower(), Some(b"m".as_slice()));
        assert_eq!(only.upper(), Some(b"m".as_slice()));
        assert!(!only.lower_open());
        assert!(!only.upper_open());
        assert!(only.contains(b"m"));
        assert!(!only.contains(b"l"));
        assert!(!only.contains(b"n"));

        let lower = IdbKeyRange::lower_bound(b"c", true);
        assert_eq!(lower.lower(), Some(b"c".as_slice()));
        assert!(lower.lower_open());
        assert_eq!(lower.upper(), None);
        assert!(!lower.upper_open());
        assert!(!lower.contains(b"c"));
        assert!(lower.contains(b"d"));

        let upper = IdbKeyRange::upper_bound(b"x", false);
        assert_eq!(upper.lower(), None);
        assert_eq!(upper.upper(), Some(b"x".as_slice()));
        assert!(!upper.upper_open());
        assert!(upper.contains(b"x"));
        assert!(!upper.contains(b"y"));

        let all = IdbKeyRange::all();
        assert_eq!(all.lower(), None);
        assert_eq!(all.upper(), None);
        assert!(all.contains(b""));
        assert!(all.contains(b"zzz"));
    }

    #[test]
    fn bound_keeps_open_edges_out_and_rejects_empty_ranges() -> Result<(), StorageError> {
        let range = IdbKeyRange::bound(b"b", b"d", false, true)?;
        assert!(!range.contains(b"a"));
        assert!(range.contains(b"b"));
        assert!(range.contains(b"c"));
        assert!(!range.contains(b"d"));
        assert!(!range.contains(b"e"));

        let open = IdbKeyRange::bound(b"b", b"c", true, true)?;
        assert!(!open.contains(b"b"));
        assert!(!open.contains(b"c"));

        assert_eq!(
            IdbKeyRange::bound(b"d", b"b", false, false),
            Err(StorageError::InvalidKeyRange)
        );
        assert_eq!(
            IdbKeyRange::bound(b"b", b"b", false, false),
            Ok(IdbKeyRange::only(b"b"))
        );
        assert_eq!(
            IdbKeyRange::bound(b"b", b"b", true, false),
            Err(StorageError::InvalidKeyRange)
        );
        assert_eq!(
            IdbKeyRange::bound(b"b", b"b", false, true),
            Err(StorageError::InvalidKeyRange)
        );
        Ok(())
    }
}
