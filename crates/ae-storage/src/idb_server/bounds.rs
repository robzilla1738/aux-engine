//! Turning a key range into the byte range that holds its records.
//!
//! A record's slot is `prefix ‖ primary key`; an index entry's is
//! `prefix ‖ index key ‖ primary key`. Key encodings are prefix-free, so the
//! slots that begin with `prefix ‖ key` are exactly those for that key.

use ae_storage_kv::{Bound, KeyRange};

use crate::codec::prefix_successor;
use crate::idb_range::IdbKeyRange;

use super::view::under;

pub(super) fn join(prefix: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut out = prefix.to_vec();
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

/// The lower bound that skips every slot starting with `start`.
pub(super) fn after_all(start: &[u8]) -> Bound {
    prefix_successor(start).map_or(Bound::Unbounded, Bound::Included)
}

/// The upper bound that admits every slot starting with `start`.
pub(super) fn through_all(start: &[u8]) -> Bound {
    prefix_successor(start).map_or(Bound::Unbounded, Bound::Excluded)
}

/// Record slots of the keys in `range`.
pub(super) fn record_range(prefix: &[u8], range: &IdbKeyRange) -> KeyRange {
    let mut out = under(prefix);
    if let Some(key) = range.lower() {
        let slot = join(prefix, &[key]);
        out.lower = if range.lower_open() {
            Bound::Excluded(slot)
        } else {
            Bound::Included(slot)
        };
    }
    if let Some(key) = range.upper() {
        let slot = join(prefix, &[key]);
        out.upper = if range.upper_open() {
            Bound::Excluded(slot)
        } else {
            Bound::Included(slot)
        };
    }
    out
}

/// Index entry slots of the index keys in `range`.
pub(super) fn index_range(prefix: &[u8], range: &IdbKeyRange) -> KeyRange {
    let mut out = under(prefix);
    if let Some(key) = range.lower() {
        let start = join(prefix, &[key]);
        out.lower = if range.lower_open() {
            after_all(&start)
        } else {
            Bound::Included(start)
        };
    }
    if let Some(key) = range.upper() {
        let start = join(prefix, &[key]);
        out.upper = if range.upper_open() {
            Bound::Excluded(start)
        } else {
            through_all(&start)
        };
    }
    out
}

/// Narrows `range.lower` to `bound` if that admits less.
pub(super) fn raise(range: &mut KeyRange, bound: Bound) {
    let tighter = match (&range.lower, &bound) {
        (_, Bound::Unbounded) => false,
        (Bound::Unbounded, _) => true,
        (Bound::Included(old) | Bound::Excluded(old), Bound::Excluded(new)) => new >= old,
        (Bound::Included(old) | Bound::Excluded(old), Bound::Included(new)) => new > old,
    };
    if tighter {
        range.lower = bound;
    }
}

/// Narrows `range.upper` to `bound` if that admits less.
pub(super) fn lower(range: &mut KeyRange, bound: Bound) {
    let tighter = match (&range.upper, &bound) {
        (_, Bound::Unbounded) => false,
        (Bound::Unbounded, _) => true,
        (Bound::Included(old) | Bound::Excluded(old), Bound::Excluded(new)) => new <= old,
        (Bound::Included(old) | Bound::Excluded(old), Bound::Included(new)) => new < old,
    };
    if tighter {
        range.upper = bound;
    }
}
