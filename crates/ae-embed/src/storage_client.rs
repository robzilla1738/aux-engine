#![forbid(unsafe_code)]

//! Live `LocalStorageBackend` adapter routing persistent partitions through the
//! sandboxed `ae-storage-proc` daemon (STO-05).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ae_ipc_schema::generated::storage::{
    ClientToStorage, Durability, MAX_INLINE_VALUE_BYTES, MAX_SCAN_BATCH, MAX_WRITE_OPS,
    StorageErrorCode, StorageReqId, StorageToClient, StoreKind, TxId, WriteOp,
};
use ae_kernel::storage_proc::{
    StorageProcessClient, StorageScopeHeader, decode_utf16_le, encode_utf16_le,
};
use ae_runtime::{LocalStorageBackend, StorageEstimate, WebStorageRuntime};
use ae_storage::{
    StorageBucketKey, StorageError, WebStorageArea, WebStorageItem, WebStorageSet, idb,
};

use crate::EmbedError;
use crate::database_thread::DatabaseThread;

const STORAGE_PROC_BIN_ENV: &str = "AE_STORAGE_PROC_BIN";
const STORAGE_PROC_BIN_NAME: &str = "ae-storage-proc";

/// Opens a persistent partition backed exclusively by a sandboxed `ae-storage-proc`.
///
/// Fails closed if the `ae-storage-proc` executable cannot be located or the OS
/// sandbox refuses startup; never falls back to in-process disk access.
pub(crate) fn open_remote_runtime(
    profile_dir: &Path,
    total_quota: u64,
    bottle_quota: u64,
) -> Result<WebStorageRuntime, EmbedError> {
    let exe = storage_process_binary()?;
    let client =
        StorageProcessClient::spawn_with_bottle_quota(&exe, profile_dir, total_quota, bottle_quota)
            .map_err(|err| EmbedError::Response(format!("spawn storage process: {err}")))?;
    let backend = RemoteLocalStorage {
        databases: DatabaseThread::default(),
        client: Arc::new(Mutex::new(client)),
        total_quota,
        known_usage: BTreeMap::new(),
        next_req: 1,
        next_tx: 1,
    };
    Ok(WebStorageRuntime::from_backend(
        ae_base::StoragePartitionId::new(0),
        Box::new(backend),
        bottle_quota,
    ))
}

/// Locates `ae-storage-proc` from `AE_STORAGE_PROC_BIN` or next to/above `current_exe`.
///
/// # Errors
/// Returns [`EmbedError::Response`] when no such file is found.
pub fn storage_process_binary() -> Result<PathBuf, EmbedError> {
    if let Some(path) = std::env::var_os(STORAGE_PROC_BIN_ENV) {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Ok(candidate);
        }
        return Err(EmbedError::Response(format!(
            "{STORAGE_PROC_BIN_ENV} does not point to a file: {}",
            candidate.display()
        )));
    }
    let exe = std::env::current_exe()
        .map_err(|err| EmbedError::Response(format!("current_exe failed: {err}")))?;
    for ancestor in exe.ancestors().skip(1) {
        let direct = ancestor.join(STORAGE_PROC_BIN_NAME);
        if direct.is_file() {
            return Ok(direct);
        }
        #[cfg(debug_assertions)]
        {
            let debug_candidate = ancestor.join("target/debug").join(STORAGE_PROC_BIN_NAME);
            if debug_candidate.is_file() {
                return Ok(debug_candidate);
            }
        }
    }
    Err(EmbedError::Response(
        "ae-storage-proc binary not found; run `cargo build -p ae-kernel --bin ae-storage-proc` first"
            .to_owned(),
    ))
}

struct RemoteLocalStorage {
    /// Dropped first, so queued writes reach the process before it is stopped.
    databases: DatabaseThread,
    client: Arc<Mutex<StorageProcessClient>>,
    total_quota: u64,
    known_usage: BTreeMap<StorageBucketKey, u64>,
    next_req: u64,
    next_tx: u64,
}

impl RemoteLocalStorage {
    fn next_req_id(&mut self) -> Result<StorageReqId, StorageError> {
        let raw = self.next_req;
        self.next_req = self.next_req.saturating_add(1).max(1);
        StorageReqId::new(raw).ok_or(StorageError::TooLarge)
    }

    fn next_tx_id(&mut self) -> Result<TxId, StorageError> {
        let raw = self.next_tx;
        self.next_tx = self.next_tx.saturating_add(1).max(1);
        TxId::new(raw).ok_or(StorageError::TooLarge)
    }

    fn call_scope(
        &mut self,
        key: &StorageBucketKey,
        msg: ClientToStorage,
    ) -> Result<StorageToClient, StorageError> {
        let scope = StorageScopeHeader::from_parts(
            key.partition.raw(),
            &key.top_level_site,
            &key.origin,
            &key.bucket,
        )
        .map_err(|_| StorageError::InvalidName)?;
        lock(&self.client)?
            .call(&scope, msg)
            .map_err(|err| StorageError::Io(err.to_string()))
    }

    fn scan_all(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
    ) -> Result<Vec<WebStorageItem>, StorageError> {
        let store = area_store_name(area)?;
        let req_id = self.next_req_id()?;
        let credit = u32::try_from(MAX_SCAN_BATCH).map_err(|_| StorageError::TooLarge)?;
        match self.call_scope(
            key,
            ClientToStorage::Scan {
                req_id,
                kind: StoreKind::LocalStorage,
                store,
                start_key: Vec::new(),
                end_key: Vec::new(),
                credit,
            },
        )? {
            StorageToClient::ScanBatch { entries, done, .. } => {
                if !done {
                    return Err(StorageError::TooLarge);
                }
                let mut out = Vec::with_capacity(entries.len());
                for entry in entries {
                    if entry.is_blob {
                        return Err(StorageError::TooLarge);
                    }
                    let item_key = decode_utf16_le(&entry.key)
                        .map_err(|msg| StorageError::Io(msg.to_owned()))?;
                    let item_value = decode_utf16_le(&entry.value)
                        .map_err(|msg| StorageError::Io(msg.to_owned()))?;
                    out.push(WebStorageItem {
                        key: item_key,
                        value: item_value,
                    });
                }
                Ok(out)
            }
            StorageToClient::Failed { code, detail, .. } => Err(map_remote_error(code, detail)),
            _ => Err(StorageError::Io("unexpected storage scan reply".to_owned())),
        }
    }
}

impl LocalStorageBackend for RemoteLocalStorage {
    fn total_quota(&self) -> u64 {
        self.total_quota
    }

    fn total_usage(&self) -> u64 {
        self.known_usage
            .values()
            .copied()
            .fold(0_u64, u64::saturating_add)
    }

    fn sync_all(&mut self) -> Result<(), StorageError> {
        let scope = StorageScopeHeader::from_parts(
            0,
            "https://sync.local",
            "https://sync.local",
            "default",
        )
        .map_err(|_| StorageError::InvalidName)?;
        let req_id = self.next_req_id()?;
        let tx_id = self.next_tx_id()?;
        let reply = lock(&self.client)?
            .call(
                &scope,
                ClientToStorage::CommitWriteSet {
                    req_id,
                    tx_id,
                    kind: StoreKind::LocalStorage,
                    store: "default".to_owned(),
                    ops: Vec::new(),
                    durability: Durability::Strict,
                },
            )
            .map_err(|err| StorageError::Io(err.to_string()))?;
        match reply {
            StorageToClient::Ack { .. } => Ok(()),
            StorageToClient::Failed { code, detail, .. } => Err(map_remote_error(code, detail)),
            _ => Err(StorageError::Io("unexpected storage sync reply".to_owned())),
        }
    }

    fn estimate(&mut self, key: &StorageBucketKey) -> Result<StorageEstimate, StorageError> {
        let req_id = self.next_req_id()?;
        match self.call_scope(key, ClientToStorage::GetQuota { req_id })? {
            StorageToClient::Quota { info, .. } => {
                self.known_usage.insert(key.clone(), info.usage_bytes);
                Ok(StorageEstimate {
                    usage: info.usage_bytes,
                    quota: info.quota_bytes,
                })
            }
            StorageToClient::Failed { code, detail, .. } => Err(map_remote_error(code, detail)),
            _ => Err(StorageError::Io(
                "unexpected storage quota reply".to_owned(),
            )),
        }
    }

    fn persist(
        &mut self,
        key: &StorageBucketKey,
        _bottle_quota: u64,
    ) -> Result<bool, StorageError> {
        let req_id = self.next_req_id()?;
        match self.call_scope(key, ClientToStorage::Persist { req_id })? {
            StorageToClient::Quota { info, .. } => {
                self.known_usage.insert(key.clone(), info.usage_bytes);
                Ok(info.persisted)
            }
            StorageToClient::Failed { code, detail, .. } => Err(map_remote_error(code, detail)),
            _ => Err(StorageError::Io(
                "unexpected storage persist reply".to_owned(),
            )),
        }
    }

    fn is_persisted(&mut self, key: &StorageBucketKey) -> Result<bool, StorageError> {
        let req_id = self.next_req_id()?;
        match self.call_scope(key, ClientToStorage::GetQuota { req_id })? {
            StorageToClient::Quota { info, .. } => {
                self.known_usage.insert(key.clone(), info.usage_bytes);
                Ok(info.persisted)
            }
            StorageToClient::Failed { code, detail, .. } => Err(map_remote_error(code, detail)),
            _ => Err(StorageError::Io(
                "unexpected storage quota reply".to_owned(),
            )),
        }
    }

    fn usage(
        &mut self,
        key: &StorageBucketKey,
        _area: &WebStorageArea,
    ) -> Result<u64, StorageError> {
        Ok(self.estimate(key)?.usage)
    }

    fn len(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
    ) -> Result<usize, StorageError> {
        Ok(self.scan_all(key, area)?.len())
    }

    fn key_at(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        index: usize,
    ) -> Result<Option<Vec<u16>>, StorageError> {
        Ok(self
            .scan_all(key, area)?
            .into_iter()
            .nth(index)
            .map(|i| i.key))
    }

    fn get(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
    ) -> Result<Option<Vec<u16>>, StorageError> {
        let store = area_store_name(area)?;
        let req_id = self.next_req_id()?;
        match self.call_scope(
            key,
            ClientToStorage::Get {
                req_id,
                kind: StoreKind::LocalStorage,
                store,
                key: encode_utf16_le(entry_key),
            },
        )? {
            StorageToClient::Value { found: false, .. } => Ok(None),
            StorageToClient::Value {
                found: true,
                bytes,
                blob_pipe: None,
                ..
            } => Ok(Some(
                decode_utf16_le(&bytes).map_err(|msg| StorageError::Io(msg.to_owned()))?,
            )),
            StorageToClient::Value {
                blob_pipe: Some(_), ..
            } => Err(StorageError::TooLarge),
            StorageToClient::Failed { code, detail, .. } => Err(map_remote_error(code, detail)),
            _ => Err(StorageError::Io("unexpected storage get reply".to_owned())),
        }
    }

    fn items(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
    ) -> Result<Vec<WebStorageItem>, StorageError> {
        self.scan_all(key, area)
    }

    fn set(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
        value: &[u16],
        bottle_quota: u64,
    ) -> Result<(Option<Vec<u16>>, WebStorageSet), StorageError> {
        // A value longer than the storage process accepts is over quota.
        let encoded = encode_utf16_le(value);
        if encoded.len() > MAX_INLINE_VALUE_BYTES {
            return Err(StorageError::QuotaExceeded {
                used: 0,
                quota: bottle_quota,
            });
        }
        let old_value = self.get(key, area, entry_key)?;
        if old_value.as_deref() == Some(value) {
            return Ok((old_value, WebStorageSet::Unchanged));
        }
        let store = area_store_name(area)?;
        let req_id = self.next_req_id()?;
        match self.call_scope(
            key,
            ClientToStorage::Put {
                req_id,
                kind: StoreKind::LocalStorage,
                store,
                key: encode_utf16_le(entry_key),
                value: encoded,
                blob_pipe: None,
                durability: Durability::Relaxed,
            },
        )? {
            StorageToClient::Ack { .. } => {
                let kind = if old_value.is_some() {
                    WebStorageSet::Updated
                } else {
                    WebStorageSet::Added
                };
                Ok((old_value, kind))
            }
            StorageToClient::Failed { code, detail, .. } => Err(map_remote_error(code, detail)),
            _ => Err(StorageError::Io("unexpected storage put reply".to_owned())),
        }
    }

    fn remove(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        entry_key: &[u16],
        _bottle_quota: u64,
    ) -> Result<(Option<Vec<u16>>, bool), StorageError> {
        let Some(old_value) = self.get(key, area, entry_key)? else {
            return Ok((None, false));
        };
        let store = area_store_name(area)?;
        let req_id = self.next_req_id()?;
        match self.call_scope(
            key,
            ClientToStorage::Delete {
                req_id,
                kind: StoreKind::LocalStorage,
                store,
                key: encode_utf16_le(entry_key),
            },
        )? {
            StorageToClient::Ack { .. } => Ok((Some(old_value), true)),
            StorageToClient::Failed { code, detail, .. } => Err(map_remote_error(code, detail)),
            _ => Err(StorageError::Io(
                "unexpected storage delete reply".to_owned(),
            )),
        }
    }

    fn clear(
        &mut self,
        key: &StorageBucketKey,
        area: &WebStorageArea,
        _bottle_quota: u64,
    ) -> Result<usize, StorageError> {
        let existing = self.scan_all(key, area)?;
        if existing.is_empty() {
            return Ok(0);
        }
        let store = area_store_name(area)?;
        let total = existing.len();
        for chunk in existing.chunks(MAX_WRITE_OPS) {
            let ops = chunk
                .iter()
                .map(|item| WriteOp::Delete(encode_utf16_le(&item.key)))
                .collect();
            let req_id = self.next_req_id()?;
            let tx_id = self.next_tx_id()?;
            match self.call_scope(
                key,
                ClientToStorage::CommitWriteSet {
                    req_id,
                    tx_id,
                    kind: StoreKind::LocalStorage,
                    store: store.clone(),
                    ops,
                    durability: Durability::Relaxed,
                },
            )? {
                StorageToClient::Ack { .. } => {}
                StorageToClient::Failed { code, detail, .. } => {
                    return Err(map_remote_error(code, detail));
                }
                _ => {
                    return Err(StorageError::Io(
                        "unexpected storage clear reply".to_owned(),
                    ));
                }
            }
        }
        Ok(total)
    }

    fn process_info(&self) -> Option<(u32, u64)> {
        let client = lock(&self.client).ok()?;
        Some((client.child_pid(), client.restart_count()))
    }

    fn idb_send(&mut self, key: &StorageBucketKey, page: u64, commands: Vec<idb::Command>) {
        self.databases.send(&self.client, key, page, commands);
    }

    fn idb_receive(
        &mut self,
        key: &StorageBucketKey,
        page: u64,
        wait: Duration,
    ) -> Vec<idb::Event> {
        self.databases.receive(&self.client, key, page, wait)
    }

    fn idb_awaiting(&self, page: u64) -> bool {
        self.databases.awaiting(page)
    }
}

fn lock(
    client: &Mutex<StorageProcessClient>,
) -> Result<MutexGuard<'_, StorageProcessClient>, StorageError> {
    client
        .lock()
        .map_err(|_| StorageError::Io("the storage process channel is poisoned".to_owned()))
}

fn area_store_name(area: &WebStorageArea) -> Result<String, StorageError> {
    std::str::from_utf8(area.id())
        .map(ToOwned::to_owned)
        .map_err(|_| StorageError::InvalidStorageArea)
}

fn map_remote_error(code: StorageErrorCode, detail: String) -> StorageError {
    match code {
        StorageErrorCode::QuotaExceeded => StorageError::QuotaExceeded { used: 0, quota: 0 },
        StorageErrorCode::TransactionAborted => StorageError::Conflict {
            base: 0,
            current: 0,
        },
        StorageErrorCode::NotFound => StorageError::UnknownOrigin,
        StorageErrorCode::PermissionDenied => StorageError::ReadOnly,
        StorageErrorCode::InvalidArgument => {
            if detail.contains("too large") || detail.contains("exceeds") {
                StorageError::TooLarge
            } else {
                StorageError::InvalidName
            }
        }
        StorageErrorCode::IoError => StorageError::Io(detail),
    }
}
