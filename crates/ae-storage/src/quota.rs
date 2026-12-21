//! Origin quota accounting and deterministic storage eviction.
//!
//! Spec: Storage Standard §4 (storage buckets, `navigator.storage.estimate()`
//! usage and quota) and §5 (best-effort storage is evicted in
//! least-recently-used order when the origin exceeds available quota; persisted
//! origins are exempt from automatic eviction). This manager uses a logical
//! clock, not wall time, so eviction order is repeatable in tests and replays.

use std::collections::BTreeMap;

use ae_base::StoragePartitionId;

use crate::error::StorageError;
use crate::{Partition, StorageTx};

/// Result of [`StorageManager::estimate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageEstimate {
    /// Bytes currently held by the origin.
    pub usage: u64,
    /// Total partition bytes the manager may hand out.
    pub quota: u64,
}

#[derive(Debug)]
struct OriginEntry {
    partition: Partition,
    last_used: u64,
    persisted: bool,
}

/// Quota manager for several origins sharing one storage budget.
#[derive(Debug)]
pub struct StorageManager {
    quota: u64,
    clock: u64,
    origins: BTreeMap<String, OriginEntry>,
}

impl StorageManager {
    /// Manager with `quota` total encoded bytes across every origin.
    #[must_use]
    pub const fn new(quota: u64) -> Self {
        Self {
            quota,
            clock: 0,
            origins: BTreeMap::new(),
        }
    }

    /// Total encoded bytes across all origins.
    #[must_use]
    pub fn total_usage(&self) -> u64 {
        self.origins.values().fold(0u64, |sum, entry| {
            sum.saturating_add(entry.partition.used())
        })
    }

    /// Total quota.
    #[must_use]
    pub const fn quota(&self) -> u64 {
        self.quota
    }

    /// Registers an origin with its own partition cap.
    ///
    /// # Errors
    /// Returns [`StorageError::InvalidName`] for an empty origin or
    /// [`StorageError::AlreadyExists`] when the origin is already registered.
    pub fn create_origin(
        &mut self,
        origin: &str,
        id: StoragePartitionId,
        per_origin_quota: u64,
    ) -> Result<(), StorageError> {
        if origin.is_empty() || origin.as_bytes().contains(&0) {
            return Err(StorageError::InvalidName);
        }
        if self.origins.contains_key(origin) {
            return Err(StorageError::AlreadyExists);
        }
        self.clock = self.clock.saturating_add(1);
        self.origins.insert(
            origin.to_owned(),
            OriginEntry {
                partition: Partition::new(id, per_origin_quota),
                last_used: self.clock,
                persisted: false,
            },
        );
        Ok(())
    }

    /// Marks an origin used and returns a read-only partition view.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] when `origin` is unregistered.
    pub fn partition(&mut self, origin: &str) -> Result<&Partition, StorageError> {
        let clock = self.next_clock();
        let entry = self
            .origins
            .get_mut(origin)
            .ok_or(StorageError::UnknownOrigin)?;
        entry.last_used = clock;
        Ok(&entry.partition)
    }

    /// Marks an origin used and returns a mutable partition view.
    ///
    /// Callers that mutate through the partition directly are responsible for
    /// their own quota; [`Self::commit`] enforces the shared budget.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] when `origin` is unregistered.
    pub fn partition_mut(&mut self, origin: &str) -> Result<&mut Partition, StorageError> {
        let clock = self.next_clock();
        let entry = self
            .origins
            .get_mut(origin)
            .ok_or(StorageError::UnknownOrigin)?;
        entry.last_used = clock;
        Ok(&mut entry.partition)
    }

    /// Commits `transaction` for `origin`, evicting best-effort origins first
    /// when the shared quota would be exceeded.
    ///
    /// Eviction clears the least-recently-used non-persisted origins other
    /// than `origin`. When the projection still exceeds the shared quota, no
    /// origin is evicted and the transaction is dropped unchanged.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] or
    /// [`StorageError::QuotaExceeded`]; commit, quota, and conflict errors from
    /// the partition are also returned.
    pub fn commit(&mut self, origin: &str, transaction: StorageTx) -> Result<u64, StorageError> {
        let clock = self.next_clock();
        let Some(target) = self.origins.get(origin) else {
            return Err(StorageError::UnknownOrigin);
        };
        let current_target_revision = target.partition.revision();
        if transaction.is_dirty() {
            if transaction.base_revision() != current_target_revision {
                return Err(StorageError::Conflict {
                    base: transaction.base_revision(),
                    current: current_target_revision,
                });
            }
            if current_target_revision == u64::MAX {
                return Err(StorageError::TooLarge);
            }
        }
        let current_target = target.partition.used();
        let other_usage = self.total_usage().saturating_sub(current_target);
        let projected_after_target = other_usage.saturating_add(transaction.used());
        if projected_after_target > self.quota {
            let shortfall = projected_after_target - self.quota;
            let mut reclaimable = Vec::new();
            for (name, entry) in &self.origins {
                if name == origin || entry.persisted {
                    continue;
                }
                reclaimable.push((entry.last_used, name.clone(), entry.partition.used()));
            }
            reclaimable.sort_by_key(|(last_used, name, _)| (*last_used, name.clone()));
            let mut freed = 0u64;
            for (_, name, _) in reclaimable {
                if freed >= shortfall {
                    break;
                }
                if let Some(entry) = self.origins.get_mut(&name) {
                    freed = freed.saturating_add(entry.partition.evict());
                }
            }
            if other_usage
                .saturating_sub(freed)
                .saturating_add(transaction.used())
                > self.quota
            {
                return Err(StorageError::QuotaExceeded {
                    used: projected_after_target.saturating_sub(freed),
                    quota: self.quota,
                });
            }
        }
        let entry = self
            .origins
            .get_mut(origin)
            .ok_or(StorageError::UnknownOrigin)?;
        entry.last_used = clock;
        let revision = entry.partition.commit(transaction)?;
        Ok(revision)
    }

    /// Usage and quota for one origin (`StorageManager.estimate()`).
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] when `origin` is unregistered.
    pub fn estimate(&self, origin: &str) -> Result<StorageEstimate, StorageError> {
        let entry = self
            .origins
            .get(origin)
            .ok_or(StorageError::UnknownOrigin)?;
        Ok(StorageEstimate {
            usage: entry.partition.used(),
            quota: self.quota,
        })
    }

    /// Marks `origin` as persisted, exempting it from automatic eviction
    /// (Storage Standard §5, `persist()`).
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] when `origin` is unregistered.
    pub fn persist(&mut self, origin: &str) -> Result<bool, StorageError> {
        let entry = self
            .origins
            .get_mut(origin)
            .ok_or(StorageError::UnknownOrigin)?;
        entry.persisted = true;
        Ok(true)
    }

    /// Whether automatic eviction skips `origin`.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] when `origin` is unregistered.
    pub fn is_persisted(&self, origin: &str) -> Result<bool, StorageError> {
        self.origins
            .get(origin)
            .map(|entry| entry.persisted)
            .ok_or(StorageError::UnknownOrigin)
    }

    /// Clears one origin explicitly, even when persisted. Returns bytes removed.
    ///
    /// # Errors
    /// Returns [`StorageError::UnknownOrigin`] when `origin` is unregistered.
    pub fn clear_origin(&mut self, origin: &str) -> Result<u64, StorageError> {
        let entry = self
            .origins
            .get_mut(origin)
            .ok_or(StorageError::UnknownOrigin)?;
        Ok(entry.partition.evict())
    }

    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1);
        self.clock
    }
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;

    use super::*;
    use crate::TxMode;

    fn write(
        manager: &mut StorageManager,
        origin: &str,
        key: &[u8],
        size: usize,
    ) -> Result<u64, StorageError> {
        let tx = {
            let partition = manager.partition_mut(origin)?;
            let mut tx = partition.begin(TxMode::ReadWrite);
            tx.create_database("db")?;
            tx.create_store("db", "rows", &[])?;
            tx.put_record("db", "rows", key, &vec![7; size], &[])?;
            tx
        };
        manager.commit(origin, tx)
    }

    #[test]
    fn shared_quota_evicts_least_recent_best_effort_origin_and_keeps_persisted()
    -> Result<(), StorageError> {
        let mut manager = StorageManager::new(8_192);
        manager.create_origin("https://a.test", StoragePartitionId::new(1), 100_000)?;
        manager.create_origin("https://b.test", StoragePartitionId::new(2), 100_000)?;
        manager.create_origin("https://c.test", StoragePartitionId::new(3), 100_000)?;
        manager.persist("https://c.test")?;
        assert!(manager.is_persisted("https://c.test")?);

        write(&mut manager, "https://a.test", b"k", 500)?;
        write(&mut manager, "https://b.test", b"k", 500)?;
        write(&mut manager, "https://c.test", b"k", 500)?;
        // Touch a.test so b.test becomes the least recently used.
        let _ = manager.partition("https://a.test")?;
        let before = manager.estimate("https://b.test")?;
        assert!(before.usage > 0);
        assert_eq!(manager.estimate("https://a.test")?.quota, 8_192);

        // A write that only fits after evicting best-effort b.test.
        let tx = {
            let partition = manager.partition_mut("https://a.test")?;
            let mut tx = partition.begin(TxMode::ReadWrite);
            tx.put_record("db", "rows", b"big", &vec![9; 6_800], &[])?;
            tx
        };
        let freed = manager.estimate("https://b.test")?.usage;
        let revision = manager.commit("https://a.test", tx)?;
        assert!(revision > 1);
        assert_eq!(manager.estimate("https://b.test")?.usage, 0);
        assert!(freed > 0);
        // Persisted c.test survived.
        assert!(manager.estimate("https://c.test")?.usage > 0);

        // A write that cannot fit even after all best-effort eviction is
        // rejected and leaves the target unchanged.
        let tx = {
            let partition = manager.partition_mut("https://a.test")?;
            let mut tx = partition.begin(TxMode::ReadWrite);
            tx.put_record("db", "rows", b"huge", &vec![1; 20_000], &[])?;
            tx
        };
        assert!(matches!(
            manager.commit("https://a.test", tx),
            Err(StorageError::QuotaExceeded { .. })
        ));
        assert!(manager.estimate("https://a.test")?.usage > 6_000);
        assert!(manager.estimate("https://c.test")?.usage > 0);
        assert_eq!(
            manager.estimate("missing"),
            Err(StorageError::UnknownOrigin)
        );
        Ok(())
    }

    #[test]
    fn clear_origin_removes_persisted_data_and_create_rejects_duplicates()
    -> Result<(), StorageError> {
        let mut manager = StorageManager::new(4_096);
        manager.create_origin("https://p.test", StoragePartitionId::new(9), 4_096)?;
        assert_eq!(
            manager.create_origin("https://p.test", StoragePartitionId::new(9), 4_096),
            Err(StorageError::AlreadyExists)
        );
        manager.persist("https://p.test")?;
        write(&mut manager, "https://p.test", b"k", 100)?;
        assert!(manager.total_usage() > 0);
        assert!(manager.clear_origin("https://p.test")? > 0);
        assert_eq!(manager.total_usage(), 0);
        assert_eq!(manager.estimate("https://p.test")?.usage, 0);
        Ok(())
    }

    #[test]
    fn stale_commit_conflicts_before_evicting_any_origin() -> Result<(), StorageError> {
        let mut manager = StorageManager::new(8_192);
        manager.create_origin("https://a.test", StoragePartitionId::new(1), 100_000)?;
        manager.create_origin("https://b.test", StoragePartitionId::new(2), 100_000)?;
        write(&mut manager, "https://a.test", b"k", 500)?;
        write(&mut manager, "https://b.test", b"k", 500)?;
        // A stale overlay large enough that committing it would evict b.test.
        let stale = {
            let partition = manager.partition_mut("https://a.test")?;
            let mut tx = partition.begin(TxMode::ReadWrite);
            tx.put_record("db", "rows", b"big", &vec![1; 6_900], &[])?;
            tx
        };
        // Another writer lands on the same origin, making `stale` conflict.
        let newer = {
            let partition = manager.partition_mut("https://a.test")?;
            let mut tx = partition.begin(TxMode::ReadWrite);
            tx.put_record("db", "rows", b"other", &[7; 100], &[])?;
            tx
        };
        manager.commit("https://a.test", newer)?;
        let b_before = manager.estimate("https://b.test")?.usage;
        assert!(matches!(
            manager.commit("https://a.test", stale),
            Err(StorageError::Conflict { .. })
        ));
        assert_eq!(manager.estimate("https://b.test")?.usage, b_before);
        Ok(())
    }
}
