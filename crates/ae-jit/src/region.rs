//! Tier 1 guarded-region planning.
//!
//! Spec: SPEC.md §14 (Tier 1 baseline templates, bidirectional OSR/deopt).
//!
//! The baseline publishes one region per script: the longest straight-line
//! *suffix* of the entry function that the [`crate::Shape`] lowering accepts.
//! A suffix may read registers the interpreter already produced (a function
//! prefix or an earlier statement), so those registers become guard inputs
//! instead of being refused:
//!
//! * a value operand must be an exact int32 (`Guard::Int32`);
//! * a `GetProp` base must be a plain object whose own data property is an
//!   exact int32 (`Guard::OwnInt32Property`); a non-plain receiver, an accessor,
//!   a missing own property, or a wider value bails out and Tier 0 performs the
//!   real read exactly once;
//! * a `SetProp` whose value is the region's result may end the region. Its
//!   target must be an own writable data property of a plain object
//!   (`Guard::WritableOwnProperty`); every other store target bails out and
//!   Tier 0 performs the real write, including its strict-mode `TypeError`.
//!
//! Both property guards are inline caches: the first access records the
//! receiver's shape and the property's slot, later accesses with a cached shape
//! read that slot, and a third shape is a typed megamorphic deopt. A
//! `SetProp` region defers its write until every guard passed and the leaf
//! returned, so a deopt resumes at the region entry with nothing to undo.
//!
//! Int32 is the baseline's runtime integer type. Every runtime-dependent
//! integer node carries a checked `[min, max]`: a node whose exact result could
//! wrap an `i64`, a bitwise operand outside int32, and any runtime shift are
//! refused (`UnsupportedReason::Lowering`), so the emitted integer never
//! disagrees with the double JavaScript would produce.
//!
//! # Tier 2 binary64 lowering
//!
//! A guarded int32 is also the only runtime value this region can widen to
//! binary64 exactly, and it does: an arithmetic, division, or unary-minus
//! operand that needs a binary64 representation is widened with integer ops plus
//! one `fsub` (see `int32_to_float` in the crate root), and a runtime value whose
//! range is not proven inside int32 is refused. Division is
//! IEEE-754 and therefore exactly ECMAScript division for every pair, including
//! a zero divisor, both infinities, `-0`, and subnormals. Remainder is published
//! only when `ae-codegen` proves the division expansion reproduces the exact
//! remainder of that constant pair; otherwise the plan is
//! [`UnsupportedReason::InexactRemainder`] and Tier 0 runs, so `1e308 % 3` never
//! becomes a wrong `2`. A comparison is emitted only in the exact int32 domain
//! (integer sign arithmetic); a binary64 comparison, and a `ToInt32` of a
//! runtime binary64, have no exact straight-line encoding and are typed deopts.
//!
//! Anything outside that shape is a typed [`UnsupportedReason`]; nothing is
//! approximated silently. Dead pure instructions are dropped before lowering
//! so a stale move (the bytecode keeps the base register alive for compound
//! assignment) does not require an object to cross the integer ABI.

use std::fmt;

use ae_js_bytecode::{ByteFunc, Constant, Op};
use ae_js_vm::jit::{
    Guard, GuardSite, SnapshotSlot, SnapshotValue, StoreSite, Tier1Region, ValueSource,
};

use crate::{BaselineError, Leaf, Shape, Sym, publish};

/// Why a bytecode function has no tier-1 region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsupportedReason {
    /// No straight-line suffix ends in `Return`.
    NoRegion,
    /// The suffix contains a `Return` before its terminator or another
    /// control-flow opcode the planner does not model.
    ControlFlow {
        /// Bytecode `pc`.
        pc: u32,
    },
    /// The opcode is outside the baseline subset.
    Opcode {
        /// Bytecode `pc`.
        pc: u32,
        /// Opcode name.
        op: String,
    },
    /// A constant the leaf cannot materialize (a `BigInt`, or a string used
    /// as a value rather than a property key).
    NonNumericConstant {
        /// Bytecode `pc`.
        pc: u32,
    },
    /// A property key is not a constant string already materialized in the
    /// region.
    NonConstantKey {
        /// Bytecode `pc`.
        pc: u32,
    },
    /// A property store the region cannot defer: it is not the region's last
    /// operation, its value is not the region's result, or the region already
    /// has one. A region commits a store only after every guard passed and the
    /// leaf returned, so a deopt resumes at the region entry with nothing to
    /// undo.
    DeferredStore {
        /// Bytecode `pc` of the `SetProp`.
        pc: u32,
    },
    /// A guard would have to run after arithmetic already executed, so a live
    /// register could not be reconstructed from constants and guard results.
    GuardAfterComputation {
        /// Bytecode `pc`.
        pc: u32,
    },
    /// A `LoadCompletion` reads the frame's completion before the region wrote
    /// one; the completion is not part of the register snapshot.
    LiveCompletion {
        /// Bytecode `pc`.
        pc: u32,
    },
    /// A register index exceeds the opcode stream bound the lowering uses.
    RegisterOutOfRange {
        /// Bytecode `pc`.
        pc: u32,
        /// Register index.
        register: u32,
    },
    /// The leaf needs more integer arguments than the baseline ABI provides.
    TooManyArguments,
    /// Binary64 remainder whose operand pair the `fdiv`/`frintz`/`fmul`/`fsub`
    /// expansion cannot reproduce exactly. The region stays interpreted; a
    /// remainder is never published as an approximation.
    InexactRemainder {
        /// Bytecode `pc` of the region's terminating `Return`.
        pc: u32,
    },
    /// `ae-codegen` refused the leaf for a reason the planner did not predict.
    Codegen {
        /// Codegen's message.
        message: String,
    },
    /// The lowering refuses this exact combination (for example a runtime
    /// operand feeding a float op, which has no value guard).
    Lowering {
        /// Bytecode `pc`.
        pc: u32,
    },
    /// A `Call` whose candidate callee is the calling function itself.
    /// Inlining it would not terminate, so the site stays in Tier 0.
    RecursiveCall {
        /// Bytecode `pc` of the `Call`.
        pc: u32,
    },
    /// A `Call` outside the frame-elision subset: a method, construct, or eval
    /// call, a callee that is not statically a small arrow leaf, or an argument
    /// sequence or callee body that is not a straight-line int32 computation.
    CallNotInlined {
        /// Bytecode `pc` of the `Call`.
        pc: u32,
    },
}

impl fmt::Display for UnsupportedReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRegion => write!(formatter, "no straight-line numeric region ends in Return"),
            Self::ControlFlow { pc } => write!(formatter, "control flow at pc {pc}"),
            Self::Opcode { pc, op } => write!(formatter, "opcode {op} at pc {pc} is not lowered"),
            Self::NonNumericConstant { pc } => {
                write!(formatter, "non-numeric constant at pc {pc}")
            }
            Self::NonConstantKey { pc } => {
                write!(
                    formatter,
                    "property key at pc {pc} is not a constant string"
                )
            }
            Self::DeferredStore { pc } => {
                write!(
                    formatter,
                    "property store at pc {pc} is not the region's deferred write"
                )
            }
            Self::GuardAfterComputation { pc } => {
                write!(formatter, "guard at pc {pc} follows a computed value")
            }
            Self::LiveCompletion { pc } => {
                write!(
                    formatter,
                    "LoadCompletion at pc {pc} reads the frame completion"
                )
            }
            Self::RegisterOutOfRange { pc, register } => {
                write!(formatter, "register {register} at pc {pc} is out of range")
            }
            Self::TooManyArguments => write!(formatter, "region needs too many arguments"),
            Self::InexactRemainder { pc } => {
                write!(formatter, "binary64 remainder at pc {pc} is not exact")
            }
            Self::Codegen { message } => write!(formatter, "codegen refused the leaf: {message}"),
            Self::Lowering { pc } => write!(formatter, "lowering refused the op at pc {pc}"),
            Self::RecursiveCall { pc } => write!(formatter, "call at pc {pc} targets the caller"),
            Self::CallNotInlined { pc } => write!(formatter, "call at pc {pc} is not inlinable"),
        }
    }
}

impl std::error::Error for UnsupportedReason {}

/// A planned region and its published leaf.
#[derive(Debug)]
pub(crate) struct RegionPlan {
    pub(crate) region: Tier1Region,
    pub(crate) leaf: Leaf,
}

/// Longest supported suffix of `func`, or the first reason the whole-entry
/// function is not a region.
///
/// `function` is the compiled function index the plan refers to; the runtime
/// rebases it to the linked program before running.
pub(crate) fn plan(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
) -> Result<RegionPlan, UnsupportedReason> {
    let mut first = None;
    let mut start = 0_usize;
    while start < func.ops.len() {
        match suffix(function, func, constants, start) {
            Ok(plan) => return Ok(plan),
            Err(reason) => {
                // An unsupported opcode cannot belong to *any* region, so the
                // next candidate starts after it. Every other refusal may be a
                // droppable instruction, so try the next pc.
                let jump = match &reason {
                    UnsupportedReason::Opcode { pc, .. }
                    | UnsupportedReason::ControlFlow { pc } => {
                        usize::try_from(*pc).map_or(start + 1, |pc| pc.saturating_add(1))
                    }
                    _ => start + 1,
                };
                if first.is_none() {
                    first = Some(reason);
                }
                start = jump.max(start + 1);
            }
        }
    }
    Err(first.unwrap_or(UnsupportedReason::NoRegion))
}

/// What one opcode does to the frame.
///
/// The three flags are independent opcode properties (a terminator is not
/// effectful, a completion write is not a register write), so an enum would
/// not shrink the representation.
#[allow(clippy::struct_excessive_bools)]
struct Effect {
    value: Vec<u32>,
    object: Option<u32>,
    key: Option<u32>,
    write: Option<u32>,
    /// `SetCompletion` writes the completion pseudo-register.
    completion_write: bool,
    /// `LoadCompletion` reads the completion pseudo-register.
    completion_read: bool,
    /// The region terminator.
    terminator: bool,
    /// May run user code in Tier 0 when the region is not entered, so it is
    /// never eliminated even when its destination is dead.
    effectful: bool,
}

impl Effect {
    fn new() -> Self {
        Self {
            value: Vec::new(),
            object: None,
            key: None,
            write: None,
            completion_write: false,
            completion_read: false,
            terminator: false,
            effectful: false,
        }
    }
}

fn effect(op: &Op, pc: usize) -> Result<Effect, UnsupportedReason> {
    let pc = u32::try_from(pc).unwrap_or(u32::MAX);
    let mut effect = Effect::new();
    match *op {
        Op::Nop => {}
        Op::LoadConst { dst, .. } | Op::LoadArg { dst, .. } => effect.write = Some(dst),
        Op::Move { dst, src } | Op::Un { dst, src, .. } => {
            effect.value.push(src);
            effect.write = Some(dst);
        }
        Op::Bin {
            dst, left, right, ..
        } => {
            effect.value.push(left);
            effect.value.push(right);
            effect.write = Some(dst);
        }
        Op::GetProp { dst, obj, key } => {
            effect.object = Some(obj);
            effect.key = Some(key);
            effect.write = Some(dst);
            effect.effectful = true;
        }
        Op::SetProp { obj, key, src } => {
            effect.object = Some(obj);
            effect.key = Some(key);
            effect.value.push(src);
            effect.effectful = true;
        }
        Op::SetCompletion { src } => {
            effect.value.push(src);
            effect.completion_write = true;
        }
        Op::LoadCompletion { dst } => {
            effect.write = Some(dst);
            effect.completion_read = true;
        }
        Op::Return { src } => {
            effect.value.push(src);
            effect.terminator = true;
        }
        _ => {
            return Err(UnsupportedReason::Opcode {
                pc,
                op: format!("{op:?}")
                    .chars()
                    .take_while(|ch| *ch != ' ')
                    .collect(),
            });
        }
    }
    Ok(effect)
}

/// Backward liveness over `ops`, which must end in `Return`.
fn keep(ops: &[Op], base: usize, bound: usize) -> Result<Vec<bool>, UnsupportedReason> {
    let Some(last) = ops.len().checked_sub(1) else {
        return Err(UnsupportedReason::NoRegion);
    };
    if !matches!(ops.get(last), Some(Op::Return { .. })) {
        return Err(UnsupportedReason::NoRegion);
    }
    let completion = bound;
    let mut live = vec![false; bound + 1];
    let mut kept = vec![false; ops.len()];
    for index in (0..ops.len()).rev() {
        let pc = base + index;
        let effect = effect(ops.get(index).ok_or(UnsupportedReason::NoRegion)?, pc)?;
        if effect.terminator && index != last {
            return Err(UnsupportedReason::ControlFlow {
                pc: u32::try_from(pc).unwrap_or(u32::MAX),
            });
        }
        kept[index] = if effect.terminator {
            true
        } else if effect.completion_write {
            live[completion]
        } else {
            match effect.write {
                Some(write) => {
                    live[usize::try_from(write).unwrap_or(usize::MAX)] || effect.effectful
                }
                None => effect.effectful,
            }
        };
        if !kept[index] {
            continue;
        }
        for register in effect.value {
            let slot = live
                .get_mut(usize::try_from(register).unwrap_or(usize::MAX))
                .ok_or(UnsupportedReason::RegisterOutOfRange {
                    pc: u32::try_from(pc).unwrap_or(u32::MAX),
                    register,
                })?;
            *slot = true;
        }
        if effect.object.is_some() || effect.key.is_some() {
            // The guard reads both operands even when the destination is dead.
            for register in effect.object.into_iter().chain(effect.key) {
                let slot = live
                    .get_mut(usize::try_from(register).unwrap_or(usize::MAX))
                    .ok_or(UnsupportedReason::RegisterOutOfRange {
                        pc: u32::try_from(pc).unwrap_or(u32::MAX),
                        register,
                    })?;
                *slot = true;
            }
        }
        if effect.completion_read || effect.completion_write {
            live[completion] = true;
        }
        if let Some(write) = effect.write {
            let slot = live
                .get_mut(usize::try_from(write).unwrap_or(usize::MAX))
                .ok_or(UnsupportedReason::RegisterOutOfRange {
                    pc: u32::try_from(pc).unwrap_or(u32::MAX),
                    register: write,
                })?;
            *slot = true;
        }
    }
    Ok(kept)
}

fn pc_of(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

// One linear pass: liveness, guard placement, safepoint capture, and lowering.
#[allow(clippy::too_many_lines)]
fn suffix(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
) -> Result<RegionPlan, UnsupportedReason> {
    let tail = func.ops.get(start..).ok_or(UnsupportedReason::NoRegion)?;
    // The region ends at the first `Return` at or after `start`. Instructions
    // after it are reachable only through a jump the region does not contain,
    // so they are not part of this safepoint stream.
    let Some(return_offset) = tail.iter().position(|op| matches!(op, Op::Return { .. })) else {
        return Err(UnsupportedReason::NoRegion);
    };
    let ops = tail
        .get(..=return_offset)
        .ok_or(UnsupportedReason::NoRegion)?;
    let kept = keep(ops, start, func.ops.len())?;
    let bound = func.ops.len();
    let mut defined = vec![false; bound];
    let mut strings: Vec<Option<String>> = vec![None; bound];
    let mut string_pc: Vec<Option<usize>> = vec![None; bound];
    let mut value_arg: Vec<Option<u32>> = vec![None; bound];
    let mut provenance: Vec<Option<SnapshotValue>> = vec![None; bound];
    let mut property_reads: Vec<(usize, u32)> = Vec::new();
    let mut argument_reads: Vec<(usize, u32)> = Vec::new();
    let mut guards: Vec<GuardSite> = Vec::new();
    let mut used_key_load: Vec<usize> = Vec::new();
    let mut next_arg = 0_u32;
    let mut computed = false;
    let mut seen_completion = false;
    let mut store: Option<DeferredStore> = None;

    for (offset, op) in ops.iter().enumerate() {
        if !kept.get(offset).copied().unwrap_or(false) {
            continue;
        }
        let index = start + offset;
        let pc = pc_of(index);
        let effect = effect(op, index)?;
        // A guarded property op first: its key must already be a constant
        // string, and its base must be a live-in register — the leaf carries
        // integers only, so an object value never crosses the ABI.
        if let Some(object) = effect.object {
            if !in_bounds(object, bound) {
                return Err(UnsupportedReason::RegisterOutOfRange {
                    pc,
                    register: object,
                });
            }
            if defined[usize::try_from(object).unwrap_or(usize::MAX)] {
                return Err(UnsupportedReason::Lowering { pc });
            }
            let key = effect.key.ok_or(UnsupportedReason::Lowering { pc })?;
            match op {
                Op::GetProp { .. } => {
                    let text =
                        constant_key(key, &strings, &string_pc, &mut used_key_load, bound, pc)?;
                    if computed {
                        return Err(UnsupportedReason::GuardAfterComputation { pc });
                    }
                    let arg = if let Some((_, arg)) =
                        property_reads.iter().find(|(read, _)| *read == index)
                    {
                        *arg
                    } else {
                        let arg = next_arg;
                        next_arg = next_arg
                            .checked_add(1)
                            .ok_or(UnsupportedReason::TooManyArguments)?;
                        guards.push(GuardSite {
                            pc,
                            guard: Guard::OwnInt32Property {
                                source: ValueSource::Register(object),
                                key: text,
                                arg,
                            },
                            slots: snapshot_of(&provenance),
                        });
                        property_reads.push((index, arg));
                        arg
                    };
                    let dst = effect.write.ok_or(UnsupportedReason::Lowering { pc })?;
                    mark_defined(&mut defined, dst);
                    provenance[usize::try_from(dst).unwrap_or(usize::MAX)] =
                        Some(SnapshotValue::Guard(arg));
                }
                Op::SetProp { src, .. } => {
                    if store.is_some() {
                        return Err(UnsupportedReason::DeferredStore { pc });
                    }
                    // The write happens after the leaf, so this guard protects
                    // the region entry, not its own `pc`: a failure or forced
                    // deopt resumes at `start` and Tier 0 re-executes the
                    // region with no side effect to undo. The name comes from
                    // the live-in key register, so the plan does not have to
                    // prove which string Tier 0 loaded into it.
                    if !in_bounds(key, bound) {
                        return Err(UnsupportedReason::RegisterOutOfRange { pc, register: key });
                    }
                    if defined[usize::try_from(key).unwrap_or(usize::MAX)] {
                        return Err(UnsupportedReason::Lowering { pc });
                    }
                    let guard = u32::try_from(guards.len())
                        .map_err(|_| UnsupportedReason::TooManyArguments)?;
                    guards.push(GuardSite {
                        pc: pc_of(start),
                        guard: Guard::WritableOwnProperty {
                            source: ValueSource::Register(object),
                            key: ValueSource::Register(key),
                        },
                        slots: Vec::new(),
                    });
                    store = Some(DeferredStore {
                        pc,
                        offset,
                        guard,
                        source: *src,
                    });
                }
                _ => return Err(UnsupportedReason::Lowering { pc }),
            }
        }

        // Value operands: every read before a definition is a guard input.
        for register in &effect.value {
            let slot = usize::try_from(*register).unwrap_or(usize::MAX);
            if !in_bounds(*register, bound) {
                return Err(UnsupportedReason::RegisterOutOfRange {
                    pc,
                    register: *register,
                });
            }
            if defined[slot] {
                continue;
            }
            if computed {
                return Err(UnsupportedReason::GuardAfterComputation { pc });
            }
            if value_arg[slot].is_none() {
                let arg = next_arg;
                next_arg = next_arg
                    .checked_add(1)
                    .ok_or(UnsupportedReason::TooManyArguments)?;
                value_arg[slot] = Some(arg);
                guards.push(GuardSite {
                    pc,
                    guard: Guard::Int32 {
                        source: ValueSource::Register(*register),
                        arg,
                    },
                    slots: snapshot_of(&provenance),
                });
            }
        }

        // Writes.
        match op {
            Op::LoadConst { dst, idx } => {
                let Some(constant) = constants.get(usize::try_from(*idx).unwrap_or(usize::MAX))
                else {
                    return Err(UnsupportedReason::NonNumericConstant { pc });
                };
                match constant {
                    Constant::Number(value) => {
                        provenance[usize::try_from(*dst).unwrap_or(usize::MAX)] =
                            Some(SnapshotValue::Number(*value));
                    }
                    Constant::String(text) => {
                        let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                        strings[slot] = Some(text.clone());
                        string_pc[slot] = Some(index);
                        provenance[slot] = Some(SnapshotValue::String(text.clone()));
                    }
                    Constant::Wtf16(_) | Constant::BigInt(_) => {
                        return Err(UnsupportedReason::NonNumericConstant { pc });
                    }
                }
                mark_defined(&mut defined, *dst);
            }
            Op::LoadArg {
                dst,
                index: frame_index,
            } => {
                let arg = next_arg;
                next_arg = next_arg
                    .checked_add(1)
                    .ok_or(UnsupportedReason::TooManyArguments)?;
                guards.push(GuardSite {
                    pc,
                    guard: Guard::Int32 {
                        source: ValueSource::Argument(*frame_index),
                        arg,
                    },
                    slots: snapshot_of(&provenance),
                });
                argument_reads.push((index, arg));
                provenance[usize::try_from(*dst).unwrap_or(usize::MAX)] =
                    Some(SnapshotValue::Guard(arg));
                mark_defined(&mut defined, *dst);
            }
            Op::Move { dst, src } => {
                let slot = usize::try_from(*src).unwrap_or(usize::MAX);
                let source = provenance
                    .get(slot)
                    .and_then(Clone::clone)
                    .or_else(|| value_arg[slot].map(SnapshotValue::Guard))
                    .unwrap_or(SnapshotValue::Undefined);
                provenance[usize::try_from(*dst).unwrap_or(usize::MAX)] = Some(source);
                mark_defined(&mut defined, *dst);
            }
            Op::Un { dst, .. } | Op::Bin { dst, .. } => {
                computed = true;
                provenance[usize::try_from(*dst).unwrap_or(usize::MAX)] = None;
                mark_defined(&mut defined, *dst);
            }
            Op::SetCompletion { .. } => {
                seen_completion = true;
            }
            Op::LoadCompletion { dst } => {
                if !seen_completion {
                    return Err(UnsupportedReason::LiveCompletion { pc });
                }
                computed = true;
                provenance[usize::try_from(*dst).unwrap_or(usize::MAX)] = None;
                mark_defined(&mut defined, *dst);
            }
            Op::GetProp { .. } | Op::SetProp { .. } | Op::Nop | Op::Return { .. } => {}
            _ => {
                return Err(UnsupportedReason::Opcode {
                    pc,
                    op: format!("{op:?}")
                        .chars()
                        .take_while(|ch| *ch != ' ')
                        .collect(),
                });
            }
        }
    }

    // A lone `Return` (guarding the value some other instruction produced) is
    // not a baseline region: the tier must replace arithmetic, a property read,
    // or a property write, otherwise `emit`/`run` would report compilation for
    // every function.
    let replaces_operation = kept.iter().enumerate().any(|(offset, keep)| {
        *keep
            && matches!(
                ops[offset],
                Op::Bin { .. } | Op::Un { .. } | Op::GetProp { .. } | Op::SetProp { .. }
            )
    });
    if !replaces_operation {
        return Err(UnsupportedReason::NoRegion);
    }

    // A deferred store commits after the leaf returns, so the runtime has no
    // value other than `x0` to write: the store must be the region's last
    // operation and its source must be the register `Return` reads.
    if let Some(store) = &store {
        let terminator = ops
            .len()
            .checked_sub(1)
            .ok_or(UnsupportedReason::NoRegion)?;
        let last_kept = (0..terminator)
            .rev()
            .find(|offset| kept.get(*offset).copied().unwrap_or(false));
        if last_kept != Some(store.offset) {
            return Err(UnsupportedReason::DeferredStore { pc: store.pc });
        }
        let Some(Op::Return { src }) = ops.get(terminator) else {
            return Err(UnsupportedReason::NoRegion);
        };
        if *src != store.source {
            return Err(UnsupportedReason::DeferredStore { pc: store.pc });
        }
    }
    let stores: Vec<StoreSite> = store
        .iter()
        .map(|store| StoreSite {
            guard: store.guard,
            pc: store.pc,
        })
        .collect();

    // Lower the kept stream with guard inputs seeded as leaf arguments.
    let mut cells = vec![None; bound];
    for (register, arg) in value_arg.iter().enumerate() {
        if let Some(arg) = *arg {
            let Ok(arg) = u8::try_from(arg) else {
                return Err(UnsupportedReason::TooManyArguments);
            };
            cells[register] = Some(Sym::Arg(arg));
        }
    }
    let mut shape = Shape::region(bound, cells, property_reads, argument_reads);
    let mut returned = None;
    for (offset, op) in ops.iter().enumerate() {
        if !kept[offset] {
            continue;
        }
        let index = start + offset;
        let pc = pc_of(index);
        if let Op::LoadConst { idx, .. } = op {
            let constant = constants.get(usize::try_from(*idx).unwrap_or(usize::MAX));
            if matches!(constant, Some(Constant::String(_))) {
                if used_key_load.contains(&index) {
                    continue;
                }
                return Err(UnsupportedReason::NonNumericConstant { pc });
            }
        }
        if matches!(op, Op::SetProp { .. }) {
            // The runtime commits the store from the leaf's result; the leaf
            // itself computes only the value, exactly like the `Return` that
            // follows it.
            continue;
        }
        if !shape.record_region(index, op, constants) {
            return Err(UnsupportedReason::Lowering { pc });
        }
        if let Op::Return { src } = op {
            returned = Some(*src);
        }
    }
    let Some(returned) = returned else {
        return Err(UnsupportedReason::NoRegion);
    };
    let Some(symbol) = shape.read(returned) else {
        return Err(UnsupportedReason::Lowering {
            pc: pc_of(start + ops.len() - 1),
        });
    };
    let Some(leaf) = shape.build(symbol) else {
        return Err(UnsupportedReason::Lowering {
            pc: pc_of(start + ops.len() - 1),
        });
    };
    let result = shape.result_kind(symbol);
    let args = u32::from(leaf.func.arg_count());
    let Some(return_pc) = ops.len().checked_sub(1) else {
        return Err(UnsupportedReason::NoRegion);
    };
    let region = Tier1Region {
        function,
        start_pc: pc_of(start),
        return_pc: pc_of(start + return_pc),
        return_register: returned,
        result,
        args,
        guards,
        stores,
    };
    Ok(RegionPlan { region, leaf })
}

/// A property store the region defers until after its leaf returns.
struct DeferredStore {
    /// Bytecode `pc` of the `SetProp`.
    pc: u32,
    /// Offset of the `SetProp` in `ops`.
    offset: usize,
    /// Index of the guard in [`Tier1Region::guards`].
    guard: u32,
    /// Register whose value is stored.
    source: u32,
}

/// The constant string a property op uses as its key.
///
/// Records the in-region `LoadConst` that produced the string so the lowering
/// drops that load: the guard carries the text, so the leaf never materializes
/// it. A key the region did not materialize is not a constant this plan can
/// name.
fn constant_key(
    key: u32,
    strings: &[Option<String>],
    string_pc: &[Option<usize>],
    used_key_load: &mut Vec<usize>,
    bound: usize,
    pc: u32,
) -> Result<String, UnsupportedReason> {
    if !in_bounds(key, bound) {
        return Err(UnsupportedReason::RegisterOutOfRange { pc, register: key });
    }
    let slot = usize::try_from(key).unwrap_or(usize::MAX);
    let text = strings
        .get(slot)
        .and_then(Clone::clone)
        .ok_or(UnsupportedReason::NonConstantKey { pc })?;
    if let Some(load) = string_pc.get(slot).and_then(|pc| *pc) {
        used_key_load.push(load);
    }
    Ok(text)
}

/// The safepoint register file: every register the region wrote before now.
fn snapshot_of(provenance: &[Option<SnapshotValue>]) -> Vec<SnapshotSlot> {
    provenance
        .iter()
        .enumerate()
        .filter_map(|(register, value)| {
            value.clone().map(|value| SnapshotSlot {
                register: u32::try_from(register).unwrap_or(u32::MAX),
                value,
            })
        })
        .collect()
}

fn in_bounds(register: u32, bound: usize) -> bool {
    usize::try_from(register).is_ok_and(|register| register < bound)
}

/// Marks `register` defined. Provenance is left as the caller set it; a write
/// to a register the region produced cannot be observed before its own guard.
fn mark_defined(defined: &mut [bool], register: u32) {
    if let Some(slot) = defined.get_mut(usize::try_from(register).unwrap_or(usize::MAX)) {
        *slot = true;
    }
}

/// Compiles a region plan into machine code.
///
/// A refusal is a typed deopt, never an error and never an approximation: the
/// caller interprets the function instead of publishing a leaf that disagrees
/// with it.
///
/// # Errors
/// Returns [`UnsupportedReason`] when the leaf cannot be published exactly,
/// including an `frem` pair whose division expansion is not bit-exact.
pub(crate) fn compile(plan: &RegionPlan) -> Result<ae_codegen::CompiledCode, UnsupportedReason> {
    match publish(&plan.leaf) {
        Ok(code) => Ok(code),
        Err(BaselineError::Codegen(ae_codegen::CodegenError::InexactRemainder { .. })) => {
            Err(UnsupportedReason::InexactRemainder {
                pc: plan.region.return_pc,
            })
        }
        Err(error) => Err(UnsupportedReason::Codegen {
            message: error.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{UnsupportedReason, plan};
    use ae_js_bytecode::{BIN_ADD, ByteFunc, Constant, Op};
    use ae_js_vm::jit::{Guard, ValueSource};

    fn func(ops: Vec<Op>, registers: u32, length: u32) -> ByteFunc {
        ByteFunc {
            name: None,
            source: None,
            new_target: false,
            length,
            ops,
            registers,
            strict: true,
            arrow: true,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: false,
            script: false,
            field_inits: Vec::new(),
            no_arguments: false,
            private_names: Vec::new(),
            mapped_params: Vec::new(),
            non_simple_params: false,
        }
    }

    fn two_arg_add() -> ByteFunc {
        func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadArg { dst: 1, index: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_ADD,
                    left: 0,
                    right: 1,
                },
                Op::Return { src: 2 },
            ],
            3,
            2,
        )
    }

    #[test]
    fn load_argument_guards_are_planned_at_entry() -> Result<(), UnsupportedReason> {
        let func = two_arg_add();
        let plan = plan(0, &func, &[])?;
        assert_eq!(plan.region.start_pc, 0);
        assert_eq!(plan.region.return_pc, 3);
        assert_eq!(plan.region.return_register, 2);
        assert_eq!(plan.region.args, 2);
        assert_eq!(
            plan.region.guards,
            vec![
                ae_js_vm::jit::GuardSite {
                    pc: 0,
                    guard: Guard::Int32 {
                        source: ValueSource::Argument(0),
                        arg: 0,
                    },
                    slots: Vec::new(),
                },
                ae_js_vm::jit::GuardSite {
                    pc: 1,
                    guard: Guard::Int32 {
                        source: ValueSource::Argument(1),
                        arg: 1,
                    },
                    // The first argument's guard result is already installed.
                    slots: vec![ae_js_vm::jit::SnapshotSlot {
                        register: 0,
                        value: ae_js_vm::jit::SnapshotValue::Guard(0),
                    }],
                },
            ]
        );
        assert_eq!(plan.leaf.func.arg_count(), 2);
        Ok(())
    }

    #[test]
    fn unsupported_shapes_are_typed() {
        let mut func = two_arg_add();
        func.ops = vec![Op::Throw { src: 0 }, Op::Return { src: 0 }];
        let reason = plan(0, &func, &[Constant::Number(1.0)]);
        assert!(
            matches!(reason, Err(UnsupportedReason::Opcode { pc: 0, .. })),
            "{reason:?}"
        );
    }

    #[test]
    fn a_store_that_is_not_the_last_operation_is_typed() {
        // `SetProp` writes no register, so the only value a region can commit is
        // the leaf's result. A store followed by another kept op has no such
        // value, and the planner refuses it instead of committing something
        // else.
        let func = func(
            vec![
                Op::SetProp {
                    obj: 0,
                    key: 2,
                    src: 1,
                },
                Op::LoadConst { dst: 1, idx: 0 },
                Op::Return { src: 1 },
            ],
            3,
            0,
        );
        let reason = plan(0, &func, &[Constant::Number(7.0)]);
        assert!(
            matches!(reason, Err(UnsupportedReason::DeferredStore { pc: 0 })),
            "{reason:?}"
        );
    }

    #[test]
    fn a_trailing_store_is_guarded_at_the_region_entry() -> Result<(), Box<dyn std::error::Error>> {
        // The store's source is the returned register, so the region may
        // commit it; the guard is planned at `start` with no safepoint slots.
        let func = func(
            vec![
                Op::SetProp {
                    obj: 0,
                    key: 2,
                    src: 1,
                },
                Op::Nop,
                Op::Return { src: 1 },
            ],
            3,
            0,
        );
        let plan = plan(0, &func, &[])?;
        assert_eq!(plan.region.start_pc, 0);
        assert_eq!(plan.region.stores.len(), 1);
        assert_eq!(plan.region.stores[0].guard, 0);
        assert_eq!(plan.region.stores[0].pc, 0);
        assert_eq!(
            plan.region.guards[0],
            ae_js_vm::jit::GuardSite {
                pc: 0,
                guard: Guard::WritableOwnProperty {
                    source: ValueSource::Register(0),
                    key: ValueSource::Register(2),
                },
                slots: Vec::new(),
            }
        );
        Ok(())
    }
}
