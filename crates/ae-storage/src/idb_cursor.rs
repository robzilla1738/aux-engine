//! Object store and index cursors.
//!
//! Spec: `IndexedDB` §3.6 (`IDBCursor`). A cursor is the position and direction
//! of one request; the transaction runs each step against its own overlay, so a
//! write made between steps is visible to the next one. Selection works on the
//! ordered rows the store returns: records arrive in primary-key order and index
//! entries in `(index key, primary key)` order, and a cursor picks the first row
//! after (or before) its position.

use crate::idb::IndexedRecord;
use crate::idb_range::IdbKeyRange;

/// Direction of a cursor (`IDBCursor.direction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorDirection {
    /// Ascending, every record.
    Next,
    /// Ascending, the first record of each index key.
    NextUnique,
    /// Descending, every record.
    Prev,
    /// Descending, the first record of each index key.
    PrevUnique,
}

impl CursorDirection {
    /// Whether the cursor walks toward smaller keys.
    #[must_use]
    pub const fn is_reverse(self) -> bool {
        matches!(self, Self::Prev | Self::PrevUnique)
    }

    /// Whether the cursor skips later records that share an index key.
    #[must_use]
    pub const fn is_unique(self) -> bool {
        matches!(self, Self::NextUnique | Self::PrevUnique)
    }
}

/// One record returned by a [`StoreCursor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordEntry {
    /// Primary key.
    pub key: Vec<u8>,
    /// Stored value bytes.
    pub value: Vec<u8>,
}

/// Cursor over the records of one object store.
///
/// The cursor holds only its position. [`crate::IdbTransaction::step`] re-reads
/// the store each time, so a record written after the cursor opened is reached
/// on a later step.
#[derive(Debug, Clone)]
pub struct StoreCursor {
    store: String,
    range: IdbKeyRange,
    direction: CursorDirection,
    position: Option<Vec<u8>>,
    current: Option<RecordEntry>,
    done: bool,
}

impl StoreCursor {
    pub(crate) const fn new(store: String, range: IdbKeyRange, direction: CursorDirection) -> Self {
        Self {
            store,
            range,
            direction,
            position: None,
            current: None,
            done: false,
        }
    }

    /// Object store this cursor reads.
    #[must_use]
    pub fn store(&self) -> &str {
        &self.store
    }

    /// Key range every returned record is inside.
    #[must_use]
    pub const fn range(&self) -> &IdbKeyRange {
        &self.range
    }

    /// Traversal direction.
    #[must_use]
    pub const fn direction(&self) -> CursorDirection {
        self.direction
    }

    /// Record returned by the most recent step, if any.
    #[must_use]
    pub const fn current(&self) -> Option<&RecordEntry> {
        self.current.as_ref()
    }

    /// Primary key of the most recent record.
    #[must_use]
    pub fn key(&self) -> Option<&[u8]> {
        self.current.as_ref().map(|entry| entry.key.as_slice())
    }

    /// Whether a step ran past the last record.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        self.done
    }

    pub(crate) fn position(&self) -> Option<&[u8]> {
        self.position.as_deref()
    }

    pub(crate) fn advance(&mut self, entry: RecordEntry) -> RecordEntry {
        self.position = Some(entry.key.clone());
        self.current = Some(entry.clone());
        entry
    }

    pub(crate) const fn finish(&mut self) {
        self.done = true;
    }
}

/// One index entry returned by an [`IndexCursor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    /// Index key the record was found under.
    pub index_key: Vec<u8>,
    /// Primary key of the record.
    pub primary_key: Vec<u8>,
    /// Stored value bytes.
    pub value: Vec<u8>,
}

/// Cursor over the entries of one secondary index.
#[derive(Debug, Clone)]
pub struct IndexCursor {
    store: String,
    index: String,
    range: IdbKeyRange,
    direction: CursorDirection,
    position: Option<(Vec<u8>, Vec<u8>)>,
    current: Option<IndexEntry>,
    done: bool,
}

impl IndexCursor {
    pub(crate) const fn new(
        store: String,
        index: String,
        range: IdbKeyRange,
        direction: CursorDirection,
    ) -> Self {
        Self {
            store,
            index,
            range,
            direction,
            position: None,
            current: None,
            done: false,
        }
    }

    /// Object store the index belongs to.
    #[must_use]
    pub fn store(&self) -> &str {
        &self.store
    }

    /// Index this cursor reads.
    #[must_use]
    pub fn index(&self) -> &str {
        &self.index
    }

    /// Key range every returned index key is inside.
    #[must_use]
    pub const fn range(&self) -> &IdbKeyRange {
        &self.range
    }

    /// Traversal direction.
    #[must_use]
    pub const fn direction(&self) -> CursorDirection {
        self.direction
    }

    /// Entry returned by the most recent step, if any.
    #[must_use]
    pub const fn current(&self) -> Option<&IndexEntry> {
        self.current.as_ref()
    }

    /// Index key of the most recent entry (`IDBCursor.key`).
    #[must_use]
    pub fn key(&self) -> Option<&[u8]> {
        self.current
            .as_ref()
            .map(|entry| entry.index_key.as_slice())
    }

    /// Primary key of the most recent entry (`IDBCursor.primaryKey`).
    #[must_use]
    pub fn primary_key(&self) -> Option<&[u8]> {
        self.current
            .as_ref()
            .map(|entry| entry.primary_key.as_slice())
    }

    /// Whether a step ran past the last entry.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        self.done
    }

    pub(crate) fn position(&self) -> Option<(&[u8], &[u8])> {
        self.position
            .as_ref()
            .map(|(index_key, primary_key)| (index_key.as_slice(), primary_key.as_slice()))
    }

    pub(crate) fn advance(&mut self, entry: IndexEntry) -> IndexEntry {
        self.position = Some((entry.index_key.clone(), entry.primary_key.clone()));
        self.current = Some(entry.clone());
        entry
    }

    pub(crate) const fn finish(&mut self) {
        self.done = true;
    }
}

/// First record row at or after the cursor position, or before it when reverse.
///
/// Object store keys are unique, so `NextUnique` and `PrevUnique` select the
/// same rows as `Next` and `Prev`.
#[cfg(test)]
pub(crate) fn select_record(
    entries: &[(Vec<u8>, Vec<u8>)],
    position: Option<&[u8]>,
    direction: CursorDirection,
) -> Option<usize> {
    if direction.is_reverse() {
        entries
            .iter()
            .rposition(|(key, _)| position.is_none_or(|seen| key.as_slice() < seen))
    } else {
        entries
            .iter()
            .position(|(key, _)| position.is_none_or(|seen| key.as_slice() > seen))
    }
}

/// First index row after the cursor position, or before it when reverse.
pub(crate) fn select_index(
    entries: &[IndexedRecord],
    position: Option<(&[u8], &[u8])>,
    direction: CursorDirection,
) -> Option<usize> {
    if direction.is_reverse() {
        entries
            .iter()
            .rposition(|entry| before(entry, position, direction.is_unique()))
    } else {
        entries
            .iter()
            .position(|entry| after(entry, position, direction.is_unique()))
    }
}

fn after(entry: &IndexedRecord, position: Option<(&[u8], &[u8])>, unique: bool) -> bool {
    match position {
        None => true,
        Some((index_key, _)) if unique => entry.index_key.as_slice() > index_key,
        Some((index_key, primary_key)) => {
            (entry.index_key.as_slice(), entry.primary_key.as_slice()) > (index_key, primary_key)
        }
    }
}

fn before(entry: &IndexedRecord, position: Option<(&[u8], &[u8])>, unique: bool) -> bool {
    match position {
        None => true,
        Some((index_key, _)) if unique => entry.index_key.as_slice() < index_key,
        Some((index_key, primary_key)) => {
            (entry.index_key.as_slice(), entry.primary_key.as_slice()) < (index_key, primary_key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CursorDirection, IndexedRecord, select_index, select_record};

    fn records() -> Vec<(Vec<u8>, Vec<u8>)> {
        [b"a", b"c", b"e"]
            .into_iter()
            .map(|key| (key.to_vec(), key.to_vec()))
            .collect()
    }

    fn indexed() -> Vec<IndexedRecord> {
        [("ada", "2"), ("ada", "7"), ("bob", "1"), ("bob", "5")]
            .into_iter()
            .map(|(index_key, primary_key)| IndexedRecord {
                index_key: index_key.as_bytes().to_vec(),
                primary_key: primary_key.as_bytes().to_vec(),
                value: Vec::new(),
            })
            .collect()
    }

    #[test]
    fn record_selection_walks_both_ways_from_start_and_position() {
        let rows = records();
        assert_eq!(select_record(&rows, None, CursorDirection::Next), Some(0));
        assert_eq!(
            select_record(&rows, Some(b"a"), CursorDirection::Next),
            Some(1)
        );
        assert_eq!(
            select_record(&rows, Some(b"c"), CursorDirection::Next),
            Some(2)
        );
        assert_eq!(
            select_record(&rows, Some(b"e"), CursorDirection::Next),
            None
        );
        assert_eq!(select_record(&rows, None, CursorDirection::Prev), Some(2));
        assert_eq!(
            select_record(&rows, Some(b"e"), CursorDirection::Prev),
            Some(1)
        );
        assert_eq!(
            select_record(&rows, Some(b"a"), CursorDirection::Prev),
            None
        );
        assert_eq!(
            select_record(&rows, Some(b"b"), CursorDirection::Next),
            Some(1)
        );
        assert_eq!(
            select_record(&rows, Some(b"b"), CursorDirection::Prev),
            Some(0)
        );
        assert_eq!(
            select_record(&rows, Some(b"e"), CursorDirection::NextUnique),
            None
        );
    }

    #[test]
    fn index_selection_orders_by_index_then_primary_and_skips_duplicates_when_unique() {
        let rows = indexed();
        let next = CursorDirection::Next;
        assert_eq!(select_index(&rows, None, next), Some(0));
        assert_eq!(select_index(&rows, Some((b"ada", b"2")), next), Some(1));
        assert_eq!(select_index(&rows, Some((b"ada", b"7")), next), Some(2));
        assert_eq!(select_index(&rows, Some((b"bob", b"5")), next), None);

        let unique = CursorDirection::NextUnique;
        assert_eq!(select_index(&rows, None, unique), Some(0));
        assert_eq!(select_index(&rows, Some((b"ada", b"2")), unique), Some(2));
        assert_eq!(select_index(&rows, Some((b"bob", b"1")), unique), None);

        let prev = CursorDirection::Prev;
        assert_eq!(select_index(&rows, None, prev), Some(3));
        assert_eq!(select_index(&rows, Some((b"bob", b"5")), prev), Some(2));
        assert_eq!(select_index(&rows, Some((b"ada", b"2")), prev), None);

        let prev_unique = CursorDirection::PrevUnique;
        assert_eq!(select_index(&rows, None, prev_unique), Some(3));
        assert_eq!(
            select_index(&rows, Some((b"bob", b"5")), prev_unique),
            Some(1)
        );
        assert_eq!(select_index(&rows, Some((b"ada", b"7")), prev_unique), None);
    }
}
