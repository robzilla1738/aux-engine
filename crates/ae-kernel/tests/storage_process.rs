#![forbid(unsafe_code)]

//! Integration tests for the sandboxed `ae-storage-proc` process (STO-05).

use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ae_base::{SiteKey, StoragePartitionId};
use ae_ipc_schema::generated::storage::{
    ClientToStorage, Durability, KvEntry, MAX_IDB_BATCH_BYTES, StorageErrorCode, StorageReqId,
    StorageToClient, StoreKind, TxId, WriteOp, encode_storage_to_client,
};
use ae_kernel::KernelError;
use ae_kernel::storage_proc::{StorageProcessClient, StorageScopeHeader, encode_utf16_le};
use ae_sandbox::{SandboxProfile, apply_current_process_sandbox};

const RENDERER_PROBE_ENV: &str = "AE_STO05_RENDERER_PROBE_FILE";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        Self(std::env::temp_dir().join(format!("ae-sto05-{tag}-{}-{nanos}", std::process::id())))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn u16_bytes(s: &str) -> Vec<u8> {
    let units: Vec<u16> = s.encode_utf16().collect();
    encode_utf16_le(&units)
}

fn req(id: u64) -> Result<StorageReqId, String> {
    StorageReqId::new(id).ok_or_else(|| "req id must be nonzero".to_owned())
}

fn tx(id: u64) -> Result<TxId, String> {
    TxId::new(id).ok_or_else(|| "tx id must be nonzero".to_owned())
}

fn site(host: &str) -> Result<SiteKey, String> {
    SiteKey::new("https", host).map_err(|err| err.to_string())
}

fn seed_scope(client: &mut StorageProcessClient, scope: &StorageScopeHeader) -> Result<(), String> {
    let opened = client
        .call(
            scope,
            ClientToStorage::OpenBucket {
                req_id: req(1)?,
                name: "default".to_owned(),
                durability: Durability::Relaxed,
            },
        )
        .map_err(|e| e.to_string())?;
    assert!(matches!(opened, StorageToClient::BucketOpened { .. }));

    let put_relaxed = client
        .call(
            scope,
            ClientToStorage::Put {
                req_id: req(2)?,
                kind: StoreKind::LocalStorage,
                store: "default".to_owned(),
                key: u16_bytes("session"),
                value: u16_bytes("relaxed-val"),
                blob_pipe: None,
                durability: Durability::Relaxed,
            },
        )
        .map_err(|e| e.to_string())?;
    assert!(matches!(put_relaxed, StorageToClient::Ack { .. }));

    let put_strict = client
        .call(
            scope,
            ClientToStorage::Put {
                req_id: req(3)?,
                kind: StoreKind::LocalStorage,
                store: "default".to_owned(),
                key: u16_bytes("token"),
                value: u16_bytes("strict-val"),
                blob_pipe: None,
                durability: Durability::Strict,
            },
        )
        .map_err(|e| e.to_string())?;
    assert!(matches!(put_strict, StorageToClient::Ack { .. }));

    let batch = client
        .call(
            scope,
            ClientToStorage::CommitWriteSet {
                req_id: req(4)?,
                tx_id: tx(1)?,
                kind: StoreKind::LocalStorage,
                store: "default".to_owned(),
                ops: vec![
                    WriteOp::PutInline(KvEntry {
                        key: u16_bytes("k1"),
                        value: u16_bytes("v1"),
                        total_len: 4,
                        is_blob: false,
                    }),
                    WriteOp::PutInline(KvEntry {
                        key: u16_bytes("k2"),
                        value: u16_bytes("v2"),
                        total_len: 4,
                        is_blob: false,
                    }),
                    WriteOp::Delete(u16_bytes("k2")),
                ],
                durability: Durability::Relaxed,
            },
        )
        .map_err(|e| e.to_string())?;
    assert!(matches!(batch, StorageToClient::Ack { .. }));

    let persisted = client
        .call(scope, ClientToStorage::Persist { req_id: req(5)? })
        .map_err(|e| e.to_string())?;
    assert!(matches!(
        persisted,
        StorageToClient::Quota { info, .. } if info.persisted && info.usage_bytes > 0
    ));
    Ok(())
}

fn verify_isolation_and_validation(
    client: &mut StorageProcessClient,
    scope_a: &StorageScopeHeader,
    other_scopes: &[&StorageScopeHeader],
) -> Result<(), String> {
    // Other sites and partitions must not observe scope_a's entries.
    for other in other_scopes {
        let got = client
            .call(
                other,
                ClientToStorage::Get {
                    req_id: req(6)?,
                    kind: StoreKind::LocalStorage,
                    store: "default".to_owned(),
                    key: u16_bytes("token"),
                },
            )
            .map_err(|e| e.to_string())?;
        assert!(matches!(got, StorageToClient::Value { found: false, .. }));
    }

    // Odd-byte UTF-16 payload returns typed InvalidArgument without crashing the child.
    let bad = client
        .call(
            scope_a,
            ClientToStorage::Get {
                req_id: req(7)?,
                kind: StoreKind::LocalStorage,
                store: "default".to_owned(),
                key: vec![1, 2, 3],
            },
        )
        .map_err(|e| e.to_string())?;
    assert!(matches!(
        bad,
        StorageToClient::Failed {
            code: StorageErrorCode::InvalidArgument,
            ..
        }
    ));
    Ok(())
}

/// Reads back every value committed before the kill.
fn expect_committed_values(
    client: &mut StorageProcessClient,
    scope_a: &StorageScopeHeader,
) -> Result<(), String> {
    for (id, k, expected) in [
        (8, "session", "relaxed-val"),
        (9, "token", "strict-val"),
        (10, "k1", "v1"),
    ] {
        let got = client
            .call(
                scope_a,
                ClientToStorage::Get {
                    req_id: req(id)?,
                    kind: StoreKind::LocalStorage,
                    store: "default".to_owned(),
                    key: u16_bytes(k),
                },
            )
            .map_err(|e| e.to_string())?;
        assert_eq!(
            got,
            StorageToClient::Value {
                req_id: req(id)?,
                found: true,
                bytes: u16_bytes(expected),
                total_len: u16_bytes(expected).len() as u64,
                blob_pipe: None,
            }
        );
    }
    Ok(())
}

fn verify_recovery_after_kill(
    client: &mut StorageProcessClient,
    scope_a: &StorageScopeHeader,
    initial_pid: u32,
) -> Result<(), String> {
    let status = Command::new("kill")
        .args(["-9", &initial_pid.to_string()])
        .status()
        .map_err(|e| e.to_string())?;
    assert!(status.success(), "kill -9 failed");

    // `kill` returns before the worker is gone (on Linux it dies through its PID
    // namespace supervisor), so read until the restart is seen: each read must be right.
    let deadline = Instant::now() + Duration::from_secs(5);
    while client.restart_count() == 0 {
        assert!(
            Instant::now() < deadline,
            "storage process was not restarted after SIGKILL"
        );
        expect_committed_values(client, scope_a)?;
    }
    assert_eq!(client.restart_count(), 1);
    assert_ne!(client.child_pid(), initial_pid);

    let scan = client
        .call(
            scope_a,
            ClientToStorage::Scan {
                req_id: req(11)?,
                kind: StoreKind::LocalStorage,
                store: "default".to_owned(),
                start_key: Vec::new(),
                end_key: Vec::new(),
                credit: 16,
            },
        )
        .map_err(|e| e.to_string())?;
    assert!(matches!(
        scan,
        StorageToClient::ScanBatch {
            entries,
            done: true,
            ..
        } if entries.len() == 3
    ));

    let quota = client
        .call(scope_a, ClientToStorage::GetQuota { req_id: req(12)? })
        .map_err(|e| e.to_string())?;
    assert!(matches!(
        quota,
        StorageToClient::Quota { info, .. } if info.persisted && info.usage_bytes > 0
    ));
    Ok(())
}

#[test]
fn storage_process_round_trips_isolates_scopes_and_survives_sigkill() -> Result<(), String> {
    if let Some(target) = std::env::var_os(RENDERER_PROBE_ENV) {
        apply_current_process_sandbox(SandboxProfile::Renderer)
            .map_err(|err| format!("apply renderer sandbox: {err}"))?;
        let denied = matches!(
            std::fs::File::open(target),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied
        );
        if denied {
            return Ok(());
        }
        return Err("renderer sandbox unexpectedly opened storage profile file".to_owned());
    }

    let dir = TempDir::new("restart");
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_ae-storage-proc"));
    let mut client =
        StorageProcessClient::spawn(&exe, &dir.0, 1024 * 1024).map_err(|e| e.to_string())?;
    let initial_pid = client.child_pid();

    let scope_a = StorageScopeHeader::new(
        StoragePartitionId::new(1),
        &site("a.example")?,
        "https://a.example",
        "default",
    )
    .map_err(|e| e.to_string())?;
    let scope_b = StorageScopeHeader::new(
        StoragePartitionId::new(1),
        &site("b.example")?,
        "https://b.example",
        "default",
    )
    .map_err(|e| e.to_string())?;
    let scope_p2 = StorageScopeHeader::new(
        StoragePartitionId::new(2),
        &site("a.example")?,
        "https://a.example",
        "default",
    )
    .map_err(|e| e.to_string())?;

    seed_scope(&mut client, &scope_a)?;
    verify_isolation_and_validation(&mut client, &scope_a, &[&scope_b, &scope_p2])?;
    verify_recovery_after_kill(&mut client, &scope_a, initial_pid)?;
    client.shutdown();
    Ok(())
}

#[test]
fn sandboxed_renderer_cannot_open_storage_profile_file() -> Result<(), String> {
    let dir = TempDir::new("renderer-deny");
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_ae-storage-proc"));
    let mut client =
        StorageProcessClient::spawn(&exe, &dir.0, 1024 * 1024).map_err(|e| e.to_string())?;
    let scope = StorageScopeHeader::new(
        StoragePartitionId::new(1),
        &site("secret.example")?,
        "https://secret.example",
        "default",
    )
    .map_err(|e| e.to_string())?;
    let ack = client
        .call(
            &scope,
            ClientToStorage::Put {
                req_id: req(1)?,
                kind: StoreKind::LocalStorage,
                store: "default".to_owned(),
                key: u16_bytes("k"),
                value: u16_bytes("secret"),
                blob_pipe: None,
                durability: Durability::Strict,
            },
        )
        .map_err(|e| e.to_string())?;
    assert!(matches!(ack, StorageToClient::Ack { .. }));

    let db_file = client.profile_dir().join("registry").join("data.db");
    assert!(db_file.exists(), "expected storage registry data.db");

    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let probe = Command::new(current)
        .args([
            "--exact",
            "storage_process_round_trips_isolates_scopes_and_survives_sigkill",
            "--nocapture",
        ])
        .env(RENDERER_PROBE_ENV, &db_file)
        .output()
        .map_err(|e| e.to_string())?;
    client.shutdown();
    assert!(
        probe.status.success(),
        "renderer probe failed: stdout={} stderr={}",
        String::from_utf8_lossy(&probe.stdout),
        String::from_utf8_lossy(&probe.stderr)
    );
    Ok(())
}

/// Replacing the storage child while writes continue must never let the old
/// and new worker touch the profile directory at the same time. On Linux the
/// spawned child is a PID-namespace supervisor whose real worker exits a
/// moment after it, so merely reaping the child says nothing; the client's
/// restart path waits for the old worker's IPC socket to reach end of file
/// before spawning the successor. If the two overlapped, the successor's
/// readiness handshake would find the durable store still locked and the
/// write after the kill would fail instead of being served by the
/// replacement.
#[cfg(target_os = "linux")]
#[test]
fn replacing_the_storage_child_under_write_load_never_overlaps() -> Result<(), String> {
    let dir = TempDir::new("replace-under-load");
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_ae-storage-proc"));
    let mut client =
        StorageProcessClient::spawn(&exe, &dir.0, 8 * 1024 * 1024).map_err(|e| e.to_string())?;
    let scope = StorageScopeHeader::new(
        StoragePartitionId::new(1),
        &site("load.example")?,
        "https://load.example",
        "default",
    )
    .map_err(|e| e.to_string())?;
    seed_scope(&mut client, &scope)?;

    let mut req_id = 100_u64;
    let mut put = |client: &mut StorageProcessClient, tag: &str| -> Result<(), String> {
        req_id += 1;
        let reply = client
            .call(
                &scope,
                ClientToStorage::Put {
                    req_id: req(req_id)?,
                    kind: StoreKind::LocalStorage,
                    store: "default".to_owned(),
                    key: u16_bytes(tag),
                    value: u16_bytes(&format!("value-{tag}")),
                    blob_pipe: None,
                    durability: Durability::Strict,
                },
            )
            .map_err(|e| format!("put {tag}: {e}"))?;
        if !matches!(reply, StorageToClient::Ack { .. }) {
            return Err(format!("put {tag}: unexpected reply {reply:?}"));
        }
        Ok(())
    };

    for round in 0..6_u32 {
        // Load before the replacement: committed writes the child must fsync.
        for i in 0..4_u32 {
            put(&mut client, &format!("pre-{round}-{i}"))?;
        }
        let doomed_pid = client.child_pid();
        let status = Command::new("kill")
            .args(["-9", &doomed_pid.to_string()])
            .status()
            .map_err(|e| e.to_string())?;
        assert!(status.success(), "kill -9 failed");
        // Write again immediately. `kill` returns while the PID-namespace
        // worker can still be alive; the client's restart must not spawn a
        // successor until the old worker's socket closed, so every one of
        // these writes is served by exactly one healthy child.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match put(&mut client, &format!("post-{round}")) {
                Ok(()) => break,
                Err(err) => {
                    // The write racing the kill may be the one that observes
                    // the crash; the client surfaces it once and restarts.
                    assert!(
                        Instant::now() < deadline,
                        "replacement never served writes in round {round}: {err}"
                    );
                }
            }
        }
        assert_ne!(
            client.child_pid(),
            doomed_pid,
            "round {round} must run on a replacement child"
        );
    }
    assert!(
        client.restart_count() >= 6,
        "every round must have replaced the child"
    );
    client.shutdown();
    Ok(())
}

/// Stops `pid` and its children: on Linux the worker is a child of the process
/// the client spawned.
#[cfg(target_os = "linux")]
fn suspend(pid: u32) -> Result<(), String> {
    let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
        .map_err(|e| e.to_string())?;
    for target in children
        .split_whitespace()
        .chain([pid.to_string().as_str()])
    {
        let status = Command::new("kill")
            .args(["-STOP", target])
            .status()
            .map_err(|e| e.to_string())?;
        assert!(status.success(), "kill -STOP {target} failed");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_storage_child_that_stops_answering_fails_the_call_and_is_replaced() -> Result<(), String> {
    let dir = TempDir::new("unresponsive");
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_ae-storage-proc"));
    let mut client = StorageProcessClient::spawn(&exe, &dir.0, 8 * 1024 * 1024)
        .map_err(|e| e.to_string())?
        .with_call_timeout(Duration::from_secs(2));
    let scope = StorageScopeHeader::new(
        StoragePartitionId::new(1),
        &site("stuck.example")?,
        "https://stuck.example",
        "default",
    )
    .map_err(|e| e.to_string())?;
    seed_scope(&mut client, &scope)?;
    let get = |id| -> Result<ClientToStorage, String> {
        Ok(ClientToStorage::Get {
            req_id: req(id)?,
            kind: StoreKind::LocalStorage,
            store: "default".to_owned(),
            key: u16_bytes("greeting"),
        })
    };
    let stuck = client.child_pid();
    suspend(stuck)?;

    // On a thread of its own, so a client that waits forever fails the test.
    let (sent, received) = std::sync::mpsc::channel();
    let request = get(900)?;
    std::thread::spawn(move || {
        let started = Instant::now();
        let failed = client.call(&scope, request).is_err();
        let _ = sent.send((failed, started.elapsed(), client, scope));
    });
    let (failed, waited, mut client, scope) = received
        .recv_timeout(Duration::from_secs(20))
        .map_err(|_| "the call never returned")?;
    assert!(failed, "a stopped child cannot have answered");
    assert!(waited < Duration::from_secs(12), "waited {waited:?}");

    let reply = client.call(&scope, get(901)?).map_err(|e| e.to_string())?;
    assert!(matches!(reply, StorageToClient::Value { .. }), "{reply:?}");
    assert_ne!(client.child_pid(), stuck);
    client.shutdown();
    Ok(())
}

fn octal_escapes(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    for byte in bytes {
        let _ = write!(out, "\\0{byte:03o}");
    }
    out
}

#[test]
fn a_storage_child_that_will_not_release_its_socket_refuses_a_successor() -> Result<(), String> {
    let dir = TempDir::new("refuse-successor");
    let program = dir.0.join("fake-storage");
    let starts = dir.0.join("starts");
    let holder = dir.0.join("holder");
    let profile = dir.0.join("profile");
    let ack = encode_storage_to_client(StorageToClient::Ack {
        req_id: req(1)?,
        commit_seq: 0,
    })
    .map_err(|err| format!("encode readiness: {err:?}"))?;
    let mut frame = Vec::with_capacity(4 + ack.bytes.len());
    frame.extend_from_slice(&0_u32.to_le_bytes());
    frame.extend_from_slice(&ack.bytes);
    let frame_len = u32::try_from(frame.len()).map_err(|err| err.to_string())?;
    // Readiness travels `send_long`: the frame carries the total message
    // length before the envelope, and the transport prefixes the frame length.
    let mut body = frame_len.to_le_bytes().to_vec();
    body.extend_from_slice(&frame);
    let body_len = u32::try_from(body.len()).map_err(|err| err.to_string())?;
    let mut wire = body_len.to_le_bytes().to_vec();
    wire.extend_from_slice(&body);
    let ready = octal_escapes(&wire);
    std::fs::create_dir_all(&dir.0).map_err(|err| err.to_string())?;
    let script = format!(
        "#!/bin/sh\necho $$ >> '{}'\n( /bin/sleep 30 ) &\necho $! > '{}'\nprintf '%b' '{}' >&3\nexec /bin/sleep 30\n",
        starts.display(),
        holder.display(),
        ready
    );
    std::fs::write(&program, script).map_err(|err| err.to_string())?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))
        .map_err(|err| err.to_string())?;
    let mut client = StorageProcessClient::spawn(&program, &profile, 4 * 1024 * 1024)
        .map_err(|err| err.to_string())?
        .with_call_timeout(Duration::from_millis(150));
    let scope = StorageScopeHeader::new(
        StoragePartitionId::new(1),
        &site("refuse.example")?,
        "https://refuse.example",
        "default",
    )
    .map_err(|err| err.to_string())?;
    let outcome = client.call(&scope, ClientToStorage::Persist { req_id: req(2)? });
    let Err(err) = outcome else {
        return Err("a fake storage child that never answers was treated as replying".to_owned());
    };
    let refused = matches!(
        &err,
        KernelError::ProtocolViolation(message) if message.contains("replacement deadline")
    );
    assert!(refused, "unexpected error: {err:?}");
    assert_eq!(client.restart_count(), 0, "a successor was counted");
    let launches = std::fs::read_to_string(&starts)
        .map_err(|err| err.to_string())?
        .lines()
        .count();
    assert_eq!(launches, 1, "a second storage child was spawned");
    let keeper = std::fs::read_to_string(&holder)
        .map_err(|err| err.to_string())?
        .trim()
        .to_owned();
    let _ = Command::new("kill").args(["-9", &keeper]).status();
    Ok(())
}
#[test]
fn an_oversized_database_batch_does_not_restart_the_storage_process() -> Result<(), String> {
    let dir = TempDir::new("oversize");
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_ae-storage-proc"));
    let mut client =
        StorageProcessClient::spawn(&exe, &dir.0, 1024 * 1024).map_err(|e| e.to_string())?;
    let initial_pid = client.child_pid();
    let scope = StorageScopeHeader::new(
        StoragePartitionId::new(1),
        &site("a.example")?,
        "https://a.example",
        "default",
    )
    .map_err(|e| e.to_string())?;
    let too_large = vec![0u8; MAX_IDB_BATCH_BYTES + 1];
    assert!(client.idb_step(&scope, 7, too_large).is_err());
    assert_eq!(client.restart_count(), 0);
    assert_eq!(client.child_pid(), initial_pid);
    let (_events, more) = client
        .idb_step(&scope, 7, Vec::new())
        .map_err(|e| e.to_string())?;
    assert!(!more);
    client.shutdown();
    Ok(())
}
