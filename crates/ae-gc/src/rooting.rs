//! Compile-time precise rooting (`Gc<'gc, T>`, `GcScope<'gc>`, `Root<T>`),
//! safe [`Trace`] traversal and atomic [`GcField<T>`].
//!
//! Spec: SPEC.md §9 (Compile-Time Precise Rooting & Automatic Write Barriers).
//!
//! `Gc<'gc, T>` is invariant in the lifetime brand `'gc`. Entering a mutation scope via
//! [`crate::GcHeap::mutate`] binds `'gc` universally (`for<'gc>`), so returning or holding
//! any `Gc<'gc, T>` across a safepoint or collection is rejected by the Rust borrow checker
//! at compile time.

#![allow(unsafe_code)]

use std::any::{TypeId, type_name};
use std::cell::Cell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ae_base::{Atom, NodeSlot};

use crate::cage::CompressedPtr;
use crate::error::GcError;
use crate::external_table::ExternalHandle;
use crate::forwarding::ForwardingTable;

/// Visitor passed to [`Trace::trace`] to discover outgoing GC references.
#[derive(Debug)]
pub struct Tracer<'a> {
    out: &'a mut Vec<CompressedPtr>,
    raw_range: Option<(u32, u32)>,
}

impl<'a> Tracer<'a> {
    /// Creates a tracer appending discovered compressed pointers into `out`.
    pub(crate) fn new(out: &'a mut Vec<CompressedPtr>) -> Self {
        Self {
            out,
            raw_range: None,
        }
    }

    /// Creates a tracer that records only compressed pointers whose raw encoding
    /// lies in `[min_raw, max_raw)` (used by minor-GC old-space scans and
    /// generational write barriers to skip old->old edges in O(1)).
    pub(crate) fn new_in_range(
        out: &'a mut Vec<CompressedPtr>,
        min_raw: u32,
        max_raw: u32,
    ) -> Self {
        Self {
            out,
            raw_range: Some((min_raw, max_raw)),
        }
    }

    /// Legacy compatibility hook for compressed integers. Raw compressed integers are **not**
    /// object-reference capabilities and therefore intentionally contribute no edge.
    ///
    /// A 32-bit compressed address is forgeable and cannot prove provenance. Only inline
    /// [`GcField<T>`] slots may create strong object edges; type-erased VM slots must use
    /// `GcField<()>` rather than duplicating raw compressed integers.
    #[deprecated(
        note = "raw compressed integers are forgeable non-capabilities; use GcField<()> for type-erased edges"
    )]
    pub fn mark_compressed(&mut self, _ptr: CompressedPtr) {}

    /// Marks the target of an inline [`GcField<T>`] atomically.
    #[inline]
    pub fn mark_field<T: ?Sized>(&mut self, field: &GcField<T>) {
        let ptr = field.raw();
        let raw = ptr.raw();
        if raw == 0 {
            return;
        }
        if let Some((min_raw, max_raw)) = self.raw_range
            && (raw < min_raw || raw >= max_raw)
        {
            return;
        }
        self.out.push(ptr);
    }

    /// Recursively traces a nested [`Trace`] value.
    pub fn trace_child<T: Trace>(&mut self, value: &T) {
        value.trace(self);
    }
}

/// Relocating pointer updater passed to [`Trace::update_pointers`] during moving GC phases
/// (nursery scavenging and Immix opportunistic evacuation).
#[derive(Debug)]
pub struct PointerUpdater<'a> {
    forwarding: &'a ForwardingTable,
    /// Raw `[min, max)` bounds of the semi-space survivors were copied into.
    young_range: (u32, u32),
    /// Whether an updated field points into `young_range`. A minor scavenge reads this back to
    /// learn, from the one pass that already visits every edge, whether an old-space cell still
    /// belongs in the remembered set. A `Cell` because [`Self::update_field`] takes `&self`.
    saw_young: Cell<bool>,
}

impl<'a> PointerUpdater<'a> {
    /// Creates a pointer updater backed by a Trusted Space forwarding table.
    pub(crate) fn new(forwarding: &'a ForwardingTable) -> Self {
        Self::with_young_range(forwarding, (0, 0))
    }

    /// Like [`Self::new`], and also notes whether any visited field ends up inside the raw
    /// address interval `[young_range.0, young_range.1)`.
    pub(crate) fn with_young_range(
        forwarding: &'a ForwardingTable,
        young_range: (u32, u32),
    ) -> Self {
        Self {
            forwarding,
            young_range,
            saw_young: Cell::new(false),
        }
    }

    /// Whether a field visited since construction points into the young range.
    pub(crate) const fn saw_young(&self) -> bool {
        self.saw_young.get()
    }

    /// Resolves `ptr` through the forwarding map, returning `ptr` unchanged if not moved.
    #[must_use]
    pub fn forward(&self, ptr: CompressedPtr) -> CompressedPtr {
        self.forwarding.resolve(ptr)
    }

    /// Legacy compatibility hook for compressed integers. Raw compressed integers are not
    /// GC-reference capabilities, so moving collection intentionally does not rewrite them.
    #[deprecated(
        note = "raw compressed integers are forgeable non-capabilities; use GcField<()> for type-erased edges"
    )]
    pub fn update_compressed(&self, _ptr: &mut CompressedPtr) {}

    /// Updates an inline [`GcField<T>`] in place if its target moved.
    pub fn update_field<T: ?Sized>(&self, field: &mut GcField<T>) {
        let current = field.raw();
        let next = self.forward(current);
        if next != current {
            field.raw.store(next.raw(), Ordering::Release);
        }
        if (self.young_range.0..self.young_range.1).contains(&next.raw()) {
            self.saw_young.set(true);
        }
    }

    /// Recursively updates a nested [`Trace`] value.
    pub fn update_child<T: Trace>(&mut self, value: &mut T) {
        value.update_pointers(self);
    }
}

/// Implemented by every GC-managed object allocated inside [`crate::GcHeap`].
///
/// # Safety
///
/// Implementations must visit **exactly every** GC-reference-bearing field in `trace` and update
/// the same complete set in `update_pointers`. Every strong object edge must be represented by an
/// inline [`GcField<T>`] (or `GcField<()>` for type-erased VM slots) constructed only through an
/// unforgeable [`GcBarrierToken`]. Raw `CompressedPtr` integers, integer copies, side tables,
/// padding, and atomic integer encodings are scalar data, never edge capabilities. Implementations
/// must not move, replace, mutate, or bitwise-copy `GcField` slots outside collector-mediated
/// barrier transactions; interior mutability does not grant an exception. They must not mutate
/// object state while tracing, must be deterministic for an unchanged object, and must not panic.
/// Incorrect implementations can make reachable objects collectable or leave stale forwarding
/// addresses, so manual implementations are an explicit memory-safety proof obligation.
///
/// As defense in depth, a minor scavenge re-reads the edges of every old-space cell whose type
/// leaves [`Trace::BARRIERED_EDGES`] at its default. Types that set the constant are re-read only
/// after a barrier transaction touched them.
// SAFETY: implementors accept the complete-edge proof obligation documented above.
pub unsafe trait Trace: 'static {
    /// Visits every outgoing GC reference held by `self`.
    fn trace(&self, tracer: &mut Tracer<'_>);

    /// Updates every outgoing GC reference held by `self` after moving collection.
    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>);

    /// Whether this type can ever return `Some` from [`Trace::dom_node_slot`].
    ///
    /// Defaults to `false` so barrier transactions and sweeping can skip
    /// DOM-slot ownership sync in O(1) for non-DOM cells.
    const MAY_HAVE_DOM_SLOT: bool = false;

    /// Whether the outgoing edges of this type can change **only** while the collector has handed
    /// out exclusive access to the cell (or inside [`crate::GcScope::write_field`]).
    ///
    /// Set this to `true` only when no edge slot is reachable for replacement through `&self`:
    /// no `Mutex`, `RwLock`, `RefCell`, `Cell` or similar container may hold a [`GcField`]. The
    /// collector then remembers old-space cells of the type exactly when a barrier transaction
    /// opened them, and a minor scavenge no longer visits the rest of old space. Setting it on a
    /// type that does move edges behind `&self` breaks the [`Trace`] safety contract: a young cell
    /// reachable only through such an edge would be freed while still referenced.
    ///
    /// Defaults to `false`, which keeps every old-space cell of the type in the scan at each
    /// minor safepoint.
    const BARRIERED_EDGES: bool = false;

    /// Optional inline DOM [`NodeSlot`] owned by this GC cell for Dual-Region `SoA` reclamation.
    ///
    /// When `Some(slot)` is returned, sweeping this object automatically returns `slot`
    /// to the registered DOM `SlotAllocator` reclamation hook.
    fn dom_node_slot(&self) -> Option<NodeSlot> {
        None
    }

    /// Approximate heap bytes owned outside the GC cage by this cell (for example
    /// Rust `String` or `Vec` buffers), charged to the GC heap budget at allocation
    /// and released when the cell is swept.
    fn external_bytes(&self) -> usize {
        0
    }
}

/// Lifetime-branded handle to a GC-managed object inside the 32 GiB heap cage.
///
/// `'gc` is **strictly invariant**, making it a compile-time error to escape a `Gc<'gc, T>`
/// out of [`crate::GcHeap::mutate`] or hold it across a GC safepoint.
#[repr(transparent)]
pub struct Gc<'gc, T: ?Sized = ()> {
    ptr: CompressedPtr,
    _brand: PhantomData<fn(&'gc ()) -> &'gc T>,
}

impl<'gc, T: ?Sized> Gc<'gc, T> {
    pub(crate) const fn from_compressed_verified(ptr: CompressedPtr) -> Self {
        Self {
            ptr,
            _brand: PhantomData,
        }
    }

    /// Returns the underlying 32-bit shift-by-3 [`CompressedPtr`].
    #[must_use]
    pub const fn compressed(self) -> CompressedPtr {
        self.ptr
    }

    /// Erases the static pointee type to `Gc<'gc, ()>` for heterogeneous VM slots.
    #[must_use]
    pub const fn erase(self) -> Gc<'gc, ()> {
        Gc {
            ptr: self.ptr,
            _brand: PhantomData,
        }
    }
}

impl<T: ?Sized> Copy for Gc<'_, T> {}

impl<T: ?Sized> Clone for Gc<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized> PartialEq for Gc<'_, T> {
    fn eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}

impl<T: ?Sized> Eq for Gc<'_, T> {}

impl<T: ?Sized> Hash for Gc<'_, T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.ptr.hash(state);
    }
}

impl<T: ?Sized> fmt::Debug for Gc<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Gc<{}>({:?})", type_name::<T>(), self.ptr)
    }
}

/// Unforgeable lifetime-branded capability permitting construction of a GC-reference edge.
///
/// Tokens exist only inside collector-mediated allocation/mutation transactions. They cannot be
/// constructed publicly or carried across a safepoint because `'gc` is invariant. This is what
/// makes direct edge initialization and whole-object replacement part of an explicit barrier
/// transaction rather than an uncontrolled interior-memory write.
#[derive(Debug)]
pub struct GcBarrierToken<'gc> {
    _brand: PhantomData<fn(&'gc ()) -> &'gc ()>,
}

impl<'gc> GcBarrierToken<'gc> {
    pub(crate) const fn new() -> Self {
        Self {
            _brand: PhantomData,
        }
    }

    /// Creates a direct typed edge to a live handle inside this transaction.
    #[must_use]
    pub fn field<T: ?Sized>(&self, gc: Gc<'gc, T>) -> GcField<T> {
        GcField::new(gc)
    }

    /// Creates a direct optional typed edge inside this transaction.
    #[must_use]
    pub fn field_option<T: ?Sized>(&self, gc: Option<Gc<'gc, T>>) -> GcField<T> {
        GcField::from_option(gc)
    }
}

/// Inline GC pointer field stored inside heap objects.
///
/// Uses an atomic 32-bit [`CompressedPtr`] slot (`AtomicU32`) so concurrent SATB marking
/// threads can inspect outgoing object references without data races while mutators update
/// fields through [`crate::GcScope::write_field`] or transactional [`crate::GcScope::mutate_cell`].
#[repr(transparent)]
pub struct GcField<T: ?Sized = ()> {
    raw: AtomicU32,
    _marker: PhantomData<fn() -> T>,
}

impl<T: ?Sized> GcField<T> {
    /// Creates a null GC field.
    #[must_use]
    pub const fn null() -> Self {
        Self {
            raw: AtomicU32::new(0),
            _marker: PhantomData,
        }
    }

    pub(crate) const fn from_snapshot_compressed(ptr: CompressedPtr) -> Self {
        Self {
            raw: AtomicU32::new(ptr.raw()),
            _marker: PhantomData,
        }
    }

    /// Creates a GC field initialized with a live [`Gc`] handle (for newly constructed objects).
    #[must_use]
    pub(crate) const fn new(gc: Gc<'_, T>) -> Self {
        Self {
            raw: AtomicU32::new(gc.compressed().raw()),
            _marker: PhantomData,
        }
    }

    /// Creates a GC field from an optional [`Gc`] handle.
    #[must_use]
    pub(crate) const fn from_option(gc: Option<Gc<'_, T>>) -> Self {
        match gc {
            Some(handle) => Self::new(handle),
            None => Self::null(),
        }
    }

    /// Loads the raw [`CompressedPtr`] atomically (`Acquire`).
    #[must_use]
    pub fn raw(&self) -> CompressedPtr {
        CompressedPtr::from_raw(self.raw.load(Ordering::Acquire))
    }

    /// Returns `true` if this field currently holds null.
    #[must_use]
    pub fn is_null(&self) -> bool {
        self.raw().is_null()
    }

    /// Atomically swaps in `new_ptr` and returns the overwritten previous pointer.
    ///
    /// Restricted to `pub(crate)` so all mutations MUST pass through the SATB + generational
    /// write barrier.
    pub(crate) fn swap_with_barrier(&self, new_ptr: CompressedPtr) -> CompressedPtr {
        let old = self.raw.swap(new_ptr.raw(), Ordering::AcqRel);
        CompressedPtr::from_raw(old)
    }
}

impl<T: ?Sized> Default for GcField<T> {
    fn default() -> Self {
        Self::null()
    }
}

impl<T: ?Sized> fmt::Debug for GcField<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GcField<{}>({:?})", type_name::<T>(), self.raw())
    }
}

// SAFETY: This implementation mirrors the complete structural GC-edge set of the type; leaf types have no edges.
unsafe impl<T: ?Sized + 'static> Trace for GcField<T> {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(self);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(self);
    }

    // The only `&self` store into the slot is `swap_with_barrier`, which `write_field` wraps.
    const BARRIERED_EDGES: bool = true;
}

#[derive(Debug)]
struct RootSlot {
    generation: u64,
    ptr: CompressedPtr,
    type_id: TypeId,
    active: bool,
}

/// Out-of-cage Trusted Space registry tracking all live persistent [`Root<T>`] handles.
#[derive(Debug, Default)]
pub(crate) struct RootRegistry {
    slots: Vec<RootSlot>,
    free_list: Vec<u32>,
    live_count: usize,
}

impl RootRegistry {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_list: Vec::new(),
            live_count: 0,
        }
    }

    pub(crate) fn register<T: 'static>(
        &mut self,
        ptr: CompressedPtr,
    ) -> Result<(u32, u64), GcError> {
        self.register_type_erased(ptr, TypeId::of::<T>())
    }

    /// Registers a root whose concrete type identity was recovered from a verified snapshot
    /// type-descriptor table rather than a monomorphized `Root<T>` handle.
    pub(crate) fn register_type_erased(
        &mut self,
        ptr: CompressedPtr,
        type_id: TypeId,
    ) -> Result<(u32, u64), GcError> {
        if let Some(id) = self.free_list.pop() {
            let slot = &mut self.slots[id as usize];
            slot.ptr = ptr;
            slot.type_id = type_id;
            slot.active = true;
            self.live_count += 1;
            return Ok((id, slot.generation));
        }

        let id = u32::try_from(self.slots.len()).map_err(|_| GcError::OutOfMemory {
            requested_bytes: size_of::<RootSlot>(),
        })?;
        self.slots.push(RootSlot {
            generation: 1,
            ptr,
            type_id,
            active: true,
        });
        self.live_count += 1;
        Ok((id, 1))
    }

    pub(crate) fn lookup<T: 'static>(
        &self,
        id: u32,
        generation: u64,
    ) -> Result<CompressedPtr, GcError> {
        let slot = self.slots.get(id as usize).ok_or(GcError::InvalidRoot)?;
        if !slot.active || slot.generation != generation {
            return Err(GcError::InvalidRoot);
        }
        if slot.type_id != TypeId::of::<T>() {
            return Err(GcError::InvalidRoot);
        }
        Ok(slot.ptr)
    }

    pub(crate) fn lookup_raw(&self, id: u32, generation: u64) -> Option<CompressedPtr> {
        let slot = self.slots.get(id as usize)?;
        if slot.active && slot.generation == generation {
            Some(slot.ptr)
        } else {
            None
        }
    }

    pub(crate) fn unregister(&mut self, id: u32, generation: u64) {
        if let Some(slot) = self.slots.get_mut(id as usize)
            && slot.active
            && slot.generation == generation
        {
            slot.active = false;
            slot.ptr = CompressedPtr::NULL;
            if slot.generation == u64::MAX {
                // Retire rather than wrap: stale roots must never become valid again.
            } else {
                slot.generation += 1;
                self.free_list.push(id);
            }
            self.live_count -= 1;
        }
    }

    pub(crate) fn collect_live_ptrs(&self, out: &mut Vec<CompressedPtr>) {
        for slot in &self.slots {
            if slot.active && !slot.ptr.is_null() {
                out.push(slot.ptr);
            }
        }
    }

    pub(crate) fn apply_forwarding(&mut self, forwarding: &ForwardingTable) {
        for slot in &mut self.slots {
            if slot.active
                && let Some(moved) = forwarding.get(slot.ptr)
            {
                slot.ptr = moved;
            }
        }
    }

    pub(crate) const fn live_count(&self) -> usize {
        self.live_count
    }
}

/// Persistent rooted handle keeping a GC object alive across safepoints and moving collections.
///
/// Automatically unregisters itself from the owning [`crate::GcHeap`]'s root table on `Drop`.
pub struct Root<T: 'static> {
    id: u32,
    generation: u64,
    registry: Arc<Mutex<RootRegistry>>,
    _marker: PhantomData<fn() -> T>,
}

impl<T: 'static> Root<T> {
    pub(crate) fn new(id: u32, generation: u64, registry: Arc<Mutex<RootRegistry>>) -> Self {
        Self {
            id,
            generation,
            registry,
            _marker: PhantomData,
        }
    }

    pub(crate) fn belongs_to(&self, registry: &Arc<Mutex<RootRegistry>>) -> bool {
        Arc::ptr_eq(&self.registry, registry)
    }

    /// Returns the current [`CompressedPtr`] of the rooted object (may change across moving GC).
    #[must_use]
    pub fn compressed(&self) -> Option<CompressedPtr> {
        let guard = self.registry.lock().ok()?;
        guard.lookup_raw(self.id, self.generation)
    }

    /// Clones this root handle, registering a second independent root slot for the same object.
    ///
    /// # Errors
    /// Returns [`GcError::InvalidRoot`] or [`GcError::LockPoisoned`] if the root is no longer valid.
    pub fn try_clone(&self) -> Result<Self, GcError> {
        let mut guard = self.registry.lock().map_err(|_| GcError::LockPoisoned)?;
        let ptr = guard.lookup::<T>(self.id, self.generation)?;
        let (new_id, new_gen) = guard.register::<T>(ptr)?;
        Ok(Self::new(new_id, new_gen, Arc::clone(&self.registry)))
    }
}

impl<T: 'static> Drop for Root<T> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.registry.lock() {
            guard.unregister(self.id, self.generation);
        }
    }
}

impl<T: 'static> fmt::Debug for Root<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Root")
            .field("type", &type_name::<T>())
            .field("slot", &self.id)
            .field("generation", &self.generation)
            .field("ptr", &self.compressed())
            .finish_non_exhaustive()
    }
}

// --- Built-in `Trace` implementations for common Rust & `ae-base` primitives ---

macro_rules! impl_leaf_trace {
    ($($ty:ty),* $(,)?) => {
        $(
            // SAFETY: This implementation mirrors the complete structural GC-edge set of the type; leaf types have no edges.
            unsafe impl Trace for $ty {
                fn trace(&self, _tracer: &mut Tracer<'_>) {}
                fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
                const BARRIERED_EDGES: bool = true;
            }
        )*
    };
}

impl_leaf_trace!(
    (),
    bool,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64,
    String,
    Atom,
    ExternalHandle,
    NodeSlot,
);

/// GC cell wrapper that binds one typed DOM payload to a reusable `ae-dom` node slot.
#[derive(Debug)]
pub struct DomNodeCell<T> {
    slot: NodeSlot,
    payload: T,
}

impl<T> DomNodeCell<T> {
    /// Creates a DOM cell for an allocated node slot and payload.
    #[must_use]
    pub const fn new(slot: NodeSlot, payload: T) -> Self {
        Self { slot, payload }
    }

    /// Returns the reusable DOM node slot.
    #[must_use]
    pub const fn slot(&self) -> NodeSlot {
        self.slot
    }

    /// Returns the typed payload.
    #[must_use]
    pub const fn payload(&self) -> &T {
        &self.payload
    }
}

// SAFETY: DomNodeCell contributes exactly the complete edge set of its payload; its integer slot is not a GC edge.
unsafe impl<T: Trace> Trace for DomNodeCell<T> {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.payload.trace(tracer);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        self.payload.update_pointers(updater);
    }

    const MAY_HAVE_DOM_SLOT: bool = true;

    const BARRIERED_EDGES: bool = T::BARRIERED_EDGES;

    fn dom_node_slot(&self) -> Option<NodeSlot> {
        Some(self.slot)
    }
}
