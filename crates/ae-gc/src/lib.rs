//! Dual-Region Unified garbage collector and 32 GiB compressed-pointer heap cage.
//!
//! Spec: SPEC.md §4 (32 GB Heap Sandbox Cage), §5 (Memory-Safety and Formal
//! Verification Policy), and §9 (DOM, `WebIDL` Bindings, and the Dual-Region Unified GC).
//!
//! The lifetime brand prevents a `Gc<'gc, T>` from escaping a mutation epoch/safepoint:
//!
//! ```compile_fail
//! use ae_gc::GcHeap;
//!
//! let mut heap = GcHeap::new().unwrap();
//! let escaped = heap.mutate(|mut scope| scope.alloc(42_u64).unwrap());
//! drop(escaped);
//! ```
//!
//! Persistent cross-safepoint references use `Root<T>` instead.

pub mod cage;
pub mod error;
pub mod external_table;
pub mod heap;
mod kani_proofs;
pub mod rooting;
pub mod snapshot;
pub mod trusted_space;
pub mod weak;

mod immix;
mod nursery;
mod satb;

pub use error::{CageError, ExternalPointerError, GcError, InvariantViolation, SnapshotError};
pub use external_table::{ExternalHandle, ExternalPointerTable, ExternalTypeTag};
pub use heap::{
    GcConfig, GcHeap, GcHeapStats, GcScope, MajorRemarkStats, MajorSweepStats, MinorGcStats,
};
pub use immix::ImmixSweepStats;
pub use rooting::{DomNodeCell, Gc, GcField, PointerUpdater, Root, Trace, Tracer, WriteBarrier};
pub use satb::PauseStats;
pub use snapshot::{HeapSnapshot, RestoredRoots, SnapshotTypeRegistry};
pub use weak::{EphemeronMapId, FinalizationRecord, FinalizationRegistryId, WeakRef};
