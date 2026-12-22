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

//! Raw compressed addresses are not object capabilities. This must remain a compile error:
//!
//! ```compile_fail
//! use ae_gc::{GcHeap, cage::CompressedPtr};
//!
//! let mut heap = GcHeap::new().unwrap();
//! heap.mutate(|scope| {
//!     let _forbidden = scope.handle_from_compressed::<u64>(CompressedPtr::from_raw(8192));
//! });
//! ```
//!
//! Snapshot registration requires explicit portable serialization rather than raw object bytes:
//!
//! ```compile_fail
//! use ae_gc::{GcField, PointerUpdater, SnapshotTypeRegistry, Trace, Tracer};
//!
//! struct HostOwned { boxed: Box<u64>, edge: GcField<()> }
//! // SAFETY: example edge set is exact, but the type is still not snapshot serializable.
//! unsafe impl Trace for HostOwned {
//!     fn trace(&self, tracer: &mut Tracer<'_>) { tracer.mark_field(&self.edge); }
//!     fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) { updater.update_field(&mut self.edge); }
//! }
//! let mut registry = SnapshotTypeRegistry::new();
//! registry.register_sync::<HostOwned>("aux.test.HostOwned");
//! ```
//!

//! Direct edge construction requires an unforgeable barrier token; there is no public constructor
//! from a copied or guessed compressed integer:
//!
//! ```compile_fail
//! use ae_gc::GcField;
//!
//! let _forbidden = GcField::from_option(None);
//! ```
//!
//! A `Gc<'gc_a, T>` minted in one heap's mutation scope cannot be injected into another heap's
//! `GcBarrierToken<'gc_b>::field`:
//!
//! ```compile_fail
//! use ae_base::NodeSlot;
//! use ae_gc::{DomNodeCell, GcHeap};
//!
//! let mut heap_a = GcHeap::new().unwrap();
//! let mut heap_b = GcHeap::new().unwrap();
//! heap_a.mutate(|mut scope_a| {
//!     let a_obj = scope_a.alloc(42_u64).unwrap();
//!     heap_b.mutate(|mut scope_b| {
//!         let _forged = scope_b
//!             .alloc_with(|edges_b| DomNodeCell::new(NodeSlot::new(1, 1), edges_b.field(a_obj)))
//!             .unwrap();
//!     });
//! });
//! ```

//! `!Send` payloads cannot migrate with the heap to another thread:
//!
//! ```compile_fail
//! use std::cell::RefCell;
//! use std::rc::Rc;
//! use ae_gc::{GcHeap, PointerUpdater, Trace, Tracer};
//!
//! struct RcPayload { value: Rc<RefCell<u64>> }
//! // SAFETY: example has no GC edges.
//! unsafe impl Trace for RcPayload {
//!     fn trace(&self, _tracer: &mut Tracer<'_>) {}
//!     fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
//! }
//! let mut heap = GcHeap::new().unwrap();
//! heap.mutate(|mut scope| scope.alloc_local(RcPayload { value: Rc::new(RefCell::new(1)) }));
//! ```

pub mod cage;
pub mod error;
pub mod external_table;
pub mod heap;
mod kani_proofs;
pub mod rooting;
pub mod snapshot;
pub mod trusted_space;
pub mod weak;

mod cell_starts;
mod forwarding;
mod immix;
mod nursery;
mod satb;

pub use error::{CageError, ExternalPointerError, GcError, InvariantViolation, SnapshotError};
pub use external_table::{ExternalHandle, ExternalPointerTable, ExternalTypeTag};
pub use heap::{
    GcConfig, GcHeap, GcHeapStats, GcScope, MajorRemarkStats, MajorSweepStats, MinorGcStats,
};
pub use immix::ImmixSweepStats;
pub use rooting::{DomNodeCell, Gc, GcBarrierToken, GcField, PointerUpdater, Root, Trace, Tracer};
pub use satb::PauseStats;
pub use snapshot::{HeapSnapshot, RestoredRoots, SnapshotEdgeBuilder, SnapshotTypeRegistry};
pub use weak::{EphemeronMapId, FinalizationRecord, FinalizationRegistryId, WeakRef};
