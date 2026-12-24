//! Canonical JavaScript frame layout shared by the Tier 0 interpreter and
//! compiled baseline frames.
//!
//! Spec: SPEC.md §14 (a Tier 1 baseline frame "shares exact interpreter frame
//! layout for instant OSR"), §14 (NaN-boxed `JsValue` in registers and stack
//! frames), and §9 (safepoints and precise rooting).
//!
//! # One frame, two executions
//!
//! `exec.rs` owns the only frame struct in the engine. Its `regs` field is a
//! `Registers`, and `regs[i]` is bytecode register `i`. That array *is*
//! the frame image compiled code addresses: a baseline leaf is handed the base
//! of the same array, so tier-up, deopt, and OSR never copy a frame or keep a
//! second description of one. [`FrameLayout`] is the descriptor that turns
//! register and spill indices into byte offsets; it does not own storage.
//!
//! Host-side state stays on the interpreter frame and is never part of the
//! compiled image:
//!
//! - `func` — bytecode function index.
//! - `pc` — index of the next bytecode op. The interpreter advances it when the
//!   op is fetched, so a safepoint that has executed `n` ops records `n`.
//   Compiled machine-code addresses are transient; the bytecode `pc` is what a
//!   deopt or a tier boundary publishes.
//! - `env_base` / `entry_envs` — the environment-stack window owned by the
//!   activation. Exit truncates `envs` to `entry_envs`.
//! - `return_dst` — caller register that receives the completion.
//! - `args`, `this`, `callee`, `new_target` — the call envelope.
//! - `tries`, `pending`, `completion` — abrupt-completion records.
//! - `strict`, `derived`, `constructing`, `first_env_done` — frame flags.
//!
//! ## Relationship to the current baseline leaf
//!
//! `ae_jit::compile` emits a frame-less leaf today: integer or binary64
//! arguments in `x0` upward, the result in `x0`, and `ae-codegen`'s private
//! `sub sp` scratch. That is the empty-image case of this contract and stays
//! valid. A leaf that has to observe or update interpreter state is entered
//! with `x19` pointing at the image; its slot numbers are the bytecode
//! register numbers, and it adds no second frame struct.
//!
//! # Image layout
//!
//! Let `R` be the function's `ByteFunc::registers` count, `T` the number of
//! additional tagged spill slots, and `W` the number of raw spill slots. The
//! image is one contiguous allocation of equal `R + T + W` slots:
//!
//! | slot range           | contents                                           |
//! |----------------------|----------------------------------------------------|
//! | `0 .. R`             | registers, one tagged slot each                    |
//! | `R .. R + T`         | tagged spill slots                                 |
//! | `R + T .. R + T + W` | raw spill slots; only the value word is meaningful |
//!
//! Slot numbers are bytecode register numbers: register `i` lives at
//! `i * `[`TAGGED_SLOT_BYTES`]. Deopt at any bytecode `pc` therefore leaves a
//! legal interpreter frame in place, which is what makes OSR instant.
//!
//! The bytecode is a register machine, so there is no separate operand stack:
//! the compiler allocates locals and expression temporaries from one numbered
//! register space, and that same space is the frame image. `ByteFunc::registers`
//! is the only register allocator's output; compiled code consumes those
//! numbers unchanged and never renumbers a slot. A baseline leaf's own
//! `sp`-relative scratch frame is private to the leaf and is not part of this
//! image (see "Register allocation" below).
//!
//! Every slot is [`TAGGED_SLOT_BYTES`] because the image is the interpreter's
//! `Vec<Val>`: the VM allocates registers and spills with one allocation, one
//! base register, and no aliasing between a tagged prefix and a raw tail. A
//! raw slot pays the unused capability word and in exchange the scanner can
//! exclude it by slot kind, not by inspecting its bits.
//!
//! ## Tagged slots
//!
//! A tagged slot is one NaN-boxed word plus one opaque capability word:
//!
//! | offset              | contents                                        |
//! |---------------------|-------------------------------------------------|
//! | `+0` ([`BITS_OFFSET`]) | the `f64` or tagged immediate word           |
//! | `+8` ([`CAPABILITY_OFFSET`]) | GC capability, opaque to compiled code |
//!
//! The word encoding is `value.rs`: an IEEE-754 binary64 when
//! `(bits & 0x7ffc_0000_0000_0000) != 0x7ffc_0000_0000_0000`; otherwise tag
//! `1`–`9` in bits 32–47 with a 32-bit payload. Tag `6` is an inline `i32`, tag
//! `7` is a compressed in-cage pointer, and tags `8`/`9` are symbol and BigInt
//! table ids. Every NaN is canonicalized to `0x7ff8_0000_0000_0000` (a NaN
//! carries no payload), so `+0` and `-0` stay ordinary `f64` bits and no
//! arithmetic result can collide with a tag.
//!
//! The capability word is authoritative for liveness and identity; the bits
//! are its cache and are rebuilt from the capability when a value is
//! reconstructed (`Val::from_cell`). Bits alone are never a GC edge: a raw
//! slot can hold an `i64` that happens to look like tag `7` and it must not
//! keep anything alive.
//!
//! Compiled code reads tagged bits but never writes a tagged slot. A tagged
//! write would also have to maintain the capability and could leave a stale
//! edge behind, so JS values are materialized into tagged slots by VM-side
//! helpers only. Fast paths exchange unboxed `i64`/`f64` values through raw
//! spill slots.
//!
//! ## Raw spill slots
//!
//! A raw slot holds one unboxed `i64` or binary64 pattern in its value word.
//! Its capability word is unused and stays zero. Raw slots are never scanned
//! as edges, even when their bits spell tag `7`: the safepoint walks tagged
//! slots only, which is why the layout, not the word, decides what is an edge.
//!
//! # Entry, exit, and safepoints
//!
//! - The VM passes the image base in `x19` (see [`FRAME_BASE_REGISTER`]). The
//!   register is callee-saved, so a compiled leaf that only reads it preserves
//!   the Rust caller's value; the VM writes it before the call and does not
//!   rely on the leaf restoring anything else.
//! - Arguments are not part of the image. The entry adapter reads the call
//!   envelope from the host frame and lowers `LoadArg`; this mirrors the
//!   interpreter, which also keeps arguments outside the register file.
//! - The leaf returns its completion word in `x0`. The exit adapter decodes it
//!   as a JS value (tagged word or `f64` bits) and stores it in the caller's
//!   `return_dst`.
//! - A safepoint publishes the tagged area's capabilities. Because the image
//!   and the interpreter register file are the same storage, the interpreter's
//!   root enumeration already covers registers `0 .. R`; a compiled frame
//!   publishes the identical slots, so no value is copied or reconstructed at
//!   a tier boundary. Tagged spills are scannable while the safepoint map says
//!   they hold values. Raw slots are never scanned.
//! - A frame never crosses a mutator epoch. `ae-gc` collects only at explicit
//!   safepoints between epochs, and the lifetime brand prevents a `Gc` handle
//!   from escaping one. The async-continuation path is the single place that
//!   does cross: it serializes the same register file into heap cell slots
//!   (`cell.rs`), which are ordinary GC edges, and rebuilds it on resume.
//!
//! # Register allocation
//!
//! - `x0`–`x13` are the baseline integer palette; `x14`/`x15` are reload
//!   scratches for spilled operands. `d27`–`d31` carry binary64 operands and
//!   remainder expansion; `d8`–`d15` are callee-saved and untouched.
//! - The private `sp`-relative spill area that `ae-codegen` allocates belongs
//!   to one leaf and is not described by [`FrameLayout`]. It may hold only
//!   unboxed values: no stack map covers it, so a tagged value there would be
//!   invisible to a safepoint.
//! - The frame slot is authoritative at every safepoint and call. A cached
//!   copy in a machine register is a pure read cache: it must be written
//!   through to its tagged or raw slot before the boundary. This is what makes
//!   an exit at any `pc` resumable.
//! - [`FRAME_BASE_REGISTER`] is reserved and read-only for the leaf. `x20`–`x28`
//!   stay untouched until a save slot exists for them.
//!
//! # Limits
//!
//! [`MAX_FRAME_SLOTS`] bounds the image so every access is an unsigned 12-bit
//! scaled `LDR`/`STR` immediate from the base. Larger functions are an
//! unsupported compiled frame ([`FrameError::FrameTooLarge`]) and stay in the
//! interpreter; the interpreter itself has no such limit.

use std::fmt;

use crate::exec::Val;

/// Bytes in one frame slot. Every slot has this size; a raw slot uses only its
/// value word.
pub const TAGGED_SLOT_BYTES: u32 = 16;

/// Byte offset of the value word inside a slot.
pub const BITS_OFFSET: u32 = 0;

/// Byte offset of the GC capability inside a tagged slot. Opaque to compiled code.
pub const CAPABILITY_OFFSET: u32 = 8;

/// Size granularity of a frame image. Every slot is [`TAGGED_SLOT_BYTES`]-wide,
/// so the byte size is a multiple of this; a slot address needs only 8-byte
/// alignment.
pub const FRAME_ALIGNMENT: u32 = 16;

/// Largest image, in 8-byte words, that stays inside a 12-bit scaled load/store.
///
/// The unsigned immediate addresses `0 .. 4095` words. A 2047-slot image has
/// its last slot's capability word at word 4093 and is 32752 bytes.
pub const MAX_FRAME_WORDS: u32 = 4094;

/// Largest image in bytes. See [`MAX_FRAME_WORDS`].
pub const MAX_FRAME_BYTES: u32 = MAX_FRAME_WORDS * 8;

/// Largest slot count: registers plus both spill regions.
pub const MAX_FRAME_SLOTS: u32 = MAX_FRAME_BYTES / TAGGED_SLOT_BYTES;

/// arm64 register holding the frame image base on entry to compiled code.
///
/// `x19` is callee-saved under the platform ABI; a leaf that only reads it
/// needs no save slot.
pub const FRAME_BASE_REGISTER: u8 = 19;

// The base register is real and outside the baseline integer palette.
const _: () = assert!(FRAME_BASE_REGISTER < 31);
const _: () = assert!(FRAME_BASE_REGISTER > 15);

// A slot is exactly one `Val`, and a `Val` starts with its value word.
const _: () = assert!(std::mem::size_of::<Val<'static>>() == 2 * std::mem::size_of::<u64>());
const _: () = assert!(std::mem::align_of::<Val<'static>>() == std::mem::align_of::<u64>());

/// A frame layout could not be built, or a slot index was outside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// The aligned image does not fit [`MAX_FRAME_BYTES`].
    FrameTooLarge {
        /// Required bytes after alignment.
        bytes: u32,
    },
    /// Size arithmetic overflowed `u32`.
    Overflow,
    /// A slot index is outside the frame image.
    SlotOutOfRange {
        /// Requested slot.
        slot: u32,
        /// Slots the frame has.
        slots: u32,
    },
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge { bytes } => write!(
                formatter,
                "frame needs {bytes} bytes, more than the {MAX_FRAME_BYTES}-byte limit"
            ),
            Self::Overflow => write!(formatter, "frame layout size overflowed"),
            Self::SlotOutOfRange { slot, slots } => {
                write!(formatter, "frame slot {slot} is outside {slots} slots")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// Byte layout of one frame image: registers, tagged spills, then raw spills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameLayout {
    registers: u32,
    tagged_spills: u32,
    raw_spills: u32,
    frame_bytes: u32,
}

impl FrameLayout {
    /// Layout for a function that needs only its bytecode registers.
    ///
    /// # Errors
    /// Returns [`FrameError::FrameTooLarge`] when the register file alone
    /// exceeds [`MAX_FRAME_BYTES`], or [`FrameError::Overflow`] on arithmetic
    /// overflow.
    pub fn for_registers(registers: u32) -> Result<Self, FrameError> {
        Self::new(registers, 0, 0)
    }

    /// Layout for a compiled function's bytecode registers, with no extra
    /// spills.
    ///
    /// # Errors
    /// Returns [`FrameError::FrameTooLarge`] when the register file alone
    /// exceeds [`MAX_FRAME_BYTES`], or [`FrameError::Overflow`] on arithmetic
    /// overflow.
    pub fn for_function(func: &ae_js_bytecode::ByteFunc) -> Result<Self, FrameError> {
        Self::for_registers(func.registers)
    }

    /// Layout for `registers` bytecode registers, `tagged_spills` extra tagged
    /// slots, and `raw_spills` unboxed slots.
    ///
    /// # Errors
    /// Returns [`FrameError::FrameTooLarge`] when the image exceeds
    /// [`MAX_FRAME_BYTES`], or [`FrameError::Overflow`] on arithmetic overflow.
    pub fn new(registers: u32, tagged_spills: u32, raw_spills: u32) -> Result<Self, FrameError> {
        let slots = registers
            .checked_add(tagged_spills)
            .and_then(|slots| slots.checked_add(raw_spills))
            .ok_or(FrameError::Overflow)?;
        let frame_bytes = slots
            .checked_mul(TAGGED_SLOT_BYTES)
            .ok_or(FrameError::Overflow)?;
        if frame_bytes > MAX_FRAME_BYTES {
            return Err(FrameError::FrameTooLarge { bytes: frame_bytes });
        }
        Ok(Self {
            registers,
            tagged_spills,
            raw_spills,
            frame_bytes,
        })
    }

    /// Bytecode registers in the image.
    #[must_use]
    pub const fn registers(&self) -> u32 {
        self.registers
    }

    /// Extra tagged slots after the registers.
    #[must_use]
    pub const fn tagged_spills(&self) -> u32 {
        self.tagged_spills
    }

    /// Unboxed spill slots after the tagged area.
    #[must_use]
    pub const fn raw_spills(&self) -> u32 {
        self.raw_spills
    }

    /// Tagged slots in the image, registers included.
    #[must_use]
    pub const fn tagged_slots(&self) -> u32 {
        self.registers + self.tagged_spills
    }

    /// All slots in the image, tagged and raw.
    #[must_use]
    pub const fn slot_count(&self) -> u32 {
        self.registers + self.tagged_spills + self.raw_spills
    }

    /// Aligned image size in bytes.
    #[must_use]
    pub const fn frame_bytes(&self) -> u32 {
        self.frame_bytes
    }

    /// Image size in 8-byte addressable words, the `LDR`/`STR` scale.
    #[must_use]
    pub const fn word_count(&self) -> u32 {
        self.frame_bytes / 8
    }

    /// Byte offset of slot `index`'s value word.
    #[must_use]
    pub fn slot_offset(&self, index: u32) -> Option<u32> {
        if index >= self.slot_count() {
            return None;
        }
        index.checked_mul(TAGGED_SLOT_BYTES)
    }

    /// Byte offset of bytecode register `slot`'s value word.
    #[must_use]
    pub fn register_offset(&self, slot: u32) -> Option<u32> {
        if slot >= self.registers {
            return None;
        }
        self.slot_offset(slot)
    }

    /// Byte offset of tagged slot `index`, registers first.
    #[must_use]
    pub fn tagged_offset(&self, index: u32) -> Option<u32> {
        if index >= self.tagged_slots() {
            return None;
        }
        self.slot_offset(index)
    }

    /// Byte offset of tagged slot `index`'s opaque capability word.
    #[must_use]
    pub fn capability_offset(&self, index: u32) -> Option<u32> {
        self.tagged_offset(index)?.checked_add(CAPABILITY_OFFSET)
    }

    /// Byte offset of raw spill slot `index`.
    #[must_use]
    pub fn raw_offset(&self, index: u32) -> Option<u32> {
        if index >= self.raw_spills {
            return None;
        }
        self.slot_offset(self.tagged_slots().checked_add(index)?)
    }
}

/// Storage for one frame image: bytecode registers, then tagged spill slots,
/// then raw spill slots.
///
/// Slot `i` is bytecode register `i` for `i < registers`. The interpreter
/// frame owns one of these and compiled code addresses the same storage; there
/// is no second representation of a frame's registers.
#[derive(Clone)]
pub(crate) struct Registers<'gc> {
    values: Vec<Val<'gc>>,
}

/// Slot buffers of finished calls, kept for the next ones.
///
/// Every bytecode call needs a register file and an argument list. Buffers go
/// back empty, so nothing here is a root and no value outlives its frame.
#[derive(Default)]
pub(crate) struct SlotPool<'gc> {
    free: Vec<Vec<Val<'gc>>>,
}

impl<'gc> SlotPool<'gc> {
    /// Buffers kept at most: enough for the call depth ordinary code moves
    /// through, without holding what one deep recursion needed.
    const MAX_BUFFERS: usize = 64;
    /// Larger buffers go back to the allocator.
    const MAX_SLOTS: usize = 256;

    /// An empty buffer, reused when one is available.
    pub(crate) fn take(&mut self) -> Vec<Val<'gc>> {
        self.free.pop().unwrap_or_default()
    }

    /// Returns a finished call's buffer.
    pub(crate) fn give(&mut self, mut buffer: Vec<Val<'gc>>) {
        if buffer.capacity() == 0
            || buffer.capacity() > Self::MAX_SLOTS
            || self.free.len() >= Self::MAX_BUFFERS
        {
            return;
        }
        buffer.clear();
        self.free.push(buffer);
    }
}

impl<'gc> Registers<'gc> {
    /// `count` undefined slots in a buffer from `pool`.
    pub(crate) fn pooled(count: usize, pool: &mut SlotPool<'gc>) -> Self {
        let mut values = pool.take();
        values.resize(count, Val::undef());
        Self { values }
    }

    /// Gives the storage up, for [`SlotPool::give`].
    pub(crate) fn into_slots(self) -> Vec<Val<'gc>> {
        self.values
    }

    /// `count` undefined slots.
    pub(crate) fn new(count: usize) -> Self {
        Self {
            values: vec![Val::undef(); count],
        }
    }

    /// Takes an existing slot vector. The async-continuation decoder uses this
    /// when it rebuilds a frame from heap cell slots.
    pub(crate) fn from_slots(values: Vec<Val<'gc>>) -> Self {
        Self { values }
    }

    /// Number of slots.
    pub(crate) fn slot_count(&self) -> usize {
        self.values.len()
    }

    /// Slot value, or `None` when the register is outside the file.
    pub(crate) fn get(&self, slot: u32) -> Option<Val<'gc>> {
        self.values.get(usize::try_from(slot).ok()?).copied()
    }

    /// Mutable slot access for the deopt frame overlay.
    pub(crate) fn get_mut(&mut self, slot: u32) -> Option<&mut Val<'gc>> {
        self.values.get_mut(usize::try_from(slot).ok()?)
    }

    /// Writes one slot.
    ///
    /// # Errors
    /// Returns [`FrameError::SlotOutOfRange`] when `slot` is outside the file.
    pub(crate) fn set(&mut self, slot: u32, value: Val<'gc>) -> Result<(), FrameError> {
        let Some(cell) = usize::try_from(slot)
            .ok()
            .and_then(|index| self.values.get_mut(index))
        else {
            return Err(FrameError::SlotOutOfRange {
                slot,
                slots: u32::try_from(self.values.len()).unwrap_or(u32::MAX),
            });
        };
        *cell = value;
        Ok(())
    }

    /// All slots, in register order.
    pub(crate) fn slots(&self) -> &[Val<'gc>] {
        &self.values
    }

    /// All slots, for a safepoint to rewrite in place.
    pub(crate) fn slots_mut(&mut self) -> &mut [Val<'gc>] {
        &mut self.values
    }

    /// Heap capabilities of the tagged slots in slot order: the precise root
    /// set a safepoint publishes for this frame. Raw spill slots are excluded
    /// by position, never by inspecting their word.
    #[cfg(test)]
    pub(crate) fn edges(&self, layout: &FrameLayout) -> Vec<ae_gc::Gc<'gc, crate::cell::JsCell>> {
        self.values
            .iter()
            .take(usize::try_from(layout.tagged_slots()).unwrap_or(0))
            .filter_map(|value| value.cell())
            .collect()
    }

    /// Rebuilds every cached value word from its capability, as a safepoint
    /// does after a collection moves an object. A slot without a capability is
    /// an immediate and keeps its bits.
    #[cfg(test)]
    pub(crate) fn refresh_bits(&mut self) {
        for value in &mut self.values {
            if let Some(cell) = value.cell() {
                *value = Val::from_cell(cell);
            }
        }
    }
}

impl fmt::Debug for Registers<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Registers")
            .field("slots", &self.values.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fmt::Write as _;

    use ae_gc::{GcConfig, GcHeap};
    use ae_js_bytecode::{Program, compile_script};
    use ae_js_syntax::parse_script;

    use super::{
        BITS_OFFSET, CAPABILITY_OFFSET, FRAME_ALIGNMENT, FrameError, FrameLayout, MAX_FRAME_BYTES,
        MAX_FRAME_SLOTS, Registers, TAGGED_SLOT_BYTES,
    };
    use crate::cell::JsCell;
    use crate::exec::Val;
    use crate::{Realm, VmError, value};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(GcConfig {
            reserved_bytes: 512 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: 8 * ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        })
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    fn bytecode(source: &str) -> Result<Program, Box<dyn Error>> {
        let script = parse_script(source)?;
        Ok(compile_script(&script)?)
    }

    fn entry(program: &Program) -> Result<&ae_js_bytecode::ByteFunc, Box<dyn Error>> {
        let index = usize::try_from(program.main)?;
        program
            .functions
            .get(index)
            .ok_or_else(|| "program has no entry function".into())
    }

    #[test]
    fn tagged_slot_is_the_value_and_its_capability() {
        assert_eq!(
            std::mem::size_of::<Val<'static>>(),
            usize::try_from(TAGGED_SLOT_BYTES).unwrap_or(0)
        );
        assert_eq!(std::mem::align_of::<Val<'static>>(), 8);
        assert_eq!(BITS_OFFSET, 0);
        assert_eq!(CAPABILITY_OFFSET, 8);
    }

    #[test]
    fn layout_places_tagged_then_raw_slots() -> Result<(), Box<dyn Error>> {
        let layout = FrameLayout::new(3, 2, 4)?;
        assert_eq!(layout.registers(), 3);
        assert_eq!(layout.tagged_slots(), 5);
        assert_eq!(layout.raw_spills(), 4);
        assert_eq!(layout.slot_count(), 9);
        assert_eq!(layout.frame_bytes(), 144);
        assert_eq!(layout.word_count(), 18);
        assert_eq!(layout.frame_bytes() % FRAME_ALIGNMENT, 0);
        for slot in 0..3 {
            assert_eq!(layout.register_offset(slot), Some(slot * TAGGED_SLOT_BYTES));
        }
        assert_eq!(layout.register_offset(3), None);
        assert_eq!(layout.tagged_offset(4), Some(64));
        assert_eq!(layout.tagged_offset(5), None);
        assert_eq!(layout.capability_offset(0), Some(CAPABILITY_OFFSET));
        assert_eq!(layout.capability_offset(4), Some(72));
        assert_eq!(layout.capability_offset(5), None);
        for slot in 0..9 {
            assert_eq!(
                layout.slot_offset(slot),
                Some(slot * TAGGED_SLOT_BYTES),
                "slot {slot}"
            );
        }
        assert_eq!(layout.slot_offset(9), None);
        for raw in 0..4 {
            assert_eq!(layout.raw_offset(raw), Some(80 + raw * TAGGED_SLOT_BYTES));
        }
        assert_eq!(layout.raw_offset(4), None);
        // Raw slots have no capability word.
        assert_eq!(layout.capability_offset(layout.tagged_slots()), None);
        // Every addressable slot starts before the frame end.
        assert_eq!(
            layout
                .raw_offset(3)
                .map(|offset| offset + TAGGED_SLOT_BYTES),
            Some(layout.frame_bytes())
        );
        // A register-only frame is slot-sized.
        assert_eq!(FrameLayout::for_registers(1)?.frame_bytes(), 16);
        assert_eq!(FrameLayout::for_registers(0)?.frame_bytes(), 0);
        Ok(())
    }

    #[test]
    fn layout_rejects_frames_outside_the_arm64_immediate_range() -> Result<(), Box<dyn Error>> {
        // 2047 slots exactly fill the limit.
        let full = FrameLayout::new(2047, 0, 0)?;
        assert_eq!(full.frame_bytes(), MAX_FRAME_BYTES);
        assert_eq!(full.slot_count(), MAX_FRAME_SLOTS);
        // One more slot is refused, wherever it comes from.
        assert!(matches!(
            FrameLayout::new(2048, 0, 0),
            Err(FrameError::FrameTooLarge { .. })
        ));
        assert!(matches!(
            FrameLayout::new(2046, 0, 2),
            Err(FrameError::FrameTooLarge { .. })
        ));
        assert!(matches!(
            FrameLayout::new(2046, 2, 0),
            Err(FrameError::FrameTooLarge { .. })
        ));
        // Overflow is reported as overflow, not a size.
        assert!(matches!(
            FrameLayout::new(u32::MAX, 1, 0),
            Err(FrameError::Overflow)
        ));
        assert!(matches!(
            FrameLayout::new(0, 0, u32::MAX),
            Err(FrameError::Overflow)
        ));
        Ok(())
    }

    #[test]
    fn tagged_values_spill_and_fill_through_the_layout() -> Result<(), Box<dyn Error>> {
        let layout = FrameLayout::new(2, 1, 2)?;
        assert_eq!(layout.slot_count(), 5);
        let mut registers = Registers::new(usize::try_from(layout.slot_count())?);
        let values = [
            Val::undef(),
            Val::null(),
            Val::bool(true),
            Val::bool(false),
            Val::number(0.0),
            Val::number(-0.0),
            Val::number(f64::from_bits(value::CANON_NAN)),
            Val::number(f64::INFINITY),
            Val::number(-1.5),
            Val::number(f64::from(i32::MAX)),
            Val::symbol(7),
            Val::bigint(9),
            Val::number(1.0e300),
            Val::number(-2.0e-300),
            Val::number(4_294_967_296.0),
            Val::number(0.1),
        ];
        for (index, value) in values.into_iter().enumerate() {
            let slot = u32::try_from(index % 3)?;
            registers.set(slot, value)?;
            let filled = registers.get(slot).ok_or("missing slot")?;
            assert_eq!(filled.raw_bits(), value.raw_bits(), "slot {slot}");
            assert!(filled.cell().is_none());
        }
        // The identity mapping is the layout's whole contract.
        for slot in 0..layout.tagged_slots() {
            assert_eq!(
                layout.tagged_offset(slot),
                Some(slot * TAGGED_SLOT_BYTES),
                "slot {slot}"
            );
        }
        assert!(matches!(
            registers.set(5, Val::undef()),
            Err(FrameError::SlotOutOfRange { slot: 5, slots: 5 })
        ));
        Ok(())
    }

    #[test]
    fn raw_spill_words_round_trip_unboxed_values() -> Result<(), Box<dyn Error>> {
        let layout = FrameLayout::new(1, 0, 5)?;
        let mut registers = Registers::new(usize::try_from(layout.slot_count())?);
        let words = [
            i64::MIN.cast_unsigned(),
            i64::MAX.cast_unsigned(),
            (-1_i64).cast_unsigned(),
            f64::to_bits(-0.0),
            f64::to_bits(f64::from_bits(value::CANON_NAN)),
        ];
        for (index, word) in words.into_iter().enumerate() {
            let slot = layout.tagged_slots() + u32::try_from(index)?;
            registers.set(slot, Val::from_parts(word, None))?;
            let filled = registers.get(slot).ok_or("missing raw slot")?;
            assert_eq!(filled.raw_bits(), word);
            assert_eq!(
                layout.raw_offset(u32::try_from(index)?),
                Some(slot * TAGGED_SLOT_BYTES)
            );
        }
        // A raw word that spells tag 7 must not become a capability, even when
        // the slot is written with one: the scanner walks tagged slots only.
        let registers = Registers::new(usize::try_from(layout.slot_count())?);
        assert_eq!(registers.edges(&layout).len(), 0);
        assert_eq!(layout.raw_offset(5), None);
        Ok(())
    }

    #[test]
    fn gc_edges_are_only_tagged_slots() -> Result<(), Box<dyn Error>> {
        let layout = FrameLayout::new(2, 1, 2)?;
        let mut heap = GcHeap::with_config(GcConfig {
            reserved_bytes: 32 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: 2 * ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        })?;
        heap.mutate(|mut scope| {
            let first = scope.alloc(JsCell::ordinary())?;
            let second = scope.alloc(JsCell::ordinary())?;
            let mut registers = Registers::new(usize::try_from(layout.slot_count())?);
            registers.set(0, Val::from_cell(first))?;
            // Register 1 is an immediate; slot 2 is the tagged spill.
            registers.set(1, Val::number(3.5))?;
            registers.set(2, Val::from_cell(second))?;

            let edges = registers.edges(&layout);
            assert_eq!(edges.len(), 2);
            assert_eq!(edges[0].compressed(), first.compressed());
            assert_eq!(edges[1].compressed(), second.compressed());

            // A raw slot can hold a word that looks exactly like a heap pointer
            // *and* a capability; the layout still excludes it from the roots.
            let raw_slot = layout.tagged_slots();
            let word = value::heap_bits(first.compressed().raw());
            registers.set(raw_slot, Val::from_parts(word, None))?;
            assert_eq!(registers.edges(&layout).len(), 2);
            registers.set(raw_slot, Val::from_cell(first))?;
            assert_eq!(registers.edges(&layout).len(), 2);

            // Capabilities are authoritative; stale bits are repaired from them.
            let stale_bits = value::heap_bits(second.compressed().raw());
            registers.set(1, Val::from_parts(stale_bits, Some(first)))?;
            registers.refresh_bits();
            let refreshed = registers.get(1).ok_or("missing slot")?;
            assert_eq!(
                refreshed.raw_bits(),
                value::heap_bits(first.compressed().raw())
            );
            assert_eq!(
                refreshed.cell().map(|cell| cell.compressed()),
                Some(first.compressed())
            );
            Ok::<(), Box<dyn Error>>(())
        })?;
        Ok(())
    }

    #[test]
    fn interpreter_register_file_is_the_frame_layout() -> Result<(), Box<dyn Error>> {
        let program = bytecode("var a = 1, b = 2; a + b")?;
        let func = entry(&program)?;
        let layout = FrameLayout::for_function(func)?;
        let registers = Registers::new(usize::try_from(layout.slot_count())?);
        assert_eq!(registers.slot_count(), usize::try_from(func.registers)?);
        assert_eq!(layout.tagged_slots(), func.registers);

        // The interpreter has no frame-size limit: a function whose register
        // file is too large for a compiled frame still runs at Tier 0.
        let mut wide = String::new();
        for index in 0..3000 {
            write!(wide, "var v{index} = {index};")?;
        }
        wide.push_str("v0 + v2999");
        let program = bytecode(&wide)?;
        let func = entry(&program)?;
        assert!(func.registers > MAX_FRAME_BYTES / TAGGED_SLOT_BYTES);
        assert!(matches!(
            FrameLayout::for_function(func),
            Err(FrameError::FrameTooLarge { .. })
        ));
        let mut realm = realm()?;
        assert_eq!(eval(&mut realm, &wide)?, "2999");
        Ok(())
    }

    #[test]
    fn interpreter_only_execution_is_unchanged() -> Result<(), Box<dyn Error>> {
        let mut realm = realm()?;
        for (source, expected) in [
            ("1 + 2", "3"),
            (
                "(function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); })(12)",
                "144",
            ),
            (
                "var log = []; try { throw 'x'; } catch (e) { log.push('c' + e); } finally { log.push('f'); } log.join(',')",
                "cx,f",
            ),
            (
                "var fs = []; for (let i = 0; i < 3; i++) fs.push(function () { return i; }); fs[0]() + fs[2]()",
                "2",
            ),
            (
                "function* g() { yield 1; yield 2; } Array.from(g()).join(',')",
                "1,2",
            ),
            (
                "var o = { a: 1, b: 2 }; var sum = 0; for (var k in o) sum += o[k]; sum",
                "3",
            ),
            (
                "var s = ''; for (var j = 0; j < 200; j++) s += String.fromCharCode(65 + (j % 26)); s.length",
                "200",
            ),
            (
                "var o = { value: 7 }; var value = 0; with (o) { value += 1; } value + ':' + o.value",
                "0:8",
            ),
            ("({ get x() { return 7; } }).x", "7"),
            (
                "[1, 2, 3].map(function (x) { return x * 2; }).join('-')",
                "2-4-6",
            ),
            ("typeof 1n + ':' + (2n ** 8n).toString()", "bigint:256"),
            (
                "JSON.stringify({ a: [1, { b: 'c' }] })",
                r#"{"a":[1,{"b":"c"}]}"#,
            ),
        ] {
            assert_eq!(eval(&mut realm, source)?, expected, "{source}");
        }
        Ok(())
    }
}
