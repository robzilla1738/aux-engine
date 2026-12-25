//! Database metadata and the key layout of one storage key's `IndexedDB` store.
//!
//! Spec: W3C `IndexedDB` 3.0 §2.1–§2.6 (database, object store, index).
//! Stores and indexes are addressed by number, so renaming one rewrites no
//! record.

use crate::idb_key::IdbKeyPath;

use super::proto::{IndexSchema, Name, Schema, StoreSchema};

const TAG_DATABASE: u8 = 1;
const TAG_NEXT_DATABASE: u8 = 2;
const TAG_RECORD: u8 = 3;
const TAG_INDEX: u8 = 4;
const TAG_GENERATOR: u8 = 5;

/// One index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IndexMeta {
    pub(super) id: u32,
    pub(super) name: Name,
    pub(super) key_path: IdbKeyPath,
    pub(super) unique: bool,
    pub(super) multi_entry: bool,
}

/// One object store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StoreMeta {
    pub(super) id: u32,
    pub(super) next_index: u32,
    pub(super) name: Name,
    pub(super) key_path: Option<IdbKeyPath>,
    pub(super) auto_increment: bool,
    pub(super) indexes: Vec<IndexMeta>,
}

/// One database.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct DatabaseMeta {
    pub(super) id: u32,
    pub(super) next_store: u32,
    pub(super) version: u64,
    pub(super) stores: Vec<StoreMeta>,
}

impl DatabaseMeta {
    pub(super) fn schema(&self) -> Schema {
        Schema {
            version: self.version,
            stores: self
                .stores
                .iter()
                .map(|store| StoreSchema {
                    name: store.name.clone(),
                    key_path: store.key_path.clone(),
                    auto_increment: store.auto_increment,
                    indexes: store
                        .indexes
                        .iter()
                        .map(|index| IndexSchema {
                            name: index.name.clone(),
                            key_path: index.key_path.clone(),
                            unique: index.unique,
                            multi_entry: index.multi_entry,
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    pub(super) fn store(&self, name: &[u16]) -> Option<&StoreMeta> {
        self.stores.iter().find(|store| store.name == name)
    }

    pub(super) fn store_mut(&mut self, name: &[u16]) -> Option<&mut StoreMeta> {
        self.stores.iter_mut().find(|store| store.name == name)
    }
}

/// Where a database's metadata is stored.
pub(super) fn database_key(name: &[u16]) -> Vec<u8> {
    let mut key = vec![TAG_DATABASE];
    key.extend(name.iter().flat_map(|unit| unit.to_be_bytes()));
    key
}

/// Prefix shared by every database's metadata.
pub(super) const DATABASE_PREFIX: [u8; 1] = [TAG_DATABASE];

/// The name a [`database_key`] was made from.
pub(super) fn database_name(key: &[u8]) -> Option<Name> {
    let (pairs, odd) = key.strip_prefix(&DATABASE_PREFIX)?.as_chunks::<2>();
    odd.is_empty()
        .then(|| pairs.iter().map(|pair| u16::from_be_bytes(*pair)).collect())
}

/// Counter for database numbers, which are never reused.
pub(super) const NEXT_DATABASE_KEY: [u8; 1] = [TAG_NEXT_DATABASE];

fn prefix(tag: u8, ids: &[u32]) -> Vec<u8> {
    let mut key = vec![tag];
    key.extend(ids.iter().flat_map(|id| id.to_be_bytes()));
    key
}

/// Records of one store, followed by the encoded primary key.
pub(super) fn record_prefix(database: u32, store: u32) -> Vec<u8> {
    prefix(TAG_RECORD, &[database, store])
}

/// Entries of one index, followed by the encoded index key and primary key.
/// Both encodings are prefix-free and ordered, so byte order is the order of
/// the pair.
pub(super) fn index_prefix(database: u32, store: u32, index: u32) -> Vec<u8> {
    prefix(TAG_INDEX, &[database, store, index])
}

/// Every index entry of one store.
pub(super) fn store_index_prefix(database: u32, store: u32) -> Vec<u8> {
    prefix(TAG_INDEX, &[database, store])
}

/// The key generator of one store.
pub(super) fn generator_key(database: u32, store: u32) -> Vec<u8> {
    prefix(TAG_GENERATOR, &[database, store])
}

/// The prefixes under which all of a database's data lives.
pub(super) fn data_prefixes(database: u32) -> [Vec<u8>; 3] {
    [TAG_RECORD, TAG_INDEX, TAG_GENERATOR].map(|tag| prefix(tag, &[database]))
}
