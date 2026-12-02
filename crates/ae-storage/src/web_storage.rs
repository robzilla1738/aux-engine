//! Origin/session storage areas behind the Web Storage `Storage` interface.
//!
//! Spec: WHATWG HTML §12.2 (Web storage), especially §12.2.1 (`Storage`),
//! §12.2.2 (`sessionStorage`), and §12.2.3 (`localStorage`). Keys and values
//! are `DOMStrings`, so this layer stores exact UTF-16 code units rather than
//! lossy UTF-8 text. The storage process is handed an already-normalized
//! opaque area identifier by the embedder: a storage key for `localStorage`,
//! or a session-storage copying scope for `sessionStorage`. Area isolation
//! and event broadcast are runtime/kernel responsibilities; this module owns
//! deterministic transactional contents and ordering.

use ae_storage_kv::{Snapshot, Transaction};

use crate::codec::{
    TAG_WEB_STORAGE, TAG_WEB_STORAGE_META, key_with, prefix_range, prefix_scan, rest_parts,
};
use crate::error::StorageError;
use crate::{StorageSnapshot, StorageTx};

const KIND_LOCAL: u8 = 1;
const KIND_SESSION: u8 = 2;

/// Which Web Storage area family an identifier belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebStorageKind {
    /// Persistent per-storage-key storage backing `localStorage`.
    Local,
    /// Per-session storage backing `sessionStorage`.
    Session,
}

impl WebStorageKind {
    const fn byte(self) -> u8 {
        match self {
            Self::Local => KIND_LOCAL,
            Self::Session => KIND_SESSION,
        }
    }
}

/// A storage-keyed Web Storage area.
///
/// The identifier is intentionally opaque. Callers must normalize serialization,
/// trailing-dot, port, scheme, and registrable-domain rules before constructing
/// it; storage must not reparse or merge distinct embedder namespaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebStorageArea {
    kind: WebStorageKind,
    id: Vec<u8>,
}

impl WebStorageArea {
    /// A `localStorage` area for one normalized storage key.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidStorageArea`] for an empty identifier.
    pub fn local(id: impl Into<Vec<u8>>) -> Result<Self, StorageError> {
        Self::new(WebStorageKind::Local, id)
    }

    /// A `sessionStorage` area for one session scope.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidStorageArea`] for an empty identifier.
    pub fn session(id: impl Into<Vec<u8>>) -> Result<Self, StorageError> {
        Self::new(WebStorageKind::Session, id)
    }

    fn new(kind: WebStorageKind, id: impl Into<Vec<u8>>) -> Result<Self, StorageError> {
        let id = id.into();
        if id.is_empty() {
            return Err(StorageError::InvalidStorageArea);
        }
        Ok(Self { kind, id })
    }

    /// Area family.
    #[must_use]
    pub const fn kind(&self) -> WebStorageKind {
        self.kind
    }

    /// Opaque embedder-supplied area identifier.
    #[must_use]
    pub fn id(&self) -> &[u8] {
        &self.id
    }
}

/// Result of a Web Storage `setItem` operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebStorageSet {
    /// A new key was appended to the area's ordering.
    Added,
    /// An existing key's value changed without changing its ordering.
    Updated,
    /// The existing value was identical, so the specification does nothing.
    Unchanged,
}

/// One ordered Web Storage key/value pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebStorageItem {
    /// Exact UTF-16 key code units.
    pub key: Vec<u16>,
    /// Exact UTF-16 value code units.
    pub value: Vec<u16>,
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
    /// Number of key/value pairs in `area` (`Storage.length`).
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when a stored record cannot be decoded.
    pub fn web_storage_length(&self, area: &WebStorageArea) -> Result<usize, StorageError> {
        web_storage_length(self.read(), area)
    }

    /// The key at `index` in the area's current ordering (`Storage.key`).
    ///
    /// New keys are appended. Updating a value does not reorder its key;
    /// removing and re-adding it appends a new entry. This matches the ordered
    /// map behavior used by WHATWG HTML §12.2.1 while remaining deterministic
    /// across storage transactions.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when a stored record cannot be decoded.
    pub fn web_storage_key(
        &self,
        area: &WebStorageArea,
        index: usize,
    ) -> Result<Option<Vec<u16>>, StorageError> {
        web_storage_key(self.read(), area, index)
    }

    /// Exact UTF-16 value for `key` (`Storage.getItem`).
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when the record cannot be decoded.
    pub fn web_storage_get(
        &self,
        area: &WebStorageArea,
        key: &[u16],
    ) -> Result<Option<Vec<u16>>, StorageError> {
        web_storage_get(self.read(), area, key)
    }

    /// Ordered `(key, value)` pairs in `area`.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when a stored record cannot be decoded.
    pub fn web_storage_items(
        &self,
        area: &WebStorageArea,
    ) -> Result<Vec<WebStorageItem>, StorageError> {
        web_storage_items(self.read(), area)
    }

    /// Exact encoded bytes currently attributed to `area` in the store.
    ///
    /// This is a conservative per-storage-bottle usage measurement: every key
    /// and value record is counted at its encoded length, including ordering
    /// metadata. It deliberately counts implementation overhead so embedders
    /// cannot exceed the storage process's real memory use merely by creating
    /// many small entries.
    ///
    /// # Errors
    /// Returns [`StorageError::TooLarge`] when encoded usage overflows `u64`.
    pub fn web_storage_usage(&self, area: &WebStorageArea) -> Result<u64, StorageError> {
        web_storage_usage(self.read(), area)
    }

    /// Sets one exact UTF-16 key/value pair (`Storage.setItem`).
    ///
    /// Equal existing values return [`WebStorageSet::Unchanged`] without a
    /// write or reorder. A changed existing key keeps its position. A new key
    /// receives the area's next append ordinal. Quota failure leaves the whole
    /// overlay unchanged through [`StorageTx::mutate`].
    ///
    /// # Errors
    /// Returns read-only, quota, length, or corruption errors.
    pub fn web_storage_set(
        &mut self,
        area: &WebStorageArea,
        key: &[u16],
        value: &[u16],
    ) -> Result<WebStorageSet, StorageError> {
        self.web_storage_set_impl(area, key, value, None)
    }

    /// Sets one exact UTF-16 pair while enforcing an independent area quota.
    ///
    /// Spec: WHATWG HTML §12.2.1 (`setItem` throwing `QuotaExceededError`) and
    /// Storage Standard §3.2 (a storage bottle has its own quota). The total
    /// partition quota is still enforced transactionally underneath; this
    /// additional limit prevents unrelated storage keys in the same partition
    /// from consuming one bottle's quota.
    ///
    /// # Errors
    /// Returns read-only, quota, length, or corruption errors.
    pub fn web_storage_set_with_quota(
        &mut self,
        area: &WebStorageArea,
        key: &[u16],
        value: &[u16],
        area_quota: u64,
    ) -> Result<WebStorageSet, StorageError> {
        self.web_storage_set_impl(area, key, value, Some(area_quota))
    }

    fn web_storage_set_impl(
        &mut self,
        area: &WebStorageArea,
        key: &[u16],
        value: &[u16],
        area_quota: Option<u64>,
    ) -> Result<WebStorageSet, StorageError> {
        self.mutate(|tx| {
            let record_key = record_key(area, key);
            let existing_raw = tx.get(&record_key);
            let existing = existing_raw
                .as_deref()
                .map(decode_record_value)
                .transpose()?;
            if let Some((_, old_value)) = &existing
                && old_value == value
            {
                return Ok(WebStorageSet::Unchanged);
            }
            let encoded_value =
                encode_record_value(existing.as_ref().map_or(0, |(ordinal, _)| *ordinal), value);
            if let Some(quota) = area_quota {
                let used = web_storage_usage(tx, area)?;
                let projected = projected_usage_after_set(
                    tx,
                    area,
                    used,
                    &record_key,
                    existing_raw.as_deref(),
                    encoded_value.len(),
                )?;
                if projected > quota {
                    return Err(StorageError::QuotaExceeded {
                        used: projected,
                        quota,
                    });
                }
            }
            let (ordinal, result) = if let Some((ordinal, _)) = existing {
                (ordinal, WebStorageSet::Updated)
            } else {
                let ordinal = next_order(tx, area)?;
                write_next_order(
                    tx,
                    area,
                    ordinal.checked_add(1).ok_or(StorageError::TooLarge)?,
                )?;
                (ordinal, WebStorageSet::Added)
            };
            let encoded_value = encode_record_value(ordinal, value);
            tx.insert(&record_key, &encoded_value)?;
            Ok(result)
        })
    }

    /// Removes `key` (`Storage.removeItem`). Returns whether it existed.
    ///
    /// # Errors
    /// Returns read-only, quota, length, or corruption errors.
    pub fn web_storage_remove(
        &mut self,
        area: &WebStorageArea,
        key: &[u16],
    ) -> Result<bool, StorageError> {
        self.mutate(|tx| Ok(tx.remove(&record_key(area, key))?))
    }

    /// Removes every key in `area` (`Storage.clear`). Returns the number removed.
    ///
    /// The append ordinal is intentionally retained. A later insertion cannot
    /// resurrect stale ordering state from keys removed before or by `clear`.
    ///
    /// # Errors
    /// Returns read-only, quota, length, or corruption errors.
    pub fn web_storage_clear(&mut self, area: &WebStorageArea) -> Result<usize, StorageError> {
        self.mutate(|tx| {
            let entries = raw_entries(tx, area);
            let mut removed = 0usize;
            for (key, _) in entries {
                if tx.remove(&key)? {
                    removed = removed.checked_add(1).ok_or(StorageError::TooLarge)?;
                }
            }
            Ok(removed)
        })
    }

    /// Replaces `target` with a copy of `source`, preserving key order.
    ///
    /// Spec: WHATWG HTML §12.2.2 (`sessionStorage` copying when a new top-level
    /// browsing context is created). The primitive is also useful for isolated
    /// speculative session overlays. Copying an area onto itself is a no-op.
    ///
    /// # Errors
    /// Returns read-only, quota, length, or corruption errors.
    pub fn web_storage_copy_area(
        &mut self,
        source: &WebStorageArea,
        target: &WebStorageArea,
    ) -> Result<usize, StorageError> {
        if source == target {
            return Ok(0);
        }
        self.mutate(|tx| {
            let source_entries = raw_entries(tx, source);
            let source_order = tx.get(&meta_key(source));
            for (key, _) in raw_entries(tx, target) {
                tx.remove(&key)?;
            }
            let mut copied = 0usize;
            for (record, value) in source_entries {
                tx.insert(&retarget_record_key(target, &record)?, &value)?;
                copied = copied.checked_add(1).ok_or(StorageError::TooLarge)?;
            }
            if let Some(order) = source_order {
                tx.insert(&meta_key(target), &order)?;
            } else {
                tx.remove(&meta_key(target))?;
            }
            Ok(copied)
        })
    }
}

impl StorageSnapshot {
    /// Number of key/value pairs in this committed revision.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when a stored record cannot be decoded.
    pub fn web_storage_length(&self, area: &WebStorageArea) -> Result<usize, StorageError> {
        web_storage_length(self.read(), area)
    }

    /// The key at `index` in this committed revision.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when a stored record cannot be decoded.
    pub fn web_storage_key(
        &self,
        area: &WebStorageArea,
        index: usize,
    ) -> Result<Option<Vec<u16>>, StorageError> {
        web_storage_key(self.read(), area, index)
    }

    /// Exact UTF-16 value for `key` in this committed revision.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when the record cannot be decoded.
    pub fn web_storage_get(
        &self,
        area: &WebStorageArea,
        key: &[u16],
    ) -> Result<Option<Vec<u16>>, StorageError> {
        web_storage_get(self.read(), area, key)
    }

    /// Ordered `(key, value)` pairs in this committed revision.
    ///
    /// # Errors
    /// Returns [`StorageError::Corrupt`] when a stored record cannot be decoded.
    pub fn web_storage_items(
        &self,
        area: &WebStorageArea,
    ) -> Result<Vec<WebStorageItem>, StorageError> {
        web_storage_items(self.read(), area)
    }

    /// Exact encoded bytes attributed to `area` in this committed revision.
    ///
    /// # Errors
    /// Returns [`StorageError::TooLarge`] when encoded usage overflows `u64`.
    pub fn web_storage_usage(&self, area: &WebStorageArea) -> Result<u64, StorageError> {
        web_storage_usage(self.read(), area)
    }
}

fn web_storage_length(read: &impl KvRead, area: &WebStorageArea) -> Result<usize, StorageError> {
    Ok(ordered_entries(read, area)?.len())
}

fn web_storage_key(
    read: &impl KvRead,
    area: &WebStorageArea,
    index: usize,
) -> Result<Option<Vec<u16>>, StorageError> {
    Ok(ordered_entries(read, area)?
        .get(index)
        .map(|entry| entry.key.clone()))
}

fn web_storage_get(
    read: &impl KvRead,
    area: &WebStorageArea,
    key: &[u16],
) -> Result<Option<Vec<u16>>, StorageError> {
    read.load(&record_key(area, key))
        .map(|bytes| decode_record_value(&bytes).map(|(_, value)| value))
        .transpose()
}

fn web_storage_items(
    read: &impl KvRead,
    area: &WebStorageArea,
) -> Result<Vec<WebStorageItem>, StorageError> {
    Ok(ordered_entries(read, area)?
        .into_iter()
        .map(|entry| WebStorageItem {
            key: entry.key,
            value: entry.value,
        })
        .collect())
}

fn web_storage_usage(read: &impl KvRead, area: &WebStorageArea) -> Result<u64, StorageError> {
    let mut used = 0_u64;
    for (key, value) in raw_entries(read, area) {
        used = add_encoded_len(used, key.len())?;
        used = add_encoded_len(used, value.len())?;
    }
    let meta = meta_key(area);
    if let Some(bytes) = read.load(&meta) {
        used = add_encoded_len(used, meta.len())?;
        used = add_encoded_len(used, bytes.len())?;
    }
    Ok(used)
}

fn projected_usage_after_set(
    tx: &Transaction,
    area: &WebStorageArea,
    used: u64,
    record_key: &[u8],
    existing_value: Option<&[u8]>,
    new_value_len: usize,
) -> Result<u64, StorageError> {
    let record_key_len = u64::try_from(record_key.len()).map_err(|_| StorageError::TooLarge)?;
    let new_value_len = u64::try_from(new_value_len).map_err(|_| StorageError::TooLarge)?;
    let mut projected = used;
    if let Some(existing_value) = existing_value {
        let old_value_len =
            u64::try_from(existing_value.len()).map_err(|_| StorageError::TooLarge)?;
        let old_contribution = record_key_len
            .checked_add(old_value_len)
            .ok_or(StorageError::TooLarge)?;
        projected = projected
            .checked_sub(old_contribution)
            .ok_or(StorageError::Corrupt)?;
    } else {
        let meta = meta_key(area);
        let meta_key_len = u64::try_from(meta.len()).map_err(|_| StorageError::TooLarge)?;
        if let Some(existing_meta) = tx.get(&meta) {
            let meta_len =
                u64::try_from(existing_meta.len()).map_err(|_| StorageError::TooLarge)?;
            let old_contribution = meta_key_len
                .checked_add(meta_len)
                .ok_or(StorageError::TooLarge)?;
            projected = projected
                .checked_sub(old_contribution)
                .ok_or(StorageError::Corrupt)?;
        }
        projected = projected
            .checked_add(meta_key_len)
            .and_then(|total| total.checked_add(8))
            .ok_or(StorageError::TooLarge)?;
    }
    projected
        .checked_add(record_key_len)
        .and_then(|total| total.checked_add(new_value_len))
        .ok_or(StorageError::TooLarge)
}

fn add_encoded_len(total: u64, len: usize) -> Result<u64, StorageError> {
    let len = u64::try_from(len).map_err(|_| StorageError::TooLarge)?;
    total.checked_add(len).ok_or(StorageError::TooLarge)
}

struct Entry {
    key: Vec<u16>,
    value: Vec<u16>,
    order: u64,
}

fn ordered_entries(read: &impl KvRead, area: &WebStorageArea) -> Result<Vec<Entry>, StorageError> {
    let mut entries = Vec::new();
    for (record, bytes) in raw_entries(read, area) {
        let Some(key) = decode_area_record_key(area, &record) else {
            return Err(StorageError::Corrupt);
        };
        let (order, value) = decode_record_value(&bytes)?;
        entries.push(Entry { key, value, order });
    }
    entries.sort_by_key(|entry| entry.order);
    Ok(entries)
}

fn raw_entries(read: &impl KvRead, area: &WebStorageArea) -> Vec<(Vec<u8>, Vec<u8>)> {
    read.prefix(&area_prefix(area))
}

fn next_order(tx: &Transaction, area: &WebStorageArea) -> Result<u64, StorageError> {
    match tx.get(&meta_key(area)) {
        Some(bytes) => decode_order(&bytes),
        None => Ok(1),
    }
}

fn write_next_order(
    tx: &mut Transaction,
    area: &WebStorageArea,
    order: u64,
) -> Result<(), StorageError> {
    tx.insert(&meta_key(area), &order.to_be_bytes())?;
    Ok(())
}

fn decode_order(bytes: &[u8]) -> Result<u64, StorageError> {
    let bytes: [u8; 8] = bytes.try_into().map_err(|_| StorageError::Corrupt)?;
    Ok(u64::from_be_bytes(bytes))
}

fn area_prefix(area: &WebStorageArea) -> Vec<u8> {
    key_with(TAG_WEB_STORAGE, &[&[area.kind.byte()], area.id.as_slice()])
}

fn meta_key(area: &WebStorageArea) -> Vec<u8> {
    key_with(
        TAG_WEB_STORAGE_META,
        &[&[area.kind.byte()], area.id.as_slice()],
    )
}

fn record_key(area: &WebStorageArea, key: &[u16]) -> Vec<u8> {
    key_with(
        TAG_WEB_STORAGE,
        &[
            &[area.kind.byte()],
            area.id.as_slice(),
            encode_units(key).as_slice(),
        ],
    )
}

fn retarget_record_key(
    target: &WebStorageArea,
    source_record: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let parts = rest_parts(source_record, TAG_WEB_STORAGE).ok_or(StorageError::Corrupt)?;
    if parts.len() != 3 {
        return Err(StorageError::Corrupt);
    }
    Ok(key_with(
        TAG_WEB_STORAGE,
        &[
            &[target.kind.byte()],
            target.id.as_slice(),
            parts[2].as_slice(),
        ],
    ))
}

fn decode_area_record_key(area: &WebStorageArea, record: &[u8]) -> Option<Vec<u16>> {
    let parts = rest_parts(record, TAG_WEB_STORAGE)?;
    if parts.len() != 3 || parts[0] != [area.kind.byte()] || parts[1] != area.id {
        return None;
    }
    decode_units(&parts[2])
}

fn encode_record_value(order: u64, value: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8usize.saturating_add(value.len().saturating_mul(2)));
    out.extend_from_slice(&order.to_be_bytes());
    out.extend_from_slice(&encode_units(value));
    out
}

fn decode_record_value(bytes: &[u8]) -> Result<(u64, Vec<u16>), StorageError> {
    let (order, value) = bytes.split_at_checked(8).ok_or(StorageError::Corrupt)?;
    let order = decode_order(order)?;
    let value = decode_units(value).ok_or(StorageError::Corrupt)?;
    Ok((order, value))
}

fn encode_units(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.len().saturating_mul(2));
    for unit in units {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn decode_units(bytes: &[u8]) -> Option<Vec<u16>> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    Some(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;

    use super::*;
    use crate::{Partition, TxMode};

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn area() -> Result<WebStorageArea, StorageError> {
        WebStorageArea::local(b"https%3A%2F%2Fexample.test")
    }

    fn commit(partition: &mut Partition, tx: StorageTx) -> Result<(), StorageError> {
        partition.commit(tx).map(|_| ())
    }

    #[test]
    fn storage_items_round_trip_in_spec_order() -> Result<(), StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(1), 1_000_000);
        let area = area()?;
        let mut tx = partition.begin(TxMode::ReadWrite);
        assert_eq!(
            tx.web_storage_set(&area, &units("b"), &units("one"))?,
            WebStorageSet::Added
        );
        assert_eq!(
            tx.web_storage_set(&area, &units("a"), &units("two"))?,
            WebStorageSet::Added
        );
        assert_eq!(
            tx.web_storage_set(&area, &units("c"), &units("three"))?,
            WebStorageSet::Added
        );
        assert_eq!(tx.web_storage_length(&area)?, 3);
        assert_eq!(tx.web_storage_key(&area, 0)?, Some(units("b")));
        assert_eq!(tx.web_storage_key(&area, 1)?, Some(units("a")));
        assert_eq!(tx.web_storage_key(&area, 2)?, Some(units("c")));
        assert_eq!(tx.web_storage_key(&area, 3)?, None);

        assert_eq!(
            tx.web_storage_set(&area, &units("a"), &units("changed"))?,
            WebStorageSet::Updated
        );
        assert_eq!(tx.web_storage_key(&area, 0)?, Some(units("b")));
        assert_eq!(tx.web_storage_key(&area, 1)?, Some(units("a")));
        assert_eq!(
            tx.web_storage_set(&area, &units("a"), &units("changed"))?,
            WebStorageSet::Unchanged
        );
        assert!(tx.web_storage_remove(&area, &units("b"))?);
        assert!(!tx.web_storage_remove(&area, &units("missing"))?);
        assert_eq!(
            tx.web_storage_set(&area, &units("b"), &units("new"))?,
            WebStorageSet::Added
        );
        assert_eq!(tx.web_storage_key(&area, 2)?, Some(units("b")));
        assert_eq!(
            tx.web_storage_get(&area, &units("a"))?,
            Some(units("changed"))
        );
        commit(&mut partition, tx)?;

        let snapshot = partition.snapshot();
        assert_eq!(snapshot.web_storage_length(&area)?, 3);
        assert_eq!(
            snapshot.web_storage_get(&area, &units("b"))?,
            Some(units("new"))
        );
        Ok(())
    }

    #[test]
    fn empty_keys_unicode_and_lone_surrogates_are_exact() -> Result<(), StorageError> {
        let partition = Partition::new(StoragePartitionId::new(1), 1_000_000);
        let area = area()?;
        let mut tx = partition.begin(TxMode::ReadWrite);
        let empty: [u16; 0] = [];
        let astral = units("😀");
        let lone = [0xD800_u16];
        assert_eq!(
            tx.web_storage_set(&area, &empty, &lone)?,
            WebStorageSet::Added
        );
        assert_eq!(
            tx.web_storage_set(&area, &astral, &units("star"))?,
            WebStorageSet::Added
        );
        assert_eq!(tx.web_storage_get(&area, &empty)?, Some(lone.to_vec()));
        assert_eq!(tx.web_storage_key(&area, 0)?, Some(empty.to_vec()));
        assert_eq!(
            tx.web_storage_items(&area)?[1],
            WebStorageItem {
                key: astral,
                value: units("star"),
            }
        );
        Ok(())
    }

    #[test]
    fn local_and_session_areas_are_isolated_and_copy_preserves_order() -> Result<(), StorageError> {
        let partition = Partition::new(StoragePartitionId::new(1), 1_000_000);
        let local = area()?;
        let session = WebStorageArea::session(b"session-one")?;
        let copied = WebStorageArea::session(b"session-two")?;
        let mut tx = partition.begin(TxMode::ReadWrite);
        tx.web_storage_set(&session, &units("first"), &units("1"))?;
        tx.web_storage_set(&session, &units("second"), &units("2"))?;
        assert_eq!(tx.web_storage_length(&local)?, 0);
        assert_eq!(tx.web_storage_copy_area(&session, &copied)?, 2);
        tx.web_storage_remove(&copied, &units("first"))?;
        assert_eq!(
            tx.web_storage_get(&session, &units("first"))?,
            Some(units("1"))
        );
        assert_eq!(tx.web_storage_key(&copied, 0)?, Some(units("second")));
        assert_eq!(tx.web_storage_clear(&copied)?, 1);
        assert_eq!(tx.web_storage_length(&copied)?, 0);
        assert_eq!(tx.web_storage_length(&session)?, 2);
        Ok(())
    }

    #[test]
    fn quota_failure_leaves_previous_web_storage_value() -> Result<(), StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(1), 390);
        let area = area()?;
        let mut tx = partition.begin(TxMode::ReadWrite);
        tx.web_storage_set(&area, &units("key"), &units("small"))?;
        commit(&mut partition, tx)?;
        let before = partition.used();
        let mut tx = partition.begin(TxMode::ReadWrite);
        assert!(matches!(
            tx.web_storage_set(&area, &units("key"), &[0_u16; 1024]),
            Err(StorageError::QuotaExceeded { .. })
        ));
        assert_eq!(
            tx.web_storage_get(&area, &units("key"))?,
            Some(units("small"))
        );
        commit(&mut partition, tx)?;
        assert_eq!(partition.used(), before);
        assert!(matches!(
            WebStorageArea::local(Vec::new()),
            Err(StorageError::InvalidStorageArea)
        ));
        Ok(())
    }

    #[test]
    fn per_area_quota_is_independent_atomic_and_exactly_measured() -> Result<(), StorageError> {
        let mut partition = Partition::new(StoragePartitionId::new(1), 1_000_000);
        let area = area()?;
        let other = WebStorageArea::local(b"https%3A%2F%2Fother.test")?;
        let mut tx = partition.begin(TxMode::ReadWrite);
        tx.web_storage_set_with_quota(&area, &units("key"), &[], u64::MAX)?;
        let initial_usage = tx.web_storage_usage(&area)?;
        assert!(initial_usage > 0);
        commit(&mut partition, tx)?;
        assert_eq!(
            partition.snapshot().web_storage_usage(&area)?,
            initial_usage
        );

        let mut tx = partition.begin(TxMode::ReadWrite);
        assert_eq!(
            tx.web_storage_set_with_quota(&area, &units("key"), &[], initial_usage)?,
            WebStorageSet::Unchanged
        );
        assert!(matches!(
            tx.web_storage_set_with_quota(
                &area,
                &units("key"),
                &[0x20],
                initial_usage.saturating_add(1),
            ),
            Err(StorageError::QuotaExceeded { .. })
        ));
        assert_eq!(tx.web_storage_get(&area, &units("key"))?, Some(Vec::new()));
        assert_eq!(tx.web_storage_usage(&area)?, initial_usage);

        // The same encoded write fits in an independent bottle even when the
        // first bottle is exactly at its calibrated boundary.
        assert_eq!(
            tx.web_storage_set_with_quota(&other, &units("key"), &[0x20], initial_usage)?,
            WebStorageSet::Added
        );
        Ok(())
    }
}
