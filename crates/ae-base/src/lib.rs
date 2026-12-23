#![forbid(unsafe_code)]

//! Core foundational primitives for Aux Engine: generational `NodeSlot` indices,
//! string interning atoms, a fast map hasher, the native stack budget, and site/partition/process
//! identity types.

pub mod atom;
pub mod fast_hash;
pub mod host_timing;
pub mod id;
pub mod phase_trace;
pub mod slot;
pub mod stack;

pub use atom::{Atom, AtomTable};
pub use id::{CapabilityToken, FrameId, ProcessId, SiteKey, SiteKeyError, StoragePartitionId};
pub use slot::{NodeSlot, SlotAllocator, SlotError};
