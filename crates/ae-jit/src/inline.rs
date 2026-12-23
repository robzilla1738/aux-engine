//! Guarded frame elision for all compiled tiers (SPEC.md §14).
//!
//! Spec: ECMA-262 §13.3.6.2 (`EvaluateCall`), §13.3.8.1 (`ArgumentListEvaluation`)
//! and §10.2.11 (`FunctionDeclarationInstantiation`).
//!
//! A closure, function declaration, or assignment supplies a candidate only.
//! The live callee must match its linked bytecode function on every entry.
//! Only ordinary and arrow functions with simple parameters and straight-line
//! bodies qualify. Reads of `this`, `arguments`, captures, nested calls, direct
//! eval, and construction stay in Tier 0.
//!
//! The caller's inputs retain their provenance through parameter binding,
//! local copies, and moves. Arithmetic needs exact int32 inputs. Property
//! reads instead require an ordinary object with an own int32 data property.
//! Even discarded reads need guards because evaluation could throw or invoke
//! script. All guards resume at the `ArgMark`, before the first argument and
//! before any observable effect. The leaf writes only the call's result.

use std::collections::{BTreeMap, BTreeSet};

use ae_js_bytecode::{
    BIN_SEQ, BIN_SNE, ByteFunc, CALL, Constant, DECL_CONST, DECL_LET, DECL_VAR, Op,
};
use ae_js_vm::jit::{Guard, GuardSite, Tier1Region, ValueSource};

use crate::region::{Goal, RegionPlan, UnsupportedReason, canonical_number_key};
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
    plan_for(function, func, functions, constants, Goal::AnyResume)
}

/// Search only sites whose result can reach the requested resume point.
pub(crate) fn plan_for(
    function: u32,
    func: &ByteFunc,
    functions: &[ByteFunc],
    constants: &[Constant],
    goal: Goal,
) -> Result<RegionPlan, CallRefusal> {
    let mut first = None;
    for (index, op) in func.ops.iter().enumerate() {
        let dst = match op {
            Op::Call { dst, .. } | Op::CallName { dst, .. } => *dst,
            _ => continue,
        };
        let Some(resume) = call_resume(&func.ops, index, dst, goal) else {
            continue;
        };
        let callee = match op {
            Op::Call { callee, mode, .. } => {
                if *mode != CALL {
                    first = first.or(Some(CallRefusal::NotInlined { pc: pc_of(index) }));
                    continue;
                }
                ValueSource::Register(*callee)
            }
            Op::CallName { name, .. } => ValueSource::Name(*name),
            _ => continue,
        };
        match site(function, func, functions, constants, index, resume, callee) {
            Ok(plan) => return Ok(plan),
            Err(reason) => first = first.or(Some(reason)),
        }
    }
    Err(first.unwrap_or(CallRefusal::NoCall))
}

/// Plans all non-overlapping frame-elision sites in `func` matching `goal`.
pub(crate) fn plan_all_for(
    function: u32,
    func: &ByteFunc,
    functions: &[ByteFunc],
    constants: &[Constant],
    goal: Goal,
) -> Vec<RegionPlan> {
    let mut plans = Vec::new();
    let mut next_available_pc = 0_u32;
    for (index, op) in func.ops.iter().enumerate() {
        let dst = match op {
            Op::Call { dst, .. } | Op::CallName { dst, .. } => *dst,
            _ => continue,
        };
        let Some(resume) = call_resume(&func.ops, index, dst, goal) else {
            continue;
        };
        let callee = match op {
            Op::Call { callee, mode, .. } => {
                if *mode != CALL {
                    continue;
                }
                ValueSource::Register(*callee)
            }
            Op::CallName { name, .. } => ValueSource::Name(*name),
            _ => continue,
        };
        if let Ok(plan) = site(function, func, functions, constants, index, resume, callee)
            && plan.region.start_pc >= next_available_pc
        {
            next_available_pc = plan.region.return_pc;
            plans.push(plan);
        }
    }
    plans
}

#[derive(Clone, Copy)]
struct CallResume {
    pc: u32,
    register: u32,
}

/// The bytecode compiler copies a call temporary into the result register
/// for `return f(x)`. Fold only an uninterrupted chain of copies of that
/// value. The temporaries die at the return and Tier 0 still executes it.
fn call_resume(ops: &[Op], call: usize, mut register: u32, goal: Goal) -> Option<CallResume> {
    let next = call.checked_add(1)?;
    for (index, op) in ops.iter().enumerate().skip(next) {
        if goal == Goal::AnyResume || matches!(op, Op::Return { src } if *src == register) {
            return Some(CallResume {
                pc: pc_of(index),
                register,
            });
        }
        match op {
            Op::Move { dst, src } if *src == register => register = *dst,
            Op::Nop => {}
            _ => return None,
        }
    }
    None
}

/// Plans the `Call` at `call`, or reports why it stays in Tier 0.
fn site(
    function: u32,
    func: &ByteFunc,
    functions: &[ByteFunc],
    constants: &[Constant],
    call: usize,
    resume: CallResume,
    callee: ValueSource,
) -> Result<RegionPlan, CallRefusal> {
    let pc = pc_of(call);
    let Some(mark) = call_mark(func, call) else {
        return Err(CallRefusal::NotInlined { pc });
    };
    let Some(callee_function) = (match callee {
        ValueSource::Register(register) => callee_function(func, mark, register),
        ValueSource::Name(name) => named_function(func, mark, name).or_else(|| {
            // A nested caller can see a declaration in the enclosing script.
            // Shadowing is resolved by the lexical identity guard at entry.
            let script = functions
                .first()
                .filter(|entry| entry.script && !func.script)?;
            named_function(script, script.ops.len(), name)
        }),
        ValueSource::Argument(_) => None,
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
    let refusal = CallRefusal::NotInlined { pc };
    let mut lowering = Lowering::new(func.ops.len(), constants);
    for op in func.ops.get(mark + 1..call).ok_or(refusal)? {
        lowering.step(op).ok_or(refusal)?;
    }
    let returned = lowering.body(callee_body).ok_or(refusal)?;
    let leaf = lowering.shape.build(returned).ok_or(refusal)?;
    let result = lowering.shape.result_kind(returned);
    let args = u32::from(leaf.func.arg_count());
    let guards = lowering
        .guards(pc_of(mark), callee, callee_function)
        .ok_or(refusal)?;
    Ok(RegionPlan {
        region: Tier1Region {
            function,
            start_pc: pc_of(mark),
            return_pc: resume.pc,
            return_register: resume.register,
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

/// Spec: ECMA-262 §13.3.6.1. Declaration and assignment sites predict the
/// callee. A write through the global object, a closure or `eval` can change
/// the value without another assignment in this stream.
fn named_function(func: &ByteFunc, mark: usize, name: u32) -> Option<u32> {
    func.ops
        .get(..mark)?
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, op)| match op {
            Op::InitName { name: target, src }
            | Op::SetName { name: target, src }
            | Op::SetVarName { name: target, src }
            | Op::SetNameRef {
                name: target, src, ..
            } if *target == name => closure_before(func, index, *src),
            _ => None,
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

fn callee_function(func: &ByteFunc, mark: usize, callee: u32) -> Option<u32> {
    let (index, op) = defining_op(func, mark, callee)?;
    match op {
        Op::Closure { func, .. } => Some(*func),
        Op::GetName { name, .. } => named_function(func, index, *name),
        _ => None,
    }
}

fn closure_before(func: &ByteFunc, index: usize, register: u32) -> Option<u32> {
    match defining_op(func, index, register)?.1 {
        Op::Closure { func, .. } => Some(*func),
        _ => None,
    }
}

/// Follow moves back to a closure or identifier read without crossing effectful ops.
fn defining_op(func: &ByteFunc, mark: usize, callee: u32) -> Option<(usize, &Op)> {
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
            op @ (Op::Closure { dst, .. } | Op::GetName { dst, .. }) if *dst == register => {
                return Some((previous, op));
            }
            _ => return None,
        }
    }
    None
}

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

/// Delay the choice of a guard until the consuming operation is known.
#[derive(Clone, Copy)]
enum Value {
    Source(ValueSource),
    Number(Sym),
    String(u32),
    Undefined,
    Null,
    Reference(u32),
    Arguments,
}

struct Binding {
    kind: u8,
    value: Option<Value>,
}

enum EqualityFold {
    Folded(Sym),
    Numeric,
    Unsupported,
}

struct Lowering<'a> {
    shape: Shape,
    constants: &'a [Constant],
    inputs: Vec<(ValueSource, Option<String>)>,
    names: BTreeSet<u32>,
    registers: BTreeMap<u32, Value>,
    arguments: Vec<Value>,
    bindings: BTreeMap<u32, Binding>,
    mapped_params: &'a [String],
    in_body: bool,
}

impl<'a> Lowering<'a> {
    fn new(caller_bound: usize, constants: &'a [Constant]) -> Self {
        Self {
            shape: Shape::region(caller_bound, Vec::new(), Vec::new(), Vec::new()),
            constants,
            inputs: Vec::new(),
            names: BTreeSet::new(),
            registers: BTreeMap::new(),
            arguments: Vec::new(),
            bindings: BTreeMap::new(),
            mapped_params: &[],
            in_body: false,
        }
    }

    /// A name read may throw even when its value never contributes to the
    /// result. Keep those checks after leaf dead-code elimination.
    fn guards(mut self, pc: u32, source: ValueSource, function: u32) -> Option<Vec<GuardSite>> {
        let site = |guard| GuardSite {
            pc,
            guard,
            slots: Vec::new(),
        };
        let mut guards = vec![site(Guard::Function { source, function })];
        for (input, _) in &self.inputs {
            if let ValueSource::Name(name) = input {
                self.names.remove(name);
            }
        }
        for name in self.names {
            self.inputs.push((ValueSource::Name(name), None));
        }
        for (index, (source, key)) in self.inputs.into_iter().enumerate() {
            let arg = u32::try_from(index).ok()?;
            guards.push(site(match key {
                Some(key) => Guard::OwnInt32Property { source, key, arg },
                None => Guard::Int32 { source, arg },
            }));
        }
        Some(guards)
    }

    fn input(&mut self, source: ValueSource, key: Option<String>) -> Option<Sym> {
        let input = (source, key);
        let index = self
            .inputs
            .iter()
            .position(|known| *known == input)
            .unwrap_or_else(|| {
                self.inputs.push(input);
                self.inputs.len() - 1
            });
        Some(Sym::Arg(u8::try_from(index).ok()?))
    }

    fn read(&self, register: u32) -> Option<Value> {
        self.registers.get(&register).copied().or_else(|| {
            // Only the caller can have live registers at the `ArgMark`.
            (!self.in_body).then_some(Value::Source(ValueSource::Register(register)))
        })
    }

    fn constant_string(&self, idx: u32) -> Option<&str> {
        match self.constants.get(usize::try_from(idx).ok()?)? {
            Constant::String(text) => Some(text.as_str()),
            _ => None,
        }
    }

    fn property_key(&self, register: u32) -> Option<String> {
        match self.read(register)? {
            Value::String(idx) => Some(self.constant_string(idx)?.to_owned()),
            Value::Number(Sym::Imm(value)) if u32::try_from(value).is_ok() => {
                Some(value.to_string())
            }
            Value::Number(Sym::Num(bits)) => canonical_number_key(f64::from_bits(bits)),
            _ => None,
        }
    }

    /// Spec: ECMA-262 §10.4.4.3 (`Arguments` exotic `[[Get]]`).
    /// Elides own `length` and in-bounds indexed reads on an unmutated
    /// `arguments` object, respecting live parameter mapping in sloppy mode
    /// and refusing out-of-bounds keys so prototype lookups stay in Tier 0.
    fn read_arguments_property(&self, key: &str) -> Option<Value> {
        if key == "length" {
            let len = i64::try_from(self.arguments.len()).ok()?;
            return Some(Value::Number(Sym::Imm(len)));
        }
        if key.is_empty() || key.len() > 10 {
            return None;
        }
        let parsed: u32 = key.parse().ok()?;
        if parsed == u32::MAX || parsed.to_string() != key {
            return None;
        }
        let pos = usize::try_from(parsed).ok()?;
        if pos >= self.arguments.len() {
            return None;
        }
        if let Some(param_name) = self.mapped_params.get(pos).filter(|name| !name.is_empty()) {
            let name_idx = self.constants.iter().enumerate().find_map(|(idx, entry)| {
                matches!(entry, Constant::String(text) if text == param_name)
                    .then(|| u32::try_from(idx).ok())
                    .flatten()
            })?;
            return self.bindings.get(&name_idx)?.value;
        }
        self.arguments.get(pos).copied()
    }

    fn number(&mut self, register: u32) -> Option<Sym> {
        match self.read(register)? {
            Value::Number(symbol) => Some(symbol),
            Value::Source(source) => self.input(source, None),
            _ => None,
        }
    }

    fn numeric_operand(&mut self, register: u32) -> Option<()> {
        let number = self.number(register)?;
        self.shape.write(register, number).then_some(())
    }

    /// Spec: ECMA-262 §7.2.15 (`IsStrictlyEqual`).
    /// Folds strict equality involving `undefined`, `null`, or constant strings
    /// when types or values are statically decided (emitting an `Int32` guard on
    /// runtime `Value::Source` operands so non-numbers bail cleanly to Tier 0).
    fn fold_strict_equality(&mut self, left: u32, right: u32, negated: bool) -> EqualityFold {
        let (Some(lhs), Some(rhs)) = (self.read(left), self.read(right)) else {
            return EqualityFold::Unsupported;
        };
        let equal = match (lhs, rhs) {
            (Value::Number(_) | Value::Source(_), Value::Number(_) | Value::Source(_)) => {
                return EqualityFold::Numeric;
            }
            (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
            (Value::String(a), Value::String(b)) => {
                let (Some(sa), Some(sb)) = (self.constant_string(a), self.constant_string(b))
                else {
                    return EqualityFold::Unsupported;
                };
                sa == sb
            }
            (Value::Undefined | Value::Null, Value::String(_) | Value::Number(_))
            | (Value::String(_) | Value::Number(_), Value::Undefined | Value::Null)
            | (Value::Undefined, Value::Null)
            | (Value::Null, Value::Undefined)
            | (Value::String(_), Value::Number(_))
            | (Value::Number(_), Value::String(_)) => false,
            (Value::Source(source), Value::Undefined | Value::Null | Value::String(_))
            | (Value::Undefined | Value::Null | Value::String(_), Value::Source(source)) => {
                let Some(_) = self.input(source, None) else {
                    return EqualityFold::Unsupported;
                };
                false
            }
            _ => return EqualityFold::Unsupported,
        };
        EqualityFold::Folded(Sym::Bool(equal ^ negated))
    }

    /// Spec: ECMA-262 §10.2.11. The leaf can elide local bindings only while
    /// all their reads and writes have ordinary declarative semantics.
    fn body(&mut self, callee: &'a ByteFunc) -> Option<Sym> {
        self.in_body = true;
        self.mapped_params = &callee.mapped_params;
        self.registers.clear();
        self.shape.switch_stream(callee.ops.len());
        for (index, op) in callee.ops.iter().enumerate() {
            match *op {
                Op::EnterEnv if index == 0 => {}
                Op::MakeArguments { dst } => {
                    self.registers.insert(dst, Value::Arguments);
                }
                Op::Declare { name, kind } if matches!(kind, DECL_VAR | DECL_LET | DECL_CONST) => {
                    if let Some(old) = self.bindings.get(&name) {
                        if kind != DECL_VAR || old.kind != DECL_VAR {
                            return None;
                        }
                    } else {
                        self.bindings.insert(name, Binding { kind, value: None });
                    }
                }
                Op::InitName { name, src } => {
                    let value = self.read(src)?;
                    self.bindings.get_mut(&name)?.value = Some(value);
                }
                Op::SetName { name, src } | Op::SetVarName { name, src } => {
                    let value = self.read(src)?;
                    let binding = self.bindings.get_mut(&name)?;
                    if binding.kind == DECL_CONST
                        || (binding.kind == DECL_LET && binding.value.is_none())
                    {
                        return None;
                    }
                    binding.value = Some(value);
                }
                Op::ResolveNameRef { dst, name } => {
                    self.bindings.get(&name)?;
                    self.registers.insert(dst, Value::Reference(name));
                }
                Op::SetNameRef { name, ref_obj, src } => {
                    if !matches!(self.read(ref_obj)?, Value::Reference(found) if found == name) {
                        return None;
                    }
                    let value = self.read(src)?;
                    let binding = self.bindings.get_mut(&name)?;
                    if binding.kind == DECL_CONST
                        || (binding.kind == DECL_LET && binding.value.is_none())
                    {
                        return None;
                    }
                    binding.value = Some(value);
                }
                Op::Return { src } => return self.number(src),
                _ => self.step(op)?,
            }
        }
        None
    }

    /// Spec: ECMA-262 §13.3.2 (property access). Only an input receiver
    /// and a constant string or canonical numeric index key can be read
    /// without converting a key or materializing a computed object.
    fn step(&mut self, op: &Op) -> Option<()> {
        let (dst, value) = match *op {
            Op::Nop => return Some(()),
            Op::LoadUndef { dst } => (dst, Value::Undefined),
            Op::LoadNull { dst } => (dst, Value::Null),
            Op::GetNameRef { dst, name, ref_obj } if self.in_body => {
                if !matches!(self.read(ref_obj)?, Value::Reference(found) if found == name) {
                    return None;
                }
                (dst, self.bindings.get(&name)?.value?)
            }
            Op::GetName { dst, name } if self.in_body => (dst, self.bindings.get(&name)?.value?),
            Op::GetName { dst, name } => {
                self.names.insert(name);
                (dst, Value::Source(ValueSource::Name(name)))
            }
            Op::Arg { src } if !self.in_body => {
                self.arguments.push(self.read(src)?);
                return Some(());
            }
            Op::LoadArg { dst, index } if self.in_body => (
                dst,
                self.arguments
                    .get(usize::try_from(index).ok()?)
                    .copied()
                    .unwrap_or(Value::Undefined),
            ),
            Op::LoadArg { dst, index } => (dst, Value::Source(ValueSource::Argument(index))),
            Op::Move { dst, src } => (dst, self.read(src)?),
            Op::GetProp { dst, obj, key } => {
                let key_text = self.property_key(key)?;
                match self.read(obj)? {
                    Value::Source(source) => {
                        (dst, Value::Number(self.input(source, Some(key_text))?))
                    }
                    Value::Arguments if self.in_body => {
                        (dst, self.read_arguments_property(&key_text)?)
                    }
                    _ => return None,
                }
            }
            Op::LoadConst { dst, idx }
                if matches!(
                    self.constants.get(usize::try_from(idx).ok()?),
                    Some(Constant::String(_))
                ) =>
            {
                (dst, Value::String(idx))
            }
            Op::Bin {
                dst,
                op: opcode @ (BIN_SEQ | BIN_SNE),
                left,
                right,
            } => match self.fold_strict_equality(left, right, opcode == BIN_SNE) {
                EqualityFold::Folded(folded) => {
                    self.shape.write(dst, folded).then_some(())?;
                    (dst, Value::Number(folded))
                }
                EqualityFold::Numeric => {
                    self.numeric_operand(left)?;
                    self.numeric_operand(right)?;
                    self.shape.record(op, self.constants).then_some(())?;
                    (dst, Value::Number(self.shape.read(dst)?))
                }
                EqualityFold::Unsupported => return None,
            },
            Op::LoadConst { dst, .. }
            | Op::LoadBool { dst, .. }
            | Op::Un { dst, .. }
            | Op::Bin { dst, .. } => {
                match *op {
                    Op::Un { src, .. } => self.numeric_operand(src)?,
                    Op::Bin { left, right, .. } => {
                        self.numeric_operand(left)?;
                        self.numeric_operand(right)?;
                    }
                    _ => {}
                }
                self.shape.record(op, self.constants).then_some(())?;
                (dst, Value::Number(self.shape.read(dst)?))
            }
            _ => return None,
        };
        self.registers.insert(dst, value);
        Some(())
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
            private_names: std::sync::Arc::new(Vec::new()),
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
