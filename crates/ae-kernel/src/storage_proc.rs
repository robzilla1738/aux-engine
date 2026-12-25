#![forbid(unsafe_code)]

//! Sandboxed storage process client, kernel-scoped framing, and child loop.
//!
//! Spec: Aux Engine SPEC §4 (OS sandboxes; `Storage` role), §17 (storage engine),
//! and Storage Standard §2–§5 (`(partition, top-level site, origin, bucket)`).
//!
//! Security invariant: the four-tuple bucket scope travels in a kernel-only
//! [`StorageScopeHeader`] envelope wrapping generated `.aeidl` `Storage` wire
//! frames (`ae_ipc_schema::generated::storage`), so a compromised renderer never
//! chooses or spoofs another origin's or partition's bucket.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ae_base::{SiteKey, StoragePartitionId};
use ae_ipc::{IpcError, RendererChannel};
use ae_ipc_schema::generated::storage::{
    BucketId, ClientToStorage, Durability, KvEntry, MAX_ERROR_BYTES, MAX_IDB_BATCH_BYTES,
    MAX_INLINE_VALUE_BYTES, MAX_SCAN_BATCH, QuotaInfo, StorageErrorCode, StorageReqId,
    StorageToClient, StoreEndpointHandle, StoreKind, WriteOp, decode_client_to_storage,
    decode_storage_to_client, encode_client_to_storage, encode_storage_to_client,
};
use ae_sandbox::{
    CHILD_EXIT_DEADLINE, SandboxProfile, SandboxScope, SandboxedChild,
    apply_current_process_sandbox_with_scope, run_sandbox_self_test_for,
    spawn_sandboxed_child_with_scope,
};
use ae_storage::{
    StorageBucketKey, StorageError, StorageService, TxMode, WebStorageArea, idb, idb_wire,
};

use crate::KernelError;

/// Environment variable passing the shared profile quota in bytes to `ae-storage-proc`.
pub const STORAGE_QUOTA_ENV: &str = "AE_STORAGE_QUOTA_BYTES";
/// Environment variable passing the per-bottle Web Storage quota in bytes to `ae-storage-proc`.
pub const STORAGE_BOTTLE_QUOTA_ENV: &str = "AE_STORAGE_BOTTLE_QUOTA_BYTES";

/// Maximum UTF-8 bytes allowed in each field of [`StorageScopeHeader`].
const MAX_SCOPE_PART_BYTES: usize = 1024;
/// Largest message accepted on either side: a whole value, or a scan of a whole
/// storage bottle, in as many transport frames as it takes.
const MAX_ENVELOPE_BYTES: usize = 128 * 1024 * 1024;
/// Maximum logical handle tokens carried alongside one `StorageToClient` reply.
const MAX_REPLY_HANDLES: usize = 64;
/// Longest wait for the storage child's answer, `fsync` included.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Kernel-trusted four-tuple scope envelope prepended to each `ClientToStorage` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageScopeHeader {
    /// Storage partition id.
    pub partition_id: u64,
    /// Normalized schemeful top-level site (`scheme://site`).
    pub top_level_site: String,
    /// Serialized document origin.
    pub origin: String,
    /// Storage bucket name (`"default"` for the default bucket).
    pub bucket: String,
}

impl StorageScopeHeader {
    /// Validates and constructs a scope header.
    ///
    /// # Errors
    /// Returns [`KernelError::ProtocolViolation`] when any part is empty,
    /// contains a NUL byte, or exceeds [`MAX_SCOPE_PART_BYTES`].
    pub fn new(
        partition_id: StoragePartitionId,
        top_level_site: &SiteKey,
        origin: &str,
        bucket: &str,
    ) -> Result<Self, KernelError> {
        let site = top_level_site.to_string();
        Self::from_parts(partition_id.raw(), &site, origin, bucket)
    }

    /// Validates and constructs a scope header from pre-normalized scope strings.
    ///
    /// # Errors
    /// Returns [`KernelError::ProtocolViolation`] when any part is empty,
    /// contains a NUL byte, or exceeds [`MAX_SCOPE_PART_BYTES`].
    pub fn from_parts(
        partition_id: u64,
        top_level_site: &str,
        origin: &str,
        bucket: &str,
    ) -> Result<Self, KernelError> {
        if !valid_scope_part(top_level_site)
            || !valid_scope_part(origin)
            || !valid_scope_part(bucket)
        {
            return Err(KernelError::ProtocolViolation("invalid storage scope"));
        }
        Ok(Self {
            partition_id,
            top_level_site: top_level_site.to_owned(),
            origin: origin.to_owned(),
            bucket: bucket.to_owned(),
        })
    }

    fn encode_with_payload(&self, payload: &[u8]) -> Result<Vec<u8>, KernelError> {
        if !valid_scope_part(&self.top_level_site)
            || !valid_scope_part(&self.origin)
            || !valid_scope_part(&self.bucket)
        {
            return Err(KernelError::ProtocolViolation("invalid storage scope"));
        }
        let header_len =
            8 + 4 + self.top_level_site.len() + 4 + self.origin.len() + 4 + self.bucket.len();
        let total = header_len
            .checked_add(payload.len())
            .ok_or(KernelError::ProtocolViolation("storage frame overflow"))?;
        if total > MAX_ENVELOPE_BYTES {
            return Err(KernelError::ProtocolViolation("storage frame too large"));
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&self.partition_id.to_le_bytes());
        push_scope_str(&mut out, &self.top_level_site)?;
        push_scope_str(&mut out, &self.origin)?;
        push_scope_str(&mut out, &self.bucket)?;
        out.extend_from_slice(payload);
        Ok(out)
    }

    fn decode_envelope(frame: &[u8]) -> Result<(Self, &[u8]), &'static str> {
        if frame.len() < 8 {
            return Err("truncated storage scope header");
        }
        let partition_id = u64::from_le_bytes(
            frame[..8]
                .try_into()
                .map_err(|_| "truncated storage partition id")?,
        );
        let rest = &frame[8..];
        let (top_level_site, rest) = read_scope_str(rest)?;
        let (origin, rest) = read_scope_str(rest)?;
        let (bucket, rest) = read_scope_str(rest)?;
        Ok((
            Self {
                partition_id,
                top_level_site,
                origin,
                bucket,
            },
            rest,
        ))
    }

    fn to_bucket_key(&self) -> Result<StorageBucketKey, StorageError> {
        if !valid_scope_part(&self.top_level_site)
            || !valid_scope_part(&self.origin)
            || !valid_scope_part(&self.bucket)
        {
            return Err(StorageError::InvalidName);
        }
        Ok(StorageBucketKey {
            partition: StoragePartitionId::new(self.partition_id),
            top_level_site: self.top_level_site.clone(),
            origin: self.origin.clone(),
            bucket: self.bucket.clone(),
        })
    }
}

/// Kernel handle owning one sandboxed `ae-storage-proc` child for a profile
/// directory, restarting it cleanly on unexpected termination.
#[derive(Debug)]
pub struct StorageProcessClient {
    executable: PathBuf,
    profile_dir: PathBuf,
    total_quota: u64,
    bottle_quota: u64,
    child: SandboxedChild,
    restart_count: u64,
    call_timeout: Duration,
}

impl StorageProcessClient {
    /// Spawns a sandboxed `ae-storage-proc` scoped to `profile_dir` and waits
    /// for its post-sandbox readiness frame.
    ///
    /// # Errors
    /// Returns [`KernelError`] if `profile_dir` cannot be prepared, the child
    /// fails to spawn, or the OS sandbox/self-test rejects startup.
    pub fn spawn(
        executable: impl Into<PathBuf>,
        profile_dir: impl Into<PathBuf>,
        total_quota: u64,
    ) -> Result<Self, KernelError> {
        Self::spawn_with_bottle_quota(executable, profile_dir, total_quota, total_quota)
    }

    /// Spawns a sandboxed `ae-storage-proc` enforcing both a shared profile
    /// quota (`total_quota`) and a per-bottle Web Storage quota (`bottle_quota`).
    ///
    /// # Errors
    /// Returns [`KernelError`] if quotas are zero, `profile_dir` cannot be
    /// prepared, the child fails to spawn, or the OS sandbox/self-test rejects startup.
    pub fn spawn_with_bottle_quota(
        executable: impl Into<PathBuf>,
        profile_dir: impl Into<PathBuf>,
        total_quota: u64,
        bottle_quota: u64,
    ) -> Result<Self, KernelError> {
        let executable = executable.into();
        let raw_dir = profile_dir.into();
        if total_quota == 0 || bottle_quota == 0 {
            return Err(KernelError::ProtocolViolation("storage quota must be > 0"));
        }
        std::fs::create_dir_all(&raw_dir)
            .map_err(|err| KernelError::Sandbox(ae_sandbox::SandboxError::Io(err)))?;
        let profile_dir = std::fs::canonicalize(&raw_dir)
            .map_err(|err| KernelError::Sandbox(ae_sandbox::SandboxError::Io(err)))?;
        let child = spawn_ready(&executable, &profile_dir, total_quota, bottle_quota)?;
        Ok(Self {
            executable,
            profile_dir,
            total_quota,
            bottle_quota,
            child,
            restart_count: 0,
            call_timeout: DEFAULT_CALL_TIMEOUT,
        })
    }

    /// Overrides how long a call waits for the child.
    #[must_use]
    pub const fn with_call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// Canonical profile directory owned by this storage process.
    #[must_use]
    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }

    /// OS process id of the currently live `ae-storage-proc` child.
    #[must_use]
    pub fn child_pid(&self) -> u32 {
        self.child.child.id()
    }

    /// Number of times this client has restarted the storage child after exit/EOF.
    #[must_use]
    pub const fn restart_count(&self) -> u64 {
        self.restart_count
    }

    /// Sends one scoped `.aeidl` `ClientToStorage` request and awaits its reply,
    /// transparently restarting the child once if the transport closes unexpectedly.
    ///
    /// # Errors
    /// Returns [`KernelError`] on invalid scope, wire error, or repeated child failure.
    pub fn call(
        &mut self,
        scope: &StorageScopeHeader,
        msg: ClientToStorage,
    ) -> Result<StorageToClient, KernelError> {
        let encoded =
            encode_client_to_storage(msg).map_err(|err| KernelError::Ipc(IpcError::Wire(err)))?;
        if !encoded.handles.is_empty() {
            return Err(KernelError::ProtocolViolation(
                "out-of-band storage handles not yet supported",
            ));
        }
        let envelope = scope.encode_with_payload(&encoded.bytes)?;
        match self.exchange(&envelope) {
            Ok(reply) => Ok(reply),
            Err(KernelError::Ipc(IpcError::Closed | IpcError::Io(_))) => {
                self.restart()?;
                self.exchange(&envelope)
            }
            // A child that stopped answering is replaced. The request is not
            // repeated, because the child may have applied it.
            Err(err @ KernelError::Ipc(IpcError::Timeout)) => {
                self.restart()?;
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    /// Runs one batch of `IndexedDB` commands for page `page` and returns the
    /// encoded event batches waiting for it, in order.
    ///
    /// # Errors
    /// As [`Self::idb_step`].
    pub fn idb_exchange(
        &mut self,
        scope: &StorageScopeHeader,
        page: u64,
        mut commands: Vec<u8>,
    ) -> Result<Vec<Vec<u8>>, KernelError> {
        let mut replies = Vec::new();
        loop {
            let (events, more) = self.idb_step(scope, page, std::mem::take(&mut commands))?;
            replies.push(events);
            if !more {
                return Ok(replies);
            }
        }
    }

    /// One round trip of [`Self::idb_exchange`]: one event batch, and whether
    /// an empty batch of commands would fetch another. A batch of commands is
    /// never replayed: after a transport failure the outcome is unknown, so the
    /// child is restarted and the error returned.
    ///
    /// # Errors
    /// Returns [`KernelError`] on invalid scope, wire error, or child failure.
    pub fn idb_step(
        &mut self,
        scope: &StorageScopeHeader,
        page: u64,
        commands: Vec<u8>,
    ) -> Result<(Vec<u8>, bool), KernelError> {
        let result = self.idb_round_trip(scope, page, commands);
        // A broken transport or window leaves the channel out of step: start
        // over. A request that never reached the child (too large to encode,
        // or an invalid scope) is rejected before the exchange and must not
        // restart the shared process.
        if matches!(result, Err(KernelError::Ipc(_))) {
            self.restart()?;
        }
        result
    }

    fn idb_round_trip(
        &mut self,
        scope: &StorageScopeHeader,
        page: u64,
        commands: Vec<u8>,
    ) -> Result<(Vec<u8>, bool), KernelError> {
        let req_id = StorageReqId::new(page.max(1))
            .ok_or(KernelError::ProtocolViolation("invalid page number"))?;
        let encoded = encode_client_to_storage(ClientToStorage::Idb {
            req_id,
            page,
            batch: commands,
        })
        .map_err(|_| KernelError::ProtocolViolation("database batch could not be encoded"))?;
        let envelope = scope.encode_with_payload(&encoded.bytes)?;
        match self.exchange(&envelope)? {
            StorageToClient::IdbEvents { events, more, .. } => Ok((events, more)),
            StorageToClient::Failed { .. } => {
                Err(KernelError::ProtocolViolation("IndexedDB batch refused"))
            }
            _ => Err(KernelError::ProtocolViolation("unexpected IndexedDB reply")),
        }
    }

    /// Kills and reaps the child process, releasing its OS handle.
    pub fn shutdown(mut self) {
        self.terminate_child();
    }

    fn exchange(&mut self, envelope: &[u8]) -> Result<StorageToClient, KernelError> {
        let channel = &mut self.child.channel;
        // Bounds the send; the receive carries its own deadline.
        channel
            .set_deadline(Some(self.call_timeout))
            .map_err(KernelError::Ipc)?;
        channel
            .send_long(envelope, MAX_ENVELOPE_BYTES)
            .map_err(KernelError::Ipc)?;
        let reply = channel
            .recv_long(MAX_ENVELOPE_BYTES, Some(self.call_timeout))
            .map_err(KernelError::Ipc)?;
        decode_reply(&reply)
    }

    fn restart(&mut self) -> Result<(), KernelError> {
        if !self.terminate_child() {
            // The old worker's end of the socket never reached end of file,
            // so it may still hold the profile directory. Spawning a
            // replacement now could put two processes on one database.
            return Err(KernelError::ProtocolViolation(
                "storage child did not release its IPC socket before the replacement deadline",
            ));
        }
        let next = spawn_ready(
            &self.executable,
            &self.profile_dir,
            self.total_quota,
            self.bottle_quota,
        )?;
        self.child = next;
        self.restart_count = self.restart_count.saturating_add(1);
        Ok(())
    }

    fn terminate_child(&mut self) -> bool {
        // Kill, reap, then wait for the worker's socket end to close; on
        // Linux the direct child is a PID-namespace supervisor and the real
        // worker exits just after it, so only socket end-of-file proves the
        // profile directory is free for a successor.
        self.child.terminate(CHILD_EXIT_DEADLINE)
    }
}

impl Drop for StorageProcessClient {
    fn drop(&mut self) {
        let _ = self.terminate_child();
    }
}

fn spawn_ready(
    executable: &Path,
    profile_dir: &Path,
    total_quota: u64,
    bottle_quota: u64,
) -> Result<SandboxedChild, KernelError> {
    let scope = SandboxScope {
        allowed_rw_dir: Some(profile_dir.to_path_buf()),
    };
    let quota_str = total_quota.to_string();
    let bottle_str = bottle_quota.to_string();
    let mut spawned = spawn_sandboxed_child_with_scope(
        executable,
        SandboxProfile::Storage,
        &scope,
        &[
            (STORAGE_QUOTA_ENV, quota_str.as_str()),
            (STORAGE_BOTTLE_QUOTA_ENV, bottle_str.as_str()),
        ],
    )
    .map_err(KernelError::Sandbox)?;
    let _ = spawned.channel.set_deadline(Some(DEFAULT_CALL_TIMEOUT));
    let ready = match spawned
        .channel
        .recv_long(MAX_ENVELOPE_BYTES, Some(DEFAULT_CALL_TIMEOUT))
    {
        Ok(frame) => frame,
        Err(err) => {
            let _ = spawned.terminate(CHILD_EXIT_DEADLINE);
            return Err(KernelError::Ipc(err));
        }
    };
    let msg = match decode_reply(&ready) {
        Ok(msg) => msg,
        Err(err) => {
            let _ = spawned.terminate(CHILD_EXIT_DEADLINE);
            return Err(err);
        }
    };
    if !matches!(msg, StorageToClient::Ack { commit_seq: 0, .. }) {
        let _ = spawned.terminate(CHILD_EXIT_DEADLINE);
        return Err(KernelError::ProtocolViolation(
            "unexpected storage readiness frame",
        ));
    }
    Ok(spawned)
}

/// Entry point for the sandboxed `ae-storage-proc` binary.
///
/// Applies [`SandboxProfile::Storage`] scoped strictly to `AE_SANDBOX_RW_DIR`,
/// verifies negative self-test probes fail closed, opens [`StorageService`],
/// signals readiness over `AE_IPC_FD`, and serves framed requests until EOF.
///
/// # Errors
/// Returns a redacted startup or transport diagnostic when the process must fail closed.
pub fn run_storage_process() -> Result<(), String> {
    let profile_dir = std::env::var_os(ae_sandbox::SANDBOX_RW_DIR_ENV)
        .map(PathBuf::from)
        .ok_or_else(|| "missing storage sandbox directory".to_owned())?;
    let total_quota: u64 = std::env::var(STORAGE_QUOTA_ENV)
        .map_err(|_| "missing storage quota".to_owned())?
        .parse()
        .map_err(|_| "invalid storage quota".to_owned())?;
    if total_quota == 0 {
        return Err("storage quota must be > 0".to_owned());
    }
    let bottle_quota: u64 = match std::env::var(STORAGE_BOTTLE_QUOTA_ENV) {
        Ok(raw) => raw
            .parse()
            .map_err(|_| "invalid storage bottle quota".to_owned())?,
        Err(std::env::VarError::NotPresent) => total_quota,
        Err(_) => return Err("invalid storage bottle quota".to_owned()),
    };
    if bottle_quota == 0 {
        return Err("storage bottle quota must be > 0".to_owned());
    }
    let scope = SandboxScope {
        allowed_rw_dir: Some(profile_dir.clone()),
    };
    apply_current_process_sandbox_with_scope(SandboxProfile::Storage, &scope)
        .map_err(|err| format!("apply storage sandbox: {err}"))?;
    let self_test = run_sandbox_self_test_for(SandboxProfile::Storage, &scope);
    if !self_test.is_enforced() {
        return Err(format!(
            "storage sandbox self-test failed: {:?}",
            self_test.failed_checks
        ));
    }
    let mut channel = RendererChannel::from_inherited_env()
        .map_err(|err| format!("open inherited storage IPC channel: {err}"))?;
    let service = StorageService::open(&profile_dir, total_quota)
        .map_err(|err| format!("open StorageService: {err}"))?;

    let ready_req = StorageReqId::new(1).ok_or_else(|| "invalid readiness id".to_owned())?;
    send_reply(
        &mut channel,
        StorageToClient::Ack {
            req_id: ready_req,
            commit_seq: 0,
        },
    )?;

    let mut server = StorageServer {
        service,
        bottle_quota,
        bucket_ids: BTreeMap::new(),
        next_bucket_id: 1,
        next_endpoint: 1,
        unsent: BTreeMap::new(),
    };

    loop {
        let frame = match channel.recv_long(MAX_ENVELOPE_BYTES, None) {
            Ok(bytes) => bytes,
            Err(IpcError::Closed) => return Ok(()),
            Err(IpcError::Io(err)) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(err) => return Err(format!("storage IPC recv: {err}")),
        };
        let (scope_hdr, payload) = StorageScopeHeader::decode_envelope(&frame)
            .map_err(|reason| format!("invalid storage envelope: {reason}"))?;
        let request = decode_client_to_storage(payload, &[])
            .map_err(|err| format!("decode ClientToStorage: {err}"))?;
        let reply = server.handle(&scope_hdr, request);
        send_reply(&mut channel, reply)?;
    }
}

/// Frames a `StorageToClient` reply with its logical handle table:
/// `[handle_count: u32 LE][handles: u64 LE * count][wire_bytes]`.
///
/// The handle tokens validate `.aeidl` ownership/uniqueness invariants across the
/// single kernel-to-storage socket (`SCM_RIGHTS` descriptor transfer for blob pipes
/// is not yet wired).
fn send_reply(channel: &mut RendererChannel, msg: StorageToClient) -> Result<(), String> {
    let encoded =
        encode_storage_to_client(msg).map_err(|err| format!("encode StorageToClient: {err}"))?;
    let handle_count = u32::try_from(encoded.handles.len())
        .map_err(|_| "storage handle list overflow".to_owned())?;
    let handles_bytes = encoded
        .handles
        .len()
        .checked_mul(8)
        .and_then(|n| n.checked_add(4))
        .and_then(|n| n.checked_add(encoded.bytes.len()))
        .ok_or_else(|| "storage reply length overflow".to_owned())?;
    let mut framed = Vec::with_capacity(handles_bytes);
    framed.extend_from_slice(&handle_count.to_le_bytes());
    for handle in encoded.handles {
        framed.extend_from_slice(&handle.to_le_bytes());
    }
    framed.extend_from_slice(&encoded.bytes);
    channel
        .send_long(&framed, MAX_ENVELOPE_BYTES)
        .map_err(|err| format!("storage IPC send: {err}"))
}

fn decode_reply(frame: &[u8]) -> Result<StorageToClient, KernelError> {
    let count_bytes: [u8; 4] = frame
        .get(..4)
        .ok_or(KernelError::ProtocolViolation("truncated storage reply"))?
        .try_into()
        .map_err(|_| KernelError::ProtocolViolation("truncated storage reply"))?;
    let handle_count = u32::from_le_bytes(count_bytes) as usize;
    if handle_count > MAX_REPLY_HANDLES {
        return Err(KernelError::ProtocolViolation("too many storage handles"));
    }
    let handles_end = handle_count
        .checked_mul(8)
        .and_then(|n| n.checked_add(4))
        .ok_or(KernelError::ProtocolViolation("storage reply overflow"))?;
    let handle_slice = frame
        .get(4..handles_end)
        .ok_or(KernelError::ProtocolViolation("truncated storage handles"))?;
    let payload = frame
        .get(handles_end..)
        .ok_or(KernelError::ProtocolViolation("truncated storage reply"))?;
    let (chunks, _) = handle_slice.as_chunks::<8>();
    let mut handles = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        handles.push(u64::from_le_bytes(*chunk));
    }
    decode_storage_to_client(payload, &handles).map_err(|err| KernelError::Ipc(IpcError::Wire(err)))
}

struct StorageServer {
    service: StorageService,
    bottle_quota: u64,
    bucket_ids: BTreeMap<StorageBucketKey, u64>,
    next_bucket_id: u64,
    next_endpoint: u64,
    /// Events that did not fit in a page's last reply.
    unsent: BTreeMap<(StorageBucketKey, u64), Vec<idb::Event>>,
}

impl StorageServer {
    fn handle(&mut self, scope: &StorageScopeHeader, msg: ClientToStorage) -> StorageToClient {
        let key = match scope.to_bucket_key() {
            Ok(key) => key,
            Err(err) => {
                let req_id = request_id_of(&msg);
                return fail(req_id, &err);
            }
        };
        match msg {
            ClientToStorage::OpenBucket { req_id, .. } => self.on_open_bucket(req_id, key),
            ClientToStorage::Get {
                req_id,
                kind,
                store,
                key: entry_key,
            } => self.on_get(req_id, &key, kind, &store, &entry_key),
            ClientToStorage::Put {
                req_id,
                kind,
                store,
                key: entry_key,
                value,
                blob_pipe,
                durability,
            } => self.on_put(
                req_id,
                &key,
                kind,
                &store,
                &entry_key,
                &value,
                blob_pipe.is_some(),
                durability,
            ),
            ClientToStorage::CommitWriteSet {
                req_id,
                kind,
                store,
                ops,
                durability,
                ..
            } => self.on_commit_write_set(req_id, &key, kind, &store, ops, durability),
            ClientToStorage::Delete {
                req_id,
                kind,
                store,
                key: entry_key,
            } => self.on_delete(req_id, &key, kind, &store, &entry_key),
            ClientToStorage::Scan {
                req_id,
                kind,
                store,
                start_key,
                end_key,
                credit,
            } => self.on_scan(req_id, &key, kind, &store, &start_key, &end_key, credit),
            ClientToStorage::GetQuota { req_id } => self.on_get_quota(req_id, &key),
            ClientToStorage::Persist { req_id } => self.on_persist(req_id, &key),
            ClientToStorage::Credit { req_id, .. } => StorageToClient::Ack {
                req_id,
                commit_seq: 0,
            },
            ClientToStorage::Idb {
                req_id,
                page,
                batch,
            } => self.on_idb(req_id, &key, page, &batch),
        }
    }

    fn on_idb(
        &mut self,
        req_id: StorageReqId,
        key: &StorageBucketKey,
        page: u64,
        batch: &[u8],
    ) -> StorageToClient {
        let commands = if batch.is_empty() {
            Vec::new()
        } else {
            match idb_wire::decode_commands(batch) {
                Ok(commands) => commands,
                Err(err) => return fail(req_id, &err),
            }
        };
        let slot = (key.clone(), page);
        if commands.contains(&idb::Command::Disconnect) {
            self.unsent.remove(&slot);
        }
        let mut events = self.unsent.remove(&slot).unwrap_or_default();
        // What did not fit last time goes first, and nothing is added to it.
        if events.is_empty() || !commands.is_empty() {
            events.extend(self.service.idb_step(key, page, commands).0);
        }
        let (bytes, taken) = idb_wire::encode_events_within(&mut events, MAX_IDB_BATCH_BYTES);
        let rest = events.split_off(taken);
        let more = !rest.is_empty() || self.service.idb_has_events(page);
        if !rest.is_empty() {
            self.unsent.insert(slot, rest);
        }
        StorageToClient::IdbEvents {
            req_id,
            events: bytes,
            more,
        }
    }

    fn on_open_bucket(&mut self, req_id: StorageReqId, key: StorageBucketKey) -> StorageToClient {
        let quota = self.bottle_quota;
        if let Err(err) = self.service.ensure_bucket(&key, quota) {
            return fail(req_id, &err);
        }
        let raw_id = if let Some(existing) = self.bucket_ids.get(&key) {
            *existing
        } else {
            let assigned = self.next_bucket_id;
            self.next_bucket_id = self.next_bucket_id.saturating_add(1).max(1);
            self.bucket_ids.insert(key, assigned);
            assigned
        };
        let raw_ep = self.next_endpoint;
        self.next_endpoint = self.next_endpoint.saturating_add(1).max(1);
        let (Some(bucket_id), Some(endpoint)) =
            (BucketId::new(raw_id), StoreEndpointHandle::new(raw_ep))
        else {
            return fail_code(req_id, StorageErrorCode::IoError, "handle exhausted");
        };
        StorageToClient::BucketOpened {
            req_id,
            bucket_id,
            endpoint,
        }
    }

    fn on_get(
        &mut self,
        req_id: StorageReqId,
        key: &StorageBucketKey,
        kind: StoreKind,
        store: &str,
        entry_key: &[u8],
    ) -> StorageToClient {
        let area = match local_area(kind, store) {
            Ok(area) => area,
            Err(msg) => return fail_code(req_id, StorageErrorCode::InvalidArgument, &msg),
        };
        let key_u16 = match decode_utf16_le(entry_key) {
            Ok(value) => value,
            Err(msg) => return fail_code(req_id, StorageErrorCode::InvalidArgument, msg),
        };
        let snap = match self.service.try_snapshot(key) {
            Ok(Some(snap)) => snap,
            Ok(None) => {
                return StorageToClient::Value {
                    req_id,
                    found: false,
                    bytes: Vec::new(),
                    total_len: 0,
                    blob_pipe: None,
                };
            }
            Err(err) => return fail(req_id, &err),
        };
        match snap.web_storage_get(&area, &key_u16) {
            Ok(Some(val)) => {
                let bytes = encode_utf16_le(&val);
                let total_len = bytes.len() as u64;
                if bytes.len() > MAX_INLINE_VALUE_BYTES {
                    return fail_code(
                        req_id,
                        StorageErrorCode::InvalidArgument,
                        "value exceeds inline IPC bound",
                    );
                }
                StorageToClient::Value {
                    req_id,
                    found: true,
                    bytes,
                    total_len,
                    blob_pipe: None,
                }
            }
            Ok(None) => StorageToClient::Value {
                req_id,
                found: false,
                bytes: Vec::new(),
                total_len: 0,
                blob_pipe: None,
            },
            Err(err) => fail(req_id, &err),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_put(
        &mut self,
        req_id: StorageReqId,
        key: &StorageBucketKey,
        kind: StoreKind,
        store: &str,
        entry_key: &[u8],
        value: &[u8],
        has_blob_pipe: bool,
        durability: Durability,
    ) -> StorageToClient {
        if has_blob_pipe {
            return fail_code(
                req_id,
                StorageErrorCode::InvalidArgument,
                "blob pipe transfers are not supported yet",
            );
        }
        let area = match local_area(kind, store) {
            Ok(area) => area,
            Err(msg) => return fail_code(req_id, StorageErrorCode::InvalidArgument, &msg),
        };
        let (key_u16, val_u16) = match (decode_utf16_le(entry_key), decode_utf16_le(value)) {
            (Ok(k), Ok(v)) => (k, v),
            (Err(msg), _) | (_, Err(msg)) => {
                return fail_code(req_id, StorageErrorCode::InvalidArgument, msg);
            }
        };
        let quota = self.bottle_quota;
        let mut tx = match self.service.begin(key, TxMode::ReadWrite, quota) {
            Ok(tx) => tx,
            Err(err) => return fail(req_id, &err),
        };
        if let Err(err) = tx.web_storage_set_with_quota(&area, &key_u16, &val_u16, quota) {
            return fail(req_id, &err);
        }
        self.finish_commit(req_id, key, tx, durability)
    }

    fn on_commit_write_set(
        &mut self,
        req_id: StorageReqId,
        key: &StorageBucketKey,
        kind: StoreKind,
        store: &str,
        ops: Vec<WriteOp>,
        durability: Durability,
    ) -> StorageToClient {
        if ops.is_empty() {
            if matches!(durability, Durability::Strict)
                && let Err(err) = self.service.sync_all()
            {
                return fail(req_id, &err);
            }
            return StorageToClient::Ack {
                req_id,
                commit_seq: 0,
            };
        }
        let area = match local_area(kind, store) {
            Ok(area) => area,
            Err(msg) => return fail_code(req_id, StorageErrorCode::InvalidArgument, &msg),
        };
        let quota = self.bottle_quota;
        let mut tx = match self.service.begin(key, TxMode::ReadWrite, quota) {
            Ok(tx) => tx,
            Err(err) => return fail(req_id, &err),
        };
        for op in ops {
            match op {
                WriteOp::PutInline(entry) => {
                    if entry.is_blob {
                        return fail_code(
                            req_id,
                            StorageErrorCode::InvalidArgument,
                            "blob write-set entries are not supported yet",
                        );
                    }
                    let (key_u16, val_u16) =
                        match (decode_utf16_le(&entry.key), decode_utf16_le(&entry.value)) {
                            (Ok(k), Ok(v)) => (k, v),
                            (Err(msg), _) | (_, Err(msg)) => {
                                return fail_code(req_id, StorageErrorCode::InvalidArgument, msg);
                            }
                        };
                    if let Err(err) =
                        tx.web_storage_set_with_quota(&area, &key_u16, &val_u16, quota)
                    {
                        return fail(req_id, &err);
                    }
                }
                WriteOp::Delete(entry_key) => {
                    let key_u16 = match decode_utf16_le(&entry_key) {
                        Ok(k) => k,
                        Err(msg) => {
                            return fail_code(req_id, StorageErrorCode::InvalidArgument, msg);
                        }
                    };
                    if let Err(err) = tx.web_storage_remove(&area, &key_u16) {
                        return fail(req_id, &err);
                    }
                }
            }
        }
        self.finish_commit(req_id, key, tx, durability)
    }

    fn on_delete(
        &mut self,
        req_id: StorageReqId,
        key: &StorageBucketKey,
        kind: StoreKind,
        store: &str,
        entry_key: &[u8],
    ) -> StorageToClient {
        let area = match local_area(kind, store) {
            Ok(area) => area,
            Err(msg) => return fail_code(req_id, StorageErrorCode::InvalidArgument, &msg),
        };
        let key_u16 = match decode_utf16_le(entry_key) {
            Ok(k) => k,
            Err(msg) => return fail_code(req_id, StorageErrorCode::InvalidArgument, msg),
        };
        let quota = self.bottle_quota;
        let mut tx = match self.service.begin(key, TxMode::ReadWrite, quota) {
            Ok(tx) => tx,
            Err(err) => return fail(req_id, &err),
        };
        if let Err(err) = tx.web_storage_remove(&area, &key_u16) {
            return fail(req_id, &err);
        }
        self.finish_commit(req_id, key, tx, Durability::Relaxed)
    }

    #[allow(clippy::too_many_arguments)]
    fn on_scan(
        &mut self,
        req_id: StorageReqId,
        key: &StorageBucketKey,
        kind: StoreKind,
        store: &str,
        start_key: &[u8],
        end_key: &[u8],
        credit: u32,
    ) -> StorageToClient {
        let area = match local_area(kind, store) {
            Ok(area) => area,
            Err(msg) => return fail_code(req_id, StorageErrorCode::InvalidArgument, &msg),
        };
        let snap = match self.service.try_snapshot(key) {
            Ok(Some(snap)) => snap,
            Ok(None) => {
                return StorageToClient::ScanBatch {
                    req_id,
                    entries: Vec::new(),
                    done: true,
                };
            }
            Err(err) => return fail(req_id, &err),
        };
        let items = match snap.web_storage_items(&area) {
            Ok(items) => items,
            Err(err) => return fail(req_id, &err),
        };
        let limit = if credit == 0 {
            MAX_SCAN_BATCH
        } else {
            usize::try_from(credit)
                .unwrap_or(MAX_SCAN_BATCH)
                .min(MAX_SCAN_BATCH)
        };
        let mut entries = Vec::new();
        let mut more = false;
        let mut batch_bytes = 0_usize;
        for item in items {
            let key_bytes = encode_utf16_le(&item.key);
            if !start_key.is_empty() && key_bytes.as_slice() < start_key {
                continue;
            }
            if !end_key.is_empty() && key_bytes.as_slice() >= end_key {
                continue;
            }
            // A batch stays well inside one message; `done` says whether
            // anything was left out.
            if entries.len() >= limit || batch_bytes > MAX_ENVELOPE_BYTES / 2 {
                more = true;
                break;
            }
            let val_bytes = encode_utf16_le(&item.value);
            let total_len = val_bytes.len() as u64;
            let is_blob = val_bytes.len() > MAX_INLINE_VALUE_BYTES;
            batch_bytes = batch_bytes.saturating_add(key_bytes.len() + val_bytes.len());
            entries.push(KvEntry {
                key: key_bytes,
                value: if is_blob { Vec::new() } else { val_bytes },
                total_len,
                is_blob,
            });
        }
        StorageToClient::ScanBatch {
            req_id,
            entries,
            done: !more,
        }
    }

    fn on_get_quota(&mut self, req_id: StorageReqId, key: &StorageBucketKey) -> StorageToClient {
        if !self.service.contains(key) {
            return StorageToClient::Quota {
                req_id,
                info: QuotaInfo {
                    usage_bytes: 0,
                    quota_bytes: self.service.total_quota(),
                    persisted: false,
                },
            };
        }
        match (self.service.estimate(key), self.service.is_persisted(key)) {
            (Ok(est), Ok(persisted)) => StorageToClient::Quota {
                req_id,
                info: QuotaInfo {
                    usage_bytes: est.usage,
                    quota_bytes: est.quota,
                    persisted,
                },
            },
            (Err(err), _) | (_, Err(err)) => fail(req_id, &err),
        }
    }

    fn on_persist(&mut self, req_id: StorageReqId, key: &StorageBucketKey) -> StorageToClient {
        let quota = self.bottle_quota;
        if let Err(err) = self.service.ensure_bucket(key, quota) {
            return fail(req_id, &err);
        }
        if let Err(err) = self.service.persist(key) {
            return fail(req_id, &err);
        }
        self.on_get_quota(req_id, key)
    }

    fn finish_commit(
        &mut self,
        req_id: StorageReqId,
        key: &StorageBucketKey,
        tx: ae_storage::StorageTx,
        durability: Durability,
    ) -> StorageToClient {
        let rev = match self.service.commit(key, tx) {
            Ok(rev) => rev,
            Err(err) => return fail(req_id, &err),
        };
        if matches!(durability, Durability::Strict)
            && let Err(err) = self.service.sync_all()
        {
            return fail(req_id, &err);
        }
        StorageToClient::Ack {
            req_id,
            commit_seq: rev,
        }
    }
}

const fn request_id_of(msg: &ClientToStorage) -> StorageReqId {
    match msg {
        ClientToStorage::OpenBucket { req_id, .. }
        | ClientToStorage::Get { req_id, .. }
        | ClientToStorage::Put { req_id, .. }
        | ClientToStorage::CommitWriteSet { req_id, .. }
        | ClientToStorage::Delete { req_id, .. }
        | ClientToStorage::Scan { req_id, .. }
        | ClientToStorage::GetQuota { req_id }
        | ClientToStorage::Persist { req_id }
        | ClientToStorage::Credit { req_id, .. }
        | ClientToStorage::Idb { req_id, .. } => *req_id,
    }
}

fn local_area(kind: StoreKind, store: &str) -> Result<WebStorageArea, String> {
    if !matches!(kind, StoreKind::LocalStorage) {
        return Err("store kind not yet wired in storage process".to_owned());
    }
    WebStorageArea::local(store.as_bytes().to_vec()).map_err(|err| err.to_string())
}

fn fail(req_id: StorageReqId, err: &StorageError) -> StorageToClient {
    let detail = err.to_string();
    let code = match err {
        StorageError::QuotaExceeded { .. } => StorageErrorCode::QuotaExceeded,
        StorageError::Conflict { .. } => StorageErrorCode::TransactionAborted,
        StorageError::UnknownOrigin => StorageErrorCode::NotFound,
        StorageError::InvalidName | StorageError::TooLarge => StorageErrorCode::InvalidArgument,
        StorageError::ReadOnly => StorageErrorCode::PermissionDenied,
        _ => StorageErrorCode::IoError,
    };
    fail_code(req_id, code, &detail)
}

fn fail_code(req_id: StorageReqId, code: StorageErrorCode, detail: &str) -> StorageToClient {
    let truncated: String = detail.chars().take(MAX_ERROR_BYTES / 4).collect();
    StorageToClient::Failed {
        req_id,
        code,
        detail: truncated,
    }
}

fn valid_scope_part(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_SCOPE_PART_BYTES && !s.as_bytes().contains(&0)
}

fn push_scope_str(out: &mut Vec<u8>, s: &str) -> Result<(), KernelError> {
    let len = u32::try_from(s.len())
        .map_err(|_| KernelError::ProtocolViolation("storage scope string too long"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn read_scope_str(bytes: &[u8]) -> Result<(String, &[u8]), &'static str> {
    if bytes.len() < 4 {
        return Err("truncated storage scope length");
    }
    let len = u32::from_le_bytes(
        bytes[..4]
            .try_into()
            .map_err(|_| "truncated storage scope length")?,
    ) as usize;
    if len == 0 || len > MAX_SCOPE_PART_BYTES {
        return Err("invalid storage scope length");
    }
    let rest = &bytes[4..];
    if rest.len() < len {
        return Err("truncated storage scope string");
    }
    let value = std::str::from_utf8(&rest[..len])
        .map_err(|_| "invalid UTF-8 in storage scope")?
        .to_owned();
    if value.as_bytes().contains(&0) {
        return Err("NUL byte in storage scope");
    }
    Ok((value, &rest[len..]))
}

/// Encodes UTF-16 code units as little-endian bytes for `ClientToStorage` wire payloads.
#[must_use]
pub fn encode_utf16_le(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.len() * 2);
    for unit in units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// Decodes little-endian UTF-16 bytes from `ClientToStorage` wire payloads.
///
/// # Errors
/// Returns an error message when the byte slice has odd length.
pub fn decode_utf16_le(bytes: &[u8]) -> Result<Vec<u16>, &'static str> {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("UTF-16 payload must have an even byte length");
    }
    Ok(chunks.iter().map(|c| u16::from_le_bytes(*c)).collect())
}
