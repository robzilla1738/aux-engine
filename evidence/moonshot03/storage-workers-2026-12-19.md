# N14 storage and workers lane — 2026-12-19

Base: `main` at `37cdbae5832437dcace1067430203fe1e0dda9bb` (working tree had other lanes' edits outside
this lane; none were touched). Write scope: `crates/ae-storage/**`, `crates/ae-storage-kv/**`,
`crates/ae-workers/**`, `evidence/moonshot03/**`. No commits made.

## 1. Capability inventory (before this lane's changes)

### `ae-storage-kv` (6 tests before, 11 after)

| Capability | Implemented? | Tests | Gaps |
|---|---|---|---|
| Immutable B+ tree with Arc copy-on-write path copies | Yes | `scans_stay_ordered_across_splits_merges_and_replacement`, `snapshots_of_one_revision_do_not_alias_mutable_bytes` | No persistence/format versioning; node fanout fixed at 32 |
| MVCC snapshots + overlay transactions + stale-dirty conflict detection | Yes | `snapshot_reads_overlay_writes_and_commit_publishes`, `stale_dirty_commit_conflicts_and_clean_commit_does_not`, `byte_counter_tracks_replacement_and_missing_delete_does_not_copy` | Transactions are single-threaded owned overlays; no GC of old nodes needed because Arc |
| CoW fork shares root/leaves until write | Yes | `fork_of_a_large_tree_does_not_copy_every_leaf` (< 5 fresh leaf pointers) | No wall-clock `< 1 ms` assertion; no committed throughput model test exists in crate (see §4) |
| Ordered range scans (`Bound` included/excluded/unbounded) | Yes | `scans_stay_ordered_across_splits_merges_and_replacement` | No reverse iterator (callers collect and select) |
| Durable revision store | Before: only `ae-storage::DurablePartition` full-image rewrite. After: `DurableStore` in `ae-storage-kv` with checksummed WAL frames | New `durable::tests` (5) | No group commit / mmap; WAL diff is O(tree scan) per commit |
| Transaction recovery + interrupted-txn atomicity | Before: no log; uncommitted overlay dropped, torn `*.tmp` ignored. After: torn/CRC-bad tail frame ignored and truncated; failed append restores previous in-memory revision | `commits_replay_in_order_and_interrupted_transactions_leave_no_frame`, `torn_tail_frame_is_discarded_and_next_commit_continues`, `corrupt_frame_checksum_is_treated_as_torn_tail` | No explicit crash-injection during `write_all`; partial write covered by truncation test |
| Compaction | Before: `DurablePartition` rewrote all pairs and removed old `rev-*` files. After: `DurableStore::compact` writes checksummed snapshot, atomically renames, fsyncs directory, truncates WAL; replay skips frames `<=` snapshot revision | `compaction_shrinks_the_log_and_is_idempotent_across_crash_windows`, `damaged_snapshot_and_revision_gaps_are_corrupt` | No background/threshold-triggered compaction |

### `ae-storage` (48 tests before, 55 after)

| Capability | Implemented? | Tests | Gaps |
|---|---|---|---|
| Partition key space, quota cap, snapshots, read-only overlays | Yes; quota is hard cap and failure leaves overlay unchanged. After: `StorageManager` shared-quota LRU eviction of non-persisted origins, `persist`, `estimate`, `clear_origin`; `Partition::evict` | `records_indexes_quota_and_snapshot_isolation`, new `quota::tests` (3: LRU eviction/persisted, clear/estimate, stale conflict before eviction) | Eviction uses logical clock not real usage/pressure signals; no `navigator.storage` JS binding in this crate |
| Durable partition (`DurablePartition`) | Yes: checksummed full snapshot per commit, atomic head rename, fsync, ignores `*.tmp`, corrupt head/image rejected | `committed_records_survive_reopen_and_uncommitted_ones_do_not` | Still full-image rewrite per commit (not WAL; `DurableStore` is the log-based option); not wired to runtime |
| IndexedDB catalog: databases, versions, stores, indexes | Yes: create/delete db/store/index, versions, unique index check, explicit index keys | 4 `idb::tests`, `key_ranges_versions_and_catalog_mutations_round_trip`, `invalid_versions_and_missing_catalog_entries_are_rejected` | No autoIncrement/key generator, key paths, multiEntry, Blob/File values, async request event queue; index keys explicit rather than extracted from value |
| IndexedDB transactions + versionchange | Yes: read-only/read-write/versionchange, scope checks, abort/commit, dirty conflict; after: open-connection tracking blocks `upgrade`/`delete_database`; `clear`, `keys`/getAllKeys | `transaction_scope_commit_and_abort_control_visibility`, `versionchange_creates_upgrades_and_rolls_back`, new `open_connections_block_upgrade_and_delete_until_closed`, `clear_keys_advance_and_cursor_mutation_keep_indexes_consistent` | No per-store transaction scheduling/serialization queue; blocked upgrade returns error instead of firing `blocked` event/waiting; no `versionchange` event on existing connections |
| IndexedDB key ranges | Yes: only/lowerBound/upperBound/bound with open edges, invalid range rejection | 2 `idb_range::tests` | Keys are raw bytes assumed pre-encoded in IndexedDB type order; no JS `IDBKey` comparator/type validation |
| IndexedDB cursors | Yes: store/index, Next/Prev/NextUnique/PrevUnique, live overlay visibility. After: `advance(count)`, `delete_current`, `update_current` | 2 `idb_cursor::tests`, `store_cursor_walks_a_range_sees_new_writes_and_stops`, `index_cursor_orders_and_filters_by_index_key`, `index_cursor_unique_directions_skip_later_records`, new cursor mutation test | No index-cursor delete/update, no key-only cursor, no cursor continue/advance request events; cursor step re-reads full range (O(n) per step) |
| IndexedDB structured clone values | Yes: `put_structured`/`get_structured` encode clone graph; cycles/shared buffers/transfer covered in `clone.rs` | `structured_record_round_trips_through_the_store`, 3 `clone::tests` | `SharedArrayBuffer` is currently listed as `UncloneableKind::SharedArrayBuffer` (roadmap prose says shared buffers; the crate rejects SAB; only shared `ArrayBuffer` identity is covered); no Blob/File/ImageData/MessagePort in clone |
| OPFS file map + quota + sync handle lock | Yes: create dirs, write/read with holes, remove, open/close sync handle busy lock, quota atomic. After: `list_dir`, `stat`, `size_sync`, `truncate_sync`, `flush_sync`, snapshot list_dir/stat | `files_pad_holes_and_quota_keeps_the_previous_bytes`, new `directory_listing_stat_and_sync_truncate_follow_file_system_rules` | No WritableStream/FileSystemWritableFileStream, no move/copy/rename, `flush_sync` is semantic validation only (durability is partition commit), no OPFS in JS bridge |
| Cache API | Yes: exact method+URL put/match/delete with request/response bytes and partition quota. After: per-cache quota `cache_put_with_quota`, `cache_usage`, `cache_keys`, `cache_clear`, snapshot usage/keys | `cache_keeps_request_and_response_bytes_or_rejects_quota`, new `cache_quota_usage_keys_and_clear_are_exact` | No Vary, `ignoreSearch`, query normalization, `CacheStorage` cache-name registry (`open/has/delete/keys`), `add/addAll`, matchAll ordering semantics beyond key order |
| Web Storage (local/session) | Yes: exact UTF-16 keys/values, ordered map, copy session area, per-area quota, event-ready snapshots | 5 `web_storage::tests` | Runtime-owned origin isolation/events; no JS `Storage` object here |
| WebCrypto primitives | Yes: SHA-1/256/384/512, HMAC, HKDF, PBKDF2, AES-GCM (all tag lengths, arbitrary IVs), AES-CBC, AES-CTR, AES-KW, Ed25519, X25519, ECDSA P-256, RSA-OAEP/PSS/generate/JWK helpers | 15 `crypto` tests + 2 `crypto::ec` + 1 `crypto::rsa` (NIST/RFC/Wycheproof vectors) | Typed Rust primitives only; WebIDL normalization/key usages/JS exception mapping live elsewhere (`ae-js-vm`); no AES-KWP (RFC 5649); RSA only OAEP-SHA256 and PSS/generation helpers per module docs |
| WebAuthn ceremony | Yes: software test authenticator create/get, attestation/assertion verify, counter replay rejection | 2 `webauthn::tests` | Not platform dialog/CTAP/CBOR; algorithm/credential options limited to P-256 ES256 |
| FedCM | Yes: provider registration, Required/Optional/Silent mediation, single-grant rule, preventSilentAccess/disconnect | 2 `fedcm::tests` | No network/config fetch; embedder supplies accounts/choices |
| Device grants | Yes: geolocation, clipboard read/write, wake lock, share, badging behind grant/deny/prompt | `device_data_stays_hidden_until_the_embedder_grants` | Absent as noted in roadmap: camera, mic, screen capture, file picker, WebHID/USB/Serial/Bluetooth/MIDI/Gamepad/Window Management/EyeDropper; no JS bindings |

### `ae-workers` (4 tests before, 8 after)

| Capability | Implemented? | Tests | Gaps |
|---|---|---|---|
| Dedicated worker bidirectional queue + close | Yes: ordered queues, close stops posts but drains queued. After: `terminate` discards queues; structured-clone postMessage with transfer (`post_clone_to_worker/page`, `recv_clone_*`) | `dedicated_queues_stay_ordered_and_separate`, new `dedicated_clone_transfer_detaches_source_and_terminate_discards_queues` | No OS thread/JS realm/event loop; no `MessageEvent` source/ports metadata; raw bytes API and clone API share one queue/bytes encoding (don't mix) |
| Shared worker routing + broadcast | Yes: client ids, inbox `(client, body)`, per-client queues, broadcast copy. After: `disconnect` drops client queue, `terminate`, clone-from-client/to-client | `shared_inbox_is_ordered_and_broadcast_copies`, new `shared_clone_transfer_disconnect_and_terminate_close_queues` | No named SharedWorker registry, no port transfer/entanglement, no worker-to-all clone broadcast helper |
| Service worker registration/claim/intercept | Yes: scope matching, activate, claim existing in-scope clients, record/intercept exact method+URL. After: lifecycle `Installing`->(`Installed`/`Activating`->`Activated`)/`Redundant`, `start_activating`, `finish_activate`, `skip_waiting`, `unregister`; postMessage to worker/client with transfer; intercept requires Activated | `claim_after_activate_intercepts_only_claimed_clients`, new `lifecycle_messaging_transfer_and_unregister_follow_service_worker_steps` | No separate installing/waiting registration objects or update process; no fetch event/respondWith stream, no navigation preload, no registration storage; unregister clears clients instead of keeping client list |
| Worklet frame clock + message port | Yes: integer deadline `origin + n*1e9/hz`, late wake skipped-frame accounting. After: `close`/`terminate` drop inbox, `post_clone` with transfer, `WorkletFrame::decode_clone_message` | `poll_waits_for_the_deadline_and_counts_skipped_frames`, new `worklet_clone_transfer_and_terminate_drop_the_inbox` | No separate AudioWorklet/PaintWorklet/AnimationWorklet global types or render-quantum coupling; no `currentFrame`/`currentTime` fields |
| Structured clone transfer in worker messages | Before: only `ae-storage` clone primitive. After: workers use it for all clone postMessage paths (HTML §9.5 + §10) | Included in the new workers tests | No transferable `MessagePort`/`ReadableStream`/`ImageBitmap`, no SharedArrayBuffer (rejected by clone), no JS event dispatch |

## 2. WPT adapter measurement

- `crates/ae-testing/src/bin` has `wpt_dom_runner`, `wpt_reftest_runner`, `wpt_wasm_runner`,
  `wpt_idlharness_runner` (plus non-WPT runners). There is **no** IndexedDB adapter, **no**
  service-workers adapter, and **no** functional Streams adapter. `crates/ae-testing/idlharness/`
  has 14 selected `.idlharness.*.js` files; only `streams.idlharness.any.js` targets one of the
  N14 suites. `crates/ae-shell-headless` has no IndexedDB/service-workers/streams adapter either
  (its WPT references are render/font/SVG asset fixtures).
- The corpus contains `.corpora/wpt/IndexedDB/idlharness.any.js`,
  `.corpora/wpt/service-workers/idlharness.https.any.js`, and
  `.corpora/wpt/streams/idlharness.any.js`, but the first two are not selected or adapted.
- Ran the existing generic idlharness sample (not a functional conformance charger):

  ```
  ./target/debug/wpt_idlharness_runner \
    --tests crates/ae-testing/idlharness/streams.idlharness.any.js \
    --corpus-root .corpora/wpt --out <tmp>/streams-idlharness.json
  ```

  Result: **1 file selected, 1 executed, 153 subtests: 107 PASS, 46 FAIL, 0 ERROR,
  0 UNSUPPORTED, 0 missing interfaces**. Failures are IDL surface mismatches (e.g. stream
  attributes reported non-enumerable, missing BYOB/ByteStream interface objects, `pipeTo`
  throwing `Illegal invocation` instead of rejecting). This runner exercises the JS bridge/IDL,
  not these Rust crates, and is reported only as the available adapter sample. No fake WPT pass
  rate is claimed for IndexedDB or service-workers.

## 3. Implemented gaps and spec citations

- `ae-storage-kv/src/durable.rs` (new): `DurableStore` checksummed WAL (`create`, `open`,
  `commit`, `compact`, `snapshot`, `transaction`, `wal_bytes`, `snapshot_bytes`).
  Spec: Aux Engine SPEC §17; W3C `IndexedDB` 3.0 §3.3.1 (`durability` "strict" flush). Recovery
  discards incomplete/CRC-invalid tail frames; revision gap is `Corrupt`; failed append restores
  previous revision; compaction snapshot rename is atomic and replay skips frames already covered
  by the snapshot.
- `ae-storage/src/quota.rs` (new): `StorageManager` shared quota, deterministic LRU eviction of
  best-effort origins, persisted exemption, `estimate`, `persist`, `clear_origin`.
  Spec: Storage Standard §4 (usage/quota estimate) and §5 (best-effort eviction, persisted
  storage). `Partition::evict` in `lib.rs`.
- `ae-storage/src/cache.rs`: `cache_put_with_quota`, `cache_usage`, `cache_keys`, `cache_clear`,
  `CacheKey`. Spec: WHATWG Service Workers §5.2/§5.4 (Cache API) + Storage Standard §4.
- `ae-storage/src/opfs.rs`: `OpfsEntry`, `OpfsStat`, `list_dir`, `stat`, `size_sync`,
  `truncate_sync`, `flush_sync`, snapshot `list_dir`/`stat`. Spec: File System Standard §3.2/§3.3
  (`FileSystemDirectoryHandle.entries`, `FileSystemSyncAccessHandle.getSize/truncate/flush`).
- `ae-storage/src/idb.rs`, `idb_tx.rs`, `lib.rs`: `clear_store`/`clear`, `record_keys`/`keys`
  (`getAllKeys`), `advance` (`IDBCursor.advance`), `delete_current` (`IDBCursor.delete`),
  `update_current` (`IDBCursor.update`), open-connection tracking blocking `upgrade` and
  `delete_database`. Spec: W3C `IndexedDB` 3.0 §3.2.4, §3.4.4, §3.6.7, §3.6.8, §3.6.10.
- `ae-workers`: structured-clone postMessage + transfer helper (`message.rs`, dependency on
  `ae-storage`): dedicated/shared/service/worklet clone posts with source buffer detach; dedicated
  and shared `terminate`, shared `disconnect`, service lifecycle (`Activating`, `Redundant`,
  `start_activating`, `finish_activate`, `skip_waiting`, `unregister`, postMessage to worker and
  client), worklet `close`/`terminate`/`post_clone`.
  Spec: HTML §9.5 (structured clone/transfer), §10.2 (dedicated workers), §10.4 (shared workers),
  §10.5 (worklets); Service Workers §4.2 lifecycle, §4.4.1 `skipWaiting`, §4.5 `unregister`,
  §6.4 `Client.postMessage`.

## 4. `ae-storage-kv` throughput model and CoW fork re-verification

- CoW fork semantics test `fork_of_a_large_tree_does_not_copy_every_leaf` passed: on a 4,000-key
  tree (`> 64` leaves), forking shares every leaf pointer, one edit copies `< 4` fresh leaves,
  and the parent overlay remains unchanged.
- There is **no** in-crate throughput model test or benchmark harness in `ae-storage-kv` (none in
  history either). `crates/ae-storage/src/lib.rs` explicitly states the crate is not a WPT run
  and does not claim IndexedDB throughput against Chromium, and the roadmap's `< 1 ms` fork
  acceptance has no timing test in these crates. Re-verified what exists; did not fabricate a
  throughput number.

## 5. Verification

All commands below use an isolated target dir (`CARGO_TARGET_DIR=/Volumes/1TB/aux-engine/target-lane-storage`)
because concurrent lanes were holding the shared `target` lock.

- `cargo fmt -p ae-storage -p ae-storage-kv -p ae-workers` — clean. `cargo fmt --all -- --check`
  reports pre-existing unformatted files in other crates (e.g. `ae-a11y/src/name.rs`); left untouched
  because they are outside this lane's write scope.
- `cargo clippy -p ae-storage -p ae-storage-kv -p ae-workers --all-targets -- -D warnings` — green.
- `cargo test -p ae-storage-kv -p ae-storage -p ae-workers`:
  - before: 58 tests (48 `ae-storage`, 6 `ae-storage-kv`, 4 `ae-workers`)
  - after: **74 tests passed, 0 failed** — `ae-storage` **55**, `ae-storage-kv` **11**,
    `ae-workers` **8**; 0 doc/integration tests in these crates.
- `Cargo.lock` has one mechanical 3-line delta: `ae-workers` now lists the existing workspace
  path dependency `ae-storage` for structured clone/transfer. Root lockfile ownership belongs to
  the Integrator; flagging here for merge accounting.

## 6. Asks outside this lane

None required for compilation or tests. To expose the new primitives to web content, follow-up
wiring in `ae-runtime`/`ae-js-vm` is still needed (not edited here): `navigator.storage.estimate`/
`persist`/eviction binding, OPFS directory listing/sync truncate/size/flush bindings, IndexedDB
`clear`/`getAllKeys`/`cursor.advance`/`delete`/`update` request events, and worker `postMessage`
bridge to these clone/terminate/lifecycle methods.
