//! Writing records and keeping their indexes and key generator true.
//!
//! Spec: W3C `IndexedDB` 3.0 §6.1 (store a record), §6.5 (delete records),
//! §6.6 (clear an object store), §4.5 (`createIndex` population).

use crate::clone::{Graph, NodeId};
use crate::idb_key::IdbKey;
use crate::idb_range::IdbKeyRange;

use super::bounds::record_range;
use super::catalog::{IndexMeta, StoreMeta, generator_key, index_prefix, record_prefix};
use super::proto::{ErrorKind, Output};
use super::view::{View, under};

/// A failed operation: what the request reports.
pub(super) type OpResult<T> = Result<T, ErrorKind>;

/// Storage failures are `UnknownError` to the page, apart from quota.
pub(super) fn backend<T>(result: Result<T, crate::StorageError>) -> OpResult<T> {
    result.map_err(|error| match error {
        crate::StorageError::QuotaExceeded { .. } => ErrorKind::QuotaExceeded,
        _ => ErrorKind::Unknown,
    })
}

/// A stored record: the index entries that point at it, then its value.
pub(super) struct Framed<'a> {
    pub(super) entries: Vec<(u32, &'a [u8])>,
    pub(super) value: &'a [u8],
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> OpResult<&'a [u8]> {
    let (head, rest) = input.split_at_checked(len).ok_or(ErrorKind::Unknown)?;
    *input = rest;
    Ok(head)
}

fn take_u32(input: &mut &[u8]) -> OpResult<u32> {
    let bytes = take(input, 4)?.try_into().map_err(|_| ErrorKind::Unknown)?;
    Ok(u32::from_le_bytes(bytes))
}

pub(super) fn unframe(mut bytes: &[u8]) -> OpResult<Framed<'_>> {
    let mut entries = Vec::new();
    for _ in 0..take_u32(&mut bytes)? {
        let index = take_u32(&mut bytes)?;
        let len = take_u32(&mut bytes)? as usize;
        entries.push((index, take(&mut bytes, len)?));
    }
    Ok(Framed {
        entries,
        value: bytes,
    })
}

fn frame(entries: &[(u32, Vec<u8>)], value: &[u8]) -> OpResult<Vec<u8>> {
    let length = |len: usize| u32::try_from(len).map_err(|_| ErrorKind::Unknown);
    let mut out = Vec::with_capacity(4 + value.len());
    out.extend_from_slice(&length(entries.len())?.to_le_bytes());
    for (index, key) in entries {
        out.extend_from_slice(&index.to_le_bytes());
        out.extend_from_slice(&length(key.len())?.to_le_bytes());
        out.extend_from_slice(key);
    }
    out.extend_from_slice(value);
    Ok(out)
}

fn record_key(database: u32, store: u32, primary: &[u8]) -> Vec<u8> {
    let mut key = record_prefix(database, store);
    key.extend_from_slice(primary);
    key
}

fn entry_key(database: u32, store: u32, index: u32, key: &[u8], primary: &[u8]) -> Vec<u8> {
    let mut out = index_prefix(database, store, index);
    out.extend_from_slice(key);
    out.extend_from_slice(primary);
    out
}

/// The store an operation addresses, with its database number.
#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub(super) database: u32,
    pub(super) store: &'a StoreMeta,
}

impl Target<'_> {
    pub(super) fn record(&self, primary: &[u8]) -> Vec<u8> {
        record_key(self.database, self.store.id, primary)
    }

    fn entry(&self, index: u32, key: &[u8], primary: &[u8]) -> Vec<u8> {
        entry_key(self.database, self.store.id, index, key, primary)
    }

    /// Fails when `index` is unique and `key` already points elsewhere.
    fn check_unique(
        &self,
        view: &View<'_>,
        index: &IndexMeta,
        key: &[u8],
        primary: &[u8],
    ) -> OpResult<()> {
        if !index.unique {
            return Ok(());
        }
        let mut prefix = index_prefix(self.database, self.store.id, index.id);
        prefix.extend_from_slice(key);
        for found in view.scan(&under(&prefix)) {
            let (found, _) = backend(found)?;
            if found.get(prefix.len()..) != Some(primary) {
                return Err(ErrorKind::Constraint);
            }
        }
        Ok(())
    }

    /// Drops the record at `primary` and every index entry it made.
    pub(super) fn remove(&self, view: &mut View<'_>, primary: &[u8]) -> OpResult<bool> {
        let key = self.record(primary);
        let Some(bytes) = backend(view.get(&key))? else {
            return Ok(false);
        };
        for (index, index_key) in unframe(&bytes)?.entries {
            view.remove(self.entry(index, index_key, primary));
        }
        view.remove(key);
        Ok(true)
    }
}

fn index_keys(index: &IndexMeta, graph: &Graph, root: NodeId) -> OpResult<Vec<Vec<u8>>> {
    // A value without a valid key at the path is simply not in the index.
    let keys = if index.multi_entry {
        index
            .key_path
            .evaluate_multi_entry(graph, root)
            .unwrap_or_default()
    } else {
        index
            .key_path
            .evaluate(graph, root)
            .unwrap_or_default()
            .into_iter()
            .collect()
    };
    keys.iter()
        .map(|key| key.encode().map_err(|_| ErrorKind::Data))
        .collect()
}

fn read_generator(view: &View<'_>, target: Target<'_>) -> OpResult<u64> {
    let key = generator_key(target.database, target.store.id);
    match backend(view.get(&key))? {
        Some(bytes) => bytes
            .try_into()
            .map(u64::from_be_bytes)
            .map_err(|_| ErrorKind::Unknown),
        None => Ok(1),
    }
}

/// A record ready to be written: its key, the value to store, and the value's
/// graph when a key path has to read it.
struct Keyed {
    primary: Vec<u8>,
    /// The generator's next value, stored only if the record is.
    generator: Option<u64>,
    value: Vec<u8>,
    graph: Option<(Graph, NodeId)>,
}

/// Picks the primary key of a record, running the key generator and writing a
/// generated key into the value where the store has an in-line key path.
/// Nothing is stored here.
fn resolve_key(
    view: &View<'_>,
    target: Target<'_>,
    value: Vec<u8>,
    explicit: Option<Vec<u8>>,
) -> OpResult<Keyed> {
    let store = target.store;
    let mut graph = if store.key_path.is_some() || !store.indexes.is_empty() {
        Some(crate::clone::deserialize(&value).map_err(|_| ErrorKind::DataClone)?)
    } else {
        None
    };
    let mut value = value;
    let current = if store.auto_increment {
        read_generator(view, target)?
    } else {
        1
    };
    let generate = || IdbKey::from_generator(current).map_err(|_| ErrorKind::Constraint);
    let (key, next) = match (&store.key_path, explicit, graph.as_mut()) {
        (Some(path), None, Some((graph, root))) => {
            match path.evaluate(graph, *root).map_err(|_| ErrorKind::Data)? {
                Some(key) => {
                    let next = key.advance_generator(current);
                    (key, next)
                }
                None if store.auto_increment => {
                    let key = generate()?;
                    path.inject(graph, *root, &key)
                        .map_err(|_| ErrorKind::Data)?;
                    value =
                        crate::clone::serialize(graph, *root).map_err(|_| ErrorKind::DataClone)?;
                    (key, current.saturating_add(1))
                }
                None => return Err(ErrorKind::Data),
            }
        }
        (None, Some(bytes), _) => {
            let key = IdbKey::decode(&bytes).map_err(|_| ErrorKind::Data)?;
            let next = key.advance_generator(current);
            (key, next)
        }
        (None, None, _) if store.auto_increment => (generate()?, current.saturating_add(1)),
        _ => return Err(ErrorKind::Data),
    };
    Ok(Keyed {
        generator: (store.auto_increment && next != current).then_some(next),
        primary: key.encode().map_err(|_| ErrorKind::Data)?,
        value,
        graph,
    })
}

/// `put` and `add`. A failure leaves nothing behind (W3C `IndexedDB` 3.0 §5.6:
/// the changes of a failed operation are reverted).
pub(super) fn put(
    view: &mut View<'_>,
    target: Target<'_>,
    value: Vec<u8>,
    explicit: Option<Vec<u8>>,
    overwrite: bool,
) -> OpResult<Output> {
    let record = resolve_key(view, target, value, explicit)?;
    let primary = record.primary;
    let slot = target.record(&primary);
    if !overwrite && backend(view.get(&slot))?.is_some() {
        return Err(ErrorKind::Constraint);
    }
    let mut entries = Vec::new();
    if let Some((graph, root)) = &record.graph {
        for index in &target.store.indexes {
            for key in index_keys(index, graph, *root)? {
                target.check_unique(view, index, &key, &primary)?;
                entries.push((index.id, key));
            }
        }
    }
    if let Some(next) = record.generator {
        let generator = generator_key(target.database, target.store.id);
        view.put(generator, next.to_be_bytes().to_vec());
    }
    target.remove(view, &primary)?;
    for (index, key) in &entries {
        view.put(target.entry(*index, key, &primary), Vec::new());
    }
    view.put(slot, frame(&entries, &record.value)?);
    Ok(Output::Key(primary))
}

/// `delete`.
pub(super) fn delete(
    view: &mut View<'_>,
    target: Target<'_>,
    range: &IdbKeyRange,
) -> OpResult<Output> {
    let prefix = record_prefix(target.database, target.store.id);
    if let Some(only) = range.single() {
        target.remove(view, only)?;
        return Ok(Output::Nothing);
    }
    let keys = view
        .scan(&record_range(&prefix, range))
        .map(|entry| entry.map(|(key, _)| key))
        .collect::<Result<Vec<_>, _>>();
    for key in backend(keys)? {
        let primary = key.get(prefix.len()..).ok_or(ErrorKind::Unknown)?;
        target.remove(view, primary)?;
    }
    Ok(Output::Nothing)
}

/// `clear`.
pub(super) fn clear(view: &mut View<'_>, target: Target<'_>) -> OpResult<Output> {
    let records = record_prefix(target.database, target.store.id);
    backend(view.remove_under(&records))?;
    let entries = super::catalog::store_index_prefix(target.database, target.store.id);
    backend(view.remove_under(&entries))?;
    Ok(Output::Nothing)
}

/// Adds the records already in the store to a new index.
pub(super) fn populate(view: &mut View<'_>, target: Target<'_>, index: &IndexMeta) -> OpResult<()> {
    let prefix = record_prefix(target.database, target.store.id);
    // Entries are written while walking, so resume by key rather than holding
    // the iterator across the writes.
    let mut range = under(&prefix);
    while let Some((slot, bytes)) = backend(view.first(&range))? {
        let primary = slot.get(prefix.len()..).ok_or(ErrorKind::Unknown)?.to_vec();
        range.lower = ae_storage_kv::Bound::Excluded(slot.clone());
        let framed = unframe(&bytes)?;
        let Ok((graph, root)) = crate::clone::deserialize(framed.value) else {
            continue;
        };
        let keys = index_keys(index, &graph, root)?;
        if keys.is_empty() {
            continue;
        }
        let mut entries: Vec<(u32, Vec<u8>)> = framed
            .entries
            .iter()
            .map(|(id, key)| (*id, key.to_vec()))
            .collect();
        for key in keys {
            target.check_unique(view, index, &key, &primary)?;
            view.put(target.entry(index.id, &key, &primary), Vec::new());
            entries.push((index.id, key));
        }
        let value = framed.value.to_vec();
        view.put(slot, frame(&entries, &value)?);
    }
    Ok(())
}

/// Removes an index's entries. Records keep their mention of it, which is
/// harmless because index numbers are never reused.
pub(super) fn drop_index(view: &mut View<'_>, target: Target<'_>, index: u32) -> OpResult<()> {
    let prefix = index_prefix(target.database, target.store.id, index);
    backend(view.remove_under(&prefix))
}
