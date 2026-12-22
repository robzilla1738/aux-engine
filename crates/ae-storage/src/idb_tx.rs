//! `IndexedDB` transactions over object stores, key ranges, and cursors.
//!
//! Spec: `IndexedDB` §3.5 (`IDBTransaction`) and §3.6 (`IDBCursor`). A
//! transaction runs on one [`StorageTx`] overlay: it reads its own uncommitted
//! writes, reaches only the stores in its scope, and publishes on
//! [`IdbTransaction::commit`]. Dropping it discards the overlay, and a
//! versionchange transaction can create or delete stores and indexes while it
//! holds the requested version.
//!
//! Cursors keep only a position, so [`IdbTransaction::step`] and
//! [`IdbTransaction::step_index`] re-read the overlay: a record inserted
//! between two steps is reached by the next step.

use crate::clone::{Graph, NodeId};
use crate::codec::valid_name;
use crate::error::StorageError;
use crate::idb::{
    IndexOptions, IndexSpec, IndexedRecord, StoreOptions, index_entries_in, record_keys_in,
    records_in, step_record_seek,
};
use crate::idb_cursor::{
    CursorDirection, IndexCursor, IndexEntry, RecordEntry, StoreCursor, select_index,
};
use crate::idb_key::IdbKey;
use crate::idb_range::IdbKeyRange;
use crate::{Partition, StorageTx, TxMode};

/// Durability hint (`IDBTransactionDurability`, W3C `IndexedDB` 3.0 §3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IdbDurability {
    /// Browser default (relaxed durability matching Chromium).
    #[default]
    Default,
    /// Strict `fsync` before acknowledging commit.
    Strict,
    /// Relaxed OS-buffered commit.
    Relaxed,
}

/// Transaction mode (`IDBTransaction.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdbMode {
    /// Reads the overlay; writes fail.
    ReadOnly,
    /// Reads and writes the stores in scope.
    ReadWrite,
    /// Creates and deletes stores and indexes and can raise the version.
    VersionChange,
}

impl IdbMode {
    const fn overlay(self) -> TxMode {
        match self {
            Self::ReadOnly => TxMode::ReadOnly,
            Self::ReadWrite | Self::VersionChange => TxMode::ReadWrite,
        }
    }
}

/// Detached `IndexedDB` transaction owning a copy-on-write [`StorageTx`] overlay.
///
/// Embedders (such as a JS VM) hold this across event-loop callbacks while a
/// transaction remains open and commit it later with
/// [`Partition::commit_idb_tx`]. Dropping it aborts every uncommitted write and
/// schema change in `O(1)`.
#[derive(Debug)]
pub struct DetachedIdbTx {
    database: String,
    mode: IdbMode,
    durability: IdbDurability,
    scope: Vec<String>,
    old_version: u64,
    new_version: u64,
    inner: Option<StorageTx>,
}

/// One `IndexedDB` transaction.
///
/// Dropping it before [`IdbTransaction::commit`] aborts it: the overlay and a
/// pending version change are discarded.
#[derive(Debug)]
pub struct IdbTransaction<'a> {
    partition: &'a mut Partition,
    core: DetachedIdbTx,
}

impl Partition {
    /// Names and versions of every database in this partition, in name order.
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.2 (`IDBFactory.databases`).
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when any database record is malformed.
    pub fn database_names(&self) -> Result<Vec<(String, u64)>, StorageError> {
        self.begin(TxMode::ReadOnly).database_names()
    }

    /// Starts a detached read-only or read-write transaction scoped to `scope`.
    ///
    /// # Errors
    /// Same as [`Self::transaction`].
    pub fn begin_idb_tx(
        &self,
        database: &str,
        mode: IdbMode,
        scope: &[&str],
        durability: IdbDurability,
    ) -> Result<DetachedIdbTx, StorageError> {
        if mode == IdbMode::VersionChange {
            return Err(StorageError::InvalidMode);
        }
        let (version, wanted) = {
            let probe = self.begin(TxMode::ReadOnly);
            let version = probe
                .database_version(database)?
                .ok_or(StorageError::UnknownDatabase)?;
            let mut wanted: Vec<String> = Vec::new();
            for name in scope {
                if !valid_name(name) {
                    return Err(StorageError::InvalidName);
                }
                probe.index_specs(database, name)?;
                if !wanted.iter().any(|seen| seen == name) {
                    wanted.push((*name).to_owned());
                }
            }
            (version, wanted)
        };
        let inner = self.begin(mode.overlay());
        Ok(DetachedIdbTx {
            database: database.to_owned(),
            mode,
            durability,
            scope: wanted,
            old_version: version,
            new_version: version,
            inner: Some(inner),
        })
    }

    /// Starts a detached versionchange transaction upgrading `database` to `version`.
    ///
    /// # Errors
    /// Same as [`Self::upgrade`].
    pub fn begin_idb_upgrade(
        &self,
        database: &str,
        version: u64,
    ) -> Result<DetachedIdbTx, StorageError> {
        if !valid_name(database) {
            return Err(StorageError::InvalidName);
        }
        if version == 0 {
            return Err(StorageError::InvalidVersion);
        }
        let open = self.connection_count(database);
        if open > 0 {
            return Err(StorageError::UpgradeBlocked { open });
        }
        let existing = {
            let probe = self.begin(TxMode::ReadOnly);
            probe.database_version(database)?
        };
        let mut inner = self.begin(TxMode::ReadWrite);
        let old_version = match existing {
            None => {
                inner.create_database_at(database, version)?;
                0
            }
            Some(current) if version > current => {
                inner.set_database_version(database, version)?;
                current
            }
            Some(current) => {
                return Err(StorageError::VersionError {
                    requested: version,
                    existing: current,
                });
            }
        };
        Ok(DetachedIdbTx {
            database: database.to_owned(),
            mode: IdbMode::VersionChange,
            durability: IdbDurability::Default,
            scope: Vec::new(),
            old_version,
            new_version: version,
            inner: Some(inner),
        })
    }

    /// Commits a [`DetachedIdbTx`] into this partition and returns the new revision.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`] if already finished, or
    /// the partition commit error.
    pub fn commit_idb_tx(&mut self, mut tx: DetachedIdbTx) -> Result<u64, StorageError> {
        let inner = tx.inner.take().ok_or(StorageError::TransactionInactive)?;
        self.commit(inner)
    }

    /// Starts a read-only or read-write transaction scoped to `store` names.
    ///
    /// Duplicate scope names collapse. A versionchange transaction is started
    /// with [`Partition::upgrade`] instead.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownDatabase`] when `database` is absent,
    /// [`StorageError::UnknownStore`] for a scope name that is absent,
    /// [`StorageError::InvalidName`] for an empty scope name, and
    /// [`StorageError::InvalidMode`] for [`IdbMode::VersionChange`].
    pub fn transaction(
        &mut self,
        database: &str,
        mode: IdbMode,
        scope: &[&str],
    ) -> Result<IdbTransaction<'_>, StorageError> {
        self.transaction_with_durability(database, mode, scope, IdbDurability::Default)
    }

    /// Starts a read-only or read-write transaction with an explicit durability hint.
    ///
    /// # Errors
    /// Same as [`Self::transaction`].
    pub fn transaction_with_durability(
        &mut self,
        database: &str,
        mode: IdbMode,
        scope: &[&str],
        durability: IdbDurability,
    ) -> Result<IdbTransaction<'_>, StorageError> {
        let core = self.begin_idb_tx(database, mode, scope, durability)?;
        Ok(IdbTransaction {
            partition: self,
            core,
        })
    }

    /// Starts a versionchange transaction that upgrades `database` to `version`.
    ///
    /// A missing database is created at `version`, with `old_version` 0. The
    /// new version becomes visible only when the transaction commits.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`], [`StorageError::InvalidVersion`]
    /// for version 0, and [`StorageError::VersionError`] when `version` is not
    /// above the stored version.
    pub fn upgrade(
        &mut self,
        database: &str,
        version: u64,
    ) -> Result<IdbTransaction<'_>, StorageError> {
        let core = self.begin_idb_upgrade(database, version)?;
        Ok(IdbTransaction {
            partition: self,
            core,
        })
    }
}

impl DetachedIdbTx {
    /// Transaction mode.
    #[must_use]
    pub const fn mode(&self) -> IdbMode {
        self.mode
    }

    /// Transaction durability hint (`IDBTransaction.durability`).
    #[must_use]
    pub const fn durability(&self) -> IdbDurability {
        self.durability
    }

    /// Database this transaction changes.
    #[must_use]
    pub fn database(&self) -> &str {
        &self.database
    }

    /// Stores this transaction reaches, in declared order.
    ///
    /// A versionchange transaction declares no scope and reaches every store,
    /// so this resolves the current store names for it.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`] or a catalog error.
    pub fn scope(&self) -> Result<Vec<String>, StorageError> {
        if self.mode == IdbMode::VersionChange {
            self.active()?.object_store_names(&self.database)
        } else {
            Ok(self.scope.clone())
        }
    }

    /// Version the database had when the transaction started.
    #[must_use]
    pub const fn old_version(&self) -> u64 {
        self.old_version
    }

    /// Version the database has after the transaction commits.
    #[must_use]
    pub const fn new_version(&self) -> u64 {
        self.new_version
    }

    /// Whether the transaction can still run requests.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.inner.is_some()
    }

    /// Declared indexes of `store`, in declaration order.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// or a catalog error.
    pub fn index_specs(&self, store: &str) -> Result<Vec<IndexSpec>, StorageError> {
        self.readable(store)?.index_specs(&self.database, store)
    }

    /// Full [`StoreOptions`] for `store`, including `keyPath`, `autoIncrement`,
    /// and declared indexes.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// or a catalog error.
    pub fn store_options(&self, store: &str) -> Result<StoreOptions, StorageError> {
        self.readable(store)?.store_options(&self.database, store)
    }

    /// Object store names currently present in the database (seeing uncommitted
    /// `versionchange` creations/deletions).
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`] or a catalog error.
    pub fn object_store_names(&self) -> Result<Vec<String>, StorageError> {
        self.active()?.object_store_names(&self.database)
    }

    /// Record bytes for `key`, or `None` when the record is absent.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// or a catalog/decode error.
    pub fn get(&self, store: &str, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        self.readable(store)?.get_record(&self.database, store, key)
    }

    /// Primary keys inside `range`, truncated to `limit` when given
    /// (`IDBObjectStore.getAllKeys`).
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.4.4 (`IDBObjectStore.getAllKeys`).
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`],
    /// [`StorageError::OutOfScope`], or a catalog/decode error.
    pub fn keys(
        &self,
        store: &str,
        range: &IdbKeyRange,
        limit: Option<usize>,
    ) -> Result<Vec<Vec<u8>>, StorageError> {
        let inner = self.readable(store)?;
        record_keys_in(inner.read(), &self.database, store, range, limit)
    }

    /// Records inside `range`, in primary-key order.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// or a catalog/decode error.
    pub fn records(
        &self,
        store: &str,
        range: &IdbKeyRange,
    ) -> Result<Vec<RecordEntry>, StorageError> {
        let inner = self.readable(store)?;
        Ok(records_in(inner.read(), &self.database, store, range)?
            .into_iter()
            .map(|(key, value)| RecordEntry { key, value })
            .collect())
    }

    /// Records inside `range`, truncated to `limit` when one is given
    /// (`IDBObjectStore.getAll`).
    ///
    /// # Errors
    /// Returns the same errors as [`Self::records`].
    pub fn get_all(
        &self,
        store: &str,
        range: &IdbKeyRange,
        limit: Option<usize>,
    ) -> Result<Vec<RecordEntry>, StorageError> {
        let mut entries = self.records(store, range)?;
        if let Some(limit) = limit {
            entries.truncate(limit);
        }
        Ok(entries)
    }

    /// Number of records inside `range` (`IDBObjectStore.count`).
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// or a catalog/decode error.
    pub fn count(&self, store: &str, range: &IdbKeyRange) -> Result<usize, StorageError> {
        let inner = self.readable(store)?;
        crate::idb::count_records(inner.read(), &self.database, store, range)
    }

    /// Records reached through `index` whose index key is inside `range`,
    /// ordered by index key and then primary key.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// [`StorageError::UnknownIndex`], or a catalog/decode error.
    pub fn index_entries(
        &self,
        store: &str,
        index: &str,
        range: &IdbKeyRange,
    ) -> Result<Vec<IndexedRecord>, StorageError> {
        let inner = self.readable(store)?;
        index_entries_in(inner.read(), &self.database, store, index, range)
    }

    /// Stores or replaces a record with its explicit index keys.
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`] for a read-only transaction,
    /// [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// [`StorageError::Constraint`] for a unique collision, or a catalog,
    /// quota, or decode error.
    pub fn put(
        &mut self,
        store: &str,
        key: &[u8],
        value: &[u8],
        indexes: &[(&str, &[u8])],
    ) -> Result<(), StorageError> {
        self.writable(store)?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.put_record(&self.database, store, key, value, indexes)
    }

    /// Stores a structured-clone value using `keyPath`, `autoIncrement`, and
    /// declared index key paths (`IDBObjectStore.put` / `IDBObjectStore.add`).
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`], [`StorageError::TransactionInactive`],
    /// [`StorageError::OutOfScope`], [`StorageError::Constraint`],
    /// [`StorageError::InvalidKeyRange`], or [`StorageError::DataClone`].
    pub fn put_value(
        &mut self,
        store: &str,
        explicit_key: Option<&IdbKey>,
        graph: &mut Graph,
        root: NodeId,
        overwrite: bool,
    ) -> Result<IdbKey, StorageError> {
        self.writable(store)?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.put_value(&self.database, store, explicit_key, graph, root, overwrite)
    }

    /// Deletes a record. Returns whether it existed.
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`], [`StorageError::TransactionInactive`],
    /// [`StorageError::OutOfScope`], or a catalog error.
    pub fn delete(&mut self, store: &str, key: &[u8]) -> Result<bool, StorageError> {
        self.writable(store)?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.delete_record(&self.database, store, key)
    }

    /// Removes every record and index entry in `store`, keeping the store and
    /// its declared indexes (`IDBObjectStore.clear`). Returns the number of
    /// records removed.
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.4.4 (`IDBObjectStore.clear`).
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`],
    /// [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// or catalog/quota errors.
    pub fn clear(&mut self, store: &str) -> Result<usize, StorageError> {
        self.writable(store)?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.clear_store(&self.database, store)
    }

    /// Creates an object store. Versionchange transactions only.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidMode`], [`StorageError::TransactionInactive`],
    /// [`StorageError::AlreadyExists`], or a name/quota error.
    pub fn create_store(&mut self, store: &str, indexes: &[IndexSpec]) -> Result<(), StorageError> {
        self.versionchange()?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.create_store(&self.database, store, indexes)
    }

    /// Creates an object store with full W3C `IndexedDB` 3.0 [`StoreOptions`].
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidMode`], [`StorageError::TransactionInactive`],
    /// [`StorageError::AlreadyExists`], or a name/quota error.
    pub fn create_store_with_options(
        &mut self,
        store: &str,
        options: &StoreOptions,
    ) -> Result<(), StorageError> {
        self.versionchange()?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.create_store_with_options(&self.database, store, options)
    }

    /// Deletes an object store and its records. Versionchange transactions only.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidMode`], [`StorageError::TransactionInactive`],
    /// [`StorageError::UnknownStore`], or a quota error.
    pub fn delete_store(&mut self, store: &str) -> Result<(), StorageError> {
        self.versionchange()?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.delete_store(&self.database, store)
    }

    /// Adds an index to a store. Versionchange transactions only.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidMode`], [`StorageError::TransactionInactive`],
    /// [`StorageError::UnknownStore`], [`StorageError::AlreadyExists`], or a
    /// name/quota error.
    pub fn create_index(&mut self, store: &str, index: &IndexSpec) -> Result<(), StorageError> {
        self.versionchange()?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.create_index(&self.database, store, index)
    }

    /// Adds a W3C `IndexedDB` 3.0 index and backfills existing records when
    /// `index.key_path` is set. Versionchange transactions only.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidMode`], [`StorageError::TransactionInactive`],
    /// [`StorageError::UnknownStore`], [`StorageError::AlreadyExists`],
    /// [`StorageError::Constraint`], or name/quota errors.
    pub fn create_index_with_options(
        &mut self,
        store: &str,
        index: &IndexOptions,
    ) -> Result<(), StorageError> {
        self.versionchange()?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.create_index_with_options(&self.database, store, index)
    }

    /// Deletes an index and its entries. Versionchange transactions only.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidMode`], [`StorageError::TransactionInactive`],
    /// [`StorageError::UnknownIndex`], or a quota error.
    pub fn delete_index(&mut self, store: &str, index: &str) -> Result<(), StorageError> {
        self.versionchange()?;
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.delete_index(&self.database, store, index)
    }

    /// Opens a cursor over the records of `store` inside `range`.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`] or [`StorageError::OutOfScope`].
    pub fn store_cursor(
        &self,
        store: &str,
        range: IdbKeyRange,
        direction: CursorDirection,
    ) -> Result<StoreCursor, StorageError> {
        self.readable(store)?;
        Ok(StoreCursor::new(store.to_owned(), range, direction))
    }

    /// Advances `cursor` to its next record, or marks it done.
    ///
    /// Forward steps seek directly in the B+ tree (`O(log N)` per step).
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// or a catalog/decode error.
    pub fn step(&self, cursor: &mut StoreCursor) -> Result<Option<RecordEntry>, StorageError> {
        let inner = self.readable(cursor.store())?;
        if cursor.is_done() {
            return Ok(None);
        }
        let Some((key, value)) = step_record_seek(
            inner.read(),
            &self.database,
            cursor.store(),
            cursor.range(),
            cursor.position(),
            cursor.direction().is_reverse(),
            0,
        )?
        else {
            cursor.finish();
            return Ok(None);
        };
        Ok(Some(cursor.advance(RecordEntry { key, value })))
    }

    /// Advances `cursor` `count` times and returns the record it lands on
    /// (`IDBCursor.advance`). `count` must be positive.
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.6.10 (`IDBCursor.advance`).
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidAdvance`] when `count` is zero,
    /// [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// or a catalog/decode error.
    pub fn advance(
        &self,
        cursor: &mut StoreCursor,
        count: u32,
    ) -> Result<Option<RecordEntry>, StorageError> {
        if count == 0 {
            return Err(StorageError::InvalidAdvance);
        }
        let inner = self.readable(cursor.store())?;
        if cursor.is_done() {
            return Ok(None);
        }
        let skip = usize::try_from(count - 1).map_err(|_| StorageError::TooLarge)?;
        let Some((key, value)) = step_record_seek(
            inner.read(),
            &self.database,
            cursor.store(),
            cursor.range(),
            cursor.position(),
            cursor.direction().is_reverse(),
            skip,
        )?
        else {
            cursor.finish();
            return Ok(None);
        };
        Ok(Some(cursor.advance(RecordEntry { key, value })))
    }

    /// Deletes the record at the cursor's current position
    /// (`IDBCursor.delete`).
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.6.7 (`IDBCursor.delete`).
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`],
    /// [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// [`StorageError::NotFound`] when the cursor has no current record, or
    /// catalog errors.
    pub fn delete_current(&mut self, cursor: &StoreCursor) -> Result<bool, StorageError> {
        self.writable(cursor.store())?;
        let entry = cursor.current().ok_or(StorageError::NotFound)?;
        let key = entry.key.clone();
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.delete_record(&self.database, cursor.store(), &key)
    }

    /// Replaces the value at the cursor's current key
    /// (`IDBCursor.update`).
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.6.8 (`IDBCursor.update`).
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`],
    /// [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// [`StorageError::NotFound`] when the cursor has no current record,
    /// [`StorageError::Constraint`], or catalog/quota errors.
    pub fn update_current(
        &mut self,
        cursor: &StoreCursor,
        value: &[u8],
        indexes: &[(&str, &[u8])],
    ) -> Result<(), StorageError> {
        self.writable(cursor.store())?;
        let entry = cursor.current().ok_or(StorageError::NotFound)?;
        let key = entry.key.clone();
        let store = cursor.store().to_owned();
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.put_record(&self.database, &store, &key, value, indexes)
    }

    /// Opens a cursor over the entries of `index` whose index key is inside
    /// `range`.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`] or [`StorageError::OutOfScope`].
    pub fn index_cursor(
        &self,
        store: &str,
        index: &str,
        range: IdbKeyRange,
        direction: CursorDirection,
    ) -> Result<IndexCursor, StorageError> {
        self.readable(store)?;
        Ok(IndexCursor::new(
            store.to_owned(),
            index.to_owned(),
            range,
            direction,
        ))
    }

    /// Advances `cursor` to its next index entry, or marks it done.
    ///
    /// # Errors
    /// Returns [`StorageError::TransactionInactive`], [`StorageError::OutOfScope`],
    /// [`StorageError::UnknownIndex`], or a catalog/decode error.
    pub fn step_index(&self, cursor: &mut IndexCursor) -> Result<Option<IndexEntry>, StorageError> {
        let inner = self.readable(cursor.store())?;
        if cursor.is_done() {
            return Ok(None);
        }
        let rows = index_entries_in(
            inner.read(),
            &self.database,
            cursor.store(),
            cursor.index(),
            cursor.range(),
        )?;
        let Some(position) = select_index(&rows, cursor.position(), cursor.direction()) else {
            cursor.finish();
            return Ok(None);
        };
        let record = rows
            .into_iter()
            .nth(position)
            .ok_or(StorageError::Corrupt)?;
        Ok(Some(cursor.advance(IndexEntry {
            index_key: record.index_key,
            primary_key: record.primary_key,
            value: record.value,
        })))
    }

    /// Discards every write and a pending version change.
    pub fn abort(&mut self) {
        self.inner = None;
    }

    fn active(&self) -> Result<&StorageTx, StorageError> {
        self.inner.as_ref().ok_or(StorageError::TransactionInactive)
    }

    fn readable(&self, store: &str) -> Result<&StorageTx, StorageError> {
        let inner = self.active()?;
        if self.mode == IdbMode::VersionChange || self.scope.iter().any(|name| name == store) {
            Ok(inner)
        } else {
            Err(StorageError::OutOfScope)
        }
    }

    fn writable(&self, store: &str) -> Result<(), StorageError> {
        self.readable(store)?;
        if self.mode == IdbMode::ReadOnly {
            return Err(StorageError::ReadOnly);
        }
        Ok(())
    }

    fn versionchange(&self) -> Result<(), StorageError> {
        self.active()?;
        if self.mode == IdbMode::VersionChange {
            Ok(())
        } else {
            Err(StorageError::InvalidMode)
        }
    }

    /// Replaces the structured-clone value at `cursor`'s current primary key
    /// (`IDBCursor.update`), maintaining all declared indexes.
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`], [`StorageError::TransactionInactive`],
    /// [`StorageError::OutOfScope`], [`StorageError::NotFound`],
    /// [`StorageError::Constraint`], [`StorageError::InvalidKeyRange`], or
    /// [`StorageError::DataClone`].
    pub fn update_current_value(
        &mut self,
        cursor: &StoreCursor,
        graph: &mut Graph,
        root: NodeId,
    ) -> Result<IdbKey, StorageError> {
        self.writable(cursor.store())?;
        let entry = cursor.current().ok_or(StorageError::NotFound)?;
        let key = IdbKey::decode(&entry.key)?;
        let store = cursor.store().to_owned();
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.put_value(&self.database, &store, Some(&key), graph, root, true)
    }

    /// Replaces the structured-clone value at `index_cursor`'s current primary key.
    ///
    /// # Errors
    /// Same as [`Self::update_current_value`].
    pub fn update_current_index_value(
        &mut self,
        cursor: &IndexCursor,
        graph: &mut Graph,
        root: NodeId,
    ) -> Result<IdbKey, StorageError> {
        self.writable(cursor.store())?;
        let pk_bytes = cursor.primary_key().ok_or(StorageError::NotFound)?;
        let key = IdbKey::decode(pk_bytes)?;
        let store = cursor.store().to_owned();
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.put_value(&self.database, &store, Some(&key), graph, root, true)
    }

    /// Deletes the record at `index_cursor`'s current primary key.
    ///
    /// # Errors
    /// Returns [`StorageError::ReadOnly`], [`StorageError::TransactionInactive`],
    /// [`StorageError::OutOfScope`], [`StorageError::NotFound`], or catalog errors.
    pub fn delete_current_index(&mut self, cursor: &IndexCursor) -> Result<bool, StorageError> {
        self.writable(cursor.store())?;
        let pk_bytes = cursor.primary_key().ok_or(StorageError::NotFound)?.to_vec();
        let store = cursor.store().to_owned();
        let inner = self
            .inner
            .as_mut()
            .ok_or(StorageError::TransactionInactive)?;
        inner.delete_record(&self.database, &store, &pk_bytes)
    }
}

impl IdbTransaction<'_> {
    /// Transaction mode.
    #[must_use]
    pub const fn mode(&self) -> IdbMode {
        self.core.mode()
    }

    /// Transaction durability hint (`IDBTransaction.durability`).
    #[must_use]
    pub const fn durability(&self) -> IdbDurability {
        self.core.durability()
    }

    /// Database this transaction changes.
    #[must_use]
    pub fn database(&self) -> &str {
        self.core.database()
    }

    /// Stores this transaction reaches, in declared order.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::scope`].
    pub fn scope(&self) -> Result<Vec<String>, StorageError> {
        self.core.scope()
    }

    /// Version the database had when the transaction started.
    #[must_use]
    pub const fn old_version(&self) -> u64 {
        self.core.old_version()
    }

    /// Version the database has after the transaction commits.
    #[must_use]
    pub const fn new_version(&self) -> u64 {
        self.core.new_version()
    }

    /// Whether the transaction can still run requests.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.core.is_active()
    }

    /// Declared indexes of `store`, in declaration order.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::index_specs`].
    pub fn index_specs(&self, store: &str) -> Result<Vec<IndexSpec>, StorageError> {
        self.core.index_specs(store)
    }

    /// Record bytes for `key`, or `None` when the record is absent.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::get`].
    pub fn get(&self, store: &str, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        self.core.get(store, key)
    }

    /// Primary keys inside `range`, truncated to `limit` when given.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::keys`].
    pub fn keys(
        &self,
        store: &str,
        range: &IdbKeyRange,
        limit: Option<usize>,
    ) -> Result<Vec<Vec<u8>>, StorageError> {
        self.core.keys(store, range, limit)
    }

    /// Records inside `range`, in primary-key order.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::records`].
    pub fn records(
        &self,
        store: &str,
        range: &IdbKeyRange,
    ) -> Result<Vec<RecordEntry>, StorageError> {
        self.core.records(store, range)
    }

    /// Records inside `range`, truncated to `limit` when one is given.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::get_all`].
    pub fn get_all(
        &self,
        store: &str,
        range: &IdbKeyRange,
        limit: Option<usize>,
    ) -> Result<Vec<RecordEntry>, StorageError> {
        self.core.get_all(store, range, limit)
    }

    /// Number of records inside `range`.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::count`].
    pub fn count(&self, store: &str, range: &IdbKeyRange) -> Result<usize, StorageError> {
        self.core.count(store, range)
    }

    /// Records reached through `index` whose index key is inside `range`.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::index_entries`].
    pub fn index_entries(
        &self,
        store: &str,
        index: &str,
        range: &IdbKeyRange,
    ) -> Result<Vec<IndexedRecord>, StorageError> {
        self.core.index_entries(store, index, range)
    }

    /// Stores or replaces a record with its explicit index keys.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::put`].
    pub fn put(
        &mut self,
        store: &str,
        key: &[u8],
        value: &[u8],
        indexes: &[(&str, &[u8])],
    ) -> Result<(), StorageError> {
        self.core.put(store, key, value, indexes)
    }

    /// Stores a structured-clone value using `keyPath`, `autoIncrement`, and indexes.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::put_value`].
    pub fn put_value(
        &mut self,
        store: &str,
        explicit_key: Option<&IdbKey>,
        graph: &mut Graph,
        root: NodeId,
        overwrite: bool,
    ) -> Result<IdbKey, StorageError> {
        self.core
            .put_value(store, explicit_key, graph, root, overwrite)
    }

    /// Deletes a record. Returns whether it existed.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::delete`].
    pub fn delete(&mut self, store: &str, key: &[u8]) -> Result<bool, StorageError> {
        self.core.delete(store, key)
    }

    /// Removes every record and index entry in `store`.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::clear`].
    pub fn clear(&mut self, store: &str) -> Result<usize, StorageError> {
        self.core.clear(store)
    }

    /// Creates an object store. Versionchange transactions only.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::create_store`].
    pub fn create_store(&mut self, store: &str, indexes: &[IndexSpec]) -> Result<(), StorageError> {
        self.core.create_store(store, indexes)
    }

    /// Creates an object store with full W3C `IndexedDB` 3.0 [`StoreOptions`].
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::create_store_with_options`].
    pub fn create_store_with_options(
        &mut self,
        store: &str,
        options: &StoreOptions,
    ) -> Result<(), StorageError> {
        self.core.create_store_with_options(store, options)
    }

    /// Deletes an object store and its records. Versionchange transactions only.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::delete_store`].
    pub fn delete_store(&mut self, store: &str) -> Result<(), StorageError> {
        self.core.delete_store(store)
    }

    /// Adds an index to a store. Versionchange transactions only.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::create_index`].
    pub fn create_index(&mut self, store: &str, index: &IndexSpec) -> Result<(), StorageError> {
        self.core.create_index(store, index)
    }

    /// Adds a W3C `IndexedDB` 3.0 index and backfills existing records.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::create_index_with_options`].
    pub fn create_index_with_options(
        &mut self,
        store: &str,
        index: &IndexOptions,
    ) -> Result<(), StorageError> {
        self.core.create_index_with_options(store, index)
    }

    /// Deletes an index and its entries. Versionchange transactions only.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::delete_index`].
    pub fn delete_index(&mut self, store: &str, index: &str) -> Result<(), StorageError> {
        self.core.delete_index(store, index)
    }

    /// Opens a cursor over the records of `store` inside `range`.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::store_cursor`].
    pub fn store_cursor(
        &self,
        store: &str,
        range: IdbKeyRange,
        direction: CursorDirection,
    ) -> Result<StoreCursor, StorageError> {
        self.core.store_cursor(store, range, direction)
    }

    /// Advances `cursor` to its next record, or marks it done.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::step`].
    pub fn step(&self, cursor: &mut StoreCursor) -> Result<Option<RecordEntry>, StorageError> {
        self.core.step(cursor)
    }

    /// Advances `cursor` `count` times and returns the record it lands on.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::advance`].
    pub fn advance(
        &self,
        cursor: &mut StoreCursor,
        count: u32,
    ) -> Result<Option<RecordEntry>, StorageError> {
        self.core.advance(cursor, count)
    }

    /// Deletes the record at the cursor's current position.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::delete_current`].
    pub fn delete_current(&mut self, cursor: &StoreCursor) -> Result<bool, StorageError> {
        self.core.delete_current(cursor)
    }

    /// Replaces the value at the cursor's current key.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::update_current`].
    pub fn update_current(
        &mut self,
        cursor: &StoreCursor,
        value: &[u8],
        indexes: &[(&str, &[u8])],
    ) -> Result<(), StorageError> {
        self.core.update_current(cursor, value, indexes)
    }

    /// Opens a cursor over the entries of `index` whose index key is inside `range`.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::index_cursor`].
    pub fn index_cursor(
        &self,
        store: &str,
        index: &str,
        range: IdbKeyRange,
        direction: CursorDirection,
    ) -> Result<IndexCursor, StorageError> {
        self.core.index_cursor(store, index, range, direction)
    }

    /// Advances `cursor` to its next index entry, or marks it done.
    ///
    /// # Errors
    /// Same as [`DetachedIdbTx::step_index`].
    pub fn step_index(&self, cursor: &mut IndexCursor) -> Result<Option<IndexEntry>, StorageError> {
        self.core.step_index(cursor)
    }

    /// Publishes the overlay and returns the new committed revision.
    ///
    /// # Errors
    /// Same as [`Partition::commit_idb_tx`].
    pub fn commit(self) -> Result<u64, StorageError> {
        self.partition.commit_idb_tx(self.core)
    }

    /// Discards every write and a pending version change.
    pub fn abort(mut self) {
        self.core.abort();
    }
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;

    use super::*;

    fn people_partition() -> Result<Partition, StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(6), 65_536);
        let mut tx = partition.begin(TxMode::ReadWrite);
        tx.create_database("people")?;
        tx.create_store(
            "people",
            "rows",
            &[IndexSpec {
                name: "team".to_owned(),
                unique: false,
            }],
        )?;
        partition.commit(tx)?;
        Ok(partition)
    }

    fn seed_people(partition: &mut Partition) -> Result<(), StorageError> {
        let mut tx = partition.transaction("people", IdbMode::ReadWrite, &["rows"])?;
        for (key, team) in [
            (b"a".as_slice(), b"ada".as_slice()),
            (b"b".as_slice(), b"ada".as_slice()),
            (b"c".as_slice(), b"bob".as_slice()),
            (b"d".as_slice(), b"cy".as_slice()),
            (b"e".as_slice(), b"bob".as_slice()),
        ] {
            tx.put("rows", key, key, &[("team", team)])?;
        }
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn transaction_scope_commit_and_abort_control_visibility() -> Result<(), StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(1), 65_536);
        let mut setup = partition.begin(TxMode::ReadWrite);
        setup.create_database("books")?;
        setup.create_store(
            "books",
            "shelf",
            &[IndexSpec {
                name: "author".to_owned(),
                unique: false,
            }],
        )?;
        setup.create_store("books", "archive", &[])?;
        partition.commit(setup)?;

        let mut tx = partition.transaction("books", IdbMode::ReadWrite, &["shelf", "shelf"])?;
        assert_eq!(tx.mode(), IdbMode::ReadWrite);
        assert_eq!(tx.database(), "books");
        assert_eq!(tx.scope()?, vec!["shelf".to_owned()]);
        assert_eq!(tx.old_version(), 1);
        assert_eq!(tx.new_version(), 1);
        assert!(tx.is_active());
        tx.put("shelf", b"a", b"first", &[("author", b"ada")])?;
        tx.put("shelf", b"b", b"second", &[("author", b"ada")])?;
        assert_eq!(tx.get("shelf", b"a")?, Some(b"first".to_vec()));
        assert_eq!(tx.count("shelf", &IdbKeyRange::all())?, 2);
        let limited = tx.get_all("shelf", &IdbKeyRange::all(), Some(1))?;
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].key, b"a");
        assert_eq!(
            tx.put("archive", b"a", b"x", &[]),
            Err(StorageError::OutOfScope)
        );
        assert_eq!(tx.get("archive", b"a"), Err(StorageError::OutOfScope));
        assert_eq!(tx.delete_store("archive"), Err(StorageError::InvalidMode));
        assert_eq!(
            tx.index_entries("shelf", "nope", &IdbKeyRange::all()),
            Err(StorageError::UnknownIndex)
        );
        let author = tx.index_entries("shelf", "author", &IdbKeyRange::only(b"ada"))?;
        assert_eq!(author.len(), 2);
        assert_eq!(author[1].primary_key, b"b");
        assert!(tx.commit()? > 0);

        let mut reader = partition.transaction("books", IdbMode::ReadOnly, &["shelf"])?;
        assert_eq!(reader.get("shelf", b"a")?, Some(b"first".to_vec()));
        assert_eq!(
            reader.put("shelf", b"c", b"x", &[]),
            Err(StorageError::ReadOnly)
        );
        assert_eq!(reader.delete("shelf", b"a"), Err(StorageError::ReadOnly));
        reader.abort();

        let mut discarded = partition.transaction("books", IdbMode::ReadWrite, &["shelf"])?;
        discarded.put("shelf", b"c", b"third", &[("author", b"ada")])?;
        assert_eq!(discarded.count("shelf", &IdbKeyRange::all())?, 3);
        discarded.abort();

        let reader = partition.transaction("books", IdbMode::ReadOnly, &["shelf"])?;
        assert_eq!(reader.get("shelf", b"c")?, None);
        assert_eq!(reader.count("shelf", &IdbKeyRange::all())?, 2);
        Ok(())
    }

    #[test]
    fn versionchange_creates_upgrades_and_rolls_back() -> Result<(), StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(2), 65_536);
        assert_eq!(
            partition.transaction("notes", IdbMode::ReadOnly, &[]).err(),
            Some(StorageError::UnknownDatabase)
        );
        assert_eq!(
            partition
                .transaction("notes", IdbMode::VersionChange, &[])
                .err(),
            Some(StorageError::InvalidMode)
        );

        let mut upgrade = partition.upgrade("notes", 3)?;
        assert_eq!(upgrade.mode(), IdbMode::VersionChange);
        assert_eq!(upgrade.old_version(), 0);
        assert_eq!(upgrade.new_version(), 3);
        assert_eq!(upgrade.scope()?, Vec::<String>::new());
        upgrade.create_store(
            "items",
            &[IndexSpec {
                name: "tag".to_owned(),
                unique: true,
            }],
        )?;
        assert_eq!(upgrade.scope()?, vec!["items".to_owned()]);
        upgrade.put("items", b"a", b"one", &[("tag", b"x")])?;
        assert_eq!(
            upgrade.create_store("items", &[]),
            Err(StorageError::AlreadyExists)
        );
        assert!(upgrade.commit()? > 0);

        let reader = partition.transaction("notes", IdbMode::ReadOnly, &["items"])?;
        assert_eq!(reader.old_version(), 3);
        assert_eq!(reader.get("items", b"a")?, Some(b"one".to_vec()));
        reader.abort();

        assert_eq!(
            partition.upgrade("notes", 3).err(),
            Some(StorageError::VersionError {
                requested: 3,
                existing: 3
            })
        );
        assert_eq!(
            partition.upgrade("notes", 2).err(),
            Some(StorageError::VersionError {
                requested: 2,
                existing: 3
            })
        );
        assert_eq!(
            partition.upgrade("notes", 0).err(),
            Some(StorageError::InvalidVersion)
        );

        let mut rolled = partition.upgrade("notes", 5)?;
        rolled.create_store("temp", &[])?;
        rolled.put("temp", b"a", b"gone", &[])?;
        rolled.abort();

        let reader = partition.transaction("notes", IdbMode::ReadOnly, &["items"])?;
        assert_eq!(reader.old_version(), 3);
        assert_eq!(reader.get("items", b"a")?, Some(b"one".to_vec()));
        reader.abort();
        assert_eq!(
            partition
                .transaction("notes", IdbMode::ReadOnly, &["temp"])
                .err(),
            Some(StorageError::UnknownStore)
        );

        let mut upgrade = partition.upgrade("notes", 5)?;
        assert_eq!(upgrade.scope()?, vec!["items".to_owned()]);
        upgrade.create_index(
            "items",
            &IndexSpec {
                name: "extra".to_owned(),
                unique: false,
            },
        )?;
        upgrade.create_store("temp", &[])?;
        assert_eq!(
            upgrade.scope()?,
            vec!["items".to_owned(), "temp".to_owned()]
        );
        upgrade.delete_index("items", "extra")?;
        upgrade.delete_store("temp")?;
        upgrade.create_store("final", &[])?;
        upgrade.commit()?;

        let reader = partition.transaction("notes", IdbMode::ReadOnly, &["items", "final"])?;
        assert_eq!(reader.old_version(), 5);
        assert_eq!(
            reader.scope()?,
            vec!["items".to_owned(), "final".to_owned()]
        );
        Ok(())
    }

    #[test]
    fn store_cursor_walks_a_range_sees_new_writes_and_stops() -> Result<(), StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(3), 65_536);
        let mut setup = partition.begin(TxMode::ReadWrite);
        setup.create_database("books")?;
        setup.create_store("books", "shelf", &[])?;
        setup.create_store("books", "archive", &[])?;
        partition.commit(setup)?;

        let mut tx = partition.transaction("books", IdbMode::ReadWrite, &["shelf"])?;
        for key in [b"a", b"b", b"c", b"d"] {
            tx.put("shelf", key, key, &[])?;
        }
        let range = IdbKeyRange::bound(b"b", b"d", false, true)?;
        let mut cursor = tx.store_cursor("shelf", range, CursorDirection::Next)?;
        assert_eq!(cursor.direction(), CursorDirection::Next);
        assert_eq!(cursor.range().lower(), Some(b"b".as_slice()));
        let first = tx.step(&mut cursor)?.ok_or(StorageError::NotFound)?;
        assert_eq!(first.key, b"b");
        assert_eq!(cursor.key(), Some(b"b".as_slice()));
        tx.put("shelf", b"bb", b"inserted", &[])?;
        let second = tx.step(&mut cursor)?.ok_or(StorageError::NotFound)?;
        assert_eq!(second.key, b"bb");
        assert_eq!(second.value, b"inserted");
        let third = tx.step(&mut cursor)?.ok_or(StorageError::NotFound)?;
        assert_eq!(third.key, b"c");
        assert_eq!(tx.step(&mut cursor)?, None);
        assert!(cursor.is_done());
        assert_eq!(tx.step(&mut cursor)?, None);

        let mut back = tx.store_cursor("shelf", IdbKeyRange::only(b"bb"), CursorDirection::Prev)?;
        assert_eq!(
            tx.step(&mut back)?.map(|entry| entry.key),
            Some(b"bb".to_vec())
        );
        assert_eq!(tx.step(&mut back)?, None);

        let mut all = tx.store_cursor("shelf", IdbKeyRange::all(), CursorDirection::Prev)?;
        assert_eq!(
            tx.step(&mut all)?.map(|entry| entry.key),
            Some(b"d".to_vec())
        );
        assert_eq!(
            tx.step(&mut all)?.map(|entry| entry.key),
            Some(b"c".to_vec())
        );
        assert_eq!(
            tx.store_cursor("archive", IdbKeyRange::all(), CursorDirection::Next)
                .err(),
            Some(StorageError::OutOfScope)
        );
        Ok(())
    }

    #[test]
    fn index_cursor_orders_and_filters_by_index_key() -> Result<(), StorageError> {
        let mut partition = people_partition()?;
        seed_people(&mut partition)?;
        let tx = partition.transaction("people", IdbMode::ReadOnly, &["rows"])?;
        let mut cursor =
            tx.index_cursor("rows", "team", IdbKeyRange::all(), CursorDirection::Next)?;
        let mut seen = Vec::new();
        while let Some(entry) = tx.step_index(&mut cursor)? {
            seen.push((entry.index_key, entry.primary_key, entry.value));
        }
        assert_eq!(
            seen,
            vec![
                (b"ada".to_vec(), b"a".to_vec(), b"a".to_vec()),
                (b"ada".to_vec(), b"b".to_vec(), b"b".to_vec()),
                (b"bob".to_vec(), b"c".to_vec(), b"c".to_vec()),
                (b"bob".to_vec(), b"e".to_vec(), b"e".to_vec()),
                (b"cy".to_vec(), b"d".to_vec(), b"d".to_vec()),
            ]
        );
        assert!(cursor.is_done());

        let mut ranged = tx.index_cursor(
            "rows",
            "team",
            IdbKeyRange::only(b"bob"),
            CursorDirection::Next,
        )?;
        let mut keys = Vec::new();
        while let Some(entry) = tx.step_index(&mut ranged)? {
            keys.push(entry.primary_key);
        }
        assert_eq!(keys, vec![b"c".to_vec(), b"e".to_vec()]);

        let mut missing =
            tx.index_cursor("rows", "nope", IdbKeyRange::all(), CursorDirection::Next)?;
        assert_eq!(tx.step_index(&mut missing), Err(StorageError::UnknownIndex));
        Ok(())
    }

    #[test]
    fn index_cursor_unique_directions_skip_later_records() -> Result<(), StorageError> {
        let mut partition = people_partition()?;
        seed_people(&mut partition)?;
        let tx = partition.transaction("people", IdbMode::ReadOnly, &["rows"])?;

        let mut unique = tx.index_cursor(
            "rows",
            "team",
            IdbKeyRange::all(),
            CursorDirection::NextUnique,
        )?;
        let mut keys = Vec::new();
        while let Some(entry) = tx.step_index(&mut unique)? {
            keys.push(entry.primary_key);
        }
        assert_eq!(keys, vec![b"a".to_vec(), b"c".to_vec(), b"d".to_vec()]);
        assert_eq!(unique.key(), Some(b"cy".as_slice()));
        assert_eq!(unique.primary_key(), Some(b"d".as_slice()));

        let mut unique_back = tx.index_cursor(
            "rows",
            "team",
            IdbKeyRange::all(),
            CursorDirection::PrevUnique,
        )?;
        let mut keys = Vec::new();
        while let Some(entry) = tx.step_index(&mut unique_back)? {
            keys.push(entry.primary_key);
        }
        assert_eq!(keys, vec![b"d".to_vec(), b"e".to_vec(), b"b".to_vec()]);

        let mut plain =
            tx.index_cursor("rows", "team", IdbKeyRange::all(), CursorDirection::Prev)?;
        let mut keys = Vec::new();
        while let Some(entry) = tx.step_index(&mut plain)? {
            keys.push(entry.primary_key);
        }
        assert_eq!(
            keys,
            vec![
                b"d".to_vec(),
                b"e".to_vec(),
                b"c".to_vec(),
                b"b".to_vec(),
                b"a".to_vec()
            ]
        );
        Ok(())
    }

    #[test]
    fn clear_keys_advance_and_cursor_mutation_keep_indexes_consistent() -> Result<(), StorageError>
    {
        let mut partition = people_partition()?;
        seed_people(&mut partition)?;
        let mut tx = partition.transaction("people", IdbMode::ReadWrite, &["rows"])?;
        assert_eq!(
            tx.keys("rows", &IdbKeyRange::all(), Some(2))?,
            vec![b"a".to_vec(), b"b".to_vec()]
        );
        assert_eq!(tx.keys("rows", &IdbKeyRange::all(), None)?.len(), 5);

        let mut cursor = tx.store_cursor("rows", IdbKeyRange::all(), CursorDirection::Next)?;
        assert_eq!(
            tx.advance(&mut cursor, 0).err(),
            Some(StorageError::InvalidAdvance)
        );
        assert_eq!(
            tx.advance(&mut cursor, 2)?.map(|entry| entry.key),
            Some(b"b".to_vec())
        );
        tx.update_current(&cursor, b"updated", &[("team", b"zed")])?;
        assert_eq!(tx.get("rows", b"b")?, Some(b"updated".to_vec()));
        assert_eq!(
            tx.index_entries("rows", "team", &IdbKeyRange::only(b"zed"))?
                .into_iter()
                .map(|record| record.primary_key)
                .collect::<Vec<_>>(),
            vec![b"b".to_vec()]
        );
        assert_eq!(
            tx.index_entries("rows", "team", &IdbKeyRange::only(b"ada"))?
                .into_iter()
                .map(|record| record.primary_key)
                .collect::<Vec<_>>(),
            vec![b"a".to_vec()]
        );
        assert!(tx.delete_current(&cursor)?);
        assert_eq!(tx.get("rows", b"b")?, None);
        assert_eq!(
            tx.index_entries("rows", "team", &IdbKeyRange::only(b"zed"))?
                .len(),
            0
        );
        assert_eq!(
            tx.advance(&mut cursor, 1)?.map(|entry| entry.key),
            Some(b"c".to_vec())
        );

        // Advancing past the end marks the cursor done.
        assert_eq!(tx.advance(&mut cursor, 10)?, None);
        assert!(cursor.is_done());
        assert_eq!(tx.advance(&mut cursor, 1)?, None);

        let mut reverse = tx.store_cursor("rows", IdbKeyRange::all(), CursorDirection::Prev)?;
        assert_eq!(
            tx.advance(&mut reverse, 2)?.map(|entry| entry.key),
            Some(b"d".to_vec())
        );
        assert_eq!(
            tx.advance(&mut reverse, 1)?.map(|entry| entry.key),
            Some(b"c".to_vec())
        );

        // clear removes records and index entries but keeps the catalog.
        assert_eq!(tx.clear("rows")?, 4);
        assert_eq!(tx.records("rows", &IdbKeyRange::all())?.len(), 0);
        assert_eq!(
            tx.index_entries("rows", "team", &IdbKeyRange::all())?.len(),
            0
        );
        assert_eq!(tx.index_specs("rows")?.len(), 1);
        tx.put("rows", b"z", b"fresh", &[("team", b"new")])?;
        tx.commit()?;
        Ok(())
    }

    #[test]
    fn open_connections_block_upgrade_and_delete_until_closed() -> Result<(), StorageError> {
        let mut partition = people_partition()?;
        assert_eq!(
            partition.open_connection("missing"),
            Err(StorageError::UnknownDatabase)
        );
        assert_eq!(
            partition.close_connection("people"),
            Err(StorageError::NotFound)
        );
        partition.open_connection("people")?;
        partition.open_connection("people")?;
        assert_eq!(partition.connection_count("people"), 2);
        assert_eq!(
            partition.upgrade("people", 2).err(),
            Some(StorageError::UpgradeBlocked { open: 2 })
        );
        assert_eq!(
            partition.delete_database("people"),
            Err(StorageError::UpgradeBlocked { open: 2 })
        );
        partition.close_connection("people")?;
        assert_eq!(
            partition.upgrade("people", 2).err(),
            Some(StorageError::UpgradeBlocked { open: 1 })
        );
        partition.close_connection("people")?;
        assert_eq!(partition.connection_count("people"), 0);
        let upgrade = partition.upgrade("people", 2)?;
        assert_eq!(upgrade.old_version(), 1);
        assert_eq!(upgrade.new_version(), 2);
        upgrade.commit()?;

        partition.open_connection("people")?;
        assert!(matches!(
            partition.delete_database("people"),
            Err(StorageError::UpgradeBlocked { open: 1 })
        ));
        partition.close_connection("people")?;
        partition.delete_database("people")?;
        assert_eq!(
            partition
                .transaction("people", IdbMode::ReadOnly, &[])
                .err(),
            Some(StorageError::UnknownDatabase)
        );
        Ok(())
    }
}
