//! Object stores and secondary indexes on the MVCC tree.
//!
//! Spec: `IndexedDB` (records, unique and multi-entry indexes are not both
//! implemented — each index is one key per record, and a unique index rejects
//! a second primary key). Values are caller-supplied bytes. This crate does
//! not parse structured clone or key paths. Index keys are explicit.

use ae_storage_kv::{Snapshot, Transaction};

use crate::codec::{
    self, TAG_DATABASE, TAG_INDEX, TAG_RECORD, TAG_STORE, prefix_range, prefix_scan, read_bytes,
    valid_name, write_bytes,
};
use crate::error::StorageError;
use crate::{StorageSnapshot, StorageTx};

type RecordList = Vec<(Vec<u8>, Vec<u8>)>;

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

struct StoreMeta {
    indexes: Vec<(String, bool)>,
}

trait KvRead {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>>;
    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)>;
}

impl KvRead for Transaction {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get(key)
    }

    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        prefix_scan(self.scan(&prefix_range(prefix)), prefix)
    }
}

impl KvRead for Snapshot {
    fn load(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get(key)
    }

    fn prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        prefix_scan(self.scan(&prefix_range(prefix)), prefix)
    }
}

impl StorageTx {
    /// Creates an empty database.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`], [`StorageError::AlreadyExists`],
    /// [`StorageError::ReadOnly`], or [`StorageError::QuotaExceeded`].
    pub fn create_database(&mut self, name: &str) -> Result<(), StorageError> {
        if !valid_name(name) {
            return Err(StorageError::InvalidName);
        }
        self.mutate(|tx| {
            let key = database_key(name);
            if tx.get(&key).is_some() {
                return Err(StorageError::AlreadyExists);
            }
            tx.insert(&key, &[1])?;
            Ok(())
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

    /// Inserts or replaces a record and the index entries in `indexes`.
    ///
    /// An index omitted from `indexes` is sparse for this record. The previous
    /// record, if any, is replaced only after the unique-index check succeeds.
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
        list_records(self.read(), database, store)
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
        list_records(self.read(), database, store)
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

fn list_records(
    reader: &impl KvRead,
    database: &str,
    store: &str,
) -> Result<RecordList, StorageError> {
    load_meta(reader, database, store)?;
    let prefix = record_prefix(database, store);
    let mut out = Vec::new();
    for (key, framed) in reader.prefix(&prefix) {
        let parts = codec::rest_parts(&key, TAG_RECORD).ok_or(StorageError::Corrupt)?;
        let primary = parts.get(2).ok_or(StorageError::Corrupt)?;
        let framed = decode_record(&framed)?;
        out.push((primary.clone(), framed.value));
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
    let meta = load_meta(reader, database, store)?;
    if !meta.indexes.iter().any(|(name, _)| name == index) {
        return Err(StorageError::UnknownIndex);
    }
    let prefix = index_prefix(database, store, index, index_key);
    let mut out = Vec::new();
    for (key, _) in reader.prefix(&prefix) {
        let parts = codec::rest_parts(&key, TAG_INDEX).ok_or(StorageError::Corrupt)?;
        if parts.len() != 5 {
            return Err(StorageError::Corrupt);
        }
        let primary = parts.get(4).ok_or(StorageError::Corrupt)?;
        let framed = reader
            .load(&record_key(database, store, primary))
            .ok_or(StorageError::Corrupt)?;
        let framed = decode_record(&framed)?;
        out.push((primary.clone(), framed.value));
    }
    Ok(out)
}

fn check_index_names(meta: &StoreMeta, indexes: &[(&str, &[u8])]) -> Result<(), StorageError> {
    let mut seen = Vec::new();
    for (name, _) in indexes {
        if !valid_name(name) || seen.contains(name) {
            return Err(StorageError::InvalidName);
        }
        if !meta.indexes.iter().any(|(declared, _)| declared == name) {
            return Err(StorageError::UnknownIndex);
        }
        seen.push(*name);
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
            .find(|(declared, _)| declared == name)
            .is_some_and(|(_, unique)| *unique);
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

fn load_meta(reader: &impl KvRead, database: &str, store: &str) -> Result<StoreMeta, StorageError> {
    require_database(reader, database)?;
    let Some(bytes) = reader.load(&store_key(database, store)) else {
        return Err(StorageError::UnknownStore);
    };
    decode_meta(&bytes)
}

fn encode_meta(indexes: &[IndexSpec]) -> Result<Vec<u8>, StorageError> {
    let mut seen = Vec::new();
    for index in indexes {
        if !valid_name(&index.name) || seen.iter().any(|name: &String| name == &index.name) {
            return Err(StorageError::InvalidName);
        }
        seen.push(index.name.clone());
    }
    let mut out = Vec::new();
    let count = u32::try_from(indexes.len()).map_err(|_| StorageError::TooLarge)?;
    out.extend_from_slice(&count.to_be_bytes());
    for index in indexes {
        write_bytes(&mut out, index.name.as_bytes())?;
        out.push(u8::from(index.unique));
    }
    Ok(out)
}

fn decode_meta(bytes: &[u8]) -> Result<StoreMeta, StorageError> {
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
        indexes.push((name, unique));
        rest = next.get(1..).ok_or(StorageError::Corrupt)?;
    }
    if !rest.is_empty() {
        return Err(StorageError::Corrupt);
    }
    Ok(StoreMeta { indexes })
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
}
