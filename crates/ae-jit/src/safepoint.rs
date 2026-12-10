//! Safepoint stack maps and precise root publication for compiled frames.
//!
//! Spec: SPEC.md §9 (compile-time precise rooting, safepoints, automatic write
//! barriers) and §14 (a Tier 1 baseline frame shares the interpreter frame
//! layout; loop OSR and deopt are exact).
//!
//! # The problem
//!
//! A compiled frame keeps its JavaScript values in the same storage as the
//! interpreter frame. [`FrameLayout`] describes `registers` tagged slots, then
//! `tagged_spills`, then `raw_spills`: a tagged slot holds one NaN-boxed value
//! word plus one GC capability, a raw slot holds an unboxed `i64`/binary64 and
//! is never an edge.
//!
//! A moving collection can run at any safepoint between mutator epochs. At that
//! safepoint every live capability in the frame must be visible to the
//! collector as a root and must be rewritten when its object moves. The frame
//! image cannot do that on its own: `Gc<'gc, T>` handles are branded to one
//! mutation epoch and do not survive the collection.
//!
//! # The protocol
//!
//! Every *live* tagged slot is published as one persistent heap root of type
//! [`GcField<T>`], where `T` is the VM's tagged cell type. The slot's
//! capability lives in that one-word cell, not in the frame image:
//!
//! * allocate: `GcScope::alloc(GcField::null())`, then `GcScope::root`
//! * write: `GcScope::write_field` (SATB pre-write + generational post-write)
//! * read: `GcScope::handle_from_root`, then `GcScope::read_field`
//!
//! `T` is a type parameter because this crate cannot name `ae-js-vm`'s private
//! `JsCell`. A VM-side caller in `ae-js-vm` instantiates `CompiledFrame<JsCell>`
//! without any public re-export; a host with its own traceable payload
//! instantiates that instead. The publication itself is type-agnostic.
//!
//! The collector already does everything else: [`ae_gc::Root`] entries are
//! seeds for minor discovery and the SATB neck, `Trace for GcField` marks the
//! target, [`ae_gc::PointerUpdater::update_field`] rewrites it on a move, and
//! `RootRegistry::apply_forwarding` moves the slot cell itself. No second root
//! set exists: the JIT never hands the collector a list of pointers to scan.
//!
//! A [`StackMap`] is published per safepoint. It says which tagged *spill*
//! slots may hold a value at that `pc` and which raw spill words are live.
//! Register slots `0 .. registers` are always part of the frame image, the
//! same rule `Registers::edges` uses, so only spill liveness is stored. A
//! capability published for a slot the map does not cover is a typed
//! [`SafepointError::UnlistedRoot`], never dropped silently: a stack map that
//! disagrees with the code would either leak an object or collect a live one.
//!
//! Publication also unroots every slot that is no longer live. A dead register
//! or spill therefore cannot keep garbage alive, and the slot cells become
//! collectable as soon as the frame deopts, returns, or re-publishes.
//!
//! # Deopt
//!
//! [`CompiledFrame::deopt`] consumes the publication and returns the live
//! slots' *current* capabilities. The consumer writes them back into the
//! interpreter register file and rebuilds each value word from its capability
//! (`Registers::refresh_bits`'s rule: the capability is authoritative and the
//! bits are its cache). The collector never touches the value words, so a deopt
//! after a move is exact.
//!
//! # What is not published
//!
//! Compiled machine registers are a read cache. The write-through rule in
//! `ae_js_vm::frame` ("the frame slot is authoritative at every safepoint and
//! call") is the precondition of this protocol: by the time a safepoint
//! publishes, a tagged value that lived in a machine register has already been
//! written to its frame slot. There is no stack map for the arm64 register file
//! because compiled code never leaves a tagged value exclusively in one.
//!
//! A frame the layout cannot express is not a compiled frame at all
//! ([`FrameError::FrameTooLarge`]); it stays in the interpreter.

use std::fmt;

use ae_gc::{Gc, GcError, GcField, GcScope, Root};
use ae_js_vm::frame::{FrameError, FrameLayout};
use ae_js_vm::jit::Tier1Region;

/// One safepoint publication could not be built or applied.
#[derive(Debug)]
pub enum SafepointError {
    /// The layout is not a compiled frame (too large, or index overflow).
    Layout(FrameError),
    /// A tagged slot index is outside the frame image.
    TaggedSlotOutOfRange {
        /// Requested slot.
        slot: u32,
        /// Tagged slots the layout has.
        tagged_slots: u32,
    },
    /// A raw spill index is outside the frame image.
    RawSlotOutOfRange {
        /// Requested raw slot.
        index: u32,
        /// Raw slots the layout has.
        raw_slots: u32,
    },
    /// Two stack maps claim the same `pc`.
    DuplicateSafepoint {
        /// The duplicated program counter.
        pc: u32,
    },
    /// No stack map covers this `pc`. A safepoint never publishes an unlisted
    /// address.
    UnmappedSafepoint {
        /// The requested program counter.
        pc: u32,
        /// Safepoints the table does cover.
        covered: usize,
    },
    /// A capability was published for a slot the stack map does not mark live.
    UnlistedRoot {
        /// The safepoint being published.
        pc: u32,
        /// The uncovered slot.
        slot: u32,
        /// Tagged spills the layout has; registers are always live.
        tagged_spills: u32,
    },
    /// The caller's tagged slot list does not match the layout.
    SlotCountMismatch {
        /// Slots the layout requires.
        expected: u32,
        /// Slots the caller supplied.
        got: usize,
    },
    /// A stack map's geometry does not match the table's layout.
    MapLayoutMismatch {
        /// Program counter of the rejected map.
        pc: u32,
    },
    /// A guard's snapshot names a register outside the layout.
    RegionRegisterOutOfRange {
        /// Guard program counter.
        pc: u32,
        /// The named register.
        register: u32,
        /// Registers the layout has.
        registers: u32,
    },
    /// A rooted slot has no target. Publication always binds a live root, so
    /// this is a broken invariant, not a state the runtime may continue from.
    DanglingSlotRoot {
        /// The slot whose root is null.
        slot: u32,
    },
    /// The frame has no publication to deopt.
    NotPublished,
    /// The heap rejected a root, allocation, or field write.
    Heap(GcError),
}

impl fmt::Display for SafepointError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(error) => write!(formatter, "not a compiled frame: {error}"),
            Self::TaggedSlotOutOfRange { slot, tagged_slots } => {
                write!(
                    formatter,
                    "tagged slot {slot} is outside {tagged_slots} tagged slots"
                )
            }
            Self::RawSlotOutOfRange { index, raw_slots } => {
                write!(
                    formatter,
                    "raw spill {index} is outside {raw_slots} raw slots"
                )
            }
            Self::DuplicateSafepoint { pc } => {
                write!(formatter, "two stack maps claim safepoint pc {pc}")
            }
            Self::UnmappedSafepoint { pc, covered } => write!(
                formatter,
                "no stack map covers safepoint pc {pc}; the table has {covered} safepoints"
            ),
            Self::UnlistedRoot {
                pc,
                slot,
                tagged_spills,
            } => write!(
                formatter,
                "safepoint pc {pc} does not mark tagged slot {slot} live \
                 (registers are always live, tagged spills: {tagged_spills})"
            ),
            Self::SlotCountMismatch { expected, got } => write!(
                formatter,
                "frame publishes {got} tagged slots, the layout has {expected}"
            ),
            Self::MapLayoutMismatch { pc } => {
                write!(
                    formatter,
                    "stack map at pc {pc} has a different frame layout"
                )
            }
            Self::RegionRegisterOutOfRange {
                pc,
                register,
                registers,
            } => write!(
                formatter,
                "guard at pc {pc} names register {register} outside {registers} registers"
            ),
            Self::DanglingSlotRoot { slot } => {
                write!(formatter, "published slot {slot} lost its root target")
            }
            Self::NotPublished => write!(formatter, "the frame has no safepoint publication"),
            Self::Heap(error) => write!(formatter, "heap rejected the publication: {error}"),
        }
    }
}

impl std::error::Error for SafepointError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Layout(error) => Some(error),
            Self::Heap(error) => Some(error),
            _ => None,
        }
    }
}

impl From<FrameError> for SafepointError {
    fn from(error: FrameError) -> Self {
        Self::Layout(error)
    }
}

impl From<GcError> for SafepointError {
    fn from(error: GcError) -> Self {
        Self::Heap(error)
    }
}

/// Live tagged and raw slots at one compiled-frame safepoint.
///
/// Registers `0 .. layout.registers()` are live by definition of the frame
/// image and need no bit. Tagged spills are opt-in per map; a raw spill has no
/// capability word and can never become a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackMap {
    pc: u32,
    registers: u32,
    live_tagged: Box<[bool]>,
    live_raw: Box<[bool]>,
}

impl StackMap {
    /// A map with only the register area live.
    #[must_use]
    pub fn new(layout: &FrameLayout, pc: u32) -> Self {
        Self {
            pc,
            registers: layout.registers(),
            live_tagged: vec![false; usize::try_from(layout.tagged_slots()).unwrap_or(0)]
                .into_boxed_slice(),
            live_raw: vec![false; usize::try_from(layout.raw_spills()).unwrap_or(0)]
                .into_boxed_slice(),
        }
    }

    /// The safepoint program counter.
    #[must_use]
    pub const fn pc(&self) -> u32 {
        self.pc
    }

    /// Registers in the frame image. All of them are live.
    #[must_use]
    pub const fn registers(&self) -> u32 {
        self.registers
    }

    /// Tagged slots, registers included.
    #[must_use]
    pub fn tagged_slots(&self) -> u32 {
        u32::try_from(self.live_tagged.len()).unwrap_or(u32::MAX)
    }

    /// Raw spill slots.
    #[must_use]
    pub fn raw_slots(&self) -> u32 {
        u32::try_from(self.live_raw.len()).unwrap_or(u32::MAX)
    }

    /// Marks one tagged slot live.
    ///
    /// A register is already live and stays live; the call is accepted, not
    /// rejected.
    ///
    /// # Errors
    /// Returns [`SafepointError::TaggedSlotOutOfRange`] when `slot` is outside
    /// the tagged area.
    pub fn mark_tagged(&mut self, slot: u32) -> Result<(), SafepointError> {
        if slot < self.registers {
            return Ok(());
        }
        let Some(entry) = usize::try_from(slot)
            .ok()
            .and_then(|index| self.live_tagged.get_mut(index))
        else {
            return Err(SafepointError::TaggedSlotOutOfRange {
                slot,
                tagged_slots: self.tagged_slots(),
            });
        };
        *entry = true;
        Ok(())
    }

    /// Marks one raw spill word live. This is bookkeeping for deopt: a raw word
    /// is never scanned, so it is never a root.
    ///
    /// # Errors
    /// Returns [`SafepointError::RawSlotOutOfRange`] when `index` is outside the
    /// raw area.
    pub fn mark_raw(&mut self, index: u32) -> Result<(), SafepointError> {
        let Some(entry) = usize::try_from(index)
            .ok()
            .and_then(|index| self.live_raw.get_mut(index))
        else {
            return Err(SafepointError::RawSlotOutOfRange {
                index,
                raw_slots: self.raw_slots(),
            });
        };
        *entry = true;
        Ok(())
    }

    /// Whether `slot` may hold a capability at this safepoint.
    #[must_use]
    pub fn is_live(&self, slot: u32) -> bool {
        if slot < self.registers {
            return true;
        }
        usize::try_from(slot)
            .ok()
            .and_then(|index| self.live_tagged.get(index))
            .copied()
            .unwrap_or(false)
    }

    /// Whether raw spill `index` holds a live word at this safepoint.
    #[must_use]
    pub fn is_raw_live(&self, index: u32) -> bool {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.live_raw.get(index))
            .copied()
            .unwrap_or(false)
    }

    /// Every live tagged slot in slot order: registers first, then marked
    /// spills. Positions are bytecode register numbers and spill indices, so
    /// this is exactly the root set a safepoint publishes.
    pub fn live_tagged(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.tagged_slots()).filter(move |slot| self.is_live(*slot))
    }

    /// Live tagged spill count, registers excluded.
    #[must_use]
    pub fn live_spills(&self) -> u32 {
        self.live_tagged
            .iter()
            .filter(|live| **live)
            .count()
            .try_into()
            .unwrap_or(u32::MAX)
    }
}

/// Stack maps for one compiled frame, keyed by bytecode `pc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafepointTable {
    layout: FrameLayout,
    maps: Vec<StackMap>,
}

impl SafepointTable {
    /// An empty table for `layout`.
    #[must_use]
    pub const fn new(layout: FrameLayout) -> Self {
        Self {
            layout,
            maps: Vec::new(),
        }
    }

    /// The frame geometry every map must match.
    #[must_use]
    pub const fn layout(&self) -> &FrameLayout {
        &self.layout
    }

    /// Safepoints the table covers.
    #[must_use]
    pub fn covered(&self) -> usize {
        self.maps.len()
    }

    /// Inserts one map, keeping the table ordered by `pc`.
    ///
    /// # Errors
    /// Returns [`SafepointError::MapLayoutMismatch`] when the map was built for
    /// different frame geometry, or [`SafepointError::DuplicateSafepoint`] when
    /// `pc` is already covered.
    pub fn insert(&mut self, map: StackMap) -> Result<(), SafepointError> {
        if map.registers() != self.layout.registers()
            || map.tagged_slots() != self.layout.tagged_slots()
            || map.raw_slots() != self.layout.raw_spills()
        {
            return Err(SafepointError::MapLayoutMismatch { pc: map.pc() });
        }
        match self.maps.binary_search_by_key(&map.pc(), StackMap::pc) {
            Ok(_) => Err(SafepointError::DuplicateSafepoint { pc: map.pc() }),
            Err(position) => {
                self.maps.insert(position, map);
                Ok(())
            }
        }
    }

    /// The map covering `pc`, if any.
    #[must_use]
    pub fn lookup(&self, pc: u32) -> Option<&StackMap> {
        self.maps
            .binary_search_by_key(&pc, StackMap::pc)
            .ok()
            .and_then(|position| self.maps.get(position))
    }

    /// Builds the stack maps a guarded region publishes: one at region entry
    /// and one per guard.
    ///
    /// A region safepoint can resume the interpreter at that `pc`, and the
    /// interpreter's continuation may read any register, so every register is
    /// live. Each guard snapshot slot must name a register inside the layout;
    /// an out-of-range register is a typed error, never a silently trimmed map.
    ///
    /// # Errors
    /// Returns [`SafepointError::RegionRegisterOutOfRange`] for a snapshot
    /// register outside the layout, or a map insertion error.
    pub fn from_region(layout: FrameLayout, region: &Tier1Region) -> Result<Self, SafepointError> {
        let mut table = Self::new(layout);
        table.insert_if_absent(StackMap::new(&layout, region.start_pc));
        for site in &region.guards {
            for slot in &site.slots {
                if slot.register >= layout.registers() {
                    return Err(SafepointError::RegionRegisterOutOfRange {
                        pc: site.pc,
                        register: slot.register,
                        registers: layout.registers(),
                    });
                }
            }
            table.insert_if_absent(StackMap::new(&layout, site.pc));
        }
        Ok(table)
    }

    /// Inserts a map only when its `pc` is not covered yet. Repeated entry and
    /// guard addresses in one region describe one safepoint.
    fn insert_if_absent(&mut self, map: StackMap) {
        if self.lookup(map.pc()).is_none() {
            // The map is built from this table's own layout, so the geometry
            // check cannot fail; a duplicate is impossible after the lookup.
            let _ = self.insert(map);
        }
    }
}

/// One live tagged slot's root, read back inside an epoch.
///
/// `T` is the VM's tagged cell type. The JIT crate cannot name `JsCell`, so the
/// publication is generic over it: `ae-js-vm` instantiates
/// `CompiledFrame<JsCell>`, and a host that owns its own traceable payload uses
/// that type instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveRoot<'gc, T: 'static> {
    slot: u32,
    cell: Gc<'gc, T>,
}

impl<'gc, T: 'static> LiveRoot<'gc, T> {
    /// Tagged slot index: a bytecode register number or a tagged spill.
    #[must_use]
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// The slot's current capability. Valid for this epoch only.
    #[must_use]
    pub const fn cell(self) -> Gc<'gc, T> {
        self.cell
    }
}

/// What one publication observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Publication {
    pc: u32,
    roots: u32,
    cleared: u32,
}

impl Publication {
    /// The safepoint that was published.
    #[must_use]
    pub const fn pc(self) -> u32 {
        self.pc
    }

    /// Live roots the publication registered.
    #[must_use]
    pub const fn roots(self) -> u32 {
        self.roots
    }

    /// Roots the publication unregistered because the safepoint no longer
    /// marks their slot live.
    #[must_use]
    pub const fn cleared(self) -> u32 {
        self.cleared
    }
}

/// A compiled frame's published root set, plus the stack maps that produced it.
///
/// The frame image itself is not stored here: the interpreter or the compiled
/// leaf owns the tagged value words and raw spills. This structure owns exactly
/// the capabilities, one persistent root per live tagged slot, so a moving
/// collection sees and rewrites them without a second root set.
pub struct CompiledFrame<T: 'static> {
    safepoints: SafepointTable,
    slots: Vec<Option<Root<GcField<T>>>>,
    published_pc: Option<u32>,
    publications: u64,
}

impl<T: 'static> fmt::Debug for CompiledFrame<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompiledFrame")
            .field("safepoints", &self.safepoints)
            .field("slots", &self.slots.len())
            .field("live_roots", &self.live_roots())
            .field("published_pc", &self.published_pc)
            .field("publications", &self.publications)
            .finish()
    }
}

impl<T: 'static> CompiledFrame<T> {
    /// A frame publication with no live roots.
    ///
    /// The tagged area is sized from the table's layout; registers and spills
    /// stay unrooted until [`CompiledFrame::publish`] binds them.
    #[must_use]
    pub fn new(safepoints: SafepointTable) -> Self {
        let slots = (0..usize::try_from(safepoints.layout().tagged_slots()).unwrap_or(0))
            .map(|_| None)
            .collect();
        Self {
            safepoints,
            slots,
            published_pc: None,
            publications: 0,
        }
    }

    /// Builds the publication for a function's own frame layout.
    ///
    /// # Errors
    /// Returns [`SafepointError::Layout`] when the function's register file does
    /// not fit a compiled frame.
    pub fn for_function(func: &ae_js_bytecode::ByteFunc) -> Result<Self, SafepointError> {
        let layout = FrameLayout::for_function(func)?;
        Ok(Self::new(SafepointTable::new(layout)))
    }

    /// The frame geometry.
    #[must_use]
    pub const fn layout(&self) -> &FrameLayout {
        self.safepoints.layout()
    }

    /// The frame's stack maps.
    #[must_use]
    pub const fn safepoints(&self) -> &SafepointTable {
        &self.safepoints
    }

    /// The safepoint currently published, if any.
    #[must_use]
    pub const fn published_pc(&self) -> Option<u32> {
        self.published_pc
    }

    /// Live roots currently registered.
    #[must_use]
    pub fn live_roots(&self) -> u32 {
        self.slots
            .iter()
            .filter(|slot| slot.is_some())
            .count()
            .try_into()
            .unwrap_or(u32::MAX)
    }

    /// Publications this frame has applied.
    #[must_use]
    pub const fn publications(&self) -> u64 {
        self.publications
    }

    /// Publishes the safepoint at `pc` with `tagged` tagged-slot capabilities.
    ///
    /// `tagged[i]` is the capability of tagged slot `i` at this safepoint;
    /// `None` means the slot holds an immediate or is dead. The list must have
    /// exactly [`FrameLayout::tagged_slots`] entries, registers first.
    ///
    /// Every live slot with a capability is bound to one persistent root. A
    /// slot that is no longer live is unrooted, so the publication is the
    /// frame's complete root set, not an addition to a previous one.
    ///
    /// # Errors
    /// Returns [`SafepointError::UnmappedSafepoint`] when no map covers `pc`,
    /// [`SafepointError::SlotCountMismatch`] for a wrong slot list length,
    /// [`SafepointError::UnlistedRoot`] when a capability names a slot the map
    /// does not mark live, or [`SafepointError::Heap`] when the heap rejects a
    /// root, allocation, or field write.
    ///
    /// A map or slot-list error is detected before the root set is touched, so
    /// the previous publication survives it. A [`SafepointError::Heap`] error
    /// can leave the publication part way applied; the frame must be discarded
    /// rather than resumed.
    pub fn publish<'gc>(
        &mut self,
        scope: &mut GcScope<'gc>,
        pc: u32,
        tagged: &[Option<Gc<'gc, T>>],
    ) -> Result<Publication, SafepointError> {
        let Some(map) = self.safepoints.lookup(pc) else {
            return Err(SafepointError::UnmappedSafepoint {
                pc,
                covered: self.safepoints.covered(),
            });
        };
        let layout = *self.safepoints.layout();
        if usize::try_from(layout.tagged_slots()).ok() != Some(tagged.len()) {
            return Err(SafepointError::SlotCountMismatch {
                expected: layout.tagged_slots(),
                got: tagged.len(),
            });
        }
        let map = map.clone();
        // Validate the whole image before touching the root set, so a rejected
        // publication leaves the previous safepoint's roots exactly as they
        // were. A heap error can still abort part way (see the type docs).
        for (index, value) in tagged.iter().enumerate() {
            let slot = u32::try_from(index).unwrap_or(u32::MAX);
            if value.is_some() && !map.is_live(slot) {
                return Err(SafepointError::UnlistedRoot {
                    pc,
                    slot,
                    tagged_spills: layout.tagged_spills(),
                });
            }
        }
        let mut roots = 0_u32;
        let mut cleared = 0_u32;
        for (index, value) in tagged.iter().enumerate() {
            let slot = u32::try_from(index).unwrap_or(u32::MAX);
            if !map.is_live(slot) || value.is_none() {
                if let Some(entry) = self.slots.get_mut(index)
                    && entry.take().is_some()
                {
                    cleared = cleared.saturating_add(1);
                }
                continue;
            }
            if let Some(cell) = value {
                self.bind(scope, index, *cell)?;
                roots = roots.saturating_add(1);
            }
        }
        self.published_pc = Some(pc);
        self.publications = self.publications.saturating_add(1);
        Ok(Publication { pc, roots, cleared })
    }

    /// Binds one live tagged slot to its persistent root, allocating the root
    /// cell on first use.
    fn bind<'gc>(
        &mut self,
        scope: &mut GcScope<'gc>,
        index: usize,
        value: Gc<'gc, T>,
    ) -> Result<(), SafepointError> {
        let Some(entry) = self.slots.get_mut(index) else {
            return Err(SafepointError::TaggedSlotOutOfRange {
                slot: u32::try_from(index).unwrap_or(u32::MAX),
                tagged_slots: u32::try_from(self.slots.len()).unwrap_or(u32::MAX),
            });
        };
        let handle = if let Some(root) = entry {
            scope.handle_from_root(root)?
        } else {
            let cell = scope.alloc(GcField::<T>::null())?;
            *entry = Some(scope.root(cell)?);
            cell
        };
        scope.write_field::<GcField<T>, T>(handle, |field| field, Some(value))?;
        Ok(())
    }

    /// The live roots of the current publication, read back as handles in this
    /// epoch. After a move these are the moved objects.
    ///
    /// # Errors
    /// Returns [`SafepointError::Heap`] when a root no longer belongs to this
    /// heap or a slot cell is invalid, or [`SafepointError::DanglingSlotRoot`]
    /// when a rooted slot lost its target.
    pub fn roots<'gc>(
        &self,
        scope: &GcScope<'gc>,
    ) -> Result<Vec<LiveRoot<'gc, T>>, SafepointError> {
        let mut roots = Vec::with_capacity(self.slots.len());
        for (index, entry) in self.slots.iter().enumerate() {
            let Some(root) = entry else {
                continue;
            };
            let slot = u32::try_from(index).unwrap_or(u32::MAX);
            let cell = scope.handle_from_root(root)?;
            let Some(target) = scope.read_field::<GcField<T>, T>(cell, |field| field)? else {
                return Err(SafepointError::DanglingSlotRoot { slot });
            };
            roots.push(LiveRoot { slot, cell: target });
        }
        Ok(roots)
    }

    /// Consumes the publication and returns the live slots' current
    /// capabilities for a deopt.
    ///
    /// Every root is unregistered, so the frame no longer keeps anything alive.
    /// The returned [`DeoptFrame`] is the capability half of the rebuilt
    /// interpreter frame; the consumer refreshes each value word from its
    /// capability.
    ///
    /// # Errors
    /// Returns [`SafepointError::NotPublished`] when the frame has no
    /// publication, or the errors of [`CompiledFrame::roots`].
    pub fn deopt<'gc>(
        &mut self,
        scope: &mut GcScope<'gc>,
    ) -> Result<DeoptFrame<'gc, T>, SafepointError> {
        let Some(pc) = self.published_pc else {
            return Err(SafepointError::NotPublished);
        };
        let slots = self.roots(scope)?;
        for slot in &mut self.slots {
            *slot = None;
        }
        self.published_pc = None;
        Ok(DeoptFrame { pc, slots })
    }
}

/// The capability half of a deoptimized compiled frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeoptFrame<'gc, T: 'static> {
    pc: u32,
    slots: Vec<LiveRoot<'gc, T>>,
}

impl<'gc, T: 'static> DeoptFrame<'gc, T> {
    /// Bytecode `pc` the interpreter resumes at.
    #[must_use]
    pub const fn pc(&self) -> u32 {
        self.pc
    }

    /// Live tagged slots, in slot order.
    #[must_use]
    pub fn slots(&self) -> &[LiveRoot<'gc, T>] {
        &self.slots
    }

    /// The current capability of `slot`, if the safepoint marked it live.
    #[must_use]
    pub fn slot(&self, slot: u32) -> Option<Gc<'gc, T>> {
        self.slots
            .iter()
            .find(|root| root.slot == slot)
            .map(|root| root.cell)
    }

    /// Live tagged slots in the deopt frame.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the deopt frame has no live tagged roots.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{SafepointError, SafepointTable, StackMap};
    use ae_js_vm::frame::FrameLayout;

    fn layout() -> Result<FrameLayout, Box<dyn std::error::Error>> {
        Ok(FrameLayout::new(3, 2, 2)?)
    }

    #[test]
    fn registers_are_live_and_spills_are_opt_in() -> Result<(), Box<dyn std::error::Error>> {
        let layout = layout()?;
        let mut map = StackMap::new(&layout, 7);
        assert_eq!(map.pc(), 7);
        assert_eq!(map.live_tagged().collect::<Vec<_>>(), vec![0, 1, 2]);
        map.mark_tagged(4)?;
        assert_eq!(map.live_tagged().collect::<Vec<_>>(), vec![0, 1, 2, 4]);
        map.mark_raw(1)?;
        assert!(map.is_raw_live(1));
        assert!(!map.is_raw_live(0));
        assert!(map.is_live(1));
        assert!(!map.is_live(3));
        assert_eq!(map.live_spills(), 1);
        // A register is already live; marking it again changes nothing.
        map.mark_tagged(1)?;
        assert_eq!(map.live_tagged().count(), 4);
        Ok(())
    }

    #[test]
    fn slot_indices_are_checked_against_the_layout() -> Result<(), Box<dyn std::error::Error>> {
        let layout = layout()?;
        let mut map = StackMap::new(&layout, 3);
        assert!(matches!(
            map.mark_tagged(5),
            Err(SafepointError::TaggedSlotOutOfRange {
                slot: 5,
                tagged_slots: 5
            })
        ));
        assert!(matches!(
            map.mark_raw(2),
            Err(SafepointError::RawSlotOutOfRange {
                index: 2,
                raw_slots: 2
            })
        ));
        Ok(())
    }

    #[test]
    fn table_rejects_foreign_maps_and_duplicate_pcs() -> Result<(), Box<dyn std::error::Error>> {
        let layout = layout()?;
        let mut table = SafepointTable::new(layout);
        table.insert(StackMap::new(&layout, 10))?;
        table.insert(StackMap::new(&layout, 4))?;
        assert_eq!(table.covered(), 2);
        assert_eq!(table.lookup(4).map(StackMap::pc), Some(4));
        assert_eq!(table.lookup(10).map(StackMap::pc), Some(10));
        assert!(table.lookup(5).is_none());
        assert!(matches!(
            table.insert(StackMap::new(&layout, 4)),
            Err(SafepointError::DuplicateSafepoint { pc: 4 })
        ));
        let other = FrameLayout::new(4, 0, 0)?;
        assert!(matches!(
            table.insert(StackMap::new(&other, 20)),
            Err(SafepointError::MapLayoutMismatch { pc: 20 })
        ));
        Ok(())
    }
}
