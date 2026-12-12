//! Shared `ae-codegen` native backend and counted-loop OSR tier for `ae-wasm`.
//!
//! Spec: SPEC.md §4 (strict W^X, constant blinding, Spectre bounds-check
//! masking) and §14 (shared `ae-codegen` multi-ISA backend across JS and Wasm).
//!
//! Eligible straight-line numeric WebAssembly functions and counted numeric
//! `loop ... br_if` regions are lowered to [`ae_codegen::Function`], verified
//! with [`ae_codegen::verify_smt`], optimized with [`ae_codegen::optimize_peak`],
//! compiled for both `Arm64` and `X86_64`, and published onto strict W^X pages
//! via [`ae_codegen::PublishedLeaves`] on supported hosts (`macOS arm64`,
//! `Linux arm64`, `Linux x86-64`). Runtime guard exits (`NaN` payload
//! preservation on `f64` arithmetic and out-of-range trapping `i64.trunc_f64_s`
//! parameters) fall back cleanly to the WebAssembly reference interpreter
//! without repeating side effects or loop iterations. Native W^X execution is
//! recorded strictly separately from safe byte-stream emulation and bytecode
//! interpretation.

use std::collections::BTreeMap;

use ae_codegen::{
    CompileOptions, CompiledCode, Function as IrFunction, Opcode, PeakStats, PublishedLeaves,
    SmtProof, TargetArch, Value as IrValue, compile_for, emulate, optimize_peak,
    random_blinding_key, verify_smt,
};

use crate::exec::Value;
use crate::module::{FuncKind, Module, to_index};
use crate::op::{Bin, Cmp, Cvt, FloatBin, FloatWidth, Op, Width};
use crate::types::{FuncType, ValType};
use crate::validate::{Body, LocalGroup};

/// Warmup iterations completed in the interpreter before on-stack replacement
/// enters a compiled loop body on the next backedge.
pub const OSR_WARMUP_ITERATIONS: u32 = 2;

/// Maximum iterations executed in one native/emulated OSR burst before yielding
/// back to the interpreter loop boundary.
const MAX_OSR_BURST_ITERATIONS: u64 = 1_000_000;

/// Canonical WebAssembly 3.0 arithmetic quiet `f64` NaN (`0x7ff8_0000_0000_0000`).
const CANONICAL_F64_NAN: u64 = 0x7ff8_0000_0000_0000;

/// Deterministic fallback blinding key used only if OS entropy is unavailable.
const FALLBACK_BLINDING_KEY: u64 = 0x9E37_79B9_7F4A_7C15;

/// Inclusive lower bound (`-2^63`) of WebAssembly `i64.trunc_f64_s` after `trunc()`.
const I64_TRUNC_S_MIN: f64 = -9_223_372_036_854_775_808.0;
/// Exclusive upper bound (`+2^63`) of WebAssembly `i64.trunc_f64_s` after `trunc()`.
const I64_TRUNC_S_MAX: f64 = 9_223_372_036_854_775_808.0;

/// Execution mode for `ae-wasm` compiled leaves and loop OSR regions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WasmJitMode {
    /// Execute published host-ISA W^X pages (`PublishedLeaves`), falling back
    /// to the interpreter when W^X publication is unavailable or a guard exits.
    #[default]
    Native,
    /// Decode and emulate compiled `Arm64` or `X86_64` machine bytes in safe Rust.
    Emulated(TargetArch),
    /// Disable compiled execution and run exclusively on the Wasm interpreter.
    Interpreted,
}

/// Telemetry and compiler proof summary for one instantiated WebAssembly module.
///
/// Native W^X CPU execution (`native_*`), byte-stream emulation (`emulated_*`),
/// runtime guard bailouts (`guard_exits`), and bytecode interpretation
/// (`interpreted_calls`) are tracked in disjoint counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WasmJitReport {
    /// Host architecture detected by `ae-codegen`.
    pub host_arch: Option<TargetArch>,
    /// Whether strict W^X page publication is supported on this OS + CPU.
    pub wx_available: bool,
    /// Straight-line numeric Wasm functions compiled through `ae-codegen`.
    pub compiled_functions: u32,
    /// Counted numeric Wasm `loop` bodies compiled for OSR through `ae-codegen`.
    pub compiled_loops: u32,
    /// Compiled functions published into strict W^X executable mappings.
    pub wx_published_functions: u32,
    /// Compiled loop OSR leaf batches published into strict W^X mappings.
    pub wx_published_loops: u32,
    /// Function calls executed natively on the host CPU via W^X mappings.
    pub native_calls: u64,
    /// Mid-loop OSR entries executed natively on the host CPU via W^X mappings.
    pub native_loop_osr_entries: u64,
    /// Loop iterations executed natively on the host CPU via W^X mappings.
    pub native_loop_iterations: u64,
    /// Function calls executed through the safe `Arm64` byte emulator.
    pub emulated_arm64_calls: u64,
    /// Function calls executed through the safe `X86_64` System V byte emulator.
    pub emulated_x86_64_calls: u64,
    /// Mid-loop OSR entries executed through the safe `Arm64` byte emulator.
    pub emulated_arm64_loop_osr_entries: u64,
    /// Mid-loop OSR entries executed through the safe `X86_64` byte emulator.
    pub emulated_x86_64_loop_osr_entries: u64,
    /// Loop iterations executed through the `Arm64` or `X86_64` byte emulators.
    pub emulated_loop_iterations: u64,
    /// Runtime guard exits (entry or mid-loop) that handed execution to the interpreter.
    pub guard_exits: u64,
    /// Function entries executed by the Wasm bytecode interpreter.
    pub interpreted_calls: u64,
    /// Aggregated peak e-graph/GVN/DCE/bounds optimizer counts across compiled units.
    pub peak_stats: PeakStats,
    /// Aggregated interval-solver bounds-check proof results across compiled units.
    pub smt_proof: SmtProof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryGuard {
    /// Require argument `param_idx` (`ValType::F64`) to be non-NaN so custom
    /// NaN payload propagation falls back to the Wasm reference interpreter.
    NonNanF64Param(usize),
    /// Require argument `param_idx` (`ValType::F64`) to truncate cleanly within
    /// `[-2^63, 2^63)` so trapping `i64.trunc_f64_s` traps in the interpreter.
    InRangeTruncF64SParam(usize),
}

#[derive(Debug)]
struct CompiledFunction {
    result_ty: Option<ValType>,
    canonicalize_f64_return: bool,
    guards: Vec<EntryGuard>,
    arm64: CompiledCode,
    x86_64: CompiledCode,
    published: Option<PublishedLeaves>,
}

#[derive(Debug)]
struct CompiledLoop {
    /// Instruction index of `Op::End` closing this `Op::Loop`.
    end_pc: usize,
    /// Indices into `Activation::locals` passed as arguments `0..arg_locals.len()`
    /// to every leaf in this loop batch (`<= 8`).
    arg_locals: Vec<(usize, ValType)>,
    /// Subset of `0..arg_locals.len()` written by the loop body (`(slot, canonicalize_f64)`);
    /// leaves `0..M` compute their updated values at the end of one iteration.
    updated_arg_slots: Vec<(usize, bool)>,
    /// Whether the loop body executes `f64` arithmetic requiring non-NaN guards.
    guard_non_nan_f64: bool,
    /// Integer comparison width (`I32` or `I64`) feeding the trailing `BrIf(0)`.
    cmp_width: Width,
    /// Integer comparison operator feeding the trailing `BrIf(0)`.
    cmp_op: Cmp,
    /// Compiled `Arm64` leaves (`M` updated locals + `cond_lhs` + `cond_rhs`).
    arm64_leaves: Vec<CompiledCode>,
    /// Compiled `X86_64` leaves (`M` updated locals + `cond_lhs` + `cond_rhs`).
    x86_64_leaves: Vec<CompiledCode>,
    /// Host W^X mapping publishing all `M + 2` leaves atomically.
    published: Option<PublishedLeaves>,
}

/// Outcome of attempting mid-loop OSR at `entry_pc == loop_pc + 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoopOsrOutcome {
    /// No compiled loop exists at `(func, entry_pc)`.
    NotCompiled,
    /// Loop exited cleanly (`BrIf(0)` not taken); interpreter should jump to
    /// `end_pc` (`Op::End`) with `frame.locals` already updated.
    Completed { end_pc: usize },
    /// Runtime guard failed before or between iterations; `frame.locals` holds
    /// exact state at `entry_pc` and OSR should be disabled for this activation.
    GuardExit,
    /// Hit burst iteration cap or host W^X unavailable; continue in interpreter.
    YieldedToInterpreter,
}

/// Per-instance compiled code table and live execution telemetry.
#[derive(Debug)]
pub(crate) struct InstanceJit {
    functions: Vec<Option<CompiledFunction>>,
    /// Keyed by `(defined_func_index, loop_entry_pc)` where `loop_entry_pc == loop_pc + 1`.
    loops: BTreeMap<(usize, usize), CompiledLoop>,
    funcs_with_loops: Vec<bool>,
    pub(crate) report: WasmJitReport,
}

impl InstanceJit {
    /// Compiles all eligible defined functions and counted numeric loops in `module`.
    pub(crate) fn compile_module(module: &Module) -> Self {
        let blinding_key = match random_blinding_key() {
            Ok(key) if key != 0 => key,
            _ => FALLBACK_BLINDING_KEY,
        };
        let options = CompileOptions { blinding_key };
        let mut report = WasmJitReport {
            host_arch: TargetArch::HOST,
            wx_available: TargetArch::host_can_publish_wx(),
            ..WasmJitReport::default()
        };
        let mut functions = Vec::with_capacity(module.funcs.len());
        let mut loops = BTreeMap::new();
        let mut funcs_with_loops = vec![false; module.funcs.len()];

        for (func_idx, func) in module.funcs.iter().enumerate() {
            let FuncKind::Defined(body) = &func.kind else {
                functions.push(None);
                continue;
            };
            let Ok(func_idx_u32) = u32::try_from(func_idx) else {
                functions.push(None);
                continue;
            };
            let Ok(sig) = module.func_type(func_idx_u32) else {
                functions.push(None);
                continue;
            };

            if let Some(compiled_fn) =
                compile_straight_line_function(sig, body, options, &mut report)
            {
                functions.push(Some(compiled_fn));
                continue;
            }
            functions.push(None);

            let compiled_loops = compile_counted_loops(sig, body, options, &mut report);
            if !compiled_loops.is_empty() {
                funcs_with_loops[func_idx] = true;
                for (entry_pc, compiled_loop) in compiled_loops {
                    loops.insert((func_idx, entry_pc), compiled_loop);
                }
            }
        }

        Self {
            functions,
            loops,
            funcs_with_loops,
            report,
        }
    }

    /// Fast O(1) check whether `func_idx` owns at least one compiled OSR loop.
    #[inline]
    pub(crate) fn has_loops_in_func(&self, func_idx: usize) -> bool {
        self.funcs_with_loops
            .get(func_idx)
            .copied()
            .unwrap_or(false)
    }

    /// Returns `true` if `(func_idx, entry_pc)` is a compiled loop OSR entry.
    #[inline]
    pub(crate) fn is_loop_entry(&self, func_idx: usize, entry_pc: usize) -> bool {
        self.loops.contains_key(&(func_idx, entry_pc))
    }

    /// Attempts to execute `func_idx` via compiled native W^X or emulated code.
    ///
    /// Returns `Some(results)` when executed by native or emulated machine code,
    /// or `None` when falling back to the Wasm bytecode interpreter (updating
    /// `guard_exits` and `interpreted_calls` accordingly).
    pub(crate) fn try_call(
        &mut self,
        mode: WasmJitMode,
        func_idx: usize,
        args: &[Value],
    ) -> Option<Vec<Value>> {
        if mode == WasmJitMode::Interpreted {
            self.report.interpreted_calls += 1;
            return None;
        }
        let Some(compiled) = self.functions.get(func_idx).and_then(Option::as_ref) else {
            self.report.interpreted_calls += 1;
            return None;
        };

        for &guard in &compiled.guards {
            if !check_entry_guard(guard, args) {
                self.report.guard_exits += 1;
                self.report.interpreted_calls += 1;
                return None;
            }
        }

        let mut raw_args = [0_u64; 8];
        for (slot, value) in raw_args.iter_mut().zip(args.iter().copied()) {
            *slot = pack_value(value)?;
        }
        let arg_slice = &raw_args[..args.len()];

        let raw_out = match mode {
            WasmJitMode::Native => {
                let Some(published) = &compiled.published else {
                    self.report.interpreted_calls += 1;
                    return None;
                };
                let Ok(out) = published.execute_first(arg_slice) else {
                    self.report.interpreted_calls += 1;
                    return None;
                };
                self.report.native_calls += 1;
                out
            }
            WasmJitMode::Emulated(TargetArch::Arm64) => {
                let Ok(out) = emulate(&compiled.arm64, arg_slice) else {
                    self.report.interpreted_calls += 1;
                    return None;
                };
                self.report.emulated_arm64_calls += 1;
                out
            }
            WasmJitMode::Emulated(TargetArch::X86_64) => {
                let Ok(out) = emulate(&compiled.x86_64, arg_slice) else {
                    self.report.interpreted_calls += 1;
                    return None;
                };
                self.report.emulated_x86_64_calls += 1;
                out
            }
            WasmJitMode::Interpreted => {
                self.report.interpreted_calls += 1;
                return None;
            }
        };

        Some(unpack_return(
            compiled.result_ty,
            raw_out,
            compiled.canonicalize_f64_return,
        ))
    }

    /// Executes remaining iterations of a compiled loop on-stack starting at
    /// `entry_pc == loop_pc + 1`, committing live local updates back to `locals`.
    pub(crate) fn run_loop_osr(
        &mut self,
        mode: WasmJitMode,
        func_idx: usize,
        entry_pc: usize,
        locals: &mut [Value],
    ) -> LoopOsrOutcome {
        if mode == WasmJitMode::Interpreted {
            return LoopOsrOutcome::YieldedToInterpreter;
        }
        let Some(plan) = self.loops.get(&(func_idx, entry_pc)) else {
            return LoopOsrOutcome::NotCompiled;
        };
        if mode == WasmJitMode::Native && plan.published.is_none() {
            return LoopOsrOutcome::YieldedToInterpreter;
        }

        let arity = plan.arg_locals.len();
        let mut state = [0_u64; 8];
        for (slot, &(local_idx, _)) in plan.arg_locals.iter().enumerate() {
            let Some(&val) = locals.get(local_idx) else {
                return LoopOsrOutcome::YieldedToInterpreter;
            };
            let Some(bits) = pack_value(val) else {
                return LoopOsrOutcome::YieldedToInterpreter;
            };
            state[slot] = bits;
        }

        // Check entry guard before recording an OSR entry.
        if plan.guard_non_nan_f64 && has_nan_f64_slot(&plan.arg_locals, &state[..arity]) {
            self.report.guard_exits += 1;
            return LoopOsrOutcome::GuardExit;
        }

        match mode {
            WasmJitMode::Native => self.report.native_loop_osr_entries += 1,
            WasmJitMode::Emulated(TargetArch::Arm64) => {
                self.report.emulated_arm64_loop_osr_entries += 1;
            }
            WasmJitMode::Emulated(TargetArch::X86_64) => {
                self.report.emulated_x86_64_loop_osr_entries += 1;
            }
            WasmJitMode::Interpreted => return LoopOsrOutcome::YieldedToInterpreter,
        }

        let update_count = plan.updated_arg_slots.len();
        let mut burst = 0_u64;
        loop {
            let outputs = match eval_loop_leaves(mode, plan, &state[..arity]) {
                Some(values) if values.len() == update_count + 2 => values,
                _ => {
                    commit_loop_state(&plan.arg_locals, &state[..arity], locals);
                    return LoopOsrOutcome::YieldedToInterpreter;
                }
            };

            for (out_idx, &(arg_slot, canonicalize_f64)) in
                plan.updated_arg_slots.iter().enumerate()
            {
                let raw = outputs[out_idx];
                let (_, ty) = plan.arg_locals[arg_slot];
                state[arg_slot] = canonicalize_slot_bits(ty, raw, canonicalize_f64);
            }

            match mode {
                WasmJitMode::Native => self.report.native_loop_iterations += 1,
                WasmJitMode::Emulated(_) => self.report.emulated_loop_iterations += 1,
                WasmJitMode::Interpreted => {}
            }

            let cond_lhs = outputs[update_count];
            let cond_rhs = outputs[update_count + 1];
            let backedge_taken = eval_wasm_int_cmp(plan.cmp_width, plan.cmp_op, cond_lhs, cond_rhs);
            if !backedge_taken {
                let end_pc = plan.end_pc;
                commit_loop_state(&plan.arg_locals, &state[..arity], locals);
                return LoopOsrOutcome::Completed { end_pc };
            }

            // If an iteration produced NaN in a live f64 local and another
            // iteration will run, bail out to the interpreter at the backedge
            // boundary so subsequent NaN payload propagation stays exact.
            if plan.guard_non_nan_f64 && has_nan_f64_slot(&plan.arg_locals, &state[..arity]) {
                commit_loop_state(&plan.arg_locals, &state[..arity], locals);
                self.report.guard_exits += 1;
                return LoopOsrOutcome::GuardExit;
            }

            burst += 1;
            if burst >= MAX_OSR_BURST_ITERATIONS {
                commit_loop_state(&plan.arg_locals, &state[..arity], locals);
                return LoopOsrOutcome::YieldedToInterpreter;
            }
        }
    }
}

fn eval_loop_leaves(mode: WasmJitMode, plan: &CompiledLoop, args: &[u64]) -> Option<Vec<u64>> {
    match mode {
        WasmJitMode::Native => plan.published.as_ref()?.execute(args).ok(),
        WasmJitMode::Emulated(TargetArch::Arm64) => plan
            .arm64_leaves
            .iter()
            .map(|leaf| emulate(leaf, args).ok())
            .collect(),
        WasmJitMode::Emulated(TargetArch::X86_64) => plan
            .x86_64_leaves
            .iter()
            .map(|leaf| emulate(leaf, args).ok())
            .collect(),
        WasmJitMode::Interpreted => None,
    }
}

fn has_nan_f64_slot(arg_locals: &[(usize, ValType)], state: &[u64]) -> bool {
    arg_locals
        .iter()
        .zip(state.iter().copied())
        .any(|(&(_, ty), bits)| ty == ValType::F64 && f64::from_bits(bits).is_nan())
}

fn canonicalize_slot_bits(ty: ValType, raw: u64, canonicalize_f64: bool) -> u64 {
    match ty {
        ValType::I32 => raw & 0xFFFF_FFFF,
        ValType::F64 if canonicalize_f64 && f64::from_bits(raw).is_nan() => CANONICAL_F64_NAN,
        _ => raw,
    }
}

fn commit_loop_state(arg_locals: &[(usize, ValType)], state: &[u64], locals: &mut [Value]) {
    for (&(local_idx, ty), &bits) in arg_locals.iter().zip(state.iter()) {
        if let Some(cell) = locals.get_mut(local_idx)
            && let Some(val) = unpack_typed(ty, bits, false)
        {
            *cell = val;
        }
    }
}

fn check_entry_guard(guard: EntryGuard, args: &[Value]) -> bool {
    match guard {
        EntryGuard::NonNanF64Param(idx) => match args.get(idx).copied() {
            Some(Value::F64(bits)) => !f64::from_bits(bits).is_nan(),
            _ => false,
        },
        EntryGuard::InRangeTruncF64SParam(idx) => match args.get(idx).copied() {
            Some(Value::F64(bits)) => {
                let value = f64::from_bits(bits);
                value.is_finite() && (I64_TRUNC_S_MIN..I64_TRUNC_S_MAX).contains(&value.trunc())
            }
            _ => false,
        },
    }
}

fn is_supported_valtype(ty: ValType) -> bool {
    matches!(ty, ValType::I32 | ValType::I64 | ValType::F64)
}

fn expand_local_types(sig: &FuncType, groups: &[LocalGroup]) -> Option<Vec<ValType>> {
    let mut out = Vec::new();
    for &ty in &sig.params {
        if !is_supported_valtype(ty) {
            return None;
        }
        out.push(ty);
    }
    for group in groups {
        if !is_supported_valtype(group.ty) {
            return None;
        }
        let count = to_index(group.count).ok()?;
        if out.len().checked_add(count)? > 256 {
            return None;
        }
        out.resize(out.len() + count, group.ty);
    }
    Some(out)
}

fn pack_value(value: Value) -> Option<u64> {
    match value {
        Value::I32(bits) => Some(u64::from(bits)),
        Value::I64(bits) | Value::F64(bits) => Some(bits),
        _ => None,
    }
}

fn unpack_typed(ty: ValType, raw: u64, canonicalize_f64: bool) -> Option<Value> {
    match ty {
        ValType::I32 => {
            let low = u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(0);
            Some(Value::I32(low))
        }
        ValType::I64 => Some(Value::I64(raw)),
        ValType::F64 => {
            let bits = if canonicalize_f64 && f64::from_bits(raw).is_nan() {
                CANONICAL_F64_NAN
            } else {
                raw
            };
            Some(Value::F64(bits))
        }
        _ => None,
    }
}

fn unpack_return(result_ty: Option<ValType>, raw: u64, canonicalize_f64: bool) -> Vec<Value> {
    match result_ty.and_then(|ty| unpack_typed(ty, raw, canonicalize_f64)) {
        Some(value) => vec![value],
        None => Vec::new(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum F64Kind {
    Safe,
    Arith,
    RawBits,
}

#[derive(Clone, Copy, Debug)]
struct SymVal {
    ir: IrValue,
    const_u64: Option<u64>,
    unmodified_param: Option<usize>,
    ty: ValType,
    f64_kind: F64Kind,
}

impl SymVal {
    const fn computed(ir: IrValue, ty: ValType) -> Self {
        Self {
            ir,
            const_u64: None,
            unmodified_param: None,
            ty,
            f64_kind: F64Kind::Safe,
        }
    }

    const fn computed_f64(ir: IrValue, f64_kind: F64Kind) -> Self {
        Self {
            ir,
            const_u64: None,
            unmodified_param: None,
            ty: ValType::F64,
            f64_kind,
        }
    }

    const fn constant(ir: IrValue, bits: u64, ty: ValType) -> Self {
        Self {
            ir,
            const_u64: Some(bits),
            unmodified_param: None,
            ty,
            f64_kind: F64Kind::Safe,
        }
    }
}

struct LowerCtx {
    func: IrFunction,
    locals: Vec<SymVal>,
    modified_locals: Vec<bool>,
    stack: Vec<SymVal>,
    has_f64_ops: bool,
    trunc_guards: Vec<usize>,
}

impl LowerCtx {
    fn const_u64(&mut self, bits: u64, ty: ValType) -> Option<SymVal> {
        let ir = self.func.iconst(bits.cast_signed()).ok()?;
        Some(SymVal::constant(ir, bits, ty))
    }

    fn mask_i32(&mut self, val: IrValue) -> Option<IrValue> {
        let mask = self.func.iconst(0xFFFF_FFFF).ok()?;
        self.func.binary(Opcode::And, val, mask).ok()
    }

    fn step_slice(&mut self, ops: &[Op], local_map: Option<&BTreeMap<usize, usize>>) -> Option<()> {
        let mut idx = 0;
        while idx < ops.len() {
            // Recognize Spectre bounds-checked index select:
            // `[..., Compare(I32|I64, LtU), Select]` selecting `index` when `index < len`, else `0`.
            if idx + 1 < ops.len()
                && matches!(ops[idx], Op::Compare(Width::I32 | Width::I64, Cmp::LtU))
                && matches!(ops[idx + 1], Op::Select)
                && self.stack.len() >= 4
            {
                let top = self.stack.len();
                let val1 = self.stack[top - 4];
                let val2 = self.stack[top - 3];
                let cmp_lhs = self.stack[top - 2];
                let cmp_rhs = self.stack[top - 1];
                let same_index = val1.ir == cmp_lhs.ir
                    || (val1.const_u64.is_some() && val1.const_u64 == cmp_lhs.const_u64);
                if same_index && val2.const_u64 == Some(0) {
                    self.stack.truncate(top - 4);
                    let checked = self.func.checked_index(cmp_lhs.ir, cmp_rhs.ir).ok()?;
                    self.stack.push(SymVal::computed(checked, val1.ty));
                    idx += 2;
                    continue;
                }
            }
            self.step_one(&ops[idx], local_map)?;
            idx += 1;
        }
        Some(())
    }

    fn map_local(
        &self,
        wasm_local: u32,
        local_map: Option<&BTreeMap<usize, usize>>,
    ) -> Option<usize> {
        let raw = to_index(wasm_local).ok()?;
        let mapped = match local_map {
            Some(map) => *map.get(&raw)?,
            None => raw,
        };
        if mapped < self.locals.len() {
            Some(mapped)
        } else {
            None
        }
    }

    fn step_one(&mut self, op: &Op, local_map: Option<&BTreeMap<usize, usize>>) -> Option<()> {
        match *op {
            Op::Nop => {}
            Op::Drop => {
                self.stack.pop()?;
            }
            Op::LocalGet(local) => {
                let slot = self.map_local(local, local_map)?;
                self.stack.push(self.locals[slot]);
            }
            Op::LocalSet(local) => {
                let slot = self.map_local(local, local_map)?;
                let mut val = self.stack.pop()?;
                val.unmodified_param = None;
                self.locals[slot] = val;
                self.modified_locals[slot] = true;
            }
            Op::LocalTee(local) => {
                let slot = self.map_local(local, local_map)?;
                let mut val = *self.stack.last()?;
                val.unmodified_param = None;
                self.locals[slot] = val;
                self.modified_locals[slot] = true;
            }
            Op::I32Const(v) => {
                let sym = self.const_u64(u64::from(v), ValType::I32)?;
                self.stack.push(sym);
            }
            Op::I64Const(v) => {
                let sym = self.const_u64(v, ValType::I64)?;
                self.stack.push(sym);
            }
            Op::F64Const(bits) => {
                if f64::from_bits(bits).is_nan() {
                    return None;
                }
                let sym = self.const_u64(bits, ValType::F64)?;
                self.stack.push(sym);
            }
            Op::Binary(Width::I32, bin) => {
                let rhs = self.stack.pop()?;
                let lhs = self.stack.pop()?;
                let ir = match bin {
                    Bin::Add => {
                        let sum = self.func.binary(Opcode::Add, lhs.ir, rhs.ir).ok()?;
                        self.mask_i32(sum)?
                    }
                    Bin::Sub => {
                        let diff = self.func.binary(Opcode::Sub, lhs.ir, rhs.ir).ok()?;
                        self.mask_i32(diff)?
                    }
                    Bin::Mul => {
                        let prod = self.func.binary(Opcode::Mul, lhs.ir, rhs.ir).ok()?;
                        self.mask_i32(prod)?
                    }
                    Bin::And => self.func.binary(Opcode::And, lhs.ir, rhs.ir).ok()?,
                    Bin::Or => self.func.binary(Opcode::Or, lhs.ir, rhs.ir).ok()?,
                    Bin::Xor => self.func.binary(Opcode::Xor, lhs.ir, rhs.ir).ok()?,
                    Bin::Shl => {
                        let mask5 = self.func.iconst(31).ok()?;
                        let count = self.func.binary(Opcode::And, rhs.ir, mask5).ok()?;
                        let shifted = self.func.binary(Opcode::Shl, lhs.ir, count).ok()?;
                        self.mask_i32(shifted)?
                    }
                    Bin::ShrU => {
                        let mask5 = self.func.iconst(31).ok()?;
                        let count = self.func.binary(Opcode::And, rhs.ir, mask5).ok()?;
                        self.func.binary(Opcode::Shr, lhs.ir, count).ok()?
                    }
                    _ => return None,
                };
                self.stack.push(SymVal::computed(ir, ValType::I32));
            }
            Op::Binary(Width::I64, bin) => {
                let rhs = self.stack.pop()?;
                let lhs = self.stack.pop()?;
                let opcode = match bin {
                    Bin::Add => Opcode::Add,
                    Bin::Sub => Opcode::Sub,
                    Bin::Mul => Opcode::Mul,
                    Bin::And => Opcode::And,
                    Bin::Or => Opcode::Or,
                    Bin::Xor => Opcode::Xor,
                    Bin::Shl => Opcode::Shl,
                    Bin::ShrU => Opcode::Shr,
                    _ => return None,
                };
                let ir = self.func.binary(opcode, lhs.ir, rhs.ir).ok()?;
                self.stack.push(SymVal::computed(ir, ValType::I64));
            }
            Op::FloatBinary(FloatWidth::F64, fbin) => {
                let rhs = self.stack.pop()?;
                let lhs = self.stack.pop()?;
                if lhs.f64_kind == F64Kind::RawBits || rhs.f64_kind == F64Kind::RawBits {
                    return None;
                }
                let opcode = match fbin {
                    FloatBin::Add => Opcode::FAdd,
                    FloatBin::Sub => Opcode::FSub,
                    FloatBin::Mul => Opcode::FMul,
                    FloatBin::Div => Opcode::FDiv,
                    _ => return None,
                };
                self.has_f64_ops = true;
                let ir = self.func.binary(opcode, lhs.ir, rhs.ir).ok()?;
                self.stack.push(SymVal::computed_f64(ir, F64Kind::Arith));
            }
            Op::Convert(cvt) => {
                let src = self.stack.pop()?;
                match cvt {
                    Cvt::WrapI64 => {
                        let masked = self.mask_i32(src.ir)?;
                        self.stack.push(SymVal::computed(masked, ValType::I32));
                    }
                    Cvt::ExtendI32U => {
                        self.stack.push(SymVal::computed(src.ir, ValType::I64));
                    }
                    Cvt::I64ReinterpretF64 => {
                        if src.f64_kind == F64Kind::Arith {
                            return None;
                        }
                        self.stack.push(SymVal::computed(src.ir, ValType::I64));
                    }
                    Cvt::F64ReinterpretI64 => {
                        self.stack
                            .push(SymVal::computed_f64(src.ir, F64Kind::RawBits));
                    }
                    Cvt::I64TruncSatF64S => {
                        let converted = self.func.float_to_int(src.ir).ok()?;
                        self.stack.push(SymVal::computed(converted, ValType::I64));
                    }
                    Cvt::I64TruncF64S => {
                        let param_idx = src.unmodified_param?;
                        if !self.trunc_guards.contains(&param_idx) {
                            self.trunc_guards.push(param_idx);
                        }
                        let converted = self.func.float_to_int(src.ir).ok()?;
                        self.stack.push(SymVal::computed(converted, ValType::I64));
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
        Some(())
    }
}

fn accumulate_stats(dst: &mut PeakStats, src: PeakStats) {
    dst.nodes_in += src.nodes_in;
    dst.nodes_out += src.nodes_out;
    dst.constants_folded += src.constants_folded;
    dst.strength_reduced += src.strength_reduced;
    dst.cse_eliminated += src.cse_eliminated;
    dst.dead_eliminated += src.dead_eliminated;
    dst.bounds_verified += src.bounds_verified;
    dst.bounds_eliminated += src.bounds_eliminated;
}

fn accumulate_proof(dst: &mut SmtProof, src: SmtProof) {
    dst.checks += src.checks;
    dst.verified_in_bounds += src.verified_in_bounds;
    dst.masked += src.masked;
}

fn compile_straight_line_function(
    sig: &FuncType,
    body: &Body,
    options: CompileOptions,
    report: &mut WasmJitReport,
) -> Option<CompiledFunction> {
    if sig.params.len() > 8 || sig.results.len() > 1 {
        return None;
    }
    let result_ty = sig.results.first().copied();
    if let Some(ty) = result_ty
        && !is_supported_valtype(ty)
    {
        return None;
    }
    let local_types = expand_local_types(sig, &body.locals)?;
    if !matches!(body.ops.last(), Some(Op::End)) {
        return None;
    }
    let mut body_end = body.ops.len() - 1;
    if body_end > 0 && matches!(body.ops[body_end - 1], Op::Return) {
        body_end -= 1;
    }

    let arg_count = u8::try_from(sig.params.len()).ok()?;
    let mut func = IrFunction::new(arg_count).ok()?;
    let mut locals = Vec::with_capacity(local_types.len());
    for (idx, &ty) in local_types.iter().enumerate() {
        if idx < sig.params.len() {
            let arg_idx = u8::try_from(idx).ok()?;
            let ir = func.arg(arg_idx).ok()?;
            locals.push(SymVal {
                ir,
                const_u64: None,
                unmodified_param: Some(idx),
                ty,
                f64_kind: F64Kind::Safe,
            });
        } else {
            let zero = func.iconst(0).ok()?;
            locals.push(SymVal::constant(zero, 0, ty));
        }
    }

    let mut ctx = LowerCtx {
        func,
        modified_locals: vec![false; locals.len()],
        locals,
        stack: Vec::new(),
        has_f64_ops: false,
        trunc_guards: Vec::new(),
    };
    ctx.step_slice(&body.ops[..body_end], None)?;

    let (ret_ir, canonicalize_f64_return) = match result_ty {
        Some(ty) => {
            let ret_sym = ctx.stack.pop()?;
            (
                ret_sym.ir,
                ty == ValType::F64 && ret_sym.f64_kind == F64Kind::Arith,
            )
        }
        None => (ctx.func.iconst(0).ok()?, false),
    };
    if !ctx.stack.is_empty() {
        return None;
    }
    ctx.func.set_return(ret_ir).ok()?;

    let proof = verify_smt(&ctx.func);
    let stats = optimize_peak(&mut ctx.func);
    let arm64 = compile_for(TargetArch::Arm64, &ctx.func, &options).ok()?;
    let x86_64 = compile_for(TargetArch::X86_64, &ctx.func, &options).ok()?;

    let published = match TargetArch::HOST {
        Some(TargetArch::Arm64) if TargetArch::host_can_publish_wx() => {
            PublishedLeaves::publish(std::slice::from_ref(&arm64)).ok()
        }
        Some(TargetArch::X86_64) if TargetArch::host_can_publish_wx() => {
            PublishedLeaves::publish(std::slice::from_ref(&x86_64)).ok()
        }
        _ => None,
    };

    let mut guards = Vec::new();
    if ctx.has_f64_ops {
        for (idx, &ty) in sig.params.iter().enumerate() {
            if ty == ValType::F64 {
                guards.push(EntryGuard::NonNanF64Param(idx));
            }
        }
    }
    for param_idx in ctx.trunc_guards {
        guards.push(EntryGuard::InRangeTruncF64SParam(param_idx));
    }

    report.compiled_functions += 1;
    if published.is_some() {
        report.wx_published_functions += 1;
    }
    accumulate_proof(&mut report.smt_proof, proof);
    accumulate_stats(&mut report.peak_stats, stats);

    Some(CompiledFunction {
        result_ty,
        canonicalize_f64_return,
        guards,
        arm64,
        x86_64,
        published,
    })
}

fn compile_counted_loops(
    sig: &FuncType,
    body: &Body,
    options: CompileOptions,
    report: &mut WasmJitReport,
) -> Vec<(usize, CompiledLoop)> {
    let mut out = Vec::new();
    let Some(all_local_types) = collect_all_local_types(sig, &body.locals) else {
        return out;
    };

    for (pc, op) in body.ops.iter().enumerate() {
        let Op::Loop {
            params: 0,
            results: 0,
            end,
        } = *op
        else {
            continue;
        };
        let Ok(end_pc) = to_index(end) else {
            continue;
        };
        if end_pc <= pc + 3 || end_pc >= body.ops.len() {
            continue;
        }
        if !matches!(body.ops[end_pc], Op::End) {
            continue;
        }
        if let Some(compiled) = try_compile_one_loop(
            &body.ops[pc + 1..end_pc],
            end_pc,
            &all_local_types,
            options,
            report,
        ) {
            out.push((pc + 1, compiled));
        }
    }
    out
}

fn collect_all_local_types(sig: &FuncType, groups: &[LocalGroup]) -> Option<Vec<ValType>> {
    let mut out = sig.params.clone();
    for group in groups {
        let count = to_index(group.count).ok()?;
        if out.len().checked_add(count)? > 512 {
            return None;
        }
        out.resize(out.len() + count, group.ty);
    }
    Some(out)
}

fn try_compile_one_loop(
    loop_ops: &[Op],
    end_pc: usize,
    all_local_types: &[ValType],
    options: CompileOptions,
    report: &mut WasmJitReport,
) -> Option<CompiledLoop> {
    if loop_ops.len() < 3 {
        return None;
    }
    let Op::BrIf(0) = loop_ops[loop_ops.len() - 1] else {
        return None;
    };
    let Op::Compare(cmp_width, cmp_op) = loop_ops[loop_ops.len() - 2] else {
        return None;
    };
    let body_prefix = &loop_ops[..loop_ops.len() - 2];

    // Collect up to 8 distinct numeric locals referenced inside the loop.
    let mut local_map = BTreeMap::new();
    let mut arg_locals = Vec::new();
    for op in body_prefix {
        if let Op::LocalGet(idx) | Op::LocalSet(idx) | Op::LocalTee(idx) = *op {
            let local_idx = to_index(idx).ok()?;
            let &ty = all_local_types.get(local_idx)?;
            if !is_supported_valtype(ty) {
                return None;
            }
            if let std::collections::btree_map::Entry::Vacant(entry) = local_map.entry(local_idx) {
                let slot = arg_locals.len();
                if slot >= 8 {
                    return None;
                }
                entry.insert(slot);
                arg_locals.push((local_idx, ty));
            }
        }
    }
    if arg_locals.is_empty() {
        return None;
    }

    let arity = u8::try_from(arg_locals.len()).ok()?;
    let base_func = IrFunction::new(arity).ok()?;
    let mut init_locals = Vec::with_capacity(arg_locals.len());
    for (slot, &(_, ty)) in arg_locals.iter().enumerate() {
        let slot_u8 = u8::try_from(slot).ok()?;
        let ir = base_func.arg(slot_u8).ok()?;
        init_locals.push(SymVal::computed(ir, ty));
    }

    let mut ctx = LowerCtx {
        func: base_func,
        modified_locals: vec![false; arg_locals.len()],
        locals: init_locals,
        stack: Vec::new(),
        has_f64_ops: false,
        trunc_guards: Vec::new(),
    };
    ctx.step_slice(body_prefix, Some(&local_map))?;
    // Reject trapping truncations inside loop bodies; straight-line functions guard them at entry.
    if !ctx.trunc_guards.is_empty() {
        return None;
    }
    // Exactly the two operands of `Op::Compare` must sit on the loop operand stack.
    if ctx.stack.len() != 2 {
        return None;
    }
    let cond_rhs = ctx.stack.pop()?.ir;
    let cond_lhs = ctx.stack.pop()?.ir;

    let updated_arg_slots: Vec<(usize, bool)> = ctx
        .modified_locals
        .iter()
        .enumerate()
        .filter(|&(_, &modified)| modified)
        .map(|(slot, _)| (slot, ctx.locals[slot].f64_kind == F64Kind::Arith))
        .collect();
    if updated_arg_slots.is_empty() {
        return None;
    }

    let mut outputs = Vec::with_capacity(updated_arg_slots.len() + 2);
    for &(slot, _) in &updated_arg_slots {
        outputs.push(ctx.locals[slot].ir);
    }
    outputs.push(cond_lhs);
    outputs.push(cond_rhs);

    let mut arm64_leaves = Vec::with_capacity(outputs.len());
    let mut x86_64_leaves = Vec::with_capacity(outputs.len());
    let mut loop_stats = PeakStats::default();
    let mut loop_proof = SmtProof::default();

    for out_val in outputs {
        let mut leaf_fn = ctx.func.clone();
        leaf_fn.set_return(out_val).ok()?;
        let proof = verify_smt(&leaf_fn);
        let stats = optimize_peak(&mut leaf_fn);
        accumulate_proof(&mut loop_proof, proof);
        accumulate_stats(&mut loop_stats, stats);
        arm64_leaves.push(compile_for(TargetArch::Arm64, &leaf_fn, &options).ok()?);
        x86_64_leaves.push(compile_for(TargetArch::X86_64, &leaf_fn, &options).ok()?);
    }

    let published = match TargetArch::HOST {
        Some(TargetArch::Arm64) if TargetArch::host_can_publish_wx() => {
            PublishedLeaves::publish(&arm64_leaves).ok()
        }
        Some(TargetArch::X86_64) if TargetArch::host_can_publish_wx() => {
            PublishedLeaves::publish(&x86_64_leaves).ok()
        }
        _ => None,
    };

    report.compiled_loops += 1;
    if published.is_some() {
        report.wx_published_loops += 1;
    }
    accumulate_proof(&mut report.smt_proof, loop_proof);
    accumulate_stats(&mut report.peak_stats, loop_stats);

    Some(CompiledLoop {
        end_pc,
        arg_locals,
        updated_arg_slots,
        guard_non_nan_f64: ctx.has_f64_ops,
        cmp_width,
        cmp_op,
        arm64_leaves,
        x86_64_leaves,
        published,
    })
}

fn eval_wasm_int_cmp(width: Width, op: Cmp, lhs: u64, rhs: u64) -> bool {
    match width {
        Width::I32 => {
            let a = u32::try_from(lhs & 0xFFFF_FFFF).unwrap_or(0);
            let b = u32::try_from(rhs & 0xFFFF_FFFF).unwrap_or(0);
            let sa = a.cast_signed();
            let sb = b.cast_signed();
            match op {
                Cmp::Eq => a == b,
                Cmp::Ne => a != b,
                Cmp::LtU => a < b,
                Cmp::GtU => a > b,
                Cmp::LeU => a <= b,
                Cmp::GeU => a >= b,
                Cmp::LtS => sa < sb,
                Cmp::GtS => sa > sb,
                Cmp::LeS => sa <= sb,
                Cmp::GeS => sa >= sb,
            }
        }
        Width::I64 => {
            let sa = lhs.cast_signed();
            let sb = rhs.cast_signed();
            match op {
                Cmp::Eq => lhs == rhs,
                Cmp::Ne => lhs != rhs,
                Cmp::LtU => lhs < rhs,
                Cmp::GtU => lhs > rhs,
                Cmp::LeU => lhs <= rhs,
                Cmp::GeU => lhs >= rhs,
                Cmp::LtS => sa < sb,
                Cmp::GtS => sa > sb,
                Cmp::LeS => sa <= sb,
                Cmp::GeS => sa >= sb,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ae_codegen::TargetArch;

    use crate::{Error, Instance, Module, OSR_WARMUP_ITERATIONS, Trap, Value};

    const TY_I32: u8 = 0x7F;
    const TY_I64: u8 = 0x7E;
    const TY_F64: u8 = 0x7C;

    fn leb_u32(mut v: u32) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut b = u8::try_from(v & 0x7F).unwrap_or(0);
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
        out
    }

    fn sleb_i64(mut v: i64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut b = u8::try_from(v & 0x7F).unwrap_or(0);
            v >>= 7;
            let done = (v == 0 && b & 0x40 == 0) || (v == -1 && b & 0x40 != 0);
            if !done {
                b |= 0x80;
            }
            out.push(b);
            if done {
                break;
            }
        }
        out
    }

    fn section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut s = vec![id];
        s.extend(leb_u32(u32::try_from(payload.len()).unwrap_or(0)));
        s.extend_from_slice(payload);
        s
    }

    fn build_single_fn_module(
        name: &str,
        params: &[u8],
        results: &[u8],
        locals: &[(u32, u8)],
        ops: &[u8],
    ) -> Result<Module, Error> {
        let mut wasm = b"\0asm\x01\0\0\0".to_vec();

        let mut ty = vec![0x01, 0x60];
        ty.extend(leb_u32(u32::try_from(params.len()).unwrap_or(0)));
        ty.extend_from_slice(params);
        ty.extend(leb_u32(u32::try_from(results.len()).unwrap_or(0)));
        ty.extend_from_slice(results);
        wasm.extend(section(1, &ty));

        wasm.extend(section(3, &[0x01, 0x00]));

        let mut exp = vec![0x01];
        exp.extend(leb_u32(u32::try_from(name.len()).unwrap_or(0)));
        exp.extend_from_slice(name.as_bytes());
        exp.extend_from_slice(&[0x00, 0x00]);
        wasm.extend(section(7, &exp));

        let mut body = Vec::new();
        body.extend(leb_u32(u32::try_from(locals.len()).unwrap_or(0)));
        for &(count, l_ty) in locals {
            body.extend(leb_u32(count));
            body.push(l_ty);
        }
        body.extend_from_slice(ops);
        body.push(0x0B);

        let mut code = vec![0x01];
        code.extend(leb_u32(u32::try_from(body.len()).unwrap_or(0)));
        code.extend(body);
        wasm.extend(section(10, &code));

        Module::parse(&wasm)
    }

    #[test]
    fn native_wx_arm64_and_x86_64_emulation_agree_and_record_separately() -> Result<(), Error> {
        // 8 i64 params: ((p0 + p1) * 8) + ((p0 + p1) + (5 + 7)) + (p2 ^ p3) + (p4 + p5 + p6 + p7)
        let mut ops = Vec::new();
        // (p0 + p1) * 8  -> strength-reduced to shl 3
        ops.extend_from_slice(&[0x20, 0x00, 0x20, 0x01, 0x7C, 0x42, 0x08, 0x7E]);
        // + (p0 + p1)    -> CSE deduplicated
        ops.extend_from_slice(&[0x20, 0x00, 0x20, 0x01, 0x7C, 0x7C]);
        // + (5 + 7)      -> constant-folded
        ops.extend_from_slice(&[0x42, 0x05, 0x42, 0x07, 0x7C, 0x7C]);
        // + (p2 ^ p3)
        ops.extend_from_slice(&[0x20, 0x02, 0x20, 0x03, 0x85, 0x7C]);
        // + p4 + p5 + p6 + p7 (exercises System V caller-stack args 6 & 7 on x86-64)
        ops.extend_from_slice(&[
            0x20, 0x04, 0x7C, 0x20, 0x05, 0x7C, 0x20, 0x06, 0x7C, 0x20, 0x07, 0x7C,
        ]);

        let module = build_single_fn_module("eight", &[TY_I64; 8], &[TY_I64], &[], &ops)?;
        let mut inst = Instance::instantiate(&module, Vec::new())?;

        let args = [
            Value::I64(10),
            Value::I64(20),
            Value::I64(0xFF00),
            Value::I64(0x00FF),
            Value::I64(100),
            Value::I64(200),
            Value::I64(3000),
            Value::I64(4000),
        ];

        let ref_out = inst.invoke_interpreted("eight", &args)?;
        let arm_out = inst.invoke_emulated("eight", &args, TargetArch::Arm64)?;
        let x86_out = inst.invoke_emulated("eight", &args, TargetArch::X86_64)?;
        let nat_out = inst.invoke("eight", &args)?;

        let expected = ((10_u64 + 20) * 8) + (10 + 20) + 12 + (0xFF00 ^ 0x00FF) + 7300;
        assert_eq!(ref_out, vec![Value::I64(expected)]);
        assert_eq!(arm_out, ref_out);
        assert_eq!(x86_out, ref_out);
        assert_eq!(nat_out, ref_out);

        let report = inst.jit_report()?;
        assert_eq!(report.compiled_functions, 1);
        assert!(report.peak_stats.constants_folded >= 1);
        assert!(report.peak_stats.strength_reduced >= 1);
        assert!(report.peak_stats.cse_eliminated >= 1);
        assert_eq!(report.emulated_arm64_calls, 1);
        assert_eq!(report.emulated_x86_64_calls, 1);
        if TargetArch::host_can_publish_wx() {
            assert_eq!(report.wx_published_functions, 1);
            assert_eq!(report.native_calls, 1);
            assert_eq!(report.interpreted_calls, 1);
        }
        Ok(())
    }

    #[test]
    fn spectre_bounds_select_attaches_smt_proof_and_peak_stats() -> Result<(), Error> {
        // (param $idx i32) (param $len i32) ->
        //   select(3, 0, i32.lt_u(3, 8)) + select($idx, 0, i32.lt_u($idx, $len))
        let ops = [
            // Constant proven check: 3 < 8 ? 3 : 0
            0x41, 0x03, 0x41, 0x00, 0x41, 0x03, 0x41, 0x08, 0x49, 0x1B,
            // Dynamic Spectre-masked check: idx < len ? idx : 0
            0x20, 0x00, 0x41, 0x00, 0x20, 0x00, 0x20, 0x01, 0x49, 0x1B, // i32.add
            0x6A,
        ];
        let module = build_single_fn_module("bounded", &[TY_I32, TY_I32], &[TY_I32], &[], &ops)?;
        let mut inst = Instance::instantiate(&module, Vec::new())?;
        let report = inst.jit_report()?;
        assert_eq!(report.smt_proof.checks, 2);
        assert_eq!(report.smt_proof.verified_in_bounds, 1);
        assert_eq!(report.smt_proof.masked, 1);
        assert_eq!(report.peak_stats.bounds_verified, 1);
        assert_eq!(report.peak_stats.bounds_eliminated, 1);

        for (idx, len, want) in [(5_u32, 8_u32, 8_u32), (8, 8, 3), (99, 8, 3)] {
            let args = [Value::I32(idx), Value::I32(len)];
            assert_eq!(inst.invoke("bounded", &args)?, vec![Value::I32(want)]);
            assert_eq!(
                inst.invoke_emulated("bounded", &args, TargetArch::Arm64)?,
                vec![Value::I32(want)]
            );
            assert_eq!(
                inst.invoke_emulated("bounded", &args, TargetArch::X86_64)?,
                vec![Value::I32(want)]
            );
        }
        Ok(())
    }

    #[test]
    fn guard_failures_bail_out_to_interpreter_for_nan_payloads_and_trapping_trunc()
    -> Result<(), Error> {
        // f64.div(f64.add(a, b), c)
        let f64_ops = [0x20, 0x00, 0x20, 0x01, 0xA0, 0x20, 0x02, 0xA3];
        let f64_mod =
            build_single_fn_module("fmath", &[TY_F64, TY_F64, TY_F64], &[TY_F64], &[], &f64_ops)?;
        let mut f_inst = Instance::instantiate(&f64_mod, Vec::new())?;

        // Finite call -> native W^X (or emulated)
        let finite_args = [
            Value::F64(10.0_f64.to_bits()),
            Value::F64(5.0_f64.to_bits()),
            Value::F64(3.0_f64.to_bits()),
        ];
        assert_eq!(
            f_inst.invoke("fmath", &finite_args)?,
            vec![Value::F64(5.0_f64.to_bits())]
        );

        // 0.0 / 0.0 from non-NaN inputs -> canonicalizes to 0x7ff8_0000_0000_0000 in native & x86_64!
        let zero_div = [
            Value::F64(0.0_f64.to_bits()),
            Value::F64(0.0_f64.to_bits()),
            Value::F64(0.0_f64.to_bits()),
        ];
        assert_eq!(
            f_inst.invoke("fmath", &zero_div)?,
            vec![Value::F64(0x7ff8_0000_0000_0000)]
        );
        assert_eq!(
            f_inst.invoke_emulated("fmath", &zero_div, TargetArch::X86_64)?,
            vec![Value::F64(0x7ff8_0000_0000_0000)]
        );

        // Signaling NaN with custom payload -> triggers NonNanF64Param guard exit to interpreter!
        let snan_custom = [
            Value::F64(0x7ff0_0000_0000_1234),
            Value::F64(1.0_f64.to_bits()),
            Value::F64(2.0_f64.to_bits()),
        ];
        let expected_nan = f_inst.invoke_interpreted("fmath", &snan_custom)?;
        assert_eq!(f_inst.invoke("fmath", &snan_custom)?, expected_nan);
        assert_eq!(f_inst.jit_report()?.guard_exits, 1);

        // Trapping i64.trunc_f64_s (0xB0) on unmodified param 0
        let trunc_mod =
            build_single_fn_module("trunc64", &[TY_F64], &[TY_I64], &[], &[0x20, 0x00, 0xB0])?;
        let mut t_inst = Instance::instantiate(&trunc_mod, Vec::new())?;
        assert_eq!(
            t_inst.invoke("trunc64", &[Value::F64((-42.75_f64).to_bits())])?,
            vec![Value::I64((-42_i64).cast_unsigned())]
        );
        assert_eq!(
            t_inst.invoke(
                "trunc64",
                &[Value::F64(9_223_372_036_854_775_808.0_f64.to_bits())]
            ),
            Err(Error::Trap(Trap::IntegerOverflow))
        );
        assert_eq!(
            t_inst.invoke("trunc64", &[Value::F64(f64::NAN.to_bits())]),
            Err(Error::Trap(Trap::InvalidConversionToInteger))
        );
        assert_eq!(t_inst.jit_report()?.guard_exits, 2);
        Ok(())
    }

    #[test]
    fn counted_loop_osr_matches_interpreter_and_guards_nan_exits() -> Result<(), Error> {
        // (param $n i64) (result i64) (local $i i64) (local $acc i64)
        // loop: $acc += $i * 3 + 1; $i += 1; br_if 0 ($i <u $n); end; return $acc
        let mut ops = Vec::new();
        ops.extend_from_slice(&[0x03, 0x40]); // loop (void)
        // acc = acc + (i * 3 + 1)
        ops.extend_from_slice(&[0x20, 0x02, 0x20, 0x01]);
        ops.push(0x42);
        ops.extend(sleb_i64(3));
        ops.push(0x7E); // i64.mul
        ops.push(0x42);
        ops.extend(sleb_i64(1));
        ops.extend_from_slice(&[0x7C, 0x7C, 0x21, 0x02]);
        // i = i + 1
        ops.extend_from_slice(&[0x20, 0x01, 0x42, 0x01, 0x7C, 0x21, 0x01]);
        // i <u n -> br_if 0
        ops.extend_from_slice(&[0x20, 0x01, 0x20, 0x00, 0x54, 0x0D, 0x00]);
        ops.push(0x0B); // end loop
        ops.extend_from_slice(&[0x20, 0x02]); // local.get $acc

        let module =
            build_single_fn_module("sum_loop", &[TY_I64], &[TY_I64], &[(2, TY_I64)], &ops)?;
        let mut inst = Instance::instantiate(&module, Vec::new())?;

        // Below OSR threshold (n = 2 <= OSR_WARMUP_ITERATIONS): stays interpreted
        let short = [Value::I64(u64::from(OSR_WARMUP_ITERATIONS))];
        assert_eq!(
            inst.invoke("sum_loop", &short)?,
            inst.invoke_interpreted("sum_loop", &short)?
        );
        assert_eq!(inst.jit_report()?.native_loop_osr_entries, 0);

        // Hot trip count (n = 250): 2 warmup iterations + 248 OSR iterations
        let hot = [Value::I64(250)];
        let expected = inst.invoke_interpreted("sum_loop", &hot)?;
        assert_eq!(
            inst.invoke_emulated("sum_loop", &hot, TargetArch::Arm64)?,
            expected
        );
        assert_eq!(
            inst.invoke_emulated("sum_loop", &hot, TargetArch::X86_64)?,
            expected
        );
        assert_eq!(inst.invoke("sum_loop", &hot)?, expected);

        let report = inst.jit_report()?;
        assert_eq!(report.compiled_loops, 1);
        assert_eq!(report.emulated_arm64_loop_osr_entries, 1);
        assert_eq!(report.emulated_x86_64_loop_osr_entries, 1);
        assert_eq!(report.emulated_loop_iterations, 248 * 2);
        if TargetArch::host_can_publish_wx() {
            assert_eq!(report.wx_published_loops, 1);
            assert_eq!(report.native_loop_osr_entries, 1);
            assert_eq!(report.native_loop_iterations, 248);
        }

        // Counted f64 loop with custom signaling NaN accumulator triggers OSR guard exit cleanly
        // (param $n i32) (param $acc f64) (result f64) (local $i i32)
        let mut f_ops = Vec::new();
        f_ops.extend_from_slice(&[0x03, 0x40]); // loop
        f_ops.extend_from_slice(&[0x20, 0x01, 0x44]);
        f_ops.extend_from_slice(&1.0_f64.to_bits().to_le_bytes());
        f_ops.extend_from_slice(&[0xA0, 0x21, 0x01]); // acc = acc + 1.0
        f_ops.extend_from_slice(&[
            0x20, 0x02, 0x41, 0x01, 0x6A, 0x22, 0x02, 0x20, 0x00, 0x49, 0x0D, 0x00, 0x0B,
        ]);
        f_ops.extend_from_slice(&[0x20, 0x01]);
        let f_mod = build_single_fn_module(
            "floop",
            &[TY_I32, TY_F64],
            &[TY_F64],
            &[(1, TY_I32)],
            &f_ops,
        )?;
        let mut f_inst = Instance::instantiate(&f_mod, Vec::new())?;
        let nan_args = [Value::I32(10), Value::F64(0x7ff0_0000_0000_0abc)];
        assert_eq!(
            f_inst.invoke("floop", &nan_args)?,
            f_inst.invoke_interpreted("floop", &nan_args)?
        );
        assert_eq!(f_inst.jit_report()?.guard_exits, 1);
        assert_eq!(f_inst.jit_report()?.native_loop_osr_entries, 0);
        Ok(())
    }
}
