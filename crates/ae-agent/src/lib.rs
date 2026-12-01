#![forbid(unsafe_code)]

//! Agent view of an accessibility snapshot and an `MVCC` store.
//!
//! Spec: Aux Engine SPEC §22, for the semantic tree, budgeted outline,
//! structural diff, ephemeral store fork, and task quiescence counter.
//!
//! `WebMCP`, record/replay, Set-of-Mark screenshots, style provenance, and
//! `WebArena` are absent. This crate does not stub them.

mod fork;
mod quiescence;
mod tree;

pub use fork::{AgentStore, EphemeralFork};
pub use quiescence::{Quiescence, QuiescenceError};
pub use tree::{Outline, SemanticDiff, SemanticNode, diff, outline, semantic_tree};
