//! Object stores, secondary indexes, key ranges, and database versions.
//!
//! Spec: `IndexedDB` (records, unique and multi-entry indexes are not both
//! implemented — each index is one key per record, and a unique index rejects
//! a second primary key). Values are caller-supplied bytes. This crate does
//! not parse structured clone or key paths. Index keys are explicit.
//!
//! A database stores a version beside its name. Version 1 is written by
//! [`StorageTx::create_database`]; later versions are raised inside a
//! versionchange transaction ([`crate::IdbTransaction`]). Deleting a store or
//! database removes its records and index entries even when index keys are
//! sparse.

use ae_storage_kv::{KeyRange, Scan, Snapshot, Transaction};

use crate::clone::{Graph, NodeId};
use crate::codec::{
    self, TAG_DATABASE, TAG_INDEX, TAG_KEY_GEN, TAG_RECORD, TAG_STORE, key_with, prefix_range,
    prefix_scan, read_bytes, valid_name, write_bytes,
};
use crate::error::StorageError;
use crate::idb_key::{IdbKey, IdbKeyPath};
use crate::idb_range::IdbKeyRange;
use crate::{StorageSnapshot, StorageTx};

const META_V2_MAGIC: [u8; 4] = [0xAE, 0x1D, 0xB2, 0x01];

type RecordPair = (Vec<u8>, Vec<u8>);
type RecordList = Vec<RecordPair>;

struct Framed {
    value: Vec<u8>,
    indexes: Vec<(String, Vec<u8>)>,
}

/// Secondary index declared on an object store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexSpec {
    /// Index name. Compared as a string, not a key path.
    pub name: String,
    /// When set, only one primary key may carry a given index key.
    pub unique: bool,
}

/// Full W3C `IndexedDB` 3.0 secondary index definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexOptions {
    /// Index name.
    pub name: String,
    /// Optional key path extracted from structured-clone records.
    pub key_path: Option<IdbKeyPath>,
    /// When set, only one primary key may carry a given index key.
    pub unique: bool,
    /// When set, array values emit one index entry per valid unique element key.
    pub multi_entry: bool,
}

impl IndexOptions {
    /// Converts a legacy [`IndexSpec`] into explicit-key [`IndexOptions`].
    #[must_use]
    pub fn from_spec(spec: &IndexSpec) -> Self {
        Self {
            name: spec.name.clone(),
            key_path: None,
            unique: spec.unique,
            multi_entry: false,
        }
    }
}

/// Full W3C `IndexedDB` 3.0 object-store creation options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoreOptions {
    /// Optional inline key path (`IDBObjectStoreParameters.keyPath`).
    pub key_path: Option<IdbKeyPath>,
    /// Whether missing numeric keys allocate from a persistent key generator.
    pub auto_increment: bool,
    /// Indexes declared atomically with the store.
    pub indexes: Vec<IndexOptions>,
}

/// One record reached through a secondary index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedRecord {
    /// Index key the record was stored under.
    pub index_key: Vec<u8>,
    /// Primary key of the record.
    pub primary_key: Vec<u8>,
    /// Stored value bytes.
    pub value: Vec<u8>,
}

struct StoreMeta {
    key_path: Option<IdbKeyPath>,
    auto_increment: bool,
    indexes: Vec<IndexOptions>,
}

pub(crate) trait KvRead {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>>;
    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)>;
    fn scan_range(&self, range: &KeyRange) -> Scan;
}

impl KvRead for Transaction {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get(key)
    }

    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        prefix_scan(self.scan(&prefix_range(prefix)), prefix)
    }

    fn scan_range(&self, range: &KeyRange) -> Scan {
        self.scan(range)
    }
}

impl KvRead for Snapshot {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get(key)
    }

    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        prefix_scan(self.scan(&prefix_range(prefix)), prefix)
    }

    fn scan_range(&self, range: &KeyRange) -> Scan {
        self.scan(range)
    }
}

impl StorageTx {
    /// Creates an empty database at version 1.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`], [`StorageError::AlreadyExists`],
    /// [`StorageError::ReadOnly`], or [`StorageError::QuotaExceeded`].
    pub fn create_database(&mut self, name: &str) -> Result<(), StorageError> {
        self.create_database_at(name, 1)
    }

    /// Creates an empty database at `version`.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`], [`StorageError::InvalidVersion`]
    /// for version 0, [`StorageError::AlreadyExists`], [`StorageError::ReadOnly`],
    /// or [`StorageError::QuotaExceeded`].
    pub fn create_database_at(&mut self, name: &str, version: u64) -> Result<(), StorageError> {
        if !valid_name(name) {
            return Err(StorageError::InvalidName);
        }
        if version == 0 {
            return Err(StorageError::InvalidVersion);
        }
        self.mutate(|tx| {
            let key = database_key(name);
            if tx.get(&key).is_some() {
                return Err(StorageError::AlreadyExists);
            }
            tx.insert(&key, &version.to_be_bytes())?;
            Ok(())
        })
    }

    /// Stored version of `database`, or `None` when the database is absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when the stored version is malformed.
    pub fn database_version(&self, database: &str) -> Result<Option<u64>, StorageError> {
        read_database_version(self.read(), database)
    }

    /// Raises the stored version and returns the previous one.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownDatabase`], [`StorageError::InvalidVersion`]
    /// for version 0, [`StorageError::VersionError`] when `version` is not above
    /// the stored version, [`StorageError::ReadOnly`], or quota errors.
    pub fn set_database_version(
        &mut self,
        database: &str,
        version: u64,
    ) -> Result<u64, StorageError> {
        if version == 0 {
            return Err(StorageError::InvalidVersion);
        }
        self.mutate(|tx| {
            let key = database_key(database);
            let Some(bytes) = tx.get(&key) else {
                return Err(StorageError::UnknownDatabase);
            };
            let current = decode_version(&bytes)?;
            if version <= current {
                return Err(StorageError::VersionError {
                    requested: version,
                    existing: current,
                });
            }
            tx.insert(&key, &version.to_be_bytes())?;
            Ok(current)
        })
    }

    /// Deletes a database with every store, record, and index entry.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownDatabase`], [`StorageError::ReadOnly`],
    /// or quota errors.
    pub fn delete_database(&mut self, database: &str) -> Result<(), StorageError> {
        self.mutate(|tx| {
            require_database(tx, database)?;
            for tag in [TAG_STORE, TAG_RECORD, TAG_INDEX, TAG_KEY_GEN] {
                remove_prefix(tx, &key_with(tag, &[database.as_bytes()]))?;
            }
            if !tx.remove(&database_key(database))? {
                return Err(StorageError::Corrupt);
            }
            Ok(())
        })
    }

    /// Names and versions of every database in this partition, in name order.
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.2 (`IDBFactory.databases`).
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when any database record is malformed.
    pub fn database_names(&self) -> Result<Vec<(String, u64)>, StorageError> {
        let mut out = Vec::new();
        for (key, value) in self.read().prefix(&[TAG_DATABASE]) {
            let parts =
                crate::codec::rest_parts(&key, TAG_DATABASE).ok_or(StorageError::Corrupt)?;
            if parts.len() != 1 {
                return Err(StorageError::Corrupt);
            }
            let name = String::from_utf8(parts[0].clone()).map_err(|_| StorageError::Corrupt)?;
            out.push((name, decode_version(&value)?));
        }
        Ok(out)
    }

    /// Names of the stores in `database`, in name order.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownDatabase`] or [`StorageError::Corrupt`].
    pub fn object_store_names(&self, database: &str) -> Result<Vec<String>, StorageError> {
        object_store_names(self.read(), database)
    }

    /// Declared indexes of `store`, in declaration order.
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn index_specs(&self, database: &str, store: &str) -> Result<Vec<IndexSpec>, StorageError> {
        let meta = load_meta(self.read(), database, store)?;
        Ok(index_specs(&meta))
    }

    /// Deletes a store with its records and index entries.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownStore`], [`StorageError::ReadOnly`], or
    /// quota errors.
    pub fn delete_store(&mut self, database: &str, store: &str) -> Result<(), StorageError> {
        self.mutate(|tx| {
            load_meta(tx, database, store)?;
            remove_prefix(tx, &record_prefix(database, store))?;
            remove_prefix(tx, &index_store_prefix(database, store))?;
            let _ = tx.remove(&key_gen_key(database, store))?;
            if !tx.remove(&store_key(database, store))? {
                return Err(StorageError::Corrupt);
            }
            Ok(())
        })
    }

    /// Creates an object store using full W3C `IndexedDB` 3.0 [`StoreOptions`]
    /// (`keyPath`, `autoIncrement`, and `multiEntry`/key-path indexes).
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`], [`StorageError::UnknownDatabase`],
    /// [`StorageError::AlreadyExists`], or quota/read-only errors.
    pub fn create_store_with_options(
        &mut self,
        database: &str,
        store: &str,
        options: &StoreOptions,
    ) -> Result<(), StorageError> {
        if !valid_name(database) || !valid_name(store) {
            return Err(StorageError::InvalidName);
        }
        if options.auto_increment && matches!(options.key_path, Some(IdbKeyPath::Sequence(_))) {
            return Err(StorageError::InvalidName);
        }
        for idx in &options.indexes {
            validate_index_options(idx)?;
        }
        self.mutate(|tx| {
            require_database(tx, database)?;
            let key = store_key(database, store);
            if tx.get(&key).is_some() {
                return Err(StorageError::AlreadyExists);
            }
            let meta = StoreMeta {
                key_path: options.key_path.clone(),
                auto_increment: options.auto_increment,
                indexes: options.indexes.clone(),
            };
            tx.insert(&key, &encode_meta_v2(&meta)?)?;
            Ok(())
        })
    }

    /// Returns the full [`StoreOptions`] for `store` (including `keyPath` and `autoIncrement`).
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn store_options(&self, database: &str, store: &str) -> Result<StoreOptions, StorageError> {
        let meta = load_meta(self.read(), database, store)?;
        Ok(StoreOptions {
            key_path: meta.key_path,
            auto_increment: meta.auto_increment,
            indexes: meta.indexes,
        })
    }

    /// Returns the current key-generator counter for `store` (`1` initially).
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn key_generator_current(&self, database: &str, store: &str) -> Result<u64, StorageError> {
        load_meta(self.read(), database, store)?;
        read_key_gen(self.read(), database, store)
    }

    /// Adds an index. Existing records are not re-scanned: index keys are
    /// explicit in this crate, so the new index starts sparse.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownStore`], [`StorageError::InvalidName`],
    /// [`StorageError::AlreadyExists`], [`StorageError::ReadOnly`], or quota
    /// errors.
    pub fn create_index(
        &mut self,
        database: &str,
        store: &str,
        index: &IndexSpec,
    ) -> Result<(), StorageError> {
        self.create_index_with_options(database, store, &IndexOptions::from_spec(index))
    }

    /// Adds a W3C `IndexedDB` 3.0 index and backfills all existing records when
    /// `index.key_path` is set (rejecting with [`StorageError::Constraint`] if
    /// `unique` collides on existing records).
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownStore`], [`StorageError::InvalidName`],
    /// [`StorageError::AlreadyExists`], [`StorageError::Constraint`], or
    /// catalog/quota errors.
    pub fn create_index_with_options(
        &mut self,
        database: &str,
        store: &str,
        index: &IndexOptions,
    ) -> Result<(), StorageError> {
        validate_index_options(index)?;
        self.mutate(|tx| {
            let mut meta = load_meta(tx, database, store)?;
            if meta
                .indexes
                .iter()
                .any(|existing| existing.name == index.name)
            {
                return Err(StorageError::AlreadyExists);
            }
            meta.indexes.push(index.clone());
            tx.insert(&store_key(database, store), &encode_meta_v2(&meta)?)?;
            if let Some(kp) = index.key_path.as_ref() {
                backfill_index(tx, database, store, index, kp)?;
            }
            Ok(())
        })
    }

    /// Removes an index and every entry stored under it.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownIndex`], [`StorageError::ReadOnly`], or
    /// quota errors.
    pub fn delete_index(
        &mut self,
        database: &str,
        store: &str,
        index: &str,
    ) -> Result<(), StorageError> {
        self.mutate(|tx| {
            let mut meta = load_meta(tx, database, store)?;
            let Some(position) = meta.indexes.iter().position(|entry| entry.name == index) else {
                return Err(StorageError::UnknownIndex);
            };
            meta.indexes.remove(position);
            tx.insert(&store_key(database, store), &encode_meta_v2(&meta)?)?;
            remove_prefix(tx, &index_name_prefix(database, store, index))
        })
    }

    /// Creates an object store and its indexes.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownDatabase`] when the database is missing,
    /// [`StorageError::AlreadyExists`] when the store exists, or a name,
    /// quota, or read-only error.
    pub fn create_store(
        &mut self,
        database: &str,
        store: &str,
        indexes: &[IndexSpec],
    ) -> Result<(), StorageError> {
        if !valid_name(database) || !valid_name(store) {
            return Err(StorageError::InvalidName);
        }
        self.mutate(|tx| {
            require_database(tx, database)?;
            let key = store_key(database, store);
            if tx.get(&key).is_some() {
                return Err(StorageError::AlreadyExists);
            }
            let meta = encode_meta(indexes)?;
            tx.insert(&key, &meta)?;
            Ok(())
        })
    }

    /// Stores a structured-clone value with full W3C `IndexedDB` 3.0 `keyPath`,
    /// `autoIncrement`, `unique`/`multiEntry` index extraction, and `add` vs `put`
    /// semantics. Returns the resolved primary [`IdbKey`].
    ///
    /// # Errors
    /// Returns [`StorageError::Constraint`], [`StorageError::InvalidKeyRange`],
    /// [`StorageError::DataClone`], or catalog/quota errors.
    pub fn put_value(
        &mut self,
        database: &str,
        store: &str,
        explicit_key: Option<&IdbKey>,
        graph: &mut Graph,
        root: NodeId,
        overwrite: bool,
    ) -> Result<IdbKey, StorageError> {
        self.mutate(|tx| {
            let meta = load_meta(tx, database, store)?;
            let (primary_key, next_gen) =
                resolve_primary_key(tx, database, store, &meta, explicit_key, graph, root)?;
            let encoded_key = primary_key.encode()?;
            if !overwrite && tx.get(&record_key(database, store, &encoded_key)).is_some() {
                return Err(StorageError::Constraint);
            }
            let computed = compute_index_keys(&meta, graph, root)?;
            let borrowed: Vec<(&str, &[u8])> = computed
                .iter()
                .map(|(n, k)| (n.as_str(), k.as_slice()))
                .collect();
            let bytes =
                crate::clone::serialize(graph, root).map_err(crate::clone::storage_clone_error)?;
            write_record(tx, database, store, &encoded_key, &bytes, &borrowed)?;
            if let Some(next) = next_gen {
                tx.insert(&key_gen_key(database, store), &next.to_be_bytes())?;
            }
            Ok(primary_key)
        })
    }

    /// Inserts or replaces a record and the index entries in `indexes`.
    ///
    /// Supports multiple entries per index name for `multiEntry` indexes.
    /// The previous record, if any, is replaced only after the unique-index check succeeds.
    ///
    /// # Errors
    /// Returns [`StorageError::Constraint`] when a unique index collides,
    /// [`StorageError::UnknownIndex`] for an undeclared name, or quota and
    /// catalog errors. A failure leaves the overlay as it was.
    pub fn put_record(
        &mut self,
        database: &str,
        store: &str,
        key: &[u8],
        value: &[u8],
        indexes: &[(&str, &[u8])],
    ) -> Result<(), StorageError> {
        self.mutate(|tx| write_record(tx, database, store, key, value, indexes))
    }

    /// Stores the structured clone of `root`.
    ///
    /// The bytes are the structured-clone serialization. A detached buffer or
    /// other non-cloneable value does not write a record.
    ///
    /// # Errors
    /// Returns [`StorageError::DataClone`] when the value cannot be cloned, or
    /// the same errors as [`Self::put_record`].
    pub fn put_structured(
        &mut self,
        database: &str,
        store: &str,
        key: &[u8],
        graph: &crate::clone::Graph,
        root: crate::clone::NodeId,
        indexes: &[(&str, &[u8])],
    ) -> Result<(), StorageError> {
        let bytes =
            crate::clone::serialize(graph, root).map_err(crate::clone::storage_clone_error)?;
        self.put_record(database, store, key, &bytes, indexes)
    }

    /// Decodes a structured-clone record, or `None` when the key is absent.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when the stored bytes are not a
    /// structured-clone record, or a catalog error.
    pub fn get_structured(
        &self,
        database: &str,
        store: &str,
        key: &[u8],
    ) -> Result<Option<(crate::clone::Graph, crate::clone::NodeId)>, StorageError> {
        let Some(bytes) = self.get_record(database, store, key)? else {
            return Ok(None);
        };
        crate::clone::deserialize(&bytes)
            .map(Some)
            .map_err(crate::clone::storage_clone_error)
    }

    /// Owned record bytes, or `None` when the key is absent.
    ///
    /// # Errors
    /// Returns catalog and decode errors. A missing key is `Ok(None)`.
    pub fn get_record(
        &self,
        database: &str,
        store: &str,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, StorageError> {
        read_record(self.read(), database, store, key)
    }

    /// Deletes a record and its index entries. Returns whether it existed.
    ///
    /// # Errors
    /// Returns catalog, quota, and decode errors.
    pub fn delete_record(
        &mut self,
        database: &str,
        store: &str,
        key: &[u8],
    ) -> Result<bool, StorageError> {
        self.mutate(|tx| remove_record(tx, database, store, key))
    }

    /// Every record in the store, in primary-key byte order.
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn records(&self, database: &str, store: &str) -> Result<RecordList, StorageError> {
        records_in(self.read(), database, store, &IdbKeyRange::all())
    }

    /// Removes every record and index entry in `store`, keeping the store and
    /// its declared indexes (`IDBObjectStore.clear`). Returns the number of
    /// records removed.
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.4.4 (`IDBObjectStore.clear`).
    ///
    /// # Errors
    /// Returns catalog, quota, read-only, or decode errors.
    pub fn clear_store(&mut self, database: &str, store: &str) -> Result<usize, StorageError> {
        self.mutate(|tx| clear_records(tx, database, store))
    }

    /// Primary keys inside `range`, optionally truncated to `limit`
    /// (`IDBObjectStore.getAllKeys`).
    ///
    /// Spec: W3C `IndexedDB` 3.0 §3.4.4 (`IDBObjectStore.getAllKeys`).
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn record_keys(
        &self,
        database: &str,
        store: &str,
        range: &IdbKeyRange,
        limit: Option<usize>,
    ) -> Result<Vec<Vec<u8>>, StorageError> {
        record_keys_in(self.read(), database, store, range, limit)
    }

    /// Records inside `range`, in primary-key byte order.
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn records_in(
        &self,
        database: &str,
        store: &str,
        range: &IdbKeyRange,
    ) -> Result<RecordList, StorageError> {
        records_in(self.read(), database, store, range)
    }

    /// Number of records inside `range` (`IDBObjectStore.count`).
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn count_records(
        &self,
        database: &str,
        store: &str,
        range: &IdbKeyRange,
    ) -> Result<usize, StorageError> {
        count_records(self.read(), database, store, range)
    }

    /// Records whose index key equals `index_key`, in primary-key order.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownIndex`] when the name was not declared.
    pub fn index_records(
        &self,
        database: &str,
        store: &str,
        index: &str,
        index_key: &[u8],
    ) -> Result<RecordList, StorageError> {
        read_index(self.read(), database, store, index, index_key)
    }

    /// Records reached through `index` whose index key is inside `range`.
    ///
    /// Rows are ordered by index key, then primary key.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownIndex`] or a catalog/decode error.
    pub fn index_records_in(
        &self,
        database: &str,
        store: &str,
        index: &str,
        range: &IdbKeyRange,
    ) -> Result<Vec<IndexedRecord>, StorageError> {
        index_entries_in(self.read(), database, store, index, range)
    }
}

impl StorageSnapshot {
    /// Owned record bytes from this committed revision.
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn get_record(
        &self,
        database: &str,
        store: &str,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, StorageError> {
        read_record(self.read(), database, store, key)
    }

    /// Records in primary-key order at this revision.
    ///
    /// # Errors
    /// Returns catalog and decode errors.
    pub fn records(&self, database: &str, store: &str) -> Result<RecordList, StorageError> {
        records_in(self.read(), database, store, &IdbKeyRange::all())
    }
}

fn write_record(
    tx: &mut Transaction,
    database: &str,
    store: &str,
    key: &[u8],
    value: &[u8],
    indexes: &[(&str, &[u8])],
) -> Result<(), StorageError> {
    let meta = load_meta(tx, database, store)?;
    check_index_names(&meta, indexes)?;
    check_unique(tx, database, store, key, &meta, indexes)?;
    clear_record(tx, database, store, key)?;
    let framed = encode_record(value, indexes)?;
    tx.insert(&record_key(database, store, key), &framed)?;
    for (name, index_key) in indexes {
        tx.insert(&index_entry_key(database, store, name, index_key, key), b"")?;
    }
    Ok(())
}

fn remove_record(
    tx: &mut Transaction,
    database: &str,
    store: &str,
    key: &[u8],
) -> Result<bool, StorageError> {
    load_meta(tx, database, store)?;
    let existed = tx.get(&record_key(database, store, key)).is_some();
    if existed {
        clear_record(tx, database, store, key)?;
    }
    Ok(existed)
}

fn read_record(
    reader: &impl KvRead,
    database: &str,
    store: &str,
    key: &[u8],
) -> Result<Option<Vec<u8>>, StorageError> {
    load_meta(reader, database, store)?;
    let Some(framed) = reader.load(&record_key(database, store, key)) else {
        return Ok(None);
    };
    let framed = decode_record(&framed)?;
    Ok(Some(framed.value))
}

pub(crate) fn records_in(
    reader: &impl KvRead,
    database: &str,
    store: &str,
    range: &IdbKeyRange,
) -> Result<RecordList, StorageError> {
    load_meta(reader, database, store)?;
    let prefix = record_prefix(database, store);
    let kv_range = range.to_kv_range(&prefix, false);
    let mut out = Vec::new();
    for (key, framed) in reader.scan_range(&kv_range) {
        if !key.starts_with(&prefix) {
            break;
        }
        let parts = codec::rest_parts(&key, TAG_RECORD).ok_or(StorageError::Corrupt)?;
        let primary = parts.get(2).ok_or(StorageError::Corrupt)?;
        if !range.contains(primary) {
            continue;
        }
        let framed = decode_record(&framed)?;
        out.push((primary.clone(), framed.value));
    }
    Ok(out)
}

pub(crate) fn count_records(
    reader: &impl KvRead,
    database: &str,
    store: &str,
    range: &IdbKeyRange,
) -> Result<usize, StorageError> {
    load_meta(reader, database, store)?;
    let prefix = record_prefix(database, store);
    let kv_range = range.to_kv_range(&prefix, false);
    let mut count = 0_usize;
    for (key, _) in reader.scan_range(&kv_range) {
        if !key.starts_with(&prefix) {
            break;
        }
        let parts = codec::rest_parts(&key, TAG_RECORD).ok_or(StorageError::Corrupt)?;
        let primary = parts.get(2).ok_or(StorageError::Corrupt)?;
        if range.contains(primary) {
            count = count.saturating_add(1);
        }
    }
    Ok(count)
}

pub(crate) fn record_keys_in(
    reader: &impl KvRead,
    database: &str,
    store: &str,
    range: &IdbKeyRange,
    limit: Option<usize>,
) -> Result<Vec<Vec<u8>>, StorageError> {
    load_meta(reader, database, store)?;
    let prefix = record_prefix(database, store);
    let kv_range = range.to_kv_range(&prefix, false);
    let mut out = Vec::new();
    for (key, _) in reader.scan_range(&kv_range) {
        if !key.starts_with(&prefix) {
            break;
        }
        let parts = codec::rest_parts(&key, TAG_RECORD).ok_or(StorageError::Corrupt)?;
        if parts.len() != 3 {
            return Err(StorageError::Corrupt);
        }
        let primary = parts.get(2).ok_or(StorageError::Corrupt)?;
        if !range.contains(primary) {
            continue;
        }
        if let Some(limit) = limit
            && out.len() >= limit
        {
            break;
        }
        out.push(primary.clone());
    }
    Ok(out)
}

pub(crate) fn step_record_seek(
    reader: &impl KvRead,
    database: &str,
    store: &str,
    range: &IdbKeyRange,
    position: Option<&[u8]>,
    reverse: bool,
    skip: usize,
) -> Result<Option<RecordPair>, StorageError> {
    load_meta(reader, database, store)?;
    let prefix = record_prefix(database, store);
    let effective = tighten_range(range, position, reverse);
    let Some(effective) = effective else {
        return Ok(None);
    };
    let kv_range = effective.to_kv_range(&prefix, false);
    if !reverse {
        let mut seen = 0_usize;
        for (key, framed) in reader.scan_range(&kv_range) {
            if !key.starts_with(&prefix) {
                break;
            }
            let parts = codec::rest_parts(&key, TAG_RECORD).ok_or(StorageError::Corrupt)?;
            let primary = parts.get(2).ok_or(StorageError::Corrupt)?;
            if !effective.contains(primary) {
                continue;
            }
            if seen == skip {
                let decoded = decode_record(&framed)?;
                return Ok(Some((primary.clone(), decoded.value)));
            }
            seen = seen.saturating_add(1);
        }
        return Ok(None);
    }
    let rows = records_in(reader, database, store, &effective)?;
    let Some(idx) = rows.len().checked_sub(skip + 1) else {
        return Ok(None);
    };
    Ok(rows.into_iter().nth(idx))
}

fn tighten_range(
    range: &IdbKeyRange,
    position: Option<&[u8]>,
    reverse: bool,
) -> Option<IdbKeyRange> {
    let Some(pos) = position else {
        return Some(range.clone());
    };
    if reverse {
        let (upper, u_open) = match range.upper() {
            Some(existing) if existing < pos => (existing.to_vec(), range.upper_open()),
            Some(existing) if existing == pos => (existing.to_vec(), true),
            _ => (pos.to_vec(), true),
        };
        if let Some(lower) = range.lower() {
            return IdbKeyRange::bound(lower.to_vec(), upper, range.lower_open(), u_open).ok();
        }
        Some(IdbKeyRange::upper_bound(upper, u_open))
    } else {
        let (lower, l_open) = match range.lower() {
            Some(existing) if existing > pos => (existing.to_vec(), range.lower_open()),
            Some(existing) if existing == pos => (existing.to_vec(), true),
            _ => (pos.to_vec(), true),
        };
        if let Some(upper) = range.upper() {
            return IdbKeyRange::bound(lower, upper.to_vec(), l_open, range.upper_open()).ok();
        }
        Some(IdbKeyRange::lower_bound(lower, l_open))
    }
}

pub(crate) fn clear_records(
    tx: &mut Transaction,
    database: &str,
    store: &str,
) -> Result<usize, StorageError> {
    load_meta(&*tx, database, store)?;
    let prefix = record_prefix(database, store);
    let keys: Vec<Vec<u8>> = prefix_scan(tx.scan(&prefix_range(&prefix)), &prefix)
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let mut removed = 0usize;
    for key in keys {
        let parts = codec::rest_parts(&key, TAG_RECORD).ok_or(StorageError::Corrupt)?;
        if parts.len() != 3 {
            return Err(StorageError::Corrupt);
        }
        let primary = parts.get(2).ok_or(StorageError::Corrupt)?;
        clear_record(tx, database, store, primary)?;
        removed = removed.saturating_add(1);
    }
    Ok(removed)
}

pub(crate) fn index_entries_in(
    reader: &impl KvRead,
    database: &str,
    store: &str,
    index: &str,
    range: &IdbKeyRange,
) -> Result<Vec<IndexedRecord>, StorageError> {
    let meta = load_meta(reader, database, store)?;
    if !meta.indexes.iter().any(|entry| entry.name == index) {
        return Err(StorageError::UnknownIndex);
    }
    let prefix = index_name_prefix(database, store, index);
    let kv_range = range.to_kv_range(&prefix, true);
    let mut out = Vec::new();
    for (key, _) in reader.scan_range(&kv_range) {
        if !key.starts_with(&prefix) {
            break;
        }
        let parts = codec::rest_parts(&key, TAG_INDEX).ok_or(StorageError::Corrupt)?;
        if parts.len() != 5 {
            return Err(StorageError::Corrupt);
        }
        let index_key = parts.get(3).ok_or(StorageError::Corrupt)?;
        if !range.contains(index_key) {
            continue;
        }
        let primary = parts.get(4).ok_or(StorageError::Corrupt)?;
        let framed = reader
            .load(&record_key(database, store, primary))
            .ok_or(StorageError::Corrupt)?;
        let framed = decode_record(&framed)?;
        out.push(IndexedRecord {
            index_key: index_key.clone(),
            primary_key: primary.clone(),
            value: framed.value,
        });
    }
    Ok(out)
}

fn read_index(
    reader: &impl KvRead,
    database: &str,
    store: &str,
    index: &str,
    index_key: &[u8],
) -> Result<RecordList, StorageError> {
    let range = IdbKeyRange::only(index_key);
    Ok(index_entries_in(reader, database, store, index, &range)?
        .into_iter()
        .map(|record| (record.primary_key, record.value))
        .collect())
}

fn check_index_names(meta: &StoreMeta, indexes: &[(&str, &[u8])]) -> Result<(), StorageError> {
    let mut seen: Vec<(&str, &[u8])> = Vec::new();
    for (name, index_key) in indexes {
        if !valid_name(name) {
            return Err(StorageError::InvalidName);
        }
        let Some(spec) = meta.indexes.iter().find(|declared| declared.name == *name) else {
            return Err(StorageError::UnknownIndex);
        };
        if spec.multi_entry {
            if seen
                .iter()
                .any(|(s_name, s_key)| s_name == name && s_key == index_key)
            {
                return Err(StorageError::InvalidName);
            }
        } else if seen.iter().any(|(s_name, _)| s_name == name) {
            return Err(StorageError::InvalidName);
        }
        seen.push((*name, *index_key));
    }
    Ok(())
}

fn check_unique(
    tx: &Transaction,
    database: &str,
    store: &str,
    key: &[u8],
    meta: &StoreMeta,
    indexes: &[(&str, &[u8])],
) -> Result<(), StorageError> {
    for (name, index_key) in indexes {
        let unique = meta
            .indexes
            .iter()
            .find(|declared| declared.name == *name)
            .is_some_and(|declared| declared.unique);
        if !unique {
            continue;
        }
        let prefix = index_prefix(database, store, name, index_key);
        for (stored, _) in tx.prefix(&prefix) {
            let parts = codec::rest_parts(&stored, TAG_INDEX).ok_or(StorageError::Corrupt)?;
            let primary = parts.get(4).ok_or(StorageError::Corrupt)?;
            if primary.as_slice() != key {
                return Err(StorageError::Constraint);
            }
        }
    }
    Ok(())
}

fn clear_record(
    tx: &mut Transaction,
    database: &str,
    store: &str,
    key: &[u8],
) -> Result<(), StorageError> {
    let record = record_key(database, store, key);
    let Some(framed) = tx.get(&record) else {
        return Ok(());
    };
    let framed = decode_record(&framed)?;
    for (name, index_key) in &framed.indexes {
        let index = index_entry_key(database, store, name, index_key, key);
        if !tx.remove(&index)? {
            return Err(StorageError::Corrupt);
        }
    }
    if !tx.remove(&record)? {
        return Err(StorageError::Corrupt);
    }
    Ok(())
}

fn require_database(reader: &impl KvRead, database: &str) -> Result<(), StorageError> {
    if reader.load(&database_key(database)).is_none() {
        return Err(StorageError::UnknownDatabase);
    }
    Ok(())
}

fn read_database_version(
    reader: &impl KvRead,
    database: &str,
) -> Result<Option<u64>, StorageError> {
    let Some(bytes) = reader.load(&database_key(database)) else {
        return Ok(None);
    };
    decode_version(&bytes).map(Some)
}

fn decode_version(bytes: &[u8]) -> Result<u64, StorageError> {
    if bytes == [1] {
        return Ok(1);
    }
    let raw: [u8; 8] = bytes.try_into().map_err(|_| StorageError::Corrupt)?;
    let version = u64::from_be_bytes(raw);
    if version == 0 {
        return Err(StorageError::Corrupt);
    }
    Ok(version)
}

fn object_store_names(reader: &impl KvRead, database: &str) -> Result<Vec<String>, StorageError> {
    require_database(reader, database)?;
    let prefix = key_with(TAG_STORE, &[database.as_bytes()]);
    let mut names = Vec::new();
    for (key, _) in reader.prefix(&prefix) {
        let parts = codec::rest_parts(&key, TAG_STORE).ok_or(StorageError::Corrupt)?;
        let name = parts.get(1).ok_or(StorageError::Corrupt)?;
        names.push(
            std::str::from_utf8(name)
                .map_err(|_| StorageError::Corrupt)?
                .to_owned(),
        );
    }
    Ok(names)
}

fn index_specs(meta: &StoreMeta) -> Vec<IndexSpec> {
    meta.indexes
        .iter()
        .map(|entry| IndexSpec {
            name: entry.name.clone(),
            unique: entry.unique,
        })
        .collect()
}

fn validate_index_options(index: &IndexOptions) -> Result<(), StorageError> {
    if !valid_name(&index.name) {
        return Err(StorageError::InvalidName);
    }
    if index.multi_entry && matches!(index.key_path, Some(IdbKeyPath::Sequence(_))) {
        return Err(StorageError::InvalidName);
    }
    Ok(())
}

fn backfill_index(
    tx: &mut Transaction,
    database: &str,
    store: &str,
    index: &IndexOptions,
    key_path: &IdbKeyPath,
) -> Result<(), StorageError> {
    let prefix = record_prefix(database, store);
    let existing = tx.prefix(&prefix);
    for (raw_key, raw_framed) in existing {
        let parts = codec::rest_parts(&raw_key, TAG_RECORD).ok_or(StorageError::Corrupt)?;
        let primary = parts.get(2).ok_or(StorageError::Corrupt)?;
        let mut framed = decode_record(&raw_framed)?;
        let Ok((graph, root)) = crate::clone::deserialize(&framed.value) else {
            continue;
        };
        let keys = extract_index_keys(index, key_path, &graph, root)?;
        for encoded in &keys {
            if index.unique {
                let idx_pref = index_prefix(database, store, &index.name, encoded);
                for (stored, _) in tx.prefix(&idx_pref) {
                    let stored_parts =
                        codec::rest_parts(&stored, TAG_INDEX).ok_or(StorageError::Corrupt)?;
                    let other_primary = stored_parts.get(4).ok_or(StorageError::Corrupt)?;
                    if other_primary != primary {
                        return Err(StorageError::Constraint);
                    }
                }
            }
            tx.insert(
                &index_entry_key(database, store, &index.name, encoded, primary),
                b"",
            )?;
            framed.indexes.push((index.name.clone(), encoded.clone()));
        }
        if !keys.is_empty() {
            let borrowed: Vec<(&str, &[u8])> = framed
                .indexes
                .iter()
                .map(|(n, k)| (n.as_str(), k.as_slice()))
                .collect();
            tx.insert(&raw_key, &encode_record(&framed.value, &borrowed)?)?;
        }
    }
    Ok(())
}

fn resolve_primary_key(
    tx: &Transaction,
    database: &str,
    store: &str,
    meta: &StoreMeta,
    explicit_key: Option<&IdbKey>,
    graph: &mut Graph,
    root: NodeId,
) -> Result<(IdbKey, Option<u64>), StorageError> {
    let cur_gen = if meta.auto_increment {
        read_key_gen(tx, database, store)?
    } else {
        1
    };
    if let Some(kp) = meta.key_path.as_ref() {
        if explicit_key.is_some() {
            return Err(StorageError::InvalidKeyRange);
        }
        if let Some(key) = kp.evaluate(graph, root)? {
            let next_gen = meta.auto_increment.then(|| key.advance_generator(cur_gen));
            return Ok((key, next_gen));
        }
        if !meta.auto_increment {
            return Err(StorageError::InvalidKeyRange);
        }
        let gen_key = IdbKey::from_generator(cur_gen)?;
        kp.inject(graph, root, &gen_key)?;
        return Ok((gen_key, Some(cur_gen.saturating_add(1))));
    }
    if let Some(key) = explicit_key {
        key.validate()?;
        let next_gen = meta.auto_increment.then(|| key.advance_generator(cur_gen));
        return Ok((key.clone(), next_gen));
    }
    if meta.auto_increment {
        let gen_key = IdbKey::from_generator(cur_gen)?;
        return Ok((gen_key, Some(cur_gen.saturating_add(1))));
    }
    Err(StorageError::InvalidKeyRange)
}

fn compute_index_keys(
    meta: &StoreMeta,
    graph: &Graph,
    root: NodeId,
) -> Result<Vec<(String, Vec<u8>)>, StorageError> {
    let mut out = Vec::new();
    for idx in &meta.indexes {
        let Some(kp) = idx.key_path.as_ref() else {
            continue;
        };
        for encoded in extract_index_keys(idx, kp, graph, root)? {
            out.push((idx.name.clone(), encoded));
        }
    }
    Ok(out)
}

fn extract_index_keys(
    index: &IndexOptions,
    key_path: &IdbKeyPath,
    graph: &Graph,
    root: NodeId,
) -> Result<Vec<Vec<u8>>, StorageError> {
    if index.multi_entry {
        match key_path.evaluate_multi_entry(graph, root) {
            Ok(keys) => keys.iter().map(IdbKey::encode).collect(),
            Err(_) => Ok(Vec::new()),
        }
    } else {
        match key_path.evaluate(graph, root) {
            Ok(Some(key)) => Ok(vec![key.encode()?]),
            Ok(None) | Err(_) => Ok(Vec::new()),
        }
    }
}

fn read_key_gen(reader: &impl KvRead, database: &str, store: &str) -> Result<u64, StorageError> {
    let Some(bytes) = reader.load(&key_gen_key(database, store)) else {
        return Ok(1);
    };
    let raw: [u8; 8] = bytes.try_into().map_err(|_| StorageError::Corrupt)?;
    let value = u64::from_be_bytes(raw);
    if value == 0 {
        return Err(StorageError::Corrupt);
    }
    Ok(value)
}

fn key_gen_key(database: &str, store: &str) -> Vec<u8> {
    codec::key_with(TAG_KEY_GEN, &[database.as_bytes(), store.as_bytes()])
}

fn remove_prefix(tx: &mut Transaction, prefix: &[u8]) -> Result<(), StorageError> {
    let keys: Vec<Vec<u8>> = tx.scan(&prefix_range(prefix)).map(|(key, _)| key).collect();
    for key in keys {
        if !tx.remove(&key)? {
            return Err(StorageError::Corrupt);
        }
    }
    Ok(())
}

fn load_meta(reader: &impl KvRead, database: &str, store: &str) -> Result<StoreMeta, StorageError> {
    require_database(reader, database)?;
    let Some(bytes) = reader.load(&store_key(database, store)) else {
        return Err(StorageError::UnknownStore);
    };
    decode_meta(&bytes)
}

fn encode_meta(indexes: &[IndexSpec]) -> Result<Vec<u8>, StorageError> {
    let meta = StoreMeta {
        key_path: None,
        auto_increment: false,
        indexes: indexes.iter().map(IndexOptions::from_spec).collect(),
    };
    encode_meta_v2(&meta)
}

fn encode_meta_v2(meta: &StoreMeta) -> Result<Vec<u8>, StorageError> {
    let mut seen: Vec<&str> = Vec::new();
    for index in &meta.indexes {
        validate_index_options(index)?;
        if seen.contains(&index.name.as_str()) {
            return Err(StorageError::InvalidName);
        }
        seen.push(index.name.as_str());
    }
    let mut out = Vec::new();
    out.extend_from_slice(&META_V2_MAGIC);
    out.push(u8::from(meta.auto_increment));
    match meta.key_path.as_ref() {
        Some(kp) => {
            out.push(1);
            let encoded = kp.encode()?;
            write_bytes(&mut out, &encoded)?;
        }
        None => out.push(0),
    }
    let count = u32::try_from(meta.indexes.len()).map_err(|_| StorageError::TooLarge)?;
    out.extend_from_slice(&count.to_be_bytes());
    for index in &meta.indexes {
        write_bytes(&mut out, index.name.as_bytes())?;
        out.push(u8::from(index.unique));
        out.push(u8::from(index.multi_entry));
        match index.key_path.as_ref() {
            Some(kp) => {
                out.push(1);
                let encoded = kp.encode()?;
                write_bytes(&mut out, &encoded)?;
            }
            None => out.push(0),
        }
    }
    Ok(out)
}

fn decode_meta(bytes: &[u8]) -> Result<StoreMeta, StorageError> {
    if bytes.starts_with(&META_V2_MAGIC) {
        return decode_meta_v2(&bytes[META_V2_MAGIC.len()..]);
    }
    let (count, mut rest) = read_u32(bytes)?;
    let mut indexes = Vec::new();
    for _ in 0..count {
        let (name, next) = read_bytes(rest).ok_or(StorageError::Corrupt)?;
        let flag = next.first().ok_or(StorageError::Corrupt)?;
        let unique = match flag {
            0 => false,
            1 => true,
            _ => return Err(StorageError::Corrupt),
        };
        let name = std::str::from_utf8(name)
            .map_err(|_| StorageError::Corrupt)?
            .to_owned();
        indexes.push(IndexOptions {
            name,
            key_path: None,
            unique,
            multi_entry: false,
        });
        rest = next.get(1..).ok_or(StorageError::Corrupt)?;
    }
    if !rest.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok(StoreMeta {
        key_path: None,
        auto_increment: false,
        indexes,
    })
}

fn decode_meta_v2(bytes: &[u8]) -> Result<StoreMeta, StorageError> {
    let (&auto_flag, rest) = bytes.split_first().ok_or(StorageError::Corrupt)?;
    let auto_increment = match auto_flag {
        0 => false,
        1 => true,
        _ => return Err(StorageError::Corrupt),
    };
    let (&has_kp, mut rest) = rest.split_first().ok_or(StorageError::Corrupt)?;
    let key_path = match has_kp {
        0 => None,
        1 => {
            let (raw, tail) = read_bytes(rest).ok_or(StorageError::Corrupt)?;
            let (kp, leftover) = IdbKeyPath::decode(raw)?;
            if !leftover.is_empty() {
                return Err(StorageError::Corrupt);
            }
            rest = tail;
            Some(kp)
        }
        _ => return Err(StorageError::Corrupt),
    };
    let (count, mut rest) = read_u32(rest)?;
    let mut indexes = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for _ in 0..count {
        let (name_raw, next) = read_bytes(rest).ok_or(StorageError::Corrupt)?;
        let name = std::str::from_utf8(name_raw)
            .map_err(|_| StorageError::Corrupt)?
            .to_owned();
        let (&u_flag, next) = next.split_first().ok_or(StorageError::Corrupt)?;
        let (&m_flag, next) = next.split_first().ok_or(StorageError::Corrupt)?;
        let (&kp_flag, mut next) = next.split_first().ok_or(StorageError::Corrupt)?;
        let unique = match u_flag {
            0 => false,
            1 => true,
            _ => return Err(StorageError::Corrupt),
        };
        let multi_entry = match m_flag {
            0 => false,
            1 => true,
            _ => return Err(StorageError::Corrupt),
        };
        let idx_kp = match kp_flag {
            0 => None,
            1 => {
                let (raw, tail) = read_bytes(next).ok_or(StorageError::Corrupt)?;
                let (kp, leftover) = IdbKeyPath::decode(raw)?;
                if !leftover.is_empty() {
                    return Err(StorageError::Corrupt);
                }
                next = tail;
                Some(kp)
            }
            _ => return Err(StorageError::Corrupt),
        };
        indexes.push(IndexOptions {
            name,
            key_path: idx_kp,
            unique,
            multi_entry,
        });
        rest = next;
    }
    if !rest.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok(StoreMeta {
        key_path,
        auto_increment,
        indexes,
    })
}

fn encode_record(value: &[u8], indexes: &[(&str, &[u8])]) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::new();
    write_bytes(&mut out, value)?;
    let count = u32::try_from(indexes.len()).map_err(|_| StorageError::TooLarge)?;
    out.extend_from_slice(&count.to_be_bytes());
    for (name, key) in indexes {
        write_bytes(&mut out, name.as_bytes())?;
        write_bytes(&mut out, key)?;
    }
    Ok(out)
}

fn decode_record(bytes: &[u8]) -> Result<Framed, StorageError> {
    let (value, after_value) = read_bytes(bytes).ok_or(StorageError::Corrupt)?;
    let (count, mut rest) = read_u32(after_value)?;
    let mut indexes = Vec::new();
    for _ in 0..count {
        let (name, next) = read_bytes(rest).ok_or(StorageError::Corrupt)?;
        let (key, next) = read_bytes(next).ok_or(StorageError::Corrupt)?;
        let name = std::str::from_utf8(name)
            .map_err(|_| StorageError::Corrupt)?
            .to_owned();
        indexes.push((name, key.to_vec()));
        rest = next;
    }
    if !rest.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok(Framed {
        value: value.to_vec(),
        indexes,
    })
}

fn read_u32(bytes: &[u8]) -> Result<(u32, &[u8]), StorageError> {
    let raw: [u8; 4] = bytes
        .get(..4)
        .ok_or(StorageError::Corrupt)?
        .try_into()
        .map_err(|_| StorageError::Corrupt)?;
    let rest = bytes.get(4..).ok_or(StorageError::Corrupt)?;
    Ok((u32::from_be_bytes(raw), rest))
}

fn database_key(database: &str) -> Vec<u8> {
    codec::key_with(TAG_DATABASE, &[database.as_bytes()])
}

fn store_key(database: &str, store: &str) -> Vec<u8> {
    codec::key_with(TAG_STORE, &[database.as_bytes(), store.as_bytes()])
}

fn record_prefix(database: &str, store: &str) -> Vec<u8> {
    codec::key_with(TAG_RECORD, &[database.as_bytes(), store.as_bytes()])
}

fn record_key(database: &str, store: &str, key: &[u8]) -> Vec<u8> {
    codec::key_with(TAG_RECORD, &[database.as_bytes(), store.as_bytes(), key])
}

fn index_prefix(database: &str, store: &str, index: &str, index_key: &[u8]) -> Vec<u8> {
    codec::key_with(
        TAG_INDEX,
        &[
            database.as_bytes(),
            store.as_bytes(),
            index.as_bytes(),
            index_key,
        ],
    )
}

fn index_store_prefix(database: &str, store: &str) -> Vec<u8> {
    codec::key_with(TAG_INDEX, &[database.as_bytes(), store.as_bytes()])
}

fn index_name_prefix(database: &str, store: &str, index: &str) -> Vec<u8> {
    codec::key_with(
        TAG_INDEX,
        &[database.as_bytes(), store.as_bytes(), index.as_bytes()],
    )
}

fn index_entry_key(
    database: &str,
    store: &str,
    index: &str,
    index_key: &[u8],
    primary: &[u8],
) -> Vec<u8> {
    codec::key_with(
        TAG_INDEX,
        &[
            database.as_bytes(),
            store.as_bytes(),
            index.as_bytes(),
            index_key,
            primary,
        ],
    )
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;

    use super::*;
    use crate::{Partition, TxMode};

    fn part(quota: u64) -> Partition {
        Partition::new(StoragePartitionId::new(1), quota)
    }

    #[test]
    fn records_indexes_quota_and_snapshot_isolation() -> Result<(), StorageError> {
        let mut partition = part(8_192);
        let snap = partition.snapshot();
        let mut tx = partition.begin(TxMode::ReadWrite);
        tx.create_database("books")?;
        tx.create_store(
            "books",
            "shelf",
            &[
                IndexSpec {
                    name: "author".to_owned(),
                    unique: false,
                },
                IndexSpec {
                    name: "isbn".to_owned(),
                    unique: true,
                },
            ],
        )?;
        tx.put_record(
            "books",
            "shelf",
            b"b",
            b"second",
            &[("author", b"ada"), ("isbn", b"2")],
        )?;
        tx.put_record(
            "books",
            "shelf",
            b"a",
            b"first",
            &[("author", b"ada"), ("isbn", b"1")],
        )?;
        let listed = tx.index_records("books", "shelf", "author", b"ada")?;
        assert_eq!(
            listed,
            vec![
                (b"a".to_vec(), b"first".to_vec()),
                (b"b".to_vec(), b"second".to_vec())
            ]
        );
        let collision = tx.put_record("books", "shelf", b"c", b"other", &[("isbn", b"1")]);
        assert!(matches!(collision, Err(StorageError::Constraint)));
        assert_eq!(
            tx.get_record("books", "shelf", b"a")?,
            Some(b"first".to_vec())
        );
        assert_eq!(tx.get_record("books", "shelf", b"c")?, None);

        let used = tx.used();
        let huge = tx.put_record("books", "shelf", b"z", &vec![7; 20_000], &[]);
        assert!(matches!(huge, Err(StorageError::QuotaExceeded { .. })));
        assert_eq!(tx.used(), used);
        assert_eq!(
            tx.get_record("books", "shelf", b"a")?,
            Some(b"first".to_vec())
        );

        assert_eq!(
            snap.get_record("books", "shelf", b"a"),
            Err(StorageError::UnknownDatabase)
        );
        partition.commit(tx)?;
        let committed = partition.snapshot();
        assert_eq!(
            committed.get_record("books", "shelf", b"a")?,
            Some(b"first".to_vec())
        );
        assert_eq!(
            snap.get_record("books", "shelf", b"a"),
            Err(StorageError::UnknownDatabase)
        );

        let mut reader = partition.begin(TxMode::ReadOnly);
        assert!(matches!(
            reader.put_record("books", "shelf", b"a", b"nope", &[]),
            Err(StorageError::ReadOnly)
        ));
        assert_eq!(
            reader.get_record("books", "shelf", b"b")?,
            Some(b"second".to_vec())
        );
        let records = reader.records("books", "shelf")?;
        assert_eq!(records[0].0, b"a");
        assert!(reader.delete_record("books", "shelf", b"a").is_err());
        Ok(())
    }

    #[test]
    fn structured_record_round_trips_through_the_store() -> Result<(), StorageError> {
        let partition = part(8_192);
        let mut tx = partition.begin(TxMode::ReadWrite);
        tx.create_database("notes")?;
        tx.create_store("notes", "items", &[])?;
        let mut graph = crate::clone::Graph::new();
        let object = graph.push(crate::clone::ValueNode::Object(Vec::new()));
        graph
            .set(
                object,
                crate::clone::ValueNode::Object(vec![("self".to_owned(), object)]),
            )
            .map_err(|_| StorageError::DataClone)?;
        tx.put_structured("notes", "items", b"a", &graph, object, &[])?;
        let stored = tx
            .get_structured("notes", "items", b"a")?
            .ok_or(StorageError::NotFound)?;
        let crate::clone::ValueNode::Object(properties) =
            stored.0.get(stored.1).ok_or(StorageError::Corrupt)?
        else {
            return Err(StorageError::Corrupt);
        };
        assert_eq!(properties.len(), 1);
        assert_eq!(properties[0].0, "self");
        assert_eq!(properties[0].1, stored.1);
        let rejected = graph.push(crate::clone::ValueNode::Uncloneable(
            crate::clone::UncloneableKind::Symbol,
        ));
        assert!(matches!(
            tx.put_structured("notes", "items", b"b", &graph, rejected, &[]),
            Err(StorageError::DataClone)
        ));
        assert_eq!(tx.get_record("notes", "items", b"b")?, None);
        Ok(())
    }

    #[test]
    fn key_ranges_versions_and_catalog_mutations_round_trip() -> Result<(), StorageError> {
        let partition = part(16_384);
        let mut tx = partition.begin(TxMode::ReadWrite);
        tx.create_database("shop")?;
        assert_eq!(tx.database_version("shop")?, Some(1));
        assert_eq!(tx.database_version("absent")?, None);
        assert_eq!(
            tx.create_database_at("shop", 2),
            Err(StorageError::AlreadyExists)
        );
        assert_eq!(tx.set_database_version("shop", 3)?, 1);
        assert_eq!(
            tx.set_database_version("shop", 3),
            Err(StorageError::VersionError {
                requested: 3,
                existing: 3
            })
        );
        tx.create_store(
            "shop",
            "items",
            &[IndexSpec {
                name: "tag".to_owned(),
                unique: false,
            }],
        )?;
        tx.create_store("shop", "zebra", &[])?;
        assert_eq!(
            tx.object_store_names("shop")?,
            vec!["items".to_owned(), "zebra".to_owned()]
        );
        for key in [b"a", b"c", b"e"] {
            tx.put_record("shop", "items", key, key, &[("tag", b"t")])?;
        }
        let middle = tx.records_in(
            "shop",
            "items",
            &IdbKeyRange::bound(b"b", b"e", false, true)?,
        )?;
        assert_eq!(middle, vec![(b"c".to_vec(), b"c".to_vec())]);
        assert_eq!(tx.count_records("shop", "items", &IdbKeyRange::all())?, 3);
        let indexed = tx.index_records_in("shop", "items", "tag", &IdbKeyRange::only(b"t"))?;
        assert_eq!(indexed.len(), 3);
        assert_eq!(indexed[0].primary_key, b"a");

        let later = IndexSpec {
            name: "later".to_owned(),
            unique: true,
        };
        tx.create_index("shop", "items", &later)?;
        assert_eq!(
            tx.index_specs("shop", "items")?,
            vec![
                IndexSpec {
                    name: "tag".to_owned(),
                    unique: false,
                },
                later.clone()
            ]
        );
        assert_eq!(
            tx.create_index("shop", "items", &later),
            Err(StorageError::AlreadyExists)
        );
        tx.delete_index("shop", "items", "tag")?;
        assert_eq!(tx.index_specs("shop", "items")?, vec![later]);
        assert_eq!(
            tx.index_records_in("shop", "items", "tag", &IdbKeyRange::all()),
            Err(StorageError::UnknownIndex)
        );
        tx.delete_store("shop", "items")?;
        assert_eq!(tx.object_store_names("shop")?, vec!["zebra".to_owned()]);
        tx.delete_database("shop")?;
        assert_eq!(tx.database_version("shop")?, None);
        Ok(())
    }

    #[test]
    fn invalid_versions_and_missing_catalog_entries_are_rejected() {
        let partition = part(4_096);
        let mut tx = partition.begin(TxMode::ReadWrite);
        assert_eq!(
            tx.create_database_at("zero", 0),
            Err(StorageError::InvalidVersion)
        );
        assert_eq!(tx.create_database_at("", 1), Err(StorageError::InvalidName));
        assert_eq!(
            tx.delete_database("missing"),
            Err(StorageError::UnknownDatabase)
        );
        assert_eq!(
            tx.set_database_version("missing", 2),
            Err(StorageError::UnknownDatabase)
        );
        assert_eq!(
            tx.delete_store("missing", "store"),
            Err(StorageError::UnknownDatabase)
        );
        assert_eq!(
            tx.delete_index("missing", "store", "index"),
            Err(StorageError::UnknownDatabase)
        );
    }
}
