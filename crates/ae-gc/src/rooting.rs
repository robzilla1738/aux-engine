//! Compile-time precise rooting (`Gc<'gc, T>`, `GcScope<'gc>`, `Root<T>`),
//! safe [`Trace`] traversal, atomic [`GcField<T>`], and [`WriteBarrier`].
//!
//! Spec: SPEC.md §9 (Compile-Time Precise Rooting & Automatic Write Barriers).
//!
//! `Gc<'gc, T>` is invariant in the lifetime brand `'gc`. Entering a mutation scope via
//! [`crate::GcHeap::mutate`] binds `'gc` universally (`for<'gc>`), so returning or holding
//! any `Gc<'gc, T>` across a safepoint or collection is rejected by the Rust borrow checker
//! at compile time.

use std::any::{TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ae_base::{Atom, NodeSlot};

use crate::cage::CompressedPtr;
use crate::error::GcError;
use crate::external_table::ExternalHandle;

/// Visitor passed to [`Trace::trace`] to discover outgoing GC references.
#[derive(Debug)]
pub struct Tracer<'a> {
    out: &'a mut Vec<CompressedPtr>,
}

impl<'a> Tracer<'a> {
    /// Creates a tracer appending discovered compressed pointers into `out`.
    pub(crate) fn new(out: &'a mut Vec<CompressedPtr>) -> Self {
        Self { out }
    }

    /// Marks a raw [`CompressedPtr`] if non-null.
    pub fn mark_compressed(&mut self, ptr: CompressedPtr) {
        if !ptr.is_null() {
            self.out.push(ptr);
        }
    }

    /// Marks the target of an inline [`GcField<T>`] atomically.
    pub fn mark_field<T: ?Sized>(&mut self, field: &GcField<T>) {
        let ptr = field.raw();
        if !ptr.is_null() {
            self.out.push(ptr);
        }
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
    forwarding: &'a HashMap<CompressedPtr, CompressedPtr>,
}

impl<'a> PointerUpdater<'a> {
    /// Creates a pointer updater backed by a Trusted Space forwarding table.
    pub(crate) fn new(forwarding: &'a HashMap<CompressedPtr, CompressedPtr>) -> Self {
        Self { forwarding }
    }

    /// Resolves `ptr` through the forwarding map, returning `ptr` unchanged if not moved.
    #[must_use]
    pub fn forward(&self, ptr: CompressedPtr) -> CompressedPtr {
        if ptr.is_null() {
            return ptr;
        }
        self.forwarding.get(&ptr).copied().unwrap_or(ptr)
    }

    /// Updates a mutable [`CompressedPtr`] in place if its target moved.
    pub fn update_compressed(&self, ptr: &mut CompressedPtr) {
        *ptr = self.forward(*ptr);
    }

    /// Updates an inline [`GcField<T>`] in place if its target moved.
    pub fn update_field<T: ?Sized>(&self, field: &mut GcField<T>) {
        let current = field.raw();
        let next = self.forward(current);
        if next != current {
            field.raw.store(next.raw(), Ordering::Release);
        }
    }

    /// Recursively updates a nested [`Trace`] value.
    pub fn update_child<T: Trace>(&mut self, value: &mut T) {
        value.update_pointers(self);
    }
}

/// Implemented by every GC-managed object allocated inside [`crate::GcHeap`].
///
/// This trait is **100% safe** so Tier 0 (`#![forbid(unsafe_code)]`) crates such as
/// `ae-dom`, `ae-webidl`, and `ae-js-vm` can implement it directly with zero `unsafe`.
pub trait Trace: 'static {
    /// Visits every outgoing GC reference held by `self`.
    fn trace(&self, tracer: &mut Tracer<'_>);

    /// Updates every outgoing GC reference held by `self` after moving collection.
    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>);

    /// Optional inline DOM [`NodeSlot`] owned by this GC cell for Dual-Region `SoA` reclamation.
    ///
    /// When `Some(slot)` is returned, sweeping this object automatically returns `slot`
    /// to the registered DOM `SlotAllocator` reclamation hook.
    fn dom_node_slot(&self) -> Option<NodeSlot> {
        None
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

/// Inline GC pointer field stored inside heap objects.
///
/// Uses an atomic 32-bit [`CompressedPtr`] slot (`AtomicU32`) so concurrent SATB marking
/// threads can inspect outgoing object references without data races while mutators update
/// fields through [`WriteBarrier`] or [`crate::GcScope::write_field`].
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

    /// Creates a GC field initialized with a live [`Gc`] handle (for newly constructed objects).
    #[must_use]
    pub const fn new(gc: Gc<'_, T>) -> Self {
        Self {
            raw: AtomicU32::new(gc.compressed().raw()),
            _marker: PhantomData,
        }
    }

    /// Creates a GC field from an optional [`Gc`] handle.
    #[must_use]
    pub const fn from_option(gc: Option<Gc<'_, T>>) -> Self {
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

impl<T: ?Sized + 'static> Trace for GcField<T> {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_field(self);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_field(self);
    }
}

/// Write-barrier guard that automatically enforces both the SATB pre-write barrier and
/// generational remembered-set tracking whenever an in-heap [`GcField`] is mutated.
pub struct WriteBarrier<'a, 'gc> {
    record_write: &'a mut dyn FnMut(CompressedPtr, CompressedPtr, CompressedPtr),
    _brand: PhantomData<fn(&'gc ()) -> &'gc ()>,
}

impl<'a, 'gc> WriteBarrier<'a, 'gc> {
    pub fn new(
        record_write: &'a mut dyn FnMut(CompressedPtr, CompressedPtr, CompressedPtr),
    ) -> Self {
        Self {
            record_write,
            _brand: PhantomData,
        }
    }

    /// Mutates `field` on `owner` to `new_val`, firing both the SATB pre-write barrier (capturing
    /// the overwritten pointer if marking is active) and generational old-to-young barrier.
    pub fn write<O: ?Sized, V: ?Sized>(
        &mut self,
        owner: Gc<'gc, O>,
        field: &GcField<V>,
        new_val: Option<Gc<'gc, V>>,
    ) {
        let new_ptr = new_val.map_or(CompressedPtr::NULL, Gc::compressed);
        let old_ptr = field.swap_with_barrier(new_ptr);
        (self.record_write)(owner.compressed(), old_ptr, new_ptr);
    }
}

impl fmt::Debug for WriteBarrier<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteBarrier").finish_non_exhaustive()
    }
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

    pub(crate) fn apply_forwarding(&mut self, forwarding: &HashMap<CompressedPtr, CompressedPtr>) {
        for slot in &mut self.slots {
            if slot.active
                && let Some(&moved) = forwarding.get(&slot.ptr)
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
            impl Trace for $ty {
                fn trace(&self, _tracer: &mut Tracer<'_>) {}
                fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}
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
);

impl Trace for NodeSlot {
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}

    fn dom_node_slot(&self) -> Option<NodeSlot> {
        Some(*self)
    }
}

impl Trace for CompressedPtr {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark_compressed(*self);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        updater.update_compressed(self);
    }
}

impl<T: Trace> Trace for Option<T> {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        if let Some(inner) = self {
            inner.trace(tracer);
        }
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        if let Some(inner) = self {
            inner.update_pointers(updater);
        }
    }

    fn dom_node_slot(&self) -> Option<NodeSlot> {
        self.as_ref().and_then(Trace::dom_node_slot)
    }
}

impl<T: Trace> Trace for Vec<T> {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        for item in self {
            item.trace(tracer);
        }
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        for item in self {
            item.update_pointers(updater);
        }
    }
}

impl<T: Trace> Trace for Box<T> {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        (**self).trace(tracer);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        (**self).update_pointers(updater);
    }

    fn dom_node_slot(&self) -> Option<NodeSlot> {
        (**self).dom_node_slot()
    }
}

impl<T: Trace, const N: usize> Trace for [T; N] {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        for item in self {
            item.trace(tracer);
        }
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        for item in self {
            item.update_pointers(updater);
        }
    }
}

impl<A: Trace, B: Trace> Trace for (A, B) {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.0.trace(tracer);
        self.1.trace(tracer);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        self.0.update_pointers(updater);
        self.1.update_pointers(updater);
    }
}

/// Built-in Dual-Region DOM node GC cell pairing an inline [`NodeSlot`] with GC-traced JS/DOM payload.
///
/// When swept by [`crate::GcHeap`], `slot` is automatically returned to the registered
/// [`ae_base::SlotAllocator`] reclamation hook.
#[derive(Debug)]
pub struct DomNodeCell<T: Trace> {
    /// Generational index into pinned Struct-of-Arrays DOM structural/style/layout tables.
    pub slot: NodeSlot,
    /// JS-visible properties, expandos, or child GC references stored in the unified heap.
    pub payload: T,
}

impl<T: Trace> DomNodeCell<T> {
    /// Constructs a new DOM node GC cell bound to `slot`.
    #[must_use]
    pub const fn new(slot: NodeSlot, payload: T) -> Self {
        Self { slot, payload }
    }
}

impl<T: Trace> Trace for DomNodeCell<T> {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.payload.trace(tracer);
    }

    fn update_pointers(&mut self, updater: &mut PointerUpdater<'_>) {
        self.payload.update_pointers(updater);
    }

    fn dom_node_slot(&self) -> Option<NodeSlot> {
        Some(self.slot)
    }
}
