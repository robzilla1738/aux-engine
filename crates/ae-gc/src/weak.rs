//! Weakness primitives: [`WeakRef<T>`], [`FinalizationRegistryId`], and Ephemeron `WeakMap`.
//!
//! Spec: SPEC.md §9 (Weakness & Ephemerons), ECMA-262 §26.1 (`WeakRef`),
//! §26.2 (`FinalizationRegistry`), §24.3 (`WeakMap`).
//!
//! - [`WeakRef<T>`] clears automatically to `None` after Final Remark if its referent is White.
//!   Dereferencing a live `WeakRef` during active SATB marking triggers the SATB weak read barrier.
//! - [`FinalizationTable`] enqueues held values for swept targets so the host event loop can
//!   schedule cleanup callbacks, supporting explicit unregistration tokens.
//! - [`EphemeronTable`] runs an iterative fixpoint loop during Final Remark: a value is marked
//!   iff its key is marked, accurately breaking key-value cycles while preserving multi-hop chains.

#![allow(unsafe_code)]

use std::any::{TypeId, type_name};
use std::fmt;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use crate::cage::CompressedPtr;
use crate::forwarding::ForwardingTable;
use crate::rooting::{PointerUpdater, Trace, Tracer};

static NEXT_WEAK_TABLE_ID: AtomicU64 = AtomicU64::new(1);

/// Weak handle to a GC-managed object of type `T`.
///
/// Automatically clears when the referent becomes unreachable and is swept. Handles are not
/// `Copy`: cloning shares the same logical weak reference, and destruction of the final clone
/// retires/reuses the underlying trusted-space slot instead of leaking its identifier forever.
pub struct WeakRef<T: 'static> {
    table_id: u64,
    id: u32,
    generation: u64,
    lease: Arc<WeakLease>,
    _marker: PhantomData<fn() -> T>,
}

#[derive(Debug)]
pub(crate) struct WeakLease {
    _private: (),
}

impl<T: 'static> WeakRef<T> {
    pub(crate) fn new(table_id: u64, id: u32, generation: u64, lease: Arc<WeakLease>) -> Self {
        Self {
            table_id,
            id,
            generation,
            lease,
            _marker: PhantomData,
        }
    }

    pub(crate) const fn table_id(&self) -> u64 {
        self.table_id
    }

    pub(crate) const fn id(&self) -> u32 {
        self.id
    }

    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) const fn lease(&self) -> &Arc<WeakLease> {
        &self.lease
    }
}

impl<T: 'static> Clone for WeakRef<T> {
    fn clone(&self) -> Self {
        Self {
            table_id: self.table_id,
            id: self.id,
            generation: self.generation,
            lease: Arc::clone(&self.lease),
            _marker: PhantomData,
        }
    }
}

impl<T: 'static> PartialEq for WeakRef<T> {
    fn eq(&self, other: &Self) -> bool {
        self.table_id == other.table_id
            && self.id == other.id
            && self.generation == other.generation
            && Arc::ptr_eq(&self.lease, &other.lease)
    }
}

impl<T: 'static> Eq for WeakRef<T> {}

impl<T: 'static> fmt::Debug for WeakRef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "WeakRef<{}>({}@{})",
            type_name::<T>(),
            self.id,
            self.generation
        )
    }
}

// SAFETY: WeakRef intentionally contributes no strong GC edges; relocation is performed by WeakTable.
// The Arc lease is host-memory liveness metadata, not a reference to a cage object.
unsafe impl<T: 'static> Trace for WeakRef<T> {
    // WeakRef does NOT keep its referent alive during strong tracing.
    fn trace(&self, _tracer: &mut Tracer<'_>) {}

    // Target relocation is handled directly in `WeakTable::apply_forwarding`.
    fn update_pointers(&mut self, _updater: &mut PointerUpdater<'_>) {}

    // No strong edges at all.
    const BARRIERED_EDGES: bool = true;
}

#[derive(Debug)]
struct WeakSlot {
    generation: u64,
    type_id: TypeId,
    target: Option<CompressedPtr>,
    lease: Weak<WeakLease>,
    active: bool,
}

/// Out-of-cage Trusted Space table managing all [`WeakRef<T>`] entries.
///
/// Slots are reused only after the final clone of their handle is dropped and the generation is
/// advanced. This gives cheap amortized reclamation while preventing stale-handle ABA resurrection.
#[derive(Debug)]
pub(crate) struct WeakTable {
    table_id: u64,
    slots: Vec<WeakSlot>,
    free_slots: Vec<u32>,
    scan_cursor: usize,
}

impl Default for WeakTable {
    fn default() -> Self {
        Self::new()
    }
}

impl WeakTable {
    pub(crate) fn new() -> Self {
        Self {
            table_id: NEXT_WEAK_TABLE_ID.fetch_add(1, Ordering::Relaxed),
            slots: Vec::new(),
            free_slots: Vec::new(),
            scan_cursor: 0,
        }
    }

    fn retire_slot(&mut self, index: usize) {
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };
        if !slot.active || slot.lease.upgrade().is_some() {
            return;
        }
        slot.active = false;
        slot.target = None;
        slot.lease = Weak::new();
        if let Some(next_generation) = slot.generation.checked_add(1) {
            slot.generation = next_generation;
            if let Ok(id) = u32::try_from(index) {
                self.free_slots.push(id);
            }
        }
    }

    /// Amortized dead-handle retirement. One newly created weak ref pays for at most a small
    /// fixed scan slice, so create/drop loops cannot grow the slot table without bound.
    fn retire_dead_handles_amortized(&mut self) {
        if self.slots.is_empty() {
            self.scan_cursor = 0;
            return;
        }
        for _ in 0..16 {
            if self.scan_cursor >= self.slots.len() {
                self.scan_cursor = 0;
            }
            let index = self.scan_cursor;
            self.scan_cursor += 1;
            if self
                .slots
                .get(index)
                .is_some_and(|slot| slot.active && slot.lease.upgrade().is_none())
            {
                self.retire_slot(index);
            }
        }
    }

    fn retire_all_dead_handles(&mut self) {
        for index in 0..self.slots.len() {
            if self
                .slots
                .get(index)
                .is_some_and(|slot| slot.active && slot.lease.upgrade().is_none())
            {
                self.retire_slot(index);
            }
        }
    }

    pub(crate) fn create<T: 'static>(
        &mut self,
        target: CompressedPtr,
    ) -> Result<WeakRef<T>, crate::error::GcError> {
        self.retire_dead_handles_amortized();
        let lease = Arc::new(WeakLease { _private: () });
        if let Some(id) = self.free_slots.pop() {
            let slot = self.slots.get_mut(id as usize).ok_or(
                crate::error::GcError::InvalidConfiguration("weak free-list slot out of range"),
            )?;
            slot.type_id = TypeId::of::<T>();
            slot.target = Some(target);
            slot.lease = Arc::downgrade(&lease);
            slot.active = true;
            return Ok(WeakRef::new(self.table_id, id, slot.generation, lease));
        }
        let id = u32::try_from(self.slots.len()).map_err(|_| {
            crate::error::GcError::InvalidConfiguration("weak-reference table exhausted")
        })?;
        self.slots.push(WeakSlot {
            generation: 1,
            type_id: TypeId::of::<T>(),
            target: Some(target),
            lease: Arc::downgrade(&lease),
            active: true,
        });
        Ok(WeakRef::new(self.table_id, id, 1, lease))
    }

    pub(crate) fn deref<T: 'static>(&self, weak: &WeakRef<T>) -> Option<CompressedPtr> {
        if weak.table_id() != self.table_id {
            return None;
        }
        let slot = self.slots.get(weak.id() as usize)?;
        if !slot.active || slot.generation != weak.generation() || slot.type_id != TypeId::of::<T>()
        {
            return None;
        }
        let slot_lease = slot.lease.upgrade()?;
        if !Arc::ptr_eq(&slot_lease, weak.lease()) {
            return None;
        }
        slot.target
    }

    /// Clears all weak refs whose target is not live/marked according to `is_alive`.
    pub(crate) fn clear_unmarked(
        &mut self,
        mut is_alive: impl FnMut(CompressedPtr) -> bool,
    ) -> usize {
        self.retire_all_dead_handles();
        let mut cleared = 0;
        for slot in &mut self.slots {
            if let Some(target) = slot.target
                && !is_alive(target)
            {
                slot.target = None;
                cleared += 1;
            }
        }
        cleared
    }

    /// Updates live weak targets after moving GC (nursery scavenge or Immix evacuation).
    pub(crate) fn apply_forwarding(&mut self, forwarding: &ForwardingTable) {
        for slot in &mut self.slots {
            if let Some(target) = slot.target
                && let Some(moved) = forwarding.get(target)
            {
                slot.target = Some(moved);
            }
        }
    }

    /// Iterates all currently non-cleared weak targets (for runtime invariant auditing).
    pub(crate) fn live_targets(&self) -> impl Iterator<Item = CompressedPtr> + '_ {
        self.slots.iter().filter_map(|s| s.target)
    }

    pub(crate) fn allocated_slots(&self) -> usize {
        self.slots.len()
    }
}

/// Identifier of a registered `FinalizationRegistry` instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FinalizationRegistryId(pub u64);

/// Queued finalization notification ready to be delivered to the host event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinalizationRecord {
    /// Registry that owned the finalized target.
    pub registry: FinalizationRegistryId,
    /// User-supplied opaque held value (`u64`, e.g., NaN-boxed `JsValue` bits or token).
    pub held_value: u64,
    /// Optional GC-managed held object (kept strongly rooted while registered).
    pub held_gc: Option<CompressedPtr>,
}

#[derive(Debug)]
struct FinalizationEntry {
    registry: FinalizationRegistryId,
    target: CompressedPtr,
    held_value: u64,
    held_gc: Option<CompressedPtr>,
    unregister_token: Option<u64>,
}

/// Out-of-cage `FinalizationRegistry` engine queuing held values when targets die.
#[derive(Debug, Default)]
pub(crate) struct FinalizationTable {
    next_registry_id: u64,
    entries: Vec<FinalizationEntry>,
    pending: Vec<FinalizationRecord>,
}

impl FinalizationTable {
    pub(crate) const fn new() -> Self {
        Self {
            next_registry_id: 1,
            entries: Vec::new(),
            pending: Vec::new(),
        }
    }

    pub(crate) fn create_registry(&mut self) -> FinalizationRegistryId {
        let id = FinalizationRegistryId(self.next_registry_id);
        self.next_registry_id = self.next_registry_id.checked_add(1).unwrap_or(1);
        id
    }

    pub(crate) fn register(
        &mut self,
        registry: FinalizationRegistryId,
        target: CompressedPtr,
        held_value: u64,
        held_gc: Option<CompressedPtr>,
        unregister_token: Option<u64>,
    ) {
        self.entries.push(FinalizationEntry {
            registry,
            target,
            held_value,
            held_gc,
            unregister_token,
        });
    }

    /// Removes all entries in `registry` matching `unregister_token`. Returns count removed.
    pub(crate) fn unregister(
        &mut self,
        registry: FinalizationRegistryId,
        unregister_token: u64,
    ) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| {
            !(entry.registry == registry && entry.unregister_token == Some(unregister_token))
        });
        before - self.entries.len()
    }

    /// Appends all strongly-rooted `held_gc` values (registered and pending) into `out`.
    pub(crate) fn collect_held_roots(&self, out: &mut Vec<CompressedPtr>) {
        for entry in &self.entries {
            if let Some(held) = entry.held_gc
                && !held.is_null()
            {
                out.push(held);
            }
        }
        for rec in &self.pending {
            if let Some(held) = rec.held_gc
                && !held.is_null()
            {
                out.push(held);
            }
        }
    }

    /// Checks targets after Final Remark (or minor scavenge) and enqueues dead targets' held values.
    pub(crate) fn process_dead_targets(
        &mut self,
        mut is_alive: impl FnMut(CompressedPtr) -> bool,
    ) -> usize {
        let mut fired = 0;
        let mut surviving = Vec::with_capacity(self.entries.len());
        for entry in self.entries.drain(..) {
            if is_alive(entry.target) {
                surviving.push(entry);
            } else {
                self.pending.push(FinalizationRecord {
                    registry: entry.registry,
                    held_value: entry.held_value,
                    held_gc: entry.held_gc,
                });
                fired += 1;
            }
        }
        self.entries = surviving;
        fired
    }

    pub(crate) fn apply_forwarding(&mut self, forwarding: &ForwardingTable) {
        for entry in &mut self.entries {
            if let Some(moved) = forwarding.get(entry.target) {
                entry.target = moved;
            }
            if let Some(held) = entry.held_gc
                && let Some(moved) = forwarding.get(held)
            {
                entry.held_gc = Some(moved);
            }
        }
        for rec in &mut self.pending {
            if let Some(held) = rec.held_gc
                && let Some(moved) = forwarding.get(held)
            {
                rec.held_gc = Some(moved);
            }
        }
    }

    pub(crate) fn drain_pending(&mut self) -> Vec<FinalizationRecord> {
        std::mem::take(&mut self.pending)
    }

    /// Removes pending records for `registry` and leaves every other registry queued.
    pub(crate) fn drain_registry(
        &mut self,
        registry: FinalizationRegistryId,
    ) -> Vec<FinalizationRecord> {
        let mut matched = Vec::new();
        self.pending.retain(|record| {
            if record.registry == registry {
                matched.push(*record);
                false
            } else {
                true
            }
        });
        matched
    }

    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

/// Identifier of an ephemeron `WeakMap` table registered with [`crate::GcHeap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EphemeronMapId(pub u64);

#[derive(Debug, Clone, Copy)]
struct EphemeronEntry {
    map_id: EphemeronMapId,
    key: CompressedPtr,
    value: CompressedPtr,
}

/// Out-of-cage Ephemeron `WeakMap` table solved via iterative fixpoint during Final Remark.
#[derive(Debug, Default)]
pub(crate) struct EphemeronTable {
    next_map_id: u64,
    entries: Vec<EphemeronEntry>,
}

impl EphemeronTable {
    pub(crate) const fn new() -> Self {
        Self {
            next_map_id: 1,
            entries: Vec::new(),
        }
    }

    pub(crate) fn create_map(&mut self) -> EphemeronMapId {
        let id = EphemeronMapId(self.next_map_id);
        self.next_map_id = self.next_map_id.checked_add(1).unwrap_or(1);
        id
    }

    /// Inserts or updates `(key -> value)` in ephemeron `map_id`.
    /// Returns the overwritten previous value when `key` was already present.
    pub(crate) fn set(
        &mut self,
        map_id: EphemeronMapId,
        key: CompressedPtr,
        value: CompressedPtr,
    ) -> Option<CompressedPtr> {
        for entry in &mut self.entries {
            if entry.map_id == map_id && entry.key == key {
                let previous = entry.value;
                entry.value = value;
                return Some(previous);
            }
        }
        self.entries.push(EphemeronEntry { map_id, key, value });
        None
    }

    /// Looks up the value mapped by `key` in `map_id`.
    pub(crate) fn get(&self, map_id: EphemeronMapId, key: CompressedPtr) -> Option<CompressedPtr> {
        self.entries
            .iter()
            .find(|e| e.map_id == map_id && e.key == key)
            .map(|e| e.value)
    }

    /// Removes `key` from `map_id`. Returns the removed value if an entry existed.
    pub(crate) fn delete(
        &mut self,
        map_id: EphemeronMapId,
        key: CompressedPtr,
    ) -> Option<CompressedPtr> {
        let index = self
            .entries
            .iter()
            .position(|e| e.map_id == map_id && e.key == key)?;
        Some(self.entries.swap_remove(index).value)
    }

    /// Returns all values whose key satisfies `is_marked(key)` while `value` is not yet marked.
    ///
    /// Called repeatedly in the Final Remark fixpoint loop until it returns empty.
    pub(crate) fn collect_newly_reachable_values(
        &self,
        mut is_marked: impl FnMut(CompressedPtr) -> bool,
    ) -> Vec<CompressedPtr> {
        let mut to_mark = Vec::new();
        for entry in &self.entries {
            if is_marked(entry.key) && !is_marked(entry.value) {
                to_mark.push(entry.value);
            }
        }
        to_mark
    }

    /// Clears all ephemeron entries whose key did not survive marking/scavenge.
    pub(crate) fn sweep_dead_keys(
        &mut self,
        mut is_alive: impl FnMut(CompressedPtr) -> bool,
    ) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| is_alive(entry.key));
        before - self.entries.len()
    }

    /// Updates keys and values after moving collection.
    pub(crate) fn apply_forwarding(&mut self, forwarding: &ForwardingTable) {
        for entry in &mut self.entries {
            if let Some(moved_k) = forwarding.get(entry.key) {
                entry.key = moved_k;
            }
            if let Some(moved_v) = forwarding.get(entry.value) {
                entry.value = moved_v;
            }
        }
    }

    /// Iterates `(key, value)` pairs for runtime invariant auditing.
    pub(crate) fn entries_iter(&self) -> impl Iterator<Item = (CompressedPtr, CompressedPtr)> + '_ {
        self.entries.iter().map(|e| (e.key, e.value))
    }

    /// High-water map id and every live entry, for an offset-preserving heap snapshot.
    pub(crate) fn export_snapshot(&self) -> (u64, Vec<(u64, CompressedPtr, CompressedPtr)>) {
        let entries = self
            .entries
            .iter()
            .map(|entry| (entry.map_id.0, entry.key, entry.value))
            .collect();
        (self.next_map_id, entries)
    }

    /// Replaces the table with snapshot state. The next id stays above every restored map.
    pub(crate) fn import_snapshot(
        &mut self,
        next_map_id: u64,
        entries: Vec<(u64, CompressedPtr, CompressedPtr)>,
    ) {
        let mut next = next_map_id.max(1);
        self.entries = entries
            .into_iter()
            .map(|(map_id, key, value)| {
                if map_id >= next {
                    next = map_id.saturating_add(1).max(1);
                }
                EphemeronEntry {
                    map_id: EphemeronMapId(map_id),
                    key,
                    value,
                }
            })
            .collect();
        self.next_map_id = next;
    }
}
