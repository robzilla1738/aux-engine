//! Tier 1 guarded-region planning.
//!
//! Spec: SPEC.md §14 (Tier 1 baseline templates, bidirectional OSR/deopt).
//!
//! Each program publishes one guarded region. Baseline planning accepts a
//! prefix or a value-producing run as well as a returning suffix. Peak
//! planning searches for a region that feeds the function's own `Return`.
//! A suffix may read registers the interpreter already produced (a function
//! prefix or an earlier statement), so those registers become guard inputs
//! instead of being refused:
//!
//! * an arithmetic operand must be an exact int32 (`Guard::Int32`);
//! * a returned strict comparison may use numeric, string or identity keys
//!   (`Guard::StrictEquality`). `BigInt` operands deopt for mathematical equality;
//! * a `GetProp` base must be a plain object whose own data property is an
//!   exact int32 (`Guard::OwnInt32Property`); a non-plain receiver, an accessor,
//!   a missing own property, or a wider value bails out and Tier 0 performs the
//!   real read exactly once;
//! * a `SetProp` whose value is the region's result may end the region. Its
//!   target must be an own writable data property of a plain object
//!   (`Guard::WritableOwnProperty`); every other store target bails out and
//!   Tier 0 performs the real write, including its strict-mode `TypeError`.
//! * a `let`/`const` pair (`Declare` + `InitName`) whose initialized value
//!   is the region's result may end the region the same way
//!   (`Guard::DeclareBinding`): the guard anchored at the region entry
//!   proves the binding can still be created, and the runtime commits
//!   `declare` + `init_name` after the leaf returns. Any other binding
//!   write, and any read of a name the slice declares, stays refused.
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
//! refused, so the emitted integer never disagrees with the double JavaScript
//! would produce. An intermediate consumed by another integer node must also be
//! its own `f64` value (`|v| <= 2^53`), because JavaScript rounds it before the
//! next operation; a wider one is refused and the planner starts the region
//! after it instead.
//!
//! A region may contain forward conditional branches. A diamond (`JumpIf` to an
//! else arm that ends in a forward `Jump`), a one-armed `if`, and an early
//! `Return` are if-converted: both arms are planned from the same entry state,
//! and a register whose value differs at the join becomes a branchless
//! [`crate::Shape::select_node`] over the branch predicate. A comparison lowers
//! to an internal `0`/`1`. Arithmetic consumes it directly. A Boolean
//! live-out carries a result tag so the VM can restore its type. Every
//! guard a branch makes control-dependent is anchored at the region's first
//! instruction with an empty safepoint, so a failing guard replays the whole
//! region in Tier 0 whatever path the branch would have taken. A branch region
//! has no deferred store: a write is control-dependent.
//!
//! # Tier 2 binary64 lowering
//!
//! A guarded int32 is also the only runtime value this region can widen to
//! binary64 exactly, and it does: an arithmetic, division, or unary-minus
//! operand that needs a binary64 representation is widened with integer ops plus
//! one `fsub` (see `int32_to_float` in the crate root), and a runtime value whose
//! range is not proven inside int32 is refused. Division is
//! IEEE-754 and therefore exactly ECMAScript division for every pair, including
//! a zero divisor, both infinities, `-0`, and subnormals.
//!
//! Spec: ECMA-262 §6.1.6.1.6 (`Number::remainder`). For two proven int32s,
//! [`crate::int32_remainder`] truncates the quotient to i64, computes the
//! remainder exactly, and restores the dividend sign on zero. A zero divisor
//! yields NaN. Other binary64 pairs require a constant-pair proof from
//! `ae-codegen` or return [`UnsupportedReason::InexactRemainder`].
//!
//! Runtime ordering requires the exact int32 domain. Returned strict
//! comparisons can also compare canonical binary64 keys or exact UTF-16
//! words. Neither key representation may enter arithmetic or `ToInt32`.
//!
//! Anything outside that shape is a typed [`UnsupportedReason`]; nothing is
//! approximated silently. Dead pure instructions are dropped before lowering
//! so a stale move (the bytecode keeps the base register alive for compound
//! assignment) does not require an object to cross the integer ABI.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::fmt;

use ae_js_bytecode::{ByteFunc, Constant, DECL_CONST, DECL_LET, Op};
use ae_js_vm::jit::{
    Guard, GuardSite, SnapshotSlot, SnapshotValue, StoreSite, Tier1Region, ValueSource,
};

use crate::{BaselineError, Leaf, Shape, Sym, integer_binary, publish};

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
    /// Remainder outside the proven int32 path whose binary64 expansion
    /// cannot be certified for this operand pair. Tier 0 computes it.
    InexactRemainder {
        /// Bytecode `pc` of the region's terminating `Return`.
        pc: u32,
    },
    /// `ae-codegen` refused the leaf for a reason the planner did not predict.
    Codegen {
        /// Codegen's message.
        message: String,
    },
    /// An integer operation cannot be proven exact: its result could leave the
    /// `i64` domain the leaf computes in, or an intermediate would be rounded
    /// before the next operation. Tier 0 evaluates it instead of wrapping.
    IntegerRange {
        /// Bytecode `pc`.
        pc: u32,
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
    /// call, a callee without a known candidate, or a body or argument
    /// expression that cannot be expressed as a guarded arithmetic leaf.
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
            Self::IntegerRange { pc } => {
                write!(
                    formatter,
                    "integer op at pc {pc} is outside the exact i64 domain"
                )
            }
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

/// Which resume points a tier can publish. Apply this during the search so a
/// partial region cannot hide a later candidate that computes the return value.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Goal {
    AnyResume,
    FunctionReturn,
}

/// First supported baseline region of `func`.
///
/// `function` is the compiled function index the plan refers to; the runtime
/// rebases it to the linked program before running.
pub(crate) fn plan(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
) -> Result<RegionPlan, UnsupportedReason> {
    plan_for(function, func, constants, Goal::AnyResume)
}

/// Baseline return template. The VM evaluates the operands, including
/// any observable reads, before the guard. Only a single operation directly
/// producing the returned value can run here. No inlining or branch folding.
pub(crate) fn baseline_return(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
) -> Option<RegionPlan> {
    baseline_returns_all(function, func, constants)
        .into_iter()
        .next()
}

/// Every single-operator baseline return template in `func`, in bytecode order.
pub(crate) fn baseline_returns_all(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
) -> Vec<RegionPlan> {
    let mut plans = Vec::new();
    let mut covered_returns = Vec::new();
    for pc in 0..func.ops.len().saturating_sub(2) {
        if let Some(plan) = negated_instanceof_return(function, func, pc) {
            covered_returns.push(plan.region.return_pc);
            plans.push(plan);
        }
    }
    for (pc, pair) in func.ops.windows(2).enumerate() {
        let ret_pc = pc_of(pc + 1);
        if covered_returns.contains(&ret_pc) {
            continue;
        }
        if let [Op::Bin { dst, .. } | Op::Un { dst, .. }, Op::Return { src }] = pair
            && dst == src
            && let Some(plan) = strict_return(function, func, pc)
                .or_else(|| instanceof_return(function, func, pc))
                .or_else(|| not_return(function, func, pc))
                .or_else(|| suffix_linear(function, func, constants, pc).ok())
        {
            plans.push(plan);
        }
    }
    plans.sort_by_key(|p| p.region.start_pc);
    plans
}

fn build_literal_plan(
    function: u32,
    bound: usize,
    start_pc: usize,
    ops: &[Op],
    ret_reg: u32,
    constants: &[Constant],
) -> Option<RegionPlan> {
    let mut shape = Shape::region(bound, vec![None; bound], Vec::new(), Vec::new());
    for (off, op) in ops.iter().enumerate() {
        if !shape.record_region(start_pc + off, op, constants) {
            return None;
        }
    }
    let symbol = shape.read(ret_reg)?;
    shape.set_returned(symbol);
    let leaf = shape.build(symbol)?;
    let result = shape.result_kind(symbol);
    Some(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(start_pc),
            return_pc: pc_of(start_pc + ops.len()),
            return_register: ret_reg,
            result,
            args: u32::from(leaf.func.arg_count()),
            guards: Vec::new(),
            stores: Vec::new(),
        },
        leaf,
    })
}

fn build_zero_arg_return_plan(
    function: u32,
    start_pc: usize,
    op_len: usize,
    ret_reg: u32,
    result: ae_js_vm::jit::LeafResult,
    guards: Vec<GuardSite>,
) -> Option<RegionPlan> {
    let mut leaf_fn = ae_codegen::Function::new(0).ok()?;
    let zero = leaf_fn.iconst(0).ok()?;
    leaf_fn.set_return(zero).ok()?;
    Some(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(start_pc),
            return_pc: pc_of(start_pc + op_len),
            return_register: ret_reg,
            result,
            args: 0,
            guards,
            stores: Vec::new(),
        },
        leaf: Leaf {
            func: leaf_fn,
            blinded: false,
        },
    })
}

fn build_float_arg_return_plan(
    function: u32,
    start_pc: usize,
    op_len: usize,
    ret_reg: u32,
    source: ValueSource,
    negate: bool,
) -> Option<RegionPlan> {
    let mut leaf_fn = ae_codegen::Function::new(1).ok()?;
    let arg0 = leaf_fn.arg(0).ok()?;
    let (ret_val, blinded) = if negate {
        let sign = leaf_fn.iconst(i64::MIN).ok()?;
        let flipped = leaf_fn.binary(ae_codegen::Opcode::Xor, arg0, sign).ok()?;
        (flipped, true)
    } else {
        (arg0, false)
    };
    leaf_fn.set_return(ret_val).ok()?;
    Some(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(start_pc),
            return_pc: pc_of(start_pc + op_len),
            return_register: ret_reg,
            result: ae_js_vm::jit::LeafResult::Float,
            args: 1,
            guards: vec![GuardSite {
                pc: pc_of(start_pc),
                guard: Guard::Float64 { source, arg: 0 },
                slots: Vec::new(),
            }],
            stores: Vec::new(),
        },
        leaf: Leaf {
            func: leaf_fn,
            blinded,
        },
    })
}

/// One opcode that has no machine-code lowering, as a region of its own.
///
/// A call's pending argument list, the scope an `EnterEnv` pushes, and the
/// binding a `Declare` creates all live on the frame already, so the region needs
/// no guard and no computation: it marks the boundary and the runtime dispatches
/// the real opcode (`LeafResult::Deferred`). That is what makes a function whose
/// only work is a call — `return __max(a, b)` — reachable at all, and what lets a
/// body behind a head `EnterEnv`/`Declare` publish anything.
fn call_region(
    function: u32,
    func: &ByteFunc,
    start_pc: usize,
    environment_ops: bool,
) -> Option<RegionPlan> {
    let dst = match *func.ops.get(start_pc)? {
        Op::CallName { dst, .. } | Op::Call { dst, .. } => Some(dst),
        // An `EnterEnv` pushes the scope the guarded reads below resolve in and
        // a lexical `Declare` creates the binding; both are frame-resident and
        // need no computation. A script's hoisted `var` `Declare` is a no-op for
        // the frame, so it only qualifies when `environment_ops` asks for it.
        Op::EnterEnv if environment_ops => None,
        Op::Declare { kind, .. }
            if environment_ops
                && matches!(kind, ae_js_bytecode::DECL_LET | ae_js_bytecode::DECL_CONST) =>
        {
            None
        }
        _ => return None,
    };
    // `?` on the option: no resume point means the region cannot be re-entered.
    let resume = start_pc.checked_add(1)?;
    func.ops.get(resume)?;
    let mut leaf_fn = ae_codegen::Function::new(0).ok()?;
    let zero = leaf_fn.iconst(0).ok()?;
    leaf_fn.set_return(zero).ok()?;
    Some(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(start_pc),
            return_pc: pc_of(resume),
            return_register: dst.unwrap_or(0),
            result: ae_js_vm::jit::LeafResult::Deferred(dst.is_some()),
            args: 0,
            guards: Vec::new(),
            stores: Vec::new(),
        },
        leaf: Leaf {
            func: leaf_fn,
            blinded: false,
        },
    })
}

/// `-reg` (a completion value) over a live-in numeric operand.
///
/// The value-region counterpart of [`negated_numeric_return`]: the run is
/// exactly the negation of a register, or a binding read and its negation.
fn negated_numeric_value(
    function: u32,
    ops: &[Op],
    start: usize,
    resume: usize,
    return_register: u32,
) -> Option<RegionPlan> {
    let source = match ops {
        [Op::Un { dst, op, src }] if *op == ae_js_bytecode::UN_MINUS && *dst == return_register => {
            ValueSource::Register(*src)
        }
        [Op::GetName { dst: read, name }, Op::Un { dst, op, src }]
            if *op == ae_js_bytecode::UN_MINUS && src == read && *dst == return_register =>
        {
            ValueSource::Name(*name)
        }
        _ => return None,
    };
    let mut leaf_fn = ae_codegen::Function::new(1).ok()?;
    let arg0 = leaf_fn.arg(0).ok()?;
    leaf_fn.set_return(arg0).ok()?;
    Some(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(start),
            return_pc: pc_of(resume),
            return_register,
            result: ae_js_vm::jit::LeafResult::NegatedGuard(0),
            args: 1,
            guards: vec![GuardSite {
                pc: pc_of(start),
                guard: Guard::Numeric { source, arg: 0 },
                slots: Vec::new(),
            }],
            stores: Vec::new(),
        },
        leaf: Leaf {
            func: leaf_fn,
            blinded: false,
        },
    })
}

/// `-x; Return` over a runtime numeric operand, from a register or a binding.
///
/// The int32 template publishes an `Int32` guard, which every non-int32
/// operand fails at run time — a `BigInt` negation and a double negation are the
/// two shapes that reach this. Both are single, exact operations, so the region
/// proves the operand is *numeric* instead and lets the runtime negate it in the
/// operand's own type: Number negation is IEEE-754 `-x` (exact for `-0` and
/// `NaN`) and `BigInt` negation is `BigInt::neg` (ECMA-262 §13.5.5). Nothing is
/// coerced here: a non-numeric operand fails the guard and Tier 0 runs
/// `ToNumeric` (§7.1.4) exactly once.
///
/// Both admitted shapes end at the function's own `Return`, which becomes the
/// resume `pc`; the leaf carries no instruction for the read at all, the guard
/// argument is the whole computation.
fn negated_numeric_return(function: u32, func: &ByteFunc, start_pc: usize) -> Option<RegionPlan> {
    let ops = func.ops.get(start_pc..start_pc.checked_add(3)?)?;
    // `-reg; Return reg`: the operand is a live-in register.
    let (source, return_pc) = match ops {
        [Op::Un { dst, op, src }, Op::Return { src: returned }, _]
            if *op == ae_js_bytecode::UN_MINUS && dst == returned =>
        {
            (ValueSource::Register(*src), start_pc.checked_add(1)?)
        }
        // `name; -name; Return`: the read itself is the guard.
        [
            Op::GetName { dst: read, name },
            Op::Un { dst, op, src },
            Op::Return { src: returned },
        ] if *op == ae_js_bytecode::UN_MINUS && src == read && dst == returned => {
            (ValueSource::Name(*name), start_pc.checked_add(2)?)
        }
        _ => return None,
    };
    let return_register = match ops.get(1)? {
        Op::Un { dst, .. } => *dst,
        _ => return None,
    };
    let mut leaf_fn = ae_codegen::Function::new(1).ok()?;
    let arg0 = leaf_fn.arg(0).ok()?;
    leaf_fn.set_return(arg0).ok()?;
    Some(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(start_pc),
            return_pc: pc_of(return_pc),
            return_register,
            result: ae_js_vm::jit::LeafResult::NegatedGuard(0),
            args: 1,
            guards: vec![GuardSite {
                pc: pc_of(start_pc),
                guard: Guard::Numeric { source, arg: 0 },
                slots: Vec::new(),
            }],
            stores: Vec::new(),
        },
        leaf: Leaf {
            func: leaf_fn,
            blinded: false,
        },
    })
}

fn build_own_bool_prop_return_plan(
    function: u32,
    start_pc: usize,
    ret_reg: u32,
    obj_reg: u32,
    key: String,
) -> Option<RegionPlan> {
    let mut leaf_fn = ae_codegen::Function::new(1).ok()?;
    let arg0 = leaf_fn.arg(0).ok()?;
    leaf_fn.set_return(arg0).ok()?;
    Some(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(start_pc),
            return_pc: pc_of(start_pc + 1),
            return_register: ret_reg,
            result: ae_js_vm::jit::LeafResult::Boolean,
            args: 1,
            guards: vec![GuardSite {
                pc: pc_of(start_pc),
                guard: Guard::OwnBooleanProperty {
                    source: ValueSource::Register(obj_reg),
                    key,
                    arg: 0,
                },
                slots: Vec::new(),
            }],
            stores: Vec::new(),
        },
        leaf: Leaf {
            func: leaf_fn,
            blinded: false,
        },
    })
}

#[allow(clippy::too_many_lines)]
pub(crate) fn helper_literal_returns_all(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
) -> Vec<RegionPlan> {
    let bound = func.ops.len();
    let mut plans = Vec::new();
    let mut covered_returns = Vec::new();
    for (pc, triple) in func.ops.windows(3).enumerate() {
        if dead_start(func, pc) {
            continue;
        }
        match triple {
            [
                Op::LoadConst { dst: c_dst, idx },
                Op::Un {
                    dst: u_dst,
                    op: uop,
                    src: u_src,
                },
                Op::Return { src: r_src },
            ] if c_dst == u_src
                && u_dst == r_src
                && matches!(*uop, ae_js_bytecode::UN_MINUS | ae_js_bytecode::UN_PLUS)
                && matches!(
                    constants.get(usize::try_from(*idx).unwrap_or(usize::MAX)),
                    Some(Constant::Number(_))
                ) =>
            {
                if let Some(plan) =
                    build_literal_plan(function, bound, pc, &triple[..2], *r_src, constants)
                {
                    covered_returns.push(plan.region.return_pc);
                    plans.push(plan);
                }
            }
            [
                Op::GetName { dst: g_dst, name },
                Op::Un {
                    dst: u_dst,
                    op: uop,
                    src: u_src,
                },
                Op::Return { src: r_src },
            ] if g_dst == u_src
                && u_dst == r_src
                && matches!(*uop, ae_js_bytecode::UN_MINUS | ae_js_bytecode::UN_PLUS)
                && matches!(
                    constants.get(usize::try_from(*name).unwrap_or(usize::MAX)),
                    Some(Constant::String(ident)) if ident == "Infinity" || ident == "NaN"
                ) =>
            {
                if let Some(plan) = build_float_arg_return_plan(
                    function,
                    pc,
                    2,
                    *r_src,
                    ValueSource::Name(*name),
                    *uop == ae_js_bytecode::UN_MINUS,
                ) {
                    covered_returns.push(plan.region.return_pc);
                    plans.push(plan);
                }
            }
            _ => {}
        }
    }
    for (pc, pair) in func.ops.windows(2).enumerate() {
        let ret_pc = pc_of(pc + 1);
        if dead_start(func, pc) || covered_returns.contains(&ret_pc) {
            continue;
        }
        match pair {
            [Op::LoadBool { dst, .. }, Op::Return { src }] if dst == src => {
                if let Some(plan) =
                    build_literal_plan(function, bound, pc, &pair[..1], *src, constants)
                {
                    plans.push(plan);
                }
            }
            [Op::LoadNull { dst }, Op::Return { src }] if dst == src => {
                if let Some(plan) = build_zero_arg_return_plan(
                    function,
                    pc,
                    1,
                    *src,
                    ae_js_vm::jit::LeafResult::Null,
                    Vec::new(),
                ) {
                    plans.push(plan);
                }
            }
            [Op::LoadConst { dst, idx }, Op::Return { src }] if dst == src => {
                match constants.get(usize::try_from(*idx).unwrap_or(usize::MAX)) {
                    Some(Constant::Number(_)) => {
                        if let Some(plan) =
                            build_literal_plan(function, bound, pc, &pair[..1], *src, constants)
                        {
                            plans.push(plan);
                        }
                    }
                    Some(Constant::String(_) | Constant::Wtf16(_)) => {
                        if let Some(plan) = build_zero_arg_return_plan(
                            function,
                            pc,
                            1,
                            *src,
                            ae_js_vm::jit::LeafResult::ConstantString(*idx),
                            Vec::new(),
                        ) {
                            plans.push(plan);
                        }
                    }
                    _ => {}
                }
            }
            [Op::GetName { dst, name }, Op::Return { src }] if dst == src => {
                match constants.get(usize::try_from(*name).unwrap_or(usize::MAX)) {
                    Some(Constant::String(ident)) if ident == "undefined" => {
                        if let Some(plan) = build_zero_arg_return_plan(
                            function,
                            pc,
                            1,
                            *src,
                            ae_js_vm::jit::LeafResult::Undefined,
                            vec![GuardSite {
                                pc: pc_of(pc),
                                guard: Guard::IsUndefined {
                                    source: ValueSource::Name(*name),
                                },
                                slots: Vec::new(),
                            }],
                        ) {
                            plans.push(plan);
                        }
                    }
                    Some(Constant::String(ident)) if ident == "Infinity" || ident == "NaN" => {
                        if let Some(plan) = build_float_arg_return_plan(
                            function,
                            pc,
                            1,
                            *src,
                            ValueSource::Name(*name),
                            false,
                        ) {
                            plans.push(plan);
                        }
                    }
                    _ => {}
                }
            }
            [Op::GetProp { dst, obj, key }, Op::Return { src }] if dst == src && pc > 0 => {
                if let Some(Op::LoadConst { dst: k_dst, idx }) = func.ops.get(pc - 1)
                    && k_dst == key
                    && k_dst != obj
                {
                    let prop_key = match constants.get(usize::try_from(*idx).unwrap_or(usize::MAX))
                    {
                        Some(Constant::String(s)) => Some(s.clone()),
                        Some(Constant::Number(n)) => canonical_number_key(*n),
                        _ => None,
                    };
                    if let Some(prop_key) = prop_key
                        && let Some(plan) =
                            build_own_bool_prop_return_plan(function, pc, *src, *obj, prop_key)
                    {
                        plans.push(plan);
                    }
                }
            }
            _ => {}
        }
    }
    plans.sort_by_key(|p| p.region.start_pc);
    plans
}

pub(crate) fn suffix_branch_fallbacks(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    occupied: &[(u32, u32)],
) -> Vec<RegionPlan> {
    let mut spans = occupied.to_vec();
    let mut plans = Vec::new();
    for pc in 0..func.ops.len() {
        if !matches!(func.ops.get(pc), Some(Op::JumpIf { .. })) || dead_start(func, pc) {
            continue;
        }
        let Ok(end) = first_return(func, pc) else {
            continue;
        };
        let s = pc_of(pc);
        let e = pc_of(end);
        if spans.iter().any(|&(os, oe)| s < oe && e > os) {
            continue;
        }
        if let Ok(plan) = suffix_branch(function, func, constants, pc, end, Goal::FunctionReturn) {
            spans.push((s, e));
            plans.push(plan);
        }
    }
    plans
}

/// Spec: ECMA-262 §13.11.1 (`===` / `!==`). The two operands are already live
/// in registers at `pc`; resumes at `return_pc` writing `return_register`.
fn strict_op_plan(
    function: u32,
    func: &ByteFunc,
    pc: usize,
    return_pc: u32,
    expected_dst: u32,
    return_register: u32,
) -> Option<RegionPlan> {
    let Some(Op::Bin {
        dst,
        op,
        left,
        right,
    }) = func.ops.get(pc)
    else {
        return None;
    };
    if *dst != expected_dst {
        return None;
    }
    let negated = match *op {
        ae_js_bytecode::BIN_SEQ => false,
        ae_js_bytecode::BIN_SNE => true,
        _ => return None,
    };
    let mut shape = Shape::region(1, vec![None], Vec::new(), Vec::new());
    if !shape.key_equality(0, 0, 1, negated) {
        return None;
    }
    let result = shape.read(0)?;
    let leaf = shape.build(result)?;
    let region = Tier1Region {
        function,
        start_pc: pc_of(pc),
        return_pc,
        return_register,
        result: shape.result_kind(result),
        args: u32::from(leaf.func.arg_count()),
        guards: vec![GuardSite {
            pc: pc_of(pc),
            guard: Guard::StrictEquality {
                left: ValueSource::Register(*left),
                right: ValueSource::Register(*right),
                first_arg: 0,
                negated,
            },
            slots: Vec::new(),
        }],
        stores: Vec::new(),
    };
    Some(RegionPlan { region, leaf })
}

/// Spec: ECMA-262 §13.10.2 (`instanceof`) & §7.3.22 (`OrdinaryHasInstance`).
fn instanceof_op_plan(
    function: u32,
    func: &ByteFunc,
    pc: usize,
    return_pc: u32,
    expected_dst: u32,
    return_register: u32,
    negated: bool,
) -> Option<RegionPlan> {
    let Some(Op::Bin {
        dst,
        op,
        left,
        right,
    }) = func.ops.get(pc)
    else {
        return None;
    };
    if *dst != expected_dst || *op != ae_js_bytecode::BIN_INSTANCEOF {
        return None;
    }
    let mut shape = Shape::region(1, vec![None], Vec::new(), Vec::new());
    if !shape.key_equality(0, 0, 1, negated) {
        return None;
    }
    let result = shape.read(0)?;
    let leaf = shape.build(result)?;
    let region = Tier1Region {
        function,
        start_pc: pc_of(pc),
        return_pc,
        return_register,
        result: shape.result_kind(result),
        args: u32::from(leaf.func.arg_count()),
        guards: vec![GuardSite {
            pc: pc_of(pc),
            guard: Guard::OrdinaryHasInstance {
                object: ValueSource::Register(*left),
                target: ValueSource::Register(*right),
                first_arg: 0,
            },
            slots: Vec::new(),
        }],
        stores: Vec::new(),
    };
    Some(RegionPlan { region, leaf })
}

/// Spec: ECMA-262 §13.5.7 (`!`) and §7.1.2 (`ToBoolean`).
fn not_op_plan(
    function: u32,
    func: &ByteFunc,
    pc: usize,
    return_pc: u32,
    expected_dst: u32,
    return_register: u32,
) -> Option<RegionPlan> {
    let Some(Op::Un { dst, op, src }) = func.ops.get(pc) else {
        return None;
    };
    if *dst != expected_dst || *op != ae_js_bytecode::UN_NOT {
        return None;
    }
    let mut shape = Shape::region(1, vec![None], Vec::new(), Vec::new());
    if !shape.boolean_not_arg(0, 0) {
        return None;
    }
    let result = shape.read(0)?;
    let leaf = shape.build(result)?;
    let region = Tier1Region {
        function,
        start_pc: pc_of(pc),
        return_pc,
        return_register,
        result: shape.result_kind(result),
        args: u32::from(leaf.func.arg_count()),
        guards: vec![GuardSite {
            pc: pc_of(pc),
            guard: Guard::ToBoolean {
                source: ValueSource::Register(*src),
                arg: 0,
            },
            slots: Vec::new(),
        }],
        stores: Vec::new(),
    };
    Some(RegionPlan { region, leaf })
}

fn strict_return(function: u32, func: &ByteFunc, pc: usize) -> Option<RegionPlan> {
    let Some(Op::Return { src }) = func.ops.get(pc + 1) else {
        return None;
    };
    strict_op_plan(function, func, pc, pc_of(pc + 1), *src, *src)
}

fn instanceof_return(function: u32, func: &ByteFunc, pc: usize) -> Option<RegionPlan> {
    let Some(Op::Return { src }) = func.ops.get(pc + 1) else {
        return None;
    };
    instanceof_op_plan(function, func, pc, pc_of(pc + 1), *src, *src, false)
}

fn negated_instanceof_return(function: u32, func: &ByteFunc, pc: usize) -> Option<RegionPlan> {
    let [
        Op::Bin { dst: inst_dst, .. },
        Op::Un {
            dst: not_dst,
            op,
            src: not_src,
        },
        Op::Return { src: ret_src },
        ..,
    ] = func.ops.get(pc..)?
    else {
        return None;
    };
    if *op != ae_js_bytecode::UN_NOT || inst_dst != not_src || not_dst != ret_src {
        return None;
    }
    instanceof_op_plan(function, func, pc, pc_of(pc + 2), *inst_dst, *ret_src, true)
}

fn not_return(function: u32, func: &ByteFunc, pc: usize) -> Option<RegionPlan> {
    let Some(Op::Return { src }) = func.ops.get(pc + 1) else {
        return None;
    };
    not_op_plan(function, func, pc, pc_of(pc + 1), *src, *src)
}

fn plan_has_compute_op(func: &ByteFunc, plan: &RegionPlan) -> bool {
    region_has_compute_op(func, &plan.region)
}

fn region_has_compute_op(func: &ByteFunc, region: &Tier1Region) -> bool {
    let Ok(start) = usize::try_from(region.start_pc) else {
        return false;
    };
    let Ok(end) = usize::try_from(region.return_pc) else {
        return false;
    };
    func.ops.get(start..end).is_some_and(|ops| {
        ops.iter()
            .any(|op| matches!(op, Op::Bin { .. } | Op::Un { .. }))
    })
}

pub(crate) fn plan_has_compute_op_or_store(func: &ByteFunc, region: &Tier1Region) -> bool {
    region_has_compute_op(func, region)
        || !region.stores.is_empty()
        || plan_has_typed_op_guard(region)
}

fn plan_has_typed_op_guard(region: &Tier1Region) -> bool {
    region.guards.iter().any(|site| {
        matches!(
            site.guard,
            Guard::StrictEquality { .. }
                | Guard::OrdinaryHasInstance { .. }
                | Guard::ToBoolean { .. }
        )
    })
}

/// Search for the earliest suffix or eligible prefix, then try value regions.
pub(crate) fn plan_for(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    goal: Goal,
) -> Result<RegionPlan, UnsupportedReason> {
    let mut first = None;
    // A suffix that merely publishes `undefined` (the implicit epilogue of
    // a function with explicit returns, or an empty body) is the weakest
    // region this search can return: it must not shadow a computed suffix
    // or a value region a later start would find. Keep the first such
    // plan as a fallback and only publish it when nothing better plans.
    let mut undefined_fallback: Option<RegionPlan> = None;
    let reads = ReadCounts::new();
    for start in 0..func.ops.len() {
        // A negation over a runtime operand has no int32 lowering when the
        // operand is a BigInt or a double, yet it is a single exact operation.
        // This template therefore takes the bare `-x; Return x` shape ahead of
        // the int32 one: the guard proves the operand is numeric and the
        // runtime negates it in its own type, so no operand type deopts.
        if let Some(plan) = negated_numeric_return(function, func, start) {
            return Ok(plan);
        }
        let reason = match suffix(function, func, constants, start, goal) {
            Ok(plan) if plan.region.result == ae_js_vm::jit::LeafResult::Undefined => {
                if undefined_fallback.is_none() {
                    undefined_fallback = Some(plan);
                }
                UnsupportedReason::NoRegion
            }
            Ok(plan) => {
                // A plan whose binding guard the leaf cannot publish (for
                // example a remainder against a wide constant, which
                // codegen refuses) must not shadow a shorter suffix that
                // publishes: record the typed compile refusal and keep
                // searching. Plans without a name guard keep the existing
                // publish-or-refuse behaviour at the caller.
                let has_name_guard = plan.region.guards.iter().any(|site| {
                    matches!(
                        site.guard,
                        Guard::Int32 {
                            source: ValueSource::Name(_),
                            ..
                        }
                    )
                });
                if has_name_guard && let Err(reason) = compile(&plan) {
                    reason
                } else {
                    return Ok(plan);
                }
            }
            Err(reason) => reason,
        };
        // Prefixes resume before a binding write or argument construction.
        if goal == Goal::AnyResume
            && let Ok(plan) = prefix(function, func, constants, start, &reads)
        {
            return Ok(plan);
        }
        // A refused arithmetic operation explains more than an earlier
        // unsupported binding read.
        if first
            .as_ref()
            .is_none_or(|prior| specificity(&reason) > specificity(prior))
        {
            first = Some(reason);
        }
    }
    if let Some(live) = value_live_in(func, goal)
        && let Some(plan) = (0..func.ops.len())
            .filter_map(|start| value_region(function, func, constants, start, &live).ok())
            .min_by_key(|plan| {
                (
                    !plan_has_compute_op(func, plan),
                    !plan_has_typed_op_guard(&plan.region) && !plan.region.guards.is_empty(),
                    plan.region.guards.len(),
                    std::cmp::Reverse(plan.region.start_pc),
                )
            })
    {
        return Ok(plan);
    }
    // Elsewhere the epilogue always completes, so it outranks a boundary region:
    // that only helps a function with no epilogue at all, and the first call of a
    // body that has one may never run.
    if let Some(plan) = undefined_fallback {
        return Ok(plan);
    }
    if let Some(plan) =
        (0..func.ops.len()).find_map(|start| call_region(function, func, start, false))
    {
        return Ok(plan);
    }
    // Head-of-body `EnterEnv`/`Declare`: the scope or binding lives on the frame,
    // so a boundary region may stand on it. Last resort below every region that
    // compiles real work, because standing in front of one shadows it (the peak
    // tier loses cases otherwise).
    if let Some(plan) =
        call_region(function, func, 0, true).filter(|plan| !plan.region.writes_result())
    {
        return Ok(plan);
    }
    Err(first.unwrap_or(UnsupportedReason::NoRegion))
}

/// Collects additional non-overlapping Tier 2 regions across `func` outside
/// `occupied` `[start_pc, return_pc)` intervals.
pub(crate) fn plan_additional_for(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    occupied: &[(u32, u32)],
) -> Vec<RegionPlan> {
    let mut spans = occupied.to_vec();
    let mut plans = Vec::new();
    let reads = ReadCounts::new();
    let overlaps =
        |spans: &[(u32, u32)], s: u32, e: u32| spans.iter().any(|&(os, oe)| s < oe && e > os);
    for start in 0..func.ops.len() {
        let candidate = suffix(function, func, constants, start, Goal::AnyResume)
            .or_else(|_| prefix(function, func, constants, start, &reads));
        if let Ok(plan) = candidate {
            let s = plan.region.start_pc;
            let e = plan.region.return_pc;
            if !overlaps(&spans, s, e) {
                spans.push((s, e));
                plans.push(plan);
            }
        }
    }
    if let Some(live) = value_live_in(func, Goal::AnyResume) {
        let mut candidates: Vec<RegionPlan> = (0..func.ops.len())
            .filter_map(|start| value_region(function, func, constants, start, &live).ok())
            .collect();
        candidates.sort_by_key(|plan| {
            (
                !plan_has_compute_op(func, plan),
                !plan_has_typed_op_guard(&plan.region) && !plan.region.guards.is_empty(),
                plan.region.guards.len(),
                std::cmp::Reverse(plan.region.start_pc),
            )
        });
        for plan in candidates {
            let s = plan.region.start_pc;
            let e = plan.region.return_pc;
            if !overlaps(&spans, s, e) {
                spans.push((s, e));
                plans.push(plan);
            }
        }
    }
    plans
}

/// How much a refusal says about the region the function almost had.
///
/// A prefix opcode that no region can contain is the least informative answer;
/// an arithmetic refusal from the longest candidate is the most.
fn specificity(reason: &UnsupportedReason) -> u8 {
    match reason {
        UnsupportedReason::IntegerRange { .. } | UnsupportedReason::InexactRemainder { .. } => 3,
        UnsupportedReason::DeferredStore { .. }
        | UnsupportedReason::GuardAfterComputation { .. }
        | UnsupportedReason::Lowering { .. } => 2,
        UnsupportedReason::ControlFlow { .. } | UnsupportedReason::Opcode { .. } => 1,
        _ => 0,
    }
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
        Op::Nop | Op::Declare { .. } => {}
        Op::LoadConst { dst, .. }
        | Op::LoadBool { dst, .. }
        | Op::LoadArg { dst, .. }
        | Op::LoadUndef { dst } => {
            effect.write = Some(dst);
        }
        Op::Move { dst, src } | Op::Un { dst, src, .. } => {
            effect.value.push(src);
            effect.write = Some(dst);
        }
        // Spec: ECMA-262 §9.1.2.1 (`GetIdentifierReference`) completing to
        // §6.2.5.5 (`GetValue`). A name read may throw (TDZ, unresolvable)
        // or run a global getter, so it is effectful: never eliminated even
        // when its destination is dead. The planner's binding guard bails
        // out before any observable lookup, and Tier 0 then performs the
        // real read exactly once at the resume `pc`.
        Op::GetName { dst, .. } => {
            effect.write = Some(dst);
            effect.effectful = true;
        }
        // (The `Declare` pattern above shares the `Nop` arm: a declaration
        // creates a binding the leaf must never create early, and
        // `suffix_linear`'s pre-scan admits it only as the credited half of
        // the deferred pair, so liveness drops it here.)
        // Initialization writes the binding and reads its source register.
        // Like `SetProp`, it is effectful, so liveness always keeps it; the
        // pair pre-scan and the deferred-store gates in `suffix_linear`
        // decide whether this instance may be deferred to the commit.
        Op::InitName { src, .. } => {
            effect.value.push(src);
            effect.effectful = true;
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

/// Longest branch-aware candidate region: the first `Return` at or after
/// `start`, extended until every forward jump inside the range lands inside it.
///
/// A backward jump is a loop, which this tier does not compile.
fn extent(func: &ByteFunc, start: usize) -> Result<usize, UnsupportedReason> {
    let mut end = first_return(func, start)?;
    // Every expansion moves `end` to a strictly later `Return`, so this loop
    // is bounded by the opcode count.
    loop {
        let mut expand = None;
        for pc in start..=end {
            let target = match func.ops.get(pc) {
                Some(Op::Jump { pc: target } | Op::JumpIf { pc: target, .. }) => *target,
                _ => continue,
            };
            let Ok(target) = usize::try_from(target) else {
                return Err(UnsupportedReason::ControlFlow { pc: pc_of(pc) });
            };
            if target <= pc {
                return Err(UnsupportedReason::ControlFlow { pc: pc_of(pc) });
            }
            if target > end {
                expand = Some(target);
                break;
            }
        }
        let Some(target) = expand else {
            return Ok(end);
        };
        end = first_return(func, target)?;
    }
}

fn first_return(func: &ByteFunc, start: usize) -> Result<usize, UnsupportedReason> {
    func.ops
        .get(start..)
        .and_then(|tail| {
            tail.iter()
                .position(|op| matches!(op, Op::Return { .. }))
                .map(|offset| start + offset)
        })
        .ok_or(UnsupportedReason::NoRegion)
}

/// Whether `start` can never be entered: no control-flow path from the
/// entry reaches it.
///
/// Every function body ends in a `LoadUndef; Return` epilogue after its
/// explicit returns, reachable in the opcode list only through dead jumps
/// planted after those returns. Since `LoadUndef` is plannable, the search
/// must not publish that unreachable tail as a region: it would read as a
/// computed return where the function's real returns are discarded or
/// refused, crediting a leaf that can never be entered and hiding the
/// value regions the planner would otherwise find. Reachability is a
/// plain CFG sweep from pc 0 (fallthrough, unconditional and conditional
/// jumps, and `Try` handler entries), stopping as soon as `start` is hit.
fn dead_start(func: &ByteFunc, start: usize) -> bool {
    if start == 0 {
        return false;
    }
    if start >= func.ops.len() {
        return true;
    }
    let mut seen = vec![false; func.ops.len()];
    let mut stack = vec![0_usize];
    while let Some(pc) = stack.pop() {
        if pc == start {
            return false;
        }
        if seen.get(pc).copied() != Some(false) {
            continue;
        }
        if let Some(slot) = seen.get_mut(pc) {
            *slot = true;
        }
        let Some(op) = func.ops.get(pc) else {
            continue;
        };
        let target = |target: u32, stack: &mut Vec<usize>| {
            if let Ok(target) = usize::try_from(target)
                && target < func.ops.len()
            {
                stack.push(target);
            }
        };
        match op {
            Op::Jump { pc: dest } => target(*dest, &mut stack),
            Op::JumpIf { pc: dest, .. } => {
                target(*dest, &mut stack);
                stack.push(pc + 1);
            }
            Op::Try {
                catch_pc,
                finally_pc,
                ..
            } => {
                target(*catch_pc, &mut stack);
                target(*finally_pc, &mut stack);
                stack.push(pc + 1);
            }
            Op::Return { .. } | Op::Throw { .. } => {}
            _ => stack.push(pc + 1),
        }
    }
    true
}

/// Plans the region candidate starting at `start`.
///
/// A straight-line range keeps the original lowering exactly. A range with a
/// forward conditional branch is if-converted by [`suffix_branch`].
fn suffix(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
    goal: Goal,
) -> Result<RegionPlan, UnsupportedReason> {
    if dead_start(func, start) {
        return Err(UnsupportedReason::NoRegion);
    }
    let end = extent(func, start)?;
    let branching = func.ops.get(start..=end).is_some_and(|ops| {
        ops.iter()
            .any(|op| matches!(op, Op::Jump { .. } | Op::JumpIf { .. }))
    });
    if branching {
        return suffix_branch(function, func, constants, start, end, goal);
    }
    // A longer suffix containing only operand loads would guard every
    // live-in as int32. For e.g. `call() === false` that guard misses the
    // very type being tested. Let Tier 0 finish the loads and compare the
    // actual tagged operands at the operator. Keep arithmetic regions
    // intact. A guarded property read is an operand load for this rule:
    // an int32-equality leaf over a `GetName`/`GetProp` comparison would
    // shadow the typed strict-equality template at the operator, which
    // completes for operands of any type.
    let is_load_only = |ops: &[Op]| {
        ops.iter().all(|op| {
            matches!(
                op,
                Op::Move { .. }
                    | Op::LoadArg { .. }
                    | Op::GetName { .. }
                    | Op::GetProp { .. }
                    | Op::LoadConst { .. }
                    | Op::LoadBool { .. }
                    | Op::LoadNull { .. }
                    | Op::LoadUndef { .. }
            )
        })
    };
    if goal == Goal::FunctionReturn {
        if let Some(inst_pc) = end.checked_sub(2)
            && start <= inst_pc
            && func.ops.get(start..inst_pc).is_some_and(is_load_only)
            && let Some(plan) = negated_instanceof_return(function, func, inst_pc)
        {
            return Ok(plan);
        }
        if let Some(comparison) = end.checked_sub(1)
            && func.ops.get(start..comparison).is_some_and(is_load_only)
            && let Some(plan) = strict_return(function, func, comparison)
                .or_else(|| instanceof_return(function, func, comparison))
                .or_else(|| not_return(function, func, comparison))
        {
            return Ok(plan);
        }
    }
    match suffix_linear(function, func, constants, start) {
        Ok(plan) => Ok(plan),
        // A linear safepoint cannot describe a register computed before a
        // guard, but anchoring that guard at region entry replays the region
        // exactly. The branch planner's anchored guards do that, so a straight
        // line still compiles when its live-in is first read after arithmetic.
        Err(UnsupportedReason::GuardAfterComputation { .. }) => {
            suffix_branch(function, func, constants, start, end, goal)
        }
        Err(reason) => Err(reason),
    }
}

/// Classifies why the shared lowering refused `op` at `pc`.
fn lowering_refusal(pc: u32, op: &Op) -> UnsupportedReason {
    match op {
        Op::Bin { op: opcode, .. } if integer_binary(*opcode) => {
            UnsupportedReason::IntegerRange { pc }
        }
        _ => UnsupportedReason::Lowering { pc },
    }
}

// One linear pass: liveness, guard placement, safepoint capture, and lowering.
#[allow(clippy::too_many_lines)]
fn suffix_linear(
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
    let bound = func.ops.len();
    // Spec: ECMA-262 §9.1.2.1 (`GetIdentifierReference`), §9.1.1.1
    // (declarative environment records, `GetBindingValue` §9.1.1.1.6),
    // §6.2.5.5 (`GetValue`). A `GetName` guard proves the binding's current
    // int32 once, at its own `pc`; that proof is sound only while no op in
    // the region can write a binding, so the whole straight-line slice is
    // scanned before liveness or guard placement. The scan also validates
    // every `GetName` destination and name index up front: untrusted
    // bytecode must meet typed refusals here, never a bounds panic in
    // `keep` or the guard loop below.
    //
    // One pattern is exempt from the binding-write refusal: a single
    // `let`/`const` declaration pair — exactly one `Declare` of kind
    // `DECL_LET`/`DECL_CONST` naming the same binding as exactly one
    // `InitName`, the declaration before the initialization, and no other
    // declaration in the slice (ECMA-262 §14.2.3). The region defers both
    // ops: a `DeclareBinding` guard anchored at the region entry proves
    // the binding can still be created, the leaf computes the initialized
    // value, and the runtime commits `declare` + `init_name` once after
    // the leaf. Any other `Declare` kind, an unpaired or second
    // `InitName`, a declaration for any other name, and every
    // `SetName`/`SetNameRef`/`SetVarName` stay refused, as do
    // `EnterEnv`/`LeaveEnv`/`Unwind`, which would move the environment
    // the guard and the commit derive. A `GetName` of the declared name
    // is refused too: before the initialization it would read the
    // temporal dead zone, and after it a binding the leaf has not yet
    // committed, so neither read's provenance is the register snapshot
    // the commit writes. `GetName` of any other name keeps the landed
    // rule above.
    let opcode_name = |op: &Op| -> String {
        format!("{op:?}")
            .chars()
            .take_while(|ch| *ch != ' ')
            .collect()
    };
    let name_text = |name: u32| -> Option<String> {
        match constants.get(usize::try_from(name).unwrap_or(usize::MAX)) {
            Some(Constant::String(text)) => Some(text.clone()),
            _ => None,
        }
    };
    // The slice's lexical declarations (`DECL_LET`/`DECL_CONST` only):
    // (text, kind, offset). The slice's initializations: (name index,
    // text, offset). The slice's name reads: (text, offset).
    let mut declared: Vec<(String, u8, usize)> = Vec::new();
    let mut initialized: Vec<(u32, String, usize)> = Vec::new();
    let mut name_reads_scan: Vec<(String, usize)> = Vec::new();
    for (offset, op) in ops.iter().enumerate() {
        let pc = pc_of(start + offset);
        match op {
            Op::Declare { name, kind } => {
                if !matches!(*kind, DECL_LET | DECL_CONST) {
                    return Err(UnsupportedReason::Opcode {
                        pc,
                        op: opcode_name(op),
                    });
                }
                let Some(text) = name_text(*name) else {
                    return Err(UnsupportedReason::Opcode {
                        pc,
                        op: opcode_name(op),
                    });
                };
                declared.push((text, *kind, offset));
            }
            Op::InitName { name, .. } => {
                let Some(text) = name_text(*name) else {
                    return Err(UnsupportedReason::Opcode {
                        pc,
                        op: opcode_name(op),
                    });
                };
                initialized.push((*name, text, offset));
            }
            // Binding writes other than the admitted pair, and the ops
            // that move the environment the guard/commit derive, stay
            // refused anywhere in the slice.
            Op::SetName { .. }
            | Op::SetNameRef { .. }
            | Op::SetVarName { .. }
            | Op::EnterEnv
            | Op::LeaveEnv
            | Op::Unwind { .. } => {
                return Err(UnsupportedReason::Opcode {
                    pc,
                    op: opcode_name(op),
                });
            }
            Op::GetName { dst, name } => {
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                let Some(text) = name_text(*name) else {
                    return Err(UnsupportedReason::Opcode {
                        pc,
                        op: opcode_name(op),
                    });
                };
                name_reads_scan.push((text, offset));
            }
            _ => {}
        }
    }
    if let Some((_, _, second)) = initialized.get(1) {
        return Err(UnsupportedReason::Opcode {
            pc: pc_of(start + *second),
            op: "InitName".to_owned(),
        });
    }
    if let Some((_, _, second)) = declared.get(1) {
        return Err(UnsupportedReason::Opcode {
            pc: pc_of(start + *second),
            op: "Declare".to_owned(),
        });
    }
    // The admitted pair, when the slice holds exactly one declaration and
    // one initialization of the same name, declaration first: (name
    // index, kind). Anything else with a declaration or an initialization
    // in the slice is typed-refused at the offending op.
    let mut pair: Option<(u32, u8)> = None;
    match (declared.first(), initialized.first()) {
        (Some((declared_text, kind, declared_offset)), Some((name, init_text, init_offset))) => {
            if declared_text != init_text || declared_offset >= init_offset {
                return Err(UnsupportedReason::Opcode {
                    pc: pc_of(start + *init_offset),
                    op: "InitName".to_owned(),
                });
            }
            pair = Some((*name, *kind));
        }
        (Some((_, _, declared_offset)), None) => {
            return Err(UnsupportedReason::Opcode {
                pc: pc_of(start + *declared_offset),
                op: "Declare".to_owned(),
            });
        }
        (None, Some((_, _, init_offset))) => {
            return Err(UnsupportedReason::Opcode {
                pc: pc_of(start + *init_offset),
                op: "InitName".to_owned(),
            });
        }
        (None, None) => {}
    }
    if let Some((_, init_text, _)) = initialized.first() {
        for (read_text, read_offset) in &name_reads_scan {
            if read_text == init_text {
                return Err(UnsupportedReason::Opcode {
                    pc: pc_of(start + *read_offset),
                    op: "GetName".to_owned(),
                });
            }
        }
    }
    let kept = keep(ops, start, func.ops.len())?;
    let mut defined = vec![false; bound];
    let mut strings: Vec<Option<String>> = vec![None; bound];
    let mut string_pc: Vec<Option<usize>> = vec![None; bound];
    let mut value_arg: Vec<Option<u32>> = vec![None; bound];
    let mut provenance: Vec<Option<SnapshotValue>> = vec![None; bound];
    let mut property_reads: Vec<(usize, u32)> = Vec::new();
    let mut argument_reads: Vec<(usize, u32)> = Vec::new();
    let mut name_reads: Vec<(usize, u32, u32)> = Vec::new();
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
            Op::LoadBool { dst, value } => {
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                provenance[slot] = Some(SnapshotValue::Boolean(*value));
                mark_defined(&mut defined, *dst);
            }
            // Spec: ECMA-262 §7.2.15/§7.2.14. A `LoadUndef` defines its
            // destination as the language value `undefined`. Provenance is
            // recorded so a later guard's safepoint rebuilds that register
            // as `undefined` on bailout (`SnapshotValue::Undefined`);
            // consumption is restricted in the shared lowering (equality
            // folds and `Move`/return provenance only).
            Op::LoadUndef { dst } => {
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                provenance[slot] = Some(SnapshotValue::Undefined);
                mark_defined(&mut defined, *dst);
            }
            Op::LoadConst { dst, idx } => {
                let Some(constant) = constants.get(usize::try_from(*idx).unwrap_or(usize::MAX))
                else {
                    return Err(UnsupportedReason::NonNumericConstant { pc });
                };
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                match constant {
                    Constant::Number(value) => {
                        let key_text = canonical_number_key(*value);
                        string_pc[slot] = key_text.as_ref().map(|_| index);
                        strings[slot] = key_text;
                        provenance[slot] = Some(SnapshotValue::Number(*value));
                    }
                    Constant::String(text) => {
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
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                provenance[slot] = Some(SnapshotValue::Guard(arg));
                mark_defined(&mut defined, *dst);
            }
            // Spec: ECMA-262 §9.1.2.1 (`GetIdentifierReference`): resolve
            // the name, then §9.1.1.1.6 (`GetBindingValue`) for a
            // declarative binding or the global-object fallback, read
            // through §6.2.5.5 (`GetValue`). The shape mirrors `LoadArg`:
            // an `Int32` guard on the binding at this `pc`, safepoint slots
            // from the provenance written so far, and the destination
            // provenanced to the guard result. The runtime guard proves
            // only a plain initialized int32 binding without running
            // script (object environments, TDZ, import bindings, and
            // accessor globals are typed bailouts), so Tier 0 performs the
            // real lookup once on bailout. Admitted only before any
            // computed op: after one, a live register's provenance is
            // `None` and the safepoint could not rebuild it.
            Op::GetName { dst, name } => {
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                if computed {
                    return Err(UnsupportedReason::GuardAfterComputation { pc });
                }
                let arg = next_arg;
                next_arg = next_arg
                    .checked_add(1)
                    .ok_or(UnsupportedReason::TooManyArguments)?;
                guards.push(GuardSite {
                    pc,
                    guard: Guard::Int32 {
                        source: ValueSource::Name(*name),
                        arg,
                    },
                    slots: snapshot_of(&provenance),
                });
                name_reads.push((index, *dst, arg));
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                provenance[slot] = Some(SnapshotValue::Guard(arg));
                mark_defined(&mut defined, *dst);
            }
            Op::Move { dst, src } => {
                let slot = usize::try_from(*src).unwrap_or(usize::MAX);
                let dst_slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                let source = provenance
                    .get(slot)
                    .and_then(Clone::clone)
                    .or_else(|| value_arg[slot].map(SnapshotValue::Guard))
                    .unwrap_or(SnapshotValue::Undefined);
                strings[dst_slot] = strings.get(slot).and_then(Clone::clone);
                string_pc[dst_slot] = string_pc.get(slot).copied().flatten();
                provenance[dst_slot] = Some(source);
                mark_defined(&mut defined, *dst);
            }
            Op::Un { dst, .. } | Op::Bin { dst, .. } => {
                computed = true;
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                provenance[slot] = None;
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
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                provenance[slot] = None;
                mark_defined(&mut defined, *dst);
            }
            Op::GetProp { dst, .. } => {
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
            }
            // The deferred declaration half of the admitted pair (see the
            // pre-scan): `Declare` is dropped by liveness, so this arm is
            // the typed backstop if that ever changes. The initialization
            // defers exactly like a `SetProp` ending the region: its guard
            // is anchored at the region entry with no safepoint slots, its
            // source register earns the ordinary value-operand guard above,
            // and the deferred-store gates after the loop require this op
            // to be the last kept op with its source as the returned
            // register. The runtime commits `declare` + `init_name` from
            // the leaf result after every guard passed.
            Op::InitName { name, src } => {
                if store.is_some() {
                    return Err(UnsupportedReason::DeferredStore { pc });
                }
                let Some((_, kind)) = pair else {
                    return Err(UnsupportedReason::Opcode {
                        pc,
                        op: "InitName".to_owned(),
                    });
                };
                let guard =
                    u32::try_from(guards.len()).map_err(|_| UnsupportedReason::TooManyArguments)?;
                guards.push(GuardSite {
                    pc: pc_of(start),
                    guard: Guard::DeclareBinding { name: *name, kind },
                    slots: Vec::new(),
                });
                store = Some(DeferredStore {
                    pc,
                    offset,
                    guard,
                    source: *src,
                });
            }
            // `Declare` is dropped by liveness (see `effect`): the pair
            // pre-scan admits it only as the credited half of the deferred
            // declaration, so reaching it kept would be a planner bug this
            // arm refuses to lower silently either way.
            Op::Declare { .. } | Op::SetProp { .. } | Op::Nop | Op::Return { .. } => {}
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

    // A real deferred store is itself an operation. Otherwise the value
    // returned by the machine code must come from an operation in this run.
    let Some(Op::Return { src }) = ops.last() else {
        return Err(UnsupportedReason::NoRegion);
    };
    if store.is_none() && !computed_output(ops, *src) {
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
    if pair.is_some() {
        // The deferred binding is created only at commit, after the leaf:
        // a bailout resuming at any later guard `pc` would skip the
        // `Declare` and lose the binding, replaying `InitName` against a
        // name that was never declared. Anchor every guard of a pair
        // region at the region entry with an empty safepoint, so any
        // failure replays the whole region in Tier 0 (the deferred-store
        // contract), where `Declare`/`InitName` execute normally and
        // exactly once.
        for site in &mut guards {
            site.pc = pc_of(start);
            site.slots.clear();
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
        if matches!(op, Op::SetProp { .. } | Op::InitName { .. }) {
            // The runtime commits the store from the leaf's result; the leaf
            // itself computes only the value, exactly like the `Return` that
            // follows it. A paired `InitName` commits the same way: the
            // leaf computes the initialized value and the runtime declares
            // and initializes the binding from that result.
            continue;
        }
        // `GetName` is written directly from its guard argument, exactly as
        // `lower_value_region` does: the shared lowering does not model
        // name reads, and `Shape` needs no name-read signature to carry a
        // proven int32 into the same cell a `LoadArg` would.
        if let Some((_, dst, arg)) = name_reads.iter().find(|(read, _, _)| *read == index) {
            let Ok(arg) = u8::try_from(*arg) else {
                return Err(UnsupportedReason::TooManyArguments);
            };
            if !shape.write(*dst, Sym::Arg(arg)) {
                return Err(UnsupportedReason::Lowering { pc });
            }
            continue;
        }
        if !shape.record_region(index, op, constants) {
            return Err(lowering_refusal(pc, op));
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

/// Trace the actual result through straight-line copies, including the
/// script completion slot. Only the last definition of each register can
/// contribute. A dead operation before a bare name, argument, or literal
/// does not authorize a leaf that merely returns that unrelated load.
/// `LoadUndef` is the exception: the leaf publishes it as
/// [`ae_js_vm::jit::LeafResult::Undefined`], so a load (possibly through
/// `Move`s) that reaches `Return` is a computed result.
fn computed_output(ops: &[Op], register: u32) -> bool {
    let mut needed = Some(register);
    for op in ops.iter().rev() {
        match *op {
            Op::Move { dst, src } if needed == Some(dst) => needed = Some(src),
            Op::LoadCompletion { dst } if needed == Some(dst) => needed = None,
            Op::SetCompletion { src } if needed.is_none() => needed = Some(src),
            Op::Bin { dst, .. }
            | Op::Un { dst, .. }
            | Op::GetProp { dst, .. }
            | Op::LoadUndef { dst }
                if needed == Some(dst) =>
            {
                return true;
            }
            Op::LoadConst { dst, .. }
            | Op::LoadBool { dst, .. }
            | Op::LoadArg { dst, .. }
            | Op::GetName { dst, .. }
                if needed == Some(dst) =>
            {
                return false;
            }
            _ => {}
        }
    }
    false
}

/// Plans a straight-line prefix ending at an `ArgMark`.
///
/// The leaf computes the last register the prefix writes and the interpreter
/// resumes at the mark, so the call's argument load and call itself stay in
/// Tier 0. Only numeric arithmetic whose live-ins can be guarded at the region
/// entry is planned: properties, stores, control flow, and calls are refused.
#[allow(clippy::too_many_lines)]
fn prefix(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
    reads: &ReadCounts,
) -> Result<RegionPlan, UnsupportedReason> {
    if dead_start(func, start) {
        return Err(UnsupportedReason::NoRegion);
    }
    let tail = func.ops.get(start..).ok_or(UnsupportedReason::NoRegion)?;
    // The prefix ends where the interpreter must take over: an argument list
    // (`ArgMark`) or a binding write that consumes the computed register. The
    // interpreter performs the write/call, so the region never needs a
    // binding-write completion contract.
    let Some(boundary_offset) = tail.iter().position(|op| {
        matches!(
            op,
            Op::ArgMark | Op::SetNameRef { .. } | Op::SetName { .. } | Op::InitName { .. }
        )
    }) else {
        return Err(UnsupportedReason::NoRegion);
    };
    if tail[..boundary_offset].iter().any(|op| {
        matches!(
            op,
            Op::Return { .. } | Op::Call { .. } | Op::CallName { .. }
        )
    }) {
        return Err(UnsupportedReason::NoRegion);
    }
    let end = start + boundary_offset;
    let ops = func
        .ops
        .get(start..end)
        .ok_or(UnsupportedReason::NoRegion)?;
    if !ops
        .iter()
        .any(|op| matches!(op, Op::Bin { .. } | Op::Un { .. }))
    {
        return Err(UnsupportedReason::NoRegion);
    }
    let bound = func.ops.len();
    let mut guards = Vec::new();
    let mut cells = vec![None; bound];
    let mut defined = vec![false; bound];
    let mut next_arg = 0_u32;
    for (offset, op) in ops.iter().enumerate() {
        let pc = pc_of(start + offset);
        for register in prefix_reads(op) {
            let slot = usize::try_from(register).unwrap_or(usize::MAX);
            if !in_bounds(register, bound) {
                return Err(UnsupportedReason::RegisterOutOfRange { pc, register });
            }
            if defined[slot] {
                continue;
            }
            let arg = u8::try_from(next_arg).map_err(|_| UnsupportedReason::TooManyArguments)?;
            next_arg = next_arg
                .checked_add(1)
                .ok_or(UnsupportedReason::TooManyArguments)?;
            cells[slot] = Some(Sym::Arg(arg));
            guards.push(GuardSite {
                pc: pc_of(start),
                guard: Guard::Int32 {
                    source: ValueSource::Register(register),
                    arg: u32::from(arg),
                },
                slots: Vec::new(),
            });
        }
        // `LoadArg` is a guard source, not a register read.
        if let Op::LoadArg { dst, index } = op {
            let arg = u8::try_from(next_arg).map_err(|_| UnsupportedReason::TooManyArguments)?;
            next_arg = next_arg
                .checked_add(1)
                .ok_or(UnsupportedReason::TooManyArguments)?;
            guards.push(GuardSite {
                pc,
                guard: Guard::Int32 {
                    source: ValueSource::Argument(*index),
                    arg: u32::from(arg),
                },
                slots: Vec::new(),
            });
            cells[usize::try_from(*dst).unwrap_or(usize::MAX)] = Some(Sym::Arg(arg));
            defined[usize::try_from(*dst).unwrap_or(usize::MAX)] = true;
            continue;
        }
        if let Some(dst) = prefix_write(op) {
            defined[usize::try_from(dst).unwrap_or(usize::MAX)] = true;
        }
    }
    if !guards.is_empty() && prefix_shadows_typed_operator(ops) {
        return Err(UnsupportedReason::NoRegion);
    }
    let mut shape = Shape::region(bound, cells, Vec::new(), Vec::new());
    let mut last = None;
    for (offset, op) in ops.iter().enumerate() {
        let pc = pc_of(start + offset);
        if matches!(op, Op::LoadConst { .. } | Op::LoadArg { .. }) {
            // `LoadArg` was seeded above; a numeric load is recorded normally.
            if matches!(op, Op::LoadArg { .. }) {
                continue;
            }
        }
        if !shape.record_region(start + offset, op, constants) {
            return Err(lowering_refusal(pc, op));
        }
        if let Some(dst) = prefix_write(op) {
            last = Some(dst);
        }
    }
    let Some(register) = last else {
        return Err(UnsupportedReason::NoRegion);
    };
    if !computed_output(ops, register)
        || !only_live_write(func, constants, start, end, register, reads)
    {
        return Err(UnsupportedReason::NoRegion);
    }
    // A binding write must consume exactly the value this prefix computed;
    // otherwise resuming there would store a register the region did not write.
    if let Some(op) = func.ops.get(end) {
        let source = match op {
            Op::SetNameRef { src, .. } | Op::SetName { src, .. } | Op::InitName { src, .. } => {
                Some(*src)
            }
            Op::ArgMark => None,
            _ => return Err(UnsupportedReason::NoRegion),
        };
        if source.is_some_and(|src| src != register) {
            return Err(UnsupportedReason::NoRegion);
        }
    }
    let Some(symbol) = shape.read(register) else {
        return Err(UnsupportedReason::Lowering {
            pc: pc_of(end.saturating_sub(1)),
        });
    };
    let Some(leaf) = shape.build(symbol) else {
        return Err(UnsupportedReason::Lowering {
            pc: pc_of(end.saturating_sub(1)),
        });
    };
    let result = shape.result_kind(symbol);
    Ok(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(start),
            return_pc: pc_of(end),
            return_register: register,
            result,
            args: u32::from(leaf.func.arg_count()),
            guards,
            stores: Vec::new(),
        },
        leaf,
    })
}

/// How many ops of one function read each register, counted on first use.
type ReadCounts = OnceCell<HashMap<u32, usize>>;

fn count_reads<'a>(
    ops: impl IntoIterator<Item = &'a Op>,
    constants: &[Constant],
) -> HashMap<u32, usize> {
    let mut counts = HashMap::new();
    for register in ops
        .into_iter()
        .flat_map(|op| footprint(op, constants).reads)
    {
        *counts.entry(register).or_insert(0) += 1;
    }
    counts
}

/// Whether `register` is the only register written in `[start, resume)` that
/// an op outside the run reads. The leaf hands back that one register, so
/// anything else the interpreter still needs would be lost.
fn only_live_write(
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
    resume: usize,
    register: u32,
    reads: &ReadCounts,
) -> bool {
    let Some(ops) = func.ops.get(start..resume) else {
        return false;
    };
    let others: Vec<u32> = ops
        .iter()
        .flat_map(|op| footprint(op, constants).writes)
        .filter(|write| *write != register)
        .collect();
    if others.is_empty() {
        return true;
    }
    let all = reads.get_or_init(|| count_reads(&func.ops, constants));
    let inside = count_reads(ops, constants);
    others
        .iter()
        .all(|write| all.get(write) == inside.get(write))
}

fn prefix_shadows_typed_operator(ops: &[Op]) -> bool {
    matches!(
        ops.last(),
        Some(
            Op::Bin {
                op: ae_js_bytecode::BIN_SEQ
                    | ae_js_bytecode::BIN_SNE
                    | ae_js_bytecode::BIN_INSTANCEOF,
                ..
            } | Op::Un {
                op: ae_js_bytecode::UN_NOT,
                ..
            }
        )
    )
}

fn prefix_reads(op: &Op) -> Vec<u32> {
    match op {
        Op::Un { src, .. } | Op::Move { src, .. } => vec![*src],
        Op::Bin { left, right, .. } => vec![*left, *right],
        _ => Vec::new(),
    }
}

fn prefix_write(op: &Op) -> Option<u32> {
    match op {
        Op::Un { dst, .. }
        | Op::Bin { dst, .. }
        | Op::Move { dst, .. }
        | Op::LoadBool { dst, .. }
        | Op::LoadUndef { dst }
        | Op::LoadConst { dst, .. } => Some(*dst),
        _ => None,
    }
}

/// Register footprint of one op for value-region liveness.
///
/// `reads` must name every register the op may observe: a missed read is a
/// soundness hole (a skipped write Tier 0 would re-read as stale). `writes`
/// may under-approximate: an unlisted write only keeps a register live, which
/// refuses more candidates, never fewer. `include` is whether a value region
/// may skip the op: pure value computations and guarded reads only.
struct Footprint {
    reads: Vec<u32>,
    writes: Vec<u32>,
    include: bool,
}

/// Classifies `op` for value-region planning. Total: every opcode has a
/// footprint, so liveness never misses a register a skipped write could
/// poison. `DynamicImport::options` may be the `u32::MAX` absent sentinel,
/// which is not a register and is filtered by the caller.
#[allow(clippy::too_many_lines)]
fn footprint(op: &Op, constants: &[Constant]) -> Footprint {
    let mut footprint = Footprint {
        reads: Vec::new(),
        writes: Vec::new(),
        include: false,
    };
    match *op {
        Op::Nop => footprint.include = true,
        Op::LoadConst { dst, idx } => {
            footprint.writes.push(dst);
            footprint.include = matches!(
                constants.get(usize::try_from(idx).unwrap_or(usize::MAX)),
                Some(Constant::Number(_) | Constant::String(_))
            );
        }
        Op::LoadArg { dst, .. }
        | Op::LoadUndef { dst }
        | Op::LoadNull { dst }
        | Op::LoadBool { dst, .. }
        | Op::LoadThis { dst }
        | Op::LoadNewTarget { dst }
        | Op::LoadImportMeta { dst }
        | Op::ArgsRest { dst, .. }
        | Op::MakeArguments { dst }
        | Op::LoadException { dst }
        | Op::LoadCompletion { dst }
        | Op::FreshPrivate { dst }
        | Op::ResolveNameRef { dst, .. }
        | Op::TemplateObject { dst, .. }
        | Op::Object { dst }
        | Op::Array { dst }
        | Op::CallName { dst, .. }
        | Op::Closure { dst, .. }
        | Op::SuperCall { dst }
        | Op::RegExp { dst, .. }
        | Op::Callee { dst }
        | Op::TypeofName { dst, .. }
        | Op::DeleteName { dst, .. }
        | Op::GetName { dst, .. } => {
            footprint.writes.push(dst);
            footprint.include = matches!(
                op,
                Op::LoadArg { .. }
                    | Op::GetName { .. }
                    | Op::LoadBool { .. }
                    | Op::LoadUndef { .. }
            );
        }
        Op::SetCompletion { src }
        | Op::SetName { src, .. }
        | Op::SetVarName { src, .. }
        | Op::InitName { src, .. }
        | Op::CheckStaticKey { key: src }
        | Op::RequireCoercible { src }
        | Op::Arg { src }
        | Op::SpreadArg { src }
        | Op::SpreadDirect { src }
        | Op::JumpIf { src, .. }
        | Op::Return { src }
        | Op::Throw { src } => {
            footprint.reads.push(src);
        }
        Op::Move { dst, src } | Op::Un { dst, src, .. } => {
            footprint.reads.push(src);
            footprint.writes.push(dst);
            footprint.include = true;
        }
        Op::Bin {
            dst, left, right, ..
        } => {
            footprint.reads.push(left);
            footprint.reads.push(right);
            footprint.writes.push(dst);
            footprint.include = true;
        }
        Op::GetNameRef { dst, ref_obj, .. } => {
            footprint.reads.push(ref_obj);
            footprint.writes.push(dst);
        }
        Op::SetNameRef { ref_obj, src, .. } => {
            footprint.reads.push(ref_obj);
            footprint.reads.push(src);
        }
        Op::GetPropMemo { dst, obj, key, ck } => {
            footprint.reads.push(obj);
            footprint.reads.push(key);
            footprint.writes.push(dst);
            footprint.writes.push(ck);
        }
        Op::ToPropKey { dst, src }
        | Op::UsingAcquire { dst, src }
        | Op::UsingAcquireAsync { dst, src }
        | Op::GetAsyncIterator { dst, src }
        | Op::Await { dst, src }
        | Op::Yield { dst, src, .. } => {
            footprint.reads.push(src);
            footprint.writes.push(dst);
        }
        Op::GetProp { dst, obj, key } => {
            // The key register is not a value read: the region carries the
            // key as compile-time text (like the suffix planner). The base is
            // the value the guard proves, and the key register must survive the
            // run: when the resume `pc` *is* this read, the interpreter loads
            // the key from the frame, and the live-out rule has to see it.
            footprint.reads.push(obj);
            footprint.reads.push(key);
            footprint.writes.push(dst);
            footprint.include = true;
        }
        Op::SetProp { obj, key, src }
        | Op::DefGetter { obj, key, src, .. }
        | Op::DefSetter { obj, key, src, .. }
        | Op::DefMethod { obj, key, src, .. } => {
            footprint.reads.push(obj);
            footprint.reads.push(key);
            footprint.reads.push(src);
        }
        Op::SetProto { obj, proto } => {
            footprint.reads.push(obj);
            footprint.reads.push(proto);
        }
        Op::DelProp { dst, obj, key } => {
            footprint.reads.push(obj);
            footprint.reads.push(key);
            footprint.writes.push(dst);
        }
        Op::ArrayElem { arr, src } | Op::SpreadArr { arr, src } => {
            footprint.reads.push(arr);
            footprint.reads.push(src);
        }
        Op::ArrayHole { arr } | Op::EnterWith { obj: arr } => {
            footprint.reads.push(arr);
        }
        Op::SpreadObj { obj, src } => {
            footprint.reads.push(obj);
            footprint.reads.push(src);
        }
        Op::Call {
            dst,
            callee,
            this_reg,
            ..
        } => {
            footprint.reads.push(callee);
            footprint.reads.push(this_reg);
            footprint.writes.push(dst);
        }
        Op::SetHome { func, home } => {
            footprint.reads.push(func);
            footprint.reads.push(home);
        }
        Op::Dispose { method, value } => {
            footprint.reads.push(method);
            footprint.reads.push(value);
        }
        // Decorator initializers call user code and discard the results.
        // The reads stay live; the op itself is never a pure value skip.
        Op::RunInitializers { arr, this_reg } => {
            footprint.reads.push(arr);
            footprint.reads.push(this_reg);
        }
        Op::ForInNext { dst, iter, .. } => {
            footprint.reads.push(iter);
            footprint.writes.push(dst);
        }
        Op::GetIterator { dst, next, src } => {
            footprint.reads.push(next);
            footprint.reads.push(src);
            footprint.writes.push(dst);
        }
        Op::IterStep {
            dst, iter, next, ..
        } => {
            footprint.reads.push(iter);
            footprint.reads.push(next);
            footprint.writes.push(dst);
        }
        Op::IterClose { iter } => {
            footprint.reads.push(iter);
        }
        Op::ForIn { dst, obj } => {
            footprint.reads.push(obj);
            footprint.writes.push(dst);
        }
        Op::DisposeAsync {
            method,
            value,
            scratch,
        } => {
            footprint.reads.push(method);
            footprint.reads.push(value);
            footprint.writes.push(scratch);
        }
        Op::GetSuper { dst, key } => {
            footprint.reads.push(key);
            footprint.writes.push(dst);
        }
        Op::SetSuper { key, src } => {
            footprint.reads.push(key);
            footprint.reads.push(src);
        }
        Op::GetSuperMemo { dst, key, ck } => {
            footprint.reads.push(key);
            footprint.writes.push(dst);
            footprint.writes.push(ck);
        }
        Op::SetSuperMemo { key, ck, src } => {
            footprint.reads.push(key);
            footprint.reads.push(ck);
            footprint.reads.push(src);
        }
        Op::RestObj { dst, src, keys } => {
            footprint.reads.push(src);
            footprint.reads.push(keys);
            footprint.writes.push(dst);
        }
        Op::DynamicImport {
            dst, src, options, ..
        } => {
            footprint.reads.push(src);
            // `u32::MAX` means the options expression was absent: it names
            // no register and is filtered by the caller.
            footprint.reads.push(options);
            footprint.writes.push(dst);
        }
        Op::ClassHeritage { dst, super_reg } => {
            footprint.reads.push(super_reg);
            footprint.writes.push(dst);
        }
        // No register operands, or never part of a value run.
        Op::Jump { .. }
        | Op::ArgMark
        | Op::Unwind { .. }
        | Op::Try { .. }
        | Op::TryEnd
        | Op::FinallyEnd
        | Op::RaiseSuperDelete
        | Op::RaiseAssignTarget
        | Op::EnterEnv
        | Op::EnterVarEnv
        | Op::LeaveEnv
        | Op::Declare { .. }
        | Op::Debugger
        | Op::GeneratorStart => {}
    }
    footprint
}

/// At a function exit the return operand is the sole live register. Other
/// resume points require a dataflow analysis of every possible successor.
enum LiveOut {
    Return,
    AtResume(Vec<Vec<bool>>),
}

/// Live-in registers at every `pc`: a register whose value at `pc` may be
/// read later. `None` refuses value regions for the whole function: a `try`
/// family op (handlers observe registers outside linear flow), an async or
/// generator body (the frame suspends), or liveness that does not settle.
///
/// Over-approximating liveness only refuses candidates; under-approximating
/// would let Tier 0 re-read a stale skipped write, so every successor edge
/// (jumps, iterator exits, `try` is refused above) joins with a union.
#[allow(clippy::too_many_lines)]
fn value_live_in(func: &ByteFunc, goal: Goal) -> Option<LiveOut> {
    if func.is_async || func.is_generator {
        return None;
    }
    if goal == Goal::FunctionReturn {
        if func.ops.iter().any(|op| {
            matches!(
                op,
                Op::Try { .. } | Op::TryEnd | Op::FinallyEnd | Op::Unwind { .. }
            )
        }) {
            return None;
        }
        return Some(LiveOut::Return);
    }
    let len = func.ops.len();
    let mut try_spans: Vec<(usize, usize, Option<usize>, Option<usize>)> = Vec::new();
    for (pc, op) in func.ops.iter().enumerate() {
        if let Op::Try {
            catch_pc,
            finally_pc,
            end_pc,
        } = *op
        {
            let try_end = usize::try_from(end_pc).unwrap_or(len).min(len);
            let catch_target = (catch_pc != u32::MAX)
                .then(|| usize::try_from(catch_pc).ok())
                .flatten()
                .filter(|&target| target <= len);
            let finally_target = (finally_pc != u32::MAX)
                .then(|| usize::try_from(finally_pc).ok())
                .flatten()
                .filter(|&target| target <= len);
            try_spans.push((pc, try_end, catch_target, finally_target));
        }
    }
    // Size the sets by the largest register index any footprint names. Real
    // frames are dense in the opcode stream, so this stays small; an index
    // the footprints never name can never be a live-out or a guard input.
    // `DynamicImport::options` is the one footprint operand that may carry the
    // `u32::MAX` absent sentinel. Sizing the sets by it would allocate a
    // four-billion-slot row per `pc`, so the sentinel is skipped here and the
    // per-successor union below is bounded by the real frame instead.
    let mut registers = 0_usize;
    for op in &func.ops {
        let print = footprint(op, &[]);
        for register in print.reads.into_iter().chain(print.writes) {
            if register == u32::MAX {
                continue;
            }
            registers = registers.max(usize::try_from(register).unwrap_or(0).saturating_add(1));
        }
    }
    let mut live_in = vec![vec![false; registers]; len.saturating_add(1)];
    // Successors of every op: fallthrough, explicit branch targets, and
    // conservative exception/finally handler edges for enclosing `Try` spans.
    let successor = |pc: usize| -> Vec<usize> {
        let Some(op) = func.ops.get(pc) else {
            return Vec::new();
        };
        let mut successors = Vec::new();
        let fallthrough = matches!(
            op,
            Op::Return { .. } | Op::Throw { .. } | Op::Jump { .. } | Op::Unwind { .. }
        );
        if !fallthrough && pc < len {
            successors.push(pc + 1);
        }
        let mut target = |pc: u32| {
            if let Ok(target) = usize::try_from(pc)
                && target <= len
            {
                successors.push(target);
            }
        };
        match *op {
            Op::Jump { pc } | Op::JumpIf { pc, .. } => target(pc),
            Op::ForInNext { done_pc, .. } | Op::IterStep { done_pc, .. } => target(done_pc),
            Op::Unwind { pc: dest, .. } => {
                target(dest);
                for &(_, try_end, _, finally_target) in &try_spans {
                    successors.push(try_end);
                    if let Some(finally_pc) = finally_target {
                        successors.push(finally_pc);
                    }
                }
            }
            Op::TryEnd | Op::FinallyEnd => {
                for &(_, try_end, _, finally_target) in &try_spans {
                    successors.push(try_end);
                    if let Some(finally_pc) = finally_target {
                        successors.push(finally_pc);
                    }
                }
            }
            _ => {}
        }
        for &(try_start, try_end, catch_target, finally_target) in &try_spans {
            if pc >= try_start && pc <= try_end {
                successors.push(try_end);
                if let Some(catch_pc) = catch_target {
                    successors.push(catch_pc);
                }
                if let Some(finally_pc) = finally_target {
                    successors.push(finally_pc);
                }
            }
        }
        successors
    };
    // Backward dataflow to a fixpoint. Straight-line code settles in one
    // pass; loops iterate until no set changes. The cap only bounds
    // pathological functions; hitting it refuses value regions, never an
    // unsound plan.
    for _ in 0..=len {
        let mut changed = false;
        for pc in (0..len).rev() {
            let Some(op) = func.ops.get(pc) else {
                continue;
            };
            // Liveness needs only the register footprint, which never
            // depends on the constant pool; `include` is ignored here.
            let print = footprint(op, &[]);
            let mut live = vec![false; registers];
            for next in successor(pc) {
                if let Some(set) = live_in.get(next) {
                    for (slot, live) in live.iter_mut().zip(set.iter()) {
                        *slot |= *live;
                    }
                }
            }
            for write in print.writes {
                if let Some(slot) = usize::try_from(write)
                    .ok()
                    .and_then(|index| live.get_mut(index))
                {
                    *slot = false;
                }
            }
            for read in print.reads {
                if let Some(slot) = usize::try_from(read)
                    .ok()
                    .and_then(|index| live.get_mut(index))
                {
                    *slot = true;
                }
            }
            if live_in[pc] != live {
                live_in[pc] = live;
                changed = true;
            }
        }
        if !changed {
            return Some(LiveOut::AtResume(live_in));
        }
    }
    None
}

/// Plans a mid-function value region starting at `start`: a run of pure value
/// ops whose single live-out the leaf computes while Tier 0 continues at the
/// op after the run (`live` is [`value_live_in`] for the function).
///
/// Every guard is anchored at the region entry with an empty safepoint, so a
/// failure replays the whole run in Tier 0: no skipped op has run yet, and
/// the skipped ops are pure (arithmetic over guarded registers and guarded
/// declarative reads), so replaying them observes exactly the values the
/// guards proved. A `GetName` reads only a frame-local declarative binding
/// (every outer scope, `with` base, uninitialized binding, or module alias
/// bails typed, like the suffix planner's property guards); a `GetProp` is
/// the same own-int32-data-property inline cache the suffix planner proves.
///
/// The single-live-out rule is what makes resuming sound: every register the
/// run wrote that Tier 0 may later read is exactly the register the leaf
/// returns, and Tier 0 writes it before continuing. All other skipped writes
/// are dead at the resume point. In particular a run ending at an `ArgMark`
/// resumes with Tier 0 re-pushing exactly the computed register, and a run
/// ending at a binding write resumes with Tier 0 performing that write.
#[allow(clippy::too_many_lines)]
fn value_region(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
    live: &LiveOut,
) -> Result<RegionPlan, UnsupportedReason> {
    if dead_start(func, start) {
        return Err(UnsupportedReason::NoRegion);
    }
    let bound = func.ops.len();
    // Extend the pure run. The first op must be includable, and the run must
    // contain a value the leaf replaces (arithmetic, a guarded read, or a
    // guarded property read): a run of bare loads computes nothing.
    let mut end = start;
    while end < bound {
        let Some(op) = func.ops.get(end) else {
            break;
        };
        if !footprint(op, constants).include {
            break;
        }
        end += 1;
    }
    if end == start {
        return Err(UnsupportedReason::NoRegion);
    }
    let LiveOut::AtResume(live) = live else {
        // Return is outside the pure run, so only its very end can qualify.
        let Some(Op::Return { src }) = func.ops.get(end) else {
            return Err(UnsupportedReason::NoRegion);
        };
        if !written_in(func, constants, start, end, *src) {
            return Err(UnsupportedReason::NoRegion);
        }
        return lower_value_region(function, func, constants, start, end, *src);
    };
    // Longest valid resume first: every register the run wrote that is live
    // at the resume point must be exactly one register, the live-out. A
    // shorter resume is attempted when a longer one fails to lower, so an
    // inexact operation later in the run does not hide an exact prefix.
    let mut best: Option<UnsupportedReason> = None;
    for resume in (start + 1..=end).rev() {
        if resume >= bound {
            continue;
        }
        let Some(live_at) = live.get(resume) else {
            continue;
        };
        let mut live_out = None;
        let mut multiple = false;
        for (register, live) in live_at.iter().enumerate() {
            if !live {
                continue;
            }
            let register = u32::try_from(register).unwrap_or(u32::MAX);
            if !written_in(func, constants, start, resume, register) {
                continue;
            }
            if live_out.is_some() {
                multiple = true;
                break;
            }
            live_out = Some(register);
        }
        // Zero live-outs computes nothing observable; several need a leaf
        // result each, which the single-value ABI cannot carry. A shorter
        // resume may still be valid, so keep scanning.
        if multiple {
            continue;
        }
        let Some(return_register) = live_out else {
            continue;
        };
        if resume == start + 1
            && let Some(plan) = strict_op_plan(
                function,
                func,
                start,
                pc_of(resume),
                return_register,
                return_register,
            )
            .or_else(|| {
                instanceof_op_plan(
                    function,
                    func,
                    start,
                    pc_of(resume),
                    return_register,
                    return_register,
                    false,
                )
            })
            .or_else(|| {
                not_op_plan(
                    function,
                    func,
                    start,
                    pc_of(resume),
                    return_register,
                    return_register,
                )
            })
        {
            return Ok(plan);
        }
        if resume == start + 2
            && let [
                Op::Bin { dst: inst_dst, .. },
                Op::Un {
                    dst: not_dst,
                    op,
                    src: not_src,
                },
            ] = &func.ops[start..resume]
            && *op == ae_js_bytecode::UN_NOT
            && inst_dst == not_src
            && *not_dst == return_register
            && let Some(plan) = instanceof_op_plan(
                function,
                func,
                start,
                pc_of(resume),
                *inst_dst,
                return_register,
                true,
            )
        {
            return Ok(plan);
        }
        match lower_value_region(function, func, constants, start, resume, return_register) {
            Ok(plan) => return Ok(plan),
            Err(reason) => {
                best.get_or_insert(reason);
            }
        }
    }
    Err(best.unwrap_or(UnsupportedReason::NoRegion))
}

/// Whether `register` is written anywhere in `[start, resume)`.
///
/// This reuses [`footprint`]'s write sets, so a write the classifier names is
/// a write this test sees: the two cannot disagree about what the run wrote.
fn written_in(
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
    resume: usize,
    register: u32,
) -> bool {
    func.ops.get(start..resume).is_some_and(|ops| {
        ops.iter()
            .any(|op| footprint(op, constants).writes.contains(&register))
    })
}

/// Guards a live-in register read: a register the run has not defined is an
/// `Int32` guard input anchored at the region entry. A register the run
/// already defined needs no guard; its symbolic value is in the shape.
#[allow(clippy::too_many_arguments)]
fn guard_live_register(
    register: u32,
    pc: u32,
    entry: u32,
    bound: usize,
    defined: &[bool],
    value_arg: &mut [Option<u32>],
    guards: &mut Vec<GuardSite>,
    next_arg: &mut u32,
) -> Result<(), UnsupportedReason> {
    if !in_bounds(register, bound) {
        return Err(UnsupportedReason::RegisterOutOfRange { pc, register });
    }
    let slot = usize::try_from(register).unwrap_or(usize::MAX);
    if defined.get(slot).copied().unwrap_or(true) {
        return Ok(());
    }
    if value_arg.get(slot).copied().flatten().is_none() {
        let arg = u8::try_from(*next_arg).map_err(|_| UnsupportedReason::TooManyArguments)?;
        *next_arg = next_arg
            .checked_add(1)
            .ok_or(UnsupportedReason::TooManyArguments)?;
        if let Some(cell) = value_arg.get_mut(slot) {
            *cell = Some(u32::from(arg));
        }
        guards.push(GuardSite {
            pc: entry,
            guard: Guard::Int32 {
                source: ValueSource::Register(register),
                arg: u32::from(arg),
            },
            slots: Vec::new(),
        });
    }
    Ok(())
}

/// Lowers the pure run `[start, resume)` to a leaf computing `return_register`.
///
/// Guard placement mirrors the prefix planner, widened to bindings and
/// properties: a register read before the run defines it is an `Int32`
/// register guard, a `LoadArg` an argument guard, a `GetName` a binding
/// guard, and a `GetProp` an own-int32-property guard whose key is the
/// in-run string load (exactly the suffix planner's key rule). Every guard
/// is anchored at the region entry with an empty safepoint: the run is pure,
/// so replaying it from the entry observes the guarded values.
#[allow(clippy::too_many_lines)]
fn lower_value_region(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
    resume: usize,
    return_register: u32,
) -> Result<RegionPlan, UnsupportedReason> {
    let bound = func.ops.len();
    let Some(ops) = func.ops.get(start..resume) else {
        return Err(UnsupportedReason::NoRegion);
    };
    if !computed_output(ops, return_register) {
        return Err(UnsupportedReason::NoRegion);
    }
    let kept = keep_value_region(ops, start, bound, return_register)?;
    // A negation whose operand is a live-in is one exact numeric operation but
    // not an int32 one; publish it as a numeric negation instead of the int32
    // template (see `negated_numeric_value`).
    if let Some(plan) = negated_numeric_value(function, ops, start, resume, return_register) {
        return Ok(plan);
    }
    // A run with no arithmetic publishes whatever the guarded read produced,
    // so the value never has to be an exact int32: the chain-walking property
    // guard proves the lookup and the guard's own value is the leaf result
    // (`LeafResult::Guard`). The int32-only heuristics below therefore do not
    // apply here — a function-valued property, an inherited one, a non-plain
    // receiver, and a value consumed as a callee, receiver, or property base
    // are all fine.
    let publish_guard_value = !ops
        .iter()
        .enumerate()
        .any(|(off, op)| kept[off] && matches!(op, Op::Bin { .. } | Op::Un { .. }));
    if !publish_guard_value {
        if func
            .ops
            .get(resume..)
            .is_some_and(|tail| bare_property_feeds_object_consumer(tail, return_register))
        {
            return Err(UnsupportedReason::NoRegion);
        }
        if ops.iter().enumerate().any(|(off, op)| {
            kept[off]
                && matches!(op, Op::GetProp { obj, .. } if bare_property_has_non_plain_receiver(func, constants, start, *obj))
        }) {
            return Err(UnsupportedReason::NoRegion);
        }
    }
    let entry = pc_of(start);
    let mut guards = Vec::new();
    let mut value_arg: Vec<Option<u32>> = vec![None; bound];
    let mut property_reads: Vec<(usize, u32)> = Vec::new();
    let mut argument_reads: Vec<(usize, u32)> = Vec::new();
    let mut name_reads: Vec<(usize, u32, u32)> = Vec::new();
    let mut defined = vec![false; bound];
    let mut strings: Vec<Option<String>> = vec![None; bound];
    let mut string_pc: Vec<Option<usize>> = vec![None; bound];
    let mut used_key_load: Vec<usize> = Vec::new();
    let mut next_arg = 0_u32;
    // A read of a register the run has not written is a guard input. The
    // base of a `GetProp` must be such a live-in: the leaf carries integers
    // only, so an object value never crosses the ABI.
    for (offset, op) in ops.iter().enumerate() {
        if !kept[offset] {
            continue;
        }
        let index = start + offset;
        let pc = pc_of(index);
        match op {
            Op::Nop => {}
            Op::LoadBool { dst, .. } | Op::LoadUndef { dst } => {
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                defined[slot] = true;
            }
            Op::LoadConst { dst, idx } => {
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                match constants.get(usize::try_from(*idx).unwrap_or(usize::MAX)) {
                    Some(Constant::Number(value)) => {
                        let key_text = canonical_number_key(*value);
                        string_pc[slot] = key_text.as_ref().map(|_| index);
                        strings[slot] = key_text;
                    }
                    Some(Constant::String(text)) => {
                        strings[slot] = Some(text.clone());
                        string_pc[slot] = Some(index);
                    }
                    _ => return Err(UnsupportedReason::NonNumericConstant { pc }),
                }
                defined[slot] = true;
            }
            Op::LoadArg {
                dst,
                index: frame_index,
            } => {
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                let arg =
                    u8::try_from(next_arg).map_err(|_| UnsupportedReason::TooManyArguments)?;
                next_arg = next_arg
                    .checked_add(1)
                    .ok_or(UnsupportedReason::TooManyArguments)?;
                guards.push(GuardSite {
                    pc: entry,
                    guard: Guard::Int32 {
                        source: ValueSource::Argument(*frame_index),
                        arg: u32::from(arg),
                    },
                    slots: Vec::new(),
                });
                argument_reads.push((index, u32::from(arg)));
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                defined[slot] = true;
            }
            Op::GetName { dst, name } => {
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                let arg =
                    u8::try_from(next_arg).map_err(|_| UnsupportedReason::TooManyArguments)?;
                next_arg = next_arg
                    .checked_add(1)
                    .ok_or(UnsupportedReason::TooManyArguments)?;
                guards.push(GuardSite {
                    pc: entry,
                    guard: Guard::Int32 {
                        source: ValueSource::Name(*name),
                        arg: u32::from(arg),
                    },
                    slots: Vec::new(),
                });
                name_reads.push((index, *dst, u32::from(arg)));
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                defined[slot] = true;
            }
            Op::GetProp { dst, obj, key } => {
                if !in_bounds(*obj, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *obj });
                }
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                // A run whose own copies built the base guards the register the
                // copies started from, never the destination they wrote: the
                // entry frame holds the source, so guarding the destination
                // would read whatever the previous execution left there.
                let Some(object) = guarded_base(ops, &kept, offset, *obj) else {
                    return Err(UnsupportedReason::Lowering { pc });
                };
                let text = constant_key(*key, &strings, &string_pc, &mut used_key_load, bound, pc)?;
                let object_slot = usize::try_from(object).unwrap_or(usize::MAX);
                #[allow(clippy::single_match_else)]
                let arg = match value_arg.get(object_slot).copied().flatten() {
                    Some(arg) => arg,
                    None => {
                        let arg = u8::try_from(next_arg)
                            .map_err(|_| UnsupportedReason::TooManyArguments)?;
                        next_arg = next_arg
                            .checked_add(1)
                            .ok_or(UnsupportedReason::TooManyArguments)?;
                        if let Some(cell) = value_arg.get_mut(object_slot) {
                            *cell = Some(u32::from(arg));
                        }
                        u32::from(arg)
                    }
                };
                guards.push(GuardSite {
                    pc: entry,
                    guard: if publish_guard_value {
                        Guard::OwnProperty {
                            source: ValueSource::Register(object),
                            key: text,
                            arg,
                        }
                    } else {
                        Guard::OwnInt32Property {
                            source: ValueSource::Register(object),
                            key: text,
                            arg,
                        }
                    },
                    slots: Vec::new(),
                });
                property_reads.push((index, arg));
                let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                strings[slot] = None;
                string_pc[slot] = None;
                defined[slot] = true;
            }
            Op::Move { dst, src } | Op::Un { dst, src, .. } => {
                guard_live_register(
                    *src,
                    pc,
                    entry,
                    bound,
                    &defined,
                    &mut value_arg,
                    &mut guards,
                    &mut next_arg,
                )?;
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                // A redefined register drops its stale string key: the key
                // the suffix planner resolves must be the string this run
                // loaded, never a value an earlier iteration left behind.
                // Registers are monotonically allocated, so this only fires
                // on compiler reuse, but the rule is free and exact.
                strings[usize::try_from(*dst).unwrap_or(usize::MAX)] = None;
                string_pc[usize::try_from(*dst).unwrap_or(usize::MAX)] = None;
                defined[usize::try_from(*dst).unwrap_or(usize::MAX)] = true;
            }
            Op::Bin {
                dst, left, right, ..
            } => {
                guard_live_register(
                    *left,
                    pc,
                    entry,
                    bound,
                    &defined,
                    &mut value_arg,
                    &mut guards,
                    &mut next_arg,
                )?;
                guard_live_register(
                    *right,
                    pc,
                    entry,
                    bound,
                    &defined,
                    &mut value_arg,
                    &mut guards,
                    &mut next_arg,
                )?;
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                strings[usize::try_from(*dst).unwrap_or(usize::MAX)] = None;
                string_pc[usize::try_from(*dst).unwrap_or(usize::MAX)] = None;
                defined[usize::try_from(*dst).unwrap_or(usize::MAX)] = true;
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
    }
    // Lower the run with guard inputs seeded as leaf arguments.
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
    for (offset, op) in ops.iter().enumerate() {
        if !kept[offset] {
            continue;
        }
        let index = start + offset;
        let pc = pc_of(index);
        if let Some((_, dst, arg)) = name_reads.iter().find(|(read, _, _)| *read == index) {
            let Ok(arg) = u8::try_from(*arg) else {
                return Err(UnsupportedReason::TooManyArguments);
            };
            if !shape.write(*dst, Sym::Arg(arg)) {
                return Err(UnsupportedReason::Lowering { pc });
            }
            continue;
        }
        if let Op::LoadConst { idx, .. } = op {
            let constant = constants.get(usize::try_from(*idx).unwrap_or(usize::MAX));
            if matches!(constant, Some(Constant::String(_))) {
                if used_key_load.contains(&index) {
                    continue;
                }
                return Err(UnsupportedReason::NonNumericConstant { pc });
            }
        }
        // `LoadArg` and `GetProp` seed their leaf arguments through
        // `argument_reads`/`property_reads` inside `record_region`; only
        // `GetName` (which the shared lowering does not model) is written
        // directly above.
        if !shape.record_region(index, op, constants) {
            return Err(lowering_refusal(pc, op));
        }
    }
    let Some(symbol) = shape.read(return_register) else {
        return Err(UnsupportedReason::Lowering { pc: entry });
    };
    // The result of a guarded read is the guard's own value: no word has to be
    // decoded, so the VM rebuilds it with its GC capability intact.
    let guarded_result = if publish_guard_value {
        match symbol {
            Sym::Arg(arg) => guards.iter().position(|site| {
                matches!(site.guard, Guard::OwnProperty { arg: site_arg, .. } if site_arg == u32::from(arg))
            }),
            _ => None,
        }
    } else {
        None
    };
    let result = match guarded_result {
        Some(guard) => {
            let guard = u32::try_from(guard).map_err(|_| UnsupportedReason::TooManyArguments)?;
            ae_js_vm::jit::LeafResult::Guard(guard)
        }
        None => shape.result_kind(symbol),
    };
    let Some(leaf) = shape.build_as(symbol, result) else {
        return Err(UnsupportedReason::Lowering { pc: entry });
    };
    Ok(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: entry,
            return_pc: pc_of(resume),
            return_register,
            result,
            args: u32::from(leaf.func.arg_count()),
            guards,
            stores: Vec::new(),
        },
        leaf,
    })
}

/// Rejects bare-`GetProp` value regions that carry arithmetic, whose live-out is
/// immediately used as a call target (`assert.sameValue`), method receiver
/// (`Array.prototype.map`), property base (`Array.prototype`), or `instanceof`
/// constructor, where an `OwnInt32Property` guard cannot succeed.
fn keep_value_region(
    ops: &[Op],
    base: usize,
    bound: usize,
    return_register: u32,
) -> Result<Vec<bool>, UnsupportedReason> {
    let mut live = vec![false; bound];
    let ret_slot = usize::try_from(return_register).unwrap_or(usize::MAX);
    let Some(slot) = live.get_mut(ret_slot) else {
        return Err(UnsupportedReason::RegisterOutOfRange {
            pc: pc_of(base),
            register: return_register,
        });
    };
    *slot = true;
    let mut kept = vec![false; ops.len()];
    for (index, op) in ops.iter().enumerate().rev() {
        let pc = pc_of(base + index);
        let (writes, reads, force_keep): (Option<u32>, &[u32], bool) = match op {
            Op::Nop => (None, &[], false),
            Op::LoadBool { dst, .. }
            | Op::LoadUndef { dst }
            | Op::LoadConst { dst, .. }
            | Op::LoadArg { dst, .. } => (Some(*dst), &[], false),
            Op::Move { dst, src } => (Some(*dst), std::slice::from_ref(src), false),
            Op::GetName { dst, .. } => (Some(*dst), &[], true),
            // The base stays a read: the guard proves it at entry, so a copy
            // that builds it must stay in the run (`guarded_base` follows it).
            Op::GetProp { dst, obj, key } => (Some(*dst), &[*obj, *key], true),
            Op::Un { dst, src, .. } => (Some(*dst), std::slice::from_ref(src), true),
            Op::Bin {
                dst, left, right, ..
            } => {
                let w_slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                if !in_bounds(*dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: *dst });
                }
                kept[index] = true;
                live[w_slot] = false;
                for &r in &[*left, *right] {
                    let r_slot = usize::try_from(r).unwrap_or(usize::MAX);
                    let Some(s) = live.get_mut(r_slot) else {
                        return Err(UnsupportedReason::RegisterOutOfRange { pc, register: r });
                    };
                    *s = true;
                }
                continue;
            }
            _ => (None, &[], true),
        };
        let should_keep = match writes {
            Some(dst) => {
                if !in_bounds(dst, bound) {
                    return Err(UnsupportedReason::RegisterOutOfRange { pc, register: dst });
                }
                force_keep || live[usize::try_from(dst).unwrap_or(usize::MAX)]
            }
            None => force_keep,
        };
        kept[index] = should_keep;
        if !should_keep {
            continue;
        }
        if let Some(dst) = writes {
            live[usize::try_from(dst).unwrap_or(usize::MAX)] = false;
        }
        for &r in reads {
            let r_slot = usize::try_from(r).unwrap_or(usize::MAX);
            let Some(s) = live.get_mut(r_slot) else {
                return Err(UnsupportedReason::RegisterOutOfRange { pc, register: r });
            };
            *s = true;
        }
    }
    Ok(kept)
}

/// Resolves the base register of a guarded property read through copies the run
/// itself performs.
///
/// A `Move` into a base register is a rename, so the value the guard must prove
/// is the one the copies started from: the entry frame holds the source, never
/// the destination the run is about to write. Walking the run's own kept copies
/// back to the first register no kept op writes therefore names the value both
/// the guard and the leaf read. Any other in-run definition of the register (a
/// literal, a name read, another property read, or a copy the run drops) leaves
/// no integer ABI value behind and is refused by the caller.
fn guarded_base(ops: &[Op], kept: &[bool], offset: usize, mut register: u32) -> Option<u32> {
    for back in (0..offset).rev() {
        if !kept.get(back).copied().unwrap_or(false) {
            continue;
        }
        let op = ops.get(back)?;
        if let Op::Move { dst, src } = *op
            && dst == register
        {
            register = src;
            continue;
        }
        if footprint(op, &[]).writes.contains(&register) {
            return None;
        }
    }
    Some(register)
}

fn bare_property_has_non_plain_receiver(
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
    mut register: u32,
) -> bool {
    let Some(prefix_ops) = func.ops.get(..start) else {
        return false;
    };
    for (idx, op) in prefix_ops.iter().enumerate().rev() {
        match *op {
            Op::Move { dst, src } if dst == register => {
                register = src;
            }
            Op::GetName { dst, name } | Op::GetNameRef { dst, name, .. } if dst == register => {
                let Some(Constant::String(ident)) =
                    constants.get(usize::try_from(name).unwrap_or(usize::MAX))
                else {
                    return false;
                };
                return matches!(
                    ident.as_str(),
                    "Object"
                        | "Array"
                        | "Function"
                        | "Symbol"
                        | "Number"
                        | "String"
                        | "Boolean"
                        | "BigInt"
                        | "Math"
                        | "JSON"
                        | "Reflect"
                        | "Proxy"
                        | "Promise"
                        | "RegExp"
                        | "Date"
                        | "Error"
                        | "TypeError"
                        | "RangeError"
                        | "SyntaxError"
                        | "ReferenceError"
                );
            }
            Op::GetProp { dst, key, .. } | Op::GetPropMemo { dst, key, .. } if dst == register => {
                for prev in prefix_ops[..idx].iter().rev() {
                    if let Op::LoadConst {
                        dst: kdst,
                        idx: cidx,
                    } = *prev
                        && kdst == key
                    {
                        return matches!(
                            constants.get(usize::try_from(cidx).unwrap_or(usize::MAX)),
                            Some(Constant::String(s)) if s == "prototype"
                        );
                    }
                    if footprint(prev, constants).writes.contains(&key) {
                        break;
                    }
                }
                return false;
            }
            _ if footprint(op, constants).writes.contains(&register) => return false,
            _ => {}
        }
    }
    false
}

fn bare_property_feeds_object_consumer(tail: &[Op], register: u32) -> bool {
    let mut aliases = vec![register];
    for op in tail {
        match *op {
            Op::Call { callee, .. } if aliases.contains(&callee) => return true,
            Op::Call { this_reg, mode, .. }
                if mode == ae_js_bytecode::CALL_METHOD && aliases.contains(&this_reg) =>
            {
                return true;
            }
            Op::GetProp { obj, .. }
            | Op::GetPropMemo { obj, .. }
            | Op::SetProp { obj, .. }
            | Op::DelProp { obj, .. }
            | Op::DefMethod { obj, .. }
            | Op::DefGetter { obj, .. }
            | Op::DefSetter { obj, .. }
                if aliases.contains(&obj) =>
            {
                return true;
            }
            Op::Bin {
                op: bin_op, right, ..
            } if bin_op == ae_js_bytecode::BIN_INSTANCEOF && aliases.contains(&right) => {
                return true;
            }
            _ => {}
        }
        if let Op::Move { dst, src } = *op {
            if aliases.contains(&src) {
                if !aliases.contains(&dst) {
                    aliases.push(dst);
                }
            } else {
                aliases.retain(|&reg| reg != dst);
            }
        } else {
            for written in footprint(op, &[]).writes {
                aliases.retain(|&reg| reg != written);
            }
        }
        if aliases.is_empty()
            || matches!(
                op,
                Op::Return { .. } | Op::Throw { .. } | Op::Jump { .. } | Op::JumpIf { .. }
            )
        {
            break;
        }
    }
    false
}

fn index_of(target: u32, pc: usize) -> Result<usize, UnsupportedReason> {
    usize::try_from(target).map_err(|_| UnsupportedReason::ControlFlow { pc: pc_of(pc) })
}

/// One branch region under construction.
///
/// The planner walks the region's forward-only control-flow tree with a
/// symbolic register file. A conditional branch is *if-converted*: both arms
/// are planned from the same entry state, and every register whose value
/// differs at the join becomes a [`Shape::select_node`] over the branch
/// predicate. A `Return` anywhere in the tree records its path predicate and
/// value; the region result is the select chain over those paths, and the
/// runtime still executes the region's final `Return` with
/// [`Tier1Region::return_register`] holding it.
///
/// A branch region has no deferred store: a write is control-dependent, so
/// only the straight-line planner may publish one.
///
/// Guards are evaluated before the leaf runs. A live-in register read on the
/// straight-line entry path *before any computation* gets its guard at the
/// read, with the straight-line safepoint underneath it. A live-in read inside
/// or after a branch, or after the entry path already produced a computed
/// value, is guarded at [`Tier1Region::start_pc`] with an empty safepoint, so
/// a guard failure replays the whole region in Tier 0 regardless of which path
/// the branch would have taken.
struct BranchPlanner<'a> {
    function: u32,
    start: usize,
    end: usize,
    ops: &'a [Op],
    constants: &'a [Constant],
    shape: Shape,
    guards: Vec<GuardSite>,
    next_arg: u32,
    /// Only one returned comparison may drive a streaming leaf.
    allow_equality: bool,
    provenance: Vec<Option<SnapshotValue>>,
    /// Still on the straight-line entry path (no branch has been inverted).
    entry_path: bool,
    /// The entry path already produced a value that a [`SnapshotSlot`] cannot
    /// describe (a computed register). Guards after it must replay the whole
    /// region instead of resuming next to their read.
    computed: bool,
    depth: u32,
    /// `(path predicate, returned value)` for every `Return` the walk reaches.
    returns: Vec<(Sym, Sym)>,
}

/// Nested diamonds the planner inverts before it refuses a region.
const MAX_BRANCH_DEPTH: u32 = 32;

impl<'a> BranchPlanner<'a> {
    fn new(
        function: u32,
        func: &'a ByteFunc,
        constants: &'a [Constant],
        start: usize,
        end: usize,
        goal: Goal,
    ) -> Self {
        let bound = func.ops.len();
        Self {
            function,
            start,
            end,
            ops: &func.ops,
            constants,
            shape: Shape::region(bound, vec![None; bound], Vec::new(), Vec::new()),
            guards: Vec::new(),
            next_arg: 0,
            allow_equality: goal == Goal::FunctionReturn,
            provenance: vec![None; bound],
            entry_path: true,
            computed: false,
            depth: 0,
            returns: Vec::new(),
        }
    }

    fn plan(mut self) -> Result<RegionPlan, UnsupportedReason> {
        let fall = self.walk(self.start, self.end + 1, Sym::Imm(1))?;
        if fall.is_some() {
            // `walk` covers the final `Return` inclusive, so a path must not
            // reach past it.
            return Err(UnsupportedReason::ControlFlow {
                pc: pc_of(self.end),
            });
        }
        let Some(Op::Return { src }) = self.ops.get(self.end) else {
            return Err(UnsupportedReason::NoRegion);
        };
        let return_register = *src;
        let value = self.merge_returns()?;
        self.shape.set_returned(value);
        let Some(leaf) = self.shape.build(value) else {
            return Err(UnsupportedReason::Lowering {
                pc: pc_of(self.end),
            });
        };
        // A constant predicate can eliminate a whole arm during lowering.
        // Never publish a streaming pair with no argument slots in the leaf.
        if self.guards.iter().any(|site| {
            matches!(site.guard, Guard::StrictEquality { first_arg, .. }
                if first_arg + 1 >= u32::from(leaf.func.arg_count()))
        }) {
            return Err(UnsupportedReason::NoRegion);
        }
        let region = Tier1Region {
            function: self.function,
            start_pc: pc_of(self.start),
            return_pc: pc_of(self.end),
            return_register,
            result: self.shape.result_kind(value),
            args: u32::from(leaf.func.arg_count()),
            guards: self.guards,
            stores: Vec::new(),
        };
        Ok(RegionPlan { region, leaf })
    }

    /// Folds the returned paths into one value. Paths are mutually exclusive,
    /// so `select(p, v, rest)` is exact regardless of order.
    fn merge_returns(&mut self) -> Result<Sym, UnsupportedReason> {
        let mut paths = std::mem::take(&mut self.returns);
        let (_, mut value) = paths.pop().ok_or(UnsupportedReason::NoRegion)?;
        while let Some((predicate, taken)) = paths.pop() {
            value = self.shape.select_node(predicate, taken, value).ok_or(
                UnsupportedReason::Lowering {
                    pc: pc_of(self.end),
                },
            )?;
        }
        Ok(value)
    }

    /// Plans `[lo, hi)`. `Ok(Some(state))` means control can fall out of `hi`;
    /// `Ok(None)` means every path inside returned.
    fn walk(
        &mut self,
        lo: usize,
        hi: usize,
        path_predicate: Sym,
    ) -> Result<Option<Vec<Option<Sym>>>, UnsupportedReason> {
        let mut pc = lo;
        while pc < hi {
            let op = self
                .ops
                .get(pc)
                .copied()
                .ok_or(UnsupportedReason::NoRegion)?;
            match op {
                Op::Return { src } => {
                    self.read(src, pc)?;
                    let Some(value) = self.shape.read(src) else {
                        return Err(UnsupportedReason::Lowering { pc: pc_of(pc) });
                    };
                    self.returns.push((path_predicate, value));
                    return Ok(None);
                }
                Op::Jump { pc: target } => {
                    let target = index_of(target, pc)?;
                    if target == hi {
                        return Ok(Some(self.shape.take_cells()));
                    }
                    return Err(UnsupportedReason::ControlFlow { pc: pc_of(pc) });
                }
                Op::JumpIf {
                    pc: target,
                    src,
                    when,
                } => {
                    let target = index_of(target, pc)?;
                    if target <= pc || target > hi {
                        return Err(UnsupportedReason::ControlFlow { pc: pc_of(pc) });
                    }
                    // `fallthrough` is the taken arm of an if/else diamond: the
                    // bytecode jumps to the else arm when the condition selects
                    // it. The empty-else form falls through into the then body
                    // for the same reason.
                    let (fallthrough, jump) = self.condition(src, pc, when)?;
                    let (then_hi, else_hi, continuation) = self.diamond(pc, target, hi)?;
                    let base = self.shape.take_cells();
                    self.entry_path = false;
                    self.depth = self
                        .depth
                        .checked_add(1)
                        .filter(|depth| *depth <= MAX_BRANCH_DEPTH)
                        .ok_or(UnsupportedReason::ControlFlow { pc: pc_of(pc) })?;
                    self.shape.put_cells(base.clone());
                    let then_predicate = self
                        .shape
                        .and_predicate(path_predicate, fallthrough)
                        .ok_or(UnsupportedReason::Lowering { pc: pc_of(pc) })?;
                    let then_fall = self.walk(pc + 1, then_hi, then_predicate)?;
                    let else_predicate = self
                        .shape
                        .and_predicate(path_predicate, jump)
                        .ok_or(UnsupportedReason::Lowering { pc: pc_of(pc) })?;
                    self.shape.put_cells(base);
                    let else_fall = self.walk(target, else_hi, else_predicate)?;
                    self.depth -= 1;
                    let Some(state) = self.join(then_fall, else_fall, fallthrough)? else {
                        return Ok(None);
                    };
                    self.shape.put_cells(state);
                    pc = continuation;
                }
                Op::GetName { .. } | Op::LoadArg { .. }
                    if self.allow_equality && self.returned_equality(pc, hi)? =>
                {
                    pc += 3;
                }
                other => {
                    self.record(pc, &other)?;
                    pc += 1;
                }
            }
        }
        Ok(Some(self.shape.take_cells()))
    }

    /// Spec: ECMA-262 §13.11.1. Fuse a pair of argument or name reads used only
    /// for the returned strict comparison. A short-circuit arm copies its
    /// result into the join register before the common Return. Thus no
    /// other operation can consume the word keys or transform the verdict.
    fn returned_equality(&mut self, pc: usize, hi: usize) -> Result<bool, UnsupportedReason> {
        let Some(
            [
                first_op,
                second_op,
                Op::Bin {
                    dst,
                    op,
                    left,
                    right,
                },
                tail @ ..,
            ],
        ) = self.ops.get(pc..=self.end)
        else {
            return Ok(false);
        };
        let Some((a, left_source)) = equality_load_source(first_op) else {
            return Ok(false);
        };
        let Some((b, right_source)) = equality_load_source(second_op) else {
            return Ok(false);
        };
        if pc + 3 > hi || a == b || a != *left || b != *right {
            return Ok(false);
        }
        let negated = match *op {
            ae_js_bytecode::BIN_SEQ => false,
            ae_js_bytecode::BIN_SNE => true,
            _ => return Ok(false),
        };
        let returns = match tail {
            [Op::Return { src }, ..] => src == dst,
            [Op::Move { dst: join, src }, Op::Return { src: result }, ..] => {
                pc + 4 <= hi && src == dst && join == result
            }
            _ => false,
        };
        if !returns {
            return Ok(false);
        }
        let lhs = self.argument()?;
        let rhs = self.argument()?;
        self.guards.push(GuardSite {
            pc: pc_of(self.start),
            guard: Guard::StrictEquality {
                left: left_source,
                right: right_source,
                first_arg: u32::from(lhs),
                negated,
            },
            slots: Vec::new(),
        });
        self.allow_equality = false;
        if !self.shape.key_equality(*dst, lhs, rhs, negated) {
            return Err(UnsupportedReason::Lowering { pc: pc_of(pc) });
        }
        Ok(true)
    }

    /// Classifies a `JumpIf` as an if/else diamond or a one-armed conditional,
    /// returning `(then_hi, else_hi, continuation)`.
    fn diamond(
        &self,
        pc: usize,
        target: usize,
        hi: usize,
    ) -> Result<(usize, usize, usize), UnsupportedReason> {
        if target >= pc + 2
            && let Some(Op::Jump { pc: after }) = self.ops.get(target - 1)
        {
            let after = index_of(*after, target - 1)?;
            if after > target {
                if after > hi {
                    return Err(UnsupportedReason::ControlFlow {
                        pc: pc_of(target - 1),
                    });
                }
                return Ok((target - 1, after, after));
            }
        }
        Ok((target, target, target))
    }

    fn join(
        &mut self,
        then_fall: Option<Vec<Option<Sym>>>,
        else_fall: Option<Vec<Option<Sym>>>,
        predicate: Sym,
    ) -> Result<Option<Vec<Option<Sym>>>, UnsupportedReason> {
        let (then_cells, else_cells) = match (then_fall, else_fall) {
            (Some(then_cells), Some(else_cells)) => (then_cells, else_cells),
            (Some(cells), None) | (None, Some(cells)) => return Ok(Some(cells)),
            (None, None) => return Ok(None),
        };
        let len = then_cells.len().max(else_cells.len());
        let mut merged = Vec::with_capacity(len);
        for index in 0..len {
            let left = then_cells.get(index).copied().flatten();
            let right = else_cells.get(index).copied().flatten();
            let value = match (left, right) {
                (None, None) => None,
                (Some(value), Some(other)) if value == other => Some(value),
                (Some(value), Some(other)) => {
                    Some(self.shape.select_node(predicate, value, other).ok_or(
                        UnsupportedReason::Lowering {
                            pc: pc_of(self.start),
                        },
                    )?)
                }
                // One path did not assign the register, or assigns a value the
                // other path cannot represent. Reading it later is poison.
                _ => Some(Sym::Undef),
            };
            merged.push(value);
        }
        Ok(Some(merged))
    }

    /// The `(fallthrough, jump)` predicates of a branch condition, each an
    /// internal `0`/`1`. A `JumpIf` with `WHEN_FALSY` jumps when the condition
    /// is falsy, so the fallthrough arm is the truthy one.
    fn condition(
        &mut self,
        src: u32,
        pc: usize,
        when: u8,
    ) -> Result<(Sym, Sym), UnsupportedReason> {
        if !self.read_boolean(src, pc)? {
            self.read(src, pc)?;
        }
        let Some(value) = self.shape.read(src) else {
            return Err(UnsupportedReason::Lowering { pc: pc_of(pc) });
        };
        let truthy = self
            .shape
            .truthiness(value)
            .ok_or(UnsupportedReason::Lowering { pc: pc_of(pc) })?;
        let falsy = self
            .shape
            .negated_truthiness(value)
            .ok_or(UnsupportedReason::Lowering { pc: pc_of(pc) })?;
        match when {
            ae_js_bytecode::WHEN_TRUTHY => Ok((falsy, truthy)),
            ae_js_bytecode::WHEN_FALSY => Ok((truthy, falsy)),
            _ => Err(UnsupportedReason::ControlFlow { pc: pc_of(pc) }),
        }
    }

    fn branch_only_live_in(&self, register: u32, from_pc: usize) -> bool {
        let Some(slice) = self.ops.get(from_pc..=self.end) else {
            return false;
        };
        let mut aliases = vec![register];
        for op in slice {
            match *op {
                Op::JumpIf { src, .. } if aliases.contains(&src) => {}
                Op::Un { dst, op: uop, src } if uop == ae_js_bytecode::UN_NOT => {
                    aliases.retain(|&r| r != dst);
                    let _ = src;
                }
                Op::Move { dst, src } => {
                    if aliases.contains(&src) {
                        if !aliases.contains(&dst) {
                            aliases.push(dst);
                        }
                    } else {
                        aliases.retain(|&r| r != dst);
                    }
                }
                Op::Return { src }
                | Op::SetCompletion { src }
                | Op::Un { src, .. }
                | Op::Arg { src }
                | Op::Throw { src }
                    if aliases.contains(&src) =>
                {
                    return false;
                }
                Op::Bin { left, right, .. }
                    if aliases.contains(&left) || aliases.contains(&right) =>
                {
                    return false;
                }
                Op::GetProp { obj, key, .. } | Op::SetProp { obj, key, .. }
                    if aliases.contains(&obj) || aliases.contains(&key) =>
                {
                    return false;
                }
                _ => {
                    for written in footprint(op, self.constants).writes {
                        aliases.retain(|&r| r != written);
                    }
                }
            }
        }
        true
    }

    fn read_boolean(&mut self, register: u32, pc: usize) -> Result<bool, UnsupportedReason> {
        if self.shape.read(register).is_some() || !self.branch_only_live_in(register, pc) {
            return Ok(false);
        }
        if !in_bounds(register, self.ops.len()) {
            return Err(UnsupportedReason::RegisterOutOfRange {
                pc: pc_of(pc),
                register,
            });
        }
        let arg = self.argument()?;
        let (site_pc, slots) = if self.resumable_here() {
            (pc_of(pc), snapshot_of(&self.provenance))
        } else {
            (pc_of(self.start), Vec::new())
        };
        self.guards.push(GuardSite {
            pc: site_pc,
            guard: Guard::ToBoolean {
                source: ValueSource::Register(register),
                arg: u32::from(arg),
            },
            slots,
        });
        if !self.shape.boolean_arg(register, arg) {
            return Err(UnsupportedReason::Lowering { pc: pc_of(pc) });
        }
        self.clear_provenance(register);
        self.computed = true;
        Ok(true)
    }

    fn guaranteed_non_int32_live_in(&self, register: u32) -> bool {
        let mut saw_writer = false;
        for (idx, op) in self.ops.iter().enumerate() {
            if (self.start..=self.end).contains(&idx) {
                continue;
            }
            if !footprint(op, self.constants).writes.contains(&register) {
                continue;
            }
            saw_writer = true;
            let non_int = match *op {
                Op::LoadBool { .. }
                | Op::LoadUndef { .. }
                | Op::LoadNull { .. }
                | Op::Object { .. }
                | Op::Array { .. }
                | Op::Closure { .. } => true,
                Op::LoadConst { idx: cidx, .. } => match self
                    .constants
                    .get(usize::try_from(cidx).unwrap_or(usize::MAX))
                {
                    Some(Constant::Number(n)) => {
                        !n.is_finite()
                            || (*n == 0.0 && n.is_sign_negative())
                            || n.fract() != 0.0
                            || *n < f64::from(i32::MIN)
                            || *n > f64::from(i32::MAX)
                    }
                    _ => true,
                },
                Op::Un { op: uop, .. } => matches!(
                    uop,
                    ae_js_bytecode::UN_NOT | ae_js_bytecode::UN_TYPEOF | ae_js_bytecode::UN_VOID
                ),
                Op::Bin { op: bop, .. } => matches!(
                    bop,
                    ae_js_bytecode::BIN_EQ
                        | ae_js_bytecode::BIN_NE
                        | ae_js_bytecode::BIN_SEQ
                        | ae_js_bytecode::BIN_SNE
                        | ae_js_bytecode::BIN_LT
                        | ae_js_bytecode::BIN_LTE
                        | ae_js_bytecode::BIN_GT
                        | ae_js_bytecode::BIN_GTE
                        | ae_js_bytecode::BIN_INSTANCEOF
                        | ae_js_bytecode::BIN_IN
                ),
                _ => false,
            };
            if !non_int {
                return false;
            }
        }
        saw_writer
    }

    /// Ensures `register` has a symbolic value, emitting an int32 guard for a
    /// live-in that the region has not written yet.
    fn read(&mut self, register: u32, pc: usize) -> Result<(), UnsupportedReason> {
        if self.shape.read(register).is_some() {
            return Ok(());
        }
        if !in_bounds(register, self.ops.len()) {
            return Err(UnsupportedReason::RegisterOutOfRange {
                pc: pc_of(pc),
                register,
            });
        }
        if self.guaranteed_non_int32_live_in(register) {
            return Err(UnsupportedReason::Lowering { pc: pc_of(pc) });
        }
        let arg = self.argument()?;
        let (site_pc, slots) = if self.resumable_here() {
            (pc_of(pc), snapshot_of(&self.provenance))
        } else {
            (pc_of(self.start), Vec::new())
        };
        self.guards.push(GuardSite {
            pc: site_pc,
            guard: Guard::Int32 {
                source: ValueSource::Register(register),
                arg: u32::from(arg),
            },
            slots,
        });
        if !self.shape.write(register, Sym::Arg(arg)) {
            return Err(UnsupportedReason::Lowering { pc: pc_of(pc) });
        }
        Ok(())
    }

    fn argument(&mut self) -> Result<u8, UnsupportedReason> {
        // The leaf ABI has eight integer argument registers.
        let Ok(arg) = u8::try_from(self.next_arg) else {
            return Err(UnsupportedReason::TooManyArguments);
        };
        if arg >= 8 {
            return Err(UnsupportedReason::TooManyArguments);
        }
        self.next_arg = self.next_arg.saturating_add(1);
        Ok(arg)
    }

    #[allow(clippy::too_many_lines)]
    fn record(&mut self, pc: usize, op: &Op) -> Result<(), UnsupportedReason> {
        let pc32 = pc_of(pc);
        match op {
            Op::Nop => return Ok(()),
            Op::LoadBool { dst, value } => {
                if !self.shape.record_region(pc, op, self.constants) {
                    return Err(lowering_refusal(pc32, op));
                }
                if self.entry_path {
                    let index = usize::try_from(*dst).unwrap_or(usize::MAX);
                    if let Some(slot) = self.provenance.get_mut(index) {
                        *slot = Some(SnapshotValue::Boolean(*value));
                    }
                }
                return Ok(());
            }
            Op::LoadUndef { dst } => {
                if !in_bounds(*dst, self.ops.len()) {
                    return Err(UnsupportedReason::RegisterOutOfRange {
                        pc: pc32,
                        register: *dst,
                    });
                }
                if !self.shape.record_region(pc, op, self.constants) {
                    return Err(lowering_refusal(pc32, op));
                }
                if self.entry_path {
                    let index = usize::try_from(*dst).unwrap_or(usize::MAX);
                    if let Some(slot) = self.provenance.get_mut(index) {
                        *slot = Some(SnapshotValue::Undefined);
                    }
                }
                return Ok(());
            }
            Op::LoadConst { dst, idx } => {
                if !self.shape.record_region(pc, op, self.constants) {
                    return Err(lowering_refusal(pc32, op));
                }
                if self.entry_path {
                    let value = usize::try_from(*idx)
                        .ok()
                        .and_then(|index| self.constants.get(index));
                    let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                    if let Some(slot) = self.provenance.get_mut(slot) {
                        *slot = match value {
                            Some(Constant::Number(number)) => Some(SnapshotValue::Number(*number)),
                            Some(Constant::String(text)) => {
                                Some(SnapshotValue::String(text.clone()))
                            }
                            Some(Constant::Wtf16(_) | Constant::BigInt(_)) | None => None,
                        };
                    }
                }
                return Ok(());
            }
            // Entry-path names are cheaper as live-in registers. A read in
            // either arm must instead be guarded before the branch. No
            // accepted operation can mutate a binding, so repeated reads of
            // the same name share one argument. A missing name, getter, TDZ
            // or dynamic scope replays only the path Tier 0 actually takes.
            Op::GetName { dst, name } if !self.entry_path => {
                let source = ValueSource::Name(*name);
                let existing = self.guards.iter().find_map(|site| match site.guard {
                    Guard::Int32 {
                        source: guarded,
                        arg,
                    } if guarded == source => Some(arg),
                    _ => None,
                });
                let arg = if let Some(index) = existing {
                    u8::try_from(index).map_err(|_| UnsupportedReason::TooManyArguments)?
                } else {
                    let arg = self.argument()?;
                    self.guards.push(GuardSite {
                        pc: pc_of(self.start),
                        guard: Guard::Int32 {
                            source,
                            arg: u32::from(arg),
                        },
                        slots: Vec::new(),
                    });
                    arg
                };
                if !self.shape.write(*dst, Sym::Arg(arg)) {
                    return Err(UnsupportedReason::Lowering { pc: pc32 });
                }
                return Ok(());
            }
            Op::LoadArg { dst, index } => {
                let arg = self.argument()?;
                let (site_pc, slots) = if self.resumable_here() {
                    (pc32, snapshot_of(&self.provenance))
                } else {
                    (pc_of(self.start), Vec::new())
                };
                self.guards.push(GuardSite {
                    pc: site_pc,
                    guard: Guard::Int32 {
                        source: ValueSource::Argument(*index),
                        arg: u32::from(arg),
                    },
                    slots,
                });
                if !self.shape.write(*dst, Sym::Arg(arg)) {
                    return Err(UnsupportedReason::Lowering { pc: pc32 });
                }
                if self.entry_path {
                    let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                    if let Some(slot) = self.provenance.get_mut(slot) {
                        *slot = Some(SnapshotValue::Guard(u32::from(arg)));
                    }
                }
                return Ok(());
            }
            Op::Move { dst, src } => {
                let used_bool = self.shape.read(*src).is_none()
                    && self.branch_only_live_in(*dst, pc + 1)
                    && self.read_boolean(*src, pc)?;
                if !used_bool {
                    self.read(*src, pc)?;
                }
                if !self.shape.record_region(pc, op, self.constants) {
                    return Err(lowering_refusal(pc32, op));
                }
                if self.entry_path && !used_bool {
                    let source = usize::try_from(*src)
                        .ok()
                        .and_then(|index| self.provenance.get(index))
                        .and_then(Clone::clone);
                    let slot = usize::try_from(*dst).unwrap_or(usize::MAX);
                    if let Some(slot) = self.provenance.get_mut(slot) {
                        *slot = source;
                    }
                }
                return Ok(());
            }
            Op::Un { dst, op: uop, src } => {
                if !(*uop == ae_js_bytecode::UN_NOT && self.read_boolean(*src, pc)?) {
                    self.read(*src, pc)?;
                }
                if !self.shape.record_region(pc, op, self.constants) {
                    return Err(lowering_refusal(pc32, op));
                }
                self.clear_provenance(*dst);
                self.computed = true;
                return Ok(());
            }
            Op::Bin {
                dst, left, right, ..
            } => {
                self.read(*left, pc)?;
                self.read(*right, pc)?;
                if !self.shape.record_region(pc, op, self.constants) {
                    return Err(lowering_refusal(pc32, op));
                }
                self.clear_provenance(*dst);
                self.computed = true;
                return Ok(());
            }
            Op::SetCompletion { src } => {
                if self.depth > 0 {
                    return Err(UnsupportedReason::ControlFlow { pc: pc32 });
                }
                self.read(*src, pc)?;
                if !self.shape.record_region(pc, op, self.constants) {
                    return Err(lowering_refusal(pc32, op));
                }
                return Ok(());
            }
            Op::LoadCompletion { .. } => {
                if self.depth > 0 {
                    return Err(UnsupportedReason::ControlFlow { pc: pc32 });
                }
                if !self.shape.record_region(pc, op, self.constants) {
                    return Err(lowering_refusal(pc32, op));
                }
                self.computed = true;
                return Ok(());
            }
            _ => {}
        }
        Err(UnsupportedReason::Opcode {
            pc: pc32,
            op: format!("{op:?}")
                .chars()
                .take_while(|ch| *ch != ' ')
                .collect(),
        })
    }

    /// A guard may resume beside its read only while the region has written
    /// nothing but constants and guard results.
    const fn resumable_here(&self) -> bool {
        self.entry_path && !self.computed
    }

    fn clear_provenance(&mut self, register: u32) {
        if self.entry_path
            && let Some(slot) = self
                .provenance
                .get_mut(usize::try_from(register).unwrap_or(usize::MAX))
        {
            *slot = None;
        }
    }
}

/// Plans a region whose ops contain a forward conditional branch.
fn suffix_branch(
    function: u32,
    func: &ByteFunc,
    constants: &[Constant],
    start: usize,
    end: usize,
    goal: Goal,
) -> Result<RegionPlan, UnsupportedReason> {
    let replaces = func.ops.get(start..=end).is_some_and(|ops| {
        ops.iter().any(|op| {
            matches!(
                op,
                Op::Bin { .. } | Op::Un { .. } | Op::GetProp { .. } | Op::JumpIf { .. }
            )
        })
    });
    if !replaces {
        return Err(UnsupportedReason::NoRegion);
    }
    BranchPlanner::new(function, func, constants, start, end, goal).plan()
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
fn equality_load_source(op: &Op) -> Option<(u32, ValueSource)> {
    match *op {
        Op::GetName { dst, name } => Some((dst, ValueSource::Name(name))),
        Op::LoadArg { dst, index } => Some((dst, ValueSource::Argument(index))),
        _ => None,
    }
}

/// Spec: ECMA-262 §7.1.19 (`ToPropertyKey`) and §6.1.6.1.20 (`Number::toString`).
/// Exact `u32` numeric constants (`+0`, `-0`, and `1..=u32::MAX`) canonicalize
/// to their base-10 property key string without running script.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp
)]
pub(crate) fn canonical_number_key(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    if value == 0.0 {
        return Some("0".to_owned());
    }
    if value > 0.0 && value <= f64::from(u32::MAX) && value.fract() == 0.0 {
        let index = value as u32;
        if f64::from(index) == value {
            return Some(index.to_string());
        }
    }
    None
}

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
    use super::{
        Goal, UnsupportedReason, compile, extent, plan, suffix_branch, suffix_linear,
        value_live_in, value_region,
    };
    use crate::{Tier1Options, Tier1Path};
    use ae_js_bytecode::{
        BIN_ADD, BIN_DIV, BIN_EQ, BIN_GT, BIN_GTE, BIN_LT, BIN_LTE, BIN_MUL, BIN_NE, BIN_REM,
        BIN_SEQ, BIN_SHL, BIN_SNE, BIN_SUB, ByteFunc, CALL_METHOD, Constant, DECL_CONST,
        DECL_GLOBAL, DECL_LET, DECL_VAR, Op, UN_MINUS, WHEN_FALSY, WHEN_TRUTHY,
    };
    use ae_js_vm::jit::{Guard, StoreSite, ValueSource};

    fn make_func(ops: Vec<Op>, registers: u32, length: u32) -> ByteFunc {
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
            private_names: std::sync::Arc::new(Vec::new()),
            mapped_params: Vec::new(),
            non_simple_params: false,
        }
    }

    fn two_arg_add() -> ByteFunc {
        make_func(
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
        let planned = plan(0, &func, &[])?;
        assert_eq!(planned.region.start_pc, 0);
        assert_eq!(planned.region.return_pc, 3);
        assert_eq!(planned.region.return_register, 2);
        assert_eq!(planned.region.args, 2);
        assert_eq!(
            planned.region.guards,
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
        assert_eq!(planned.leaf.func.arg_count(), 2);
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
        let func = make_func(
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
        let func = make_func(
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
        let planned = plan(0, &func, &[])?;
        assert_eq!(planned.region.start_pc, 0);
        assert_eq!(planned.region.stores.len(), 1);
        assert_eq!(planned.region.stores[0].guard, 0);
        assert_eq!(planned.region.stores[0].pc, 0);
        assert_eq!(
            planned.region.guards[0],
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

    /// Runs a planned leaf with the documented integer ABI.
    fn run(plan: &super::RegionPlan, args: &[u64]) -> Result<u64, Box<dyn std::error::Error>> {
        let code = compile(plan)?;
        Ok(ae_codegen::execute(&code, args)?)
    }

    fn two_arg(op: u8) -> ByteFunc {
        make_func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadArg { dst: 1, index: 1 },
                Op::Bin {
                    dst: 2,
                    op,
                    left: 0,
                    right: 1,
                },
                Op::Return { src: 2 },
            ],
            3,
            2,
        )
    }

    /// `(a OP b) + b`: the comparison is consumed by `ToNumber`, so the leaf
    /// returns a number and the region is legal.
    fn two_arg_compare(op: u8) -> ByteFunc {
        make_func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadArg { dst: 1, index: 1 },
                Op::Bin {
                    dst: 2,
                    op,
                    left: 0,
                    right: 1,
                },
                Op::Bin {
                    dst: 3,
                    op: BIN_ADD,
                    left: 2,
                    right: 1,
                },
                Op::Return { src: 3 },
            ],
            4,
            2,
        )
    }

    #[test]
    fn every_comparison_lowers_to_a_zero_or_one() -> Result<(), Box<dyn std::error::Error>> {
        // `left - right` is `-1`, so every operator has a distinct answer.
        let cases = [
            (BIN_LT, 1_u64),
            (BIN_LTE, 1),
            (BIN_GT, 0),
            (BIN_GTE, 0),
            (BIN_EQ, 0),
            (BIN_NE, 1),
            (BIN_SEQ, 0),
            (BIN_SNE, 1),
        ];
        for (op, expected) in cases {
            let planned = plan(0, &two_arg_compare(op), &[])?;
            assert_eq!(planned.region.result, ae_js_vm::jit::LeafResult::Integer);
            // `compare(3, 4) + 4`.
            assert_eq!(run(&planned, &[3_u64, 4])?, expected + 4, "op {op}");
        }
        Ok(())
    }

    #[test]
    fn comparison_of_extremes_is_exact() -> Result<(), Box<dyn std::error::Error>> {
        let min = u64::from_ne_bytes(i64::from(i32::MIN).to_ne_bytes());
        let max = u64::try_from(i64::from(i32::MAX))?;
        let less = plan(0, &two_arg_compare(BIN_LT), &[])?;
        // The leaf adds the right operand, so subtract it back.
        assert_eq!(run(&less, &[min, max])? - max, 1);
        assert_eq!(run(&less, &[max, min])? - min, 0);
        assert_eq!(run(&less, &[min, min])? - min, 0);
        let less_equal = plan(0, &two_arg_compare(BIN_LTE), &[])?;
        assert_eq!(run(&less_equal, &[min, min])? - min, 1);
        assert_eq!(run(&less_equal, &[max, max])? - max, 1);
        Ok(())
    }

    #[test]
    fn constant_comparison_feeds_arithmetic() -> Result<(), Box<dyn std::error::Error>> {
        // `1 < 2` is a constant Boolean, but `+ 2` consumes its `ToNumber`
        // value, so the region returns the number 3.
        let func = make_func(
            vec![
                Op::LoadConst { dst: 0, idx: 0 },
                Op::LoadConst { dst: 1, idx: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_LT,
                    left: 0,
                    right: 1,
                },
                Op::Bin {
                    dst: 3,
                    op: BIN_ADD,
                    left: 2,
                    right: 1,
                },
                Op::Return { src: 3 },
            ],
            4,
            0,
        );
        let planned = plan(0, &func, &[Constant::Number(1.0), Constant::Number(2.0)])?;
        assert_eq!(run(&planned, &[])?, 3);

        // Returning the comparison itself keeps the Boolean result tag.
        let func = make_func(
            vec![
                Op::LoadConst { dst: 0, idx: 0 },
                Op::LoadConst { dst: 1, idx: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_LT,
                    left: 0,
                    right: 1,
                },
                Op::Return { src: 2 },
            ],
            3,
            0,
        );
        let planned = plan(0, &func, &[Constant::Number(1.0), Constant::Number(2.0)])?;
        assert_eq!(planned.region.result, ae_js_vm::jit::LeafResult::Boolean);
        assert_eq!(run(&planned, &[])?, 1);
        Ok(())
    }

    /// A diamond whose arms write different constants into register 2.
    fn diamond(op: u8, when: u8) -> ByteFunc {
        make_func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadArg { dst: 1, index: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_LT,
                    left: 0,
                    right: 1,
                },
                Op::JumpIf {
                    pc: 7,
                    src: 2,
                    when,
                },
                Op::LoadConst { dst: 4, idx: 0 },
                Op::Move { dst: 3, src: 4 },
                Op::Jump { pc: 9 },
                Op::LoadConst { dst: 5, idx: 1 },
                Op::Move { dst: 3, src: 5 },
                Op::Bin {
                    dst: 6,
                    op,
                    left: 3,
                    right: 1,
                },
                Op::Return { src: 6 },
            ],
            7,
            2,
        )
    }

    #[test]
    fn diamond_if_conversion_selects_the_taken_arm() -> Result<(), Box<dyn std::error::Error>> {
        let constants = [Constant::Number(10.0), Constant::Number(20.0)];
        for when in [WHEN_FALSY, WHEN_TRUTHY] {
            let func = diamond(BIN_ADD, when);
            let planned = plan(0, &func, &constants)?;
            assert_eq!(planned.region.start_pc, 0);
            assert_eq!(planned.region.return_pc, 10);
            // The two regimes pick opposite arms: the jump polarity is honoured.
            let (low, high) = if when == WHEN_FALSY {
                (10_u64, 20)
            } else {
                (20_u64, 10)
            };
            assert_eq!(run(&planned, &[1, 2])?, low + 2, "when {when}");
            assert_eq!(run(&planned, &[2, 1])?, high + 1, "when {when}");
        }
        Ok(())
    }

    /// Both arms compute a runtime value into the same register.
    fn runtime_diamond() -> ByteFunc {
        make_func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadArg { dst: 1, index: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_LT,
                    left: 0,
                    right: 1,
                },
                Op::JumpIf {
                    pc: 8,
                    src: 2,
                    when: WHEN_FALSY,
                },
                Op::Nop,
                Op::Bin {
                    dst: 4,
                    op: BIN_SUB,
                    left: 0,
                    right: 1,
                },
                Op::Move { dst: 3, src: 4 },
                Op::Jump { pc: 10 },
                Op::Bin {
                    dst: 5,
                    op: BIN_ADD,
                    left: 0,
                    right: 1,
                },
                Op::Move { dst: 3, src: 5 },
                Op::Bin {
                    dst: 6,
                    op: BIN_ADD,
                    left: 3,
                    right: 1,
                },
                Op::Return { src: 6 },
            ],
            7,
            2,
        )
    }

    #[test]
    fn diamond_arms_select_runtime_values() -> Result<(), Box<dyn std::error::Error>> {
        let planned = plan(0, &runtime_diamond(), &[])?;
        assert_eq!(planned.region.start_pc, 0);
        assert_eq!(planned.region.return_pc, 11);
        // `a < b ? (a - b) + b : (a + b) + b`.
        assert_eq!(run(&planned, &[2, 5])?, 2);
        assert_eq!(run(&planned, &[5, 2])?, 9);
        assert_eq!(run(&planned, &[3, 3])?, 9);
        Ok(())
    }

    #[test]
    fn float_diamond_selects_bit_patterns() -> Result<(), Box<dyn std::error::Error>> {
        // One arm is an integer constant and the other a binary64 constant:
        // both materialize as bits, and the selected value is the number.
        let constants = [Constant::Number(10.0), Constant::Number(1.5)];
        let func = diamond(BIN_ADD, WHEN_FALSY);
        let planned = plan(0, &func, &constants)?;
        assert_eq!(planned.region.result, ae_js_vm::jit::LeafResult::Float);
        // `a < b ? 10 : 1.5`, then `+ b`.
        assert_eq!(run(&planned, &[1, 2])?, 12.0_f64.to_bits());
        assert_eq!(run(&planned, &[2, 1])?, 2.5_f64.to_bits());
        Ok(())
    }

    #[test]
    fn one_sided_join_keeps_the_region_out() -> Result<(), UnsupportedReason> {
        // The then arm defines register 1; the else arm leaves it undefined.
        // At the join the value is poison, and the trailing add consumes it.
        let func = make_func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::JumpIf {
                    pc: 4,
                    src: 0,
                    when: WHEN_FALSY,
                },
                Op::LoadConst { dst: 1, idx: 0 },
                Op::Jump { pc: 5 },
                Op::LoadConst { dst: 2, idx: 1 },
                Op::Bin {
                    dst: 3,
                    op: BIN_ADD,
                    left: 1,
                    right: 2,
                },
                Op::Return { src: 3 },
            ],
            4,
            1,
        );
        let end = extent(&func, 0)?;
        let reason = suffix_branch(
            0,
            &func,
            &[Constant::Number(5.0), Constant::Number(6.0)],
            0,
            end,
            Goal::AnyResume,
        );
        assert!(reason.is_err(), "{reason:?}");
        Ok(())
    }

    #[test]
    fn backward_jump_is_not_a_region() {
        let mut func = two_arg_add();
        func.ops = vec![
            Op::Jump { pc: 0 },
            Op::LoadArg { dst: 0, index: 0 },
            Op::Return { src: 0 },
        ];
        let reason = plan(0, &func, &[]);
        assert!(
            matches!(reason, Err(UnsupportedReason::ControlFlow { pc: 0 })),
            "{reason:?}"
        );
    }

    #[test]
    fn branch_region_guards_are_entry_anchored() -> Result<(), UnsupportedReason> {
        let constants = [Constant::Number(10.0), Constant::Number(20.0)];
        let func = diamond(BIN_SUB, WHEN_FALSY);
        let planned = plan(0, &func, &constants)?;
        // Both operands of the compare are read before the branch, so their
        // guards sit at their reads on the entry path.
        assert_eq!(planned.region.guards.len(), 2);
        assert_eq!(planned.region.guards[0].pc, 0);
        assert_eq!(planned.region.guards[0].slots, Vec::new());
        assert_eq!(planned.region.guards[1].pc, 1);
        assert_eq!(
            planned.region.guards[1].slots,
            vec![ae_js_vm::jit::SnapshotSlot {
                register: 0,
                value: ae_js_vm::jit::SnapshotValue::Guard(0),
            }]
        );
        for (index, site) in planned.region.guards.iter().enumerate() {
            let Guard::Int32 {
                source: ValueSource::Argument(argument),
                ..
            } = site.guard
            else {
                return Err(UnsupportedReason::Lowering { pc: 2 });
            };
            assert_eq!(usize::try_from(argument).unwrap_or(usize::MAX), index);
        }
        Ok(())
    }

    #[test]
    fn anchored_guard_compiles_a_constant_after_a_computation()
    -> Result<(), Box<dyn std::error::Error>> {
        // `a / -1` needs `-1` computed before `a` is read. The linear safepoint
        // cannot describe that, so the guard is anchored at the region start.
        let func = make_func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadConst { dst: 1, idx: 0 },
                Op::Un {
                    dst: 2,
                    op: UN_MINUS,
                    src: 1,
                },
                Op::Bin {
                    dst: 3,
                    op: BIN_DIV,
                    left: 0,
                    right: 2,
                },
                Op::Return { src: 3 },
            ],
            4,
            1,
        );
        let planned = plan(0, &func, &[Constant::Number(1.0)])?;
        assert_eq!(planned.region.start_pc, 0);
        assert_eq!(planned.region.guards.len(), 1);
        assert_eq!(planned.region.guards[0].pc, 0);
        assert_eq!(planned.region.guards[0].slots, Vec::new());
        // The quotient is binary64: `INT_MIN / -1` is 2^31, not an int32.
        assert_eq!(planned.region.result, ae_js_vm::jit::LeafResult::Float);
        assert_eq!(run(&planned, &[7])?, (-7.0_f64).to_bits());
        assert_eq!(
            run(
                &planned,
                &[u64::from_ne_bytes(i64::from(i32::MIN).to_ne_bytes())]
            )?,
            2_147_483_648.0_f64.to_bits()
        );
        Ok(())
    }

    #[test]
    fn runtime_remainder_preserves_exact_int32_results() -> Result<(), Box<dyn std::error::Error>> {
        let planned = plan(0, &two_arg(BIN_REM), &[])?;
        assert_eq!(planned.region.args, 2);
        assert_eq!(planned.region.guards.len(), 2);
        assert_eq!(planned.region.result, ae_js_vm::jit::LeafResult::Float);
        let code = compile(&planned)?;
        let encode = |value: i32| u64::from_ne_bytes(i64::from(value).to_ne_bytes());
        let edges = [i32::MIN, i32::MIN + 1, -4, -3, -1, 0, 1, 2, 3, i32::MAX];
        for left in edges {
            for right in edges {
                let actual = ae_codegen::execute(&code, &[encode(left), encode(right)])?;
                let expected = f64::from(left) % f64::from(right);
                if expected.is_nan() {
                    assert!(f64::from_bits(actual).is_nan(), "{left} % {right}");
                } else {
                    assert_eq!(actual, expected.to_bits(), "{left} % {right}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn runtime_shift_is_a_typed_range_deopt() {
        let reason = plan(0, &two_arg(BIN_SHL), &[]);
        assert!(
            matches!(reason, Err(UnsupportedReason::IntegerRange { pc: 2 })),
            "{reason:?}"
        );
    }

    #[test]
    fn load_undef_strict_equality_folds_against_guard_domain_and_undefined()
    -> Result<(), Box<dyn std::error::Error>> {
        // `(x === undefined) + x` and the `!==`/`==`/`!=` forms: equality
        // against `undefined` is a known constant (ECMA-262 §7.2.15 strict,
        // §7.2.14 loose — undefined equals only undefined here, as no null
        // fact exists), so the `undefined` operand never materializes.
        for (op, tail) in [(BIN_SEQ, 41_u64), (BIN_SNE, 42), (BIN_EQ, 41), (BIN_NE, 42)] {
            let func = make_func(
                vec![
                    Op::LoadArg { dst: 0, index: 0 },
                    Op::LoadUndef { dst: 1 },
                    Op::Bin {
                        dst: 2,
                        op,
                        left: 0,
                        right: 1,
                    },
                    Op::Bin {
                        dst: 3,
                        op: BIN_ADD,
                        left: 2,
                        right: 0,
                    },
                    Op::Return { src: 3 },
                ],
                4,
                1,
            );
            let planned = plan(0, &func, &[])?;
            assert_eq!(run(&planned, &[41])?, tail, "op {op}");
        }
        // `undefined === undefined` is true.
        let func = make_func(
            vec![
                Op::LoadUndef { dst: 0 },
                Op::LoadUndef { dst: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_SEQ,
                    left: 0,
                    right: 1,
                },
                Op::LoadConst { dst: 3, idx: 0 },
                Op::Bin {
                    dst: 4,
                    op: BIN_ADD,
                    left: 2,
                    right: 3,
                },
                Op::Return { src: 4 },
            ],
            5,
            0,
        );
        let planned = plan(0, &func, &[Constant::Number(5.0)])?;
        assert_eq!(run(&planned, &[])?, 6);
        Ok(())
    }

    #[test]
    fn load_undef_return_publishes_the_undefined_result() -> Result<(), Box<dyn std::error::Error>>
    {
        // A bare `LoadUndef` reaching `Return` (the empty-function body)
        // publishes `LeafResult::Undefined`; the VM writes `undefined` into
        // the return register. Through a `Move` it is the same provenance.
        for ops in [
            vec![Op::LoadUndef { dst: 0 }, Op::Return { src: 0 }],
            vec![
                Op::LoadUndef { dst: 0 },
                Op::Move { dst: 1, src: 0 },
                Op::Return { src: 1 },
            ],
        ] {
            let registers = u32::try_from(ops.len())?;
            let func = make_func(ops, registers, 0);
            let planned = plan(0, &func, &[])?;
            assert_eq!(planned.region.result, ae_js_vm::jit::LeafResult::Undefined);
            assert!(
                planned.region.guards.is_empty(),
                "{:?}",
                planned.region.guards
            );
            assert_eq!(run(&planned, &[])?, 0);
        }
        Ok(())
    }

    #[test]
    fn load_undef_arithmetic_and_relational_are_typed_refusals() {
        // v1 does not fold `ToNumber(undefined)` (NaN) or relational
        // comparisons on `undefined`: the linear planner refuses with a
        // typed reason and Tier 0 computes the operation.
        for (op, integer) in [(BIN_ADD, true), (BIN_LT, false)] {
            let func = make_func(
                vec![
                    Op::LoadUndef { dst: 0 },
                    Op::LoadConst { dst: 1, idx: 0 },
                    Op::Bin {
                        dst: 2,
                        op,
                        left: 0,
                        right: 1,
                    },
                    Op::Return { src: 2 },
                ],
                3,
                0,
            );
            let reason = suffix_linear(0, &func, &[Constant::Number(1.0)], 0);
            if integer {
                assert!(
                    matches!(reason, Err(UnsupportedReason::IntegerRange { pc: 2 })),
                    "{reason:?}"
                );
            } else {
                assert!(
                    matches!(reason, Err(UnsupportedReason::Lowering { pc: 2 })),
                    "{reason:?}"
                );
            }
        }
    }

    #[test]
    fn load_undef_destination_out_of_range_is_typed() {
        let func = make_func(
            vec![Op::LoadUndef { dst: 99 }, Op::Return { src: 99 }],
            2,
            0,
        );
        let reason = suffix_linear(0, &func, &[], 0);
        assert!(
            matches!(
                reason,
                Err(UnsupportedReason::RegisterOutOfRange { register: 99, .. })
            ),
            "{reason:?}"
        );
    }

    // Spec: ECMA-262 §9.1.2.1 (`GetIdentifierReference`), §9.1.1.1.6
    // (`GetBindingValue`), §6.2.5.5 (`GetValue`). A `GetName` in the linear
    // planner mirrors `LoadArg`: an `Int32` guard on the binding at the
    // read's own `pc`, safepoint slots from provenance so far, and the
    // destination provenanced to the guard result.
    #[test]
    fn get_name_guards_a_binding_argument() -> Result<(), Box<dyn std::error::Error>> {
        let func = make_func(
            vec![
                Op::GetName { dst: 0, name: 0 },
                Op::LoadConst { dst: 1, idx: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_ADD,
                    left: 0,
                    right: 1,
                },
                Op::Return { src: 2 },
            ],
            3,
            0,
        );
        let planned = suffix_linear(
            0,
            &func,
            &[Constant::String("x".to_owned()), Constant::Number(1.0)],
            0,
        )?;
        assert_eq!(planned.region.start_pc, 0);
        assert_eq!(planned.region.return_pc, 3);
        assert_eq!(
            planned.region.guards,
            vec![ae_js_vm::jit::GuardSite {
                pc: 0,
                guard: Guard::Int32 {
                    source: ValueSource::Name(0),
                    arg: 0,
                },
                slots: Vec::new(),
            }]
        );
        assert_eq!(run(&planned, &[41])?, 42);
        Ok(())
    }

    #[test]
    fn get_name_guard_snapshots_prior_provenance() -> Result<(), Box<dyn std::error::Error>> {
        // The safepoint under the binding guard must carry register 0 as
        // `SnapshotValue::Boolean(true)`, so a bailout there rebuilds it
        // exactly instead of a stale frame slot.
        let func = make_func(
            vec![
                Op::LoadBool {
                    dst: 0,
                    value: true,
                },
                Op::GetName { dst: 1, name: 0 },
                Op::Bin {
                    dst: 2,
                    op: BIN_SEQ,
                    left: 1,
                    right: 0,
                },
                Op::Bin {
                    dst: 3,
                    op: BIN_ADD,
                    left: 2,
                    right: 1,
                },
                Op::Return { src: 3 },
            ],
            4,
            0,
        );
        let planned = plan(0, &func, &[Constant::String("x".to_owned())])?;
        assert_eq!(
            planned.region.guards.len(),
            1,
            "{:?}",
            planned.region.guards
        );
        assert_eq!(
            planned.region.guards[0].slots,
            vec![ae_js_vm::jit::SnapshotSlot {
                register: 0,
                value: ae_js_vm::jit::SnapshotValue::Boolean(true),
            }]
        );
        Ok(())
    }

    #[test]
    fn get_name_after_computation_is_a_typed_refusal() {
        // A computed register's provenance is `None`, so no safepoint under
        // a later binding guard could rebuild it: typed refusal.
        let func = make_func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadConst { dst: 1, idx: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_ADD,
                    left: 0,
                    right: 1,
                },
                Op::GetName { dst: 3, name: 0 },
                Op::Bin {
                    dst: 4,
                    op: BIN_ADD,
                    left: 2,
                    right: 3,
                },
                Op::Return { src: 4 },
            ],
            5,
            1,
        );
        let reason = suffix_linear(
            0,
            &func,
            &[Constant::String("x".to_owned()), Constant::Number(1.0)],
            0,
        );
        assert!(
            matches!(
                reason,
                Err(UnsupportedReason::GuardAfterComputation { pc: 3 })
            ),
            "{reason:?}"
        );
    }

    #[test]
    fn get_name_with_a_binding_write_is_a_typed_refusal() {
        // Any binding write anywhere in the slice invalidates the guard's
        // proof that the binding still holds the guarded value.
        for write in [
            Op::InitName { name: 0, src: 1 },
            Op::SetName { name: 0, src: 1 },
            Op::SetNameRef {
                name: 0,
                ref_obj: 1,
                src: 1,
            },
            Op::SetVarName { name: 0, src: 1 },
            Op::Declare { name: 0, kind: 1 },
        ] {
            let func = make_func(
                vec![
                    Op::GetName { dst: 0, name: 0 },
                    Op::LoadConst { dst: 1, idx: 1 },
                    write,
                    Op::Bin {
                        dst: 2,
                        op: BIN_ADD,
                        left: 0,
                        right: 1,
                    },
                    Op::Return { src: 2 },
                ],
                3,
                0,
            );
            let reason = suffix_linear(
                0,
                &func,
                &[Constant::String("x".to_owned()), Constant::Number(1.0)],
                0,
            );
            assert!(
                matches!(reason, Err(UnsupportedReason::Opcode { pc: 2, .. })),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn get_name_with_an_unresolvable_name_index_is_typed() {
        // The name must resolve to a constant string; an out-of-pool index
        // or a non-string constant is a typed refusal, never a panic on
        // untrusted bytecode.
        for name in [9_u32, 1] {
            let func = make_func(
                vec![
                    Op::GetName { dst: 0, name },
                    Op::LoadConst { dst: 1, idx: 1 },
                    Op::Bin {
                        dst: 2,
                        op: BIN_ADD,
                        left: 0,
                        right: 1,
                    },
                    Op::Return { src: 2 },
                ],
                3,
                0,
            );
            let reason = suffix_linear(
                0,
                &func,
                &[Constant::String("x".to_owned()), Constant::Number(1.0)],
                0,
            );
            assert!(
                matches!(reason, Err(UnsupportedReason::Opcode { pc: 0, .. })),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn get_name_destination_out_of_range_is_typed() {
        let func = make_func(
            vec![Op::GetName { dst: 99, name: 0 }, Op::Return { src: 99 }],
            2,
            0,
        );
        let reason = suffix_linear(0, &func, &[Constant::String("x".to_owned())], 0);
        assert!(
            matches!(
                reason,
                Err(UnsupportedReason::RegisterOutOfRange { register: 99, .. })
            ),
            "{reason:?}"
        );
    }

    #[test]
    fn pure_get_name_return_is_not_a_region() {
        // A bare load returning its own value must not fake native credit:
        // `computed_output` is false for a `GetName` result.
        let func = make_func(
            vec![Op::GetName { dst: 0, name: 0 }, Op::Return { src: 0 }],
            1,
            0,
        );
        let reason = suffix_linear(0, &func, &[Constant::String("x".to_owned())], 0);
        assert!(
            matches!(reason, Err(UnsupportedReason::NoRegion)),
            "{reason:?}"
        );
    }

    // The admitted declaration pair: one `DECL_LET`/`DECL_CONST` `Declare`
    // before the matching `InitName`, the initialized register returned
    // directly. The plan carries a `DeclareBinding` guard site anchored at
    // the region entry with no safepoint slots and one deferred store
    // against the `InitName` pc.
    #[test]
    fn declare_init_pair_plans_for_let_and_const() -> Result<(), UnsupportedReason> {
        for kind in [DECL_LET, DECL_CONST] {
            let func = make_func(
                vec![
                    Op::Declare { name: 0, kind },
                    Op::LoadConst { dst: 0, idx: 1 },
                    Op::LoadConst { dst: 1, idx: 2 },
                    Op::Bin {
                        dst: 2,
                        op: BIN_ADD,
                        left: 0,
                        right: 1,
                    },
                    Op::InitName { name: 0, src: 2 },
                    Op::Return { src: 2 },
                ],
                3,
                0,
            );
            let planned = suffix_linear(
                0,
                &func,
                &[
                    Constant::String("x".to_owned()),
                    Constant::Number(20.0),
                    Constant::Number(22.0),
                ],
                0,
            )?;
            let region = &planned.region;
            assert_eq!(region.start_pc, 0);
            assert_eq!(region.return_pc, 5);
            assert_eq!(region.return_register, 2);
            assert_eq!(
                region.guards,
                vec![ae_js_vm::jit::GuardSite {
                    pc: 0,
                    guard: Guard::DeclareBinding { name: 0, kind },
                    slots: Vec::new(),
                }],
                "kind {kind}"
            );
            assert_eq!(
                region.stores,
                vec![StoreSite { guard: 0, pc: 4 }],
                "kind {kind}"
            );
        }
        Ok(())
    }

    #[test]
    fn second_init_name_is_refused() {
        let func = make_func(
            vec![
                Op::Declare {
                    name: 0,
                    kind: DECL_LET,
                },
                Op::LoadConst { dst: 0, idx: 1 },
                Op::InitName { name: 0, src: 0 },
                Op::InitName { name: 0, src: 0 },
                Op::Return { src: 0 },
            ],
            1,
            0,
        );
        let reason = suffix_linear(
            0,
            &func,
            &[Constant::String("x".to_owned()), Constant::Number(20.0)],
            0,
        );
        assert!(
            matches!(reason, Err(UnsupportedReason::Opcode { pc: 3, .. })),
            "{reason:?}"
        );
    }

    #[test]
    fn same_name_get_name_is_refused_before_and_after_init() {
        let constants = [Constant::String("x".to_owned()), Constant::Number(20.0)];
        // Before the initialization the read observes the dead zone;
        // after it, a binding the commit has not created yet.
        for (ops, expected) in [
            (
                vec![
                    Op::Declare {
                        name: 0,
                        kind: DECL_LET,
                    },
                    Op::GetName { dst: 0, name: 0 },
                    Op::InitName { name: 0, src: 0 },
                    Op::Return { src: 0 },
                ],
                1,
            ),
            (
                vec![
                    Op::Declare {
                        name: 0,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 0, idx: 1 },
                    Op::InitName { name: 0, src: 0 },
                    Op::GetName { dst: 0, name: 0 },
                    Op::Return { src: 0 },
                ],
                3,
            ),
        ] {
            let func = make_func(ops, 1, 0);
            let reason = suffix_linear(0, &func, &constants, 0);
            assert!(
                matches!(reason, Err(UnsupportedReason::Opcode { pc, .. }) if pc == expected),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn enter_env_and_var_declare_are_refused_in_a_pair_slice() {
        let constants = [Constant::String("x".to_owned()), Constant::Number(20.0)];
        let func = make_func(
            vec![
                Op::EnterEnv,
                Op::Declare {
                    name: 0,
                    kind: DECL_LET,
                },
                Op::LoadConst { dst: 0, idx: 1 },
                Op::InitName { name: 0, src: 0 },
                Op::Return { src: 0 },
            ],
            1,
            0,
        );
        let reason = suffix_linear(0, &func, &constants, 0);
        assert!(
            matches!(reason, Err(UnsupportedReason::Opcode { pc: 0, .. })),
            "{reason:?}"
        );
        for kind in [DECL_VAR, DECL_GLOBAL] {
            let func = make_func(
                vec![
                    Op::Declare { name: 0, kind },
                    Op::LoadConst { dst: 0, idx: 1 },
                    Op::InitName { name: 0, src: 0 },
                    Op::Return { src: 0 },
                ],
                1,
                0,
            );
            let reason = suffix_linear(0, &func, &constants, 0);
            assert!(
                matches!(reason, Err(UnsupportedReason::Opcode { pc: 0, .. })),
                "kind {kind}: {reason:?}"
            );
        }
    }

    #[test]
    fn declare_pair_with_a_bad_name_index_is_typed() {
        // An out-of-pool name index on either half of the pair is a typed
        // refusal, never a panic on untrusted bytecode.
        let constants = [Constant::String("x".to_owned()), Constant::Number(20.0)];
        for (ops, expected) in [
            (
                vec![
                    Op::Declare {
                        name: 9,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 0, idx: 1 },
                    Op::InitName { name: 0, src: 0 },
                    Op::Return { src: 0 },
                ],
                0,
            ),
            (
                vec![
                    Op::Declare {
                        name: 0,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 0, idx: 1 },
                    Op::InitName { name: 9, src: 0 },
                    Op::Return { src: 0 },
                ],
                2,
            ),
        ] {
            let func = make_func(ops, 1, 0);
            let reason = suffix_linear(0, &func, &constants, 0);
            assert!(
                matches!(reason, Err(UnsupportedReason::Opcode { pc, .. }) if pc == expected),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn non_terminal_init_name_is_refused() {
        // The initialization must be the region's last kept op and its
        // source the returned register (the deferred-store gates).
        let constants = [
            Constant::String("x".to_owned()),
            Constant::Number(20.0),
            Constant::Number(22.0),
        ];
        for (ops, registers, expected) in [
            (
                vec![
                    Op::Declare {
                        name: 0,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 0, idx: 1 },
                    Op::InitName { name: 0, src: 0 },
                    Op::LoadConst { dst: 1, idx: 2 },
                    Op::Return { src: 1 },
                ],
                2,
                2,
            ),
            (
                vec![
                    Op::Declare {
                        name: 0,
                        kind: DECL_LET,
                    },
                    Op::LoadConst { dst: 0, idx: 1 },
                    Op::LoadConst { dst: 1, idx: 2 },
                    Op::InitName { name: 0, src: 0 },
                    Op::Return { src: 1 },
                ],
                2,
                3,
            ),
        ] {
            let func = make_func(ops, registers, 0);
            let reason = suffix_linear(0, &func, &constants, 0);
            assert!(
                matches!(reason, Err(UnsupportedReason::DeferredStore { pc }) if pc == expected),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn unpaired_declare_and_init_name_are_refused() {
        let constants = [Constant::String("x".to_owned()), Constant::Number(20.0)];
        let func = make_func(
            vec![
                Op::Declare {
                    name: 0,
                    kind: DECL_LET,
                },
                Op::LoadConst { dst: 0, idx: 1 },
                Op::Return { src: 0 },
            ],
            1,
            0,
        );
        let reason = suffix_linear(0, &func, &constants, 0);
        assert!(
            matches!(reason, Err(UnsupportedReason::Opcode { pc: 0, .. })),
            "{reason:?}"
        );
        let func = make_func(
            vec![
                Op::LoadConst { dst: 0, idx: 1 },
                Op::InitName { name: 0, src: 0 },
                Op::Return { src: 0 },
            ],
            1,
            0,
        );
        let reason = suffix_linear(0, &func, &constants, 0);
        assert!(
            matches!(reason, Err(UnsupportedReason::Opcode { pc: 1, .. })),
            "{reason:?}"
        );
    }

    // A read of any other binding keeps the landed `GetName` rule inside a
    // pair region, and every guard of the region is anchored at the entry:
    // a bailout resuming later would skip the deferred `Declare`.
    #[test]
    fn pair_region_reads_other_bindings_with_anchored_guards() -> Result<(), UnsupportedReason> {
        let func = make_func(
            vec![
                Op::Declare {
                    name: 0,
                    kind: DECL_LET,
                },
                Op::GetName { dst: 0, name: 3 },
                Op::LoadConst { dst: 1, idx: 1 },
                Op::Bin {
                    dst: 2,
                    op: BIN_ADD,
                    left: 0,
                    right: 1,
                },
                Op::InitName { name: 0, src: 2 },
                Op::Return { src: 2 },
            ],
            3,
            0,
        );
        let planned = suffix_linear(
            0,
            &func,
            &[
                Constant::String("x".to_owned()),
                Constant::Number(20.0),
                Constant::Number(22.0),
                Constant::String("y".to_owned()),
            ],
            0,
        )?;
        let region = &planned.region;
        assert!(
            region
                .guards
                .iter()
                .all(|site| site.pc == 0 && site.slots.is_empty()),
            "{:?}",
            region.guards
        );
        assert!(region.guards.iter().any(|site| matches!(
            site.guard,
            Guard::Int32 {
                source: ValueSource::Name(3),
                ..
            }
        )));
        assert!(region.guards.iter().any(|site| matches!(
            site.guard,
            Guard::DeclareBinding {
                name: 0,
                kind: DECL_LET
            }
        )));
        Ok(())
    }

    #[test]
    fn dead_load_undef_epilogue_is_not_a_region() {
        // The compiler appends `LoadUndef; Return` after explicit returns.
        // That unreachable tail must not plan as an undefined region.
        let func = make_func(
            vec![
                Op::LoadConst { dst: 0, idx: 0 },
                Op::Return { src: 0 },
                Op::LoadUndef { dst: 1 },
                Op::Return { src: 1 },
            ],
            2,
            0,
        );
        let reason = plan(0, &func, &[Constant::Number(1.0)]);
        assert!(
            matches!(reason, Err(UnsupportedReason::NoRegion)),
            "{reason:?}"
        );
    }

    #[test]
    fn guard_after_load_undef_snapshots_the_undefined_register()
    -> Result<(), Box<dyn std::error::Error>> {
        // The safepoint under the `LoadArg` guard must carry register 0 as
        // `SnapshotValue::Undefined`, so a bailout there rebuilds it as the
        // language value `undefined` instead of a stale frame slot.
        let func = make_func(
            vec![
                Op::LoadUndef { dst: 0 },
                Op::LoadArg { dst: 1, index: 0 },
                Op::Bin {
                    dst: 2,
                    op: BIN_SEQ,
                    left: 1,
                    right: 0,
                },
                Op::Bin {
                    dst: 3,
                    op: BIN_ADD,
                    left: 2,
                    right: 1,
                },
                Op::Return { src: 3 },
            ],
            4,
            1,
        );
        let planned = plan(0, &func, &[])?;
        assert_eq!(
            planned.region.guards.len(),
            1,
            "{:?}",
            planned.region.guards
        );
        assert_eq!(
            planned.region.guards[0].slots,
            vec![ae_js_vm::jit::SnapshotSlot {
                register: 0,
                value: ae_js_vm::jit::SnapshotValue::Undefined,
            }]
        );
        assert_eq!(run(&planned, &[41])?, 41);
        Ok(())
    }

    #[test]
    fn comparison_return_keeps_the_boolean_tag() -> Result<(), Box<dyn std::error::Error>> {
        let planned = plan(0, &two_arg(BIN_LT), &[])?;
        assert_eq!(planned.region.result, ae_js_vm::jit::LeafResult::Boolean);
        assert_eq!(run(&planned, &[1, 2])?, 1);
        assert_eq!(run(&planned, &[2, 1])?, 0);
        Ok(())
    }

    #[test]
    fn a_wide_integer_intermediate_is_not_chained() -> Result<(), Box<dyn std::error::Error>> {
        // `a * C` is an exact `i64` but not its own `f64` value once it passes
        // 2^53; chaining `+ 1` would round once where JavaScript rounds the
        // product first. The planner refuses the chain and starts at the add.
        let func = make_func(
            vec![
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadConst { dst: 1, idx: 0 },
                Op::Bin {
                    dst: 2,
                    op: BIN_MUL,
                    left: 0,
                    right: 1,
                },
                Op::LoadConst { dst: 3, idx: 1 },
                Op::Bin {
                    dst: 4,
                    op: BIN_ADD,
                    left: 2,
                    right: 3,
                },
                Op::Return { src: 4 },
            ],
            5,
            1,
        );
        let constants = [Constant::Number(1_000_000_007.0), Constant::Number(1.0)];
        let start = extent(&func, 0)?;
        assert!(matches!(
            suffix_branch(0, &func, &constants, 0, start, Goal::AnyResume),
            Err(UnsupportedReason::IntegerRange { pc: 4 })
        ));
        Ok(())
    }

    /// A method call's inline-computed argument: the call stays interpreted,
    /// but the leaf computes the argument while Tier 0 pushes it.
    fn method_call_tail() -> (ByteFunc, [Constant; 3]) {
        let func = make_func(
            vec![
                Op::ArgMark,
                Op::LoadConst { dst: 1, idx: 0 },
                Op::LoadConst { dst: 2, idx: 1 },
                Op::Bin {
                    dst: 3,
                    op: BIN_ADD,
                    left: 1,
                    right: 2,
                },
                Op::Arg { src: 3 },
                Op::LoadConst { dst: 4, idx: 2 },
                Op::Arg { src: 4 },
                Op::Call {
                    dst: 5,
                    callee: 0,
                    this_reg: 6,
                    mode: CALL_METHOD,
                },
                Op::Return { src: 5 },
            ],
            7,
            0,
        );
        let constants = [
            Constant::Number(1.0),
            Constant::Number(2.0),
            Constant::Number(3.0),
        ];
        (func, constants)
    }

    #[test]
    fn value_region_plans_a_computed_call_argument() -> Result<(), Box<dyn std::error::Error>> {
        // Phase 1 cannot plan: the method call is not inlinable and the
        // straight-line suffix refuses it. Phase 2 computes `1 + 2` with no
        // guards and resumes at the `Arg` that pushes it.
        let (func, constants) = method_call_tail();
        let planned = plan(0, &func, &constants)?;
        assert_eq!(planned.region.start_pc, 1);
        assert_eq!(planned.region.return_pc, 4);
        assert_eq!(planned.region.return_register, 3);
        assert!(
            planned.region.guards.is_empty(),
            "computed call arguments need no guards"
        );
        assert!(
            planned.region.stores.is_empty(),
            "a value region defers no stores"
        );
        assert_eq!(planned.region.args, 0);
        let code = compile(&planned)?;
        assert_eq!(ae_codegen::execute(&code, &[])?, 3);
        Ok(())
    }

    #[test]
    fn value_region_guards_a_binding_argument() -> Result<(), Box<dyn std::error::Error>> {
        // `x + 1` where `x` is a binding: starting at the `GetName` guards
        // the binding itself at entry. `plan` prefers the later start whose
        // register guard reads the value Tier 0 just loaded, so the
        // binding-guard shape is asserted through `value_region` directly.
        let func = make_func(
            vec![
                Op::ArgMark,
                Op::GetName { dst: 1, name: 0 },
                Op::LoadConst { dst: 2, idx: 0 },
                Op::Bin {
                    dst: 3,
                    op: BIN_ADD,
                    left: 1,
                    right: 2,
                },
                Op::Arg { src: 3 },
                Op::Call {
                    dst: 4,
                    callee: 0,
                    this_reg: 5,
                    mode: CALL_METHOD,
                },
                Op::Return { src: 4 },
            ],
            6,
            0,
        );
        let Some(live) = value_live_in(&func, Goal::AnyResume) else {
            return Err("a straight-line function settles liveness".into());
        };
        let planned = value_region(0, &func, &[Constant::Number(1.0)], 1, &live)?;
        assert_eq!(planned.region.start_pc, 1);
        assert_eq!(planned.region.return_pc, 4);
        assert_eq!(planned.region.return_register, 3);
        assert_eq!(planned.region.guards.len(), 1);
        assert!(matches!(
            planned.region.guards[0].guard,
            Guard::Int32 {
                source: ValueSource::Name(0),
                ..
            }
        ));
        // Every guard is anchored at the entry with an empty safepoint: a
        // failure replays the pure run from its start.
        assert_eq!(planned.region.guards[0].pc, 1);
        assert!(
            planned.region.guards[0].slots.is_empty(),
            "entry-anchored guards carry no safepoint"
        );
        // Across starts `plan` takes the later one: its register guard reads
        // the value Tier 0 just loaded instead of re-reading the binding.
        let planned = plan(0, &func, &[Constant::Number(1.0)])?;
        assert_eq!(planned.region.start_pc, 2);
        assert!(matches!(
            planned.region.guards[0].guard,
            Guard::Int32 {
                source: ValueSource::Register(1),
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn value_region_delivers_a_boolean_call_argument() -> Result<(), Box<dyn std::error::Error>> {
        let (mut func, constants) = method_call_tail();
        if let Some(Op::Bin { op, .. }) = func.ops.get_mut(3) {
            *op = BIN_SEQ;
        }
        let Some(live) = value_live_in(&func, Goal::AnyResume) else {
            return Err("a straight-line function settles liveness".into());
        };
        let planned = value_region(0, &func, &constants, 1, &live)?;
        assert_eq!(planned.region.result, ae_js_vm::jit::LeafResult::Boolean);
        assert_eq!(run(&planned, &[])?, 0);
        Ok(())
    }

    #[test]
    fn value_region_degrades_to_a_shorter_run() -> Result<(), Box<dyn std::error::Error>> {
        // Two independent computed values both live after the run: no single
        // resume carries both, so the planner takes the shorter run whose
        // one live-out Tier 0 still needs.
        let func = make_func(
            vec![
                Op::ArgMark,
                Op::LoadConst { dst: 1, idx: 0 },
                Op::LoadConst { dst: 2, idx: 1 },
                Op::Bin {
                    dst: 3,
                    op: BIN_ADD,
                    left: 1,
                    right: 2,
                },
                Op::LoadConst { dst: 4, idx: 2 },
                Op::Bin {
                    dst: 5,
                    op: BIN_MUL,
                    left: 3,
                    right: 4,
                },
                Op::Arg { src: 3 },
                Op::Arg { src: 5 },
                Op::Call {
                    dst: 6,
                    callee: 0,
                    this_reg: 7,
                    mode: CALL_METHOD,
                },
                Op::Return { src: 6 },
            ],
            8,
            0,
        );
        let constants = [
            Constant::Number(1.0),
            Constant::Number(2.0),
            Constant::Number(10.0),
        ];
        let planned = plan(0, &func, &constants)?;
        // `(1 + 2)` is the live-out at the second load; Tier 0 computes
        // `(r3 * 10)` itself after the resume.
        assert_eq!(planned.region.start_pc, 1);
        assert_eq!(planned.region.return_pc, 4);
        assert_eq!(planned.region.return_register, 3);
        let code = compile(&planned)?;
        assert_eq!(ae_codegen::execute(&code, &[])?, 3);
        Ok(())
    }

    #[test]
    fn only_the_last_definition_of_the_live_out_counts() {
        let mut ops = vec![
            Op::Bin {
                dst: 1,
                op: BIN_ADD,
                left: 2,
                right: 3,
            },
            Op::Move { dst: 4, src: 1 },
            Op::SetCompletion { src: 4 },
            Op::LoadCompletion { dst: 5 },
        ];
        assert!(super::computed_output(&ops, 5));
        ops.insert(1, Op::GetName { dst: 1, name: 0 });
        assert!(!super::computed_output(&ops, 5));
        ops.push(Op::LoadConst { dst: 5, idx: 0 });
        assert!(!super::computed_output(&ops, 5));
    }

    #[test]
    fn value_region_needs_a_value_op() -> Result<(), Box<dyn std::error::Error>> {
        // A run of bare loads computes nothing Tier 0 needs: no region.
        let func = make_func(
            vec![
                Op::ArgMark,
                Op::LoadConst { dst: 1, idx: 0 },
                Op::Arg { src: 1 },
                Op::Call {
                    dst: 2,
                    callee: 0,
                    this_reg: 3,
                    mode: CALL_METHOD,
                },
                Op::Return { src: 2 },
            ],
            4,
            0,
        );
        let Some(live) = value_live_in(&func, Goal::AnyResume) else {
            return Err("a straight-line function settles liveness".into());
        };
        for start in 0..func.ops.len() {
            assert!(
                matches!(
                    value_region(0, &func, &[Constant::Number(1.0)], start, &live),
                    Err(UnsupportedReason::NoRegion)
                ),
                "start {start} planned"
            );
        }
        Ok(())
    }

    #[test]
    fn value_region_computed_arguments_agree_with_the_interpreter()
    -> Result<(), Box<dyn std::error::Error>> {
        // End to end through the Tier 1 gate: the leaf computes both call
        // arguments' values where they are inline constants, Tier 0 performs
        // the method calls, and the completion is exactly the interpreter's.
        let harness = "var assert = { sameValue: function (a, b) { if (a !== b) { throw new Error('mismatch ' + a + ' ' + b); } } };\n";
        for (tail, value) in [
            ("assert.sameValue(1 + 2, 3);", "undefined"),
            ("var x = 40; assert.sameValue(x + 2, 42);", "undefined"),
        ] {
            let source = format!("{harness}{tail}");
            let run = crate::run(&source, Tier1Options::default())?;
            assert_eq!(run.path, Tier1Path::Compiled, "{source}");
            assert!(run.bailouts.is_empty(), "{source}: {:?}", run.bailouts);
            assert_eq!(run.outcome.value, value, "{source}");
        }
        Ok(())
    }
}
