//! Out-of-cage type-tagged External Pointer Table.
//!
//! Spec: SPEC.md §4 (32 GB Heap Sandbox Cage — External Pointer Table), §5 (Formal Verification).
//!
//! Lives completely outside the 32 GiB virtual heap cage in normal host memory (Trusted Space).
//! Any in-cage object referencing an external native resource (DOM native resource, IPC channel,
//! `ArrayBuffer` backing store, compiled JIT code handle) stores only a 32-bit [`ExternalHandle`].
//! Every dereference validates slot bounds, slot liveness, generation counter, [`ExternalTypeTag`],
//! and concrete Rust `TypeId`, making pointer forgery or type confusion from arbitrary in-cage
//! memory corruption impossible by construction.

use std::any::Any;
use std::fmt;

use crate::error::ExternalPointerError;

const INDEX_BITS: u32 = 22;
const INDEX_MASK: u32 = (1 << INDEX_BITS) - 1; // 4,194,303 max slots
const GEN_BITS: u32 = 32 - INDEX_BITS; // 10 bits -> generations 1..=1023
const GEN_MAX: u16 = (1 << GEN_BITS) - 1;

/// 16-bit type discriminator stored out-of-cage in every [`ExternalPointerTable`] slot.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalTypeTag(pub u16);

impl ExternalTypeTag {
    /// Reserved tag for native DOM platform resources.
    pub const DOM_NATIVE: Self = Self(1);
    /// Reserved tag for sandboxed IPC channel endpoints.
    pub const IPC_CHANNEL: Self = Self(2);
    /// Reserved tag for out-of-cage `ArrayBuffer` / `SharedArrayBuffer` backing stores.
    pub const BACKING_STORE: Self = Self(3);
    /// Reserved tag for compiled bytecode / JIT code handles.
    pub const COMPILED_CODE: Self = Self(4);
    /// Reserved tag for JS `WeakRef` handle boxes.
    pub const WEAK_REF: Self = Self(5);
    /// First user/subsystem custom tag value.
    pub const CUSTOM_BASE: u16 = 0x0100;

    /// Constructs a type tag from a raw `u16`.
    #[must_use]
    pub const fn new(raw: u16) -> Self {
        Self(raw)
    }

    /// Returns the raw 16-bit tag identifier.
    #[must_use]
    pub const fn raw(self) -> u16 {
        self.0
    }
}

impl fmt::Debug for ExternalTypeTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            1 => f.write_str("ExternalTypeTag::DOM_NATIVE(1)"),
            2 => f.write_str("ExternalTypeTag::IPC_CHANNEL(2)"),
            3 => f.write_str("ExternalTypeTag::BACKING_STORE(3)"),
            4 => f.write_str("ExternalTypeTag::COMPILED_CODE(4)"),
            other => write!(f, "ExternalTypeTag({other:#06x})"),
        }
    }
}

/// 32-bit in-cage handle indexing an out-of-cage [`ExternalPointerTable`] entry.
///
/// Packs a 22-bit slot index (low bits) and a non-zero 10-bit generation counter (high bits).
/// `0` is permanently null/invalid.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(transparent)]
pub struct ExternalHandle(u32);

impl ExternalHandle {
    /// Canonical null external handle (`0`).
    pub const NULL: Self = Self(0);

    /// Packs `(slot_index, generation)` into a 32-bit handle.
    pub(crate) fn pack(slot_index: u32, generation: u16) -> Option<Self> {
        if slot_index > INDEX_MASK || generation == 0 || generation > GEN_MAX {
            return None;
        }
        let raw = (u32::from(generation) << INDEX_BITS) | (slot_index & INDEX_MASK);
        Some(Self(raw))
    }

    /// Constructs a handle from raw 32-bit bits (for example, loaded from untrusted in-cage bytes).
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw 32-bit handle value.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Returns `true` if this handle is null (`0`).
    #[must_use]
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    /// Extracts the 22-bit table slot index.
    #[must_use]
    pub const fn slot_index(self) -> u32 {
        self.0 & INDEX_MASK
    }

    /// Extracts the 10-bit generation counter (`0` only for null/malformed handles).
    #[must_use]
    pub const fn generation(self) -> u16 {
        ((self.0 >> INDEX_BITS) & (GEN_MAX as u32)) as u16
    }
}

impl fmt::Debug for ExternalHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_null() {
            f.write_str("ExternalHandle(NULL)")
        } else {
            write!(
                f,
                "ExternalHandle(slot={}@gen={})",
                self.slot_index(),
                self.generation()
            )
        }
    }
}

struct ExternalSlot {
    generation: u16,
    tag: ExternalTypeTag,
    byte_len: usize,
    payload: Option<Box<dyn Any + Send>>,
}

impl fmt::Debug for ExternalSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalSlot")
            .field("generation", &self.generation)
            .field("tag", &self.tag)
            .field("byte_len", &self.byte_len)
            .field("occupied", &self.payload.is_some())
            .finish()
    }
}

/// Out-of-cage Trusted Space table mediating every reference from the 32 GiB heap cage
/// to host native resources.
#[derive(Debug, Default)]
pub struct ExternalPointerTable {
    slots: Vec<ExternalSlot>,
    free_list: Vec<u32>,
    live_count: usize,
    total_bytes: usize,
}

impl ExternalPointerTable {
    /// Creates an empty External Pointer Table in host Trusted Space.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_list: Vec::new(),
            live_count: 0,
            total_bytes: 0,
        }
    }

    /// Inserts a typed external resource under `tag`, returning an unforgeable [`ExternalHandle`].
    ///
    /// Byte buffers stored as `Vec<u8>` are charged automatically to [`Self::total_bytes`];
    /// use [`Self::insert_sized`] for other types holding heap allocations.
    ///
    /// # Errors
    /// Returns [`ExternalPointerError::TableExhausted`] if all 22-bit slot indices are occupied.
    pub fn insert<T: Send + 'static>(
        &mut self,
        tag: ExternalTypeTag,
        value: T,
    ) -> Result<ExternalHandle, ExternalPointerError> {
        let boxed: Box<dyn Any + Send> = Box::new(value);
        let byte_len = boxed.downcast_ref::<Vec<u8>>().map_or(0, Vec::len);
        self.insert_boxed(tag, boxed, byte_len)
    }

    /// Inserts a typed external resource with an explicit heap byte charge.
    ///
    /// # Errors
    /// Returns [`ExternalPointerError::TableExhausted`] if all 22-bit slot indices are occupied.
    pub fn insert_sized<T: Send + 'static>(
        &mut self,
        tag: ExternalTypeTag,
        value: T,
        byte_len: usize,
    ) -> Result<ExternalHandle, ExternalPointerError> {
        let boxed: Box<dyn Any + Send> = Box::new(value);
        self.insert_boxed(tag, boxed, byte_len)
    }

    fn insert_boxed(
        &mut self,
        tag: ExternalTypeTag,
        boxed: Box<dyn Any + Send>,
        byte_len: usize,
    ) -> Result<ExternalHandle, ExternalPointerError> {
        if let Some(slot_index) = self.free_list.pop() {
            let slot = &mut self.slots[slot_index as usize];
            slot.tag = tag;
            slot.byte_len = byte_len;
            slot.payload = Some(boxed);
            self.live_count += 1;
            self.total_bytes = self.total_bytes.saturating_add(byte_len);
            return ExternalHandle::pack(slot_index, slot.generation)
                .ok_or(ExternalPointerError::TableExhausted);
        }

        let slot_index = u32::try_from(self.slots.len())
            .ok()
            .filter(|&idx| idx <= INDEX_MASK)
            .ok_or(ExternalPointerError::TableExhausted)?;

        let generation = 1;
        self.slots.push(ExternalSlot {
            generation,
            tag,
            byte_len,
            payload: Some(boxed),
        });
        self.live_count += 1;
        self.total_bytes = self.total_bytes.saturating_add(byte_len);
        ExternalHandle::pack(slot_index, generation).ok_or(ExternalPointerError::TableExhausted)
    }

    /// Updates the tracked heap byte charge for a live external handle (for example after buffer resize).
    ///
    /// # Errors
    /// Returns [`ExternalPointerError::InvalidHandle`] or [`ExternalPointerError::TypeMismatch`].
    pub fn update_bytes(
        &mut self,
        handle: ExternalHandle,
        expected_tag: ExternalTypeTag,
        byte_len: usize,
    ) -> Result<(), ExternalPointerError> {
        let slot = self.lookup_slot_mut(handle, expected_tag)?;
        let prev = slot.byte_len;
        slot.byte_len = byte_len;
        self.total_bytes = self
            .total_bytes
            .saturating_sub(prev)
            .saturating_add(byte_len);
        Ok(())
    }

    /// Validates that `handle` refers to a live slot matching `expected_tag`.
    ///
    /// # Errors
    /// Returns [`ExternalPointerError::InvalidHandle`] or [`ExternalPointerError::TypeMismatch`].
    pub fn validate(
        &self,
        handle: ExternalHandle,
        expected_tag: ExternalTypeTag,
    ) -> Result<(), ExternalPointerError> {
        let _ = self.lookup_slot(handle, expected_tag)?;
        Ok(())
    }

    /// Resolves `handle` to a shared `&T` after verifying slot liveness, generation, `expected_tag`,
    /// and concrete Rust `TypeId`.
    ///
    /// # Errors
    /// Returns [`ExternalPointerError::InvalidHandle`], [`ExternalPointerError::TypeMismatch`],
    /// or [`ExternalPointerError::RustTypeMismatch`].
    pub fn get<T: 'static>(
        &self,
        handle: ExternalHandle,
        expected_tag: ExternalTypeTag,
    ) -> Result<&T, ExternalPointerError> {
        let slot = self.lookup_slot(handle, expected_tag)?;
        let payload = slot
            .payload
            .as_ref()
            .ok_or(ExternalPointerError::InvalidHandle)?;
        payload
            .downcast_ref::<T>()
            .ok_or(ExternalPointerError::RustTypeMismatch)
    }

    /// Resolves `handle` to an exclusive `&mut T` after verifying slot liveness, generation,
    /// `expected_tag`, and concrete Rust `TypeId`.
    ///
    /// # Errors
    /// Returns [`ExternalPointerError::InvalidHandle`], [`ExternalPointerError::TypeMismatch`],
    /// or [`ExternalPointerError::RustTypeMismatch`].
    pub fn get_mut<T: 'static>(
        &mut self,
        handle: ExternalHandle,
        expected_tag: ExternalTypeTag,
    ) -> Result<&mut T, ExternalPointerError> {
        let slot = self.lookup_slot_mut(handle, expected_tag)?;
        let payload = slot
            .payload
            .as_mut()
            .ok_or(ExternalPointerError::InvalidHandle)?;
        payload
            .downcast_mut::<T>()
            .ok_or(ExternalPointerError::RustTypeMismatch)
    }

    /// Removes and returns the stored value, bumping the slot generation so stale handles fail.
    ///
    /// # Errors
    /// Returns [`ExternalPointerError::InvalidHandle`], [`ExternalPointerError::TypeMismatch`],
    /// or [`ExternalPointerError::RustTypeMismatch`].
    pub fn remove<T: Send + 'static>(
        &mut self,
        handle: ExternalHandle,
        expected_tag: ExternalTypeTag,
    ) -> Result<T, ExternalPointerError> {
        let slot_index = handle.slot_index();
        let slot = self.lookup_slot_mut(handle, expected_tag)?;
        let matches_type = slot.payload.as_ref().is_some_and(|p| p.as_ref().is::<T>());
        if !matches_type {
            return Err(ExternalPointerError::RustTypeMismatch);
        }
        let boxed = slot
            .payload
            .take()
            .ok_or(ExternalPointerError::InvalidHandle)?;
        let freed_bytes = std::mem::take(&mut slot.byte_len);
        if slot.generation >= GEN_MAX {
            // Never wrap a generation counter: retiring the slot permanently is the only way to
            // guarantee an adversary cannot resurrect stale handles after 1,023 reallocations.
            slot.generation = 0;
        } else {
            slot.generation += 1;
            self.free_list.push(slot_index);
        }
        self.live_count -= 1;
        self.total_bytes = self.total_bytes.saturating_sub(freed_bytes);

        boxed
            .downcast::<T>()
            .map(|b| *b)
            .map_err(|_| ExternalPointerError::RustTypeMismatch)
    }

    /// Frees a live slot by handle and expected tag without requiring the concrete Rust type `T`.
    ///
    /// # Errors
    /// Returns [`ExternalPointerError::InvalidHandle`] or [`ExternalPointerError::TypeMismatch`].
    pub fn free(
        &mut self,
        handle: ExternalHandle,
        expected_tag: ExternalTypeTag,
    ) -> Result<(), ExternalPointerError> {
        let slot_index = handle.slot_index();
        let slot = self.lookup_slot_mut(handle, expected_tag)?;
        slot.payload = None;
        let freed_bytes = std::mem::take(&mut slot.byte_len);
        if slot.generation >= GEN_MAX {
            // Never wrap a generation counter: retiring the slot permanently is the only way to
            // guarantee an adversary cannot resurrect stale handles after 1,023 reallocations.
            slot.generation = 0;
        } else {
            slot.generation += 1;
            self.free_list.push(slot_index);
        }
        self.live_count -= 1;
        self.total_bytes = self.total_bytes.saturating_sub(freed_bytes);
        Ok(())
    }

    /// Number of currently live external handles.
    #[must_use]
    pub const fn live_count(&self) -> usize {
        self.live_count
    }

    /// Total heap bytes charged across currently live external handles.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Total slot capacity allocated across live and recycled slots.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    fn lookup_slot(
        &self,
        handle: ExternalHandle,
        expected_tag: ExternalTypeTag,
    ) -> Result<&ExternalSlot, ExternalPointerError> {
        if handle.is_null() || handle.generation() == 0 {
            return Err(ExternalPointerError::InvalidHandle);
        }
        let slot = self
            .slots
            .get(handle.slot_index() as usize)
            .ok_or(ExternalPointerError::InvalidHandle)?;
        if slot.payload.is_none() || slot.generation != handle.generation() {
            return Err(ExternalPointerError::InvalidHandle);
        }
        if slot.tag != expected_tag {
            return Err(ExternalPointerError::TypeMismatch {
                expected: expected_tag,
                actual: slot.tag,
            });
        }
        Ok(slot)
    }

    fn lookup_slot_mut(
        &mut self,
        handle: ExternalHandle,
        expected_tag: ExternalTypeTag,
    ) -> Result<&mut ExternalSlot, ExternalPointerError> {
        if handle.is_null() || handle.generation() == 0 {
            return Err(ExternalPointerError::InvalidHandle);
        }
        let slot = self
            .slots
            .get_mut(handle.slot_index() as usize)
            .ok_or(ExternalPointerError::InvalidHandle)?;
        if slot.payload.is_none() || slot.generation != handle.generation() {
            return Err(ExternalPointerError::InvalidHandle);
        }
        if slot.tag != expected_tag {
            return Err(ExternalPointerError::TypeMismatch {
                expected: expected_tag,
                actual: slot.tag,
            });
        }
        Ok(slot)
    }
}
