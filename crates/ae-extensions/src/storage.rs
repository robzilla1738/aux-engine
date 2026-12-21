//! `chrome.storage` areas and quotas.
//!
//! Spec: Chrome Extensions `chrome.storage` API
//! (<https://developer.chrome.com/docs/extensions/reference/api/storage>).
//! `storage.local` allows 10 MB unless `unlimitedStorage` is granted,
//! `storage.sync` allows 102,400 bytes total, 8,192 bytes per item, and 512
//! items, and `storage.session` is an in-memory area capped at 10 MB. Values
//! here are opaque serialized strings; the caller owns JSON encoding.

use std::collections::BTreeMap;

use crate::host::ExtensionId;

/// `chrome.storage` area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StorageArea {
    /// `chrome.storage.local`.
    Local,
    /// `chrome.storage.sync`.
    Sync,
    /// `chrome.storage.session`.
    Session,
}

impl StorageArea {
    /// Total byte quota for the area.
    #[must_use]
    pub const fn quota_bytes(self) -> usize {
        match self {
            Self::Local | Self::Session => 10 * 1024 * 1024,
            Self::Sync => 102_400,
        }
    }

    /// Per-item byte quota, when the area enforces one.
    #[must_use]
    pub const fn per_item_quota_bytes(self) -> Option<usize> {
        match self {
            Self::Sync => Some(8_192),
            Self::Local | Self::Session => None,
        }
    }

    /// Maximum item count, when the area enforces one.
    #[must_use]
    pub const fn max_items(self) -> Option<usize> {
        match self {
            Self::Sync => Some(512),
            Self::Local | Self::Session => None,
        }
    }
}

/// A storage write was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    /// The area's total byte quota would be exceeded.
    QuotaBytesExceeded {
        /// Area written to.
        area: StorageArea,
        /// Resulting byte count.
        attempted: usize,
        /// Area limit.
        limit: usize,
    },
    /// One sync item exceeds the per-item quota.
    ItemQuotaExceeded {
        /// Item key.
        key: String,
        /// Serialized key + value byte count.
        attempted: usize,
        /// Per-item limit.
        limit: usize,
    },
    /// The sync area item count would exceed its limit.
    ItemCountExceeded {
        /// Resulting item count.
        attempted: usize,
        /// Area limit.
        limit: usize,
    },
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::QuotaBytesExceeded {
                area,
                attempted,
                limit,
            } => write!(
                formatter,
                "chrome.storage.{area:?} quota exceeded: {attempted} > {limit} bytes"
            ),
            Self::ItemQuotaExceeded {
                key,
                attempted,
                limit,
            } => write!(
                formatter,
                "chrome.storage.sync item '{key}' exceeds {limit} bytes ({attempted})"
            ),
            Self::ItemCountExceeded { attempted, limit } => write!(
                formatter,
                "chrome.storage.sync item count exceeds {limit} ({attempted})"
            ),
        }
    }
}

impl std::error::Error for StorageError {}

/// Per-extension in-memory `chrome.storage` state.
#[derive(Debug, Default)]
pub struct ExtensionStorage {
    areas: BTreeMap<(ExtensionId, StorageArea), BTreeMap<String, String>>,
}

impl ExtensionStorage {
    /// Empty storage.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads `key` from `area` for `extension`.
    #[must_use]
    pub fn get(&self, extension: &ExtensionId, area: StorageArea, key: &str) -> Option<&str> {
        self.areas
            .get(&(extension.clone(), area))?
            .get(key)
            .map(String::as_str)
    }

    /// Writes `value` at `key`, validating every quota before mutating.
    ///
    /// # Errors
    /// Returns [`StorageError`] when sync item, item-count, or total-byte quota
    /// would be exceeded. A failed write changes nothing.
    pub fn set(
        &mut self,
        extension: &ExtensionId,
        area: StorageArea,
        key: &str,
        value: &str,
    ) -> Result<(), StorageError> {
        let entry = self.areas.entry((extension.clone(), area)).or_default();
        let item_bytes = key.len().saturating_add(value.len());
        if let Some(limit) = area.per_item_quota_bytes()
            && item_bytes > limit
        {
            return Err(StorageError::ItemQuotaExceeded {
                key: key.to_owned(),
                attempted: item_bytes,
                limit,
            });
        }
        let is_new = !entry.contains_key(key);
        if let Some(limit) = area.max_items()
            && is_new
            && entry.len().saturating_add(1) > limit
        {
            return Err(StorageError::ItemCountExceeded {
                attempted: entry.len().saturating_add(1),
                limit,
            });
        }
        let replaced = entry.get(key).map_or(0, |old| key.len() + old.len());
        let current = area_usage(entry);
        let attempted = current.saturating_sub(replaced).saturating_add(item_bytes);
        let limit = area.quota_bytes();
        if attempted > limit {
            return Err(StorageError::QuotaBytesExceeded {
                area,
                attempted,
                limit,
            });
        }
        entry.insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    /// Removes `key`, returning whether it existed.
    pub fn remove(&mut self, extension: &ExtensionId, area: StorageArea, key: &str) -> bool {
        self.areas
            .get_mut(&(extension.clone(), area))
            .is_some_and(|entry| entry.remove(key).is_some())
    }

    /// Clears one area for `extension`, returning the number of removed items.
    pub fn clear(&mut self, extension: &ExtensionId, area: StorageArea) -> usize {
        self.areas
            .remove(&(extension.clone(), area))
            .map_or(0, |entry| entry.len())
    }

    /// Sorted keys in `area`.
    #[must_use]
    pub fn keys(&self, extension: &ExtensionId, area: StorageArea) -> Vec<String> {
        self.areas
            .get(&(extension.clone(), area))
            .map(|entry| entry.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Serialized byte usage of `area`.
    #[must_use]
    pub fn usage_bytes(&self, extension: &ExtensionId, area: StorageArea) -> usize {
        self.areas
            .get(&(extension.clone(), area))
            .map_or(0, area_usage)
    }
}

fn area_usage(entry: &BTreeMap<String, String>) -> usize {
    entry
        .iter()
        .map(|(key, value)| key.len().saturating_add(value.len()))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::{ExtensionStorage, StorageArea, StorageError};
    use crate::ExtensionId;

    #[test]
    fn storage_areas_are_isolated_per_extension_and_failed_writes_change_nothing()
    -> Result<(), String> {
        let first = ExtensionId::new("ext_one").map_err(|e| e.to_string())?;
        let second = ExtensionId::new("ext_two").map_err(|e| e.to_string())?;
        let mut storage = ExtensionStorage::new();
        storage
            .set(&first, StorageArea::Local, "k", "v")
            .map_err(|e| e.to_string())?;
        storage
            .set(&first, StorageArea::Session, "k", "session")
            .map_err(|e| e.to_string())?;
        assert_eq!(storage.get(&first, StorageArea::Local, "k"), Some("v"));
        assert_eq!(
            storage.get(&first, StorageArea::Session, "k"),
            Some("session")
        );
        assert_eq!(storage.get(&second, StorageArea::Local, "k"), None);

        let too_big = "x".repeat(8_193);
        let error = storage
            .set(&first, StorageArea::Sync, "big", &too_big)
            .err()
            .ok_or("expected item quota error")?;
        assert!(matches!(error, StorageError::ItemQuotaExceeded { .. }));
        assert_eq!(storage.get(&first, StorageArea::Sync, "big"), None);

        // Sync total quota is enforced atomically across many items.
        let chunk = "y".repeat(4_000);
        for index in 0..25 {
            storage
                .set(&first, StorageArea::Sync, &format!("k{index}"), &chunk)
                .map_err(|e| e.to_string())?;
        }
        assert_eq!(
            storage.usage_bytes(&first, StorageArea::Sync),
            10 * 4_002 + 15 * 4_003
        );
        let before = storage.keys(&first, StorageArea::Sync);
        let error = storage
            .set(&first, StorageArea::Sync, "overflow", &chunk)
            .err()
            .ok_or("expected total quota error")?;
        assert!(matches!(error, StorageError::QuotaBytesExceeded { .. }));
        assert_eq!(storage.keys(&first, StorageArea::Sync), before);
        assert_eq!(storage.get(&first, StorageArea::Sync, "overflow"), None);

        assert!(storage.remove(&first, StorageArea::Local, "k"));
        assert!(!storage.remove(&first, StorageArea::Local, "k"));
        assert_eq!(storage.clear(&first, StorageArea::Sync), 25);

        // Sync item count cap (512) is enforced independently of byte quota.
        for index in 0..512 {
            storage
                .set(&first, StorageArea::Sync, &format!("s{index}"), "v")
                .map_err(|e| e.to_string())?;
        }
        let error = storage
            .set(&first, StorageArea::Sync, "s512", "v")
            .err()
            .ok_or("expected item count error")?;
        assert!(matches!(error, StorageError::ItemCountExceeded { .. }));
        assert_eq!(storage.keys(&first, StorageArea::Sync).len(), 512);
        Ok(())
    }
}
