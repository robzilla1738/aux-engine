//! Cold `AgentStore` snapshot/restore, per-session resource budgets,
//! deterministic virtual time + seeded PRNG, and 100% bit-identical session
//! record/replay (`SPEC.md §22.5, §22.8, §22.9`).

use std::collections::BTreeMap;
use std::fmt;

use ae_a11y::{Attribute, Snapshot, SnapshotNode};
use ae_storage_kv::KeyRange;

use crate::fork::{AgentStore, EphemeralFork};
use crate::quiescence::Quiescence;
use crate::som::NodeRef;
use crate::tree::{SemanticNode, semantic_tree};

const SNAPSHOT_MAGIC: &[u8; 8] = b"AEAGSNAP";
const RECORDING_MAGIC: &[u8; 8] = b"AEAGRECP";

/// Embedder-configurable per-session resource budget (`SPEC.md §22.9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceBudget {
    /// Maximum agent events/steps allowed in the session.
    pub max_steps: u64,
    /// Maximum virtual elapsed time in milliseconds.
    pub max_virtual_ms: u64,
    /// Maximum committed + staged store payload bytes.
    pub max_store_bytes: u64,
    /// Maximum cumulative recorded network response bytes.
    pub max_network_bytes: u64,
}

impl Default for ResourceBudget {
    /// Generous default budget (`SPEC.md §22.9`: never silently caps normal host workloads).
    fn default() -> Self {
        Self {
            max_steps: 1_000_000,
            max_virtual_ms: 86_400_000,
            max_store_bytes: 512 * 1024 * 1024,
            max_network_bytes: 1024 * 1024 * 1024,
        }
    }
}

/// Cumulative resource usage tracked by [`AgentSessionRunner`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BudgetUsage {
    /// Executed event count.
    pub steps: u64,
    /// Virtual elapsed time in milliseconds.
    pub virtual_ms: u64,
    /// Current committed store bytes.
    pub store_bytes: u64,
    /// Cumulative network payload bytes delivered.
    pub network_bytes: u64,
}

/// Deterministic virtual monotonic clock (`SPEC.md §22.8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeterministicClock {
    now_ms: u64,
}

impl DeterministicClock {
    /// Starts virtual time at `epoch_ms`.
    #[must_use]
    pub const fn new(epoch_ms: u64) -> Self {
        Self { now_ms: epoch_ms }
    }

    /// Current virtual timestamp in milliseconds.
    #[must_use]
    pub const fn now_ms(self) -> u64 {
        self.now_ms
    }

    /// Advances virtual time by `delta_ms` without overflow.
    pub fn advance(&mut self, delta_ms: u64) {
        self.now_ms = self.now_ms.saturating_add(delta_ms);
    }
}

/// Deterministic `SplitMix64` PRNG used exclusively in deterministic replay mode
/// (`SPEC.md §22.8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    /// Initializes a deterministic PRNG stream from `seed`.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Internal 64-bit state word.
    #[must_use]
    pub const fn state(self) -> u64 {
        self.state
    }

    /// Draws the next deterministic `u64` value.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// User/agent interaction kind recorded in a deterministic trace (`SPEC.md §22.3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionKind {
    /// Single click on target.
    Click,
    /// Double click on target.
    DoubleClick,
    /// Hover pointer over target.
    Hover,
    /// Type or fill text into target.
    Fill {
        /// UTF-8 input text.
        text: String,
    },
    /// Press a named key (e.g. `"Enter"`, `"Tab"`).
    Key {
        /// Key identifier.
        key: String,
    },
    /// Scroll target to `(scroll_x, scroll_y)`.
    Scroll {
        /// Horizontal scroll offset.
        scroll_x: i32,
        /// Vertical scroll offset.
        scroll_y: i32,
    },
}

/// One boundary event captured for deterministic session record/replay (`SPEC.md §22.8`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    /// Advance virtual time by `delta_ms`.
    AdvanceClock {
        /// Milliseconds to advance.
        delta_ms: u64,
    },
    /// Draw one deterministic random word.
    DrawRandom,
    /// Deliver a deterministic network response into the session log.
    NetworkResponse {
        /// Monotonic request ID.
        request_id: u64,
        /// HTTP status code.
        status: u16,
        /// Raw response payload bytes.
        body: Vec<u8>,
    },
    /// Execute a quiescent UI action targeting `target`.
    PerformAction {
        /// Generation-stamped target node.
        target: NodeRef,
        /// Action payload.
        kind: ActionKind,
    },
    /// Write `key -> value` into the active ephemeral `CoW` store fork (opening one if needed).
    ForkWrite {
        /// Raw key bytes.
        key: Vec<u8>,
        /// Raw value bytes.
        value: Vec<u8>,
    },
    /// Commit the active ephemeral `CoW` fork to the session's [`AgentStore`].
    CommitFork,
    /// Discard the active ephemeral `CoW` fork without mutating committed storage.
    DiscardFork,
    /// Observe a new DOM/accessibility snapshot at the current step.
    ObserveSnapshot {
        /// Snapshot nodes in insertion order.
        nodes: Vec<SnapshotNode>,
    },
}

/// Self-contained deterministic recording of an agent/browsing session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecording {
    /// Initial virtual clock timestamp (`epoch_ms`).
    pub initial_clock_ms: u64,
    /// Initial PRNG seed.
    pub rng_seed: u64,
    /// Cold snapshot of the initial [`AgentStore`] state before event `0`.
    pub initial_store_blob: Vec<u8>,
    /// Ordered boundary events.
    pub events: Vec<AgentEvent>,
    /// Per-step 64-bit state digest after each event (`events.len()` entries).
    pub step_digests: Vec<u64>,
    /// Final 64-bit state digest after all events complete.
    pub final_digest: u64,
}

/// Errors surfaced by cold snapshot serialization, budget checks, or replay verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayError {
    /// Binary snapshot or recording blob was truncated, corrupt, or failed checksum verification.
    CorruptBlob {
        /// Explanation of the format violation.
        reason: String,
    },
    /// A [`ResourceBudget`] limit would be exceeded.
    BudgetExceeded {
        /// Which budget dimension tripped (`"steps"`, `"virtual_ms"`, `"store_bytes"`, `"network_bytes"`).
        dimension: &'static str,
        /// Attempted value.
        attempted: u64,
        /// Configured maximum.
        limit: u64,
    },
    /// Underlying store or snapshot validation failed.
    StateError {
        /// Error detail.
        reason: String,
    },
    /// Replay diverged from the recorded per-step or final digest.
    DigestMismatch {
        /// 0-based event index where divergence occurred.
        step: usize,
        /// Recorded digest.
        expected: u64,
        /// Replayed digest.
        actual: u64,
    },
}

impl fmt::Display for ReplayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CorruptBlob { reason } => write!(formatter, "corrupt agent blob: {reason}"),
            Self::BudgetExceeded {
                dimension,
                attempted,
                limit,
            } => write!(
                formatter,
                "agent resource budget '{dimension}' exceeded: {attempted} > {limit}"
            ),
            Self::StateError { reason } => write!(formatter, "agent state error: {reason}"),
            Self::DigestMismatch {
                step,
                expected,
                actual,
            } => write!(
                formatter,
                "replay digest mismatch at step {step}: expected 0x{expected:016x}, got 0x{actual:016x}"
            ),
        }
    }
}

impl std::error::Error for ReplayError {}

/// Serializes an [`AgentStore`]'s committed state into a checksummed cold
/// snapshot blob (`SPEC.md §22.5`).
#[must_use]
pub fn serialize_store_cold(store: &AgentStore) -> Vec<u8> {
    let snap = store.snapshot();
    let pairs: Vec<(Vec<u8>, Vec<u8>)> = snap.scan(&KeyRange::all()).collect();
    let mut out = Vec::new();
    out.extend_from_slice(SNAPSHOT_MAGIC);
    push_u64(&mut out, store.revision());
    push_u64(&mut out, pairs.len() as u64);
    for (k, v) in &pairs {
        push_bytes(&mut out, k);
        push_bytes(&mut out, v);
    }
    let checksum = fnv1a64(&out);
    push_u64(&mut out, checksum);
    out
}

/// Restores an [`AgentStore`] from a blob produced by [`serialize_store_cold`].
///
/// # Errors
/// Returns [`ReplayError::CorruptBlob`] if magic bytes, lengths, or checksum fail.
pub fn restore_store_cold(blob: &[u8]) -> Result<AgentStore, ReplayError> {
    if blob.len() < 32 || &blob[..8] != SNAPSHOT_MAGIC {
        return Err(ReplayError::CorruptBlob {
            reason: "missing AEAGSNAP header".to_owned(),
        });
    }
    let (body, tag_bytes) = blob.split_at(blob.len() - 8);
    let mut tag_cur = Cursor::new(tag_bytes);
    let expected_tag = tag_cur.read_u64()?;
    if fnv1a64(body) != expected_tag {
        return Err(ReplayError::CorruptBlob {
            reason: "cold snapshot checksum mismatch".to_owned(),
        });
    }
    let mut cur = Cursor::new(&body[8..]);
    let target_rev = cur.read_u64()?;
    let count = usize::try_from(cur.read_u64()?).map_err(|_| ReplayError::CorruptBlob {
        reason: "entry count overflow".to_owned(),
    })?;
    let mut pairs = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let k = cur.read_bytes()?;
        let v = cur.read_bytes()?;
        pairs.push((k, v));
    }
    if !cur.is_empty() {
        return Err(ReplayError::CorruptBlob {
            reason: "trailing bytes in cold snapshot".to_owned(),
        });
    }
    if target_rev == 0 && !pairs.is_empty() {
        return Err(ReplayError::CorruptBlob {
            reason: "revision 0 snapshot cannot contain entries".to_owned(),
        });
    }
    let mut store = AgentStore::new();
    if !pairs.is_empty() {
        let mut fork = store.fork_ephemeral();
        for (k, v) in &pairs {
            fork.insert(k, v).map_err(|e| ReplayError::StateError {
                reason: e.to_string(),
            })?;
        }
        store.commit(fork).map_err(|e| ReplayError::StateError {
            reason: e.to_string(),
        })?;
    }
    while store.revision() < target_rev {
        let fork = store.fork_ephemeral();
        store.commit(fork).map_err(|e| ReplayError::StateError {
            reason: e.to_string(),
        })?;
    }
    Ok(store)
}

impl SessionRecording {
    /// Serializes this recording into a self-contained checksummed byte vector.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(RECORDING_MAGIC);
        push_u64(&mut out, self.initial_clock_ms);
        push_u64(&mut out, self.rng_seed);
        push_bytes(&mut out, &self.initial_store_blob);
        push_u64(&mut out, self.events.len() as u64);
        for ev in &self.events {
            encode_event(&mut out, ev);
        }
        push_u64(&mut out, self.step_digests.len() as u64);
        for &digest in &self.step_digests {
            push_u64(&mut out, digest);
        }
        push_u64(&mut out, self.final_digest);
        let tag = fnv1a64(&out);
        push_u64(&mut out, tag);
        out
    }

    /// Decodes and checksum-verifies a [`SessionRecording`] from bytes.
    ///
    /// # Errors
    /// Returns [`ReplayError::CorruptBlob`] on any truncation, bad tag, or checksum mismatch.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ReplayError> {
        if bytes.len() < 40 || &bytes[..8] != RECORDING_MAGIC {
            return Err(ReplayError::CorruptBlob {
                reason: "missing AEAGRECP header".to_owned(),
            });
        }
        let (body, tag_slice) = bytes.split_at(bytes.len() - 8);
        let expected_tag = Cursor::new(tag_slice).read_u64()?;
        if fnv1a64(body) != expected_tag {
            return Err(ReplayError::CorruptBlob {
                reason: "recording checksum mismatch".to_owned(),
            });
        }
        let mut cur = Cursor::new(&body[8..]);
        let initial_clock_ms = cur.read_u64()?;
        let rng_seed = cur.read_u64()?;
        let initial_store_blob = cur.read_bytes()?;
        let ev_count = usize::try_from(cur.read_u64()?).map_err(|_| ReplayError::CorruptBlob {
            reason: "event count overflow".to_owned(),
        })?;
        let mut events = Vec::with_capacity(ev_count.min(4096));
        for _ in 0..ev_count {
            events.push(decode_event(&mut cur)?);
        }
        let digest_count =
            usize::try_from(cur.read_u64()?).map_err(|_| ReplayError::CorruptBlob {
                reason: "digest count overflow".to_owned(),
            })?;
        if digest_count != ev_count {
            return Err(ReplayError::CorruptBlob {
                reason: "step_digests length does not match events length".to_owned(),
            });
        }
        let mut step_digests = Vec::with_capacity(digest_count);
        for _ in 0..digest_count {
            step_digests.push(cur.read_u64()?);
        }
        let final_digest = cur.read_u64()?;
        if !cur.is_empty() {
            return Err(ReplayError::CorruptBlob {
                reason: "trailing bytes in recording".to_owned(),
            });
        }
        Ok(Self {
            initial_clock_ms,
            rng_seed,
            initial_store_blob,
            events,
            step_digests,
            final_digest,
        })
    }
}

/// Deterministic session executor supporting live recording and bit-exact replay.
#[derive(Debug)]
pub struct AgentSessionRunner {
    clock: DeterministicClock,
    rng: DeterministicRng,
    initial_clock_ms: u64,
    rng_seed: u64,
    initial_store_blob: Vec<u8>,
    store: AgentStore,
    active_fork: Option<EphemeralFork>,
    quiescence: Quiescence,
    budget: ResourceBudget,
    usage: BudgetUsage,
    network_cache: BTreeMap<u64, (u16, Vec<u8>)>,
    last_tree: Vec<SemanticNode>,
    last_random: u64,
    events: Vec<AgentEvent>,
    step_digests: Vec<u64>,
}

impl AgentSessionRunner {
    /// Creates a new deterministic session runner from `initial_clock_ms`,
    /// `rng_seed`, `store`, and `budget`.
    #[must_use]
    pub fn new(
        initial_clock_ms: u64,
        rng_seed: u64,
        store: AgentStore,
        budget: ResourceBudget,
    ) -> Self {
        let initial_store_blob = serialize_store_cold(&store);
        let store_bytes = store.snapshot().bytes();
        Self {
            clock: DeterministicClock::new(initial_clock_ms),
            rng: DeterministicRng::new(rng_seed),
            initial_clock_ms,
            rng_seed,
            initial_store_blob,
            store,
            active_fork: None,
            quiescence: Quiescence::new(),
            budget,
            usage: BudgetUsage {
                steps: 0,
                virtual_ms: 0,
                store_bytes,
                network_bytes: 0,
            },
            network_cache: BTreeMap::new(),
            last_tree: Vec::new(),
            last_random: 0,
            events: Vec::new(),
            step_digests: Vec::new(),
        }
    }

    /// Current virtual timestamp in milliseconds.
    #[must_use]
    pub const fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// Most recent PRNG draw.
    #[must_use]
    pub const fn last_random(&self) -> u64 {
        self.last_random
    }

    /// Reference to the session's [`AgentStore`].
    #[must_use]
    pub const fn store(&self) -> &AgentStore {
        &self.store
    }

    /// Most recently observed semantic tree.
    #[must_use]
    pub fn semantic_tree(&self) -> &[SemanticNode] {
        &self.last_tree
    }

    /// Current resource usage counters.
    #[must_use]
    pub const fn usage(&self) -> BudgetUsage {
        self.usage
    }

    /// Applies one [`AgentEvent`], enforcing [`ResourceBudget`] and recording its
    /// post-step state digest.
    ///
    /// # Errors
    /// Returns [`ReplayError::BudgetExceeded`] or [`ReplayError::StateError`].
    pub fn apply(&mut self, event: AgentEvent) -> Result<u64, ReplayError> {
        let next_steps = self.usage.steps.saturating_add(1);
        if next_steps > self.budget.max_steps {
            return Err(ReplayError::BudgetExceeded {
                dimension: "steps",
                attempted: next_steps,
                limit: self.budget.max_steps,
            });
        }
        self.execute_event(&event)?;
        self.usage.steps = next_steps;
        let digest = self.state_digest();
        self.events.push(event);
        self.step_digests.push(digest);
        Ok(digest)
    }

    /// Finalizes and returns the [`SessionRecording`] captured so far.
    #[must_use]
    pub fn finish_recording(&self) -> SessionRecording {
        SessionRecording {
            initial_clock_ms: self.initial_clock_ms,
            rng_seed: self.rng_seed,
            initial_store_blob: self.initial_store_blob.clone(),
            events: self.events.clone(),
            step_digests: self.step_digests.clone(),
            final_digest: self.state_digest(),
        }
    }

    /// Replays `recording` from scratch under `budget`, verifying every per-step
    /// and final 64-bit state digest bit-for-bit.
    ///
    /// # Errors
    /// Returns [`ReplayError::DigestMismatch`] on any state divergence.
    pub fn replay(
        recording: &SessionRecording,
        budget: ResourceBudget,
    ) -> Result<Self, ReplayError> {
        let initial_store = restore_store_cold(&recording.initial_store_blob)?;
        let mut runner = Self::new(
            recording.initial_clock_ms,
            recording.rng_seed,
            initial_store,
            budget,
        );
        if recording.events.len() != recording.step_digests.len() {
            return Err(ReplayError::CorruptBlob {
                reason: "events and step_digests length mismatch".to_owned(),
            });
        }
        for (step, (event, &expected)) in recording
            .events
            .iter()
            .zip(&recording.step_digests)
            .enumerate()
        {
            let actual = runner.apply(event.clone())?;
            if actual != expected {
                return Err(ReplayError::DigestMismatch {
                    step,
                    expected,
                    actual,
                });
            }
        }
        let final_actual = runner.state_digest();
        if final_actual != recording.final_digest {
            return Err(ReplayError::DigestMismatch {
                step: recording.events.len(),
                expected: recording.final_digest,
                actual: final_actual,
            });
        }
        Ok(runner)
    }

    /// Deterministic 64-bit FNV-1a state digest covering virtual clock, PRNG,
    /// store revision + committed KV entries, quiescence, network cache, and
    /// semantic tree.
    #[must_use]
    pub fn state_digest(&self) -> u64 {
        let mut buf = Vec::new();
        push_u64(&mut buf, self.clock.now_ms());
        push_u64(&mut buf, self.rng.state());
        push_u64(&mut buf, self.last_random);
        push_u64(&mut buf, u64::from(self.quiescence.is_quiet()));
        push_u64(&mut buf, u64::from(self.active_fork.is_some()));
        push_u64(&mut buf, self.store.revision());
        for (k, v) in self.store.snapshot().scan(&KeyRange::all()) {
            push_bytes(&mut buf, &k);
            push_bytes(&mut buf, &v);
        }
        push_u64(&mut buf, self.network_cache.len() as u64);
        for (&req_id, (status, body)) in &self.network_cache {
            push_u64(&mut buf, req_id);
            push_u64(&mut buf, u64::from(*status));
            push_bytes(&mut buf, body);
        }
        hash_semantic_nodes(&mut buf, &self.last_tree);
        fnv1a64(&buf)
    }

    fn execute_event(&mut self, event: &AgentEvent) -> Result<(), ReplayError> {
        match event {
            AgentEvent::AdvanceClock { delta_ms } => {
                let next_ms = self.usage.virtual_ms.saturating_add(*delta_ms);
                if next_ms > self.budget.max_virtual_ms {
                    return Err(ReplayError::BudgetExceeded {
                        dimension: "virtual_ms",
                        attempted: next_ms,
                        limit: self.budget.max_virtual_ms,
                    });
                }
                self.clock.advance(*delta_ms);
                self.usage.virtual_ms = next_ms;
            }
            AgentEvent::DrawRandom => {
                self.last_random = self.rng.next_u64();
            }
            AgentEvent::NetworkResponse {
                request_id,
                status,
                body,
            } => {
                let added = u64::try_from(body.len()).unwrap_or(u64::MAX);
                let next_net = self.usage.network_bytes.saturating_add(added);
                if next_net > self.budget.max_network_bytes {
                    return Err(ReplayError::BudgetExceeded {
                        dimension: "network_bytes",
                        attempted: next_net,
                        limit: self.budget.max_network_bytes,
                    });
                }
                self.usage.network_bytes = next_net;
                self.network_cache
                    .insert(*request_id, (*status, body.clone()));
            }
            AgentEvent::PerformAction { .. } => {
                self.quiescence
                    .begin_task()
                    .map_err(|e| ReplayError::StateError {
                        reason: e.to_string(),
                    })?;
                self.quiescence
                    .end_task()
                    .map_err(|e| ReplayError::StateError {
                        reason: e.to_string(),
                    })?;
            }
            AgentEvent::ForkWrite { key, value } => {
                let added =
                    u64::try_from(key.len().saturating_add(value.len())).unwrap_or(u64::MAX);
                let projected = self.usage.store_bytes.saturating_add(added);
                if projected > self.budget.max_store_bytes {
                    return Err(ReplayError::BudgetExceeded {
                        dimension: "store_bytes",
                        attempted: projected,
                        limit: self.budget.max_store_bytes,
                    });
                }
                let fork = self
                    .active_fork
                    .get_or_insert_with(|| self.store.fork_ephemeral());
                fork.insert(key, value)
                    .map_err(|e| ReplayError::StateError {
                        reason: e.to_string(),
                    })?;
            }
            AgentEvent::CommitFork => {
                if let Some(fork) = self.active_fork.take() {
                    self.store
                        .commit(fork)
                        .map_err(|e| ReplayError::StateError {
                            reason: e.to_string(),
                        })?;
                    let bytes = self.store.snapshot().bytes();
                    if bytes > self.budget.max_store_bytes {
                        return Err(ReplayError::BudgetExceeded {
                            dimension: "store_bytes",
                            attempted: bytes,
                            limit: self.budget.max_store_bytes,
                        });
                    }
                    self.usage.store_bytes = bytes;
                }
            }
            AgentEvent::DiscardFork => {
                self.active_fork = None;
            }
            AgentEvent::ObserveSnapshot { nodes } => {
                let snap = Snapshot::new(nodes.clone()).map_err(|e| ReplayError::StateError {
                    reason: e.to_string(),
                })?;
                self.last_tree = semantic_tree(&snap);
            }
        }
        Ok(())
    }
}

fn hash_semantic_nodes(out: &mut Vec<u8>, nodes: &[SemanticNode]) {
    push_u64(out, nodes.len() as u64);
    for node in nodes {
        push_u32(out, node.id);
        push_bytes(out, node.role.as_bytes());
        out.push(node.level.unwrap_or(0));
        push_bytes(out, node.name.as_bytes());
        push_bytes(out, node.description.as_bytes());
        hash_semantic_nodes(out, &node.children);
    }
}

fn encode_event(out: &mut Vec<u8>, event: &AgentEvent) {
    match event {
        AgentEvent::AdvanceClock { delta_ms } => {
            out.push(1);
            push_u64(out, *delta_ms);
        }
        AgentEvent::DrawRandom => out.push(2),
        AgentEvent::NetworkResponse {
            request_id,
            status,
            body,
        } => {
            out.push(3);
            push_u64(out, *request_id);
            out.extend_from_slice(&status.to_le_bytes());
            push_bytes(out, body);
        }
        AgentEvent::PerformAction { target, kind } => {
            out.push(4);
            push_u64(out, target.generation);
            push_u32(out, target.node_id);
            encode_action_kind(out, kind);
        }
        AgentEvent::ForkWrite { key, value } => {
            out.push(5);
            push_bytes(out, key);
            push_bytes(out, value);
        }
        AgentEvent::CommitFork => out.push(6),
        AgentEvent::DiscardFork => out.push(7),
        AgentEvent::ObserveSnapshot { nodes } => {
            out.push(8);
            push_u64(out, nodes.len() as u64);
            for n in nodes {
                encode_snapshot_node(out, n);
            }
        }
    }
}

fn encode_action_kind(out: &mut Vec<u8>, kind: &ActionKind) {
    match kind {
        ActionKind::Click => out.push(1),
        ActionKind::DoubleClick => out.push(2),
        ActionKind::Hover => out.push(3),
        ActionKind::Fill { text } => {
            out.push(4);
            push_bytes(out, text.as_bytes());
        }
        ActionKind::Key { key } => {
            out.push(5);
            push_bytes(out, key.as_bytes());
        }
        ActionKind::Scroll { scroll_x, scroll_y } => {
            out.push(6);
            out.extend_from_slice(&scroll_x.to_le_bytes());
            out.extend_from_slice(&scroll_y.to_le_bytes());
        }
    }
}

fn encode_snapshot_node(out: &mut Vec<u8>, node: &SnapshotNode) {
    push_u32(out, node.id);
    match node.parent {
        Some(p) => {
            out.push(1);
            push_u32(out, p);
        }
        None => out.push(0),
    }
    push_bytes(out, node.local_name.as_bytes());
    push_u64(out, node.attributes.len() as u64);
    for attr in &node.attributes {
        push_bytes(out, attr.name.as_bytes());
        push_bytes(out, attr.value.as_bytes());
    }
    push_bytes(out, node.text.as_bytes());
}

fn decode_event(cur: &mut Cursor<'_>) -> Result<AgentEvent, ReplayError> {
    match cur.read_u8()? {
        1 => Ok(AgentEvent::AdvanceClock {
            delta_ms: cur.read_u64()?,
        }),
        2 => Ok(AgentEvent::DrawRandom),
        3 => Ok(AgentEvent::NetworkResponse {
            request_id: cur.read_u64()?,
            status: cur.read_u16()?,
            body: cur.read_bytes()?,
        }),
        4 => {
            let generation = cur.read_u64()?;
            let node_id = cur.read_u32()?;
            let kind = decode_action_kind(cur)?;
            Ok(AgentEvent::PerformAction {
                target: NodeRef::new(generation, node_id),
                kind,
            })
        }
        5 => Ok(AgentEvent::ForkWrite {
            key: cur.read_bytes()?,
            value: cur.read_bytes()?,
        }),
        6 => Ok(AgentEvent::CommitFork),
        7 => Ok(AgentEvent::DiscardFork),
        8 => {
            let count = usize::try_from(cur.read_u64()?).map_err(|_| ReplayError::CorruptBlob {
                reason: "snapshot node count overflow".to_owned(),
            })?;
            let mut nodes = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                nodes.push(decode_snapshot_node(cur)?);
            }
            Ok(AgentEvent::ObserveSnapshot { nodes })
        }
        tag => Err(ReplayError::CorruptBlob {
            reason: format!("unknown AgentEvent tag {tag}"),
        }),
    }
}

fn decode_action_kind(cur: &mut Cursor<'_>) -> Result<ActionKind, ReplayError> {
    match cur.read_u8()? {
        1 => Ok(ActionKind::Click),
        2 => Ok(ActionKind::DoubleClick),
        3 => Ok(ActionKind::Hover),
        4 => Ok(ActionKind::Fill {
            text: cur.read_string()?,
        }),
        5 => Ok(ActionKind::Key {
            key: cur.read_string()?,
        }),
        6 => Ok(ActionKind::Scroll {
            scroll_x: cur.read_i32()?,
            scroll_y: cur.read_i32()?,
        }),
        tag => Err(ReplayError::CorruptBlob {
            reason: format!("unknown ActionKind tag {tag}"),
        }),
    }
}

fn decode_snapshot_node(cur: &mut Cursor<'_>) -> Result<SnapshotNode, ReplayError> {
    let id = cur.read_u32()?;
    let parent = match cur.read_u8()? {
        0 => None,
        1 => Some(cur.read_u32()?),
        _ => {
            return Err(ReplayError::CorruptBlob {
                reason: "invalid parent flag".to_owned(),
            });
        }
    };
    let local_name = cur.read_string()?;
    let attr_count = usize::try_from(cur.read_u64()?).map_err(|_| ReplayError::CorruptBlob {
        reason: "attribute count overflow".to_owned(),
    })?;
    let mut attributes = Vec::with_capacity(attr_count.min(256));
    for _ in 0..attr_count {
        attributes.push(Attribute {
            name: cur.read_string()?,
            value: cur.read_string()?,
        });
    }
    let text = cur.read_string()?;
    Ok(SnapshotNode {
        id,
        parent,
        local_name,
        attributes,
        text,
    })
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    push_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

struct Cursor<'a> {
    rest: &'a [u8],
}

impl<'a> Cursor<'a> {
    const fn new(rest: &'a [u8]) -> Self {
        Self { rest }
    }

    const fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ReplayError> {
        if self.rest.len() < len {
            return Err(ReplayError::CorruptBlob {
                reason: "unexpected EOF".to_owned(),
            });
        }
        let (head, tail) = self.rest.split_at(len);
        self.rest = tail;
        Ok(head)
    }

    fn read_u8(&mut self) -> Result<u8, ReplayError> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, ReplayError> {
        let arr: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| ReplayError::CorruptBlob {
                reason: "u16 slice".to_owned(),
            })?;
        Ok(u16::from_le_bytes(arr))
    }

    fn read_u32(&mut self) -> Result<u32, ReplayError> {
        let arr: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| ReplayError::CorruptBlob {
                reason: "u32 slice".to_owned(),
            })?;
        Ok(u32::from_le_bytes(arr))
    }

    fn read_i32(&mut self) -> Result<i32, ReplayError> {
        let arr: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| ReplayError::CorruptBlob {
                reason: "i32 slice".to_owned(),
            })?;
        Ok(i32::from_le_bytes(arr))
    }

    fn read_u64(&mut self) -> Result<u64, ReplayError> {
        let arr: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| ReplayError::CorruptBlob {
                reason: "u64 slice".to_owned(),
            })?;
        Ok(u64::from_le_bytes(arr))
    }

    fn read_bytes(&mut self) -> Result<Vec<u8>, ReplayError> {
        let len = usize::try_from(self.read_u64()?).map_err(|_| ReplayError::CorruptBlob {
            reason: "byte length overflow".to_owned(),
        })?;
        Ok(self.take(len)?.to_vec())
    }

    fn read_string(&mut self) -> Result<String, ReplayError> {
        let raw = self.read_bytes()?;
        String::from_utf8(raw).map_err(|_| ReplayError::CorruptBlob {
            reason: "invalid UTF-8 string in blob".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout_snapshot_nodes() -> Vec<SnapshotNode> {
        vec![
            SnapshotNode {
                id: 1,
                parent: None,
                local_name: "body".to_owned(),
                attributes: Vec::new(),
                text: String::new(),
            },
            SnapshotNode {
                id: 2,
                parent: Some(1),
                local_name: "button".to_owned(),
                attributes: vec![Attribute {
                    name: "aria-label".to_owned(),
                    value: "Checkout (1)".to_owned(),
                }],
                text: String::new(),
            },
        ]
    }

    #[test]
    fn deterministic_session_records_serializes_and_replays_bit_identically() -> Result<(), String>
    {
        let mut seed_store = AgentStore::new();
        let mut init_fork = seed_store.fork_ephemeral();
        init_fork
            .insert(b"session/cart", b"empty")
            .map_err(|e| e.to_string())?;
        seed_store.commit(init_fork).map_err(|e| e.to_string())?;

        // Verify cold snapshot round-trip preserves exact revision & pairs:
        let cold_blob = serialize_store_cold(&seed_store);
        let restored = restore_store_cold(&cold_blob).map_err(|e| e.to_string())?;
        assert_eq!(restored.revision(), seed_store.revision());
        assert_eq!(
            restored.snapshot().get(b"session/cart").as_deref(),
            Some(b"empty".as_slice())
        );

        let mut runner = AgentSessionRunner::new(
            1_700_000_000_000,
            0xA07E_2026,
            restored,
            ResourceBudget::default(),
        );
        runner
            .apply(AgentEvent::AdvanceClock { delta_ms: 45 })
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::DrawRandom)
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::NetworkResponse {
                request_id: 1,
                status: 200,
                body: b"{\"items\":1}".to_vec(),
            })
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::ForkWrite {
                key: b"session/cart".to_vec(),
                value: b"speculative-aborted".to_vec(),
            })
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::DiscardFork)
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::ForkWrite {
                key: b"session/cart".to_vec(),
                value: b"item-42".to_vec(),
            })
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::CommitFork)
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::ObserveSnapshot {
                nodes: checkout_snapshot_nodes(),
            })
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::PerformAction {
                target: NodeRef::new(1, 2),
                kind: ActionKind::Click,
            })
            .map_err(|e| e.to_string())?;

        let recording = runner.finish_recording();
        let encoded = recording.to_bytes();
        let decoded = SessionRecording::from_bytes(&encoded).map_err(|e| e.to_string())?;
        assert_eq!(decoded, recording);

        let replayed = AgentSessionRunner::replay(&decoded, ResourceBudget::default())
            .map_err(|e| e.to_string())?;
        assert_eq!(replayed.state_digest(), runner.state_digest());
        assert_eq!(replayed.now_ms(), runner.now_ms());
        assert_eq!(replayed.last_random(), runner.last_random());
        assert_eq!(replayed.semantic_tree(), runner.semantic_tree());
        assert_eq!(
            replayed.store().snapshot().get(b"session/cart").as_deref(),
            Some(b"item-42".as_slice())
        );

        // Tampering with an event during replay catches exact step DigestMismatch:
        let mut tampered = decoded;
        tampered.events[0] = AgentEvent::AdvanceClock { delta_ms: 46 };
        let mismatch = AgentSessionRunner::replay(&tampered, ResourceBudget::default());
        assert!(matches!(
            mismatch,
            Err(ReplayError::DigestMismatch { step: 0, .. })
        ));
        Ok(())
    }

    #[test]
    fn resource_budget_enforces_steps_time_storage_and_network_caps() -> Result<(), String> {
        let strict_budget = ResourceBudget {
            max_steps: 2,
            max_virtual_ms: 100,
            max_store_bytes: 16,
            max_network_bytes: 8,
        };
        let mut runner = AgentSessionRunner::new(0, 1, AgentStore::new(), strict_budget);
        assert_eq!(
            runner.apply(AgentEvent::AdvanceClock { delta_ms: 101 }),
            Err(ReplayError::BudgetExceeded {
                dimension: "virtual_ms",
                attempted: 101,
                limit: 100,
            })
        );
        assert_eq!(
            runner.apply(AgentEvent::NetworkResponse {
                request_id: 1,
                status: 200,
                body: vec![0_u8; 9],
            }),
            Err(ReplayError::BudgetExceeded {
                dimension: "network_bytes",
                attempted: 9,
                limit: 8,
            })
        );
        assert_eq!(
            runner.apply(AgentEvent::ForkWrite {
                key: b"too_long_key".to_vec(),
                value: b"too_long_val".to_vec(),
            }),
            Err(ReplayError::BudgetExceeded {
                dimension: "store_bytes",
                attempted: 24,
                limit: 16,
            })
        );
        runner
            .apply(AgentEvent::DrawRandom)
            .map_err(|e| e.to_string())?;
        runner
            .apply(AgentEvent::DrawRandom)
            .map_err(|e| e.to_string())?;
        assert_eq!(
            runner.apply(AgentEvent::DrawRandom),
            Err(ReplayError::BudgetExceeded {
                dimension: "steps",
                attempted: 3,
                limit: 2,
            })
        );
        Ok(())
    }
}
