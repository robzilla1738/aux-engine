//! Ephemeral copy-on-write fork of an [`ae_storage_kv::Store`].

use ae_storage_kv::{KvError, Snapshot, Store, Transaction};

/// Store an agent session can branch without publishing speculative writes.
#[derive(Debug, Default)]
pub struct AgentStore {
    inner: Store,
}

/// Parent transaction plus the fork inserts write to.
///
/// The fork shares the parent's nodes until the first insert. Inserts do not
/// change the parent, a snapshot taken earlier, or the store.
#[derive(Debug)]
pub struct EphemeralFork {
    parent: Transaction,
    fork: Transaction,
}

impl AgentStore {
    /// Empty store at revision 0.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Store::new(),
        }
    }

    /// Committed revision.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.inner.revision()
    }

    /// Read-only view of the committed revision. An open fork does not change it.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.inner.snapshot()
    }

    /// Opens a parent transaction and forks it.
    ///
    /// Uses `Snapshot::transaction` and `Transaction::fork`. The store is not
    /// modified.
    #[must_use]
    pub fn fork_ephemeral(&self) -> EphemeralFork {
        let parent = self.inner.snapshot().transaction();
        let fork = parent.fork();
        EphemeralFork { parent, fork }
    }

    /// Publishes the fork.
    ///
    /// The store stays unchanged until this call. The committed transaction is
    /// the fork, which has the parent transaction's base revision. The parent
    /// itself is not committed: it does not contain fork inserts.
    ///
    /// # Errors
    /// Returns `KvError::Conflict` when the fork is stale, `KvError::Corrupt`
    /// when the fork and parent disagree on the base revision, or
    /// `KvError::LengthOverflow` when the next revision does not fit in `u64`.
    pub fn commit(&mut self, branch: EphemeralFork) -> Result<u64, KvError> {
        if branch.parent.base_revision() != branch.fork.base_revision() {
            return Err(KvError::Corrupt);
        }
        self.inner.commit(branch.fork)
    }
}

impl EphemeralFork {
    /// Inserts or replaces `key` on the fork only.
    ///
    /// # Errors
    /// Returns `KvError::LengthOverflow` or `KvError::Corrupt` from the store.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        self.fork.insert(key, value)
    }

    /// Value visible on the fork, including uncommitted inserts.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.fork.get(key)
    }

    /// Value visible to the parent transaction. Fork inserts are absent.
    #[must_use]
    pub fn parent_get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.parent.get(key)
    }
}

#[cfg(test)]
mod tests {
    use super::AgentStore;

    #[test]
    fn fork_inserts_stay_off_the_prior_snapshot_until_commit() -> Result<(), String> {
        let mut store = AgentStore::new();
        let mut seed = store.fork_ephemeral();
        seed.insert(b"name", b"Save")
            .map_err(|error| error.to_string())?;
        assert_eq!(store.snapshot().get(b"name"), None);
        store.commit(seed).map_err(|error| error.to_string())?;
        assert_eq!(store.revision(), 1);

        let before = store.snapshot();
        let mut branch = store.fork_ephemeral();
        branch
            .insert(b"name", b"Save as")
            .map_err(|error| error.to_string())?;
        branch
            .insert(b"extra", b"1")
            .map_err(|error| error.to_string())?;

        assert_eq!(before.get(b"name").as_deref(), Some(b"Save".as_slice()));
        assert_eq!(before.get(b"extra"), None);
        assert_eq!(
            store.snapshot().get(b"name").as_deref(),
            Some(b"Save".as_slice())
        );
        assert_eq!(store.snapshot().get(b"extra"), None);
        assert_eq!(store.revision(), 1);
        assert_eq!(
            branch.parent_get(b"name").as_deref(),
            Some(b"Save".as_slice())
        );
        assert_eq!(branch.parent_get(b"extra"), None);
        assert_eq!(branch.get(b"name").as_deref(), Some(b"Save as".as_slice()));
        assert_eq!(branch.get(b"extra").as_deref(), Some(b"1".as_slice()));

        let mut other = store.fork_ephemeral();
        other
            .insert(b"other", b"x")
            .map_err(|error| error.to_string())?;
        assert_eq!(branch.get(b"other"), None);
        assert_eq!(store.snapshot().get(b"other"), None);
        drop(other);
        assert_eq!(store.snapshot().get(b"other"), None);

        store.commit(branch).map_err(|error| error.to_string())?;
        assert_eq!(store.revision(), 2);
        assert_eq!(
            store.snapshot().get(b"name").as_deref(),
            Some(b"Save as".as_slice())
        );
        assert_eq!(
            store.snapshot().get(b"extra").as_deref(),
            Some(b"1".as_slice())
        );
        assert_eq!(store.snapshot().get(b"other"), None);
        assert_eq!(before.get(b"name").as_deref(), Some(b"Save".as_slice()));
        assert_eq!(before.get(b"extra"), None);
        Ok(())
    }
}
