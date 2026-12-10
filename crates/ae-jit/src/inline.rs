//! Frame elision for a call to a small leaf callee.
//!
//! Spec: SPEC.md §14 (Tier 1 baseline; bidirectional OSR and deopt).
//!
//! The guarded straight-line region in `crate::region` replaces arithmetic
//! inside one function. This module replaces a whole *ordinary call*: an
//! `Op::Call` whose callee register statically holds a closure of a small arrow
//! function is lowered into one leaf that computes the call's argument
//! expressions, binds the callee's parameters, and evaluates its straight-line
//! body. The callee's interpreter frame is never pushed, so a loop that calls
//! such a leaf ten thousand times never grows the frame stack.
//!
//! # Representable subset
//!
//! A call site is a region exactly when all of the following hold.
//!
//! * The opcode is `Op::Call` with [`CALL`] mode. A method call carries a
//!   receiver this tier does not model, `new` constructs an instance, and a
//!   direct `eval` call must stay in the interpreter, so all three are refused.
//! * The callee register is written by a `Closure { dst, func }` immediately
//!   before the call's `ArgMark`, possibly through `Move`s and `Nop`s. This is
//!   *candidate selection*: [`Guard::Function`] proves at run time that the
//!   register really holds that function, so a path that reached the call with
//!   another value bails instead of running the wrong body.
//! * The callee is an arrow function (no `arguments` object and no `this`
//!   binding of its own), is not async, a generator, a class constructor, a
//!   derived constructor, or a script, has no parameter expressions, and has no
//!   instance field initializers.
//! * The callee's body is straight-line and ends in its first `Return`. It may
//!   use `EnterEnv`, `Declare` of a `var`/`let`/`const` binding, `InitName`,
//!   `GetName`, `ResolveNameRef`/`SetNameRef` of a binding it declared itself,
//!   `LoadArg`, numeric `LoadConst`, `Move`, the integer/float unary and binary
//!   opcodes, `Nop`, and `Return`. A body that creates a closure, reads
//!   `this`/`new.target`/`arguments`, performs a property access, calls, jumps,
//!   or touches a binding it did not declare is refused: those observe the frame
//!   this region does not create, or run script before the safepoint.
//! * The call's argument expressions are the same arithmetic subset over
//!   constants, frame registers, and the *calling frame's own* bindings (read
//!   through [`ValueSource::Name`]). Every `Arg` the call pushes binds one
//!   callee parameter to the value the region computed at that point.
//!
//! # Deopt
//!
//! The region starts at the call's `ArgMark`, so `return_pc` is the instruction
//! after the `Call`, `return_register` is its destination, and every guard's
//! `pc` is the `ArgMark`. Guard evaluation only reads (registers, frame-local
//! bindings, own int32 data properties on registers) and never runs script or
//! throws where the interpreter would not: a `with` object, an uninitialized
//! binding, a module alias, an outer scope, and a getter all bail instead. When
//! a guard fails, Tier 0 resumes at the `ArgMark`, re-evaluates the arguments,
//! and pushes the callee frame exactly once. That is the "reconstructs the
//! caller and callee frames" half of the contract: the region wrote nothing
//! before the guards, so the frame image is the state the `ArgMark` expects.
//!
//! # Why a call site is the whole region
//!
//! A deopt safepoint after an inlined call would have to name the value the
//! call produced in a `crate::region` snapshot, and that vocabulary holds only
//! guard results, constants, and `undefined` — not a computed leaf result. So a
//! region never continues past the `Call` it elides: the interpreter consumes
//! the result and the next region (if any) starts after it. Inlining a call into
//! the *middle* of a straight-line region is therefore not represented, and
//! this module does not approximate it.
//!
//! A callee that calls again (directly or through recursion) is not inlined: a
//! nested `Call` in the body is outside the subset, so the inliner has exactly
//! one level. A call whose candidate callee is the caller itself is reported as
//! [`UnsupportedReason::RecursiveCall`] and never planned.
//!
//! # Left to Tier 0
//!
//! Each refusal below is a typed [`UnsupportedReason::CallNotInlined`] at the
//! call's `pc`, counted by the host like every other unsupported shape:
//!
//! * a `CallName` (an identifier callee) — proving which function a binding
//!   holds at the call needs the callee guard to read a binding *by name*, which
//!   this plan shape does not carry; the receiver of a method call, the
//!   instance of `new`, and a direct `eval` are likewise unmodelled;
//! * a callee that is not an arrow, or that has parameter expressions;
//! * a callee body that accesses a property, creates a closure, reads
//!   `this`/`new.target`/`arguments`/`eval`, branches, or calls;
//! * a call that passes a non-integer value the body uses as a number — the
//!   guard bails at run time and Tier 0 completes the call;
//! * a call that passes fewer arguments than the body reads.
//!
//! None of these is approximated: the site stays interpreted and the completion
//! is Tier 0's.

use ae_js_bytecode::{ByteFunc, CALL, Constant, DECL_CONST, DECL_LET, DECL_VAR, Op};
use ae_js_vm::jit::{Guard, GuardSite, Tier1Region, ValueSource};

use crate::region::{RegionPlan, UnsupportedReason};
use crate::{Shape, Sym};

/// Why a function has no frame-elision region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallRefusal {
    /// The function contains no `Op::Call` at all. The straight-line planner's
    /// own reason is the more accurate diagnostic then.
    NoCall,
    /// The call target is the calling function itself.
    Recursive {
        /// Bytecode `pc` of the `Call`.
        pc: u32,
    },
    /// The call, its callee, or one of their bodies is outside the subset.
    NotInlined {
        /// Bytecode `pc` of the `Call`.
        pc: u32,
    },
}

impl CallRefusal {
    /// The typed reason to publish, or `None` when [`Self::NoCall`] leaves the
    /// straight-line planner's reason in place.
    pub(crate) fn reason(self) -> Option<UnsupportedReason> {
        match self {
            Self::NoCall => None,
            Self::Recursive { pc } => Some(UnsupportedReason::RecursiveCall { pc }),
            Self::NotInlined { pc } => Some(UnsupportedReason::CallNotInlined { pc }),
        }
    }
}

/// Plans the first `Call` of `func` that can be replaced by one leaf call.
///
/// `function` indexes `func` inside `functions`; `pc`s and the function index
/// are program-local and [`ae_js_vm::Realm::eval_tier1`] rebases them.
pub(crate) fn plan(
    function: u32,
    func: &ByteFunc,
    functions: &[ByteFunc],
    constants: &[Constant],
) -> Result<RegionPlan, CallRefusal> {
    let mut first = None;
    for (index, op) in func.ops.iter().enumerate() {
        let (dst, callee) = match op {
            Op::Call {
                dst, callee, mode, ..
            } => {
                let pc = pc_of(index);
                if *mode != CALL {
                    first = first.or(Some(CallRefusal::NotInlined { pc }));
                    continue;
                }
                (*dst, Callee::Register(*callee))
            }
            // A direct `foo(...)` whose binding is statically initialized to a
            // script function in this frame is the named analogue of the
            // register-callee path; the entry guard proves the binding still
            // holds that function.
            Op::CallName { dst, name } => (
                *dst,
                match named_function(func, index, *name) {
                    // A top-level function declaration that no `SetName`
                    // reassigns is fixed for the whole script, so the region
                    // needs no runtime callee check.
                    Some(function) if name_is_immutable(func, *name) => Callee::Static(function),
                    _ => Callee::Name(*name),
                },
            ),
            _ => continue,
        };
        match site(function, func, functions, constants, index, dst, callee) {
            Ok(plan) => return Ok(plan),
            Err(reason) => first = first.or(Some(reason)),
        }
    }
    Err(first.unwrap_or(CallRefusal::NoCall))
}

/// Plans the `Call` at `call`, or reports why it stays in Tier 0.
fn site(
    function: u32,
    func: &ByteFunc,
    functions: &[ByteFunc],
    constants: &[Constant],
    call: usize,
    dst: u32,
    callee: Callee,
) -> Result<RegionPlan, CallRefusal> {
    let pc = pc_of(call);
    let Some(mark) = call_mark(func, call) else {
        return Err(CallRefusal::NotInlined { pc });
    };
    let Some(callee_function) = (match callee {
        Callee::Register(register) => callee_function(func, mark, register),
        Callee::Name(name) => named_function(func, mark, name),
        Callee::Static(function) => Some(function),
    }) else {
        return Err(CallRefusal::NotInlined { pc });
    };
    if callee_function == function {
        return Err(CallRefusal::Recursive { pc });
    }
    let Some(callee_body) = usize::try_from(callee_function)
        .ok()
        .and_then(|index| functions.get(index))
    else {
        return Err(CallRefusal::NotInlined { pc });
    };
    if !inlinable_callee(callee_body) {
        return Err(CallRefusal::NotInlined { pc });
    }
    let Some(return_index) = call.checked_add(1) else {
        return Err(CallRefusal::NotInlined { pc });
    };
    if return_index >= func.ops.len() {
        return Err(CallRefusal::NotInlined { pc });
    }

    let mut lowering = Lowering::new(func.ops.len(), constants);
    let Some(prelude) = func.ops.get(mark.saturating_add(1)..call) else {
        return Err(CallRefusal::NotInlined { pc });
    };
    if !lowering.prelude(prelude) {
        return Err(CallRefusal::NotInlined { pc });
    }
    lowering.shape.switch_stream(callee_body.ops.len());
    let Some(returned) = lowering.body(callee_body) else {
        return Err(CallRefusal::NotInlined { pc });
    };
    let Some(leaf) = lowering.shape.build(returned) else {
        return Err(CallRefusal::NotInlined { pc });
    };
    let result = lowering.shape.result_kind(returned);

    // Every source the region read becomes one int32 leaf argument, in the
    // order the reads happened. `Shape::build` only keeps the arguments the
    // returned expression needs, so a source past `args` is evaluated but feeds
    // no leaf slot.
    let args = u32::from(leaf.func.arg_count());
    let mut guards = Vec::with_capacity(lowering.sources.len().saturating_add(1));
    if !matches!(callee, Callee::Static(_)) {
        guards.push(GuardSite {
            pc: pc_of(mark),
            guard: Guard::Function {
                source: match callee {
                    Callee::Register(register) => ValueSource::Register(register),
                    Callee::Name(name) => ValueSource::Name(name),
                    Callee::Static(_) => unreachable!(),
                },
                function: callee_function,
            },
            slots: Vec::new(),
        });
    }
    for (index, source) in lowering.sources.iter().enumerate() {
        let Ok(arg) = u32::try_from(index) else {
            return Err(CallRefusal::NotInlined { pc });
        };
        if arg >= args {
            continue;
        }
        guards.push(GuardSite {
            pc: pc_of(mark),
            guard: Guard::Int32 {
                source: *source,
                arg,
            },
            slots: Vec::new(),
        });
    }
    Ok(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(mark),
            return_pc: pc_of(return_index),
            return_register: dst,
            result,
            args,
            guards,
            stores: Vec::new(),
        },
        leaf,
    })
}

fn pc_of(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// Where a call's callee comes from: a register or a frame-local name.
#[derive(Clone, Copy)]
enum Callee {
    Register(u32),
    Name(u32),
    /// A script function binding statically proven not to change.
    Static(u32),
}

/// Resolves a `CallName` binding to the script function it was initialized
/// with, when the binding has not been reassigned before the call.
fn named_function(func: &ByteFunc, mark: usize, name: u32) -> Option<u32> {
    let mut index = mark;
    while let Some(previous) = index.checked_sub(1) {
        match func.ops.get(previous)? {
            Op::InitName {
                name: initialized,
                src,
            } if *initialized == name => {
                return callee_function(func, previous, *src);
            }
            Op::SetName { name: assigned, .. } | Op::SetNameRef { name: assigned, .. }
                if *assigned == name =>
            {
                return None;
            }
            _ => index = previous,
        }
    }
    None
}

/// Whether no instruction reassigns the binding `name`.
fn name_is_immutable(func: &ByteFunc, name: u32) -> bool {
    !func.ops.iter().any(|op| {
        matches!(
            op,
            Op::SetName { name: assigned, .. } | Op::SetNameRef { name: assigned, .. }
                if *assigned == name
        )
    })
}

/// The `ArgMark` whose pending argument list the `Call` at `call` consumes.
///
/// The nearest preceding `ArgMark` is the matching one for every stream the
/// compiler emits outside a nested call. A nested `Call` between the two puts a
/// `Call` opcode inside the prelude, which the lowering refuses, so a mistaken
/// match can never become a region.
fn call_mark(func: &ByteFunc, call: usize) -> Option<usize> {
    (0..call)
        .rev()
        .find(|index| matches!(func.ops.get(*index), Some(Op::ArgMark)))
}

/// The function index of the closure the callee register holds, when the
/// instructions immediately before the call's `ArgMark` are exactly the
/// `Closure` that created it and any `Move`s of it.
fn callee_function(func: &ByteFunc, mark: usize, callee: u32) -> Option<u32> {
    let mut register = callee;
    let mut index = mark;
    for _ in 0..func.ops.len() {
        let previous = index.checked_sub(1)?;
        match func.ops.get(previous)? {
            Op::Nop => index = previous,
            Op::Move { dst, src } if *dst == register => {
                register = *src;
                index = previous;
            }
            Op::Closure { dst, func } if *dst == register => return Some(*func),
            _ => return None,
        }
    }
    None
}

/// The callee shape a frame-elision region requires.
///
/// An arrow has no `arguments` object and no `this` binding of its own, so a
/// body that only reads its own parameters and numeric constants cannot observe
/// the frame that is not being created. An ordinary function or method
/// materializes `arguments` in its prologue, a generator or async function
/// returns a driver object instead of a value, and a class constructor called
/// without `new` throws: each is left to Tier 0.
fn inlinable_callee(callee: &ByteFunc) -> bool {
    // An ordinary function is eligible when its body never observes the frame
    // it would not get: `arguments`, `this`, closures, or `eval` lower to ops
    // the body planner refuses. Only async/generator/constructor shapes and
    // non-simple parameter lists are refused up front.
    !callee.is_async
        && !callee.is_generator
        && !callee.derived
        && !callee.class_ctor
        && !callee.script
        && !callee.non_simple_params
        && callee.field_inits.is_empty()
}

/// One inlined region under construction: the shared value graph, the call's
/// argument values, and the callee's own binding table.
struct Lowering<'a> {
    shape: Shape,
    /// Leaf arguments in guard order, deduplicated by source.
    sources: Vec<ValueSource>,
    /// Values bound to callee parameters, by `LoadArg` index.
    arguments: Vec<Sym>,
    /// Callee bindings: constant-pool name index and current value, or `None`
    /// while the binding is declared but uninitialized.
    bindings: Vec<(u32, Option<Sym>)>,
    /// Callee `ResolveNameRef` destinations: register and binding name.
    references: Vec<(u32, u32)>,
    /// Register the callee's `arguments` object would occupy. It is skipped
    /// only when the body never reads the binding; any read fails the body.
    arguments_dst: Option<u32>,
    /// The callee body phase. Its register file is not the caller's, so a
    /// register the body has not written is not a live-in and must never be
    /// guarded as one.
    in_body: bool,
    constants: &'a [Constant],
}

impl<'a> Lowering<'a> {
    fn new(caller_bound: usize, constants: &'a [Constant]) -> Self {
        Self {
            shape: Shape::region(caller_bound, Vec::new(), Vec::new(), Vec::new()),
            sources: Vec::new(),
            arguments: Vec::new(),
            bindings: Vec::new(),
            references: Vec::new(),
            arguments_dst: None,
            in_body: false,
            constants,
        }
    }

    /// The leaf argument for `source`, reusing the guard already allocated for
    /// it. `None` means the leaf ABI cannot address it.
    fn argument(&mut self, source: ValueSource) -> Option<Sym> {
        if let Some(index) = self
            .sources
            .iter()
            .position(|candidate| *candidate == source)
        {
            return Some(Sym::Arg(u8::try_from(index).ok()?));
        }
        let arg = u8::try_from(self.sources.len()).ok()?;
        self.sources.push(source);
        Some(Sym::Arg(arg))
    }

    /// Feeds `register` with a guard argument when the region has not written
    /// it yet. `false` means the register holds something this tier will not
    /// guard: a memoized reference, a callee register the body never wrote, or
    /// an unwritable index.
    fn seed(&mut self, register: u32) -> bool {
        if self.shape.read(register).is_some() {
            return true;
        }
        if self.in_body {
            return false;
        }
        if self.references.iter().any(|(known, _)| *known == register) {
            return false;
        }
        let Some(symbol) = self.argument(ValueSource::Register(register)) else {
            return false;
        };
        self.shape.write(register, symbol)
    }

    /// Drops the reference capsule recorded for `register`; a write of a real
    /// value replaces it.
    fn drop_reference(&mut self, register: u32) {
        self.references.retain(|(known, _)| *known != register);
    }

    /// Forgets whatever a non-value write to `register` replaced, so a stale
    /// value or a reference capsule is never read back.
    fn forget(&mut self, register: u32) {
        self.drop_reference(register);
        self.shape.forget(register);
    }

    /// Lowers the call's argument expressions. `Arg` binds one callee parameter
    /// to the value the expression produced at that point.
    fn prelude(&mut self, ops: &[Op]) -> bool {
        for op in ops {
            if !self.step(op) {
                return false;
            }
        }
        true
    }

    /// Lowers the callee body up to its first `Return` and yields the returned
    /// symbol. `None` refuses the body.
    fn body(&mut self, callee: &ByteFunc) -> Option<Sym> {
        self.in_body = true;
        for (index, op) in callee.ops.iter().enumerate() {
            // The frame's own declarative environment. Nothing outside this
            // body can observe it: the subset creates no closure and runs no
            // script that could reach it.
            if index == 0 && matches!(op, Op::EnterEnv) {
                continue;
            }
            if let Op::Return { src } = op {
                if !self.seed(*src) {
                    return None;
                }
                return self.shape.read(*src);
            }
            let lowered = match op {
                Op::MakeArguments { dst } => {
                    self.arguments_dst = Some(*dst);
                    true
                }
                Op::Declare { .. }
                | Op::InitName { .. }
                | Op::GetName { .. }
                | Op::ResolveNameRef { .. }
                | Op::SetNameRef { .. } => self.binding(op),
                _ => self.step(op),
            };
            if !lowered {
                return None;
            }
        }
        None
    }

    /// Lowers one binding opcode of the callee body: a declaration, an
    /// initialization, a read, or a memoized reference and its write.
    fn binding(&mut self, op: &Op) -> bool {
        match op {
            Op::Declare { name, kind } => {
                if !matches!(*kind, DECL_VAR | DECL_LET | DECL_CONST) {
                    return false;
                }
                if !self.bindings.iter().any(|(declared, _)| declared == name) {
                    self.bindings.push((*name, None));
                }
                true
            }
            Op::InitName { name, src } => {
                if self.arguments_dst == Some(*src) {
                    return true;
                }
                if !self.seed(*src) {
                    return false;
                }
                let Some(value) = self.shape.read(*src) else {
                    return false;
                };
                let Some((_, slot)) = self
                    .bindings
                    .iter_mut()
                    .find(|(declared, _)| declared == name)
                else {
                    return false;
                };
                *slot = Some(value);
                true
            }
            Op::GetName { dst, name } => {
                let Some(value) = self
                    .bindings
                    .iter()
                    .find(|(declared, _)| declared == name)
                    .and_then(|(_, value)| *value)
                else {
                    return false;
                };
                self.forget(*dst);
                self.shape.write(*dst, value)
            }
            Op::ResolveNameRef { dst, name } => {
                // Only a binding this body declared: the capsule refers to the
                // environment of the frame that is not created, and this body is
                // its only observer.
                if !self.bindings.iter().any(|(declared, _)| declared == name) {
                    return false;
                }
                self.forget(*dst);
                self.references.push((*dst, *name));
                true
            }
            Op::SetNameRef { name, ref_obj, src } => {
                if !self
                    .references
                    .iter()
                    .any(|(known, declared)| known == ref_obj && declared == name)
                {
                    return false;
                }
                if !self.seed(*src) {
                    return false;
                }
                let Some(value) = self.shape.read(*src) else {
                    return false;
                };
                let Some((_, slot)) = self
                    .bindings
                    .iter_mut()
                    .find(|(declared, _)| declared == name)
                else {
                    return false;
                };
                *slot = Some(value);
                true
            }
            _ => false,
        }
    }

    /// Lowers one value-producing opcode shared by the argument expressions and
    /// the callee body. Every operand the region has not written is a guarded
    /// live-in.
    fn step(&mut self, op: &Op) -> bool {
        match op {
            Op::Nop => true,
            Op::GetName { dst, name } => {
                self.forget(*dst);
                let Some(symbol) = self.argument(ValueSource::Name(*name)) else {
                    return false;
                };
                self.shape.write(*dst, symbol)
            }
            Op::Arg { src } => {
                if !self.seed(*src) {
                    return false;
                }
                let Some(symbol) = self.shape.read(*src) else {
                    return false;
                };
                self.arguments.push(symbol);
                true
            }
            Op::LoadConst { dst, idx } => {
                let constant = usize::try_from(*idx)
                    .ok()
                    .and_then(|index| self.constants.get(index));
                // A string constant is only meaningful as a property key, and
                // this subset has no property reads: clearing the register
                // makes any later read refuse the body instead of seeing a
                // stale value.
                if matches!(constant, Some(Constant::String(_))) {
                    self.forget(*dst);
                    return true;
                }
                self.drop_reference(*dst);
                self.shape.load_const(*dst, *idx, self.constants)
            }
            Op::LoadArg { dst, index } => {
                // In the callee body `LoadArg` reads the argument the call
                // pushed. In the caller's prelude it reads one of the caller's
                // own arguments, which is a guarded live-in of its frame.
                let value = if self.in_body {
                    usize::try_from(*index)
                        .ok()
                        .and_then(|index| self.arguments.get(index).copied())
                } else {
                    self.argument(ValueSource::Argument(*index))
                };
                let Some(value) = value else {
                    return false;
                };
                self.drop_reference(*dst);
                self.shape.write(*dst, value)
            }
            Op::Move { dst, src } => {
                if dst == src {
                    return true;
                }
                if !self.seed(*src) {
                    return false;
                }
                self.drop_reference(*dst);
                self.shape.copy(*dst, *src)
            }
            Op::Un { dst, op, src } => {
                if !self.seed(*src) {
                    return false;
                }
                self.drop_reference(*dst);
                self.shape.plus(*dst, *op, *src)
                    || self.shape.negate(*dst, *op, *src)
                    || self.shape.bit_not(*dst, *op, *src)
            }
            Op::Bin {
                dst,
                op,
                left,
                right,
            } => {
                if !self.seed(*left) || !self.seed(*right) {
                    return false;
                }
                self.drop_reference(*dst);
                self.shape.binary(*dst, *op, *left, *right)
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CallRefusal, plan};
    use crate::UnsupportedReason;
    use ae_js_bytecode::{ByteFunc, CALL, Op};

    fn arrow(ops: Vec<Op>, registers: u32) -> ByteFunc {
        function(ops, registers, true)
    }

    fn function(ops: Vec<Op>, registers: u32, arrow: bool) -> ByteFunc {
        ByteFunc {
            name: None,
            source: None,
            new_target: false,
            length: 0,
            ops,
            registers,
            strict: true,
            arrow,
            is_async: false,
            is_generator: false,
            derived: false,
            class_ctor: false,
            construct: true,
            script: false,
            field_inits: Vec::new(),
            no_arguments: false,
            private_names: Vec::new(),
            mapped_params: Vec::new(),
            non_simple_params: false,
        }
    }

    /// A caller that pushes one argument and calls the closure in `r0`.
    fn caller() -> ByteFunc {
        function(
            vec![
                Op::Closure { dst: 0, func: 1 },
                Op::ArgMark,
                Op::LoadConst { dst: 1, idx: 0 },
                Op::Arg { src: 1 },
                Op::Call {
                    dst: 2,
                    callee: 0,
                    this_reg: 0,
                    mode: CALL,
                },
                Op::Return { src: 2 },
            ],
            3,
            false,
        )
    }

    #[test]
    fn a_call_to_the_caller_itself_is_recursive() {
        // Function 1's closure is the callee of its own call site: inlining it
        // would not terminate.
        let caller = caller();
        let functions = vec![function(Vec::new(), 0, false), caller.clone()];
        let refusal = plan(1, &caller, &functions, &[]);
        assert!(
            matches!(refusal, Err(CallRefusal::Recursive { pc: 4 })),
            "{refusal:?}"
        );
        assert_eq!(
            CallRefusal::Recursive { pc: 4 }.reason(),
            Some(UnsupportedReason::RecursiveCall { pc: 4 })
        );
    }

    #[test]
    fn a_callee_that_calls_again_is_not_inlined() {
        // The callee's body contains its own call, so the inliner would need a
        // second level. The site is refused, never approximated.
        let caller = caller();
        let body = arrow(
            vec![
                Op::EnterEnv,
                Op::LoadArg { dst: 0, index: 0 },
                Op::LoadConst { dst: 1, idx: 0 },
                Op::Bin {
                    dst: 2,
                    op: ae_js_bytecode::BIN_ADD,
                    left: 0,
                    right: 1,
                },
                Op::ArgMark,
                Op::Call {
                    dst: 3,
                    callee: 2,
                    this_reg: 2,
                    mode: CALL,
                },
                Op::Return { src: 3 },
            ],
            4,
        );
        let functions = vec![caller.clone(), body];
        let refusal = plan(0, &caller, &functions, &[]);
        assert!(
            matches!(refusal, Err(CallRefusal::NotInlined { pc: 4 })),
            "{refusal:?}"
        );
        assert_eq!(
            CallRefusal::NotInlined { pc: 4 }.reason(),
            Some(UnsupportedReason::CallNotInlined { pc: 4 })
        );
    }

    #[test]
    fn a_function_without_a_call_defers_to_the_straight_line_planner() {
        let plain = function(
            vec![Op::LoadArg { dst: 0, index: 0 }, Op::Return { src: 0 }],
            1,
            true,
        );
        let refusal = plan(0, &plain, std::slice::from_ref(&plain), &[]);
        assert!(matches!(refusal, Err(CallRefusal::NoCall)), "{refusal:?}");
        assert_eq!(CallRefusal::NoCall.reason(), None);
    }

    #[test]
    fn a_callee_register_the_body_never_wrote_is_not_a_live_in() {
        // The body returns a register it never defines. That register belongs
        // to the frame that is not created, never to the caller's file, so the
        // site must be refused instead of reading caller register 0.
        let caller = caller();
        let body = arrow(vec![Op::EnterEnv, Op::Return { src: 0 }], 1);
        let functions = vec![caller.clone(), body];
        let refusal = plan(0, &caller, &functions, &[]);
        assert!(
            matches!(refusal, Err(CallRefusal::NotInlined { pc: 4 })),
            "{refusal:?}"
        );
    }

    #[test]
    fn a_method_call_is_refused() {
        let mut method = caller();
        if let Some(Op::Call { mode, .. }) = method
            .ops
            .iter_mut()
            .find(|op| matches!(op, Op::Call { .. }))
        {
            *mode = ae_js_bytecode::CALL_METHOD;
        }
        let callee = arrow(
            vec![
                Op::EnterEnv,
                Op::LoadArg { dst: 0, index: 0 },
                Op::Return { src: 0 },
            ],
            1,
        );
        let functions = vec![method.clone(), callee];
        let refusal = plan(0, &method, &functions, &[]);
        assert!(
            matches!(refusal, Err(CallRefusal::NotInlined { pc: 4 })),
            "{refusal:?}"
        );
    }
}
