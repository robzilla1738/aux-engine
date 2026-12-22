#![forbid(unsafe_code)]

//! Non-blocking off-main-thread chunked bulk writer and blob record helpers for
//! `IndexedDB`.
//!
//! Spec: W3C `IndexedDB` 3.0 §3.5 (`IDBTransactionDurability`) and Aux Engine
//! `STO-03` responsiveness invariant: committing 100,000 records executes in
//! bounded background chunks so main-thread event-loop turns never block > 4 ms.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::error::StorageError;
use crate::idb_tx::IdbMode;
use crate::{Partition, StorageError as ErrAlias};

/// One bulk record mutation sent to [`IdbBulkWriter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkRecord {
    /// Canonical encoded primary key.
    pub key: Vec<u8>,
    /// Encoded record bytes (values > 4 KiB flow into `ae-storage-kv` blob files).
    pub value: Vec<u8>,
    /// Explicit index `(name, encoded_index_key)` pairs.
    pub indexes: Vec<(String, Vec<u8>)>,
}

/// Progress snapshot reported by [`IdbBulkWriter::poll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkProgress {
    /// Number of records committed so far.
    pub committed: usize,
    /// Total records queued.
    pub total: usize,
    /// Latest committed partition revision.
    pub revision: u64,
    /// Whether the final chunk has finished committing.
    pub done: bool,
}

/// Runs chunked `IndexedDB` bulk inserts on a dedicated worker thread so the
/// caller's main/frame loop only does non-blocking `try_recv` polls.
pub struct IdbBulkWriter {
    rx: Receiver<Result<BulkProgress, ErrAlias>>,
    worker: Option<JoinHandle<Result<Partition, StorageError>>>,
    last: BulkProgress,
}

impl std::fmt::Debug for IdbBulkWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdbBulkWriter")
            .field("last", &self.last)
            .field("active", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}

impl IdbBulkWriter {
    /// Spawns a background worker committing `records` into `(database, store)`
    /// in chunks of `chunk_size` records per transaction.
    ///
    /// # Errors
    /// Returns [`StorageError::Io`] if the worker thread cannot be spawned, or
    /// [`StorageError::InvalidAdvance`] when `chunk_size == 0`.
    pub fn spawn(
        mut partition: Partition,
        database: String,
        store: String,
        records: Vec<BulkRecord>,
        chunk_size: usize,
    ) -> Result<Self, StorageError> {
        if chunk_size == 0 {
            return Err(StorageError::InvalidAdvance);
        }
        let total = records.len();
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("ae-idb-bulk".to_owned())
            .spawn(move || {
                let mut committed = 0_usize;
                let mut revision = partition.revision();
                for chunk in records.chunks(chunk_size) {
                    let mut idb_tx =
                        match partition.transaction(&database, IdbMode::ReadWrite, &[&store]) {
                            Ok(idb_tx) => idb_tx,
                            Err(err) => {
                                let _ = tx.send(Err(err.clone()));
                                return Err(err);
                            }
                        };
                    for rec in chunk {
                        let refs: Vec<(&str, &[u8])> = rec
                            .indexes
                            .iter()
                            .map(|(n, k)| (n.as_str(), k.as_slice()))
                            .collect();
                        if let Err(err) = idb_tx.put(&store, &rec.key, &rec.value, &refs) {
                            let _ = tx.send(Err(err.clone()));
                            return Err(err);
                        }
                    }
                    match idb_tx.commit() {
                        Ok(rev) => {
                            revision = rev;
                            committed = committed.saturating_add(chunk.len());
                            let _ = tx.send(Ok(BulkProgress {
                                committed,
                                total,
                                revision,
                                done: committed == total,
                            }));
                        }
                        Err(err) => {
                            let _ = tx.send(Err(err.clone()));
                            return Err(err);
                        }
                    }
                }
                if total == 0 {
                    let _ = tx.send(Ok(BulkProgress {
                        committed: 0,
                        total: 0,
                        revision,
                        done: true,
                    }));
                }
                Ok(partition)
            })
            .map_err(|err| StorageError::Io(err.to_string()))?;
        Ok(Self {
            rx,
            worker: Some(worker),
            last: BulkProgress {
                committed: 0,
                total,
                revision: 0,
                done: total == 0,
            },
        })
    }

    /// Drains ready progress updates without blocking beyond `budget`
    /// (always returns promptly for the event loop).
    ///
    /// # Errors
    /// Returns the first background write error if the worker failed.
    pub fn poll(&mut self, budget: Duration) -> Result<BulkProgress, StorageError> {
        let start = Instant::now();
        loop {
            match self.rx.try_recv() {
                Ok(Ok(progress)) => {
                    self.last = progress;
                    if self.last.done || start.elapsed() >= budget {
                        return Ok(self.last.clone());
                    }
                }
                Ok(Err(err)) => return Err(err),
                Err(TryRecvError::Empty) => return Ok(self.last.clone()),
                Err(TryRecvError::Disconnected) => {
                    if self.last.done {
                        return Ok(self.last.clone());
                    }
                    return Err(StorageError::Io(
                        "bulk writer disconnected before finishing".to_owned(),
                    ));
                }
            }
        }
    }

    /// Waits for the worker to exit and returns the updated [`Partition`].
    ///
    /// # Errors
    /// Returns the worker's [`StorageError`] or an I/O error if the handle was
    /// already joined or panicked.
    pub fn finish(&mut self) -> Result<Partition, StorageError> {
        let handle = self
            .worker
            .take()
            .ok_or_else(|| StorageError::Io("bulk writer already joined".to_owned()))?;
        handle
            .join()
            .map_err(|_| StorageError::Io("bulk writer thread panicked".to_owned()))?
    }
}
