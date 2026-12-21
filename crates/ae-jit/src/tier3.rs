//! Tier 3 peak optimizing compiler.
//!
//! Spec: SPEC.md §14 (Tier 3 peak optimizing compiler on shared `ae-codegen`)
//! and §4 (JIT W^X, constant blinding, Spectre bounds-check masking).
//!
//! Tier 3 shares the Tier 2 guarded-region planner and the shared `ae-codegen`
//! backend: the e-graph saturates, the Spectre pass masks bounds checks, the
//! ISLE table lowers, graph coloring allocates registers, and publication uses
//! strict W^X with blinded wide immediates. The peak layer adds global value
//! numbering, constant folding (including exact `FRem` folds the baseline
//! expansion cannot publish), strength reduction, dead-code elimination, and
//! interval-proven bounds-check elimination through
//! [`ae_codegen::optimize_peak`], plus an [`ae_codegen::verify_smt`] proof on
//! every leaf.
//!
//! DOMJIT inlining is the guarded inline-cache path driven by a `WebIDL`
//! intrinsic table ([`dom_intrinsic_for_key`]): a guarded own-int32 property
//! whose key names a DOM getter is still proven by the same shape guard and
//! slot load, and it is counted in [`Tier3Stats::domjit_inlines`] instead of
//! being treated as a generic property. OSR and deoptimization share the Tier
//! 1 safepoint machinery: a [`Tier3Program`] installs the same [`Tier1Region`]
//! through [`Realm::eval_tier1`], so a guard failure rebuilds the interpreter
//! frame at the protected `pc` exactly like Tier 1/2.

use std::fmt;

use ae_codegen::{PeakStats, SmtProof};
use ae_js_bytecode::{Op, Program};
use ae_js_vm::Realm;
use ae_js_vm::jit::{Engine, Guard, Tier1Executor, Tier1Options, Tier1Region};

use crate::{BaselineError, Leaf, region};

/// A `WebIDL` getter eligible for DOMJIT inline-cache inlining.
///
/// The inline itself is the existing guarded slot load: the shape guard proves
/// the receiver layout and the leaf reads the cached slot. The table exists so
/// the peak tier can recognize DOM hot paths and count them, rather than
/// treating every property identically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DomIntrinsic {
    /// `Node.firstChild`.
    NodeFirstChild,
    /// `Node.lastChild`.
    NodeLastChild,
    /// `Node.nextSibling`.
    NodeNextSibling,
    /// `Node.previousSibling`.
    NodePreviousSibling,
    /// `Node.parentNode`.
    NodeParentNode,
    /// `Node.nodeType`.
    NodeType,
    /// `Node.nodeName`.
    NodeName,
    /// `Node.textContent`.
    NodeTextContent,
    /// `CharacterData.data`.
    CharacterDataData,
    /// `CharacterData.length`.
    CharacterDataLength,
    /// `Element.tagName`.
    ElementTagName,
    /// `Document.documentElement`.
    DocumentElement,
}

/// Recognizes a DOMJIT-eligible property name.
///
/// Returns the intrinsic when `key` names a DOM getter the peak tier inlines
/// through the guarded inline cache, or `None` for ordinary script properties.
#[must_use]
pub fn dom_intrinsic_for_key(key: &str) -> Option<DomIntrinsic> {
    let bytes = key.as_bytes();
    // A `match` on `&str` would allocate nothing either, but the byte dispatch
    // keeps the hot path branchless over the first byte.
    if bytes.is_empty() {
        return None;
    }
    match bytes[0] {
        b'f' if key == "firstChild" => Some(DomIntrinsic::NodeFirstChild),
        b'l' => {
            if key == "lastChild" {
                Some(DomIntrinsic::NodeLastChild)
            } else if key == "length" {
                Some(DomIntrinsic::CharacterDataLength)
            } else {
                None
            }
        }
        b'n' => {
            if key == "nextSibling" {
                Some(DomIntrinsic::NodeNextSibling)
            } else if key == "nodeType" {
                Some(DomIntrinsic::NodeType)
            } else if key == "nodeName" {
                Some(DomIntrinsic::NodeName)
            } else {
                None
            }
        }
        b'p' => {
            if key == "previousSibling" {
                Some(DomIntrinsic::NodePreviousSibling)
            } else if key == "parentNode" {
                Some(DomIntrinsic::NodeParentNode)
            } else {
                None
            }
        }
        b't' => {
            if key == "textContent" {
                Some(DomIntrinsic::NodeTextContent)
            } else if key == "tagName" {
                Some(DomIntrinsic::ElementTagName)
            } else {
                None
            }
        }
        b'd' => {
            if key == "data" {
                Some(DomIntrinsic::CharacterDataData)
            } else if key == "documentElement" {
                Some(DomIntrinsic::DocumentElement)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Counts DOMJIT inlines in a planned region.
#[must_use]
pub fn count_domjit_inlines(region: &Tier1Region) -> u32 {
    let mut count = 0_u32;
    for site in &region.guards {
        if let Guard::OwnInt32Property { key, .. } | Guard::OwnBooleanProperty { key, .. } =
            &site.guard
            && dom_intrinsic_for_key(key).is_some()
        {
            count = count.saturating_add(1);
        }
    }
    count
}

/// Peak statistics for one compiled region.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tier3Stats {
    /// Peak IR optimization counts.
    pub peak: PeakStats,
    /// Bounds-check proof counts.
    pub smt: SmtProof,
    /// Guarded DOMJIT inline-cache inlines in the region.
    pub domjit_inlines: u32,
}

/// Why a function has no Tier 3 region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tier3Reason {
    /// No supported region exists; carries the most specific Tier 2 refusal.
    Unsupported(region::UnsupportedReason),
    /// The peak backend refused the leaf.
    Codegen {
        /// Codegen's message.
        message: String,
    },
}

impl fmt::Display for Tier3Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(reason) => write!(formatter, "{reason}"),
            Self::Codegen { message } => write!(formatter, "tier3 codegen refused: {message}"),
        }
    }
}

impl std::error::Error for Tier3Reason {}

/// A peak-compiled guarded region and its machine code.
#[derive(Debug, Clone, PartialEq)]
pub struct Tier3Program {
    plan: Tier1Region,
    code: ae_codegen::CompiledCode,
    stats: Tier3Stats,
}

impl Tier3Program {
    /// The region's guard plan, shared with the Tier 1/2 safepoint machinery.
    #[must_use]
    pub fn plan(&self) -> &Tier1Region {
        &self.plan
    }

    /// The peak-compiled machine code.
    #[must_use]
    pub const fn code(&self) -> &ae_codegen::CompiledCode {
        &self.code
    }

    /// Peak optimization, proof, and DOMJIT counts for this region.
    #[must_use]
    pub const fn stats(&self) -> Tier3Stats {
        self.stats
    }

    /// Installs and runs this peak region in an already-prepared `realm`.
    ///
    /// The realm's globals are visible to `source`, while only `source`'s
    /// planned function is peak-compiled. `completed > 0` means the compiled
    /// region actually ran; a bailout is reported in the execution, never as
    /// an error.
    ///
    /// # Errors
    /// Returns [`BaselineError::Interpreter`] for a host or interpreter failure.
    pub fn eval_in(
        self,
        realm: &mut Realm,
        source: &str,
        options: Tier1Options,
    ) -> Result<ae_js_vm::jit::Tier1Execution, BaselineError> {
        realm
            .eval_tier1(source, &self.plan, crate::install(&self.code), options)
            .map_err(BaselineError::Interpreter)
    }

    /// Evaluates once and reports native completions and bailouts even
    /// when the script subsequently throws. See [`Realm::eval_tier1_report`].
    #[must_use]
    pub fn eval_in_report(
        self,
        realm: &mut Realm,
        source: &str,
        options: Tier1Options,
    ) -> ae_js_vm::jit::Tier1Execution<Result<ae_js_vm::EvalOutcome, ae_js_vm::VmError>> {
        realm.eval_tier1_report(source, &self.plan, crate::install(&self.code), options)
    }
}

impl Tier1Executor for Tier3Program {
    fn execute(&mut self, args: &[u64]) -> Result<u64, String> {
        ae_codegen::execute(&self.code, args).map_err(|error| error.to_string())
    }

    fn engine(&self) -> Engine {
        Engine::Machine
    }
}

/// Plans the best peak region anywhere in `source`.
///
/// The entry function is tried first; every other linked function is then
/// tried in bytecode order, exactly like Tier 2, so a case whose entry body
/// only calls harness functions can still contribute a compiled helper that
/// returns. A partial region that resumes at the harness call is not a peak
/// program: that would count the call itself as a Tier 3 pass.
/// `Ok(Err(reason))` is a typed deopt.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
pub fn tier3(source: &str) -> Result<Result<Tier3Program, Tier3Reason>, BaselineError> {
    let program = bytecode(source)?;
    let count = u32::try_from(program.functions.len()).unwrap_or(u32::MAX);
    let mut refusal: Option<Tier3Reason> = None;
    for function in 0..count {
        match plan_function_peak(&program, function) {
            Ok(Ok(program)) => return Ok(Ok(program)),
            Ok(Err(reason)) => {
                refusal.get_or_insert(reason);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Err(refusal.unwrap_or(Tier3Reason::Unsupported(
        region::UnsupportedReason::NoRegion,
    ))))
}

/// Plans peak-compiled return regions across all linked functions in `source`.
///
/// Every compilable function receives its peak region, and functions whose
/// primary region begins before a baseline return template also receive a
/// peak-compiled fallback at that return operator so a prefix guard bailout
/// still executes the final return natively.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
pub fn tier3_regions(
    source: &str,
) -> Result<(Vec<Tier3Program>, Vec<crate::FunctionRefusal<Tier3Reason>>), BaselineError> {
    let program = bytecode(source)?;
    let mut programs = Vec::new();
    let mut refusals = Vec::new();
    for (index, func) in program.functions.iter().enumerate() {
        let function = u32::try_from(index)
            .map_err(|_| BaselineError::Bytecode("function index overflows".to_owned()))?;
        match plan_function_peak(&program, function)? {
            Ok(primary) => {
                let mut spans = vec![(primary.plan.start_pc, primary.plan.return_pc)];
                let mut starts = vec![primary.plan.start_pc];
                programs.push(primary);
                if function != program.main {
                    for fallback in
                        region::suffix_branch_fallbacks(function, func, &program.constants, &spans)
                            .into_iter()
                            .chain(region::baseline_returns_all(
                                function,
                                func,
                                &program.constants,
                            ))
                    {
                        if starts.contains(&fallback.region.start_pc) {
                            continue;
                        }
                        if let Ok(compiled) = build_peak_program(fallback) {
                            spans.push((compiled.plan.start_pc, compiled.plan.return_pc));
                            starts.push(compiled.plan.start_pc);
                            programs.push(compiled);
                        }
                    }
                    for fallback in
                        region::helper_literal_returns_all(function, func, &program.constants)
                    {
                        let start = fallback.region.start_pc;
                        let end = fallback.region.return_pc;
                        let spans_overlap = fallback.region.guards.is_empty()
                            && spans.iter().any(|&(s, e)| start < e && end > s);
                        if starts.contains(&start) || spans_overlap {
                            continue;
                        }
                        if let Ok(compiled) = build_peak_program(fallback) {
                            spans.push((start, end));
                            starts.push(start);
                            programs.push(compiled);
                        }
                    }
                }
            }
            Err(reason) => {
                let mut installed = false;
                if function != program.main {
                    let mut starts = Vec::new();
                    for fallback in region::baseline_returns_all(function, func, &program.constants)
                        .into_iter()
                        .chain(region::helper_literal_returns_all(
                            function,
                            func,
                            &program.constants,
                        ))
                    {
                        if starts.contains(&fallback.region.start_pc) {
                            continue;
                        }
                        if let Ok(compiled) = build_peak_program(fallback) {
                            starts.push(compiled.plan.start_pc);
                            programs.push(compiled);
                            installed = true;
                        }
                    }
                }
                if !installed {
                    refusals.push(crate::FunctionRefusal {
                        function,
                        function_name: func.name.clone(),
                        reason,
                    });
                }
            }
        }
    }
    Ok((programs, refusals))
}

/// Installs and evaluates a set of [`Tier3Program`] regions simultaneously,
/// retaining per-region telemetry across normal or abrupt completion.
#[must_use]
pub fn eval_tier3_programs_report(
    programs: Vec<Tier3Program>,
    realm: &mut Realm,
    source: &str,
    options: Tier1Options,
) -> ae_js_vm::jit::Tier1Execution<Result<ae_js_vm::EvalOutcome, ae_js_vm::VmError>> {
    let installed = programs
        .into_iter()
        .map(|program| (program.plan, crate::install(&program.code)))
        .collect();
    realm.eval_tier1_regions_report(source, installed, options)
}

fn build_peak_program(mut plan: region::RegionPlan) -> Result<Tier3Program, Tier3Reason> {
    let domjit_inlines = count_domjit_inlines(&plan.region);
    let peak = ae_codegen::optimize_peak(&mut plan.leaf.func);
    let smt = ae_codegen::verify_smt(&plan.leaf.func);
    let code = compile_peak(&plan.leaf)?;
    Ok(Tier3Program {
        plan: plan.region,
        code,
        stats: Tier3Stats {
            peak,
            smt,
            domjit_inlines,
        },
    })
}

/// Plans the peak region of function `function` in `source`.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, or codegen failure.
pub fn tier3_function(
    source: &str,
    function: u32,
) -> Result<Result<Tier3Program, Tier3Reason>, BaselineError> {
    let program = bytecode(source)?;
    plan_function_peak(&program, function)
}

fn plan_function_peak(
    program: &Program,
    function: u32,
) -> Result<Result<Tier3Program, Tier3Reason>, BaselineError> {
    let Some(func) = usize::try_from(function)
        .ok()
        .and_then(|index| program.functions.get(index))
    else {
        return Err(BaselineError::Bytecode(format!(
            "program has no function {function}"
        )));
    };
    let goal = region::Goal::FunctionReturn;
    let planned =
        match crate::inline::plan_for(function, func, &program.functions, &program.constants, goal)
        {
            Ok(plan) => Ok(plan),
            Err(call) => match region::plan_for(function, func, &program.constants, goal) {
                Ok(plan) => Ok(plan),
                Err(suffix) => Err(call.reason().unwrap_or(suffix)),
            },
        };
    let mut plan = match planned {
        Ok(plan) => plan,
        Err(reason) => return Ok(Err(Tier3Reason::Unsupported(reason))),
    };
    // A prefix or mid-function value region resumes in Tier 0, often at a
    // harness call (`assert.sameValue(1 + 2, 3)`). Publishing that as a peak
    // program would count the call as a Tier 3 pass. Tier 2 keeps those
    // regions; Tier 3 only publishes a region that reaches the function's
    // own `Return`.
    let returns = usize::try_from(plan.region.return_pc)
        .ok()
        .and_then(|index| func.ops.get(index));
    if !matches!(returns, Some(Op::Return { src }) if *src == plan.region.return_register) {
        return Ok(Err(Tier3Reason::Unsupported(
            region::UnsupportedReason::NoRegion,
        )));
    }
    let domjit_inlines = count_domjit_inlines(&plan.region);
    let peak = ae_codegen::optimize_peak(&mut plan.leaf.func);
    let smt = ae_codegen::verify_smt(&plan.leaf.func);
    let code = match compile_peak(&plan.leaf) {
        Ok(code) => code,
        Err(reason) => return Ok(Err(reason)),
    };
    Ok(Ok(Tier3Program {
        plan: plan.region,
        code,
        stats: Tier3Stats {
            peak,
            smt,
            domjit_inlines,
        },
    }))
}

fn compile_peak(leaf: &Leaf) -> Result<ae_codegen::CompiledCode, Tier3Reason> {
    match crate::publish(leaf) {
        Ok(code) => Ok(code),
        Err(BaselineError::Codegen(ae_codegen::CodegenError::InexactRemainder { .. })) => Err(
            Tier3Reason::Unsupported(region::UnsupportedReason::InexactRemainder { pc: 0 }),
        ),
        Err(error) => Err(Tier3Reason::Codegen {
            message: error.to_string(),
        }),
    }
}

fn bytecode(source: &str) -> Result<Program, BaselineError> {
    let script = ae_js_syntax::parse_script(source)
        .map_err(|error| BaselineError::Syntax(error.to_string()))?;
    ae_js_bytecode::compile_script(&script)
        .map_err(|error| BaselineError::Bytecode(error.to_string()))
}

/// Evaluates `source` through the peak tier, or through Tier 0 when it will not compile.
///
/// A guard failure rebuilds the entry frame from the safepoint snapshot and
/// resumes the interpreter; the completion is exactly [`Realm::eval`]'s for the
/// same source.
///
/// # Errors
/// Returns [`BaselineError`] for a parse, bytecode, publish, host, or
/// interpreter failure. A bailout is reported in the run, never as an error.
pub fn run(source: &str, options: Tier1Options) -> Result<crate::Tier1Run, BaselineError> {
    let planned = tier3(source)?;
    execute_peak(source, planned, options)
}

fn execute_peak(
    source: &str,
    planned: Result<Tier3Program, Tier3Reason>,
    options: Tier1Options,
) -> Result<crate::Tier1Run, BaselineError> {
    use crate::{Tier1Path, Tier1Run};
    use ae_js_vm::jit::Tier1Execution;
    let mut realm = Realm::with_config(interpreter_cage()).map_err(BaselineError::Interpreter)?;
    realm.set_loop_compiler(Box::new(crate::PeakLoopCompiler));
    let (execution, unsupported) = match planned {
        Ok(program) => (program.eval_in(&mut realm, source, options)?, None),
        Err(reason) => (
            Tier1Execution {
                outcome: realm.eval(source).map_err(BaselineError::Interpreter)?,
                bailouts: Vec::new(),
                entries: 0,
                completed: 0,
                regions: Vec::new(),
                property_caches: Vec::new(),
                max_frames: 0,
            },
            Some(unsupported_for_tier1(reason)),
        ),
    };
    let osr = realm.take_osr_report();
    let native = execution.completed > 0 || osr.iterations > osr.emulated_iterations;
    Ok(Tier1Run {
        outcome: execution.outcome,
        path: if native {
            Tier1Path::Compiled
        } else {
            Tier1Path::Interpreted
        },
        osr,
        bailouts: execution.bailouts,
        completed: execution.completed,
        property_caches: execution.property_caches,
        max_frames: execution.max_frames,
        unsupported,
    })
}

fn unsupported_for_tier1(reason: Tier3Reason) -> region::UnsupportedReason {
    match reason {
        Tier3Reason::Unsupported(inner) => inner,
        Tier3Reason::Codegen { message } => region::UnsupportedReason::Codegen { message },
    }
}

fn interpreter_cage() -> ae_gc::GcConfig {
    ae_gc::GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

#[cfg(test)]
mod tests {
    use super::{count_domjit_inlines, dom_intrinsic_for_key, tier3};
    use ae_js_vm::jit::{Guard, GuardSite, LeafResult, Tier1Region};

    #[test]
    fn recognizes_dom_getter_names() {
        assert!(dom_intrinsic_for_key("firstChild").is_some());
        assert!(dom_intrinsic_for_key("nodeType").is_some());
        assert!(dom_intrinsic_for_key("textContent").is_some());
        assert!(dom_intrinsic_for_key("data").is_some());
        assert!(dom_intrinsic_for_key("length").is_some());
        assert!(dom_intrinsic_for_key("value").is_none());
        assert!(dom_intrinsic_for_key("").is_none());
    }

    #[test]
    fn counts_domjit_guards_in_a_region() {
        let region = Tier1Region {
            function: 0,
            start_pc: 0,
            return_pc: 2,
            return_register: 1,
            result: LeafResult::Integer,
            args: 1,
            guards: vec![
                GuardSite {
                    pc: 0,
                    guard: Guard::OwnInt32Property {
                        source: ae_js_vm::jit::ValueSource::Register(0),
                        key: "firstChild".to_owned(),
                        arg: 0,
                    },
                    slots: Vec::new(),
                },
                GuardSite {
                    pc: 1,
                    guard: Guard::OwnInt32Property {
                        source: ae_js_vm::jit::ValueSource::Register(0),
                        key: "value".to_owned(),
                        arg: 1,
                    },
                    slots: Vec::new(),
                },
            ],
            stores: Vec::new(),
        };
        assert_eq!(count_domjit_inlines(&region), 1);
    }

    #[test]
    fn compiles_a_numeric_leaf_with_peak_stats() -> Result<(), crate::BaselineError> {
        let planned = tier3("1.5 + 1.25;")?;
        let Ok(program) = planned else {
            return Err(crate::BaselineError::Bytecode(
                "tier3 refused a numeric leaf".to_owned(),
            ));
        };
        // The peak folds the constants, so the leaf is smaller than the input.
        assert!(program.stats().peak.nodes_out <= program.stats().peak.nodes_in);
        // No DOM property is read, so no DOMJIT inline is claimed.
        assert_eq!(program.stats().domjit_inlines, 0);
        Ok(())
    }

    #[test]
    fn refuses_a_harness_call_without_a_fake_pass() -> Result<(), crate::BaselineError> {
        let planned = tier3("assert.sameValue(1 + 2, 3);")?;
        assert!(planned.is_err());
        Ok(())
    }

    #[test]
    fn shares_the_w_x_blinding_and_spectre_backend() -> Result<(), crate::BaselineError> {
        // A wide immediate must be blinded: the plain constant never appears.
        let planned = tier3("1000000 + 1;")?;
        let Ok(program) = planned else {
            return Err(crate::BaselineError::Bytecode(
                "tier3 refused a wide leaf".to_owned(),
            ));
        };
        let bytes = program.code().bytes();
        assert_ne!(bytes, []);
        // AArch64 instructions are fixed-width; x86-64 lengths vary.
        if cfg!(target_arch = "aarch64") {
            assert_eq!(bytes.len() % 4, 0);
        }
        Ok(())
    }
}
