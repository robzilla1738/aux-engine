#![forbid(unsafe_code)]

//! Core foundational primitives for Aux Engine: generational `NodeSlot` indices,
//! string interning atoms, and site/partition/process identity types.

pub mod atom;
pub mod id;
pub mod phase_trace;
pub mod slot;

pub use atom::{Atom, AtomTable};
pub use id::{CapabilityToken, FrameId, ProcessId, SiteKey, SiteKeyError, StoragePartitionId};
pub use slot::{NodeSlot, SlotAllocator, SlotError};
