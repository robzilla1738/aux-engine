#![forbid(unsafe_code)]

//! Agent-native engine primitives over an accessibility snapshot and an `MVCC`
//! store (`SPEC.md §22`).
//!
//! Covers:
//! - Sub-millisecond semantic tree, budgeted preorder outline, id-ordered diff,
//!   and viewport-partitioned (`in_viewport` vs. `out_of_viewport`) diffs.
//! - `read_page()` native clean structured extraction (title, headings,
//!   landmarks, tables, links, controls, and clean prose).
//! - Task quiescence counter (`Quiescence`) and generation-stamped `NodeRef`
//!   handles with occlusion-aware hit-target verification.
//! - Atomic visual + semantic frame snapshots (`AtomicSnapshot`) with
//!   compositor-style Set-of-Mark (`SoM`) RGBA8 badge and box overlays.
//! - Ephemeral Copy-on-Write store forking (`AgentStore::fork_ephemeral`) and
//!   checksummed cold snapshot/restore (`serialize_store_cold`,
//!   `restore_store_cold`).
//! - Deep content provenance & indirect prompt-injection defense
//!   (`audit_provenance`, `HiddenTextReason`, `TrustTier`).
//! - Native W3C `WebMCP` structured tool discovery, JSON Schema validation, and
//!   invocation (`WebMcpRegistry`).
//! - Deterministic virtual clock, seeded PRNG, per-session `ResourceBudget`,
//!   and 100% bit-identical session record/replay (`AgentSessionRunner`,
//!   `SessionRecording`).

mod action;
mod fork;
mod provenance;
mod quiescence;
mod read;
mod replay;
mod som;
mod tree;
mod webmcp;

pub use action::{
    ActionError, ActionFrame, ActionResult, AgentAction, PreparedAction, perform_action,
    prepare_action,
};
pub use fork::{AgentStore, EphemeralFork};
pub use provenance::{
    HiddenTextReason, NodeBounds, NodeProvenance, Rgba8, StyleProbe, TrustTier, ViewportRect,
    audit_provenance, contrast_ratio_milli,
};
pub use quiescence::{Quiescence, QuiescenceError};
pub use read::{
    ControlItem, HeadingItem, LandmarkSection, LinkItem, ReadOptions, StructuredPage, TableExtract,
    read_page,
};
pub use replay::{
    ActionKind, AgentEvent, AgentSessionRunner, BudgetUsage, DeterministicClock, DeterministicRng,
    ReplayError, ResourceBudget, SessionRecording, restore_store_cold, serialize_store_cold,
};
pub use som::{
    AtomicSnapshot, HitStatus, MarkEntry, NodeRef, SnapshotCaptureError, ViewportDiff,
    capture_atomic_snapshot, diff_by_viewport, render_set_of_marks, verify_hit_target,
};
pub use tree::{Outline, SemanticDiff, SemanticNode, diff, outline, semantic_tree};
pub use webmcp::{
    McpValue, WebMcpError, WebMcpParam, WebMcpParamType, WebMcpRegistry, WebMcpTool,
    validate_webmcp_call,
};
