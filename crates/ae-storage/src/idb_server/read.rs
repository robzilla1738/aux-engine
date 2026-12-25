//! Reads: `get`, `getAll`, `count`, and cursor steps.
//!
//! Spec: W3C `IndexedDB` 3.0 §6.2–§6.4 (retrieval) and §6.7 (cursor
//! iteration). A cursor carries its own position, so each step is one seek and
//! the server holds no cursor state.

use ae_storage_kv::{Bound, KeyRange};

use crate::idb_key::split_encoded;
use crate::idb_range::IdbKeyRange;

use super::bounds::{after_all, index_range, join, lower, raise, record_range, through_all};
use super::catalog::{IndexMeta, index_prefix, record_prefix};
use super::proto::{Direction, ErrorKind, Output, Record, Seek, Want};
use super::records::{OpResult, Target, backend, unframe};
use super::view::{View, under};

/// What is being walked: a store's records, or an index's entries.
#[derive(Clone, Copy)]
pub(super) struct Walk<'a> {
    pub(super) target: Target<'a>,
    pub(super) index: Option<&'a IndexMeta>,
}

/// One position reached.
struct Hit {
    slot: Vec<u8>,
    key: Vec<u8>,
    primary_key: Vec<u8>,
    /// The record's frame when walking a store.
    stored: Vec<u8>,
}

impl Walk<'_> {
    fn prefix(&self) -> Vec<u8> {
        match self.index {
            Some(index) => index_prefix(self.target.database, self.target.store.id, index.id),
            None => record_prefix(self.target.database, self.target.store.id),
        }
    }

    fn slots(&self, range: &IdbKeyRange) -> KeyRange {
        if self.index.is_some() {
            index_range(&self.prefix(), range)
        } else {
            record_range(&self.prefix(), range)
        }
    }

    fn hit(&self, slot: Vec<u8>, stored: Vec<u8>) -> OpResult<Hit> {
        let suffix = slot.get(self.prefix().len()..).ok_or(ErrorKind::Unknown)?;
        let (key, primary_key) = if self.index.is_some() {
            backend(split_encoded(suffix))?
        } else {
            (suffix, suffix)
        };
        Ok(Hit {
            key: key.to_vec(),
            primary_key: primary_key.to_vec(),
            slot,
            stored,
        })
    }

    fn value(&self, view: &View<'_>, hit: &Hit) -> OpResult<Vec<u8>> {
        if self.index.is_none() {
            return Ok(unframe(&hit.stored)?.value.to_vec());
        }
        let slot = self.target.record(&hit.primary_key);
        let bytes = backend(view.get(&slot))?.ok_or(ErrorKind::Unknown)?;
        Ok(unframe(&bytes)?.value.to_vec())
    }

    /// Narrows `range` to what lies beyond `hit`.
    fn pass(&self, range: &mut KeyRange, hit: &Hit, direction: Direction) {
        let key_start = || join(&self.prefix(), &[&hit.key]);
        match (direction.is_reverse(), direction.is_unique()) {
            (false, false) => range.lower = Bound::Excluded(hit.slot.clone()),
            (false, true) => range.lower = after_all(&key_start()),
            (true, false) => range.upper = Bound::Excluded(hit.slot.clone()),
            (true, true) => range.upper = Bound::Excluded(key_start()),
        }
    }

    /// The next position in `range` going `direction`.
    fn step(
        &self,
        view: &View<'_>,
        range: &KeyRange,
        direction: Direction,
    ) -> OpResult<Option<Hit>> {
        let found = if direction.is_reverse() {
            backend(view.last(range))?
        } else {
            backend(view.first(range))?
        };
        let Some((mut slot, mut stored)) = found else {
            return Ok(None);
        };
        // `prevunique` reports the record with the lowest primary key.
        if direction == Direction::PrevUnique && self.index.is_some() {
            let hit = self.hit(slot, stored)?;
            let same_key = under(&join(&self.prefix(), &[&hit.key]));
            (slot, stored) = backend(view.first(&same_key))?.ok_or(ErrorKind::Unknown)?;
        }
        self.hit(slot, stored).map(Some)
    }

    /// Calls `each` for the matches in order until it returns `false`.
    fn visit(
        &self,
        view: &View<'_>,
        range: &IdbKeyRange,
        direction: Direction,
        mut each: impl FnMut(Hit) -> OpResult<bool>,
    ) -> OpResult<()> {
        let mut slots = self.slots(range);
        if direction == Direction::Next
            || (direction == Direction::NextUnique && self.index.is_none())
        {
            for entry in view.scan(&slots) {
                let (slot, stored) = backend(entry)?;
                if !each(self.hit(slot, stored)?)? {
                    break;
                }
            }
            return Ok(());
        }
        while let Some(hit) = self.step(view, &slots, direction)? {
            self.pass(&mut slots, &hit, direction);
            if !each(hit)? {
                break;
            }
        }
        Ok(())
    }

    /// `get` and `getKey`.
    pub(super) fn get(
        &self,
        view: &View<'_>,
        range: &IdbKeyRange,
        keys_only: bool,
    ) -> OpResult<Output> {
        let Some(hit) = self.step(view, &self.slots(range), Direction::Next)? else {
            return Ok(Output::Nothing);
        };
        if keys_only {
            return Ok(Output::Key(hit.primary_key));
        }
        self.value(view, &hit).map(Output::Value)
    }

    /// `getAll`, `getAllKeys`, and `getAllRecords`.
    pub(super) fn get_all(
        &self,
        view: &View<'_>,
        range: &IdbKeyRange,
        limit: Option<u32>,
        direction: Direction,
        want: Want,
    ) -> OpResult<Output> {
        let limit = limit.map_or(usize::MAX, |limit| limit as usize);
        let mut values = Vec::new();
        let mut keys = Vec::new();
        let mut records = Vec::new();
        if limit > 0 {
            let mut taken = 0_usize;
            self.visit(view, range, direction, |hit| {
                match want {
                    Want::Values => values.push(self.value(view, &hit)?),
                    Want::Keys => keys.push(hit.primary_key),
                    Want::Records => records.push(Record {
                        value: self.value(view, &hit)?,
                        key: hit.key,
                        primary_key: hit.primary_key,
                    }),
                }
                taken += 1;
                Ok(taken < limit)
            })?;
        }
        Ok(match want {
            Want::Values => Output::Values(values),
            Want::Keys => Output::Keys(keys),
            Want::Records => Output::Records(records),
        })
    }

    /// `count`.
    pub(super) fn count(&self, view: &View<'_>, range: &IdbKeyRange) -> OpResult<Output> {
        let mut count = 0_u64;
        self.visit(view, range, Direction::Next, |_| {
            count += 1;
            Ok(true)
        })?;
        Ok(Output::Count(count))
    }

    /// The slots still ahead of a cursor standing at `seek`.
    fn ahead(&self, range: &IdbKeyRange, direction: Direction, seek: &Seek) -> KeyRange {
        let prefix = self.prefix();
        let mut slots = self.slots(range);
        let indexed = self.index.is_some();
        if let Some((key, primary)) = &seek.after {
            let slot = if indexed {
                join(&prefix, &[key, primary])
            } else {
                join(&prefix, &[primary])
            };
            let key_start = join(&prefix, &[key]);
            match (direction.is_reverse(), direction.is_unique() && indexed) {
                (false, false) => raise(&mut slots, Bound::Excluded(slot)),
                (false, true) => raise(&mut slots, after_all(&key_start)),
                (true, false) => lower(&mut slots, Bound::Excluded(slot)),
                (true, true) => lower(&mut slots, Bound::Excluded(key_start)),
            }
        }
        if let Some(key) = &seek.key {
            let start = join(&prefix, &[key]);
            let exact = seek
                .primary_key
                .as_ref()
                .map(|primary| join(&prefix, &[key, primary]));
            if direction.is_reverse() {
                let bound = match exact {
                    Some(slot) => Bound::Included(slot),
                    None if indexed => through_all(&start),
                    None => Bound::Included(start),
                };
                lower(&mut slots, bound);
            } else {
                raise(&mut slots, Bound::Included(exact.unwrap_or(start)));
            }
        }
        slots
    }

    /// One cursor request: `openCursor`, `continue`, or `advance`.
    pub(super) fn iterate(
        &self,
        view: &View<'_>,
        range: &IdbKeyRange,
        direction: Direction,
        seek: &Seek,
        values: bool,
    ) -> OpResult<Output> {
        let mut slots = self.ahead(range, direction, seek);
        let mut remaining = seek.count.max(1);
        while let Some(hit) = self.step(view, &slots, direction)? {
            remaining -= 1;
            if remaining > 0 {
                self.pass(&mut slots, &hit, direction);
                continue;
            }
            let value = if values {
                self.value(view, &hit)?
            } else {
                Vec::new()
            };
            return Ok(Output::Cursor(Some(Record {
                key: hit.key,
                primary_key: hit.primary_key,
                value,
            })));
        }
        Ok(Output::Cursor(None))
    }
}
