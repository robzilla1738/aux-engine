//! Pure numeric loop-body compiler behind the interpreter's loop OSR entry.
//!
//! Spec: SPEC.md §14 (Tier 1 and Tier 3 bodies, loop OSR, exact deopt). The
//! interpreter ([`ae_js_vm::jit`]) counts a loop's backedges and, once, asks
//! [`NumericLoopCompiler`] for one iteration of the loop body. A body in this
//! subset is a straight-line chain of identifier reads, identifier writes,
//! numeric constants, `LoadConst`/`Move`, and binary64 `+`, `-`, `*`, `/`, `%`
//! with unary sign flip and prefix/postfix updates. Every value is a JavaScript Number held as an IEEE-754
//! binary64 bit pattern, so each leaf is *total and exact*: `+` is `fadd`
//! including `Infinity`, `-0`, and `NaN`; `%` is [`ae_codegen::number_remainder`].
//! There is no overflow, because there is no integer representation.
//!
//! Integer-shaped loops (`i = i + 1`, `s = s + i`) are therefore covered without
//! a separate integer path: an ECMAScript integer *is* a binary64 number, and
//! `fadd` is exactly the operation `+` performs, including the precision loss
//! above 2^53 that the language itself specifies. Only operators that read the
//! 32-bit `ToInt32` view (`&`, `|`, `^`, `<<`, `>>`, `>>>`, `~`) are refused.
//!
//! # Why the body is not the whole loop
//!
//! `ae-codegen` emits straight-line leaves, so the loop's branch stays in the
//! interpreter. The compiled unit is the straight-line *suffix* of the body
//! after the first branch that leaves the loop. Everything before that branch
//! — the header test and any expression that feeds it — is re-executed by the
//! interpreter on every iteration. Entering at the suffix is therefore
//! semantically identical to interpreting it, and it needs no assumption about
//! how control reached it.
//!
//! # Frame state
//!
//! Reads and writes are described symbolically ([`Input`]/[`Output`]) so the
//! interpreter resolves identifier bindings from its own environment chain at
//! each entry. The compiler never assumes a slot, a register, or a value: it
//! only says which values must be *numbers* and which registers and bindings
//! receive the results.
//!
//! # Refusals
//!
//! A refusal is a typed [`Unsupported`] value, recorded once by the
//! interpreter. An innermost loop can enter compiled code while its enclosing
//! loop remains interpreted. Refused shapes include any branch inside
//! the body span (`if`, `break`, `continue`, and a `do … while` trailing test,
//! whose comparison and branch live inside the span), calls, property access,
//! strings/booleans/null/undefined, bitwise and shift operators, comparison
//! operators, argument loads, and bodies with more than eight live inputs.

use ae_codegen::{
    CodegenError, CompileOptions, CompiledCode, Function, Opcode, PublishedLeaves, Value,
    random_blinding_key,
};
use ae_js_bytecode::{
    BIN_ADD, BIN_DIV, BIN_MUL, BIN_REM, BIN_SUB, Constant, Op, UN_DEC, UN_INC, UN_MINUS,
    UN_NUMERIC, UN_PLUS,
};
use ae_js_vm::jit::{
    CompiledLoop, Engine, ExitTest, Input, LoopCompile, LoopCompiler, LoopRequest, Output,
    Unsupported, ValueRef,
};

/// Leaf ABI: `ae-codegen` reads at most this many integer arguments.
const MAX_INPUTS: usize = 8;

/// Compile budget for one body's SSA values.
const MAX_VALUES: usize = 1024;

/// Baseline loop-body compiler for pure numeric loops.
#[derive(Debug, Default, Clone, Copy)]
pub struct NumericLoopCompiler;

impl LoopCompiler for NumericLoopCompiler {
    fn compile(&self, request: &LoopRequest<'_>) -> LoopCompile {
        compile_loop(request, LoopTier::Baseline)
    }
}

/// Peak loop compiler. Each numeric output passes through the shared Tier 3
/// optimizer before the loop is published. The VM retains the entry guards
/// and frame reconstruction used for baseline OSR.
///
/// Spec: Aux Engine §14, peak optimizing compiler and bidirectional OSR.
#[derive(Debug, Default, Clone, Copy)]
pub struct PeakLoopCompiler;

impl LoopCompiler for PeakLoopCompiler {
    fn compile(&self, request: &LoopRequest<'_>) -> LoopCompile {
        compile_loop(request, LoopTier::Peak)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoopTier {
    Baseline,
    Peak,
}

fn compile_loop(request: &LoopRequest<'_>, tier: LoopTier) -> LoopCompile {
    match analyze(request).and_then(|body| body.compile(tier)) {
        Ok(loop_body) => LoopCompile::Compiled(Box::new(loop_body)),
        Err(reason) => LoopCompile::Unsupported(reason),
    }
}

/// One compile-time value.
#[derive(Clone, Copy)]
enum Sym {
    /// Binary64 bit pattern.
    Number(u64),
    /// Incoming value index.
    Input(u32),
    /// Index into [`Body::nodes`].
    Node(u32),
    /// Memoized reference capsule of an identifier, by pool index.
    Reference(u32),
}

/// One binary64 operation.
#[derive(Clone, Copy)]
enum NodeOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    /// Sign flip of `left`; `right` is unused.
    Neg,
}

#[derive(Clone, Copy)]
struct Node {
    op: NodeOp,
    left: Sym,
    right: Sym,
}

/// A loop body reduced to SSA values and symbolic outputs.
struct Body {
    start: u32,
    exit: Option<ExitTest>,
    inputs: Vec<Input>,
    nodes: Vec<Node>,
    registers: Vec<Option<Sym>>,
    names: Vec<(u32, Sym)>,
    written_registers: Vec<(u32, Sym)>,
    written_names: Vec<(u32, Sym)>,
    completion: Option<Sym>,
    /// Node index of each produced value, in [`ValueRef::Produced`] order.
    produced: Vec<u32>,
}

impl Body {
    fn new(start: u32, exit: Option<ExitTest>) -> Self {
        Self {
            start,
            exit,
            inputs: Vec::new(),
            nodes: Vec::new(),
            registers: Vec::new(),
            names: Vec::new(),
            written_registers: Vec::new(),
            written_names: Vec::new(),
            completion: None,
            produced: Vec::new(),
        }
    }

    fn slot(&mut self, reg: u32) -> Result<&mut Option<Sym>, Unsupported> {
        let index = usize::try_from(reg).map_err(|_| Unsupported::RegisterOutOfRange { reg })?;
        if index >= MAX_VALUES {
            return Err(Unsupported::RegisterOutOfRange { reg });
        }
        if self.registers.len() <= index {
            self.registers.resize(index.saturating_add(1), None);
        }
        self.registers
            .get_mut(index)
            .ok_or(Unsupported::RegisterOutOfRange { reg })
    }

    /// Symbol of a register, materializing a frame input on first read.
    fn read(&mut self, reg: u32) -> Result<Sym, Unsupported> {
        if let Some(Some(sym)) = self
            .registers
            .get(usize::try_from(reg).unwrap_or(usize::MAX))
        {
            return Ok(*sym);
        }
        let input = self.push_input(Input::Register(reg))?;
        self.write(reg, Sym::Input(input))?;
        Ok(Sym::Input(input))
    }

    /// Symbol of an identifier binding, materializing an environment input on
    /// first read.
    fn read_name(&mut self, name: u32) -> Result<Sym, Unsupported> {
        for (bound, sym) in &self.names {
            if *bound == name {
                return Ok(*sym);
            }
        }
        for (index, input) in self.inputs.iter().enumerate() {
            if *input == Input::Name(name) {
                return Ok(Sym::Input(u32::try_from(index).unwrap_or(u32::MAX)));
            }
        }
        let input = self.push_input(Input::Name(name))?;
        Ok(Sym::Input(input))
    }

    fn push_input(&mut self, input: Input) -> Result<u32, Unsupported> {
        if self.inputs.len() >= MAX_INPUTS {
            return Err(Unsupported::TooManyInputs {
                count: self.inputs.len().saturating_add(1),
            });
        }
        self.inputs.push(input);
        u32::try_from(self.inputs.len().saturating_sub(1)).map_err(|_| Unsupported::TooManyInputs {
            count: self.inputs.len(),
        })
    }

    fn write(&mut self, reg: u32, sym: Sym) -> Result<(), Unsupported> {
        *self.slot(reg)? = Some(sym);
        for entry in &mut self.written_registers {
            if entry.0 == reg {
                entry.1 = sym;
                return Ok(());
            }
        }
        self.written_registers.push((reg, sym));
        Ok(())
    }

    fn write_name(&mut self, name: u32, sym: Sym) -> Result<(), Unsupported> {
        if matches!(sym, Sym::Reference(_)) {
            return Err(Unsupported::ReferenceValue { pc: 0 });
        }
        for entry in &mut self.names {
            if entry.0 == name {
                entry.1 = sym;
                break;
            }
        }
        if !self.names.iter().any(|entry| entry.0 == name) {
            self.names.push((name, sym));
        }
        for entry in &mut self.written_names {
            if entry.0 == name {
                entry.1 = sym;
                return Ok(());
            }
        }
        self.written_names.push((name, sym));
        Ok(())
    }

    fn node(&mut self, op: NodeOp, left: Sym, right: Sym) -> Result<Sym, Unsupported> {
        if self.nodes.len() >= MAX_VALUES {
            return Err(Unsupported::TooManyValues {
                count: self.nodes.len(),
            });
        }
        let index = u32::try_from(self.nodes.len()).map_err(|_| Unsupported::TooManyValues {
            count: self.nodes.len(),
        })?;
        self.nodes.push(Node { op, left, right });
        Ok(Sym::Node(index))
    }

    /// Interns the node behind `sym` as a produced value.
    fn produce(&mut self, sym: Sym) -> Result<ValueRef, Unsupported> {
        match sym {
            Sym::Number(bits) => Ok(ValueRef::Number(bits)),
            Sym::Input(index) => Ok(ValueRef::Input(index)),
            Sym::Node(index) => {
                for (slot, node) in self.produced.iter().enumerate() {
                    if *node == index {
                        return Ok(ValueRef::Produced(u32::try_from(slot).unwrap_or(u32::MAX)));
                    }
                }
                let slot =
                    u32::try_from(self.produced.len()).map_err(|_| Unsupported::TooManyValues {
                        count: self.produced.len(),
                    })?;
                self.produced.push(index);
                Ok(ValueRef::Produced(slot))
            }
            // A reference capsule is never a value; refusing it is a shape
            // refusal, not a runtime deopt.
            Sym::Reference(_) => Err(Unsupported::ReferenceValue { pc: 0 }),
        }
    }

    /// Lowers the body into one leaf per produced value.
    fn compile(mut self, tier: LoopTier) -> Result<CompiledNumericLoop, Unsupported> {
        let mut outputs: Vec<Output> = Vec::new();
        for (reg, sym) in self.written_registers.clone() {
            if let Sym::Reference(name) = sym {
                outputs.push(Output::Reference { reg, name });
            } else {
                let value = self.produce(sym)?;
                outputs.push(Output::Register { reg, value });
            }
        }
        for (name, sym) in self.written_names.clone() {
            let value = self.produce(sym)?;
            outputs.push(Output::Name { name, value });
        }
        if let Some(sym) = self.completion {
            let value = self.produce(sym)?;
            outputs.push(Output::Completion(value));
        }
        // A sequence of copies has no emitted instructions. A visit to it
        // cannot legitimately count as a native iteration.
        if self.produced.is_empty() {
            return Err(Unsupported::EmptyBody);
        }

        let arg_count =
            u8::try_from(self.inputs.len()).map_err(|_| Unsupported::TooManyInputs {
                count: self.inputs.len(),
            })?;
        let mut leaves = Vec::with_capacity(self.produced.len());
        let mut code_bytes = 0_usize;
        for node in &self.produced {
            let mut func = Function::new(arg_count)
                .map_err(|error| Unsupported::Codegen(error.to_string()))?;
            let mut cache: Vec<Option<Value>> = vec![None; self.nodes.len()];
            let root = self.value(&mut func, Sym::Node(*node), &mut cache)?;
            func.set_return(root)
                .map_err(|error| Unsupported::Codegen(error.to_string()))?;
            if tier == LoopTier::Peak {
                let _stats = ae_codegen::optimize_peak(&mut func);
            }
            let code = compile_leaf(&func)?;
            code_bytes = code_bytes.saturating_add(code.bytes().len());
            leaves.push(code);
        }

        let leaves = match PublishedLeaves::publish(&leaves) {
            Ok(code) => LoopLeaves::Native(code),
            Err(CodegenError::JitUnavailable) => LoopLeaves::Emulated(leaves),
            Err(error) => return Err(Unsupported::Codegen(error.to_string())),
        };
        Ok(CompiledNumericLoop {
            body_start: self.start,
            exit_test: self.exit,
            inputs: self.inputs,
            outputs,
            leaves,
            code_bytes,
        })
    }

    fn binary(
        &self,
        func: &mut Function,
        opcode: Opcode,
        node: Node,
        cache: &mut [Option<Value>],
    ) -> Result<Value, Unsupported> {
        let left = self.value(func, node.left, cache)?;
        let right = self.value(func, node.right, cache)?;
        func.binary(opcode, left, right)
            .map_err(|error| Unsupported::Codegen(error.to_string()))
    }

    fn value(
        &self,
        func: &mut Function,
        sym: Sym,
        cache: &mut [Option<Value>],
    ) -> Result<Value, Unsupported> {
        match sym {
            Sym::Number(bits) => func
                .iconst(bits.cast_signed())
                .map_err(|error| Unsupported::Codegen(error.to_string())),
            Sym::Input(index) => {
                let index = u8::try_from(index).map_err(|_| Unsupported::TooManyInputs {
                    count: self.inputs.len(),
                })?;
                func.arg(index)
                    .map_err(|error| Unsupported::Codegen(error.to_string()))
            }
            Sym::Node(index) => {
                let slot = usize::try_from(index).unwrap_or(usize::MAX);
                if let Some(value) = cache.get(slot).copied().flatten() {
                    return Ok(value);
                }
                let node = *self
                    .nodes
                    .get(slot)
                    .ok_or(Unsupported::ReferenceValue { pc: 0 })?;
                let value = match node.op {
                    NodeOp::Neg => {
                        let source = self.value(func, node.left, cache)?;
                        // One move-wide lane, so the sign bit is not blinded.
                        let sign = func
                            .iconst(i64::MIN)
                            .map_err(|error| Unsupported::Codegen(error.to_string()))?;
                        func.binary(Opcode::Xor, source, sign)
                            .map_err(|error| Unsupported::Codegen(error.to_string()))?
                    }
                    NodeOp::Add => self.binary(func, Opcode::FAdd, node, cache)?,
                    NodeOp::Sub => self.binary(func, Opcode::FSub, node, cache)?,
                    NodeOp::Mul => self.binary(func, Opcode::FMul, node, cache)?,
                    NodeOp::Div => self.binary(func, Opcode::FDiv, node, cache)?,
                    NodeOp::Rem => self.binary(func, Opcode::FRem, node, cache)?,
                };
                if let Some(entry) = cache.get_mut(slot) {
                    *entry = Some(value);
                }
                Ok(value)
            }
            Sym::Reference(_) => Err(Unsupported::ReferenceValue { pc: 0 }),
        }
    }
}

enum LoopLeaves {
    Native(PublishedLeaves),
    Emulated(Vec<CompiledCode>),
}

/// Compiled pure numeric loop body.
struct CompiledNumericLoop {
    body_start: u32,
    exit_test: Option<ExitTest>,
    inputs: Vec<Input>,
    outputs: Vec<Output>,
    leaves: LoopLeaves,
    code_bytes: usize,
}

impl std::fmt::Debug for CompiledNumericLoop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompiledNumericLoop")
            .field("body_start", &self.body_start)
            .field("exit_test", &self.exit_test)
            .field("inputs", &self.inputs)
            .field("outputs", &self.outputs)
            .field("leaves", &self.leaves())
            .field("code_bytes", &self.code_bytes)
            .finish_non_exhaustive()
    }
}

impl CompiledLoop for CompiledNumericLoop {
    fn body_start(&self) -> u32 {
        self.body_start
    }

    fn exit_test(&self) -> Option<ExitTest> {
        self.exit_test
    }

    fn inputs(&self) -> &[Input] {
        &self.inputs
    }

    fn outputs(&self) -> &[Output] {
        &self.outputs
    }

    fn leaves(&self) -> usize {
        match &self.leaves {
            LoopLeaves::Native(code) => code.leaf_count(),
            LoopLeaves::Emulated(leaves) => leaves.len(),
        }
    }

    fn code_bytes(&self) -> usize {
        self.code_bytes
    }

    fn run(&self, arguments: &[u64]) -> Result<Vec<u64>, String> {
        match &self.leaves {
            LoopLeaves::Native(code) => code.execute(arguments).map_err(|err| err.to_string()),
            LoopLeaves::Emulated(leaves) => leaves
                .iter()
                .map(|leaf| ae_codegen::emulate(leaf, arguments).map_err(|err| err.to_string()))
                .collect(),
        }
    }

    fn engine(&self) -> Engine {
        match &self.leaves {
            LoopLeaves::Native(_) => Engine::Machine,
            LoopLeaves::Emulated(_) => Engine::Emulated,
        }
    }
}

fn compile_leaf(func: &Function) -> Result<CompiledCode, Unsupported> {
    match ae_codegen::compile(func, &CompileOptions::default()) {
        Ok(code) => Ok(code),
        Err(CodegenError::BlindingKeyRequired) => {
            let options = CompileOptions {
                blinding_key: random_blinding_key()
                    .map_err(|error| Unsupported::Codegen(error.to_string()))?,
            };
            ae_codegen::compile(func, &options)
                .map_err(|error| Unsupported::Codegen(error.to_string()))
        }
        Err(error) => Err(Unsupported::Codegen(error.to_string())),
    }
}

/// Where the compiled suffix starts and which branch leaves the loop.
fn split(request: &LoopRequest<'_>) -> Result<(u32, Option<ExitTest>), Unsupported> {
    let header = usize::try_from(request.header).map_err(|_| Unsupported::BadSpan)?;
    let backedge = usize::try_from(request.backedge).map_err(|_| Unsupported::BadSpan)?;
    if backedge >= request.ops.len() || header > backedge {
        return Err(Unsupported::BadSpan);
    }
    let mut pc = header;
    while pc < backedge {
        let op = request.ops.get(pc).ok_or(Unsupported::BadSpan)?;
        let Some(target) = branch_target(op) else {
            pc = pc.saturating_add(1);
            continue;
        };
        let exit = usize::try_from(target).map_err(|_| Unsupported::BadSpan)?;
        if exit <= backedge {
            return Err(Unsupported::ControlFlow {
                pc: u32::try_from(pc).unwrap_or(u32::MAX),
            });
        }
        let body_start = u32::try_from(pc.saturating_add(1)).unwrap_or(u32::MAX);
        let test = ExitTest {
            test: u32::try_from(pc).unwrap_or(u32::MAX),
            exit: target,
        };
        return Ok((body_start, Some(test)));
    }
    Ok((u32::try_from(header).unwrap_or(u32::MAX), None))
}

/// Destination of a `Jump`/`JumpIf`, or `None` for every other opcode.
fn branch_target(op: &Op) -> Option<u32> {
    match *op {
        Op::Jump { pc: target } | Op::JumpIf { pc: target, .. } => Some(target),
        _ => None,
    }
}

/// A containing backedge does not change the inner frame or the inner
/// exit. Only a loop containing another backedge has a non-linear body.
fn contains_loop(ops: &[Op], header: usize, backedge: usize) -> bool {
    for (pc, op) in ops.iter().enumerate() {
        let Some(target) = branch_target(op) else {
            continue;
        };
        let Ok(target) = usize::try_from(target) else {
            continue;
        };
        if target > pc || (target == header && pc == backedge) {
            continue;
        }
        if header <= target && pc < backedge {
            return true;
        }
    }
    false
}

/// Analyzes one loop interval.
fn analyze(request: &LoopRequest<'_>) -> Result<Body, Unsupported> {
    let header = usize::try_from(request.header).map_err(|_| Unsupported::BadSpan)?;
    let backedge = usize::try_from(request.backedge).map_err(|_| Unsupported::BadSpan)?;
    if backedge >= request.ops.len() || header > backedge {
        return Err(Unsupported::BadSpan);
    }
    if contains_loop(request.ops, header, backedge) {
        return Err(Unsupported::NestedLoop);
    }
    let (body_start, exit_test) = split(request)?;
    let start = usize::try_from(body_start).map_err(|_| Unsupported::BadSpan)?;
    if start >= backedge {
        return Err(Unsupported::EmptyBody);
    }
    let mut body = Body::new(body_start, exit_test);
    for pc in start..backedge {
        let op = request.ops.get(pc).ok_or(Unsupported::BadSpan)?;
        body.record(pc, op, request.constants)?;
    }
    Ok(body)
}

impl Body {
    fn record(&mut self, pc: usize, op: &Op, constants: &[Constant]) -> Result<(), Unsupported> {
        let at = |name: &'static str| Unsupported::BodyOp {
            pc: pc_u32(pc),
            op: name,
        };
        match *op {
            Op::Nop => Ok(()),
            Op::LoadConst { dst, idx } => {
                let Some(Constant::Number(number)) =
                    constants.get(usize::try_from(idx).map_err(|_| at("constant"))?)
                else {
                    return Err(at("non-numeric constant"));
                };
                self.write(dst, Sym::Number(number.to_bits()))
            }
            Op::Move { dst, src } => {
                let sym = self.read(src)?;
                self.write(dst, sym)
            }
            Op::Un { dst, op, src } => match op {
                // ECMA-262 §13.4. Every input must pass the Number guard
                // before the loop runs, so ToNumeric preserves the old value
                // for postfix expressions. BigInt and coercion resume in
                // the interpreter before any register or binding changes.
                UN_PLUS | UN_NUMERIC => {
                    let sym = self.read(src)?;
                    self.write(dst, sym)
                }
                UN_INC | UN_DEC => {
                    let current = self.read(src)?;
                    let operation = if op == UN_INC {
                        NodeOp::Add
                    } else {
                        NodeOp::Sub
                    };
                    let updated = self.node(operation, current, Sym::Number(1.0_f64.to_bits()))?;
                    self.write(dst, updated)
                }
                UN_MINUS => {
                    let source = self.read(src)?;
                    let negated = self.node(NodeOp::Neg, source, source)?;
                    self.write(dst, negated)
                }
                _ => Err(at("unary")),
            },
            Op::Bin {
                dst,
                op,
                left,
                right,
            } => {
                let Some(op) = node_op(op) else {
                    return Err(at("binary"));
                };
                let lhs = self.read(left)?;
                let rhs = self.read(right)?;
                let sym = self.node(op, lhs, rhs)?;
                self.write(dst, sym)
            }
            Op::GetName { dst, name } => {
                let sym = self.read_name(name)?;
                self.write(dst, sym)
            }
            Op::GetNameRef { dst, name, ref_obj } => {
                self.expect_reference(ref_obj, name, pc)?;
                let sym = self.read_name(name)?;
                self.write(dst, sym)
            }
            Op::ResolveNameRef { dst, name } => self.write(dst, Sym::Reference(name)),
            Op::SetNameRef { name, ref_obj, src } => {
                self.expect_reference(ref_obj, name, pc)?;
                let sym = self.read(src)?;
                self.write_name(name, sym)
            }
            Op::SetName { name, src } => {
                let sym = self.read(src)?;
                self.write_name(name, sym)
            }
            Op::SetCompletion { src } => {
                let sym = self.read(src)?;
                self.completion = Some(sym);
                Ok(())
            }
            _ => Err(at(describe(op))),
        }
    }

    /// A memoized reference must be the capsule of the identifier it is used
    /// with; any other base can be an object environment.
    fn expect_reference(&mut self, reg: u32, name: u32, pc: usize) -> Result<(), Unsupported> {
        match self.read(reg)? {
            Sym::Reference(bound) if bound == name => Ok(()),
            _ => Err(Unsupported::ReferenceValue { pc: pc_u32(pc) }),
        }
    }
}

fn pc_u32(pc: usize) -> u32 {
    u32::try_from(pc).unwrap_or(u32::MAX)
}

fn node_op(op: u8) -> Option<NodeOp> {
    match op {
        BIN_ADD => Some(NodeOp::Add),
        BIN_SUB => Some(NodeOp::Sub),
        BIN_MUL => Some(NodeOp::Mul),
        BIN_DIV => Some(NodeOp::Div),
        BIN_REM => Some(NodeOp::Rem),
        _ => None,
    }
}

/// Coarse opcode family, for the typed refusal reason.
fn describe(op: &Op) -> &'static str {
    match op {
        Op::LoadUndef { .. } => "undefined constant",
        Op::LoadNull { .. } => "null constant",
        Op::LoadBool { .. } => "boolean constant",
        Op::LoadThis { .. } => "this",
        Op::LoadArg { .. } => "argument read",
        Op::FreshPrivate { .. } => "private name",
        Op::Object { .. } => "object literal",
        Op::Array { .. } => "array literal",
        Op::Closure { .. } => "closure",
        // Coarse families for the common refusals, so a corpus report says what
        // is missing instead of collapsing every non-numeric opcode into one
        // bucket. These are diagnostics only; the refusal itself is unchanged.
        Op::Call { .. }
        | Op::CallName { .. }
        | Op::SpreadDirect { .. }
        | Op::SpreadArg { .. }
        | Op::Arg { .. }
        | Op::ArgMark => "call",
        Op::GetProp { .. }
        | Op::GetPropMemo { .. }
        | Op::SetProp { .. }
        | Op::DelProp { .. }
        | Op::ToPropKey { .. }
        | Op::SetProto { .. } => "property access",
        Op::GetSuper { .. }
        | Op::GetSuperMemo { .. }
        | Op::SetSuper { .. }
        | Op::SetSuperMemo { .. }
        | Op::SuperCall { .. } => "super",
        Op::ArrayElem { .. }
        | Op::ArrayHole { .. }
        | Op::SpreadArr { .. }
        | Op::SpreadObj { .. }
        | Op::ArgsRest { .. }
        | Op::RestObj { .. } => "spread or rest",
        Op::GetIterator { .. }
        | Op::IterStep { .. }
        | Op::IterClose { .. }
        | Op::GetAsyncIterator { .. }
        | Op::ForIn { .. }
        | Op::ForInNext { .. } => "iteration",
        Op::Jump { .. } | Op::JumpIf { .. } | Op::Unwind { .. } => "branch",
        Op::Throw { .. } | Op::Try { .. } | Op::TryEnd => "exception",
        Op::FinallyEnd => "finally",
        Op::Declare { .. }
        | Op::InitName { .. }
        | Op::SetVarName { .. }
        | Op::TypeofName { .. }
        | Op::DeleteName { .. }
        | Op::EnterEnv
        | Op::EnterVarEnv
        | Op::LeaveEnv
        | Op::EnterWith { .. } => "binding",
        Op::RegExp { .. } => "regexp literal",
        _ => "unsupported opcode",
    }
}

#[cfg(test)]
mod tests {
    use super::{NumericLoopCompiler, PeakLoopCompiler, UN_MINUS};
    use ae_js_vm::Realm;
    use ae_js_vm::jit::{LoopCompile, LoopCompiler, LoopRequest, OsrConfig, Unsupported};

    fn cage() -> ae_gc::GcConfig {
        ae_gc::GcConfig {
            reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        }
    }

    fn osr_realm(threshold: u32) -> Result<Realm, ae_js_vm::VmError> {
        let mut realm = Realm::with_config(cage())?;
        realm.set_osr_config(OsrConfig {
            loop_threshold: threshold,
        });
        realm.set_loop_compiler(Box::new(NumericLoopCompiler));
        Ok(realm)
    }

    fn interpreted(source: &str) -> Result<String, ae_js_vm::VmError> {
        Realm::with_config(cage())?
            .eval(source)
            .map(|out| out.value)
    }

    #[test]
    fn loop_body_compiles_and_matches_the_interpreter() -> Result<(), Box<dyn std::error::Error>> {
        let source = "function sum(n) { var i = 0, s = 0; while (i < n) { s = s + i; i = i + 1; } return s; } sum(10);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(3)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        assert_eq!(outcome.value, "45");

        let report = realm.osr_report();
        assert_eq!(report.loops.len(), 1, "{report:?}");
        assert!(report.unsupported.is_empty(), "{report:?}");
        assert!(report.deopts.is_empty(), "{report:?}");
        // Entering compiled code is observable: entries and iterations are
        // counted, and the record carries the emitted machine-code bytes.
        assert!(report.entries >= 5, "{report:?}");
        assert!(report.iterations >= 5, "{report:?}");
        assert!(report.loops[0].code_bytes > 0, "{report:?}");
        assert!(report.loops[0].leaves >= 1, "{report:?}");
        assert_eq!(report.exits, 1, "{report:?}");
        Ok(())
    }

    #[test]
    fn compiled_iterations_execute_the_emitted_bytes() -> Result<(), Box<dyn std::error::Error>> {
        // The same source twice: once through the compiled loop and once with
        // the compiler removed. Both must agree for float, -0, NaN, Infinity,
        // and remainder results.
        for source in [
            "function f(n) { var i = 0, s = 0.5; while (i < n) { s = s + 0.25; i = i + 1; } return s; } f(9);",
            "function f(n) { var i = 0, s = 1; while (i < n) { s = s * 3; i = i + 1; } return s; } f(6);",
            "function f(n) { var i = 0, s = 0; while (i < n) { s = -s + 2; i = i + 1; } return s; } f(7);",
            "function f(n) { var i = 0, s = 0; while (i < n) { s = s / 2; i = i + 1; } return s; } f(4);",
            "function f(n) { var i = 0, s = 1; while (i < n) { s = s * 1e308; i = i + 1; } return s; } f(4);",
        ] {
            let expected = interpreted(source)?;
            let mut realm = osr_realm(1)?;
            let outcome = realm.eval(source)?;
            assert_eq!(outcome.value, expected, "{source}");
            let report = realm.osr_report();
            assert!(report.entries >= 2, "{source}: {report:?}");
            assert!(report.deopts.is_empty(), "{source}: {report:?}");
            assert_eq!(report.exits, 1, "{source}: {report:?}");
            // On a host without MAP_JIT the same bytes are decoded instead.
            assert!(
                report.emulated_iterations == 0 || report.emulated_iterations == report.iterations,
                "{source}: {report:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn remainder_loop_refuses_codegen_and_stays_interpreted()
    -> Result<(), Box<dyn std::error::Error>> {
        // Arm64 has no FREM and the leaf has no branches, so a runtime
        // remainder cannot be emitted exactly; B0 makes it a typed refusal
        // instead of publishing a wrong value.
        let source = "function f(n) { var i = 0, s = 7; while (i < n) { s = s % 4 + 0.5; i = i + 1; } return s; } f(5);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(1)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert!(report.entries == 0, "{report:?}");
        assert!(
            matches!(
                report.unsupported.first().map(|record| &record.reason),
                Some(Unsupported::Codegen(_))
            ),
            "{report:?}"
        );
        Ok(())
    }

    #[test]
    fn only_peak_folds_inexact_remainder_before_publication()
    -> Result<(), Box<dyn std::error::Error>> {
        let source =
            "function f(n){ var s=0, i=0; while (i<n){ s=s+(1e30%3); i=i+1; } return s; } f(32);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(2)?;
        assert_eq!(realm.eval(source)?.value, expected);
        assert_eq!(realm.osr_report().entries, 0);
        assert!(matches!(
            realm.take_osr_report().unsupported[0].reason,
            Unsupported::Codegen(_)
        ));
        realm.set_loop_compiler(Box::new(PeakLoopCompiler));
        assert_eq!(realm.eval(source)?.value, expected);
        assert_eq!(realm.osr_report().iterations, 30);
        assert!(
            realm.osr_report().unsupported.is_empty(),
            "{:?}",
            realm.osr_report()
        );
        Ok(())
    }

    #[test]
    fn copy_only_body_never_counts_as_machine_code() -> Result<(), Box<dyn std::error::Error>> {
        let source = "function f(){ var i=0, s=0; while ((i=i+1)<10) { s=i; } return s; } f();";
        let mut realm = osr_realm(1)?;
        assert_eq!(realm.eval(source)?.value, "9");
        let report = realm.osr_report();
        assert_eq!(report.entries, 0, "{report:?}");
        assert_eq!(report.unsupported[0].reason, Unsupported::EmptyBody);
        Ok(())
    }

    #[test]
    fn with_object_lookup_traps_are_never_repeated_on_osr_bailout()
    -> Result<(), Box<dyn std::error::Error>> {
        let source = "var hits=0;
            var p=new Proxy({}, {has:function(){ hits=hits+1; return false; }});
            function f(){ var i=0, s=0; with(p){ while(i<8){ s=s+i; i=i+1; } } return s; }
            f()+':'+hits;";
        let mut realm = osr_realm(1)?;
        assert_eq!(realm.eval(source)?.value, interpreted(source)?);
        assert_eq!(realm.osr_report().entries, 0);
        assert!(matches!(
            realm.osr_report().deopts[0].reason,
            ae_js_vm::jit::DeoptReason::ObjectEnvironment { .. }
        ));
        Ok(())
    }

    #[test]
    fn non_number_input_deopts_typed_and_resumes_interpreted()
    -> Result<(), Box<dyn std::error::Error>> {
        // The header test reassigns `s` to a string every iteration, so the
        // compiled body's `s` input is never a Number once it is entered.
        let source = "function f(n) { var i = 0, s = 0; while ((s = 'x', i < n)) { s = s + 0.5; i = i + 1; } return s + ':' + i; } f(6);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(2)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert_eq!(report.deopts.len(), 1, "{report:?}");
        assert!(
            matches!(
                report.deopts[0].reason,
                ae_js_vm::jit::DeoptReason::InputNotNumber { .. }
            ),
            "{report:?}"
        );
        assert_eq!(report.entries, 0, "{report:?}");
        Ok(())
    }

    #[test]
    fn innermost_loop_reenters_with_current_outer_state() -> Result<(), Box<dyn std::error::Error>>
    {
        let source = "function f(n) { var i = 0, j = 0, s = 0; while (i < n) { j = 0; while (j < n) { s = s + 1; j = j + 1; } i = i + 1; } return s; } f(5);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(2)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert_eq!(outcome.value, "25");
        assert_eq!(report.loops.len(), 1, "{report:?}");
        assert_eq!(report.entries, 23, "{report:?}");
        assert_eq!(report.exits, 5, "{report:?}");
        assert_eq!(report.unsupported.len(), 1, "{report:?}");
        assert_eq!(report.unsupported[0].reason, Unsupported::NestedLoop);
        Ok(())
    }

    #[test]
    fn non_numeric_body_stays_interpreted_with_a_typed_reason()
    -> Result<(), Box<dyn std::error::Error>> {
        let source = "function f(n) { var i = 0, s = 0; while (i < n) { s = s + Math.abs(i); i = i + 1; } return s; } f(6);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(2)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert!(report.loops.is_empty(), "{report:?}");
        assert!(report.entries == 0, "{report:?}");
        assert_eq!(report.unsupported.len(), 1, "{report:?}");
        assert!(
            matches!(
                report.unsupported[0].reason,
                Unsupported::BodyOp { .. } | Unsupported::ControlFlow { .. }
            ),
            "{report:?}"
        );
        Ok(())
    }

    #[test]
    fn compiler_is_asked_once_per_loop() -> Result<(), Box<dyn std::error::Error>> {
        // A recording stub: it refuses everything but counts requests, so the
        // interpreter's threshold policy is observable without codegen.
        #[derive(Debug, Default)]
        struct Recorder {
            requests: std::cell::RefCell<Vec<(u32, u32, u32)>>,
        }
        impl LoopCompiler for Recorder {
            fn compile(&self, request: &LoopRequest<'_>) -> LoopCompile {
                self.requests.borrow_mut().push((
                    request.function,
                    request.header,
                    request.backedge,
                ));
                LoopCompile::Unsupported(Unsupported::EmptyBody)
            }
        }

        #[derive(Debug)]
        struct Shared(std::rc::Rc<Recorder>);
        impl LoopCompiler for Shared {
            fn compile(&self, request: &LoopRequest<'_>) -> LoopCompile {
                self.0.compile(request)
            }
        }

        let recorder = std::rc::Rc::new(Recorder::default());
        let mut realm = Realm::with_config(cage())?;
        realm.set_osr_config(OsrConfig { loop_threshold: 4 });
        realm.set_loop_compiler(Box::new(Shared(std::rc::Rc::clone(&recorder))));
        let outcome =
            realm.eval("function f(n) { var i = 0; while (i < n) i = i + 1; return i; } f(9);")?;
        assert_eq!(outcome.value, "9");
        let requests = recorder.requests.borrow();
        assert_eq!(requests.len(), 1, "{requests:?}");
        let (function, header, backedge) = requests[0];
        let report = realm.osr_report();
        assert_eq!(report.unsupported.len(), 1, "{report:?}");
        assert_eq!(report.unsupported[0].function, function);
        assert_eq!(report.unsupported[0].backedge, backedge);
        assert_eq!(report.unsupported[0].header, header);
        assert!(backedge > header);
        Ok(())
    }

    #[test]
    fn bytecode_span_reported_to_the_compiler_is_a_real_backedge()
    -> Result<(), Box<dyn std::error::Error>> {
        // Sanity check on the interpreter's edge observation: the reported
        // backedge must be a jump whose target is the reported header.
        #[derive(Debug, Default)]
        struct Probe {
            span: std::cell::Cell<Option<(u32, u32, u32)>>,
        }
        impl LoopCompiler for Probe {
            fn compile(&self, request: &LoopRequest<'_>) -> LoopCompile {
                self.span
                    .set(Some((request.function, request.header, request.backedge)));
                match request
                    .ops
                    .get(usize::try_from(request.backedge).unwrap_or(0))
                {
                    Some(ae_js_bytecode::Op::Jump { pc }) if *pc == request.header => {}
                    _ => {
                        return LoopCompile::Unsupported(Unsupported::BadSpan);
                    }
                }
                LoopCompile::Unsupported(Unsupported::EmptyBody)
            }
        }

        let mut realm = Realm::with_config(cage())?;
        realm.set_osr_config(OsrConfig { loop_threshold: 1 });
        realm.set_loop_compiler(Box::new(Probe::default()));
        realm.eval("function f(n) { var i = 0; while (i < n) i = i + 1; return i; } f(3);")?;
        let report = realm.osr_report();
        assert_eq!(report.unsupported.len(), 1, "{report:?}");
        assert_eq!(
            report.unsupported[0].reason,
            Unsupported::EmptyBody,
            "the probe only refuses after its backedge check passes"
        );
        Ok(())
    }

    #[test]
    fn script_scope_loop_uses_global_data_properties() -> Result<(), Box<dyn std::error::Error>> {
        // Script `var` bindings are properties of the global object, not
        // declarative bindings. They are compiled only as writable data
        // properties, which is exactly what a `var` declaration creates.
        let source = "var i = 0, s = 0; while (i < 9) { s = s + 2; i = i + 1; } s;";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(2)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        assert_eq!(outcome.value, "18");
        let report = realm.osr_report();
        assert_eq!(report.loops.len(), 1, "{report:?}");
        assert!(report.entries > 0, "{report:?}");
        assert!(report.deopts.is_empty(), "{report:?}");
        assert_eq!(report.exits, 1, "{report:?}");
        Ok(())
    }

    #[test]
    fn for_loop_update_is_the_compiled_body() -> Result<(), Box<dyn std::error::Error>> {
        // A `for` loop puts the update expression in the backedge target, so
        // the compiled suffix is the update itself.
        let source = "function f(n) { var s = 0; for (var i = 0; i < n; i = i + 1) { s = s + i; } return s; } f(6);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(1)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert_eq!(report.loops.len(), 1, "{report:?}");
        assert!(report.entries > 0, "{report:?}");
        assert!(report.deopts.is_empty(), "{report:?}");
        Ok(())
    }

    #[test]
    fn numeric_updates_preserve_old_values_and_binary64_rounding()
    -> Result<(), Box<dyn std::error::Error>> {
        for source in [
            "function f(){ var i=0,s=0; while(i<32){ s+=i++; } return s; } f();",
            "function f(){ var i=32,s=0; while(i>0){ s+=--i; } return s; } f();",
            "function f(){ var i=0,s=0,x=4; while(i<32){ s+=x-- + ++i; } return s; } f();",
            "function f(){ var i=0,x=9007199254740992; for(;i<32;i++){ ++x; } return x; } f();",
        ] {
            let expected = interpreted(source)?;
            for peak in [false, true] {
                let mut realm = osr_realm(2)?;
                if peak {
                    realm.set_loop_compiler(Box::new(PeakLoopCompiler));
                }
                assert_eq!(realm.eval(source)?.value, expected, "{source}");
                let report = realm.osr_report();
                assert_eq!(report.iterations, 30, "{source}: {report:?}");
                assert!(report.deopts.is_empty(), "{report:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn non_number_updates_replay_once_with_original_numeric_type()
    -> Result<(), Box<dyn std::error::Error>> {
        for source in [
            "function f(){ var i=0,x=1n; while(i<12){ x++; i++; } return typeof x + ':' + x; } f();",
            "function f(){ var i=0,x,hits=0; var obj={valueOf(){hits++;return 4;}}; while((x=obj,i<12)){ x++; i++; } return x+':'+hits; } f();",
        ] {
            let mut realm = osr_realm(2)?;
            assert_eq!(realm.eval(source)?.value, interpreted(source)?, "{source}");
            let report = realm.osr_report();
            assert_eq!(report.entries, 0, "{report:?}");
            assert!(
                matches!(
                    report.deopts.first().map(|record| &record.reason),
                    Some(ae_js_vm::jit::DeoptReason::InputNotNumber { .. })
                ),
                "{report:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn report_drain_keeps_reentered_loops_distinct() -> Result<(), Box<dyn std::error::Error>> {
        let mut realm = osr_realm(1)?;
        realm.eval("function f(n){ var i=0; while(i<n){i=i+1;} return i; } f(3);")?;
        let before = realm.take_osr_report();
        assert_eq!(before.loops.len(), 1);
        assert_eq!(before.loops[0].iterations, 2);
        assert_eq!(realm.osr_report(), &ae_js_vm::jit::OsrReport::default());
        realm.eval("function g(n){ var j=0; while(j<n){j=j+1;} return j; } g(5); f(6);")?;
        let after = realm.take_osr_report();
        assert_eq!(after.loops.len(), 2);
        assert_ne!(after.loops[0].function, before.loops[0].function);
        assert_eq!(after.loops[0].iterations, 4);
        assert_eq!(after.loops[1].function, before.loops[0].function);
        assert_eq!(after.loops[1].iterations, 6);
        Ok(())
    }

    #[test]
    fn peak_driver_runs_native_loops_without_a_return_region()
    -> Result<(), Box<dyn std::error::Error>> {
        let source = "var i=0,s=0; while (i<32) {s=s+(1e30%3); i=i+1;} s;";
        let run = crate::tier3::run(source, crate::Tier1Options::default())?;
        assert_eq!(run.outcome.value, interpreted(source)?);
        assert_eq!(run.osr.iterations, 24);
        assert_eq!(run.completed, 0);
        // Native loop execution requires a W^X-publishable host; elsewhere
        // the same leaves run through the emulator and report Interpreted.
        if ae_codegen::TargetArch::host_can_publish_wx() {
            assert_eq!(run.path, crate::Tier1Path::Compiled);
            assert_eq!(run.osr.emulated_iterations, 0);
        } else {
            assert_eq!(run.path, crate::Tier1Path::Interpreted);
            assert_eq!(run.osr.emulated_iterations, 24);
        }
        Ok(())
    }

    #[test]
    fn a_second_call_reenters_the_compiled_body() -> Result<(), Box<dyn std::error::Error>> {
        let source = "function f(n) { var i = 0, s = 0; while (i < n) { s = s + 1; i = i + 1; } return s; } f(4) + f(5);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(1)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert_eq!(
            report.loops.len(),
            1,
            "one compiled body reused: {report:?}"
        );
        assert_eq!(report.exits, 2, "{report:?}");
        assert!(report.entries >= 6, "{report:?}");
        Ok(())
    }

    #[test]
    fn do_while_trailing_test_stays_interpreted() -> Result<(), Box<dyn std::error::Error>> {
        // A `do … while` computes its test at the end of the body span, so the
        // span contains a comparison and a branch. Both are outside the numeric
        // leaf subset; the loop is refused with a typed reason and runs in the
        // interpreter instead.
        let source = "function f(n) { var i = 0, s = 0; do { s = s + 0.5; i = i + 1; } while (i < n); return s; } f(6);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(1)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert!(report.loops.is_empty(), "{report:?}");
        assert_eq!(report.entries, 0, "{report:?}");
        assert_eq!(report.unsupported.len(), 1, "{report:?}");
        assert!(
            matches!(
                report.unsupported[0].reason,
                Unsupported::ControlFlow { .. } | Unsupported::BodyOp { .. }
            ),
            "{report:?}"
        );
        Ok(())
    }

    #[test]
    fn break_in_the_body_stays_interpreted() -> Result<(), Box<dyn std::error::Error>> {
        let source = "function f(n) { var i = 0, s = 0; while (i < n) { if (i > 3) break; s = s + i; i = i + 1; } return s; } f(9);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(1)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert!(report.loops.is_empty(), "{report:?}");
        assert_eq!(report.entries, 0, "{report:?}");
        assert_eq!(report.unsupported.len(), 1, "{report:?}");
        assert!(
            matches!(
                report.unsupported[0].reason,
                Unsupported::ControlFlow { .. } | Unsupported::BodyOp { .. }
            ),
            "{report:?}"
        );
        Ok(())
    }

    #[test]
    fn conditional_body_stays_interpreted() -> Result<(), Box<dyn std::error::Error>> {
        let source = "function f(n) { var i = 0, s = 0; while (i < n) { if (i % 2 === 0) { s = s + i; } i = i + 1; } return s; } f(8);";
        let expected = interpreted(source)?;
        let mut realm = osr_realm(1)?;
        let outcome = realm.eval(source)?;
        assert_eq!(outcome.value, expected);
        let report = realm.osr_report();
        assert!(report.loops.is_empty(), "{report:?}");
        assert_eq!(report.entries, 0, "{report:?}");
        assert_eq!(report.unsupported.len(), 1, "{report:?}");
        assert!(
            matches!(
                report.unsupported[0].reason,
                Unsupported::ControlFlow { .. } | Unsupported::BodyOp { .. }
            ),
            "{report:?}"
        );
        Ok(())
    }

    #[test]
    fn unary_minus_node_is_used() -> Result<(), Box<dyn std::error::Error>> {
        // `UN_MINUS` must reach the sign-flip node, not the unary refusal.
        assert_ne!(UN_MINUS, 0);
        let mut realm = osr_realm(1)?;
        let outcome = realm
            .eval("function f(n) { var i = 0, s = 1; while (i < n) { s = -s; i = i + 1; } return s; } f(4);")?;
        assert_eq!(outcome.value, "1");
        let report = realm.osr_report();
        assert_eq!(report.loops.len(), 1, "{report:?}");
        assert!(report.loops[0].code_bytes > 0, "{report:?}");
        assert_eq!(report.exits, 1, "{report:?}");
        assert!(
            report.emulated_iterations == 0 || report.emulated_iterations == report.iterations,
            "{report:?}"
        );
        Ok(())
    }
}
